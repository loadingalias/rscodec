//! A bounded reader and writer of XML 1.0 documents in UTF-8, for caller-owned storage.
//!
//! [`visit`] gives each token of one document with its offset. [`read`] walks its elements by name.
//! [`write()`] writes a compact document. None allocates. The reader checks each well-formedness constraint that applies without a
//! DTD, and it refuses a document type declaration, so no entity expands and no resource loads.

mod error;
mod reader;
mod write;

pub use error::{Error, ErrorKind, Limit};
pub use reader::{Children, Element, Reader};
pub use write::{Writer, write};

/// Resource limits for one document. Set all five for the input you accept.
/// Exceeding a limit gives [`ErrorKind::Limit`] with its offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// The bytes of the input.
    pub input_bytes_max: u32,
    /// The elements that are open at one time. The root element has depth 1.
    pub depth_max: u16,
    /// The bytes of one element name, attribute name, entity name, or instruction target.
    pub name_bytes_max: u32,
    /// The attributes of one tag.
    pub attributes_max: u16,
    /// The bytes of one text, attribute value, CDATA section, comment, or instruction, as written.
    pub text_bytes_max: u32,
}

/// Reader storage. Lend one slot for each open element and for each attribute of one tag.
/// Initialize each slot with [`Slot::EMPTY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    at: u32,
    len: u32,
}

impl Slot {
    /// A slot to fill an array of slots.
    pub const EMPTY: Self = Self { at: 0, len: 0 };
}

/// One token of a document, in input order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// The name of a start tag or of an empty-element tag. The attributes of the tag follow it.
    Start(&'a str),
    /// One attribute of the tag before it: its name and its value.
    Attribute(&'a str, Text<'a>),
    /// The end of the element with this name: its end tag, or the end of its empty-element tag.
    End(&'a str),
    /// Character data between tags.
    Text(Text<'a>),
    /// The content of a CDATA section.
    Cdata(Text<'a>),
    /// The content of a comment, as written.
    Comment(&'a str),
    /// The target and the data of a processing instruction, as written.
    Instruction(&'a str, &'a str),
}

/// Character data or an attribute value, as written. [`Text::decode`] gives its characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text<'a> {
    raw: &'a str,
    mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Character data: references, and line ends.
    Data,
    /// An attribute value: also each whitespace character becomes a space.
    Value,
    /// A CDATA section: only line ends.
    Cdata,
}

impl<'a> Text<'a> {
    /// The text as written in the input.
    #[must_use]
    pub const fn raw(&self) -> &'a str {
        self.raw
    }

    /// The characters of the text. Each reference gives its character, and each line end gives one
    /// line feed. In an attribute value, each whitespace character as written gives one space.
    /// Text that needs no change borrows the input. Other text decodes into `buf`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Output`] when `buf` is too short. Its offset is the length of the decoded text.
    pub fn decode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b str, Error>
    where
        'a: 'b,
    {
        if self.plain() {
            return Ok(self.raw);
        }
        let mut len = 0;
        self.copy(buf, &mut len);
        decoded(buf, len)
    }

    fn plain(&self) -> bool {
        let value = self.mode == Mode::Value;
        let data = self.mode != Mode::Cdata;
        !self
            .raw
            .bytes()
            .any(|b| b == b'\r' || data && b == b'&' || value && matches!(b, b'\t' | b'\n'))
    }

    /// Appends the characters to `buf` from `len`, and advances `len` past them, also past the end of `buf`.
    fn copy(&self, buf: &mut [u8], len: &mut usize) {
        self.pieces(|piece| {
            let end = *len + piece.len();
            if let Some(out) = buf.get_mut(*len..end) {
                out.copy_from_slice(piece.as_bytes());
            }
            *len = end;
        });
    }

    fn pieces(&self, mut each: impl FnMut(&str)) {
        let (raw, bytes) = (self.raw, self.raw.as_bytes());
        let (mut start, mut at) = (0, 0);
        while let Some(&byte) = bytes.get(at) {
            let (c, next) = match byte {
                // The reader checked each reference.
                b'&' if self.mode != Mode::Cdata => match reference(from(raw, at + 1)) {
                    Ok((c, len)) => (c, at + len + 2),
                    Err(_) => (char::REPLACEMENT_CHARACTER, at + 1),
                },
                b'\r' => (
                    if self.mode == Mode::Value { ' ' } else { '\n' },
                    at + 1 + usize::from(bytes.get(at + 1) == Some(&b'\n')),
                ),
                b'\t' | b'\n' if self.mode == Mode::Value => (' ', at + 1),
                _ => {
                    at += 1;
                    continue;
                }
            };
            each(part(raw, start, at));
            each(c.encode_utf8(&mut [0; 4]));
            (start, at) = (next, next);
        }
        each(from(raw, start));
    }
}

/// The first `len` bytes of `buf`, which hold the pieces of valid text.
fn decoded(buf: &[u8], len: usize) -> Result<&str, Error> {
    let bytes = buf.get(..len).ok_or_else(|| Error::new(ErrorKind::Output, len))?;
    core::str::from_utf8(bytes).map_err(|error| Error::new(ErrorKind::Utf8, error.valid_up_to()))
}

/// Visits the tokens of one document in input order, each with its byte offset. Names, comments,
/// and instructions borrow `input`. A successful return means that the whole document is
/// well-formed. A callback can see tokens before a later error.
///
/// # Errors
///
/// The callback error or the reader error. Oversized input gives [`Limit::InputBytes`] before
/// parsing.
pub fn visit<'a>(
    input: &'a [u8],
    limits: &Limits,
    scratch: &mut [Slot],
    mut each: impl FnMut(usize, Token<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut reader = Reader::new(input, limits, scratch)?;
    while let Some((at, token)) = reader.next()? {
        each(at, token)?;
    }
    Ok(())
}

/// Reads one document with a typed decoder, which starts at [`Reader::root`]. After `decode`
/// succeeds, the reader checks the rest of the document.
///
/// # Errors
///
/// The decoder error or the reader error. Oversized input gives [`Limit::InputBytes`] before
/// parsing.
pub fn read<'a, T>(
    input: &'a [u8],
    limits: &Limits,
    scratch: &mut [Slot],
    decode: impl FnOnce(&mut Reader<'a, '_>) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut reader = Reader::new(input, limits, scratch)?;
    let value = decode(&mut reader)?;
    while reader.next()?.is_some() {}
    Ok(value)
}

/// The `Char` production of XML 1.0.
const fn is_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

/// The `NameStartChar` production of XML 1.0.
const fn is_name_start(c: char) -> bool {
    matches!(c, ':' | 'A'..='Z' | '_' | 'a'..='z' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}'
        | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}' | '\u{200c}'..='\u{200d}'
        | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}' | '\u{f900}'..='\u{fdcf}'
        | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

