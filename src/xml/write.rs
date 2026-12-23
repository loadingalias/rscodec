mod session;

use core::{fmt::NumBuffer, iter};

use super::{Error, ErrorKind, NAME_START, holds, name_len, part, reserved};
use session::Before;
pub use session::WriteSession;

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
        fn name_chars(block: &[u8; 16]) -> bool {
            block.iter().all(|&byte| holds(NAME_PART, byte))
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
/// The closure's error, [`ErrorKind::Full`] for insufficient space, [`ErrorKind::Name`] for a bad name,
/// [`ErrorKind::Character`] for a character outside XML 1.0, [`ErrorKind::Duplicate`] for a repeated attribute,
/// [`ErrorKind::Prefix`] for a prefix with no declaration in scope, [`ErrorKind::Binding`] for a refused declaration,
/// or [`ErrorKind::Type`] for content in the wrong place. A closure that writes no root element gives
/// [`ErrorKind::Type`] at offset zero.
pub fn write(out: &mut [u8], document: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>) -> Result<usize, Error> {
    let tag = Tag {
        prefix: "",
        start: 0,
        end: 1,
        first: [0; CLASSES],
        outer: Outer::Before(&Before::NOTHING),
    };
    let mut writer = Writer {
        out,
        len: 0,
        place: Place::Top,
        tag,
    };
    document(&mut writer)?;
    if writer.place != Place::End {
        return Err(Error::new(ErrorKind::Type, 0));
    }
    Ok(writer.len)
}

/// The cursor of [`write()`] and of [`WriteSession::write`]: at the top of the document, or in an element.
/// After a failed call, the writer is as it was before the call.
#[derive(Debug)]
pub struct Writer<'w> {
    /// The output, up to the room for the end tags of the open elements.
    out: &'w mut [u8],
    len: usize,
    place: Place,
    tag: Tag<'w>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Before the root element.
    Top,
    /// In a start tag. When `unchecked`, its end must check its names.
    Tag { unchecked: bool },
    /// In an element, after its start tag.
    Content,
    /// After the root element.
    End,
}

/// The start tag of an open element. Each writer holds the tag of its element and borrows the tag around it, so the
/// namespaces in scope need no storage.
#[derive(Debug)]
struct Tag<'w> {
    prefix: &'w str,
    start: usize,
    /// The offset after the name.
    end: usize,
    /// The first attribute of each class of local parts: its offset from `end`, plus one. Zero is none.
    first: [u16; CLASSES],
    outer: Outer<'w>,
}

/// The start tag around a start tag, or what is before the output of the call.
#[derive(Clone, Copy, Debug)]
enum Outer<'w> {
    Tag(&'w Tag<'w>),
    Before(&'w Before<'w>),
}

const CLASSES: usize = 64;

