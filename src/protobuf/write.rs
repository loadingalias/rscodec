use core::{borrow::Borrow, cell::Cell, hint::cold_path};

use super::{DEPTH_MAX, Error, ErrorKind, FIXED32, FIXED64, LEN, LENGTH_MAX, VARINT, convert, low};
use crate::copy::copy;

/// The highest field number.
const NUMBER_MAX: u32 = (1 << 29) - 1;

/// The highest length that has a width of 1 to 5 bytes.
const MOST: [usize; 5] = [(1 << 7) - 1, (1 << 14) - 1, (1 << 21) - 1, (1 << 28) - 1, LENGTH_MAX];

/// Writes one message and returns its byte length. Use only the returned prefix. The fields have the order of the calls.
/// A failed write can leave bytes in the output buffer after the returned length.
///
/// # Errors
///
/// The error of the closure: [`ErrorKind::Full`] for insufficient space, [`ErrorKind::Tag`] for a field number of 0 or
/// above 536,870,911, [`ErrorKind::Length`] for 2 GiB or more, or [`ErrorKind::Depth`].
pub fn write(out: &mut [u8], message: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>) -> Result<usize, Error> {
    let open = Open {
        start: Cell::new(0),
        width: Cell::new(0),
        limit: Cell::new(out.len()),
        last: Cell::new(1),
        outer: None,
    };
    let mut writer = open.writer(out, 0, 0);
    message(&mut writer)?;
    Ok(writer.len)
}

/// Writes the start of a message whose last field is a byte field of `len` bytes, and returns its byte length. The
/// caller puts the bytes of that field after it, for example with a read from a file.
///
/// ```
/// use rscodec::protobuf::{self, Error};
///
/// // `message WriteRequest { string resource_name = 1; int64 write_offset = 2; bool finish_write = 3; bytes data = 10; }`
/// let mut buffer = [0; 64];
/// let head = protobuf::write_head(&mut buffer, 10, 5, |out| out.string(1, "blob"))?;
/// buffer[head..head + 5].copy_from_slice(b"hello");
/// assert_eq!(buffer[..head + 5], *b"\x0a\x04blob\x52\x05hello");
/// # Ok::<(), Error>(())
/// ```
///
/// # Errors
///
/// The errors of [`write()`].
pub fn write_head(
    out: &mut [u8],
    number: u32,
    len: usize,
    message: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>,
) -> Result<usize, Error> {
    write(out, |out| {
        message(out)?;
        out.number(true, number, LEN, len as u64)
    })
}

/// The cursor of [`write()`] in one message. After a failed call, the message is as it was before the call.
#[derive(Debug)]
pub struct Writer<'w> {
    out: &'w mut [u8],
    len: usize,
    /// The limit of `open`. A field checks it with no load through the reference.
    limit: usize,
    depth: u32,
    open: &'w Open<'w>,
}

/// The length of a field whose content is not complete. Each writer borrows the lengths around it, so they need no table.
/// The outermost message has no length field.
#[derive(Debug)]
struct Open<'w> {
    /// The offset of the content.
    start: Cell<usize>,
    /// The bytes of the length, which are before the content. They can be more than the present content needs.
    width: Cell<usize>,
    /// The end of the content that this length and those around it can count with their widths, or of the output.
    limit: Cell<usize>,
    /// The bytes of the length of the last nested message. The next one is often similar.
    last: Cell<usize>,
    outer: Option<&'w Self>,
}

