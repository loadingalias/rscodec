use super::{Error, ErrorKind, NAME_START, holds, name_len, part};

cfg_select! {
    target_arch = "x86_64" => {
        use super::x86::{name_chars, specials};
        const BITS: u32 = 1;
    }
    all(target_arch = "aarch64", target_feature = "neon") => {
        use super::aarch64::{name_chars, specials};
        const BITS: u32 = 4;
    }
    all(target_arch = "wasm32", target_feature = "simd128") => {
        use super::wasm32::{name_chars, specials};
        const BITS: u32 = 1;
    }
    _ => {
        use super::NAME_PART;

        const BITS: u32 = 1;

        #[inline(always)]
        fn specials<const VALUE: bool>(block: &[u8; 16]) -> u64 {
            block
                .iter()
                .enumerate()
                .fold(0, |mask, (at, &byte)| mask | u64::from(special::<VALUE>(byte)) << at)
        }

        #[inline(always)]
        fn name_chars(low: u64, high: u64) -> bool {
            [low, high]
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .all(|byte| holds(NAME_PART, byte))
        }
    }
}

/// Writes one compact document and returns its byte length. Use only the returned prefix.
/// A failed write can leave bytes in the output buffer after the returned length.
///
/// ```
/// use rscodec::xml::{self, ErrorKind};
///
/// let mut out = [0; 64];
/// let len = xml::write(&mut out, |doc| doc.element("Part", |part| part.element("PartNumber", |n| n.u64(1))))?;
/// assert_eq!(&out[..len], b"<Part><PartNumber>1</PartNumber></Part>");
///
/// let error = xml::write(&mut out[..12], |doc| doc.element("Key", |key| key.text("a < b"))).unwrap_err();
/// assert_eq!((error.kind(), error.offset()), (ErrorKind::Full, 5));
/// # Ok::<(), xml::Error>(())
/// ```
///
/// # Errors
///
/// The closure's error, [`ErrorKind::Full`] for insufficient space, [`ErrorKind::Name`] for a bad
/// name, [`ErrorKind::Character`] for a character outside XML 1.0, [`ErrorKind::Duplicate`] for a
/// repeated attribute, or [`ErrorKind::Type`] for content in the wrong place. A closure that writes
/// no root element gives [`ErrorKind::Type`] at offset zero.
pub fn write(out: &mut [u8], document: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>) -> Result<usize, Error> {
    let mut writer = Writer {
        out,
        len: 0,
        reserved: 0,
        depth: 0,
        tag: None,
        root: false,
    };
    document(&mut writer)?;
    if !writer.root {
        return Err(Error::new(ErrorKind::Type, 0));
    }
    Ok(writer.len)
}

/// The cursor of [`write()`]: at the top of the document, or in an element.
#[derive(Debug)]
pub struct Writer<'w> {
    out: &'w mut [u8],
    len: usize,
    /// The bytes of the end tags of the open elements.
    reserved: usize,
    depth: usize,
    /// The offset of the start tag that still takes attributes.
    tag: Option<usize>,
    root: bool,
}

