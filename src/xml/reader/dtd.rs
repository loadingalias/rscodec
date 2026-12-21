//! The internal subset of XML 1.0. The reader checks the grammar of a declaration, not its validity.

use super::{
    Colon, Error, ErrorKind, Limit, Limits, Reader, Slot, from, index, name_len, named, part, qname, reference, space,
    storage::Storage,
};
use crate::xml::is_name_char;

/// A declaration in the document or in the replacement text of a parameter entity.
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

    fn separate(&mut self) -> Result<(), Error> {
        self.spaces().ok_or_else(|| self.syntax())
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

    fn public_id(&mut self) -> Result<(), Error> {
        self.separate()?;
        let start = self.at + 1;
        let id = self.literal()?;
        if let Some(bad) = id
            .bytes()
            .position(|b| !b.is_ascii_alphanumeric() && !b" \r\n-'()+,./:=?;!*#@$_%".contains(&b))
        {
            return Err(Error::new(ErrorKind::Syntax, start + bad));
        }
        Ok(())
    }

    fn external_id(&mut self) -> Result<(), Error> {
        if self.take("PUBLIC") {
            self.public_id()?;
        } else {
            self.expect("SYSTEM")?;
        }
        self.separate()?;
        self.literal()?;
        Ok(())
    }

    fn notation(&mut self) -> Result<(), Error> {
        self.separate()?;
        self.ncname()?;
        self.separate()?;
        if self.take("PUBLIC") {
            self.public_id()?;
            if self.spaces() && !self.rest().starts_with('>') {
                self.literal()?;
            }
            Ok(())
        } else {
            self.external_id()
        }
    }

    /// An element content model. Each open group keeps its separator in one slot.
    fn element(&mut self, groups: &mut [Slot]) -> Result<(), Error> {
        self.separate()?;
        self.qualified()?;
        self.separate()?;
        if self.take("EMPTY") || self.take("ANY") {
            return Ok(());
        }
        self.expect("(")?;
        self.spaces();
        if self.take("#PCDATA") {
            self.spaces();
            let mut names = false;
            while self.take("|") {
                names = true;
                self.spaces();
                self.qualified()?;
                self.spaces();
            }
            self.expect(")")?;
            if !self.take("*") && names {
                return Err(self.syntax());
            }
            return Ok(());
        }
        let (mut depth, mut separator) = (0, 0);
        loop {
            while self.take("(") {
                let group = groups
                    .get_mut(depth)
                    .ok_or_else(|| Error::new(ErrorKind::Scratch, self.at - 1))?;
                group.link = separator;
                depth += 1;
                separator = 0;
                self.spaces();
            }
            self.qualified()?;
            loop {
                if self.rest().starts_with(['?', '*', '+']) {
                    self.at += 1;
                }
                self.spaces();
                if !self.take(")") {
                    break;
                }
                if depth == 0 {
                    if self.rest().starts_with(['?', '*', '+']) {
                        self.at += 1;
                    }
                    return Ok(());
                }
                depth -= 1;
                separator = groups[depth].link;
            }
            let Some(&byte @ (b',' | b'|')) = self.rest().as_bytes().first() else {
                return Err(self.syntax());
            };
            if separator != 0 && separator != u32::from(byte) {
                return Err(self.syntax());
            }
            separator = u32::from(byte);
            self.at += 1;
            self.spaces();
        }
    }

    /// Only CDATA keeps runs of spaces. The other types all use the same normalization.
    fn attribute_type(&mut self) -> Result<bool, Error> {
        let notation = self.take("NOTATION");
        if notation {
            self.separate()?;
        } else if !self.rest().starts_with('(') {
            let at = self.at;
            return match self.name()? {
                "CDATA" => Ok(false),
                "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS" => Ok(true),
                _ => Err(Error::new(ErrorKind::Syntax, at)),
            };
        }
        self.expect("(")?;
        loop {
            self.spaces();
            if notation {
                self.ncname()?;
            } else {
                let rest = self.rest();
                let len = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
                self.word(len)?;
            }
            self.spaces();
            if !self.take("|") {
                self.expect(")")?;
                return Ok(true);
            }
        }
    }
}

