use core::cell::Cell;

use super::{
    Error, ErrorKind, Limit, Limits, Mode, NAME_CHAR, NAME_START, Slot, Text, Token, decoded,
    encoding::Encoding,
    from, holds,
    kernel::{Class, Classify, Kernel, Masks},
    name_len, name_rest, part, reference, space,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Before the root element.
    Prolog,
    /// After the name of a start tag, before its end.
    Tag,
    /// After an empty-element tag, before its `End` token.
    Empty,
    /// Inside the root element.
    Content,
    /// After the root element.
    Epilog,
    Done,
}

/// The cursor of one document. [`read`](super::read) lends it to the decoder.
#[derive(Debug)]
pub struct Reader<'a, 's> {
    /// The input in UTF-8, up to its first byte that its encoding does not map or that is not a `Char`.
    text: &'a str,
    /// The refusal at the end of `text`: the input ends, or a byte that XML refuses starts there.
    bad: ErrorKind,
    /// The bytes of the input for each UTF-16 unit of `text`, or 0 when `text` is the input.
    unit_bytes: usize,
    /// An offset of `text` that [`input`](Self::input) mapped, and its offset in the input.
    cursor: Cell<(usize, usize)>,
    at: usize,
    limits: Limits,
    scratch: &'s mut [Slot],
    depth: usize,
    /// The attributes of the open tag. Their names follow the open elements in `scratch`.
    attributes: usize,
    state: State,
    /// The classifier of the kernel, or `None` for scans that test each byte.
    classify: Option<Classify>,
    /// The start of the block of `masks`, a multiple of 64, or `usize::MAX` before the first block.
    block: usize,
    masks: Masks,
}

/// An element after its start tag. Read it with [`children`](Self::children), [`text`](Self::text),
/// or [`skip`](Self::skip). Dropping it skips it.
#[derive(Debug)]
pub struct Element<'a, 'r, 's> {
    /// The reader at the end of the start tag. Its slot `depth - 1` holds the name.
    reader: &'r mut Reader<'a, 's>,
    depth: usize,
}

/// The child elements of an element, in input order. It skips text, comments, and instructions
/// between them.
#[derive(Debug)]
pub struct Children<'a, 'r, 's> {
    reader: &'r mut Reader<'a, 's>,
    depth: usize,
}

impl<'a, 's> Reader<'a, 's> {
    pub(super) fn new(
        input: &'a [u8],
        mut buf: &'a mut [u8],
        kernel: Kernel,
        limits: &Limits,
        scratch: &'s mut [Slot],
    ) -> Result<Self, Error> {
        let max = limits.input_bytes_max as usize;
        if input.len() > max {
            return Err(Error::new(ErrorKind::Limit(Limit::InputBytes), max));
        }
        let utf16 = Encoding::utf16(input);
        let (text, bad) = match utf16 {
            Some(utf16) => utf16.convert(input, core::mem::take(&mut buf))?,
            None => utf8(input),
        };
        let mut reader = Self {
            text,
            bad,
            unit_bytes: utf16.map_or(0, Encoding::unit_bytes),
            cursor: Cell::new((0, 0)),
            at: 0,
            limits: *limits,
            scratch,
            depth: 0,
            attributes: 0,
            state: State::Prolog,
            classify: kernel.masks(),
            block: usize::MAX,
            masks: [0; 3],
        };
        reader.check(kernel);
        let bom = reader.text.starts_with('\u{feff}');
        reader.at = if bom { 3 } else { 0 };
        let mut name = None;
        if from(reader.text, reader.at)
            .strip_prefix("<?xml")
            .is_some_and(|rest| rest.starts_with([' ', '\t', '\n', '\r', '?']))
        {
            let declaration = reader.declaration();
            name = reader.mapped(declaration)?;
        }
        let encoding = Encoding::of(utf16, bom, name.map(|(_, name)| name));
        let at = name.map_or(0, |(at, _)| reader.input(at));
        let encoding = encoding.ok_or_else(|| Error::new(ErrorKind::Encoding, at))?;
        // A single-byte document reads from the input up to its first byte outside ASCII that has a character.
        if let Encoding::Single(_) = encoding
            && let Some(at) = input.iter().position(|&byte| byte >= 0x80)
        {
            (reader.text, reader.bad) = if encoding.char(input[at]).is_some() {
                reader.unit_bytes = encoding.unit_bytes();
                encoding.convert(input, buf)?
            } else {
                (utf8(&input[..at]).0, ErrorKind::Unmapped)
            };
            reader.check(kernel);
        }
        Ok(reader)
    }