impl Writer<'_> {
    /// Writes `<?xml version="1.0" encoding="UTF-8"?>`, before the root element.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] after the start of the document, or [`ErrorKind::Full`].
    pub fn declaration(&mut self) -> Result<(), Error> {
        if self.len != 0 {
            return Err(Error::new(ErrorKind::Type, self.len));
        }
        self.put("<?xml version=\"1.0\" encoding=\"UTF-8\"?>")
    }

    /// Writes one element: its start tag, then the content that `content` writes, then its end
    /// tag, or `<name/>` when it has no content. The end tag has its room before the content.
    /// A failure restores the length from before the element.
    ///
    /// # Errors
    ///
    /// The error of `content`, or a refusal of the writer. At the top, a second root gives [`ErrorKind::Type`].
    pub fn element(&mut self, name: &str, content: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        let (start, tag) = (self.len, self.tag);
        if self.depth == 0 && self.root {
            return Err(Error::new(ErrorKind::Type, start));
        }
        let end = name.len() + 3;
        let written = self.open().and_then(|()| {
            check(name, self.len)?;
            self.put("<")?;
            self.put(name)?;
            self.reserved += end;
            self.put("")?;
            (self.depth, self.tag) = (self.depth + 1, Some(self.len));
            let written = content(self);
            (self.depth, self.reserved) = (self.depth - 1, self.reserved - end);
            written?;
            if self.tag.take().is_some() {
                self.put("/>")
            } else {
                self.put("</")?;
                self.put(name)?;
                self.put(">")
            }
        });
        if written.is_err() {
            (self.len, self.tag) = (start, tag);
        } else if self.depth == 0 {
            self.root = true;
        }
        written
    }

    /// Writes one attribute of the start tag of this element. `value` is escaped, so that a reader
    /// gives it back.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] after the content of the element starts, [`ErrorKind::Duplicate`], or a
    /// refusal of the writer.
    pub fn attribute(&mut self, name: &str, value: &str) -> Result<(), Error> {
        let tag = self.tag.ok_or_else(|| Error::new(ErrorKind::Type, self.len))?;
        check(name, self.len)?;
        // An escaped value holds no `"`, so only an attribute of this name can hold ` name="`.
        let written = self.out.get(tag..self.len).unwrap_or_default();
        let found = |at: &[u8]| at.starts_with(b" ") && at[1..].starts_with(name.as_bytes()) && at.ends_with(b"=\"");
        if written.windows(name.len() + 3).any(found) {
            return Err(Error::new(ErrorKind::Duplicate, self.len));
        }
        self.put(" ")?;
        self.put(name)?;
        self.put("=\"")?;
        self.escape::<true>(value)?;
        self.put("\"")
    }

    /// Writes character data. `text` is escaped, so that a reader gives it back.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] at the top of the document, or a refusal of the writer.
    pub fn text(&mut self, text: &str) -> Result<(), Error> {
        if self.depth == 0 {
            return Err(Error::new(ErrorKind::Type, self.len));
        }
        self.open()?;
        self.escape::<false>(text)
    }

    /// Writes the decimal digits of `value` as character data.
    ///
    /// # Errors
    ///
    /// As [`text`](Self::text).
    pub fn u64(&mut self, value: u64) -> Result<(), Error> {
        let mut digits = [0; 20];
        let mut at = digits.len();
        let mut rest = value;
        loop {
            at -= 1;
            digits[at] = b'0' + u8::try_from(rest % 10).unwrap_or_default();
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        self.text(core::str::from_utf8(&digits[at..]).unwrap_or_default())
    }

    /// Ends the open start tag before content.
    fn open(&mut self) -> Result<(), Error> {
        if self.tag.take().is_some() {
            self.put(">")
        } else {
            Ok(())
        }
    }

    /// Writes `text` with each byte that a reader would change escaped. A `VALUE` is an attribute value.
    fn escape<const VALUE: bool>(&mut self, text: &str) -> Result<(), Error> {
        let bytes = text.as_bytes();
        let (mut start, mut at) = (0, 0);
        loop {
            at = next_special::<VALUE>(bytes, at);
            let Some(&byte) = bytes.get(at) else {
                return self.put(part(text, start, at));
            };
            let escape = match byte {
                b'<' => "&lt;",
                b'&' => "&amp;",
                b'>' => "&gt;",
                b'"' => "&quot;",
                b'\r' => "&#13;",
                b'\t' => "&#9;",
                b'\n' => "&#10;",
                // A character from U+F000 that is not U+FFFE or U+FFFF.
                0xef if !matches!(bytes.get(at + 1..at + 3), Some([0xbf, 0xbe | 0xbf])) => {
                    at += 1;
                    continue;
                }
                _ => {
                    self.put(part(text, start, at))?;
                    return Err(Error::new(ErrorKind::Character, self.len));
                }
            };
            self.put(part(text, start, at))?;
            self.put(escape)?;
            (start, at) = (at + 1, at + 1);
        }
    }

    /// Appends `text` when it fits before the room of the open end tags.
    #[inline(always)]
    fn put(&mut self, text: &str) -> Result<(), Error> {
        let end = self.len + text.len();
        let room = self.out.len() - self.reserved.min(self.out.len());
        let out = self.out.get_mut(self.len..end).filter(|_| end <= room);
        copy(
            out.ok_or_else(|| Error::new(ErrorKind::Full, self.len))?,
            text.as_bytes(),
        );
        self.len = end;
        Ok(())
    }
}

/// Whether the writer escapes, refuses, or checks `byte` in text, or in an attribute value when `VALUE`: `<`,
/// `&`, `>`, carriage return, each other control byte, and 0xef, the first byte of U+FFFE and U+FFFF. A value
/// also has `"`, tab, and line feed. The other bytes of a `&str` are characters of XML.
pub(super) const fn special<const VALUE: bool>(byte: u8) -> bool {
    match byte {
        b'<' | b'&' | b'>' | b'\r' | 0xef => true,
        b'"' | b'\t' | b'\n' => VALUE,
        ..0x20 => true,
        _ => false,
    }
}