// An entity has a kind in prefix. An attribute has the offset of its element name there, always above 1.
const GENERAL: u32 = 0;
const PARAMETER: u32 = 1;
const INTERNAL: u32 = 0;
const EXTERNAL: u32 = 1;
const UNPARSED: u32 = 2;
const FROM_PARAMETER: u32 = 3;

#[derive(Debug)]
pub(super) struct Dtd<'a, 's> {
    pub(super) storage: Storage<'a>,
    pub(super) seen: bool,
    pub(super) standalone: bool,
    external: bool,
    parameter: bool,
    in_parameter: bool,
    pub(super) attributes: bool,
    // The declarations grow from the start. Each active entity takes a frame from the end.
    slots: &'s mut [Slot],
    count: usize,
    entities: usize,
    pub(super) depth: usize,
    pub(super) origin: usize,
    remaining: u32,
}

impl<'a, 's> Dtd<'a, 's> {
    pub(super) fn new(text: &'a str, buf: &'a mut [u8], limits: &Limits) -> Self {
        Self {
            storage: Storage::new(text, buf),
            seen: false,
            standalone: false,
            external: false,
            parameter: false,
            in_parameter: false,
            attributes: false,
            slots: &mut [],
            count: 0,
            entities: 0,
            depth: 0,
            origin: 0,
            remaining: limits.expansion_bytes_max,
        }
    }

    pub(super) fn declarations(&self) -> &[Slot] {
        &self.slots[..self.count]
    }

    fn add(&mut self, entry: Slot) -> Result<(), Error> {
        if self.count == self.slots.len() - self.depth {
            return Err(Error::new(ErrorKind::Scratch, entry.at as usize));
        }
        self.slots[self.count] = entry;
        self.count += 1;
        Ok(())
    }

    fn entity(&self, kind: u32, name: &str) -> Option<Slot> {
        let text = self.storage.text();
        self.declarations()
            .iter()
            .copied()
            .find(|s| s.prefix == kind && named(text, *s) == name)
    }

    pub(super) fn applies(&self, slot: Slot, element: &str) -> bool {
        if slot.prefix <= PARAMETER {
            return false;
        }
        let rest = from(self.storage.text(), slot.prefix as usize);
        rest.starts_with(element) && name_len(rest) == element.len()
    }

    pub(super) fn tokenized(&self, element: &str, name: &str) -> bool {
        self.declarations()
            .iter()
            .any(|&s| s.link != 0 && self.applies(s, element) && named(self.storage.text(), s) == name)
    }

