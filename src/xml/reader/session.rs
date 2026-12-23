//! The reader of a document that arrives in pieces.
//!
//! The buffer holds three texts, in this order. The first is the DOCTYPE with what the reader wrote for it. The second
//! is the names and the namespace declarations of the open elements. The third is the window: the input that gave no
//! token yet. The reader writes after the window.

use core::{cell::Cell, fmt};

use super::{
    Dtd, Encoding, Error, ErrorKind, External, ExternalId, FIRST, Kernel, Limit, Limits, Reader, Slot, State, Token,
    dtd::Facts, from, index, part, reference, storage::Storage,
};

/// The refusal at the end of the window while more input can follow. The reader gives this kind at no other place.
const MORE: ErrorKind = ErrorKind::Token;

/// The longest kept text with which each token comes in the call that reads its end. Each run checks the kept text
/// again. Above this length, a run waits until the window has 1/16 of the rest, so the cost stays linear in the input.
const PROMPT_BYTES_MAX: usize = 1 << 14;

/// The first bytes that tell an encoding: a byte-order mark, or `<?` in UTF-16.
const HEADS: [&[u8]; 5] = [b"\xef\xbb\xbf", b"\xfe\xff", b"\xff\xfe", b"\0<\0?", b"<\0?\0"];

/// Reads one document in pieces of any length. The tokens, the offsets, and the refusal are those of one
/// [`visit`](crate::xml::visit) call on the whole document.
///
/// The session holds the longest incomplete token, not the document. It owns or borrows its storage: a `Vec`, a boxed
/// slice, an array, or `&mut` of one.
pub struct Session<S, B> {
    scratch: S,
    buf: B,
    window: Window,
}

impl<S, B> fmt::Debug for Session<S, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("read", &self.window.read)
            .field("outcome", &self.window.outcome)
            .finish_non_exhaustive()
    }
}

impl<S: AsMut<[Slot]>, B: AsMut<[u8]>> Session<S, B> {
    /// A session at the start of a document. `scratch` has the slots that one call needs. `buf` holds the longest
    /// token, the name and the namespace declarations of each open element, and the DOCTYPE, all in UTF-8. It can start
    /// empty.
    #[must_use]
    pub const fn new(limits: &Limits, scratch: S, buf: B) -> Self {
        Self {
            scratch,
            buf,
            window: Window::new(limits),
        }
    }

    /// Returns to the start of a document. The session keeps its limits and its storage.
    pub const fn reset(&mut self) {
        self.window = Window::new(&self.window.limits);
    }

