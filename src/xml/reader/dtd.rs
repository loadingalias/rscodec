//! The DTD of XML 1.0: the internal subset, and the external subset and entities that the caller supplies. The reader
//! checks the grammar of a declaration, not its validity.

use core::fmt;

use super::{
    Colon, Error, ErrorKind, External, Limit, Limits, Reader, Slot, declaration, from, has_declaration, index,
    name_len, named, part, qname, reference, space, storage::Storage, utf8,
};
use crate::xml::{encoding::Encoding, is_name_char, kernel::Kernel};

/// A declaration in the document or in the text of an entity.
struct Cursor<'a, 'l> {
    text: &'a str,
    at: usize,
    limits: &'l Limits,
}

impl<'a> Cursor<'a, '_> {
    fn rest(&self) -> &'a str {
        from(self.text, self.at)
    }

    fn syntax(&self) -> Error {
        Error::new(
            if self.at == self.text.len() {
                ErrorKind::End
            } else {
                ErrorKind::Syntax
            },
            self.at,
        )
    }

    fn take(&mut self, form: &str) -> bool {
        if self.rest().starts_with(form) {
            self.at += form.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, form: &str) -> Result<(), Error> {
        self.take(form).ok_or_else(|| self.syntax())
    }

    fn spaces(&mut self) -> bool {
        let start = self.at;
        self.at = space(self.text, self.at);
        self.at != start
    }

    fn name(&mut self) -> Result<&'a str, Error> {
        self.word(name_len(self.rest()))
    }

    fn word(&mut self, len: usize) -> Result<&'a str, Error> {
        if len == 0 {
            return Err(Error::new(ErrorKind::Name, self.at));
        }
        let max = self.limits.name_bytes_max as usize;
        if len > max {
            return Err(Error::new(ErrorKind::Limit(Limit::NameBytes), self.at + max));
        }
        let start = self.at;
        self.at += len;
        Ok(part(self.text, start, self.at))
    }

    /// An entity name, a notation name, or an instruction target.
    fn ncname(&mut self) -> Result<&'a str, Error> {
        let at = self.at;
        let name = self.name()?;
        if let Some(colon) = name.find(':') {
            return Err(Error::new(ErrorKind::Name, at + colon));
        }
        Ok(name)
    }

    /// A name of an element or an attribute. Its prefix needs no binding in the DTD.
    fn qualified(&mut self) -> Result<&'a str, Error> {
        let at = self.at;
        let name = self.name()?;
        if let Some(first) = name.find(':')
            && let Colon::Refused(_, bad) = qname(name, first)
        {
            return Err(Error::new(ErrorKind::Name, at + bad));
        }
        Ok(name)
    }

    fn literal(&mut self) -> Result<&'a str, Error> {
        let Some(quote @ ('\'' | '"')) = self.rest().chars().next() else {
            return Err(self.syntax());
        };
        self.at += 1;
        self.until(if quote == '\'' { "'" } else { "\"" })
    }

    fn until(&mut self, end: &str) -> Result<&'a str, Error> {
        let rest = self.rest();
        let len = rest
            .find(end)
            .ok_or_else(|| Error::new(ErrorKind::End, self.text.len()))?;
        let max = self.limits.text_bytes_max as usize;
        if len > max {
            return Err(Error::new(ErrorKind::Limit(Limit::TextBytes), self.at + max));
        }
        self.at += len + end.len();
        Ok(part(rest, 0, len))
    }
}

// The kind of an entity is in `prefix`. An attribute has the offset of its element name there, always above `ID`,
// with the length of that name above the low bit of `link`.
const GENERAL: u32 = 0;
const PARAMETER: u32 = 1;
/// The identifier of the external entity in the slot before it: the system literal in `at` and `len`, the public
/// literal in `start` and `end`, and the base in `link`.
const ID: u32 = 2;
// The source of an entity is in the low bits of `link`.
const INTERNAL: u32 = 0;
const EXTERNAL: u32 = 1;
const UNPARSED: u32 = 2;
const SOURCE: u32 = 3;
/// The external subset or a parameter entity holds the declaration of the entity.
const OUTSIDE: u32 = 4;
/// The base of an identifier that the external subset gives. Another base is 0 for the document, or the slot of
/// the identifier of the external entity that gives it.
const SUBSET: u32 = u32::MAX;

/// Where a reference stands. It decides the entity that the reference can name and the text that can follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Content, at this element depth.
    Content(usize),
    /// An attribute value, which no external entity can enter.
    Value,
    /// Between declarations, with this count of conditional sections open. The entity holds whole declarations.
    Between(usize),
    /// In a declaration or in an entity value.
    Within,
}

/// The identifier of an external entity or of the external subset, as its declaration writes it.
#[derive(Clone, Copy)]
pub struct ExternalId<'x> {
    text: &'x str,
    declarations: &'x [Slot],
    subset: Slot,
    id: Slot,
}

