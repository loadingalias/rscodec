mod dtd;
mod session;
mod storage;

use core::cell::Cell;

use dtd::Dtd;
pub use dtd::ExternalId;
pub use session::Session;

use super::{
    Error, ErrorKind, External, Limit, Limits, Mode, NAME_CHAR, NAME_START, Name, Slot, Text, Token, XML_NAMESPACE,
    XMLNS_NAMESPACE, decoded,
    encoding::Encoding,
    from, holds, is_name_start,
    kernel::{Class, Classify, Kernel, Masks},
    name_len, name_rest, part, reference, reserved, space,
};
use crate::cpu::Timing;

// The namespace of a name, its link: none, that of the prefix `xml` or `xmlns`, or that of declaration `n` at
// `FIRST + n`.
const NONE: u32 = 0;
const XML: u32 = 1;
const XMLNS: u32 = 2;
const FIRST: u32 = 3;
/// The link of an element with no attribute list, before the link to its namespace.
const UNDECLARED: u32 = u32::MAX;
/// The bit of `Slot::link` that marks a value that decoding leaves as written.
const PLAIN: u32 = 1 << 31;
/// A default attribute follows each written attribute and has the offset of the tag.
const DEFAULT: u32 = 1 << 30;
const LINK: u32 = !(PLAIN | DEFAULT);
/// The attributes of a tag that stay in input order, which a scan of each earlier name checks for a repeated name. From
/// the next one, the names stay sorted, and one binary search checks each name.
const LINEAR: usize = 8;