/// The `NameChar` production of XML 1.0.
const fn is_name_char(c: char) -> bool {
    is_name_start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

/// The length of the `Name` at the start of `text`, or zero when no name starts there.
fn name_len(text: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, c)) if is_name_start(c) => chars.find(|&(_, c)| !is_name_char(c)).map_or(text.len(), |(at, _)| at),
        _ => 0,
    }
}

/// The character of the reference whose body, after its `&`, starts `rest`, and the length of the body.
fn reference(rest: &str) -> Result<(char, usize), ErrorKind> {
    let (radix, digits) = match (rest.strip_prefix("#x"), rest.strip_prefix('#')) {
        (Some(digits), _) => (16, digits),
        (None, Some(digits)) => (10, digits),
        (None, None) => {
            let len = name_len(rest);
            if len == 0 || rest.as_bytes().get(len) != Some(&b';') {
                return Err(ErrorKind::Syntax);
            }
            let c = match part(rest, 0, len) {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "apos" => '\'',
                "quot" => '"',
                _ => return Err(ErrorKind::Entity),
            };
            return Ok((c, len));
        }
    };
    let len = digits.bytes().take_while(|&b| char::from(b).is_digit(radix)).count();
    if len == 0 || digits.as_bytes().get(len) != Some(&b';') {
        return Err(ErrorKind::Syntax);
    }
    let value = part(digits, 0, len).chars().try_fold(0_u32, |value, digit| {
        value.checked_mul(radix)?.checked_add(digit.to_digit(radix)?)
    });
    let c = value
        .and_then(char::from_u32)
        .filter(|&c| is_char(c))
        .ok_or(ErrorKind::Character)?;
    Ok((c, rest.len() - digits.len() + len))
}

/// The offset after the whitespace of XML at `at`.
fn space(text: &str, at: usize) -> usize {
    let rest = from(text, at);
    at + rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r']).len()
}

/// `text[at..]`. Each offset of the reader is at an ASCII byte or at an end of the text, so the slice exists.
fn from(text: &str, at: usize) -> &str {
    text.get(at..).unwrap_or_default()
}

/// `text[start..end]`, with the bounds of [`from`].
fn part(text: &str, start: usize, end: usize) -> &str {
    text.get(start..end).unwrap_or_default()
}