    pub(super) fn charge(&mut self, bytes: u32, at: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.max(1))
            .ok_or_else(|| Error::new(ErrorKind::Limit(Limit::ExpansionBytes), at))?;
        Ok(())
    }

    /// Checks and charges the complete replacement before the first byte of its text is read.
    fn enter(&mut self, cursor: &mut Cursor<'a, '_>, kind: u32, height: usize) -> Result<(), Error> {
        let at = cursor.at;
        cursor.at += 1;
        let name = cursor.ncname()?;
        cursor.expect(";")?;
        let Some(entry) = self.entity(kind, name) else {
            let error = if self.external && !self.standalone {
                ErrorKind::External
            } else {
                ErrorKind::Entity
            };
            return Err(Error::new(error, at));
        };
        match entry.link {
            INTERNAL => {}
            FROM_PARAMETER if !self.standalone || self.in_parameter => {}
            EXTERNAL if kind == PARAMETER || height != 0 => return Err(Error::new(ErrorKind::External, at)),
            _ => return Err(Error::new(ErrorKind::Entity, at)),
        }
        let top = self.slots.len() - self.depth;
        if self.slots[top..].iter().any(|s| s.link == entry.at) {
            return Err(Error::new(ErrorKind::Recursive, at));
        }
        if self.depth >= usize::from(cursor.limits.entity_depth_max) {
            return Err(Error::new(ErrorKind::Limit(Limit::EntityDepth), at));
        }
        self.charge(entry.end - entry.start, at)?;
        if self.count == top {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        if self.depth == 0 {
            self.origin = at;
            self.in_parameter = kind == PARAMETER;
        }
        self.slots[top - 1] = Slot {
            at: index(cursor.at),
            len: index(cursor.text.len()),
            prefix: index(height),
            link: entry.at,
            ..Slot::EMPTY
        };
        self.depth += 1;
        cursor.text = part(self.storage.text(), 0, entry.end as usize);
        cursor.at = entry.start as usize;
        Ok(())
    }

    pub(super) fn height(&self) -> usize {
        self.slots[self.slots.len() - self.depth].prefix as usize
    }

    fn leave(&mut self, cursor: &mut Cursor<'a, '_>) {
        let frame = self.slots[self.slots.len() - self.depth];
        self.depth -= 1;
        self.in_parameter &= self.depth != 0;
        cursor.text = part(self.storage.text(), 0, frame.len as usize);
        cursor.at = frame.at as usize;
    }

    /// A reference in a value cannot end the surrounding literal. Each entity has its own end.
    pub(super) fn value(
        &mut self,
        start: usize,
        end: usize,
        tokenized: bool,
        limits: &Limits,
    ) -> Result<(u32, u32), Error> {
        let text = self.storage.text();
        let raw = part(text, start, end);
        if !raw.contains(['<', '&', '\t', '\n', '\r'])
            && (!tokenized || !(raw.starts_with(' ') || raw.ends_with(' ') || raw.contains("  ")))
        {
            return Ok((index(start), index(end)));
        }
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
                        self.enter(&mut cursor, GENERAL, 0)?;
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

    /// The replacement text keeps general references. Character references take effect here.
    fn replacement(&mut self, raw: &str, start: usize, limits: &Limits) -> Result<(u32, u32), Error> {
        let mut rest = raw;
        let begin = self.storage.text().len();
        let mut copy = 0;
        while let Some(next) = rest.find(['&', '%', '\r']) {
            rest = from(rest, next);
            let pos = raw.len() - rest.len();
            let at = start + pos;
            let (c, len) = if rest.starts_with('%') {
                return Err(Error::new(ErrorKind::Syntax, at));
            } else if rest.starts_with('\r') {
                if self.depth != 0 {
                    rest = from(rest, 1);
                    continue;
                }
                ('\n', 1 + usize::from(rest.starts_with("\r\n")))
            } else if rest.starts_with("&#") {
                let (c, len) = reference(from(rest, 1)).map_err(|kind| Error::new(kind, at))?;
                (c, len + 2)
            } else {
                let mut cursor = Cursor {
                    text: part(self.storage.text(), 0, start + raw.len()),
                    at: at + 1,
                    limits,
                };
                cursor.ncname()?;
                cursor.expect(";")?;
                rest = from(rest, cursor.at - at);
                continue;
            };
            self.storage.append(part(raw, copy, pos), at)?;
            self.storage.append(c.encode_utf8(&mut [0; 4]), at)?;
            copy = pos + len;
            rest = from(raw, copy);
        }
        if copy == 0 {
            return Ok((index(start), index(start + raw.len())));
        }
        self.storage.append(from(raw, copy), start)?;
        Ok((index(begin), index(self.storage.text().len())))
    }

    fn entity_decl(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        cursor.separate()?;
        let kind = if cursor.take("%") {
            cursor.separate()?;
            PARAMETER
        } else {
            GENERAL
        };
        let at = cursor.at;
        let name = cursor.ncname()?;
        cursor.separate()?;
        let (start, end, link) = if cursor.rest().starts_with(['\'', '"']) {
            let pos = cursor.at + 1;
            let raw = cursor.literal()?;
            let (start, end) = self.replacement(raw, pos, cursor.limits)?;
            let source = if self.depth == 0 { INTERNAL } else { FROM_PARAMETER };
            (start, end, source)
        } else {
            cursor.external_id()?;
            let unparsed = kind == GENERAL && cursor.spaces() && cursor.take("NDATA");
            if unparsed {
                cursor.separate()?;
                cursor.ncname()?;
            }
            (0, 0, if unparsed { UNPARSED } else { EXTERNAL })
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
            self.entities += 1;
        }
        Ok(())
    }

    fn attlist(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        cursor.separate()?;
        let owner = cursor.at;
        let element = cursor.qualified()?;
        while cursor.spaces() && !cursor.rest().starts_with('>') {
            let at = cursor.at;
            let name = cursor.qualified()?;
            cursor.separate()?;
            let tokenized = cursor.attribute_type()?;
            cursor.separate()?;
            let (start, end) = if cursor.take("#REQUIRED") || cursor.take("#IMPLIED") {
                (0, 0)
            } else {
                if cursor.take("#FIXED") {
                    cursor.separate()?;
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
                    link: u32::from(tokenized),
                })?;
                self.attributes = true;
            }
        }
        Ok(())
    }

    fn subset(&mut self, cursor: &mut Cursor<'a, '_>) -> Result<(), Error> {
        loop {
            cursor.spaces();
            if cursor.rest().is_empty() && self.depth != 0 {
                self.leave(cursor);
                continue;
            }
            if self.depth == 0 && cursor.take("]") {
                return Ok(());
            }
            if cursor.rest().starts_with('%') {
                self.parameter = true;
                self.enter(cursor, PARAMETER, 0)?;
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
                    cursor.separate()?;
                    cursor.until("?>")?;
                }
                continue;
            }
            if cursor.take("<!ENTITY") {
                self.entity_decl(cursor)?;
            } else if cursor.take("<!ATTLIST") {
                self.attlist(cursor)?;
            } else if cursor.take("<!ELEMENT") {
                let end = self.slots.len() - self.depth;
                cursor.element(&mut self.slots[self.count..end])?;
            } else if cursor.take("<!NOTATION") {
                cursor.notation()?;
            } else {
                return Err(cursor.syntax());
            }
            cursor.spaces();
            cursor.expect(">")?;
        }
    }
}

