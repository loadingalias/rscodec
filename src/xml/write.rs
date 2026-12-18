use super::{Error, ErrorKind, is_char, name_len};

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
                ["</", name, ">"].into_iter().try_for_each(|part| self.put(part))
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
        [" ", name, "=\""].into_iter().try_for_each(|part| self.put(part))?;
        self.escape(value, true)?;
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
        self.escape(text, false)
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

    fn escape(&mut self, text: &str, value: bool) -> Result<(), Error> {
        let mut rest = text;
        while let Some(at) = rest.find(|c: char| {
            matches!(c, '<' | '&' | '>' | '\r') || value && matches!(c, '"' | '\t' | '\n') || !is_char(c)
        }) {
            let (plain, tail) = rest.split_at_checked(at).unwrap_or_default();
            self.put(plain)?;
            let mut chars = tail.chars();
            let escape = match chars.next() {
                Some('<') => "&lt;",
                Some('&') => "&amp;",
                Some('>') => "&gt;",
                Some('"') => "&quot;",
                Some('\r') => "&#13;",
                Some('\t') => "&#9;",
                Some('\n') => "&#10;",
                _ => return Err(Error::new(ErrorKind::Character, self.len)),
            };
            self.put(escape)?;
            rest = chars.as_str();
        }
        self.put(rest)
    }

    /// Appends `text` when it fits before the room of the open end tags.
    fn put(&mut self, text: &str) -> Result<(), Error> {
        let end = self.len + text.len();
        let room = self.out.len() - self.reserved.min(self.out.len());
        let out = self.out.get_mut(self.len..end).filter(|_| end <= room);
        out.ok_or_else(|| Error::new(ErrorKind::Full, self.len))?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// A refusal of a name that is not a `Name` of XML 1.0.
fn check(name: &str, at: usize) -> Result<(), Error> {
    if name.is_empty() || name_len(name) != name.len() {
        Err(Error::new(ErrorKind::Name, at))
    } else {
        Ok(())
    }
}
