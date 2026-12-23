//! The writer of a document in pieces.
//!
//! The buffer holds the output at its start, and a stack of records at its end, which grows down. Each open element has
//! a record with its end tag, and then one for each prefix that it declares. A record starts with a link, the length of
//! the stack from an earlier record. The link of an end tag gives the records around the element. The link of a
//! declaration gives the declaration around it of the same class of prefixes. So a lookup and the end of an element
//! take the same time at each depth, and the stack is valid at the end of each buffer.

use core::{fmt, mem};

use super::{CLASSES, Error, ErrorKind, Outer, Place, Tag, Writer, attributes, class, quote};
use crate::copy::copy;

const LINK: usize = size_of::<usize>();

/// Writes one document in pieces, through one buffer. The pieces are the bytes of one [`write()`](super::write()) call,
/// and each call gives the refusals of that call, at the offsets in the document.
///
/// The session owns or borrows its buffer: a `Vec`, a boxed slice, an array, or `&mut` of one.
///
/// ```
/// use rscodec::xml::{self, WriteSession};
///
/// let (mut body, mut doc) = (Vec::new(), WriteSession::new([0; 64]));
/// doc.open("BlockList")?;
/// for id in ["AAAAAA==", "AQAAAA==", "AgAAAA=="] {
///     if doc.room() < 32 {
///         body.extend_from_slice(doc.take());
///     }
///     doc.write(|list| list.element("Latest", |latest| latest.text(id)))?;
/// }
/// doc.close()?;
/// body.extend_from_slice(doc.finish()?);
/// assert!(body.ends_with(b"<Latest>AQAAAA==</Latest><Latest>AgAAAA==</Latest></BlockList>"));
/// # Ok::<(), xml::Error>(())
/// ```
pub struct WriteSession<B> {
    buf: B,
    state: State,
}

impl<B> fmt::Debug for WriteSession<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteSession")
            .field("place", &self.state.place)
            .field("before", &self.state.before)
            .field("len", &self.state.len)
            .finish_non_exhaustive()
    }
}

struct State {
    place: Place,
    /// The length of the document before the buffer.
    before: usize,
    /// The length of the output, and of the part that the caller took.
    len: usize,
    taken: usize,
    /// The length of the open start tag at the end of the output, and of its `<` and name. Zero for none.
    tag: usize,
    name: usize,
    /// The length of the stack.
    open: usize,
    /// As [`Before::first`].
    first: [usize; CLASSES],
}

impl<B: AsMut<[u8]>> WriteSession<B> {
    /// A session at the start of a document. `buf` holds the output until the caller takes it. For each open element it
    /// also holds the end tag and each declaration of a prefix, with a `usize` for each of them.
    #[must_use]
    pub const fn new(buf: B) -> Self {
        Self {
            buf,
            state: State::START,
        }
    }

    /// Returns to the start of a document. The session keeps its buffer.
    pub const fn reset(&mut self) {
        self.state = State::START;
    }

    /// Starts an element in the innermost open element, or the root element. [`close`](Self::close) ends it.
    ///
    /// # Errors
    ///
    /// The refusal of [`Writer::element`]. The document is then as it was before the call. After [`ErrorKind::Full`],
    /// [`take`](Self::take) the output and repeat the call, or [`swap`](Self::swap) the buffer for a longer one.
    pub fn open(&mut self, name: &str) -> Result<(), Error> {
        let (state, buf) = (&mut self.state, self.buf.as_mut());
        let (len, place) = state.run(buf, |writer| {
            writer.start(name, |element| Ok((element.len, element.place)))
        })?;
        let end_tag = [b"</", name.as_bytes(), b">"];
        let open = push(&mut buf[len..], state.open, state.open, end_tag);
        state.open = open.ok_or_else(|| state.error(ErrorKind::Full, len))?;
        (state.len, state.place, state.tag, state.name) = (len, place, name.len() + 1, name.len() + 1);
        Ok(())
    }

