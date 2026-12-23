use core::{borrow::Borrow, cell::Cell};

use super::{DEPTH_MAX, Error, ErrorKind, FIXED32, FIXED64, LEN, LENGTH_MAX, VARINT, convert, low};
use crate::copy::copy;

/// The highest field number.
const NUMBER_MAX: u32 = (1 << 29) - 1;

/// The bytes of the longest tag and number.
const HEAD_MAX: usize = 15;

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
        limit: Cell::new(out.len()),
        outer: None,
    };
    let mut writer = Writer {
        out,
        len: 0,
        depth: 0,
        open: &open,
    };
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
        out.head(number, len, 0)?;
        Ok(())
    })
}

/// The cursor of [`write()`] in one message. After a failed call, the message is as it was before the call.
#[derive(Debug)]
pub struct Writer<'w> {
    out: &'w mut [u8],
    len: usize,
    depth: u32,
    open: &'w Open<'w>,
}

/// The length of a field whose content is not complete. It has the width for the content so far. Each writer borrows
/// the lengths around it, so they need no table. The outermost message has no length field.
#[derive(Debug)]
struct Open<'w> {
    /// The offset of the content.
    start: Cell<usize>,
    /// The end of the content that this length and those around it can count with their widths, or of the output.
    limit: Cell<usize>,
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
        let before = self.len;
        self.number(number, LEN, 0)?;
        let open = Open {
            start: Cell::new(self.len),
            limit: Cell::new(self.open.limit.get().min(self.len + MOST[0])),
            outer: Some(self.open),
        };
        let mut inner = Writer {
            out: self.out,
            len: self.len,
            depth: self.depth + 1,
            open: &open,
        };
        let result = message(&mut inner);
        let (start, end) = (open.start.get(), inner.len);
        let head = start - width((end - start) as u64);
        if result.is_ok() {
            varint(self.out, head, (end - start) as u64);
            self.len = end;
        } else {
            // The lengths around this field can have a width for a value that is now gone.
            let keep = head - width(u64::from(number << 3));
            self.open.fit(self.out, end, keep, keep)?;
            self.len = before;
        }
        result
    }

    /// Appends a field with the bytes `value`.
    #[inline(always)]
    fn field(&mut self, number: u32, value: &[u8]) -> Result<(), Error> {
        copy(self.head(number, value.len(), value.len())?, value);
        Ok(())
    }

    /// Appends the tag and the length `len` of a field, and `room` bytes, which the caller then writes.
    #[inline(always)]
    fn head(&mut self, number: u32, len: usize, room: usize) -> Result<&mut [u8], Error> {
        if len > LENGTH_MAX {
            return Err(Error::new(ErrorKind::Length, self.len));
        }
        self.put(tag(number, LEN, self.len)?, len as u64, room)
    }

    /// Appends a field with the raw number `raw`.
    #[inline(always)]
    fn number(&mut self, number: u32, wire: u32, raw: u64) -> Result<(), Error> {
        self.put(tag(number, wire, self.len)?, raw, 0)?;
        Ok(())
    }

    /// Appends a tag, the number or the length `raw`, and `len` bytes, which the caller then writes.
    #[inline(always)]
    fn put(&mut self, tag: u32, raw: u64, len: usize) -> Result<&mut [u8], Error> {
        let start = if let Some(room) = self.out.get_mut(self.len..self.open.limit.get())
            && let Some(count) = encode(room, tag, raw)
            && len <= room.len() - count
        {
            self.len + count
        } else {
            self.open.append(self.out, self.len, tag, raw, len)?
        };
        self.len = start + len;
        Ok(&mut self.out[start..self.len])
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
    /// Appends as [`Writer::put`] where the output ends or a length needs another byte. Gives the offset of the `len` bytes.
    #[inline(never)]
    fn append(&self, out: &mut [u8], end: usize, tag: u32, raw: u64, len: usize) -> Result<usize, Error> {
        let count = encode(&mut [0; HEAD_MAX], tag, raw).unwrap_or_default();
        let end = self.fit(out, end, end, end.saturating_add(count + len))?;
        encode(&mut out[end..], tag, raw);
        Ok(end + count)
    }

    /// Gives each length the width for content up to `end`, and moves the content, which is complete up to `keep`. The
    /// lengths have the widths for content up to `was`. Gives the new `keep`.
    fn fit(&self, out: &mut [u8], was: usize, keep: usize, end: usize) -> Result<usize, Error> {
        if keep == was && end <= self.limit.get() {
            return Ok(keep);
        }
        let Some(outer) = self.outer else {
            return if keep == was {
                Err(Error::new(ErrorKind::Full, was))
            } else {
                Ok(keep)
            };
        };
        let start = self.start.get();
        if end - start > LENGTH_MAX {
            return Err(Error::new(ErrorKind::Length, was));
        }
        let (old, new) = (width((was - start) as u64), width((end - start) as u64));
        let kept = outer.fit(out, was, keep, end + new - old)?;
        let from = start + kept - keep;
        let to = from + new - old;
        if to != from {
            out.copy_within(from..kept, to);
        }
        self.start.set(to);
        self.limit.set(outer.limit.get().min(to + MOST[new - 1]));
        Ok(kept + new - old)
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
                    if value.is_empty() { Ok(()) } else { self.field(number, value.as_ref()) }
                }

                #[doc = concat!("Writes an `optional ", stringify!($name), "` field or a member of a `oneof`, also when it is empty.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $optional(&mut self, number: u32, value: Option<&$type>) -> Result<(), Error> {
                    value.map_or(Ok(()), |value| self.field(number, value.as_ref()))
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
                    values.into_iter().try_for_each(|value| self.field(number, value.as_ref().as_ref()))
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
                    match convert(value, $into) {
                        0 => Ok(()),
                        raw => self.number(number, $wire, raw),
                    }
                }

                #[doc = concat!("Writes an `optional ", stringify!($name), "` field or a member of a `oneof`, also with the default value.")]
                ///
                /// # Errors
                ///
                /// A refusal of the writer.
                #[inline(always)]
                pub fn $optional(&mut self, number: u32, value: Option<$type>) -> Result<(), Error> {
                    value.map_or(Ok(()), |value| self.number(number, $wire, convert(value, $into)))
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
        let fixed = fixed(wire);
        // The values can take more bytes than a 32-bit `usize` counts.
        let size = |raw| if fixed == 0 { width(raw) } else { fixed } as u64;
        let len = values.clone().fold(0, |len, raw| len + size(raw));
        if len == 0 {
            return Ok(());
        }
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        let room = self.head(number, len, len)?;
        if fixed == 0 {
            let mut at = 0;
            for raw in values {
                at = varint(room, at, raw).unwrap_or(at);
            }
        } else {
            for (to, raw) in room.chunks_exact_mut(fixed).zip(values) {
                to.copy_from_slice(&raw.to_le_bytes()[..fixed]);
            }
        }
        Ok(())
    }
}

/// Writes a tag and a number to the start of `room`, and returns the count of their bytes, or `None` for no room.
#[inline(always)]
fn encode(room: &mut [u8], tag: u32, raw: u64) -> Option<usize> {
    let at = varint(room, 0, u64::from(tag))?;
    let fixed = fixed(tag & 7);
    if fixed == 0 {
        return varint(room, at, raw);
    }
    room.get_mut(at..at + fixed)?
        .copy_from_slice(&raw.to_le_bytes()[..fixed]);
    Some(at + fixed)
}

/// The bytes of a number with the wire type `wire`, or 0 for a varint.
const fn fixed(wire: u32) -> usize {
    match wire {
        FIXED32 => 4,
        FIXED64 => 8,
        _ => 0,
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
const fn width(raw: u64) -> usize {
    (raw | 1).bit_width().div_ceil(7) as usize
}