impl<'x> ExternalId<'x> {
    /// The system identifier, as written. The reader resolves no relative reference.
    #[must_use]
    pub fn system(&self) -> &'x str {
        named(self.text, self.id)
    }

    /// The public identifier, as written, or `None` for an identifier with `SYSTEM`.
    #[must_use]
    pub fn public(&self) -> Option<&'x str> {
        (self.id.start != 0).then(|| part(self.text, self.id.start as usize, self.id.end as usize))
    }

    /// The external entity or external subset whose text holds the declaration, or `None` for the document. A
    /// relative system identifier is relative to it (XML 1.0 section 4.2.2).
    #[must_use]
    pub fn base(&self) -> Option<Self> {
        // An entity opens only after its declaration, so each base has a lower slot and the chain ends.
        let id = match self.id.link {
            0 => return None,
            SUBSET => self.subset,
            slot => *self.declarations.get(slot as usize)?,
        };
        Some(Self { id, ..*self })
    }
}

impl fmt::Debug for ExternalId<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalId")
            .field("public", &self.public())
            .field("system", &self.system())
            .finish_non_exhaustive()
    }
}

/// The callback of the caller, which has no text form.
struct Source<'s>(Option<&'s mut External<'s>>);

impl fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Some(_)" } else { "None" })
    }
}

/// What the reader keeps of the XML declaration and of the DTD. A session holds it from one piece to the next.
#[derive(Clone, Copy, Debug)]
pub(super) struct Facts {
    /// The reader read the DOCTYPE to its end.
    pub(super) seen: bool,
    pub(super) standalone: bool,
    /// The document declares a version after 1.0, so an external entity can declare one too.
    pub(super) later: bool,
    /// The document names an external subset that the reader did not read. It can declare each entity.
    unread: bool,
    parameter: bool,
    pub(super) attributes: bool,
    /// The count of the declarations.
    count: usize,
    /// The bytes that expansion can still use.
    pub(super) remaining: u32,
    /// The identifier of the external subset.
    subset: Slot,
}

impl Facts {
    pub(super) const fn new(limits: &Limits) -> Self {
        Self {
            seen: false,
            standalone: false,
            later: false,
            unread: false,
            parameter: false,
            attributes: false,
            count: 0,
            remaining: limits.expansion_bytes_max,
            subset: Slot::EMPTY,
        }
    }
}

#[derive(Debug)]
pub(super) struct Dtd<'a, 's> {
    pub(super) storage: Storage<'a>,
    pub(super) facts: Facts,
    in_parameter: bool,
    // The declarations grow from the start. Each open group of a content model takes a slot after them, and each
    // active entity takes a frame from the end. A frame keeps the cursor of its reference in `at` and `len`, the
    // element depth in `prefix`, and the name offset of its entity in `link`. `start` is the base that an external
    // entity gives to its declarations, else 0. `end` is one more than the sections open at the reference to an
    // entity that holds whole declarations, else 0.
    pub(super) slots: &'s mut [Slot],
    groups: usize,
    entities: usize,
    pub(super) depth: usize,
    pub(super) origin: usize,
    source: Source<'s>,
}

impl<'a, 's> Dtd<'a, 's> {
    pub(super) fn new(text: &'a str, limits: &Limits, external: Option<&'s mut External<'s>>) -> Self {
        Self {
            storage: Storage::new(text, &mut []),
            facts: Facts::new(limits),
            in_parameter: false,
            slots: &mut [],
            groups: 0,
            entities: 0,
            depth: 0,
            origin: 0,
            source: Source(external),
        }
    }

    pub(super) fn declarations(&self) -> &[Slot] {
        &self.slots[..self.facts.count]
    }

    /// The first slot of the frames, which is that of the innermost open entity.
    fn top(&self) -> usize {
        self.slots.len() - self.depth
    }

    fn add(&mut self, entry: Slot) -> Result<(), Error> {
        if self.facts.count == self.top() {
            return Err(Error::new(ErrorKind::Scratch, entry.at as usize));
        }
        self.slots[self.facts.count] = entry;
        self.facts.count += 1;
        Ok(())
    }

    fn entity(&self, kind: u32, name: &str) -> Option<usize> {
        let text = self.storage.text();
        self.declarations()
            .iter()
            .position(|s| s.prefix == kind && named(text, *s) == name)
    }

    pub(super) fn applies(&self, slot: Slot, element: &str) -> bool {
        let owner = slot.prefix as usize;
        slot.prefix > ID && part(self.storage.text(), owner, owner + (slot.link >> 1) as usize) == element
    }

    pub(super) fn tokenized(&self, element: &str, name: &str) -> bool {
        self.declarations()
            .iter()
            .any(|&s| s.link & 1 != 0 && self.applies(s, element) && named(self.storage.text(), s) == name)
    }