    /// Writes in the innermost open element, or at the top of the document. `content` can write attributes until the
    /// element has content, also in a later call.
    ///
    /// # Errors
    ///
    /// The refusal of `content`. The document is then as it was before the call. After [`ErrorKind::Full`],
    /// [`take`](Self::take) the output and repeat the call, or [`swap`](Self::swap) the buffer for a longer one.
    pub fn write(&mut self, content: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>) -> Result<(), Error> {
        let (state, buf) = (&mut self.state, self.buf.as_mut());
        let (len, place) = state.run(buf, |writer| {
            content(writer)?;
            Ok((writer.len, writer.place))
        })?;
        if state.tag != 0 {
            state.keep(buf, len)?;
            (state.tag, state.name) = match place {
                Place::Tag { .. } => (state.tag + len - state.len, state.name),
                _ => (0, 0),
            };
        }
        (state.len, state.place) = (len, place);
        Ok(())
    }

    /// Ends the innermost open element. It has its room, so this call does not give [`ErrorKind::Full`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] with no open element. [`ErrorKind::Prefix`] or [`ErrorKind::Duplicate`] for the start tag of
    /// an element with no content.
    pub fn close(&mut self) -> Result<(), Error> {
        let (state, buf) = (&mut self.state, self.buf.as_mut());
        let empty = state.run(buf, |writer| writer.checked())?;
        // The declarations of the element are on its end tag.
        let around = loop {
            let Some((link, text)) = record(buf, state.open) else {
                return Err(state.error(ErrorKind::Type, state.len));
            };
            if text.first() == Some(&b'<') {
                break link;
            }
            let value = quote(text, 0);
            state.first[class(&text[..value - 1])] = link;
            state.open -= LINK + quote(text, value + 1) + 1;
        };
        let end_tag = buf.len() - state.open + LINK..buf.len() - around;
        if empty {
            buf[state.len..][..2].copy_from_slice(b"/>");
            state.len += 2;
        } else {
            buf.copy_within(end_tag.clone(), state.len);
            state.len += end_tag.len();
        }
        (state.open, state.tag, state.name) = (around, 0, 0);
        state.place = if around == 0 { Place::End } else { Place::Content };
        Ok(())
    }

    /// The free bytes of the buffer. A call that needs more gives [`ErrorKind::Full`].
    pub fn room(&mut self) -> usize {
        let State { len, taken, open, .. } = self.state;
        self.buf.as_mut().len().saturating_sub(len - taken + open)
    }

    /// Gives the output that the caller does not have, and frees its room for the next call. A start tag stays in the
    /// session until it ends, so the output can be empty.
    #[must_use = "the next call overwrites the output"]
    pub fn take(&mut self) -> &[u8] {
        let state = &mut self.state;
        let taken = mem::replace(&mut state.taken, state.len - state.tag);
        self.buf.as_mut().get(taken..state.taken).unwrap_or_default()
    }

    /// Swaps the buffer of the session with `buf`, and gives the length of the output at the start of `buf`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Full`] when `buf` has no room for the open elements. The session then keeps its buffer.
    pub fn swap(&mut self, buf: &mut B) -> Result<usize, Error> {
        let (state, held, next) = (&mut self.state, self.buf.as_mut(), buf.as_mut());
        state.settle(held);
        let len = state.len - state.tag;
        if next.len() < state.tag + state.open {
            return Err(state.error(ErrorKind::Full, state.len));
        }
        next[..state.tag].copy_from_slice(&held[len..state.len]);
        let (from, to) = (held.len() - state.open, next.len() - state.open);
        next[to..].copy_from_slice(&held[from..]);
        mem::swap(&mut self.buf, buf);
        (state.before, state.len) = (state.before.saturating_add(len), state.tag);
        Ok(len)
    }

    /// Ends the document, and gives the rest of its output. The session is then at the start of the next document.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] at offset zero while no root element is complete.
    pub fn finish(&mut self) -> Result<&[u8], Error> {
        if self.state.place != Place::End {
            return Err(Error::new(ErrorKind::Type, 0));
        }
        let State { len, taken, .. } = mem::replace(&mut self.state, State::START);
        Ok(self.buf.as_mut().get(taken..len).unwrap_or_default())
    }
}

impl State {
    const START: Self = Self {
        place: Place::Top,
        before: 0,
        len: 0,
        taken: 0,
        tag: 0,
        name: 0,
        open: 0,
        first: [0; CLASSES],
    };

