//! A bounded reader and writer of XML 1.0 documents, for caller-owned storage.
//!
//! [`visit`] gives each token of one document with its offset. [`read`] walks its elements by name, and [`read_secret`]
//! also takes a secret text. A [`Session`] gives the tokens of a document that arrives in pieces. [`write()`] writes a
//! compact document in UTF-8, and a [`WriteSession`] writes it in pieces. None allocates.
//!
//! The reader checks the DTD. It expands entities and supplies default attributes within [`Limits`]. It does no I/O:
//! only the [`External`] callback of the caller gives the bytes of an external entity or of the external subset. It does
//! no validation against a DTD.
//!
//! The reader resolves namespaces as Namespaces in XML 1.0 (Third Edition) requires. Each element and attribute [`Name`]
//! keeps the name as written and gives its namespace URI. The writer applies the same rules. A prefix with no
//! declaration in scope gives [`ErrorKind::Prefix`].
//!
//! The reader accepts UTF-8, UTF-16, US-ASCII, ISO-8859-1 through 11 and 13 through 16, and windows-1250 through 1258.
//! Conversion to UTF-8 needs at most three times the input length in caller storage. UTF-8 needs no conversion.
//! A DTD rewrite needs additional space for the UTF-8 document, each rewritten string, and each external entity.
//! The converted document and the document with rewrites must each fit in `u32::MAX` bytes. These sizes do not apply to
//! a [`Session`], which holds the longest token, the names of the open elements, and the DOCTYPE.

#[cfg(target_arch = "aarch64")]
mod aarch64;
mod encoding;
mod error;
mod kernel;
mod reader;
#[cfg(test)]
mod tests;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod wasm32;
mod write;
#[cfg(target_arch = "x86_64")]
mod x86;

pub use error::{Error, ErrorKind, Limit};
pub use reader::{Children, Element, ExternalId, Reader, Session};
pub use write::{WriteSession, Writer, write};

use crate::cpu::Timing;

/// Resource limits for one document. Set the limits for the input you accept.
/// Exceeding a limit gives [`ErrorKind::Limit`] with its offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// The bytes of the input.
    pub input_bytes_max: u32,
    /// The elements that are open at one time. The root element has depth 1.
    pub depth_max: u16,
    /// The bytes of one element name, attribute name, entity name, or instruction target. A name in a DTD has at most
    /// 512 MiB.
    pub name_bytes_max: u32,
    /// The attributes of one tag.
    pub attributes_max: u16,
    /// The bytes of one text, attribute value, CDATA section, comment, or instruction, as written.
    pub text_bytes_max: u32,
    /// The namespace declarations in scope at one time: the `xmlns` attributes of the open elements.
    pub bindings_max: u16,
    /// The sum of the UTF-8 bytes of each replacement at each level, each default supplied, and the external subset.
    /// An empty replacement costs one byte.
    pub expansion_bytes_max: u32,
    /// The number of entities open at one time. The first reference has depth 1. The external subset is one open
    /// entity while the reader reads it.
    pub entity_depth_max: u16,
}

/// The callback that gives the bytes of an external entity or of the external subset. The reader copies the bytes
/// into its buffer in UTF-8 before the callback runs again, and charges them to [`Limits::expansion_bytes_max`].
/// `None` gives no data. An identifier that the document does not use needs none, and a reference that needs the
/// data gives [`ErrorKind::External`].
pub type External<'s> = dyn FnMut(ExternalId<'_>) -> Option<&'s [u8]> + 's;

/// Reader storage. Lend one slot for each open element, for each attribute of one tag, and for each namespace
/// declaration in scope. Count default attributes too. Initialize each slot with [`Slot::EMPTY`].
/// A DTD also needs two slots for each entity, each declared attribute, and each element with an attribute list.
/// Reserve the smaller of the entity count and [`Limits::entity_depth_max`] for expansion. Each nested content group
/// can reuse a slot for a tag. With an [`External`] callback, each external parsed entity needs a third slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// The offset of a name in the text.
    at: u32,
    /// The length of the name.
    len: u32,
    /// The length of the prefix of the name, or 0 for a name with no prefix.
    prefix: u32,
    /// Start of a value, or the declaration index of a default attribute during replay.
    start: u32,
    /// End of the value, or the number of declarations in scope before an element.
    end: u32,
    /// A namespace link and the flags for plain and default values. The slots of a DTD use each field in their own way.
    link: u32,
}