impl Writer<'_> {
    /// Writes a nested message, whose fields `message` writes. An empty message is a field too: leave the call out for
    /// a message that is not set. An entry of a `map` is a message with its key in field 1 and its value in field 2.
    ///
    /// # Errors
    ///
    /// The error of `message`, or a refusal of the writer.
    #[inline(always)]
    pub fn message(
        &mut self,
        number: u32,
        message: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.depth >= DEPTH_MAX {
            return Err(Error::new(ErrorKind::Depth, self.len));
        }
        self.number(true, number, LEN, 0)?;
        let begin = self.len;
        let open = Open {
            start: Cell::new(begin),
            width: Cell::new(1),
            limit: Cell::new(self.limit.min(begin.wrapping_add(MOST[0]))),
            last: Cell::new(1),
            outer: Some(self.open),
        };
        let last = self.open.last.get();
        if last > 1 && last <= self.limit.wrapping_sub(begin) {
            cold_path();
            // Room for the length before the content saves a move of the content.
            open.place(begin + last - 1, last, self.limit);
        }
        let mut inner = open.writer(self.out, open.start.get(), self.depth + 1);
        let result = message(&mut inner);
        let (start, used, mut end) = (open.start.get(), open.width.get(), inner.len);
        let len = end.wrapping_sub(start) as u64;
        if result.is_err() {
            // The field goes, from its tag. The lengths around it can stay too wide until their own end.
            end = start - used - width(u64::from(number << 3));
        } else if used == 1 {
            fill(&mut self.out[start - 1..start], VARINT, len);
        } else if used == 2 && len >= 0x80 {
            fill(&mut self.out[start - 2..start], VARINT, len);
            self.open.last.set(2);
        } else {
            end = open.close(self.out, end)?;
            self.open.last.set(open.width.get());
        }
        self.len = end;
        self.limit = self.open.limit.get();
        result
    }

    /// Appends a field with the bytes `value`, if it is `set`.
    #[inline(always)]
    fn field(&mut self, set: bool, number: u32, value: &[u8]) -> Result<(), Error> {
        let len = value.len();
        // A constant width needs no count and no loop.
        match len {
            ..0x80 => self.put::<1>(set, number, LEN, len as u64, len, value),
            0x80..0x4000 => self.put::<2>(set, number, LEN, len as u64, len, value),
            _ => {
                self.len = self.open.long(self.out, self.len, number, value)?;
                self.limit = self.open.limit.get();
                Ok(())
            }
        }
    }

    /// Appends a field with the raw number `raw`, if it is `set`.
    #[inline(always)]
    fn number(&mut self, set: bool, number: u32, wire: u32, raw: u64) -> Result<(), Error> {
        self.put::<0>(set, number, wire, raw, 0, &[])
    }

    /// Appends a tag, the number or the length `raw`, and `room` bytes that start with `value`, if the field is `set`. `SIZE`
    /// is the width of `raw`, or 0 to calculate it. The load and the store of the length are there for each field, so LLVM
    /// holds it in a register from field to field.
    #[inline(always)]
    fn put<const SIZE: usize>(
        &mut self,
        set: bool,
        number: u32,
        wire: u32,
        raw: u64,
        room: usize,
        value: &[u8],
    ) -> Result<(), Error> {
        let mut end = self.len;
        if set {
            if wire == LEN && raw > LENGTH_MAX as u64 {
                return Err(Error::new(ErrorKind::Length, end));
            }
            let tag = u64::from(tag(number, wire, end)?);
            let first = width(tag);
            let head = first + if SIZE == 0 { size(wire, raw) } else { SIZE };
            let count = head + room;
            if count > self.limit.wrapping_sub(end) {
                cold_path();
                end = self.open.fit(self.out, end, end.saturating_add(count))?;
                self.limit = self.open.limit.get();
            }
            let start = end;
            end = start.wrapping_add(count);
            let (head, room) = self.out[start..end].split_at_mut(head);
            let (first, second) = head.split_at_mut(first);
            fill(first, VARINT, tag);
            fill(second, wire, raw);
            copy(room, value);
        }
        self.len = end;
        Ok(())
    }
}

/// The tag of a field, or the refusal of its number at the offset `at`.
#[inline(always)]
fn tag(number: u32, wire: u32, at: usize) -> Result<u32, Error> {
    if number == 0 || number > NUMBER_MAX {
        return Err(Error::new(ErrorKind::Tag, at));
    }
    Ok(number << 3 | wire)
}