    /// Ends the text at its first character outside `Char`.
    fn check(&mut self, kernel: Kernel) {
        if let Some(at) = kernel.non_char(self.text) {
            (self.text, self.bad) = (part(self.text, 0, at), ErrorKind::Character);
        }
    }

    /// Whether the text is a conversion of the input, so that its offsets need [`input`](Self::input).
    pub(super) const fn converted(&self) -> bool {
        self.unit_bytes != 0
    }

    /// The offset in the input of the character at offset `at` of the text.
    #[inline(always)]
    fn input(&self, at: usize) -> usize {
        if self.unit_bytes == 0 { at } else { self.count(at) }
    }

    /// [`input`](Self::input) for a conversion: the bytes of the UTF-16 units of the text before `at`.
    fn count(&self, at: usize) -> usize {
        let at = self.text.floor_char_boundary(at);
        let (start, offset) = match self.cursor.get() {
            (start, offset) if start <= at => (start, offset),
            _ => (0, 0),
        };
        // Each byte that starts a character is one UTF-16 unit, and a first byte of four is a second one.
        let units: usize = self.text.as_bytes()[start..at]
            .iter()
            .map(|&byte| usize::from((byte & 0xc0) != 0x80) + usize::from(byte >= 0xf0))
            .sum();
        let offset = offset + self.unit_bytes * units;
        self.cursor.set((at, offset));
        offset
    }