impl Slot {
    /// A slot to fill an array of slots.
    pub const EMPTY: Self = Self {
        at: 0,
        len: 0,
        prefix: 0,
        start: 0,
        end: 0,
        link: 0,
    };
}

/// One token of a document, in input order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// The name of a start tag or of an empty-element tag. The attributes of the tag follow it.
    Start(Name<'a>),
    /// One attribute of the tag before it: its name and its value. A namespace declaration is an attribute too.
    Attribute(Name<'a>, Text<'a>),
    /// The end of the element with this name: its end tag, or the end of its empty-element tag.
    End(Name<'a>),
    /// Character data between tags.
    Text(Text<'a>),
    /// The content of a CDATA section.
    Cdata(Text<'a>),
    /// The content of a comment, as written.
    Comment(&'a str),
    /// The target and the data of a processing instruction, as written.
    Instruction(&'a str, &'a str),
}

/// The name of an element or an attribute, as written, and its namespace.
///
/// A name with no prefix is in the default namespace for an element, and in no namespace for an attribute. The prefix
/// `xml` is in `http://www.w3.org/XML/1998/namespace`. A namespace declaration, `xmlns` or `xmlns:p`, is in
/// `http://www.w3.org/2000/xmlns/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name<'a> {
    written: &'a str,
    /// The namespace URI as written, or empty for no namespace: a declaration cannot bind a prefix to an empty URI.
    namespace: &'a str,
    /// The length of the prefix, or 0 for a name with no prefix.
    prefix: u32,
    /// Whether decoding leaves `namespace` as written.
    plain: bool,
}

impl<'a> Name<'a> {
    /// The name as written: the prefix, a colon, and the local part, or the local part alone.
    #[must_use]
    pub const fn as_str(&self) -> &'a str {
        self.written
    }

    /// The prefix, or `None` for a name with no prefix.
    #[must_use]
    pub fn prefix(&self) -> Option<&'a str> {
        (self.prefix != 0).then(|| part(self.written, 0, self.prefix as usize))
    }

    /// The local part: the name after its prefix and colon.
    #[must_use]
    pub fn local(&self) -> &'a str {
        if self.prefix == 0 {
            self.written
        } else {
            from(self.written, self.prefix as usize + 1)
        }
    }

    /// The namespace URI, or `None` for a name in no namespace. [`Text::decode`] gives its characters.
    #[must_use]
    pub const fn namespace(&self) -> Option<Text<'a>> {
        if self.namespace.is_empty() {
            None
        } else {
            Some(Text {
                raw: self.namespace,
                mode: Mode::Value,
                plain: self.plain,
            })
        }
    }

    /// Whether the name has the namespace URI `namespace` and the local part `local`. An empty `namespace` matches
    /// a name in no namespace. The URI compares by its decoded characters, with no buffer.
    #[must_use]
    pub fn is(&self, namespace: &str, local: &str) -> bool {
        let uri = Text {
            raw: self.namespace,
            mode: Mode::Value,
            plain: self.plain,
        };
        self.local() == local && uri.is(namespace)
    }
}

/// Character data or an attribute value, as written. [`Text::decode`] gives its characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text<'a> {
    raw: &'a str,
    mode: Mode,
    /// Whether decoding leaves `raw` as it is. The reader finds it in its scan.
    plain: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Character data: references, and line ends.
    Data,
    /// The declaration already normalized physical line ends. A character reference can introduce a CR.
    Replacement,
    /// An attribute value: also each whitespace character becomes a space.
    Value,
    /// A CDATA section: only line ends.
    Cdata,
}