    pub(super) fn charge(&mut self, bytes: u32, at: usize) -> Result<(), Error> {
        self.facts.remaining = self
            .facts
            .remaining
            .checked_sub(bytes.max(1))
            .ok_or_else(|| Error::new(ErrorKind::Limit(Limit::ExpansionBytes), at))?;
        Ok(())
    }

    /// Asks the caller for the external entity of `id`, and stores its text in UTF-8 with one line feed for each line
    /// end (XML 1.0 section 2.11). Gives the range of its replacement text, which follows the text declaration, or
    /// `None` when the caller gives no data.
    fn load(&mut self, id: Slot, at: usize) -> Result<Option<(u32, u32)>, Error> {
        let refuse = |kind| Error::new(kind, at);
        let Some(source) = &mut self.source.0 else {
            return Ok(None);
        };
        // Each entity costs one byte or more, so a spent budget refuses before the call.
        if self.facts.remaining == 0 {
            return Err(refuse(ErrorKind::Limit(Limit::ExpansionBytes)));
        }
        let Some(bytes) = source(ExternalId {
            text: self.storage.text(),
            declarations: &self.slots[..self.facts.count],
            subset: self.facts.subset,
            id,
        }) else {
            return Ok(None);
        };
        let form = Encoding::utf16(bytes);
        // Each other encoding writes the declaration in ASCII, so the name is readable before the conversion.
        let (ascii, bad) = utf8(bytes);
        let encoding = match form {
            Some(form) => form,
            None => {
                let (_, bom, name) = text_declaration(ascii, self.facts.later).map_err(refuse)?;
                Encoding::of(None, bom, name).ok_or_else(|| refuse(ErrorKind::Encoding))?
            }
        };
        let start = self.storage.text().len();
        self.storage.write(at, |free| {
            let len = if encoding == Encoding::Utf8 {
                if bad != ErrorKind::End {
                    return Err(refuse(bad));
                }
                free.get_mut(..bytes.len())
                    .ok_or_else(|| refuse(ErrorKind::Buffer))?
                    .copy_from_slice(bytes);
                bytes.len()
            } else {
                let mut out = &mut *free;
                let (text, bad) = encoding
                    .convert(bytes, &mut out)
                    .map_err(|error| refuse(error.kind()))?;
                if bad != ErrorKind::End {
                    return Err(refuse(bad));
                }
                text.len()
            };
            Ok(line_feeds(&mut free[..len]))
        })?;
        let text = from(self.storage.text(), start);
        let (skip, bom, name) = text_declaration(text, self.facts.later).map_err(refuse)?;
        if Encoding::of(form, bom, name).is_none() {
            return Err(refuse(ErrorKind::Encoding));
        }
        if Kernel::Portable.non_char(text).is_some() {
            return Err(refuse(ErrorKind::Character));
        }
        Ok(Some((index(start + skip), index(start + text.len()))))
    }

    /// The external entity that the cursor reads: the base of an identifier that a declaration gives there.
    fn base(&self) -> u32 {
        self.slots[self.top()..]
            .iter()
            .map(|frame| frame.start)
            .find(|&base| base != 0)
            .unwrap_or(0)
    }