    /// `result`, with the offset of its refusal in the input.
    #[inline(always)]
    fn mapped<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        result.map_err(|error| Error::new(error.kind(), self.input(error.offset())))
    }

    /// The next token and its offset, or `None` after the end of the document.
    ///
    /// # Errors
    ///
    /// The first refusal of the document.
    #[expect(
        clippy::should_implement_trait,
        reason = "a refusal ends the walk, which an `Iterator` of results cannot express"
    )]
    pub fn next(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        let token = self.step();
        Ok(self.mapped(token)?.map(|(at, token)| (self.input(at), token)))
    }

    /// [`next`](Self::next), for the loops of a visit and of the walk: each loop holds its own copy, so its
    /// tokens stay in registers.
    #[inline(always)]
    pub(super) fn step(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        loop {
            let token = match self.state {
                State::Done => return Ok(None),
                State::Tag => self.attribute()?,
                State::Empty => Some(self.close(self.at - 2)),
                State::Content => match self.text.as_bytes().get(self.at) {
                    None => return Err(self.end()),
                    Some(b'<') => Some(self.markup()?),
                    Some(_) => Some(self.data()?),
                },
                State::Prolog | State::Epilog => {
                    self.at = space(self.text, self.at);
                    match self.text.as_bytes().get(self.at) {
                        // A byte that XML refuses can end the text after the root.
                        None if self.state == State::Epilog && self.bad == ErrorKind::End => {
                            self.state = State::Done;
                            return Ok(None);
                        }
                        None => return Err(self.end()),
                        Some(b'<') => Some(self.markup()?),
                        Some(_) => return Err(Error::new(ErrorKind::Syntax, self.at)),
                    }
                }
            };
            if token.is_some() {
                return Ok(token);
            }
        }
    }

    /// The root element.
    ///
    /// # Errors
    ///
    /// The first refusal before the end of its start tag, or [`ErrorKind::Type`] after the root starts.
    pub fn root(&mut self) -> Result<Element<'a, '_, 's>, Error> {
        if self.state != State::Prolog {
            return Err(Error::new(ErrorKind::Type, self.input(self.at)));
        }
        while !matches!(self.next()?, Some((_, Token::Start(_)))) {}
        self.element()
    }

    /// The element of the `Start` token before the cursor.
    #[inline(always)]
    fn element(&mut self) -> Result<Element<'a, '_, 's>, Error> {
        while self.state == State::Tag {
            let attribute = self.attribute();
            self.mapped(attribute)?;
        }
        let depth = self.depth;
        Ok(Element { reader: self, depth })
    }

    #[inline(always)]
    fn markup(&mut self) -> Result<(usize, Token<'a>), Error> {
        let at = self.at;
        let rest = from(self.text, at);
        let content = self.state == State::Content;
        match rest.as_bytes().get(1) {
            Some(b'/') if content => {
                let open = self.open(self.scratch[self.depth - 1]);
                let after = at + 2 + open.len();
                // The name of the open element, then a byte that ends a name, gives that name.
                if from(rest, 2).starts_with(open)
                    && self
                        .text
                        .as_bytes()
                        .get(after)
                        .is_none_or(|&byte| byte.is_ascii() && !holds(NAME_CHAR, byte))
                {
                    self.at = after;
                } else {
                    self.at += 2;
                    if self.name()? != open {
                        return Err(Error::new(ErrorKind::EndTag, at));
                    }
                }
                self.at = space(self.text, self.at);
                self.expect(">")?;
                Ok(self.close(at))
            }
            Some(b'?') => {
                self.at += 2;
                let target = self.name()?;
                if target.eq_ignore_ascii_case("xml") {
                    return Err(Error::new(ErrorKind::Syntax, at + 2));
                }
                let data = if from(self.text, self.at).starts_with("?>") {
                    self.at += 2;
                    ""
                } else if space(self.text, self.at) > self.at {
                    self.at = space(self.text, self.at);
                    self.until("?>")?
                } else {
                    return Err(Error::new(ErrorKind::Syntax, self.at));
                };
                Ok((at, Token::Instruction(target, data)))
            }
            Some(b'!') => self.comment_or_cdata(at, rest, content),
            // The input ends in `<` or `</`.
            None => Err(self.end()),
            Some(b'/') if rest.len() == 2 => Err(self.end()),
            Some(b'/') => Err(Error::new(ErrorKind::Syntax, at)),
            Some(_) if self.state == State::Epilog => Err(Error::new(ErrorKind::Syntax, at)),
            Some(_) => {
                self.at += 1;
                let name = self.name()?;
                if self.depth == usize::from(self.limits.depth_max) {
                    return Err(Error::new(ErrorKind::Limit(Limit::Depth), at));
                }
                let slot = Slot {
                    at: index(at + 1),
                    len: index(name.len()),
                };
                *self
                    .scratch
                    .get_mut(self.depth)
                    .ok_or_else(|| Error::new(ErrorKind::Scratch, at))? = slot;
                self.depth += 1;
                self.attributes = 0;
                self.state = State::Tag;
                Ok((at, Token::Start(name)))
            }
        }
    }

    /// The markup from `<!` at `at`: a comment, a CDATA section in content, or a refusal.
    fn comment_or_cdata(&mut self, at: usize, rest: &'a str, content: bool) -> Result<(usize, Token<'a>), Error> {
        if let Some(rest) = rest.strip_prefix("<!--") {
            self.at += 4;
            let Some(len) = rest.find("--") else {
                self.limit(self.at, rest.len())?;
                return Err(self.end());
            };
            self.limit(self.at, len)?;
            self.at += len;
            self.expect("-->")?;
            Ok((at, Token::Comment(part(rest, 0, len))))
        } else if rest.starts_with("<![CDATA[") && content {
            self.at += 9;
            let data = self.until("]]>")?;
            Ok((at, Token::Cdata(Text::new(data, Mode::Cdata))))
        } else if rest.starts_with("<!DOCTYPE") && self.state == State::Prolog {
            Err(Error::new(ErrorKind::Doctype, at))
        } else if ["<!--", "<![CDATA[", "<!DOCTYPE"]
            .iter()
            .any(|form| form.starts_with(rest))
        {
            Err(self.end())
        } else {
            Err(Error::new(ErrorKind::Syntax, at))
        }
    }

    /// The next attribute of the open tag, or `None` at the end of the tag.
    #[inline(always)]
    fn attribute(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        let at = space(self.text, self.at);
        let spaced = at > self.at;
        self.at = at;
        match self.text.as_bytes().get(at) {
            None => Err(self.end()),
            Some(b'>') => {
                self.at += 1;
                self.state = State::Content;
                Ok(None)
            }
            Some(b'/') => {
                self.expect("/>")?;
                self.state = State::Empty;
                Ok(None)
            }
            Some(_) if !spaced => Err(Error::new(ErrorKind::Syntax, at)),
            Some(_) => {
                let name = self.name()?;
                if self.attributes == usize::from(self.limits.attributes_max) {
                    return Err(Error::new(ErrorKind::Limit(Limit::Attributes), at));
                }
                // The names of the tag stay sorted, so one binary search finds a repeated name.
                let names = self.scratch.get_mut(self.depth..=self.depth + self.attributes);
                let names = names.ok_or_else(|| Error::new(ErrorKind::Scratch, at))?;
                let text = self.text.as_bytes();
                let key = |slot: &Slot| &text[slot.at as usize..][..slot.len as usize];
                let (earlier, _) = names.split_at(self.attributes);
                let Err(place) = earlier.binary_search_by(|slot| key(slot).cmp(name.as_bytes())) else {
                    return Err(Error::new(ErrorKind::Duplicate, at));
                };
                names.copy_within(place..self.attributes, place + 1);
                names[place] = Slot {
                    at: index(at),
                    len: index(name.len()),
                };
                self.attributes += 1;
                self.at = space(self.text, self.at);
                self.expect("=")?;
                self.at = space(self.text, self.at);
                let quote = *self.text.as_bytes().get(self.at).ok_or_else(|| self.end())?;
                if quote != b'"' && quote != b'\'' {
                    return Err(Error::new(ErrorKind::Syntax, self.at));
                }
                let start = self.at + 1;
                let (end, plain) = self.scan(start, Some(quote))?;
                self.limit(start, end - start)?;
                self.at = end + 1;
                let raw = part(self.text, start, end);
                Ok(Some((
                    at,
                    Token::Attribute(
                        name,
                        Text {
                            raw,
                            mode: Mode::Value,
                            plain,
                        },
                    ),
                )))
            }
        }
    }

    /// Closes the open element with the `End` token at `at`.
    #[inline(always)]
    fn close(&mut self, at: usize) -> (usize, Token<'a>) {
        self.depth -= 1;
        let open = self.scratch[self.depth];
        self.state = if self.depth == 0 { State::Epilog } else { State::Content };
        (at, Token::End(self.open(open)))
    }

    #[inline(always)]
    fn data(&mut self) -> Result<(usize, Token<'a>), Error> {
        let at = self.at;
        let (end, plain) = self.scan(at, None)?;
        self.limit(at, end - at)?;
        self.at = end;
        Ok((
            at,
            Token::Text(Text {
                raw: part(self.text, at, end),
                mode: Mode::Data,
                plain,
            }),
        ))
    }

    /// The offset of the first byte of `class` from `at`, or the length of the text.
    #[inline(always)]
    #[expect(
        unsafe_code,
        reason = "the classifier of a `Kernel` runs only on a CPU that has the features of the kernel"
    )]
    fn find(&mut self, mut at: usize, class: Class) -> usize {
        let text = self.text.as_bytes();
        let Some(classify) = self.classify else {
            let rest = text.get(at..).unwrap_or_default();
            return at + rest.iter().position(|&byte| class.has(byte)).unwrap_or(rest.len());
        };
        loop {
            let block = at & !63;
            if block >= text.len() {
                return text.len();
            }
            if block != self.block {
                // SAFETY: as above.
                unsafe { classify(text, block, &mut self.masks) };
                self.block = block;
            }
            let bits = self.masks[class as usize] >> (at - block);
            if bits != 0 {
                return at + bits.trailing_zeros() as usize;
            }
            at = block + 64;
        }
    }

    /// The end of character data from `at`: the next `<`, or the closing `quote` of a value. Also
    /// whether decoding leaves the text as it is.
    fn scan(&mut self, mut at: usize, quote: Option<u8>) -> Result<(usize, bool), Error> {
        let mut plain = true;
        loop {
            at = self.find(at, if quote.is_some() { Class::Value } else { Class::Text });
            let Some(&byte) = self.text.as_bytes().get(at) else {
                return if quote.is_some() {
                    Err(self.end())
                } else {
                    Ok((at, plain))
                };
            };
            match byte {
                b'<' if quote.is_none() => return Ok((at, plain)),
                b'<' => return Err(Error::new(ErrorKind::Syntax, at)),
                b'&' => {
                    let (_, len) = reference(from(self.text, at + 1)).map_err(|kind| Error::new(kind, at))?;
                    at += len + 2;
                    plain = false;
                }
                b']' if quote.is_none() && from(self.text, at).starts_with("]]>") => {
                    return Err(Error::new(ErrorKind::Syntax, at));
                }
                _ if Some(byte) == quote => return Ok((at, plain)),
                b'\r' => (at, plain) = (at + 1, false),
                b'\t' | b'\n' if quote.is_some() => (at, plain) = (at + 1, false),
                _ => at += 1,
            }
        }
    }

    /// The text from the cursor to `close`, and the cursor after `close`.
    fn until(&mut self, close: &str) -> Result<&'a str, Error> {
        let start = self.at;
        let rest = from(self.text, start);
        let Some(len) = rest.find(close) else {
            self.limit(start, rest.len())?;
            return Err(self.end());
        };
        self.limit(start, len)?;
        self.at = start + len + close.len();
        Ok(part(rest, 0, len))
    }

    fn name(&mut self) -> Result<&'a str, Error> {
        let start = self.at;
        let len = match self.text.as_bytes().get(start) {
            Some(&byte) if holds(NAME_START, byte) => {
                let ascii = self.find(start + 1, Class::NameEnd) - start;
                name_rest(from(self.text, start), ascii)
            }
            _ => name_len(from(self.text, start)),
        };
        if len == 0 {
            return Err(if start == self.text.len() {
                self.end()
            } else {
                Error::new(ErrorKind::Name, start)
            });
        }
        let max = self.limits.name_bytes_max as usize;
        if len > max {
            return Err(Error::new(ErrorKind::Limit(Limit::NameBytes), start + max));
        }
        self.at = start + len;
        Ok(part(self.text, start, self.at))
    }

    fn limit(&self, start: usize, len: usize) -> Result<(), Error> {
        let max = self.limits.text_bytes_max as usize;
        if len > max {
            Err(Error::new(ErrorKind::Limit(Limit::TextBytes), start + max))
        } else {
            Ok(())
        }
    }

    fn expect(&mut self, form: &str) -> Result<(), Error> {
        for (i, byte) in form.bytes().enumerate() {
            match self.text.as_bytes().get(self.at + i) {
                None => return Err(self.end()),
                Some(&found) if found != byte => return Err(Error::new(ErrorKind::Syntax, self.at + i)),
                Some(_) => {}
            }
        }
        self.at += form.len();
        Ok(())
    }

    /// The XML declaration at the cursor: a version of 1.x, then an encoding and a standalone flag as
    /// options, in that order. Gives the offset and the name of the encoding.
    fn declaration(&mut self) -> Result<Option<(usize, &'a str)>, Error> {
        self.at += 5;
        const NAMES: [&str; 3] = ["version", "encoding", "standalone"];
        let (mut next, mut encoding) = (0, None);
        loop {
            let at = space(self.text, self.at);
            let spaced = at > self.at;
            self.at = at;
            if from(self.text, at).starts_with("?>") && next > 0 {
                self.at += 2;
                return Ok(encoding);
            }
            // The version comes first. Each name comes once, in the order of `NAMES`.
            let found = NAMES.iter().position(|name| from(self.text, at).starts_with(name));
            let index = found
                .filter(|&index| spaced && index >= next && (next > 0 || index == 0))
                .ok_or_else(|| {
                    if at == self.text.len() {
                        self.end()
                    } else {
                        Error::new(ErrorKind::Syntax, at)
                    }
                })?;
            let name = NAMES[index];
            self.at = space(self.text, at + name.len());
            self.expect("=")?;
            self.at = space(self.text, self.at);
            let quote = self
                .text
                .as_bytes()
                .get(self.at)
                .copied()
                .filter(|&quote| quote == b'"' || quote == b'\'');
            let quote = char::from(quote.ok_or_else(|| Error::new(ErrorKind::Syntax, self.at))?);
            let start = self.at + 1;
            let len = from(self.text, start).find(quote).ok_or_else(|| self.end())?;
            let value = part(self.text, start, start + len);
            let valid = match name {
                "version" => value
                    .strip_prefix("1.")
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())),
                "encoding" => {
                    encoding = Some((start, value));
                    true
                }
                _ => value == "yes" || value == "no",
            };
            if !valid {
                return Err(Error::new(ErrorKind::Syntax, start));
            }
            self.at = start + len + 1;
            next = index + 1;
        }
    }

    /// The name of an open element or attribute.
    fn open(&self, slot: Slot) -> &'a str {
        part(self.text, slot.at as usize, (slot.at + slot.len) as usize)
    }

    /// The refusal at the end of the text.
    fn end(&self) -> Error {
        Error::new(self.bad, self.text.len())
    }
}