impl<'a> Text<'a> {
    /// The UTF-8 spelling of the text. A DTD rewrite gives the normalized value.
    #[must_use]
    pub const fn raw(&self) -> &'a str {
        self.raw
    }

    /// The characters of the text. Each reference gives its character, and each line end gives one
    /// line feed. In an attribute value, each whitespace character as written gives one space.
    /// Unchanged text borrows its UTF-8 spelling from the input or reader buffer. Other text decodes into `buf`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Output`] when `buf` is too short. Its offset is the length of the decoded text.
    pub fn decode<'b>(&self, buf: &'b mut [u8]) -> Result<&'b str, Error>
    where
        'a: 'b,
    {
        if self.plain {
            return Ok(self.raw);
        }
        let mut len = 0;
        self.copy(buf, &mut len);
        decoded(buf, len)
    }

    /// The text `raw` in `mode`, for a caller whose scan did not find whether it is plain.
    fn new(raw: &'a str, mode: Mode) -> Self {
        let (value, data) = (mode == Mode::Value, mode != Mode::Cdata);
        let plain = !raw
            .bytes()
            .any(|b| b == b'\r' || data && b == b'&' || value && matches!(b, b'\t' | b'\n'));
        Self { raw, mode, plain }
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
        if self.plain {
            each(self.raw);
            return;
        }
        let (mut start, mut at) = (0, 0);
        while at < self.raw.len() {
            if let Some((c, next)) = self.change(at) {
                each(part(self.raw, start, at));
                each(c.encode_utf8(&mut [0; 4]));
                (start, at) = (next, next);
            } else {
                at += 1;
            }
        }
        each(from(self.raw, start));
    }

    /// The character that decoding gives for the form at `at`, and the offset after the form. `None` when decoding
    /// keeps the byte at `at`.
    #[inline(always)]
    fn change(&self, at: usize) -> Option<(char, usize)> {
        let bytes = self.raw.as_bytes();
        Some(match *bytes.get(at)? {
            // The reader checked each reference.
            b'&' if self.mode != Mode::Cdata => match reference(from(self.raw, at + 1)) {
                Ok((c, len)) => (c, at + len + 2),
                Err(_) => (char::REPLACEMENT_CHARACTER, at + 1),
            },
            b'\r' if self.mode != Mode::Replacement => (
                if self.mode == Mode::Value { ' ' } else { '\n' },
                at + 1 + usize::from(bytes.get(at + 1) == Some(&b'\n')),
            ),
            b'\t' | b'\n' if self.mode == Mode::Value => (' ', at + 1),
            _ => return None,
        })
    }

    /// The decoded characters.
    fn chars(&self) -> impl Iterator<Item = char> {
        let mut at = 0;
        core::iter::from_fn(move || {
            let (c, next) = self
                .change(at)
                .or_else(|| from(self.raw, at).chars().next().map(|c| (c, at + c.len_utf8())))?;
            at = next;
            Some(c)
        })
    }

    /// Whether the decoded characters are `chars`.
    fn is(&self, chars: &str) -> bool {
        if self.plain {
            self.raw == chars
        } else {
            self.chars().eq(chars.chars())
        }
    }

    /// Whether the decoded characters of both texts are the same.
    fn same(&self, other: &Self) -> bool {
        if self.plain {
            other.is(self.raw)
        } else if other.plain {
            self.is(other.raw)
        } else {
            self.chars().eq(other.chars())
        }
    }
}

/// The first `len` bytes of `buf`, which hold the pieces of valid text.
fn decoded(buf: &[u8], len: usize) -> Result<&str, Error> {
    let bytes = buf.get(..len).ok_or_else(|| Error::new(ErrorKind::Output, len))?;
    core::str::from_utf8(bytes).map_err(|error| Error::new(ErrorKind::Utf8, error.valid_up_to()))
}