impl<'a, 's> Reader<'a, 's> {
    pub(super) fn doctype(&mut self) -> Result<(), Error> {
        let dtd = &mut self.dtd;
        if dtd.seen {
            return Err(Error::new(ErrorKind::Syntax, self.at));
        }
        dtd.seen = true;
        let mut cursor = Cursor {
            text: self.text,
            at: self.at + "<!DOCTYPE".len(),
            limits: &self.limits,
        };
        cursor.separate()?;
        cursor.qualified()?;
        if cursor.spaces() && cursor.rest().starts_with(['P', 'S']) {
            cursor.external_id()?;
            dtd.external = true;
            cursor.spaces();
        }
        if cursor.take("[") {
            dtd.slots = core::mem::take(&mut self.scratch);
            dtd.subset(&mut cursor)?;
            let frames = dtd.entities.min(usize::from(self.limits.entity_depth_max));
            let slots = core::mem::take(&mut dtd.slots);
            (dtd.slots, self.scratch) = slots
                .split_at_mut_checked(dtd.count + frames)
                .ok_or_else(|| Error::new(ErrorKind::Scratch, self.at))?;
            cursor.spaces();
        }
        cursor.expect(">")?;
        self.at = cursor.at;
        Ok(())
    }

    pub(super) fn expand(&mut self) -> Result<Option<(usize, super::Token<'a>)>, Error> {
        let mut cursor = Cursor {
            text: self.text,
            at: self.at,
            limits: &self.limits,
        };
        if let Err(error) = self.dtd.enter(&mut cursor, GENERAL, self.depth) {
            // XML 1.0 erratum E13. After a parameter reference a missing declaration can be a validity error.
            let at = self.at;
            let spelling = part(self.text, at, cursor.at);
            if error.kind() == ErrorKind::Entity
                && self.dtd.parameter
                && !self.dtd.standalone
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