/// The offset of the first byte of `text` from `at` for which [`special`] holds, or the length of `text`.
#[inline(always)]
fn next_special<const VALUE: bool>(text: &[u8], mut at: usize) -> usize {
    while let Some(block) = text.get(at..).and_then(<[u8]>::first_chunk::<16>) {
        let mask = specials::<VALUE>(block);
        if mask != 0 {
            return at + (mask.trailing_zeros() / BITS) as usize;
        }
        at += 16;
    }
    // The last 16 bytes of a longer text hold the rest after bytes that the loop tested.
    match text.last_chunk::<16>() {
        Some(block) if at < text.len() => {
            let tested = u32::try_from(at + 16 - text.len()).unwrap_or_default();
            let mask = specials::<VALUE>(block) >> (tested * BITS);
            if mask == 0 {
                text.len()
            } else {
                at + (mask.trailing_zeros() / BITS) as usize
            }
        }
        _ => {
            at + text[at..]
                .iter()
                .position(|&byte| special::<VALUE>(byte))
                .unwrap_or(text.len() - at)
        }
    }
}

/// Copies `src` to `dest` of the same length. A name or a text of a request is short, and a call of `memcpy`
/// for each one took more time than its copy. Two moves of a fixed size, which can overlap, copy each length to 32.
#[inline(always)]
fn copy(dest: &mut [u8], src: &[u8]) {
    match src.len() {
        16..=32 => copy_ends::<16>(dest, src),
        8..16 => copy_ends::<8>(dest, src),
        4..8 => copy_ends::<4>(dest, src),
        len @ 1..4 => {
            for at in [0, len / 2, len - 1] {
                dest[at] = src[at];
            }
        }
        0 => {}
        _ => dest.copy_from_slice(src),
    }
}

/// Copies the first and the last `N` bytes of `src`, which has `N` to `2 * N` bytes, to `dest`.
#[inline(always)]
fn copy_ends<const N: usize>(dest: &mut [u8], src: &[u8]) {
    if let (Some(first), Some(last)) = (src.first_chunk::<N>(), src.last_chunk::<N>()) {
        if let Some(head) = dest.first_chunk_mut::<N>() {
            *head = *first;
        }
        if let Some(tail) = dest.last_chunk_mut::<N>() {
            *tail = *last;
        }
    }
}

/// A refusal of a name that is not a `Name` of XML 1.0.
#[inline(always)]
fn check(name: &str, at: usize) -> Result<(), Error> {
    let bytes = name.as_bytes();
    // A name of ASCII bytes with no colon passes in blocks of 16. Another name takes the check of each character.
    let ascii = bytes.first().is_some_and(|&first| holds(NAME_START, first))
        && bytes.chunks(16).all(|block| {
            let (low, high) = words(block);
            name_chars(low, high)
        });
    if ascii || !name.is_empty() && name_len(name) == name.len() {
        Ok(())
    } else {
        Err(Error::new(ErrorKind::Name, at))
    }
}

/// The bytes of `block`, which has 1 to 16 bytes, in two words, then `a`, an ASCII `NameChar`. Loads that can
/// overlap fill each word, so no byte goes through memory.
#[inline(always)]
fn words(block: &[u8]) -> (u64, u64) {
    const PAD: u64 = u64::from_ne_bytes([b'a'; 8]);
    let len = block.len();
    let bits = |count: usize| u32::try_from(8 * count).unwrap_or(u32::MAX);
    if let (Some(first), Some(last)) = (block.first_chunk::<8>(), block.last_chunk::<8>()) {
        let last = u64::from_le_bytes(*last).unbounded_shr(bits(16 - len));
        (u64::from_le_bytes(*first), last | PAD.unbounded_shl(bits(len - 8)))
    } else if let (Some(first), Some(last)) = (block.first_chunk::<4>(), block.last_chunk::<4>()) {
        let (first, last) = (u32::from_le_bytes(*first), u32::from_le_bytes(*last));
        (
            u64::from(first) | u64::from(last) << bits(len - 4) | PAD.unbounded_shl(bits(len)),
            PAD,
        )
    } else {
        let low = block.iter().rev().fold(0, |word, &byte| word << 8 | u64::from(byte));
        (low | PAD.unbounded_shl(bits(len)), PAD)
    }
}