    /// Reads `piece`, and visits each token that ends in it with its offset in the input. Moves `piece` past the bytes
    /// that it read, which are all of them unless the call refuses.
    ///
    /// The buffer keeps the DOCTYPE, and the names and the namespace declarations of the open elements. When they take
    /// more than 16 KiB, a token can wait for a later call or for [`finish`](Self::finish). So give `each` to both.
    ///
    /// The callbacks work as those of [`visit`](crate::xml::visit), but the session can ask `external` for one entity
    /// more than one time: for a reference in a later piece, and after a refusal for room.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Token`] when the buffer is too short. Its offset is the length of the buffer to lend. Give that
    /// buffer to [`grow`](Self::grow), then call again with the same `piece`.
    ///
    /// Each other refusal is final, also that of `each`, and each later call gives it again. A piece that passes
    /// [`Limits::input_bytes_max`] gives [`Limit::InputBytes`] before its tokens.
    pub fn visit(
        &mut self,
        piece: &mut &[u8],
        external: Option<&mut External<'_>>,
        each: &mut impl FnMut(usize, Token<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (scratch, buf, len) = (self.scratch.as_mut(), self.buf.as_mut(), piece.len());
        let result = self.window.visit(scratch, buf, piece, external, each);
        self.window.read += len - piece.len();
        self.window.rest = !piece.is_empty();
        self.window.settle(result)
    }

    /// Visits the tokens that wait, and checks that the pieces end the document. The callbacks are those of
    /// [`visit`](Self::visit). After a success, the session is at the start of the next document.
    ///
    /// # Errors
    ///
    /// The refusal of the document at the end of the input. [`ErrorKind::Token`] is not final here too. It also comes
    /// while the last `visit` waits for a longer buffer.
    pub fn finish(
        &mut self,
        external: Option<&mut External<'_>>,
        each: &mut impl FnMut(usize, Token<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let result = self
            .window
            .finish(self.scratch.as_mut(), self.buf.as_mut(), external, each);
        self.window.settle(result)
    }

    /// Moves the session to `buf` when it is longer than the buffer of the session. Gives back the shorter buffer.
    pub fn grow(&mut self, mut buf: B) -> B {
        let (held, longer) = (self.buf.as_mut(), buf.as_mut());
        if longer.len() > held.len() {
            longer[..held.len()].copy_from_slice(held);
            core::mem::swap(&mut self.buf, &mut buf);
        }
        buf
    }
}

struct Window {
    limits: Limits,
    /// The final refusal, once there is one.
    outcome: Result<(), Error>,
    /// The bytes of the pieces that the session read.
    read: usize,
    /// `None` until the first bytes of the input tell the encoding.
    encoding: Option<Encoding>,
    /// Whether the input starts with a byte-order mark. `None` once the reader read the XML declaration.
    bom: Option<bool>,
    /// The bytes that wait for the next piece: the first ones of the input, or those of a cut character.
    cut: [u8; 4],
    cut_len: usize,
    /// The refusal of the input after the window, or [`MORE`].
    bad: ErrorKind,
    /// The length of the first text of the buffer.
    fixed: usize,
    /// The bounds of the window, and the offset of its start in the input.
    start: usize,
    end: usize,
    origin: usize,
    /// Whether bytes of the last piece wait for a longer buffer.
    rest: bool,
    scan: Scan,
    // The state of the reader at the start of the window.
    state: State,
    depth: usize,
    bindings: usize,
    defined: Option<usize>,
    facts: Facts,
    /// The slots of the DTD, which come first in the scratch.
    slots: usize,
    /// The open entity whose next token waits for a longer buffer.
    entity: Option<Entity>,
}

/// The place of the reader in the text of an entity in content. The buffer keeps each text of the reader until the
/// entity ends.
#[derive(Clone, Copy)]
struct Entity {
    at: usize,
    /// The end of the text of the entity.
    end: usize,
    /// The end of the text that the reader wrote after the window.
    written: usize,
    /// The count of the open entities, and the offset of the outer reference.
    depth: usize,
    origin: usize,
}

impl Window {
    const fn new(limits: &Limits) -> Self {
        Self {
            limits: *limits,
            outcome: Ok(()),
            read: 0,
            encoding: None,
            bom: None,
            cut: [0; 4],
            cut_len: 0,
            bad: MORE,
            fixed: 0,
            start: 0,
            end: 0,
            origin: 0,
            rest: false,
            scan: Scan::START,
            state: State::Prolog,
            depth: 0,
            bindings: 0,
            defined: None,
            facts: Facts::new(limits),
            slots: 0,
            entity: None,
        }
    }

    fn settle(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        if result.is_err_and(|error| error.kind() != ErrorKind::Token) {
            self.outcome = result;
        }
        result
    }

    fn visit(
        &mut self,
        scratch: &mut [Slot],
        buf: &mut [u8],
        piece: &mut &[u8],
        mut external: Option<&mut External<'_>>,
        each: &mut impl FnMut(usize, Token<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.outcome?;
        let max = self.limits.input_bytes_max as usize;
        if piece.len() > max - self.read {
            return Err(Error::new(ErrorKind::Limit(Limit::InputBytes), max));
        }
        let mut full = false;
        loop {
            // A token that waits for room comes before more input.
            if self.due(buf) {
                self.run(scratch, buf, external.as_deref_mut(), MORE, each)?;
                full = false;
            } else if full {
                return Err(self.short(buf.len()));
            } else if piece.is_empty() {
                return Ok(());
            } else {
                full = self.fill(buf, piece);
            }
        }
    }

    fn finish(
        &mut self,
        scratch: &mut [Slot],
        buf: &mut [u8],
        mut external: Option<&mut External<'_>>,
        each: &mut impl FnMut(usize, Token<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.outcome?;
        // The caller must visit the rest of the last piece first.
        if self.rest {
            return Err(self.short(buf.len()));
        }
        let end = match self.encoding {
            _ if self.cut_len == 0 => ErrorKind::End,
            Some(Encoding::Utf8) => ErrorKind::Utf8,
            Some(_) => ErrorKind::Unmapped,
            // The input is shorter than each form of its first bytes, so it is UTF-8.
            None => {
                buf[..self.cut_len].copy_from_slice(&self.cut[..self.cut_len]);
                (self.end, self.cut_len) = (self.cut_len, 0);
                ErrorKind::End
            }
        };
        while !self.run(scratch, buf, external.as_deref_mut(), end, each)? {}
        *self = Self::new(&self.limits);
        Ok(())
    }

    /// Whether the reader runs before the session reads more input: for a refusal, for an entity that waits for room,
    /// or for a token in a window that pays for the check of the kept text.
    fn due(&mut self, buf: &[u8]) -> bool {
        let content = self.state == State::Content;
        self.bad != MORE
            || self.entity.is_some()
            || self.start.saturating_sub(PROMPT_BYTES_MAX) / 16 <= self.end - self.start
                && self.scan.ends(&buf[self.start..self.end], content)
    }

    /// The refusal of a buffer of `len` bytes, which has no room for the token at the start of the window.
    fn short(&self, len: usize) -> Error {
        let max = u32::MAX as usize;
        if len < max {
            Error::new(ErrorKind::Token, len.saturating_mul(2).saturating_add(64).min(max))
        } else {
            Error::new(ErrorKind::Buffer, self.origin)
        }
    }

    /// Moves bytes of `piece` to the end of the window in UTF-8. Gives whether they need more room.
    fn fill(&mut self, buf: &mut [u8], piece: &mut &[u8]) -> bool {
        let capacity = buf.len().min(u32::MAX as usize);
        let limit = if self.facts.seen {
            // A document with a DTD can need as much room for the text that the reader writes.
            self.start + (capacity - self.start) / 2
        } else {
            capacity
        };
        // The bytes that wait need up to seven: three characters of the first bytes of the input, then one of four.
        if limit < self.end + 7 {
            return true;
        }
        let encoding = loop {
            if let Some(encoding) = self.encoding {
                break encoding;
            }
            let head = &self.cut[..self.cut_len];
            if HEADS
                .iter()
                .any(|form| form.len() > head.len() && form.starts_with(head))
            {
                if !self.take(piece) {
                    return false;
                }
                continue;
            }
            let bom = HEADS[..3].contains(&head);
            (self.encoding, self.bom) = (Some(Encoding::utf16(head).unwrap_or(Encoding::Utf8)), Some(bom));
            if bom {
                (self.origin, self.cut_len) = (self.cut_len, 0);
            }
        };
        let carried = self.cut_len != 0;
        while self.cut_len != 0 {
            let (len, read, _) = encoding.fill(&self.cut[..self.cut_len], &mut buf[self.end..limit]);
            self.end += len;
            self.cut.copy_within(read.., 0);
            self.cut_len -= read;
            if self.cut_len == 4 {
                self.bad = ErrorKind::Unmapped;
                return false;
            }
            if self.cut_len != 0 && !self.take(piece) {
                return false;
            }
        }
        let token = if self.start < self.end {
            &buf[self.start..self.end]
        } else {
            *piece
        };
        // The input can be UTF-16, so a zero byte after `<` does not start a name.
        let root = matches!(token.trim_ascii_start(), &[b'<', next, ..] if next > b'?');
        // Before the root and the end of the DOCTYPE, the window ends after each `>`. So no byte after the XML
        // declaration comes before its encoding, and the reader writes the text of the DTD directly after the DOCTYPE.
        let take = if root || self.facts.seen || self.state != State::Prolog {
            piece.len()
        } else if carried {
            0
        } else {
            // Two bytes of the input give one byte or more in UTF-8.
            let most = piece.len().min(2 * (limit - self.end));
            find(&piece[..most], *b">").map_or(most, |at| at + 1)
        };
        let (len, read, stop) = encoding.fill(&piece[..take], &mut buf[self.end..limit]);
        self.end += len;
        *piece = &piece[read..];
        if stop == ErrorKind::Unmapped {
            if take - read >= 4 {
                self.bad = ErrorKind::Unmapped;
            } else {
                while self.cut_len < take - read && self.take(piece) {}
            }
        }
        stop == ErrorKind::Buffer
    }

    /// Moves one byte of `piece` to the bytes that wait.
    fn take(&mut self, piece: &mut &[u8]) -> bool {
        piece.split_off_first().is_some_and(|&byte| {
            self.cut[self.cut_len] = byte;
            self.cut_len += 1;
            true
        })
    }

    /// Visits the tokens of the window, and keeps its text from the first token that needs more input or more room.
    /// `end` is the refusal at the end of the input, or [`MORE`]. Gives whether the document ended.
    fn run(
        &mut self,
        scratch: &mut [Slot],
        buf: &mut [u8],
        external: Option<&mut External<'_>>,
        end: ErrorKind,
        each: &mut impl FnMut(usize, Token<'_>) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        // The reader has one lifetime for the callback, for its data, and for the scratch.
        let mut external = external.map(|external| move |id: ExternalId<'_>| external(id));
        let external = external.as_mut().map(|external| external as &mut External<'_>);
        let mut reader = self.reader(scratch, buf, external, end)?;
        let error = loop {
            match reader.step() {
                Ok(Some((at, token))) => {
                    each(reader.input(at), token).inspect_err(|&error| self.outcome = Err(error))?;
                }
                Ok(None) => return Ok(true),
                Err(error) => break Error::new(error.kind(), reader.input(error.offset())),
            }
        };
        reader.rewind();
        let at = reader.at;
        self.keep(&mut reader, error)?;
        // A token of the document that is not the first one gets the room of the text before it.
        let short = error.kind() == ErrorKind::Buffer && at == self.start;
        if self.entity.is_none() {
            self.gather(scratch, buf, at);
        }
        if short || self.entity.is_some() {
            Err(self.short(buf.len()))
        } else {
            Ok(false)
        }
    }

    /// The reader at the start of the window.
    fn reader<'a, 's>(
        &mut self,
        scratch: &'s mut [Slot],
        buf: &'a mut [u8],
        external: Option<&'s mut External<'s>>,
        end: ErrorKind,
    ) -> Result<Reader<'a, 's>, Error> {
        let kernel = Kernel::of_cpu();
        let entity = self.entity.take();
        let (storage, bad) = Storage::resume(buf, entity.map_or(self.end, |entity| entity.written));
        let text = storage.text();
        if bad != ErrorKind::End {
            // The reader writes after its text, over the input from this byte.
            (self.end, self.bad) = (text.len(), bad);
        }
        let bad = if self.bad == MORE { end } else { self.bad };
        let (slots, scratch) = scratch.split_at_mut(self.slots);
        let mut dtd = Dtd::new(text, &self.limits, external);
        (dtd.storage, dtd.facts, dtd.slots) = (storage, self.facts, slots);
        let mut reader = Reader {
            unit_bytes: self.encoding.map_or(0, Encoding::unit_bytes),
            cursor: Cell::new((self.start, self.origin)),
            at: self.start,
            depth: self.depth,
            bindings: self.bindings,
            defined: self.defined,
            state: self.state,
            ..Reader::over(text, bad, kernel, scratch, &self.limits, dtd)
        };
        if let Some(n) = self.defined {
            reader.default = reader.linked(FIRST + index(n));
        }
        if let Some(entity) = entity {
            reader.at = entity.at;
            reader.text = part(text, 0, entity.end);
            (reader.dtd.depth, reader.dtd.origin) = (entity.depth, entity.origin);
            return Ok(reader);
        }
        reader.check(kernel);
        if let Some(bom) = self.bom.take() {
            let utf16 = self.encoding.filter(|&encoding| encoding != Encoding::Utf8);
            self.encoding = Some(reader.encoding(utf16, bom)?);
            self.facts = reader.dtd.facts;
        }
        Ok(reader)
    }

    /// Keeps the state of `reader`, which refused the token at its cursor with `error`. Gives `error` when neither more
    /// input nor more room can change it.
    fn keep(&mut self, reader: &mut Reader<'_, '_>, error: Error) -> Result<(), Error> {
        let (mut scan, depth) = (Scan::START, reader.dtd.depth);
        if error.kind() != ErrorKind::Buffer {
            let token = from(reader.text, reader.at).as_bytes();
            if depth != 0 || reader.bad != MORE || scan.ends(token, reader.state == State::Content) {
                return Err(error);
            }
        } else if depth != 0 && reader.dtd.facts.seen {
            self.bad = reader.bad;
            self.entity = Some(Entity {
                at: reader.at,
                end: reader.text.len(),
                written: reader.dtd.storage.text().len(),
                depth,
                origin: reader.dtd.origin,
            });
        }
        if self.entity.is_none() {
            // The reader reads a DOCTYPE with an open entity again from its start.
            reader.dtd.depth = 0;
            self.origin = reader.input(reader.at);
        }
        self.scan = scan;
        self.state = reader.state;
        self.depth = reader.depth;
        self.bindings = reader.bindings;
        self.defined = reader.defined;
        if reader.dtd.facts.seen {
            if !self.facts.seen {
                self.fixed = reader.dtd.storage.text().len();
                self.slots = reader.dtd.slots.len();
            }
            self.facts = reader.dtd.facts;
        }
        Ok(())
    }

    /// Moves the text that the session keeps to the front of the buffer: the names and the namespace declarations of
    /// the elements that the window opened, then the window from `at`.
    fn gather(&mut self, scratch: &mut [Slot], buf: &mut [u8], at: usize) {
        let (declarations, scratch) = scratch.split_at_mut(self.slots);
        // The text of an external entity in content follows the window. The next reference loads it again, and no
        // reference to an entity that the DTD loaded follows the DTD.
        while let Some(slot) = (self.facts.loaded as usize).checked_sub(1) {
            let entity = &mut declarations[slot];
            (entity.start, entity.end) = (0, 0);
            self.facts.loaded = entity.prefix;
        }
        let opened = scratch[..self.depth].partition_point(|slot| (slot.at as usize) < self.start);
        // `start` of an open element is the end of the kept text up to its declarations.
        let to = opened
            .checked_sub(1)
            .map_or(self.fixed, |last| scratch[last].start as usize);
        let mut front = Front {
            buf,
            window: self.start..self.end,
            to,
            shift: 0,
        };
        for n in opened..self.depth {
            let element = scratch[n];
            scratch[n].at = front.push(element.at, element.len);
            let bindings = scratch[..self.depth]
                .get(n + 1)
                .map_or(self.bindings, |inner| inner.end as usize);
            for declaration in element.end as usize..bindings {
                let last = scratch.len() - 1;
                let slot = &mut scratch[last - declaration];
                slot.at = front.push(slot.at, slot.len);
                let len = slot.end - slot.start;
                slot.start = front.push(slot.start, len);
                slot.end = slot.start + len;
            }
            scratch[n].start = index(front.to);
        }
        let Front { buf, to, shift, .. } = front;
        buf.copy_within(at + shift..self.end + shift, to);
        (self.start, self.end) = (to, to + self.end - at);
    }
}

/// The front of a buffer, which takes text from its window in the order of the input.
struct Front<'b> {
    buf: &'b mut [u8],
    window: core::ops::Range<usize>,
    /// The end of the text at the front.
    to: usize,
    /// How far the rest of the window moved up.
    shift: usize,
}

impl Front<'_> {
    /// Moves the `len` bytes at `at` to the front. Gives their new offset.
    fn push(&mut self, at: u32, len: u32) -> u32 {
        let (from, len, to) = (at as usize, len as usize, self.to);
        if from < self.window.start {
            // The DTD holds this text.
            return at;
        }
        if from < self.window.end {
            let from = from + self.shift;
            self.buf.copy_within(from..from + len, to);
        } else {
            // The reader wrote this text after the window. It can be longer than the input before it.
            self.buf[to..from + len].rotate_right(len);
            self.shift += len;
        }
        self.to += len;
        index(to)
    }
}

/// The search for the end of the token at the start of the window. It keeps its place, so each byte of a long token
/// costs one read. It reads quotes and delimiters as the reader does, up to the first refusal of the reader. So after
/// the end that it finds, no later byte changes what the reader gives for the token.
#[derive(Clone, Copy)]
struct Scan {
    form: Form,
    /// The bytes that the search read.
    at: usize,
    /// The delimiter that closes the open literal, comment, section, or instruction. Empty for none.
    close: &'static [u8],
    /// The start of the text that `close` closes.
    open: usize,
    /// Whether the internal subset is open.
    subset: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// The bytes so far start more than one form.
    Unknown,
    Text,
    /// A comment, a CDATA section, or an instruction.
    Section,
    Tag,
    /// The XML declaration or the DOCTYPE.
    Declaration,
}

impl Scan {
    const START: Self = Self {
        form: Form::Unknown,
        at: 0,
        close: b"",
        open: 0,
        subset: false,
    };

    /// Whether `token` holds the end of its first token, or a refusal of it.
    fn ends(&mut self, token: &[u8], content: bool) -> bool {
        const LONGEST: [&[u8]; 4] = [b"<!--", b"<![CDATA[", b"<!DOCTYPE", b"<?xml"];
        if self.form == Form::Unknown {
            if LONGEST.iter().any(|form| form.starts_with(token)) {
                return false;
            }
            let starts = |form: &[u8]| token.starts_with(form);
            let (form, at, close): (_, _, &[u8]) = if starts(b"<!--") {
                (Form::Section, 4, b"-->")
            } else if starts(b"<![CDATA[") {
                (Form::Section, 9, b"]]>")
            } else if starts(b"<!DOCTYPE")
                || starts(b"<?xml") && matches!(token[5], b'?' | b' ' | b'\t' | b'\n' | b'\r')
            {
                (Form::Declaration, 5, b"")
            } else if starts(b"<?") {
                (Form::Section, 2, b"?>")
            } else if starts(b"<") && !starts(b"<!") {
                (Form::Tag, 1, b"")
            } else if content && !starts(b"<") {
                (Form::Text, 0, b"")
            } else {
                return true;
            };
            (self.form, self.at, self.close, self.open) = (form, at, close, at);
        }
        loop {
            let rest = &token[self.at..];
            let tag = self.form == Form::Tag;
            let found = if let Some(&last) = self.close.last() {
                find(rest, [last, if tag { b'<' } else { last }])
            } else if self.form == Form::Text {
                find(rest, *b"<;")
            } else {
                find(rest, *b"\"'<>[]")
            };
            let Some(len) = found else {
                self.at = token.len();
                return false;
            };
            // After an end, the next call finds the same one.
            self.at += len;
            let (at, byte) = (self.at, rest[len]);
            let mut next = at + 1;
            match byte {
                b'<' if tag || self.form == Form::Text => return true,
                _ if !self.close.is_empty() => {
                    if token[self.open..=at].ends_with(self.close) {
                        if self.form == Form::Section {
                            return true;
                        }
                        self.close = b"";
                    }
                }
                b';' => {
                    let before = &token[..at];
                    let start = before.iter().rposition(|&byte| matches!(byte, b'&' | b';'));
                    // A reference to an entity ends the text before it.
                    if let Some(start) = start
                        && before[start] == b'&'
                        && !core::str::from_utf8(&token[start + 1..=at]).is_ok_and(|body| reference(body).is_ok())
                    {
                        return true;
                    }
                }
                b'"' => (self.close, self.open) = (b"\"", at + 1),
                b'\'' => (self.close, self.open) = (b"'", at + 1),
                b'>' if !self.subset => return true,
                b'[' | b']' if !tag => self.subset = byte == b'[',
                b'<' => match &token[at..] {
                    [_] | [_, b'!'] | [_, b'!', b'-'] => return false,
                    [_, b'!', b'-', b'-', ..] => (self.close, self.open, next) = (b"-->", at + 4, at + 4),
                    [_, b'?', ..] => (self.close, self.open, next) = (b"?>", at + 2, at + 2),
                    [_, b'!', ..] => {}
                    _ => return true,
                },
                _ => {}
            }
            self.at = next;
        }
    }
}

/// The offset of the first byte of `bytes` that is in `set`. A block of 64 bytes takes one branch, so the compiler
/// uses vectors.
fn find<const N: usize>(bytes: &[u8], set: [u8; N]) -> Option<usize> {
    let test = |byte: u8| set.iter().fold(false, |hit, &member| hit | (byte == member));
    let (blocks, _) = bytes.as_chunks::<64>();
    let clear = blocks
        .iter()
        .take_while(|block| !block.iter().fold(false, |hit, &byte| hit | test(byte)))
        .count();
    let start = 64 * clear;
    Some(start + bytes[start..].iter().position(|&byte| test(byte))?)
}