/// Visits each token of one document with its byte offset. Tokens borrow `input` or the caller's `buf`.
/// An entity gives the offset of its outermost reference. Default attributes follow written attributes in
/// declaration order at the offset of the start tag. A callback can see tokens before a later error.
/// `external` gives the bytes of each external entity, and `None` reads no external data.
///
/// # Errors
///
/// The callback error or the reader error. Oversized input gives [`Limit::InputBytes`] before parsing,
/// and a short `buf` gives [`ErrorKind::Buffer`] during conversion, a DTD rewrite, or the copy of an external entity.
pub fn visit<'a>(
    input: &'a [u8],
    limits: &Limits,
    scratch: &mut [Slot],
    buf: &'a mut [u8],
    external: Option<&mut External<'_>>,
    mut each: impl FnMut(usize, Token<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    // The reader has one lifetime for the callback, for its data, and for the scratch.
    let mut external = external.map(|external| move |id: ExternalId<'_>| external(id));
    let external = external.as_mut().map(|external| external as &mut External<'_>);
    let mut reader = Reader::new(input, buf, kernel::Kernel::of_cpu(), limits, scratch, external)?;
    while let Some((at, token)) = reader.next()? {
        each(at, token)?;
        if reader.direct() {
            while let Some((at, token)) = reader.step()? {
                each(at, token)?;
            }
            break;
        }
    }
    Ok(())
}

/// Reads one document with a typed decoder, which starts at [`Reader::root`]. After `decode`
/// succeeds, the reader checks the rest of the document. As for [`visit`], `buf` holds the conversion
/// to UTF-8, any text that the reader rewrites for the DTD, and each external entity that `external` gives.
///
/// # Errors
///
/// The decoder error or the reader error. Oversized input gives [`Limit::InputBytes`] before parsing,
/// and a short `buf` gives [`ErrorKind::Buffer`] during conversion, a DTD rewrite, or the copy of an external entity.
pub fn read<'a, T>(
    input: &'a [u8],
    limits: &Limits,
    scratch: &mut [Slot],
    buf: &'a mut [u8],
    external: Option<&mut External<'_>>,
    decode: impl FnOnce(&mut Reader<'a, '_>) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut external = external.map(|external| move |id: ExternalId<'_>| external(id));
    let external = external.as_mut().map(|external| external as &mut External<'_>);
    let mut reader = Reader::new(input, buf, kernel::Kernel::of_cpu(), limits, scratch, external)?;
    let value = decode(&mut reader)?;
    while reader.next()?.is_some() {}
    Ok(value)
}

/// [`read`] for a decoder that takes a secret text with [`Element::text_secret`], inside [`with_dit`](crate::with_dit).
/// No branch and no address depends on the printable ASCII characters of that text. The rest of the document is public,
/// and so are the place and the length of each secret text.
///
/// Each other call reads its text as public data. So take each secret text with [`Element::text_secret`], also one that
/// the decoder does not need. The reader uses the portable kernel, so it is slower than [`read`].
///
/// It takes no `buf` and no callback for external data, so it writes no copy of a secret text.
///
/// # Errors
///
/// As [`read`]. A document that needs a conversion to UTF-8 or a DTD rewrite gives [`ErrorKind::Buffer`].
pub fn read_secret<'a, T>(
    dit: &crate::Dit,
    input: &'a [u8],
    limits: &Limits,
    scratch: &mut [Slot],
    decode: impl FnOnce(&mut Reader<'a, '_>) -> Result<T, Error>,
) -> Result<T, Error> {
    dit.renew();
    let mut reader = Reader::new(input, &mut [], kernel::Kernel::Portable, limits, scratch, None)?;
    reader.timing = Timing::Secret;
    let value = decode(&mut reader)?;
    while reader.next()?.is_some() {}
    Ok(value)
}

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// Whether Namespaces in XML 1.0 refuses a declaration of `prefix`, empty for the default namespace. `is` compares
/// the URI of the declaration.
#[inline(always)]
fn reserved(prefix: &[u8], is: impl Fn(&str) -> bool) -> bool {
    match prefix {
        b"xmlns" => true,
        b"xml" => !is(XML_NAMESPACE),
        _ => is(XML_NAMESPACE) || is(XMLNS_NAMESPACE) || !prefix.is_empty() && is(""),
    }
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

/// A set of ASCII bytes, one bit for each byte.
const fn ascii(ranges: &[(u8, u8)]) -> u128 {
    let (mut set, mut index) = (0, 0);
    while index < ranges.len() {
        let (mut byte, last) = ranges[index];
        while byte <= last {
            set |= 1 << byte;
            byte += 1;
        }
        index += 1;
    }
    set
}

/// The ASCII bytes of `NameStartChar`.
const NAME_START: u128 = ascii(&[(b':', b':'), (b'A', b'Z'), (b'_', b'_'), (b'a', b'z')]);

/// The ASCII bytes of `NameChar`.
const NAME_CHAR: u128 = NAME_START | ascii(&[(b'-', b'.'), (b'0', b'9')]);

/// The ASCII bytes of `NameChar` other than the colon, which ends each part of a `QName` of Namespaces in XML 1.0.
const NAME_PART: u128 = NAME_CHAR & !(1 << b':');

/// Whether the ASCII byte set `set` holds `byte`. It holds no byte outside ASCII.
const fn holds(set: u128, byte: u8) -> bool {
    set.unbounded_shr(byte as u32) & 1 != 0
}

/// The length of the `Name` at the start of `text`, or zero when no name starts there.
fn name_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    match bytes.first() {
        Some(&byte) if holds(NAME_START, byte) => name_rest(
            text,
            bytes
                .iter()
                .position(|&byte| !holds(NAME_CHAR, byte))
                .unwrap_or(bytes.len()),
        ),
        _ if text.chars().next().is_some_and(is_name_start) => name_rest(text, 0),
        _ => 0,
    }
}

/// The length of the `Name` at the start of `text`, which starts with a `NameStartChar`. Its first `ascii` bytes are
/// ASCII `NameChar` bytes, and the byte after them is not one, or it is a colon.
fn name_rest(text: &str, ascii: usize) -> usize {
    if text
        .as_bytes()
        .get(ascii)
        .is_none_or(|&byte| byte.is_ascii() && byte != b':')
    {
        return ascii;
    }
    // A colon or a character outside ASCII continues the name, and the scan checks each character after it.
    let rest = from(text, ascii);
    ascii
        + rest
            .char_indices()
            .find(|&(_, c)| !is_name_char(c))
            .map_or(rest.len(), |(at, _)| at)
}

const PREDEFINED: [(&str, char); 5] = [
    ("quot;", '"'),
    ("amp;", '&'),
    ("lt;", '<'),
    ("gt;", '>'),
    ("apos;", '\''),
];

/// The character of the reference whose body, after its `&`, starts `rest`, and the length of the body.
fn reference(rest: &str) -> Result<(char, usize), ErrorKind> {
    for (body, c) in PREDEFINED {
        if rest.starts_with(body) {
            return Ok((c, body.len() - 1));
        }
    }
    let (radix, digits) = match (rest.strip_prefix("#x"), rest.strip_prefix('#')) {
        (Some(digits), _) => (16, digits),
        (None, Some(digits)) => (10, digits),
        (None, None) => {
            let len = name_len(rest);
            if len == 0 || rest.as_bytes().get(len) != Some(&b';') {
                return Err(ErrorKind::Syntax);
            }
            return Err(ErrorKind::Entity);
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
fn space(text: &str, mut at: usize) -> usize {
    while matches!(text.as_bytes().get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

/// `text[at..]`. Each offset of the reader is at an ASCII byte or at an end of the text, so the slice exists.
fn from(text: &str, at: usize) -> &str {
    text.get(at..).unwrap_or_default()
}

/// `text[start..end]`, with the bounds of [`from`].
fn part(text: &str, start: usize, end: usize) -> &str {
    text.get(start..end).unwrap_or_default()
}