/// The colons of the last name that the reader read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Colon {
    None,
    /// A `QName` of Namespaces in XML 1.0, with a prefix of this length.
    Prefix(u32),
    /// A name that Namespaces in XML 1.0 refuses: the offset of its first colon, and that of the colon it refuses.
    Refused(usize, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spelling {
    Plain,
    Escaped,
    Rewrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Before the root element.
    Prolog,
    /// After a `Start` token, while attributes of its tag remain to give.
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
    /// The bytes of the input for each UTF-16 unit of `text`, or 0 when `text` has the bytes of the input.
    unit_bytes: usize,
    /// An offset of `text`, and its offset in the input. [`input`](Self::input) counts from it.
    cursor: Cell<(usize, usize)>,
    at: usize,
    /// The start of the token that the reader reads. A session reads a cut token again from it.
    token: usize,
    limits: Limits,
    /// [`Timing::Secret`] in a reader of [`read_secret`](super::read_secret), whose scans stop before a secret text.
    pub(super) timing: Timing,
    scratch: &'s mut [Slot],
    depth: usize,
    /// The attributes of the open tag. They follow the open elements in `scratch`.
    attributes: usize,
    /// The next attribute of the open tag to give as a token.
    next: usize,
    /// The attributes of the open tag with a prefix other than `xml` and `xmlns`.
    prefixed: usize,
    /// The colons of the last name that [`name`](Self::name) read.
    colon: Colon,
    /// Whether the open tag is an empty-element tag.
    empty: bool,
    /// The namespace declarations in scope. Declaration `n` has the slot `n` from the end of `scratch`.
    bindings: usize,
    /// The URI of the default namespace in scope, as written and empty for none, and whether decoding leaves it so.
    default: (&'a str, bool),
    /// The declaration of the default namespace in scope, or `None` for none.
    defined: Option<usize>,
    state: State,
    /// The classifier of the kernel, or `None` for scans that test each byte.
    classify: Option<Classify>,
    /// The start of the block of `masks`, a multiple of 64, or `usize::MAX` before the first block.
    block: usize,
    masks: Masks,
    dtd: Dtd<'a, 's>,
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
        external: Option<&'s mut External<'s>>,
    ) -> Result<Self, Error> {
        let max = limits.input_bytes_max as usize;
        if input.len() > max {
            return Err(Error::new(ErrorKind::Limit(Limit::InputBytes), max));
        }
        let utf16 = Encoding::utf16(input);
        let (text, bad) = match utf16 {
            Some(utf16) => utf16.convert(input, &mut buf)?,
            None => utf8(input),
        };
        let mut reader = Self::over(text, bad, kernel, scratch, limits, Dtd::new(text, limits, external));
        reader.unit_bytes = utf16.map_or(0, Encoding::unit_bytes);
        reader.check(kernel);
        let bom = reader.text.starts_with('\u{feff}');
        reader.at = if bom { 3 } else { 0 };
        let encoding = reader.encoding(utf16, bom)?;
        // A single-byte document reads from the input up to its first byte outside ASCII that has a character.
        if let Encoding::Single(_) = encoding
            && let Some(at) = input.iter().position(|&byte| byte >= 0x80)
        {
            (reader.text, reader.bad) = if encoding.char(input[at]).is_some() {
                reader.unit_bytes = encoding.unit_bytes();
                encoding.convert(input, &mut buf)?
            } else {
                (utf8(&input[..at]).0, ErrorKind::Unmapped)
            };
            reader.check(kernel);
        }
        reader.dtd.storage = storage::Storage::new(reader.text, buf);
        Ok(reader)
    }

    /// A reader at the start of a document whose text is `text`.
    fn over(
        text: &'a str,
        bad: ErrorKind,
        kernel: Kernel,
        scratch: &'s mut [Slot],
        limits: &Limits,
        dtd: Dtd<'a, 's>,
    ) -> Self {
        Self {
            text,
            bad,
            unit_bytes: 0,
            cursor: Cell::new((0, 0)),
            at: 0,
            token: 0,
            limits: *limits,
            timing: Timing::Public,
            scratch,
            depth: 0,
            attributes: 0,
            next: 0,
            prefixed: 0,
            colon: Colon::None,
            empty: false,
            bindings: 0,
            default: ("", true),
            defined: None,
            state: State::Prolog,
            classify: kernel.masks(),
            block: usize::MAX,
            masks: [0; 3],
            dtd,
        }
    }

    /// Reads the XML declaration at the cursor, if one is there. Gives the encoding of the document.
    fn encoding(&mut self, utf16: Option<Encoding>, bom: bool) -> Result<Encoding, Error> {
        let mut name = None;
        if has_declaration(self.text, self.at) {
            // A byte that XML refuses can end the text inside the declaration.
            let declaration = declaration(self.text, self.at, false).map_err(|error| {
                if error.kind() == ErrorKind::End {
                    self.end()
                } else {
                    error
                }
            });
            let (end, [version, encoding, standalone]) = self.mapped(declaration)?;
            self.at = end;
            self.dtd.facts.later = version.is_some_and(|(_, version)| version != "1.0");
            self.dtd.facts.standalone = standalone.is_some_and(|(_, standalone)| standalone == "yes");
            name = encoding;
        }
        let at = name.map_or(0, |(at, _)| self.input(at));
        Encoding::of(utf16, bom, name.map(|(_, name)| name)).ok_or_else(|| Error::new(ErrorKind::Encoding, at))
    }

    /// Ends the text at its first character outside `Char` from the cursor.
    fn check(&mut self, kernel: Kernel) {
        if let Some(at) = kernel.non_char(from(self.text, self.at)) {
            (self.text, self.bad) = (part(self.text, 0, self.at + at), ErrorKind::Character);
        }
    }

    /// Once the root starts, a UTF-8 document with no declarations has no offset to translate.
    pub(super) fn direct(&self) -> bool {
        self.state != State::Prolog && self.unit_bytes == 0 && self.dtd.declarations().is_empty()
    }

    /// The offset in the input of the character at offset `at` of the text.
    #[inline(always)]
    fn input(&self, at: usize) -> usize {
        let at = if self.dtd.depth == 0 { at } else { self.dtd.origin };
        if self.unit_bytes == 0 {
            let (start, offset) = self.cursor.get();
            at.wrapping_sub(start).wrapping_add(offset)
        } else {
            self.count(at)
        }
    }

    /// [`input`](Self::input) for a conversion: the bytes of the UTF-16 units of the text between the cursor and `at`.
    /// A default attribute has the offset of its tag, before the attributes that the tag writes.
    fn count(&self, at: usize) -> usize {
        let text = self.dtd.storage.text();
        let at = text.floor_char_boundary(at);
        let (start, offset) = self.cursor.get();
        // Each byte that starts a character is one UTF-16 unit, and a first byte of four is a second one.
        let units: usize = text.as_bytes()[start.min(at)..start.max(at)]
            .iter()
            .map(|&byte| usize::from((byte & 0xc0) != 0x80) + usize::from(byte >= 0xf0))
            .sum();
        let bytes = self.unit_bytes * units;
        let offset = if start <= at { offset + bytes } else { offset - bytes };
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
                State::Tag if self.next < self.attributes => {
                    let slot = self.scratch[self.depth + self.next];
                    self.next += 1;
                    Some(self.attribute(slot))
                }
                State::Tag => {
                    self.state = self.after();
                    None
                }
                State::Empty => Some(self.close(self.at - 2)),
                State::Content => {
                    self.token = self.at;
                    match self.text.as_bytes().get(self.at) {
                        None if self.dtd.depth != 0 => {
                            self.resume()?;
                            None
                        }
                        None => return Err(self.end()),
                        Some(b'<') => Some(self.markup()?),
                        Some(_) => self.data()?,
                    }
                }
                State::Prolog | State::Epilog => {
                    self.at = space(self.text, self.at);
                    self.token = self.at;
                    match self.text.as_bytes().get(self.at) {
                        // A byte that XML refuses can end the text after the root.
                        None if self.state == State::Epilog && self.bad == ErrorKind::End => {
                            self.state = State::Done;
                            return Ok(None);
                        }
                        None => return Err(self.end()),
                        Some(b'<')
                            if self.state == State::Prolog && from(self.text, self.at).starts_with("<!DOCTYPE") =>
                        {
                            self.doctype().map_err(|error| {
                                if self.dtd.depth == 0
                                    && error.offset() == self.text.len()
                                    && self.bad != ErrorKind::End
                                {
                                    self.end()
                                } else {
                                    error
                                }
                            })?;
                            None
                        }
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
        Ok(self.element())
    }

    /// The element of the `Start` token before the cursor. Its attributes give no token.
    #[inline(always)]
    fn element(&mut self) -> Element<'a, '_, 's> {
        if self.state == State::Tag {
            self.state = self.after();
        }
        let depth = self.depth;
        Element { reader: self, depth }
    }

    /// The state after the attributes of the open tag.
    const fn after(&self) -> State {
        if self.empty { State::Empty } else { State::Content }
    }

    /// Moves the cursor back to the start of the token that the reader refused, and takes back the element that a start
    /// tag opened there.
    fn rewind(&mut self) {
        self.at = self.token;
        if let Some(depth) = self.depth.checked_sub(1)
            && self.scratch[depth].at as usize == self.at + 1
        {
            let open = self.scratch[depth];
            self.depth = depth;
            self.unbind(open.end as usize);
            self.dtd.facts.remaining = open.start;
        }
    }

    #[inline(always)]
    fn markup(&mut self) -> Result<(usize, Token<'a>), Error> {
        let at = self.at;
        let rest = from(self.text, at);
        let content = self.state == State::Content;
        match rest.as_bytes().get(1) {
            Some(b'/') if content => {
                if self.dtd.depth != 0 && self.depth == self.dtd.height() {
                    return Err(Error::new(ErrorKind::EndTag, at));
                }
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
                let colon = match self.colon {
                    Colon::None => None,
                    Colon::Prefix(prefix) => Some(prefix as usize),
                    Colon::Refused(first, _) => Some(first),
                };
                if let Some(colon) = colon {
                    return Err(Error::new(ErrorKind::Name, at + 2 + colon));
                }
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
                let prefix = self.prefix(at + 1)?;
                if self.depth == usize::from(self.limits.depth_max) {
                    return Err(Error::new(ErrorKind::Limit(Limit::Depth), at));
                }
                if self.depth + self.bindings >= self.scratch.len() {
                    return Err(Error::new(ErrorKind::Scratch, at));
                }
                self.scratch[self.depth] = Slot {
                    at: index(at + 1),
                    len: index(name.len()),
                    prefix,
                    start: self.dtd.facts.remaining,
                    end: index(self.bindings),
                    link: NONE,
                };
                self.depth += 1;
                (self.attributes, self.next, self.prefixed) = (0, 0, 0);
                // A declaration binds the name and each attribute of its tag, also one before it. So the tag is
                // read to its end before its first token, and XML 1.0 refuses before a namespace rule.
                self.tag()?;
                if self.dtd.facts.elements != 0 {
                    self.defaults(at)?;
                }
                let (namespace, plain) = if prefix == 0 {
                    self.default
                } else {
                    let prefix = name.as_bytes().get(..prefix as usize).unwrap_or_default();
                    self.bind(prefix).ok_or_else(|| Error::new(ErrorKind::Prefix, at + 1))?
                };
                if self.prefixed != 0 {
                    self.links()?;
                } else if self.attributes > LINEAR {
                    self.sort();
                }
                self.state = if self.attributes == 0 { self.after() } else { State::Tag };
                let element = Name {
                    written: name,
                    namespace,
                    prefix,
                    plain,
                };
                Ok((at, Token::Start(element)))
            }
        }
    }

    /// Reads the attributes of the open start tag from the cursor, and the namespace declarations among them, to the end
    /// of the tag.
    #[inline(always)]
    fn tag(&mut self) -> Result<(), Error> {
        loop {
            let at = space(self.text, self.at);
            let spaced = at > self.at;
            self.at = at;
            match self.text.as_bytes().get(at) {
                None => return Err(self.end()),
                Some(b'>') => {
                    self.at += 1;
                    self.empty = false;
                    return Ok(());
                }
                Some(b'/') => {
                    self.expect("/>")?;
                    self.empty = true;
                    return Ok(());
                }
                Some(_) if !spaced => return Err(Error::new(ErrorKind::Syntax, at)),
                Some(_) => self.store(at)?,
            }
        }
    }

    /// Reads the attribute at `at` into the scratch, and declares its namespace when it is a declaration. A call keeps
    /// this code out of the loop of each tag with no attribute.
    #[inline(never)]
    fn store(&mut self, at: usize) -> Result<(), Error> {
        let name = self.name()?;
        let prefix = self.prefix(at)?;
        if self.attributes == usize::from(self.limits.attributes_max) {
            return Err(Error::new(ErrorKind::Limit(Limit::Attributes), at));
        }
        let last = self.depth + self.attributes;
        if last >= self.scratch.len() - self.bindings {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        let names = &mut self.scratch[self.depth..=last];
        let text = self.text.as_bytes();
        let key = |slot: &Slot| &text[slot.at as usize..][..slot.len as usize];
        let (earlier, _) = names.split_at_mut(self.attributes);
        let place = if self.attributes < LINEAR {
            if earlier.iter().any(|slot| key(slot) == name.as_bytes()) {
                return Err(Error::new(ErrorKind::Duplicate, at));
            }
            self.attributes
        } else {
            if self.attributes == LINEAR {
                earlier.sort_unstable_by(|a, b| key(a).cmp(key(b)));
            }
            let Err(place) = earlier.binary_search_by(|slot| key(slot).cmp(name.as_bytes())) else {
                return Err(Error::new(ErrorKind::Duplicate, at));
            };
            names.copy_within(place..self.attributes, place + 1);
            place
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
        let (end, spelling) = self.scan(start, Some(quote))?;
        self.limit(start, end - start)?;
        self.at = end + 1;
        // The type of an attribute can change only a value with a space or an escape.
        let tokenized = self.dtd.facts.elements != 0
            && (spelling != Spelling::Plain || self.text.as_bytes()[start..end].contains(&b' '))
            && self.tokenized(name);
        let (start, end, plain) = if tokenized || spelling == Spelling::Rewrite {
            let (start, end) = self.dtd.value(start, end, tokenized, &self.limits)?;
            (start, end, true)
        } else {
            (index(start), index(end), spelling == Spelling::Plain)
        };
        let slot = Slot {
            at: index(at),
            len: index(name.len()),
            prefix,
            start,
            end,
            link: if plain { PLAIN } else { NONE },
        };
        self.record(place, name, slot)
    }

    /// The declaration of the element of the open tag. The link of the element holds it until [`bind`](Self::bind) sets
    /// the namespace, so all attributes of the tag use one search.
    fn declared_element(&mut self) -> Option<usize> {
        let slot = &mut self.scratch[self.depth - 1];
        if slot.link == NONE {
            let element = self
                .dtd
                .find(self.dtd.facts.elements, named(self.dtd.storage.text(), *slot));
            slot.link = element.map_or(UNDECLARED, |element| index(element + 1));
        }
        (slot.link != UNDECLARED).then(|| slot.link as usize - 1)
    }

    /// Whether the DTD gives attribute `name` of the open tag a type other than CDATA. A call keeps this code out of
    /// [`store`](Self::store), which a document with no DTD uses too.
    #[inline(never)]
    fn tokenized(&mut self, name: &str) -> bool {
        self.declared_element()
            .is_some_and(|element| self.dtd.tokenized(element, name))
    }

    /// Supply missing attributes before binding any name in the tag.
    fn defaults(&mut self, at: usize) -> Result<(), Error> {
        let Some(element) = self.declared_element() else {
            return Ok(());
        };
        let written = self.attributes;
        let mut next = self.dtd.declarations()[element].prefix;
        while next != 0 {
            let i = next as usize - 1;
            let entry = self.dtd.declarations()[i];
            next = entry.prefix;
            let name = self.open(entry);
            let explicit = &self.scratch[self.depth..self.depth + written];
            let supplied = if written > LINEAR {
                explicit.binary_search_by(|&s| self.open(s).cmp(name)).is_ok()
            } else {
                explicit.iter().any(|&s| self.open(s) == name)
            };
            if supplied {
                continue;
            }
            if self.attributes == usize::from(self.limits.attributes_max) {
                return Err(Error::new(ErrorKind::Limit(Limit::Attributes), at));
            }
            if self.depth + self.attributes >= self.scratch.len() - self.bindings {
                return Err(Error::new(ErrorKind::Scratch, at));
            }
            self.dtd.charge(entry.end - entry.start, at)?;
            let slot = Slot {
                prefix: name.find(':').map_or(0, index),
                link: PLAIN | DEFAULT,
                ..entry
            };
            self.attributes += 1;
            self.record(self.attributes - 1, name, slot)?;
            // The binding keeps the value. The replay slot points to its declaration for both value and order.
            self.scratch[self.depth + self.attributes - 1].start = index(i);
        }
        Ok(())
    }

    fn attribute_offset(&self, slot: Slot) -> usize {
        if slot.link & DEFAULT == 0 {
            slot.at as usize
        } else {
            self.scratch[self.depth - 1].at as usize - 1
        }
    }

    #[inline(always)]
    fn record(&mut self, place: usize, name: &str, mut slot: Slot) -> Result<(), Error> {
        let prefix = slot.prefix;
        let declaration = name
            .strip_prefix("xmlns")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'));
        // A declaration is in the namespace of `xmlns`, and a name with the prefix `xml` in that of `xml`. A name with
        // another prefix finds its namespace at the end of the tag.
        let link = if declaration {
            XMLNS
        } else if prefix == 0 {
            NONE
        } else if name.starts_with("xml:") {
            XML
        } else {
            self.prefixed += 1;
            NONE
        };
        slot.link |= link;
        self.scratch[self.depth + place] = slot;
        if declaration {
            self.declare(name, slot)?;
        }
        Ok(())
    }

    /// Bind the prefix of a written or default namespace declaration.
    fn declare(&mut self, name: &str, attribute: Slot) -> Result<(), Error> {
        let at = self.attribute_offset(attribute);
        let (start, end) = (attribute.start as usize, attribute.end as usize);
        let plain = attribute.link & PLAIN != 0;
        let declared = name.as_bytes().get(6..).unwrap_or_default();
        let uri = Text {
            raw: part(self.dtd.storage.text(), start, end),
            mode: Mode::Value,
            plain,
        };
        if reserved(declared, |reserved| uri.is(reserved)) {
            return Err(Error::new(ErrorKind::Binding, at));
        }
        if self.bindings == usize::from(self.limits.bindings_max) {
            return Err(Error::new(ErrorKind::Limit(Limit::Bindings), at));
        }
        // The declarations take the slots from the end of the scratch, after the attributes of the tag.
        let slot = self.scratch.len() - 1 - self.bindings;
        if slot < self.depth + self.attributes {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        if declared.is_empty() {
            (self.default, self.defined) = ((part(self.dtd.storage.text(), start, end), plain), Some(self.bindings));
        }
        self.scratch[slot] = Slot {
            link: attribute.link & PLAIN,
            ..attribute
        };
        self.bindings += 1;
        Ok(())
    }

    /// The slot of declaration `n`.
    fn declared(&self, n: usize) -> Slot {
        self.scratch[self.scratch.len() - 1 - n]
    }

    /// The URI of declaration `n`.
    fn uri(&self, n: usize) -> Text<'a> {
        self.value(self.declared(n))
    }

    #[inline(always)]
    fn value(&self, slot: Slot) -> Text<'a> {
        let start = if slot.link & DEFAULT == 0 {
            slot.start
        } else {
            self.dtd.declarations()[slot.start as usize].start
        };
        Text {
            raw: part(self.dtd.storage.text(), start as usize, slot.end as usize),
            mode: Mode::Value,
            plain: slot.link & PLAIN != 0,
        }
    }

    /// The link of the innermost declaration of `prefix`, or of the default namespace for an empty `prefix`.
    fn lookup(&self, prefix: &[u8]) -> Option<u32> {
        let (text, declarations) = (
            self.dtd.storage.text().as_bytes(),
            &self.scratch[self.scratch.len() - self.bindings..],
        );
        // The prefix of a declaration follows `xmlns:`. `xmlns` alone declares the default namespace.
        let declared = |slot: &Slot| text.get(slot.at as usize + 6..slot.at as usize + slot.len as usize);
        let innermost = declarations
            .iter()
            .position(|slot| declared(slot).unwrap_or_default() == prefix)?;
        Some(FIRST + index(self.bindings - 1 - innermost))
    }

    /// The namespace URI of `link`, as written, and whether decoding leaves it so.
    fn linked(&self, link: u32) -> (&'a str, bool) {
        match link & LINK {
            NONE => ("", true),
            XML => (XML_NAMESPACE, true),
            XMLNS => (XMLNS_NAMESPACE, true),
            link => {
                let uri = self.uri((link - FIRST) as usize);
                (uri.raw, uri.plain)
            }
        }
    }

    /// The namespace of the open element, whose name has the prefix `prefix`, or `None` when no declaration binds it.
    /// The declaration stays in scope until after the end token.
    fn bind(&mut self, prefix: &[u8]) -> Option<(&'a str, bool)> {
        let link = match prefix {
            b"xml" => XML,
            b"xmlns" => return None,
            prefix => self.lookup(prefix)?,
        };
        self.scratch[self.depth - 1].link = link;
        Some(self.linked(link))
    }

    /// Puts the attributes of the open tag in input order.
    fn sort(&mut self) {
        let attrs = &mut self.scratch[self.depth..self.depth + self.attributes];
        if self.dtd.facts.elements != 0 {
            attrs.sort_unstable_by_key(|slot| {
                if slot.link & DEFAULT == 0 {
                    (0, slot.at)
                } else {
                    (1, slot.start)
                }
            });
        } else {
            attrs.sort_unstable_by_key(|slot| slot.at);
        }
    }

    /// Gives each attribute of the open tag with a prefix its namespace, refuses a repeated expanded name, and puts
    /// the attributes in input order.
    fn links(&mut self) -> Result<(), Error> {
        let mut unbound = None;
        let text = self.dtd.storage.text().as_bytes();
        for index in self.depth..self.depth + self.attributes {
            let slot = self.scratch[index];
            // `store` gave the other attributes their namespaces.
            if slot.prefix == 0 || slot.link & LINK != NONE {
                continue;
            }
            let prefix = &text[slot.at as usize..][..slot.prefix as usize];
            match self.lookup(prefix) {
                Some(link) => self.scratch[index].link |= link,
                None => {
                    let pos = self.attribute_offset(slot);
                    unbound = Some(unbound.map_or(pos, |at: usize| at.min(pos)));
                }
            }
        }
        if let Some(at) = unbound {
            return Err(Error::new(ErrorKind::Prefix, at));
        }
        if self.prefixed > 1 {
            self.repeated()?;
        }
        if self.prefixed > 1 || self.attributes > LINEAR {
            self.sort();
        }
        Ok(())
    }

    /// Refuses two attributes of the open tag with one namespace and local name, and sorts the attributes by them.
    fn repeated(&mut self) -> Result<(), Error> {
        for index in self.depth..self.depth + self.attributes {
            let link = self.scratch[index].link & LINK;
            if link >= FIRST {
                self.first(link);
            }
        }
        let text = self.dtd.storage.text();
        let tag = self.scratch[self.depth - 1].at - 1;
        let (open, declarations) = self.scratch.split_at_mut(self.scratch.len() - self.bindings);
        let attributes = &mut open[self.depth..self.depth + self.attributes];
        // An expanded name is the local part and the link of the first declaration of its URI.
        let key = |slot: &Slot| {
            let link = slot.link & LINK;
            let first = link.checked_sub(FIRST).map_or(link, |n| {
                declarations[declarations.len() - 1 - n as usize].link & !PLAIN
            });
            let name = named(text, *slot);
            let local = if slot.prefix == 0 {
                name
            } else {
                from(name, slot.prefix as usize + 1)
            };
            (local, first)
        };
        attributes.sort_unstable_by(|a, b| key(a).cmp(&key(b)).then(a.at.cmp(&b.at)));
        let repeated = attributes
            .array_windows()
            .filter(|[a, b]| key(a) == key(b))
            .map(|[a, b]| if (a.link | b.link) & DEFAULT == 0 { b.at } else { tag })
            .min();
        repeated.map_or(Ok(()), |at| Err(Error::new(ErrorKind::Duplicate, at as usize)))
    }

    /// Records in declaration `link` the link of the first declaration in scope with the same URI, once for each
    /// declaration. That declaration stays in scope as long as this one, so equal URIs share one link.
    fn first(&mut self, link: u32) {
        let n = (link - FIRST) as usize;
        if self.declared(n).link & !PLAIN != NONE {
            return;
        }
        let uri = self.uri(n);
        let first = (0..n).find(|&m| self.uri(m).same(&uri)).unwrap_or(n);
        let slot = self.scratch.len() - 1 - n;
        self.scratch[slot].link |= FIRST + index(first);
    }

    /// The name of an open element, with its namespace. While the element is the innermost one open, its name with no
    /// prefix is in the default namespace in scope.
    #[inline(always)]
    fn opened(&self, slot: Slot) -> Name<'a> {
        let (namespace, plain) = if slot.prefix == 0 {
            self.default
        } else {
            self.linked(slot.link)
        };
        Name {
            written: self.open(slot),
            namespace,
            prefix: slot.prefix,
            plain,
        }
    }

    /// The token of an attribute of the open tag.
    #[inline(always)]
    fn attribute(&self, slot: Slot) -> (usize, Token<'a>) {
        let value = self.value(slot);
        // Most attributes are in no namespace. A call keeps the other case out of the loop of each token.
        let (namespace, plain) = match slot.link & LINK {
            NONE => ("", true),
            link => self.linked_out(link),
        };
        let name = Name {
            written: self.open(slot),
            namespace,
            prefix: slot.prefix,
            plain,
        };
        (self.attribute_offset(slot), Token::Attribute(name, value))
    }

    /// [`linked`](Self::linked), out of the loop of each token.
    #[inline(never)]
    fn linked_out(&self, link: u32) -> (&'a str, bool) {
        self.linked(link)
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
            let text = if self.dtd.depth == 0 {
                Text::new(data, Mode::Cdata)
            } else {
                Text {
                    raw: data,
                    mode: Mode::Cdata,
                    plain: true,
                }
            };
            Ok((at, Token::Cdata(text)))
        } else if ["<!--", "<![CDATA[", "<!DOCTYPE"]
            .iter()
            .any(|form| form.starts_with(rest))
        {
            Err(self.end())
        } else {
            Err(Error::new(ErrorKind::Syntax, at))
        }
    }

    /// Closes the open element with the `End` token at `at`.
    #[inline(always)]
    fn close(&mut self, at: usize) -> (usize, Token<'a>) {
        self.depth -= 1;
        let open = self.scratch[self.depth];
        let name = self.opened(open);
        if open.end as usize != self.bindings {
            self.unbind(open.end as usize);
        }
        self.state = if self.depth == 0 { State::Epilog } else { State::Content };
        (at, Token::End(name))
    }

    /// Ends the scope of each declaration from declaration `height`, and finds the default namespace in scope again.
    #[cold]
    fn unbind(&mut self, height: usize) {
        self.bindings = height;
        if self.defined.is_some_and(|n| n >= height) {
            let link = self.lookup(b"");
            self.defined = link.map(|link| (link - FIRST) as usize);
            self.default = link.map_or(("", true), |link| self.linked(link));
        }
    }

    #[inline(always)]
    fn data(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        let at = self.at;
        let (end, spelling) = self.scan(at, None)?;
        if end == at {
            return self.expand();
        }
        self.limit(at, end - at)?;
        self.at = end;
        Ok(Some((
            at,
            Token::Text(Text {
                raw: part(self.text, at, end),
                mode: if self.dtd.depth == 0 {
                    Mode::Data
                } else {
                    Mode::Replacement
                },
                plain: spelling == Spelling::Plain,
            }),
        )))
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

    /// The end of character data from `at`: the next `<`, or the closing `quote` of a value. The spelling
    /// tells the caller whether to decode references or expand a general entity.
    fn scan(&mut self, mut at: usize, quote: Option<u8>) -> Result<(usize, Spelling), Error> {
        let mut spelling = Spelling::Plain;
        loop {
            at = self.find(at, if quote.is_some() { Class::Value } else { Class::Text });
            let Some(&byte) = self.text.as_bytes().get(at) else {
                // Only markup and a reference end the text of a document. An entity can end in a text.
                return if quote.is_none() && self.dtd.depth != 0 {
                    Ok((at, spelling))
                } else {
                    Err(self.end())
                };
            };
            match byte {
                b'<' if quote.is_none() => return Ok((at, spelling)),
                b'<' => return Err(Error::new(ErrorKind::Syntax, at)),
                b'&' => {
                    let rest = from(self.text, at + 1);
                    let len = match reference(rest) {
                        Ok((_, len)) => len,
                        Err(ErrorKind::Entity) if self.dtd.facts.seen => {
                            if quote.is_none() {
                                return Ok((at, spelling));
                            }
                            spelling = Spelling::Rewrite;
                            name_len(rest)
                        }
                        Err(kind) => return Err(Error::new(kind, at)),
                    };
                    at += len + 2;
                }
                b']' if quote.is_none() && from(self.text, at).starts_with("]]>") => {
                    return Err(Error::new(ErrorKind::Syntax, at));
                }
                _ if Some(byte) == quote => return Ok((at, spelling)),
                b'\r' => {
                    // A pair from character references in a replacement gives two spaces in an attribute.
                    if quote.is_some() && self.dtd.depth != 0 {
                        spelling = Spelling::Rewrite;
                    }
                    at += 1;
                }
                b'\t' | b'\n' if quote.is_some() => at += 1,
                _ => {
                    at += 1;
                    continue;
                }
            }
            if spelling == Spelling::Plain {
                spelling = Spelling::Escaped;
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

    /// The `Name` at the cursor. [`colon`](Self::colon) takes its colons.
    fn name(&mut self) -> Result<&'a str, Error> {
        let start = self.at;
        let text = self.text.as_bytes();
        self.colon = Colon::None;
        let len = match text.get(start) {
            Some(&byte) if byte != b':' && holds(NAME_START, byte) => {
                let end = self.find(start + 1, Class::NameEnd);
                match text.get(end) {
                    // The kernel stops at a colon, then at the end of a local part of ASCII bytes.
                    Some(b':')
                        if text
                            .get(end + 1)
                            .is_some_and(|&next| next != b':' && holds(NAME_START, next)) =>
                    {
                        let last = self.find(end + 2, Class::NameEnd);
                        if text.get(last).is_some_and(|&next| next == b':' || !next.is_ascii()) {
                            self.colons(start, end)
                        } else {
                            self.colon = Colon::Prefix(index(end - start));
                            last - start
                        }
                    }
                    Some(&next) if next == b':' || !next.is_ascii() => self.colons(start, end),
                    _ => end - start,
                }
            }
            _ => self.colons(start, start),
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

    /// The length of the `Name` at `start`, or zero for none. Its first `end - start` bytes are ASCII `NameChar` bytes
    /// other than the colon. Sets [`colon`](Self::colon).
    #[inline(never)]
    fn colons(&mut self, start: usize, end: usize) -> usize {
        let len = if end == start {
            name_len(from(self.text, start))
        } else {
            name_rest(from(self.text, start), end - start)
        };
        let name = part(self.text, start, start + len);
        self.colon = name.find(':').map_or(Colon::None, |first| qname(name, first));
        len
    }

    /// The length of the prefix of the last name, which starts at `at`, or 0 for a name with no prefix.
    fn prefix(&self, at: usize) -> Result<u32, Error> {
        match self.colon {
            Colon::None => Ok(0),
            Colon::Prefix(prefix) => Ok(prefix),
            Colon::Refused(_, refused) => Err(Error::new(ErrorKind::Name, at + refused)),
        }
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

    /// The name of an open element, of an attribute of the open tag, or of a declaration in scope.
    fn open(&self, slot: Slot) -> &'a str {
        named(self.dtd.storage.text(), slot)
    }

    /// The refusal at the end of the text.
    fn end(&self) -> Error {
        Error::new(
            if self.dtd.depth == 0 { self.bad } else { ErrorKind::End },
            self.text.len(),
        )
    }
}

impl<'a, 'r, 's> Element<'a, 'r, 's> {
    /// The name of the element, as written.
    #[must_use]
    pub fn name(&self) -> &'a str {
        self.reader.open(self.reader.scratch[self.depth - 1])
    }

    /// The local part of the name: the name after its prefix and colon.
    #[must_use]
    pub fn local(&self) -> &'a str {
        self.reader.opened(self.reader.scratch[self.depth - 1]).local()
    }

    /// The namespace URI of the element, or `None` for an element in no namespace.
    #[must_use]
    pub fn namespace(&self) -> Option<Text<'a>> {
        self.reader.opened(self.reader.scratch[self.depth - 1]).namespace()
    }

    /// Whether the element has the namespace URI `namespace` and the local part `local`, as [`Name::is`] compares.
    #[must_use]
    pub fn is(&self, namespace: &str, local: &str) -> bool {
        self.reader
            .opened(self.reader.scratch[self.depth - 1])
            .is(namespace, local)
    }

    /// The byte offset of the start tag in the input.
    #[must_use]
    #[inline]
    pub fn offset(&self) -> usize {
        self.reader.input(self.reader.scratch[self.depth - 1].at as usize - 1)
    }

    /// Looks up an explicit or default attribute by its name as written.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<Text<'a>> {
        let r = &self.reader;
        let slot = r.scratch[self.depth..self.depth + r.attributes]
            .iter()
            .find(|&&s| r.open(s) == name)?;
        Some(r.value(*slot))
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
    /// Ignores comments and instructions. One unchanged part borrows its text from the reader storage.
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

    /// The secret text of the element, in a reader of [`read_secret`](super::read_secret). It borrows the input, so the
    /// caller owns and clears each copy of the secret.
    ///
    /// The element holds only this text, in ASCII, with no reference, `>`, or carriage return. The bytes of another text
    /// are not its value, so the call refuses it.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::PublicReader`] in a reader of [`read`](super::read), [`ErrorKind::Type`] for another text or a child
    /// element, comment, CDATA section, or instruction, or a refusal of the document.
    ///
    /// ```
    /// use rscodec::{
    ///     with_dit,
    ///     xml::{self, Error, ErrorKind, Limits, Slot},
    /// };
    ///
    /// # fn main() -> Result<(), Box<dyn core::error::Error>> {
    /// let response = b"<Credentials><AccessKeyId>AKIAIOSFODNN7EXAMPLE</AccessKeyId>\
    ///     <SecretAccessKey>wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY</SecretAccessKey></Credentials>";
    /// let limits = Limits {
    ///     input_bytes_max: 4096,
    ///     depth_max: 4,
    ///     name_bytes_max: 64,
    ///     attributes_max: 4,
    ///     text_bytes_max: 2048,
    ///     bindings_max: 1,
    ///     expansion_bytes_max: 0,
    ///     entity_depth_max: 0,
    /// };
    /// let key = with_dit(|dit| {
    ///     xml::read_secret(dit, response, &limits, &mut [Slot::EMPTY; 8], |reader| {
    ///         let mut fields = reader.root()?.children();
    ///         while let Some(field) = fields.next()? {
    ///             if field.is("", "SecretAccessKey") {
    ///                 return field.text_secret(dit);
    ///             }
    ///         }
    ///         Err(Error::new(ErrorKind::Type, 0))
    ///     })
    /// })??;
    /// assert_eq!(key.len(), 40);
    /// # Ok(())
    /// # }
    /// ```
    pub fn text_secret(self, dit: &crate::Dit) -> Result<&'a str, Error> {
        dit.renew();
        if self.reader.timing == Timing::Public {
            return Err(Error::new(ErrorKind::PublicReader, self.offset()));
        }
        let reader = self.reader;
        let start = reader.at;
        // An empty-element tag has no text.
        if reader.state == State::Content {
            let len = secret_len(from(reader.text, start).as_bytes())
                .ok_or_else(|| Error::new(ErrorKind::Type, reader.input(start)))?;
            reader.mapped(reader.limit(start, len))?;
            reader.at += len;
        }
        let text = part(reader.text, start, reader.at);
        match reader.next()? {
            Some((at, token)) if !matches!(token, Token::End(_)) => Err(Error::new(ErrorKind::Type, at)),
            _ => Ok(text),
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
                    return Ok(Some(self.reader.element()));
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

/// The length of the secret text before the next `<`, or `None` for a text that decoding changes or that XML refuses.
/// Each other test of a byte only sets a flag, so no branch and no address depends on the text.
#[inline(never)]
fn secret_len(text: &[u8]) -> Option<usize> {
    let (mut len, mut refused) = (0, false);
    while let Some(&byte) = text.get(len)
        && byte != b'<'
    {
        refused |= (byte == b'&') | (byte == b'>') | (byte == b'\r') | !byte.is_ascii();
        len += 1;
    }
    (!refused).then_some(len)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "input, converted text and rewrites each fit in u32, and each declaration needs at least one byte"
)]
const fn index(at: usize) -> u32 {
    at as u32
}

/// The name of `slot` in `text`.
fn named(text: &str, slot: Slot) -> &str {
    part(text, slot.at as usize, slot.at as usize + slot.len as usize)
}

/// The colons of `name`, whose first colon is at `first`. A name with a colon must be a `QName` of Namespaces in
/// XML 1.0: two names with no colon, and a colon between them.
fn qname(name: &str, first: usize) -> Colon {
    let local = from(name, first + 1);
    let starts = match local.as_bytes().first() {
        Some(&byte) if byte.is_ascii() => byte != b':' && holds(NAME_START, byte),
        _ => local.chars().next().is_some_and(is_name_start),
    };
    if first == 0 || !starts {
        return Colon::Refused(first, first);
    }
    match local.bytes().position(|byte| byte == b':') {
        Some(second) => Colon::Refused(first, first + 1 + second),
        None => Colon::Prefix(index(first)),
    }
}

/// Whether an XML declaration or a text declaration starts at `at` of `text`.
fn has_declaration(text: &str, at: usize) -> bool {
    from(text, at)
        .strip_prefix("<?xml")
        .is_some_and(|rest| rest.starts_with([' ', '\t', '\n', '\r', '?']))
}

/// The offset and the value of the version, of the encoding, and of the standalone flag of a declaration.
type Declared<'a> = [Option<(usize, &'a str)>; 3];

/// The XML declaration at `at` of `text`: a version of 1.x, then an encoding and a standalone flag as options, in
/// that order. For the text declaration of an `entity`, the version is the option, the encoding is not, and no
/// standalone flag follows (XML 1.0 section 4.3.1). Gives the offset after the declaration, and its values.
/// Each caller holds its own copy, so the values of a document stay in registers.
#[inline(always)]
fn declaration(text: &str, mut at: usize, entity: bool) -> Result<(usize, Declared<'_>), Error> {
    const NAMES: [&str; 3] = ["version", "encoding", "standalone"];
    let end = |at: usize| {
        let kind = if at == text.len() {
            ErrorKind::End
        } else {
            ErrorKind::Syntax
        };
        Error::new(kind, at)
    };
    let (mut next, mut values) = (0, [None; 3]);
    at += 5;
    loop {
        let start = space(text, at);
        let spaced = start > at;
        at = start;
        // The declaration of a document needs its version, and that of an entity its encoding.
        if from(text, at).starts_with("?>") && next > usize::from(entity) {
            return Ok((at + 2, values));
        }
        // Each name comes once, in the order of `NAMES`. The version of a document comes first.
        let found = NAMES.iter().position(|name| from(text, at).starts_with(name));
        let index = found
            .filter(|&index| {
                spaced && index >= next && index + usize::from(entity) < 3 && (next > 0 || index == 0 || entity)
            })
            .ok_or_else(|| end(at))?;
        at = space(text, at + NAMES[index].len());
        if text.as_bytes().get(at) != Some(&b'=') {
            return Err(end(at));
        }
        at = space(text, at + 1);
        let quote = text
            .as_bytes()
            .get(at)
            .copied()
            .filter(|&quote| quote == b'"' || quote == b'\'');
        let quote = char::from(quote.ok_or_else(|| Error::new(ErrorKind::Syntax, at))?);
        let start = at + 1;
        let len = from(text, start)
            .find(quote)
            .ok_or_else(|| Error::new(ErrorKind::End, text.len()))?;
        let value = part(text, start, start + len);
        let valid = match index {
            0 => value
                .strip_prefix("1.")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())),
            1 => true,
            _ => value == "yes" || value == "no",
        };
        if !valid {
            return Err(Error::new(ErrorKind::Syntax, start));
        }
        values[index] = Some((start, value));
        at = start + len + 1;
        next = index + 1;
    }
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