impl Writer<'_> {
    /// Writes `<?xml version="1.0" encoding="UTF-8"?>`, before the root element.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] after the start of the document, or [`ErrorKind::Full`].
    pub fn declaration(&mut self) -> Result<(), Error> {
        if (self.before().len, self.len) != (0, 0) {
            return Err(self.error(ErrorKind::Type, self.len));
        }
        self.put(b"", "<?xml version=\"1.0\" encoding=\"UTF-8\"?>", b"")
    }

    /// Writes one element: its start tag, then the content that `content` writes, then its end
    /// tag, or `<name/>` when it has no content. The end tag has its room before the content.
    ///
    /// # Errors
    ///
    /// The error of `content`, or a refusal of the writer. At the top, a second root gives [`ErrorKind::Type`].
    pub fn element(
        &mut self,
        name: &str,
        content: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.attempt(|parent| {
            let top = parent.place == Place::Top;
            let (len, empty) = parent.start(name, |element| {
                content(element)?;
                Ok((element.len, element.checked()?))
            })?;
            parent.len = len;
            if top {
                parent.place = Place::End;
            }
            if empty {
                parent.put(b"/>", "", b"")
            } else {
                parent.put(b"</", name, b">")
            }
        })
    }

    /// Starts an element after the start tag around it, and runs `write` in it. Its output leaves the room for its end
    /// tag.
    #[inline(always)]
    fn start<T>(&mut self, name: &str, write: impl FnOnce(&mut Writer<'_>) -> Result<T, Error>) -> Result<T, Error> {
        if self.place != Place::Top {
            self.open()?;
        }
        let start = self.len;
        let (prefix, _) = self.check(name)?;
        let unchecked = !self.binds(prefix);
        self.put(b"<", name, b"")?;
        let end = self.len;
        let room = self.out.len().checked_sub(name.len() + 3).filter(|&room| end <= room);
        let room = room.ok_or_else(|| self.error(ErrorKind::Full, end))?;
        write(&mut Writer {
            out: &mut self.out[..room],
            len: end,
            place: Place::Tag { unchecked },
            tag: Tag {
                prefix,
                start,
                end,
                first: [0; CLASSES],
                outer: Outer::Tag(&self.tag),
            },
        })
    }

    /// Writes one attribute of the start tag of this element. `value` is escaped, so that a reader
    /// gives it back.
    ///
    /// The name `xmlns:p` declares the prefix `p` for this element and its content, and `xmlns` declares the default
    /// namespace. A declaration can follow the names that it binds, so the end of the start tag gives
    /// [`ErrorKind::Prefix`] for a prefix with no declaration in scope. It gives [`ErrorKind::Duplicate`] for two
    /// attributes with one namespace and local part.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] after the content of the element starts, [`ErrorKind::Duplicate`],
    /// [`ErrorKind::Binding`], or a refusal of the writer.
    pub fn attribute(&mut self, name: &str, value: &str) -> Result<(), Error> {
        self.attempt(|writer| {
            let at = writer.len;
            let Place::Tag { mut unchecked } = writer.place else {
                return Err(writer.error(ErrorKind::Type, at));
            };
            let (prefix, local) = writer.check(name)?;
            let class = class(local.as_bytes());
            for (_, earlier) in writer.attributes(writer.tag.end, writer.tag.first[class]) {
                if earlier == name.as_bytes() {
                    return Err(writer.error(ErrorKind::Duplicate, at));
                }
                // Two prefixes can have one namespace.
                unchecked |= earlier.ends_with(local.as_bytes());
            }
            if let ("xmlns", declared) | (declared @ "", "xmlns") = (prefix, local)
                && reserved(declared.as_bytes(), |uri| value == uri)
            {
                return Err(writer.error(ErrorKind::Binding, at));
            }
            unchecked |= prefix != "xmlns" && !writer.binds(prefix);
            // The first attribute often declares the prefix of its element. Then no name is open.
            unchecked &= (prefix, local, at) != ("xmlns", writer.tag.prefix, writer.tag.end);
            writer.place = Place::Tag { unchecked };
            let Tag { end, first, .. } = &mut writer.tag;
            if first[class] == 0 {
                // An attribute past the range of the table counts from the first attribute.
                first[class] = u16::try_from(at - *end + 1).unwrap_or(1);
            }
            writer.put(b" ", name, b"=\"")?;
            writer.escape::<true>(value)?;
            writer.put(b"\"", "", b"")
        })
    }

    /// Writes character data. `text` is escaped, so that a reader gives it back.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] at the top of the document, or a refusal of the writer.
    pub fn text(&mut self, text: &str) -> Result<(), Error> {
        self.attempt(|writer| {
            writer.open()?;
            writer.escape::<false>(text)
        })
    }

    /// Writes the decimal digits of `value` as character data.
    ///
    /// # Errors
    ///
    /// As [`text`](Self::text).
    pub fn u64(&mut self, value: u64) -> Result<(), Error> {
        self.text(value.format_into(&mut NumBuffer::new()))
    }

    /// Runs `write`, and restores the length and the place after a failure. A class can keep the offset of the failed
    /// attribute: each later attribute starts there or after it.
    #[inline(always)]
    fn attempt(&mut self, write: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        let before = (self.len, self.place);
        let written = write(self);
        if written.is_err() {
            (self.len, self.place) = before;
        }
        written
    }

    /// Ends the open start tag before content.
    #[inline(always)]
    fn open(&mut self) -> Result<(), Error> {
        match self.place {
            Place::Content => Ok(()),
            Place::Tag { .. } => {
                self.checked()?;
                self.put(b">", "", b"")?;
                self.place = Place::Content;
                Ok(())
            }
            Place::Top | Place::End => Err(self.error(ErrorKind::Type, self.len)),
        }
    }

    /// Whether the start tag is open, after the check of its names.
    #[inline(always)]
    fn checked(&self) -> Result<bool, Error> {
        if self.place == (Place::Tag { unchecked: true }) {
            self.names()?;
        }
        Ok(matches!(self.place, Place::Tag { .. }))
    }

    /// Refuses a name of the start tag whose prefix has no declaration in scope, then a repeated expanded name.
    #[inline(never)]
    fn names(&self) -> Result<(), Error> {
        let Tag { start, end, .. } = self.tag;
        if let Some((prefix, _)) = self.out[start + 1..end].split_once(|&byte| byte == b':')
            && prefix != b"xml"
            && self.uri(prefix).is_none()
        {
            return Err(self.error(ErrorKind::Prefix, start));
        }
        let mut repeated = Ok(());
        for (at, name) in self.attributes(end, 1) {
            let Some((uri, local)) = self.expanded(name) else {
                continue;
            };
            if uri.is_none() {
                return Err(self.error(ErrorKind::Prefix, at));
            }
            let mut earlier = self
                .attributes(end, self.tag.first[class(local)])
                .take_while(|&(earlier, _)| earlier < at);
            if repeated.is_ok() && earlier.any(|(_, name)| self.expanded(name) == Some((uri, local))) {
                repeated = Err(self.error(ErrorKind::Duplicate, at));
            }
        }
        repeated
    }

    /// The URI, `None` with no declaration in scope, and the local part of an attribute name with a prefix. The
    /// prefixes `xml` and `xmlns` need no declaration, and no other prefix has their URIs.
    fn expanded<'n>(&'n self, name: &'n [u8]) -> Option<(Option<&'n [u8]>, &'n [u8])> {
        let (prefix, local) = name.split_once(|&byte| byte == b':')?;
        let uri = || self.uri(prefix).map(|uri| &uri[..quote(uri, 0)]);
        (!matches!(prefix, b"xml" | b"xmlns")).then(|| (uri(), local))
    }

    /// Whether a name with `prefix` needs no declaration on its own tag.
    #[inline(always)]
    fn binds(&self, prefix: &str) -> bool {
        matches!(prefix, "" | "xml") || prefix == self.tag.prefix || self.uri(prefix.as_bytes()).is_some()
    }

    /// The text from the URI of the innermost declaration of `prefix` in scope.
    fn uri(&self, prefix: &[u8]) -> Option<&[u8]> {
        let class = class(prefix);
        let mut tag = &self.tag;
        loop {
            if tag.first[class] != 0 {
                let mut names = self.attributes(tag.end, tag.first[class]);
                if let Some((at, _)) = names.find(|(_, name)| name.strip_prefix(b"xmlns:") == Some(prefix)) {
                    return Some(&self.out[at + prefix.len() + 9..self.len]);
                }
            }
            match tag.outer {
                Outer::Tag(outer) => tag = outer,
                Outer::Before(before) => return before.uri(prefix),
            }
        }
    }

    /// The offset and the name of each attribute of the start tag whose name ends at `end`, from `first` in the form of
    /// [`Tag::first`].
    #[inline(always)]
    fn attributes(&self, end: usize, first: u16) -> impl Iterator<Item = (usize, &[u8])> {
        // For no attribute, the offset is in the name, where no space is.
        attributes(&self.out[..self.len], end + usize::from(first) - 1)
    }

    /// Writes `text` with each byte that a reader would change escaped. A `VALUE` is an attribute value.
    fn escape<const VALUE: bool>(&mut self, text: &str) -> Result<(), Error> {
        let bytes = text.as_bytes();
        let (mut start, mut at) = (0, 0);
        loop {
            at = next_special::<VALUE>(bytes, at);
            let Some(&byte) = bytes.get(at) else {
                return self.put(b"", part(text, start, at), b"");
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
                    self.put(b"", part(text, start, at), b"")?;
                    return Err(self.error(ErrorKind::Character, self.len));
                }
            };
            self.put(b"", part(text, start, at), b"")?;
            self.put(b"", escape, b"")?;
            (start, at) = (at + 1, at + 1);
        }
    }

    /// Appends `before`, `text`, and `after` when they fit.
    #[inline(always)]
    fn put<const B: usize, const A: usize>(
        &mut self,
        before: &[u8; B],
        text: &str,
        after: &[u8; A],
    ) -> Result<(), Error> {
        let len = self.len + (B + A) + text.len();
        let Some(out) = self.out.get_mut(self.len..len) else {
            return Err(self.error(ErrorKind::Full, self.len));
        };
        if let Some((first, rest)) = out.split_first_chunk_mut()
            && let Some((middle, last)) = rest.split_last_chunk_mut()
        {
            *first = *before;
            copy(middle, text.as_bytes());
            *last = *after;
        }
        self.len = len;
        Ok(())
    }

    /// The prefix, empty for none, and the local part of `name`, a `QName` of Namespaces in XML 1.0. In an element with
    /// a prefix, most names have one too.
    #[inline(always)]
    fn check<'n>(&self, name: &'n str) -> Result<(&'n str, &'n str), Error> {
        if self.tag.prefix.is_empty() && simple(name) {
            return Ok(("", name));
        }
        qualified(name).ok_or_else(|| self.error(ErrorKind::Name, self.len))
    }

    /// The refusal of `kind` at the offset `at` of the output.
    #[cold]
    #[inline(never)]
    fn error(&self, kind: ErrorKind, at: usize) -> Error {
        Error::new(kind, self.before().len.saturating_add(at))
    }

    fn before(&self) -> &Before<'_> {
        let mut tag = &self.tag;
        loop {
            match tag.outer {
                Outer::Tag(outer) => tag = outer,
                Outer::Before(before) => return before,
            }
        }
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
    // The end of a longer text loads again bytes that the loop tested. A shorter text goes through a padded block.
    let rest = &text[at..];
    let mask = match text.last_chunk::<16>() {
        Some(block) => {
            specials::<VALUE>(block).unbounded_shr(u32::try_from(16 - rest.len()).unwrap_or_default() * BITS)
        }
        None if rest.len() < 4 => {
            let special = rest.iter().position(|&byte| special::<VALUE>(byte));
            return at + special.unwrap_or(rest.len());
        }
        None => specials::<VALUE>(&block(rest)),
    };
    // A branch, not a minimum, so the next write does not wait for the mask.
    if mask == 0 {
        text.len()
    } else {
        at + (mask.trailing_zeros() / BITS) as usize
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
    for at in [0, src.len() - N] {
        dest[at..at + N].copy_from_slice(&src[at..at + N]);
    }
}