impl Open<'_> {
    /// A writer that appends to this message at `len`, inside `depth` others.
    #[inline(always)]
    fn writer<'w>(&'w self, out: &'w mut [u8], len: usize, depth: u32) -> Writer<'w> {
        Writer {
            out,
            len,
            limit: self.limit.get(),
            depth,
            open: self,
        }
    }

    /// Appends a field with the bytes `value`, whose length has more than two bytes, at `len`, and returns the offset after
    /// it. The copy of the value takes much longer than the call, so all fields share this code. It takes no `Writer`: a load
    /// of two of its fields at once waited until the last copy was in the cache.
    #[cold]
    #[inline(never)]
    fn long(&self, out: &mut [u8], len: usize, number: u32, value: &[u8]) -> Result<usize, Error> {
        let mut writer = self.writer(out, len, 0);
        writer.put::<0>(true, number, LEN, value.len() as u64, value.len(), value)?;
        Ok(writer.len)
    }

    /// Writes the length of the content up to `end`, and returns the offset after the content. The content moves if its
    /// length needs fewer bytes than it has.
    #[cold]
    #[inline(never)]
    fn close(&self, out: &mut [u8], end: usize) -> Result<usize, Error> {
        let len = end.wrapping_sub(self.start.get()) as u64;
        let end = self.fit(out, end, end)?;
        let start = self.start.get();
        fill(&mut out[start - self.width.get()..start], VARINT, len);
        Ok(end)
    }

    /// Puts the content at `start`, after a length of `width` bytes. The lengths around it can count content up to `limit`.
    #[inline(always)]
    fn place(&self, start: usize, width: usize, limit: usize) {
        self.start.set(start);
        self.width.set(width);
        self.limit.set(limit.min(start.wrapping_add(MOST[width - 1])));
    }

    /// Gives this length, and those around it that need it, the width for content up to `end`. Moves the content, which is
    /// complete up to `kept`, and returns the new `kept`.
    #[inline(never)]
    fn fit(&self, out: &mut [u8], kept: usize, end: usize) -> Result<usize, Error> {
        let Some(outer) = self.outer else {
            return Err(Error::new(ErrorKind::Full, kept));
        };
        let (start, used) = (self.start.get(), self.width.get());
        let len = end.wrapping_sub(start);
        if len > LENGTH_MAX {
            return Err(Error::new(ErrorKind::Length, kept));
        }
        let new = width(len as u64);
        let end = end.saturating_add(new).wrapping_sub(used);
        let moved = if end <= outer.limit.get() {
            kept
        } else {
            outer.fit(out, kept, end)?
        };
        let from = start.wrapping_add(moved).wrapping_sub(kept);
        let to = from.wrapping_add(new).wrapping_sub(used);
        self.place(to, new, outer.limit.get());
        if to != from {
            out.copy_within(from..moved, to);
        }
        Ok(moved.wrapping_add(new).wrapping_sub(used))
    }
}

macro_rules! byte_fields {
    ($($name:ident $repeated:ident $optional:ident $type:ty;)*) => {
        impl Writer<'_> {
            $(
                #[doc = concat!("Writes a `", stringify!($name), "` field. An empty value writes nothing, as proto3 requires.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $name(&mut self, number: u32, value: &$type) -> Result<(), Error> {
                    self.field(!value.is_empty(), number, value.as_ref())
                }

                #[doc = concat!("Writes an `optional ", stringify!($name), "` field or a member of a `oneof`, also when it is empty.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $optional(&mut self, number: u32, value: Option<&$type>) -> Result<(), Error> {
                    let Some(value) = value else { return Ok(()) };
                    self.field(true, number, value.as_ref())
                }

                #[doc = concat!("Writes each value of a `repeated ", stringify!($name), "` field, also an empty one.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer. The values before the refused one stay.
                #[inline(always)]
                pub fn $repeated(
                    &mut self,
                    number: u32,
                    values: impl IntoIterator<Item: AsRef<$type>>,
                ) -> Result<(), Error> {
                    for value in values {
                        self.field(true, number, value.as_ref().as_ref())?;
                    }
                    Ok(())
                }
            )*
        }
    };
}
byte_fields! {
    string repeated_string optional_string str;
    bytes repeated_bytes optional_bytes [u8];
}

macro_rules! numbers {
    ($($name:ident $repeated:ident $optional:ident $type:ident $wire:ident $from:expr, $into:expr;)*) => {
        impl Writer<'_> {
            $(
                #[doc = concat!("Writes a field with the type `", stringify!($name), "`. The default value writes nothing, as proto3 requires.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $name(&mut self, number: u32, value: $type) -> Result<(), Error> {
                    let raw = convert(value, $into);
                    self.number(raw != 0, number, $wire, raw)
                }

                #[doc = concat!("Writes an `optional ", stringify!($name), "` field or a member of a `oneof`, also with the default value.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $optional(&mut self, number: u32, value: Option<$type>) -> Result<(), Error> {
                    let Some(value) = value else { return Ok(()) };
                    self.number(true, number, $wire, convert(value, $into))
                }

                #[doc = concat!("Writes a `repeated ", stringify!($name), "` field in the packed form. No values write nothing.")]
                /// The first of two passes over the values gives the length of the field.
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $repeated(
                    &mut self,
                    number: u32,
                    values: impl IntoIterator<Item: Borrow<$type>, IntoIter: Clone>,
                ) -> Result<(), Error> {
                    self.packed(number, $wire, values.into_iter().map(|value| convert(*value.borrow(), $into)))
                }
            )*
        }
    };
}
scalars!(numbers);