    /// Opens the entity of the reference at the cursor. Checks and charges the complete replacement before the first
    /// byte of its text is read.
    fn enter(&mut self, cursor: &mut Cursor<'a, '_>, place: Place) -> Result<(), Error> {
        let at = cursor.at;
        cursor.at += 1;
        let name = cursor.ncname()?;
        cursor.expect(";")?;
        let kind = match place {
            Place::Content(_) | Place::Value => GENERAL,
            Place::Between(_) | Place::Within => PARAMETER,
        };
        let Some(slot) = self.entity(kind, name) else {
            let error = if self.facts.unread && !self.facts.standalone {
                ErrorKind::External
            } else {
                ErrorKind::Entity
            };
            return Err(Error::new(error, at));
        };
        let mut entry = self.slots[slot];
        let external = entry.link & SOURCE == EXTERNAL;
        let open = entry.link & SOURCE == INTERNAL || external && place != Place::Value;
        if !open || entry.link & OUTSIDE != 0 && self.facts.standalone && !self.in_parameter {
            return Err(Error::new(ErrorKind::Entity, at));
        }
        let top = self.top();
        if self.slots[top..].iter().any(|s| s.link == entry.at) {
            return Err(Error::new(ErrorKind::Recursive, at));
        }
        if self.depth >= usize::from(cursor.limits.entity_depth_max) {
            return Err(Error::new(ErrorKind::Limit(Limit::EntityDepth), at));
        }
        // The text of an external entity starts after the document, so 0 marks one that the caller did not give yet.
        if external && entry.start == 0 {
            let id = self.slots.get(slot + 1).copied().unwrap_or(Slot::EMPTY);
            (entry.start, entry.end) = self.load(id, at)?.ok_or_else(|| Error::new(ErrorKind::External, at))?;
            self.slots[slot] = entry;
        }
        self.charge(entry.end - entry.start, at)?;
        if self.facts.count + self.groups >= top {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        if self.depth == 0 {
            self.origin = at;
            self.in_parameter = kind == PARAMETER;
        }
        self.slots[top - 1] = Slot {
            at: index(cursor.at),
            len: index(cursor.text.len()),
            prefix: match place {
                Place::Content(height) => index(height),
                _ => 0,
            },
            start: if external { index(slot + 1) } else { 0 },
            end: match place {
                Place::Between(sections) => index(sections + 1),
                _ => 0,
            },
            link: entry.at,
        };
        self.depth += 1;
        cursor.text = part(self.storage.text(), 0, entry.end as usize);
        cursor.at = entry.start as usize;
        Ok(())
    }

    /// The frame of the innermost open entity.
    fn frame(&self) -> Slot {
        self.slots[self.top()]
    }

    pub(super) fn height(&self) -> usize {
        self.frame().prefix as usize
    }

    fn leave(&mut self, cursor: &mut Cursor<'a, '_>) {
        let frame = self.frame();
        self.depth -= 1;
        self.in_parameter &= self.depth != 0;
        cursor.text = part(self.storage.text(), 0, frame.len as usize);
        cursor.at = frame.at as usize;
    }

    /// Skips whitespace in a declaration. In the text of an entity, a parameter reference and the end of an entity
    /// that the declaration opened are whitespace too (XML 1.0 section 4.4.8). An entity that holds whole
    /// declarations does not end in one.
    fn blank(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<bool, Error> {
        let mut skipped = cursor.spaces();
        while self.depth != 0 {
            if cursor.rest().is_empty() && self.frame().end == 0 {
                self.leave(cursor);
            } else if cursor.rest().starts_with('%') && name_len(from(cursor.rest(), 1)) != 0 {
                self.enter(cursor, Place::Within)?;
            } else {
                break;
            }
            cursor.spaces();
            skipped = true;
        }
        Ok(skipped)
    }

    fn separate(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        self.blank(cursor)?.ok_or_else(|| cursor.syntax())
    }

    /// A public literal, as its start and end.
    fn public_id(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(u32, u32), Error> {
        self.separate(cursor)?;
        let start = cursor.at + 1;
        let id = cursor.literal()?;
        if let Some(bad) = id
            .bytes()
            .position(|b| !b.is_ascii_alphanumeric() && !b" \r\n-'()+,./:=?;!*#@$_%".contains(&b))
        {
            return Err(Error::new(ErrorKind::Syntax, start + bad));
        }
        Ok((index(start), index(start + id.len())))
    }

    /// An external identifier, in the slot form of [`ID`].
    fn external_id(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<Slot, Error> {
        let (start, end) = if cursor.take("PUBLIC") {
            self.public_id(cursor)?
        } else {
            cursor.expect("SYSTEM")?;
            (0, 0)
        };
        self.separate(cursor)?;
        let at = cursor.at + 1;
        let system = cursor.literal()?;
        Ok(Slot {
            at: index(at),
            len: index(system.len()),
            prefix: ID,
            start,
            end,
            link: self.base(),
        })
    }

    fn notation(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        self.separate(cursor)?;
        cursor.ncname()?;
        self.separate(cursor)?;
        if cursor.take("PUBLIC") {
            self.public_id(cursor)?;
            if self.blank(cursor)? && !cursor.rest().starts_with('>') {
                cursor.literal()?;
            }
            Ok(())
        } else {
            self.external_id(cursor).map(|_| ())
        }
    }

    /// An element content model. Each open group keeps its separator in one slot.
    fn element(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        self.separate(cursor)?;
        cursor.qualified()?;
        self.separate(cursor)?;
        if cursor.take("EMPTY") || cursor.take("ANY") {
            return Ok(());
        }
        cursor.expect("(")?;
        self.blank(cursor)?;
        if cursor.take("#PCDATA") {
            self.blank(cursor)?;
            let mut names = false;
            while cursor.take("|") {
                names = true;
                self.blank(cursor)?;
                cursor.qualified()?;
                self.blank(cursor)?;
            }
            cursor.expect(")")?;
            if !cursor.take("*") && names {
                return Err(cursor.syntax());
            }
            return Ok(());
        }
        let mut separator = 0;
        loop {
            while cursor.take("(") {
                let group = self.facts.count + self.groups;
                if group >= self.top() {
                    return Err(Error::new(ErrorKind::Scratch, cursor.at - 1));
                }
                self.slots[group].link = separator;
                self.groups += 1;
                separator = 0;
                self.blank(cursor)?;
            }
            cursor.qualified()?;
            loop {
                if cursor.rest().starts_with(['?', '*', '+']) {
                    cursor.at += 1;
                }
                self.blank(cursor)?;
                if !cursor.take(")") {
                    break;
                }
                if self.groups == 0 {
                    if cursor.rest().starts_with(['?', '*', '+']) {
                        cursor.at += 1;
                    }
                    return Ok(());
                }
                self.groups -= 1;
                separator = self.slots[self.facts.count + self.groups].link;
            }
            let Some(&byte @ (b',' | b'|')) = cursor.rest().as_bytes().first() else {
                return Err(cursor.syntax());
            };
            if separator != 0 && separator != u32::from(byte) {
                return Err(cursor.syntax());
            }
            separator = u32::from(byte);
            cursor.at += 1;
            self.blank(cursor)?;
        }
    }

    /// Only CDATA keeps runs of spaces. The other types all use the same normalization.
    fn attribute_type(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<bool, Error> {
        let notation = cursor.take("NOTATION");
        if notation {
            self.separate(cursor)?;
        } else if !cursor.rest().starts_with('(') {
            let at = cursor.at;
            return match cursor.name()? {
                "CDATA" => Ok(false),
                "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS" => Ok(true),
                _ => Err(Error::new(ErrorKind::Syntax, at)),
            };
        }
        cursor.expect("(")?;
        loop {
            self.blank(cursor)?;
            if notation {
                cursor.ncname()?;
            } else {
                let rest = cursor.rest();
                let len = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
                cursor.word(len)?;
            }
            self.blank(cursor)?;
            if !cursor.take("|") {
                cursor.expect(")")?;
                return Ok(true);
            }
        }
    }

    /// The normalized value of an attribute. A refusal closes each entity that the value opened.
    pub(super) fn value(
        &mut self,
        start: usize,
        end: usize,
        tokenized: bool,
        limits: &Limits,
    ) -> Result<(u32, u32), Error> {
        let raw = part(self.storage.text(), start, end);
        if !raw.contains(['<', '&', '\t', '\n', '\r'])
            && (!tokenized || !(raw.starts_with(' ') || raw.ends_with(' ') || raw.contains("  ")))
        {
            return Ok((index(start), index(end)));
        }
        let depth = self.depth;
        self.rewrite(start, end, tokenized, limits).map_err(|error| {
            let at = if self.depth == depth {
                error.offset()
            } else {
                self.origin
            };
            self.depth = depth;
            Error::new(error.kind(), at)
        })
    }

    /// A reference in a value cannot end the surrounding literal. Each entity has its own end.
    fn rewrite(&mut self, start: usize, end: usize, tokenized: bool, limits: &Limits) -> Result<(u32, u32), Error> {
        let text = self.storage.text();
        let mut cursor = Cursor {
            text: part(text, 0, end),
            at: start,
            limits,
        };
        let depth = self.depth;
        let mut pending = false;
        loop {
            let Some(mut c) = cursor.rest().chars().next() else {
                if self.depth == depth {
                    break;
                }
                self.leave(&mut cursor);
                continue;
            };
            let at = cursor.at;
            match c {
                '<' => return Err(Error::new(ErrorKind::Syntax, at)),
                '&' => match reference(from(cursor.text, at + 1)) {
                    Ok((ch, len)) => {
                        c = ch;
                        cursor.at += len + 2;
                    }
                    Err(ErrorKind::Entity) => {
                        self.enter(&mut cursor, Place::Value)?;
                        continue;
                    }
                    Err(kind) => return Err(Error::new(kind, at)),
                },
                '\t' | '\n' | '\r' => {
                    cursor.at += 1;
                    if c == '\r' && self.depth == 0 {
                        cursor.take("\n");
                    }
                    c = ' ';
                }
                _ => cursor.at += c.len_utf8(),
            }
            if tokenized && c == ' ' {
                pending = self.storage.text().len() > text.len();
                continue;
            }
            if pending {
                self.storage.append(" ", at)?;
                pending = false;
            }
            self.storage.append(c.encode_utf8(&mut [0; 4]), at)?;
        }
        Ok((index(text.len()), index(self.storage.text().len())))
    }

    /// The replacement text of the entity value at the cursor. It keeps general references. Character references
    /// take effect here, and so do parameter references in the text of an entity, with each quote as data.
    fn replacement(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(u32, u32), Error> {
        let quote = cursor.rest().as_bytes().first().copied();
        cursor.at += 1;
        let (start, floor) = (cursor.at, self.depth);
        // The copy starts at the first change. `kept` starts the bytes of the open text that it lacks.
        let (mut copy, mut kept) = (None, start);
        loop {
            // A character outside ASCII changes nothing, and the cursor stops only at an ASCII byte.
            let plain = cursor.text.as_bytes().get(cursor.at..).unwrap_or_default();
            cursor.at += plain
                .iter()
                .position(|&byte| matches!(byte, b'%' | b'&' | b'\r') || Some(byte) == quote)
                .unwrap_or(plain.len());
            let at = cursor.at;
            let rest = cursor.rest();
            let change = match rest.as_bytes().first().copied() {
                None if self.depth == floor => return Err(Error::new(ErrorKind::End, at)),
                None => None,
                byte if byte == quote && self.depth == floor => break,
                Some(b'%') if self.depth == 0 => return Err(Error::new(ErrorKind::Syntax, at)),
                Some(b'%') => None,
                // The declaration normalized the line ends of an entity. A reference gave each one that remains.
                Some(b'\r') if self.depth == 0 => Some(('\n', 1 + usize::from(rest.starts_with("\r\n")))),
                Some(b'&') if rest.starts_with("&#") => {
                    let (c, len) = reference(from(rest, 1)).map_err(|kind| Error::new(kind, at))?;
                    Some((c, len + 2))
                }
                Some(b'&') => {
                    cursor.at += 1;
                    cursor.ncname()?;
                    cursor.expect(";")?;
                    continue;
                }
                Some(_) => {
                    cursor.at += 1;
                    continue;
                }
            };
            let begin = *copy.get_or_insert_with(|| self.storage.text().len());
            self.storage.append(part(cursor.text, kept, at), at)?;
            match change {
                Some((c, len)) => {
                    self.storage.append(c.encode_utf8(&mut [0; 4]), at)?;
                    cursor.at += len;
                }
                None if rest.is_empty() => self.leave(cursor),
                None => {
                    let end = self.storage.text().len();
                    self.enter(cursor, Place::Within)?;
                    // The text of an entity that the caller gave here follows the copy, so the copy moves after it.
                    if self.storage.text().len() != end {
                        copy = Some(self.storage.text().len());
                        self.storage.append(part(self.storage.text(), begin, end), at)?;
                    }
                }
            }
            kept = cursor.at;
        }
        let end = cursor.at;
        cursor.at += 1;
        let max = cursor.limits.text_bytes_max as usize;
        if end - start > max {
            return Err(Error::new(ErrorKind::Limit(Limit::TextBytes), start + max));
        }
        let Some(begin) = copy else {
            return Ok((index(start), index(end)));
        };
        self.storage.append(part(cursor.text, kept, end), start)?;
        Ok((index(begin), index(self.storage.text().len())))
    }

    fn entity_decl(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        self.separate(cursor)?;
        let kind = if cursor.take("%") {
            self.separate(cursor)?;
            PARAMETER
        } else {
            GENERAL
        };
        let at = cursor.at;
        let name = cursor.ncname()?;
        self.separate(cursor)?;
        let outside = if self.depth == 0 { 0 } else { OUTSIDE };
        let (start, end, link, id) = if cursor.rest().starts_with(['\'', '"']) {
            let (start, end) = self.replacement(cursor)?;
            (start, end, INTERNAL | outside, None)
        } else {
            let id = self.external_id(cursor)?;
            let unparsed = kind == GENERAL && self.blank(cursor)? && cursor.take("NDATA");
            if unparsed {
                self.separate(cursor)?;
                cursor.ncname()?;
                (0, 0, UNPARSED, None)
            } else {
                // Only the callback reads the identifier.
                (0, 0, EXTERNAL | outside, self.source.0.is_some().then_some(id))
            }
        };
        if kind == GENERAL
            && let Some((_, ch)) = crate::xml::PREDEFINED
                .into_iter()
                .find(|(body, _)| body.strip_suffix(';') == Some(name))
        {
            // XML 4.6 requires double escaping for lt and amp.
            let value = part(self.storage.text(), start as usize, end as usize);
            let numeric = value.starts_with("&#")
                && reference(from(value, 1)).is_ok_and(|(c, len)| c == ch && len + 2 == value.len());
            if !numeric && (matches!(ch, '<' | '&') || !value.chars().eq([ch])) {
                return Err(Error::new(ErrorKind::Entity, at));
            }
        } else if self.entity(kind, name).is_none() {
            self.add(Slot {
                at: index(at),
                len: index(name.len()),
                prefix: kind,
                start,
                end,
                link,
            })?;
            if let Some(id) = id {
                self.add(id)?;
            }
            self.entities += 1;
        }
        Ok(())
    }

    fn attlist(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        self.separate(cursor)?;
        let owner = cursor.at;
        let element = cursor.qualified()?;
        // The length shares `link` with the flag of a tokenized type.
        let owned = u32::try_from(element.len())
            .ok()
            .filter(|&len| len >> 31 == 0)
            .ok_or_else(|| Error::new(ErrorKind::Limit(Limit::NameBytes), owner))?;
        while self.blank(cursor)? && !cursor.rest().starts_with('>') {
            let at = cursor.at;
            let name = cursor.qualified()?;
            self.separate(cursor)?;
            let tokenized = self.attribute_type(cursor)?;
            self.separate(cursor)?;
            let (start, end) = if cursor.take("#REQUIRED") || cursor.take("#IMPLIED") {
                (0, 0)
            } else {
                if cursor.take("#FIXED") {
                    self.separate(cursor)?;
                }
                let pos = cursor.at + 1;
                let raw = cursor.literal()?;
                self.value(pos, pos + raw.len(), tokenized, cursor.limits)?
            };
            if !self
                .declarations()
                .iter()
                .any(|&s| self.applies(s, element) && named(self.storage.text(), s) == name)
            {
                self.add(Slot {
                    at: index(at),
                    len: index(name.len()),
                    prefix: index(owner),
                    start,
                    end,
                    link: u32::from(tokenized) | owned << 1,
                })?;
                self.facts.attributes = true;
            }
        }
        Ok(())
    }

    /// The start of a conditional section, after `<![`: the count of open sections after it. The reader skips an
    /// ignored section, which ends in the text that starts it.
    fn section(&mut self, cursor: &mut Cursor<'a, '_>, sections: usize) -> Result<usize, Error> {
        self.blank(cursor)?;
        let include = cursor.take("INCLUDE");
        if !include {
            cursor.expect("IGNORE")?;
        }
        self.blank(cursor)?;
        cursor.expect("[")?;
        if include {
            return Ok(sections + 1);
        }
        let mut open = 1_usize;
        while open != 0 {
            let rest = cursor.rest();
            let close = rest
                .find("]]>")
                .ok_or_else(|| Error::new(ErrorKind::End, cursor.text.len()))?;
            let inner = part(rest, 0, close).find("<![");
            open = if inner.is_some() { open + 1 } else { open - 1 };
            cursor.at += inner.unwrap_or(close) + 3;
        }
        Ok(sections)
    }

    /// The declarations of a subset. `]` ends the internal subset in the document. The end of its text ends the
    /// external subset, which is the entity at depth 1.
    fn subset(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        let mut sections = 0;
        loop {
            cursor.spaces();
            if self.depth == 0 && cursor.take("]") {
                break;
            }
            if cursor.rest().is_empty() && self.depth != 0 {
                // An entity that holds whole declarations also holds whole sections.
                let frame = self.frame();
                if frame.end != 0 && frame.end as usize != sections + 1 {
                    return Err(cursor.syntax());
                }
                self.leave(cursor);
                if frame.start == SUBSET {
                    return Ok(());
                }
                continue;
            }
            if cursor.rest().starts_with('%') {
                self.facts.parameter = true;
                self.enter(cursor, Place::Between(sections))?;
                continue;
            }
            if self.depth != 0 && cursor.take("<![") {
                sections = self.section(cursor, sections)?;
                continue;
            }
            if sections != 0 && cursor.take("]]>") {
                sections -= 1;
                continue;
            }
            if cursor.take("<!--") {
                cursor.until("--")?;
                cursor.expect(">")?;
                continue;
            }
            if cursor.take("<?") {
                if cursor.ncname()?.eq_ignore_ascii_case("xml") {
                    return Err(cursor.syntax());
                }
                if !cursor.take("?>") {
                    cursor.spaces().ok_or_else(|| cursor.syntax())?;
                    cursor.until("?>")?;
                }
                continue;
            }
            if cursor.take("<!ENTITY") {
                self.entity_decl(cursor)?;
            } else if cursor.take("<!ATTLIST") {
                self.attlist(cursor)?;
            } else if cursor.take("<!ELEMENT") {
                self.element(cursor)?;
            } else if cursor.take("<!NOTATION") {
                self.notation(cursor)?;
            } else {
                return Err(cursor.syntax());
            }
            self.blank(cursor)?;
            cursor.expect(">")?;
        }
        if sections == 0 { Ok(()) } else { Err(cursor.syntax()) }
    }

    /// Reads the external subset that the caller gives, after the internal subset, as one open entity. The DOCTYPE
    /// at `at` is its reference.
    fn external_subset(&mut self, at: usize, limits: &Limits) -> Result<(), Error> {
        if self.source.0.is_some() && limits.entity_depth_max == 0 {
            return Err(Error::new(ErrorKind::Limit(Limit::EntityDepth), at));
        }
        let Some((start, end)) = self.load(self.facts.subset, at)? else {
            return Ok(());
        };
        self.charge(end - start, at)?;
        let top = self.top();
        if self.facts.count >= top {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        // The subset has no reference in a text, so its frame has no cursor to restore.
        self.slots[top - 1] = Slot {
            start: SUBSET,
            end: 1,
            ..Slot::EMPTY
        };
        (self.depth, self.origin, self.in_parameter) = (1, at, true);
        let mut cursor = Cursor {
            text: part(self.storage.text(), 0, end as usize),
            at: start as usize,
            limits,
        };
        self.subset(&mut cursor)?;
        // After a subset that the reader read, a reference with no declaration breaks only a validity constraint.
        (self.facts.unread, self.facts.parameter) = (false, true);
        Ok(())
    }
}

/// The length of the byte-order mark and the text declaration at the start of the external entity `text`, whether
/// it has the mark, and the name of its encoding.
fn text_declaration(text: &str, later: bool) -> Result<(usize, bool, Option<&str>), ErrorKind> {
    let bom = text.starts_with('\u{feff}');
    let at = if bom { 3 } else { 0 };
    if !has_declaration(text, at) {
        return Ok((at, bom, None));
    }
    let (end, [version, encoding, _]) = declaration(text, at, true).map_err(|error| error.kind())?;
    // An entity of a document of version 1.0 has that version.
    if version.is_some_and(|(_, version)| version != "1.0" && !later) {
        return Err(ErrorKind::Syntax);
    }
    Ok((end, bom, encoding.map(|(_, name)| name)))
}

/// Puts one line feed for each line end of `text`, in place. Gives the new length.
fn line_feeds(text: &mut [u8]) -> usize {
    let (mut len, mut carriage) = (0, false);
    for at in 0..text.len() {
        let byte = text[at];
        if !(carriage && byte == b'\n') {
            text[len] = if byte == b'\r' { b'\n' } else { byte };
            len += 1;
        }
        carriage = byte == b'\r';
    }
    len
}

impl<'a, 's> Reader<'a, 's> {
    /// A call keeps the DTD out of the loop of each token.
    #[inline(never)]
    pub(super) fn doctype(&mut self) -> Result<(), Error> {
        let dtd = &mut self.dtd;
        if dtd.facts.seen {
            return Err(Error::new(ErrorKind::Syntax, self.at));
        }
        let mut cursor = Cursor {
            text: self.text,
            at: self.at + "<!DOCTYPE".len(),
            limits: &self.limits,
        };
        cursor.spaces().ok_or_else(|| cursor.syntax())?;
        cursor.qualified()?;
        let external = cursor.spaces() && cursor.rest().starts_with(['P', 'S']);
        if external {
            dtd.facts.subset = dtd.external_id(&mut cursor)?;
            dtd.facts.unread = true;
            cursor.spaces();
        }
        dtd.slots = core::mem::take(&mut self.scratch);
        if cursor.take("[") {
            dtd.subset(&mut cursor)?;
            cursor.spaces();
        }
        cursor.expect(">")?;
        if external {
            dtd.external_subset(self.at, &self.limits)?;
        }
        let frames = dtd.entities.min(usize::from(self.limits.entity_depth_max));
        let slots = core::mem::take(&mut dtd.slots);
        (dtd.slots, self.scratch) = slots
            .split_at_mut_checked(dtd.facts.count + frames)
            .ok_or_else(|| Error::new(ErrorKind::Scratch, self.at))?;
        dtd.facts.seen = true;
        self.at = cursor.at;
        Ok(())
    }

    pub(super) fn expand(&mut self) -> Result<Option<(usize, super::Token<'a>)>, Error> {
        let mut cursor = Cursor {
            text: self.text,
            at: self.at,
            limits: &self.limits,
        };
        if let Err(error) = self.dtd.enter(&mut cursor, Place::Content(self.depth)) {
            // XML 1.0 erratum E13. After a parameter reference a missing declaration can be a validity error.
            let at = self.at;
            let spelling = part(self.text, at, cursor.at);
            if error.kind() == ErrorKind::Entity
                && self.dtd.facts.parameter
                && !self.dtd.facts.standalone
                && self
                    .dtd
                    .entity(GENERAL, part(spelling, 1, spelling.len() - 1))
                    .is_none()
            {
                self.at = cursor.at;
                return Ok(Some((
                    at,
                    super::Token::Text(super::Text {
                        raw: spelling,
                        mode: super::Mode::Data,
                        plain: true,
                    }),
                )));
            }
            return Err(error);
        }
        self.switch(cursor.text, cursor.at);
        Ok(None)
    }

    /// The end of the open entity in content. A call keeps it out of the loop of each token.
    #[inline(never)]
    pub(super) fn resume(&mut self) -> Result<(), Error> {
        if self.depth != self.dtd.height() {
            return Err(Error::new(ErrorKind::EndTag, self.at));
        }
        let mut cursor = Cursor {
            text: self.text,
            at: self.at,
            limits: &self.limits,
        };
        self.dtd.leave(&mut cursor);
        self.switch(cursor.text, cursor.at);
        Ok(())
    }

    fn switch(&mut self, text: &'a str, at: usize) {
        self.text = text;
        self.at = at;
        self.block = usize::MAX;
    }
}