/// The offset of the first `"` of `text` from `at`, or the length of `text`.
#[inline(always)]
fn quote(text: &[u8], at: usize) -> usize {
    let mut at = next_special::<true>(text, at);
    while text.get(at).is_some_and(|&byte| byte != b'"') {
        at = next_special::<true>(text, at + 1);
    }
    at
}

/// The offset and the name of each attribute of `text` from `at`, up to the first byte that is no space.
#[inline(always)]
fn attributes(text: &[u8], mut at: usize) -> impl Iterator<Item = (usize, &[u8])> {
    let mut open = None;
    iter::from_fn(move || {
        if let Some(open) = open {
            // An escaped value holds no `"`, so an attribute ends at its second quote.
            at = quote(text, open + 1) + 1;
        }
        if text.get(at) != Some(&b' ') {
            return None;
        }
        let value = quote(text, at);
        open = Some(value);
        Some((at, &text[at + 1..value - 1]))
    })
}

/// The class of the local part of an attribute, from its length and its first and last bytes.
#[inline(always)]
fn class(local: &[u8]) -> usize {
    (usize::from(local[0]) + 7 * usize::from(local[local.len() - 1]) + 5 * local.len()) % CLASSES
}

/// Whether `name` is a name of ASCII bytes with no colon, which passes in blocks of 16.
#[inline(always)]
fn simple(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.first().is_some_and(|&first| holds(NAME_START, first))
        && bytes.chunks(16).all(|part| name_chars(&block(part)))
}