impl Writer<'_> {
    /// Appends a packed field: its length from one pass over the values, and then the values.
    #[inline(always)]
    fn packed(&mut self, number: u32, wire: u32, values: impl Iterator<Item = u64> + Clone) -> Result<(), Error> {
        // The values can take more bytes than a 32-bit `usize` counts.
        let len = values.clone().fold(0, |len, raw| len + size(wire, raw) as u64);
        if len == 0 {
            return Ok(());
        }
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        self.put::<0>(true, number, LEN, len as u64, len, &[])?;
        let room = &mut self.out[self.len - len..self.len];
        if wire == VARINT {
            let mut at = 0;
            for raw in values {
                at = varint(room, at, raw).unwrap_or(at);
            }
        } else {
            let size = size(wire, 0);
            for (to, raw) in room.chunks_exact_mut(size).zip(values) {
                to.copy_from_slice(&raw.to_le_bytes()[..size]);
            }
        }
        Ok(())
    }
}

/// The bytes of `raw` with the wire type `wire`.
#[inline(always)]
const fn size(wire: u32, raw: u64) -> usize {
    match wire {
        FIXED32 => 4,
        FIXED64 => 8,
        _ => width(raw),
    }
}

/// Fills `room`, whose length is the [`size`] of `raw`.
#[inline(always)]
fn fill(mut room: &mut [u8], wire: u32, mut raw: u64) {
    if wire == FIXED32 || wire == FIXED64 {
        let len = room.len();
        return room.copy_from_slice(&raw.to_le_bytes()[..len]);
    }
    if room.len() > 8
        && let Some((word, rest)) = room.split_first_chunk_mut()
    {
        *word = (spread(raw) | 0x8080_8080_8080_8080).to_le_bytes();
        (room, raw) = (rest, raw >> 56);
    }
    if let [last] = room {
        *last = low(raw).to_le_bytes()[0];
    } else if let [first, rest @ .., last] = room {
        *first = low(raw).to_le_bytes()[0] | 0x80;
        for byte in rest {
            raw >>= 7;
            *byte = low(raw).to_le_bytes()[0] | 0x80;
        }
        *last = low(raw >> 7).to_le_bytes()[0];
    }
}

/// Writes `raw` in groups of seven bits at `at`, and returns the offset after it, or `None` for no room.
#[inline(always)]
fn varint(room: &mut [u8], mut at: usize, mut raw: u64) -> Option<usize> {
    if raw >> 56 != 0 {
        *room.get_mut(at..)?.first_chunk_mut()? = (spread(raw) | 0x8080_8080_8080_8080).to_le_bytes();
        raw >>= 56;
        at += 8;
    }
    while raw >= 0x80 {
        *room.get_mut(at)? = low(raw).to_le_bytes()[0] | 0x80;
        raw >>= 7;
        at += 1;
    }
    *room.get_mut(at)? = low(raw).to_le_bytes()[0];
    Some(at + 1)
}

/// Spreads the low 56 bits of `raw` to the low seven bits of eight bytes.
#[inline(always)]
const fn spread(raw: u64) -> u64 {
    let raw = raw & 0x0FFF_FFFF | (raw & 0x00FF_FFFF_F000_0000) << 4;
    let raw = raw & 0x0000_3FFF_0000_3FFF | (raw & 0x0FFF_C000_0FFF_C000) << 2;
    raw & 0x007F_007F_007F_007F | (raw & 0x3F80_3F80_3F80_3F80) << 1
}

/// The bytes of `raw` as a varint.
#[inline(always)]
const fn width(raw: u64) -> usize {
    ((raw | 1).ilog2() * 9 + 73) as usize / 64
}