impl<'a, 'r, 's> Element<'a, 'r, 's> {
    /// The name of the element, as written.
    #[must_use]
    pub const fn name(&self) -> &'a str {
        let Slot { at, len } = self.reader.scratch[self.depth - 1];
        match self.reader.text.split_at_checked(at as usize) {
            Some((_, rest)) => match rest.split_at_checked(len as usize) {
                Some((name, _)) => name,
                None => "",
            },
            None => "",
        }
    }

    /// The byte offset of the start tag in the input.
    #[must_use]
    #[inline]
    pub fn offset(&self) -> usize {
        self.reader.input(self.reader.scratch[self.depth - 1].at as usize - 1)
    }

    /// The value of the attribute with this name, as written.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<Text<'a>> {
        let spaces = [' ', '\t', '\n', '\r'];
        let Slot { at, len } = self.reader.scratch[self.depth - 1];
        // The start tag after the name.
        let mut rest = part(self.reader.text, (at + len) as usize, self.reader.at);
        loop {
            rest = rest.trim_start_matches(spaces);
            let (key, value) = rest.split_once('=')?;
            let value = value.trim_start_matches(spaces);
            let quote = value.chars().next()?;
            let (value, after) = from(value, 1).split_once(quote)?;
            if key.trim_end_matches(spaces) == name {
                return Some(Text::new(value, Mode::Value));
            }
            rest = after;
        }
    }

    /// The child elements.
    #[must_use]
    pub fn children(self) -> Children<'a, 'r, 's> {
        Children {
            reader: self.reader,
            depth: self.depth,
        }
    }

    /// The character data and CDATA sections of the element, decoded as [`Text::decode`] does.
    /// Comments and instructions between them give nothing. Text of one part with no change borrows the input.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] at a child element, [`ErrorKind::Output`] when `buf` is too short, or a
    /// refusal of the document.
    pub fn text<'b>(self, buf: &'b mut [u8]) -> Result<&'b str, Error>
    where
        'a: 'b,
    {
        let (mut first, mut parts, mut len) = (None, 0, 0);
        while self.reader.depth >= self.depth {
            let step = self.reader.step();
            match self.reader.mapped(step)? {
                Some((at, Token::Start(_))) => return Err(Error::new(ErrorKind::Type, self.reader.input(at))),
                // One part can borrow the input. From a second part, each part goes to `buf`.
                Some((_, Token::Text(text) | Token::Cdata(text))) => {
                    match (parts, first) {
                        (0, _) => first = Some(text),
                        (1, Some(earlier)) => {
                            earlier.copy(buf, &mut len);
                            text.copy(buf, &mut len);
                        }
                        _ => text.copy(buf, &mut len),
                    }
                    parts += 1;
                }
                _ => {}
            }
        }
        match (parts, first) {
            (1, Some(text)) => text.decode(buf),
            _ => decoded(buf, len),
        }
    }

    /// Checks the element and moves past it.
    ///
    /// # Errors
    ///
    /// The first refusal of the document in the element.
    pub fn skip(self) -> Result<(), Error> {
        while self.reader.depth >= self.depth {
            let step = self.reader.step();
            self.reader.mapped(step)?;
        }
        Ok(())
    }
}

impl<'a, 's> Children<'a, '_, 's> {
    /// The next child element, or `None` after the end of the parent. It skips the rest of the
    /// child before it.
    ///
    /// # Errors
    ///
    /// The first refusal of the document before the end of the start tag of the child.
    #[expect(
        clippy::should_implement_trait,
        reason = "each element borrows the walk until the next call, which `Iterator` cannot express"
    )]
    pub fn next(&mut self) -> Result<Option<Element<'a, '_, 's>>, Error> {
        while self.reader.depth >= self.depth {
            let step = self.reader.step();
            match self.reader.mapped(step)? {
                Some((_, Token::Start(_))) if self.reader.depth == self.depth + 1 => {
                    return self.reader.element().map(Some);
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "each offset is less than `Limits::input_bytes_max`, a `u32`"
)]
const fn index(at: usize) -> u32 {
    at as u32
}

/// The UTF-8 prefix of `input`, and the refusal at its end.
fn utf8(input: &[u8]) -> (&str, ErrorKind) {
    match core::str::from_utf8(input) {
        Ok(text) => (text, ErrorKind::End),
        Err(error) => (
            core::str::from_utf8(&input[..error.valid_up_to()]).unwrap_or_default(),
            ErrorKind::Utf8,
        ),
    }
}