    /// Runs `write` at the end of the output. The caller keeps what it wrote.
    #[inline(always)]
    fn run<T>(&mut self, buf: &mut [u8], write: impl FnOnce(&mut Writer<'_>) -> Result<T, Error>) -> Result<T, Error> {
        self.settle(buf);
        let room = buf.len().checked_sub(self.open).filter(|&room| self.len <= room);
        let (out, open) = buf.split_at_mut(room.ok_or_else(|| self.error(ErrorKind::Full, self.len))?);
        let start = self.len - self.tag;
        write(&mut Writer {
            out,
            len: self.len,
            place: self.place,
            tag: Tag {
                prefix: "",
                start,
                end: start + self.name,
                // Each class starts at the first attribute.
                first: [u16::from(self.name < self.tag); CLASSES],
                outer: Outer::Before(&Before {
                    len: self.before,
                    open,
                    first: &self.first,
                }),
            },
        })
    }

    /// Drops the output that the caller took. Only an open start tag can follow it.
    #[inline(always)]
    fn settle(&mut self, buf: &mut [u8]) {
        if self.taken != 0 {
            if let Some(output) = buf.get_mut(..self.len) {
                output.copy_within(self.taken.., 0);
            }
            self.before = self.before.saturating_add(self.taken);
            self.len -= mem::take(&mut self.taken);
        }
    }

    /// Keeps each declaration of a prefix in the open start tag that a call wrote up to the length `len`.
    #[inline(always)]
    fn keep(&mut self, buf: &mut [u8], len: usize) -> Result<(), Error> {
        let (out, rest) = buf.split_at_mut(len);
        let declared = || {
            attributes(out, self.len).filter_map(|(at, name)| {
                let prefix = name.strip_prefix(b"xmlns:")?;
                Some((class(prefix), &out[at + 7..=quote(out, at + name.len() + 3)]))
            })
        };
        let size = declared().map(|(_, text)| LINK + text.len()).sum::<usize>();
        if rest.len() < self.open + size {
            return Err(self.error(ErrorKind::Full, len));
        }
        for (class, text) in declared() {
            let first = &mut self.first[class];
            *first = push(rest, self.open, *first, [text]).unwrap_or_default();
            self.open = *first;
        }
        Ok(())
    }

    /// The refusal of `kind` at the offset `at` of the buffer.
    #[cold]
    const fn error(&self, kind: ErrorKind, at: usize) -> Error {
        Error::new(kind, self.before.saturating_add(at))
    }
}

/// What is before the output of a call.
#[derive(Debug)]
pub(super) struct Before<'w> {
    /// The length of the document before the output.
    pub(super) len: usize,
    /// The stack of the open elements.
    open: &'w [u8],
    /// The innermost declaration of each class of prefixes: the length of the stack from it. Zero is none.
    first: &'w [usize; CLASSES],
}

impl<'w> Before<'w> {
    pub(super) const NOTHING: Self = Self {
        len: 0,
        open: &[],
        first: &[0; CLASSES],
    };

    /// The text from the URI of the innermost declaration of `prefix`.
    pub(super) fn uri(&self, prefix: &[u8]) -> Option<&'w [u8]> {
        let mut len = self.first[class(prefix)];
        loop {
            let (link, text) = record(self.open, len)?;
            if let Some(uri) = text.strip_prefix(prefix).and_then(|text| text.strip_prefix(b"=\"")) {
                return Some(uri);
            }
            len = link;
        }
    }
}

/// The link and the text of the record from which the stack at the end of `buf` has the length `len`.
#[inline(always)]
fn record(buf: &[u8], len: usize) -> Option<(usize, &[u8])> {
    let (link, text) = buf.get(buf.len().checked_sub(len)?..)?.split_first_chunk()?;
    Some((usize::from_ne_bytes(*link), text))
}

/// Puts a record on the stack of `open` bytes at the end of `rest`. Gives the length of the stack from it.
#[inline(always)]
fn push<const N: usize>(rest: &mut [u8], open: usize, link: usize, text: [&[u8]; N]) -> Option<usize> {
    let len = open + LINK + text.iter().map(|part| part.len()).sum::<usize>();
    let at = rest.len().checked_sub(len)?;
    let mut record = &mut rest[at..];
    for part in [&link.to_ne_bytes()[..]].into_iter().chain(text) {
        copy(record.split_off_mut(..part.len())?, part);
    }
    Some(len)
}