/// [`Writer::check`] of a name with a colon or a character outside ASCII.
#[inline(never)]
fn qualified(name: &str) -> Option<(&str, &str)> {
    let valid = |part: &str| simple(part) || !part.is_empty() && !part.contains(':') && name_len(part) == part.len();
    match name.split_once(':') {
        Some((prefix, local)) if valid(prefix) && valid(local) => Some((prefix, local)),
        None if valid(name) => Some(("", name)),
        _ => None,
    }
}

/// The bytes of `text`, which has 1 to 16 bytes, then `a`, an ASCII `NameChar` that the writer does not escape. Loads
/// that can overlap fill two words, so no byte goes through memory.
#[inline(always)]
fn block(text: &[u8]) -> [u8; 16] {
    const PAD: u64 = u64::from_ne_bytes([b'a'; 8]);
    let len = text.len();
    let bits = |count: usize| u32::try_from(8 * count).unwrap_or(u32::MAX);
    let (low, high) = if let (Some(first), Some(last)) = (text.first_chunk::<8>(), text.last_chunk::<8>()) {
        let last = u64::from_le_bytes(*last).unbounded_shr(bits(16 - len));
        (u64::from_le_bytes(*first), last | PAD.unbounded_shl(bits(len - 8)))
    } else if let (Some(first), Some(last)) = (text.first_chunk::<4>(), text.last_chunk::<4>()) {
        let (first, last) = (u32::from_le_bytes(*first), u32::from_le_bytes(*last));
        (
            u64::from(first) | u64::from(last) << bits(len - 4) | PAD.unbounded_shl(bits(len)),
            PAD,
        )
    } else {
        let low = text.iter().rev().fold(0, |word, &byte| word << 8 | u64::from(byte));
        (low | PAD.unbounded_shl(bits(len)), PAD)
    };
    (u128::from(low) | u128::from(high) << 64).to_le_bytes()
}
