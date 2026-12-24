use core::str::{self, Utf8Error};

use super::{DEPTH_MAX, END, Error, ErrorKind, FIXED32, FIXED64, LEN, LENGTH_MAX, START, VARINT, convert, low};

/// Reads the fields of one message. The values borrow `input`.
#[must_use]
pub const fn read(input: &[u8]) -> Message<'_> {
    Message {
        input,
        at: 0,
        tag: 0,
        depth: 0,
    }
}

/// The cursor of [`read`] in one message. After a refused call, the cursor is as it was before the call.
#[derive(Clone, Debug)]
pub struct Message<'a> {
    /// The outermost message, up to the end of this one.
    input: &'a [u8],
    at: usize,
    /// The tag of a field whose value the caller did not take, or 0.
    tag: u32,
    depth: u32,
}

impl<'a> Message<'a> {
    /// The next field, or `None` at the end of the message. The call skips the value of the field before it when the
    /// caller did not take that value.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Tag`] or [`ErrorKind::End`] for the tag, [`ErrorKind::Group`] for an end of a group with no start, or
    /// the refusal of a skipped value: [`ErrorKind::Varint`], [`ErrorKind::Length`], [`ErrorKind::End`],
    /// [`ErrorKind::Depth`], or a refusal in a skipped group.
    #[inline(always)]
    #[expect(
        clippy::should_implement_trait,
        reason = "a field borrows the message, which `Iterator` does not permit"
    )]
    pub fn next(&mut self) -> Result<Option<Field<'_, 'a>>, Error> {
        if self.tag != 0 {
            self.at = skip(self.input, self.at, self.tag, self.depth)?;
            self.tag = 0;
        }
        if self.at >= self.input.len() {
            return Ok(None);
        }
        (self.tag, self.at) = tag(self.input, self.at, STARTS)?;
        Ok(Some(Field { message: self }))
    }
}

/// One field of a message. Take its value with the method of its declared type, or leave the value for
/// [`Message::next`] to skip.
#[derive(Debug)]
pub struct Field<'m, 'a> {
    message: &'m mut Message<'a>,
}

impl<'a> Field<'_, 'a> {
    /// The field number, 1 to 536,870,911.
    #[inline]
    #[must_use]
    pub const fn number(&self) -> u32 {
        self.message.tag >> 3
    }

    /// The value of a `string` field.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`], [`ErrorKind::Length`], [`ErrorKind::End`], or [`ErrorKind::Utf8`].
    #[inline(always)]
    pub fn string(self) -> Result<&'a str, Error> {
        self.take(LEN, |input, at| {
            let (start, end) = span(input, at, None)?;
            match text(&input[start..end]) {
                Ok(text) => Ok((text, end)),
                Err(error) => Err(Error::new(ErrorKind::Utf8, start + error.valid_up_to())),
            }
        })
    }

    /// The value of a `bytes` field.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`], [`ErrorKind::Length`], or [`ErrorKind::End`].
    #[inline(always)]
    pub fn bytes(self) -> Result<&'a [u8], Error> {
        self.take(LEN, |input, at| {
            // These values are often long. A length from one word needs no call.
            let (start, end) = span(input, at, short(input, at))?;
            Ok((&input[start..end], end))
        })
    }

    /// The fields of a nested message, or of one entry of a `map`: its key in field 1 and its value in field 2.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`], [`ErrorKind::Length`], [`ErrorKind::End`], or [`ErrorKind::Depth`].
    #[inline(always)]
    pub fn message(self) -> Result<Message<'a>, Error> {
        let depth = self.message.depth;
        self.take(LEN, |input, at| {
            if depth == DEPTH_MAX {
                return Err(Error::new(ErrorKind::Depth, at));
            }
            let (start, end) = span(input, at, None)?;
            let message = Message {
                input: &input[..end],
                at: start,
                tag: 0,
                depth: depth + 1,
            };
            Ok((message, end))
        })
    }

    /// Reads a value of the wire type `wire`, and moves the message past it.
    #[inline(always)]
    fn take<T>(self, wire: u32, value: impl FnOnce(&'a [u8], usize) -> Result<(T, usize), Error>) -> Result<T, Error> {
        let Message { input, at, tag, .. } = *self.message;
        if tag & 7 != wire {
            return Err(Error::new(ErrorKind::Type, at));
        }
        let (value, end) = value(input, at)?;
        (self.message.at, self.message.tag) = (end, 0);
        Ok(value)
    }

    /// The offsets of the start and the end of the values of a repeated field: those of a packed field, or of one separate
    /// value of the wire type `wire`.
    #[inline(always)]
    fn list(&self, wire: u32) -> Result<(usize, usize), Error> {
        let Message { input, at, tag, .. } = *self.message;
        match tag & 7 {
            LEN => span(input, at, None),
            kind if kind == wire => Ok((at, raw(input, at, wire)?.1)),
            _ => Err(Error::new(ErrorKind::Type, at)),
        }
    }

    /// The numbers of a repeated field, each converted by `from`. A closure for each type has one caller, so LLVM keeps
    /// its state in registers.
    #[inline(always)]
    fn varints<T, F: Fn(u64) -> T + Clone>(
        self,
        from: F,
    ) -> Result<impl ExactSizeIterator<Item = T> + Clone + use<'a, T, F>, Error> {
        let (start, end) = self.list(VARINT)?;
        let input = &self.message.input[..end];
        let count = count(input, start)?;
        (self.message.at, self.message.tag) = (end, 0);
        let mut rest = &input[start..];
        Ok((0..count).map(move |_| {
            let value;
            (value, rest) = match rest {
                [a @ ..0x80, rest @ ..] => (u64::from(*a), rest),
                [a, b @ ..0x80, rest @ ..] => (u64::from(a & 0x7F) | u64::from(*b) << 7, rest),
                _ => {
                    let (value, count) = long(rest).unwrap_or_else(|| groups::<10, 1>(rest, 0));
                    (value, &rest[count..])
                }
            };
            from(value)
        }))
    }

    /// The values of a repeated field, whose width is `N` bytes.
    #[inline(always)]
    fn fixed<const N: usize>(
        self,
        wire: u32,
    ) -> Result<impl ExactSizeIterator<Item = [u8; N]> + Clone + use<'a, N>, Error> {
        let (start, end) = self.list(wire)?;
        let (values, rest) = self.message.input[start..end].as_chunks();
        if !rest.is_empty() {
            return Err(Error::new(ErrorKind::End, end - rest.len()));
        }
        (self.message.at, self.message.tag) = (end, 0);
        Ok(values.iter().copied())
    }
}

macro_rules! fields {
    ($($name:ident $repeated:ident $optional:ident $type:ident $wire:ident $from:expr, $into:expr;)*) => {
        impl<'a> Field<'_, 'a> {
            $(
                #[doc = concat!("The value of ", article!($name), " field.")]
                ///
                /// # Errors
                ///
                /// [`ErrorKind::Type`], [`ErrorKind::End`], or [`ErrorKind::Varint`].
                #[inline(always)]
                pub fn $name(self) -> Result<$type, Error> {
                    self.take($wire, |input, at| raw(input, at, $wire)).map($from)
                }

                #[doc = concat!("The values of a `repeated ", stringify!($name), "` field, packed or separate.")]
                /// A message can have several fields with one number: extend a list with the values of each one.
                ///
                /// # Errors
                ///
                /// [`ErrorKind::Type`], [`ErrorKind::Length`], [`ErrorKind::End`], or [`ErrorKind::Varint`], for each value.
                #[inline(always)]
                pub fn $repeated(self) -> Result<impl ExactSizeIterator<Item = $type> + Clone + use<'a>, Error> {
                    list!(self, $wire, $from)
                }
            )*
        }
    };
}
macro_rules! list {
    ($field:expr, VARINT, $from:expr) => {
        $field.varints($from)
    };
    ($field:expr, FIXED32, $from:expr) => {
        Ok($field
            .fixed(FIXED32)?
            .map(|bytes| convert(u64::from(u32::from_le_bytes(bytes)), $from)))
    };
    ($field:expr, FIXED64, $from:expr) => {
        Ok($field
            .fixed(FIXED64)?
            .map(|bytes| convert(u64::from_le_bytes(bytes), $from)))
    };
}
macro_rules! article {
    (int32) => {
        "an `int32` or an enum"
    };
    (int64) => {
        "an `int64`"
    };
    ($name:ident) => {
        concat!("a `", stringify!($name), "`")
    };
}
scalars!(fields);

/// The bit of each byte of a word that a number sets when it has another byte.
const MORE: u64 = 0x8080_8080_8080_8080;

/// The wire types that start a field, one bit for each.
pub(super) const STARTS: u32 = 1 << VARINT | 1 << FIXED64 | 1 << LEN | 1 << START | 1 << FIXED32;

/// The tag at `at`, and the offset after it. Its wire type has its bit in `wires`.
#[inline(always)]
pub(super) fn tag(input: &[u8], at: usize, wires: u32) -> Result<(u32, usize), Error> {
    let (tag, end) = varint::<5, 0x0F>(input, at, ErrorKind::Tag)?;
    let tag = low(tag);
    if tag < 8 || wires >> (tag & 7) & 1 == 0 {
        let kind = if tag > 7 && tag & 7 == END {
            ErrorKind::Group
        } else {
            ErrorKind::Tag
        };
        return Err(Error::new(kind, at));
    }
    Ok((tag, end))
}

/// The offsets of the start and the end of the bytes whose length is at `at`. The caller can give that length from
/// [`short`].
#[inline(always)]
fn span(input: &[u8], at: usize, known: Option<(u64, usize)>) -> Result<(usize, usize), Error> {
    let (len, start) = match known {
        Some((len, start)) => (low(len) as usize, start),
        None => length(input, at)?,
    };
    let end = start + len;
    if end > input.len() {
        return Err(Error::new(ErrorKind::End, at));
    }
    Ok((start, end))
}

/// The length at `at`, and the offset after it.
#[inline(always)]
pub(super) fn length(input: &[u8], at: usize) -> Result<(usize, usize), Error> {
    let (len, end) = varint::<10, 1>(input, at, ErrorKind::Length)?;
    match usize::try_from(len) {
        Ok(len) if len <= LENGTH_MAX => Ok((len, end)),
        _ => Err(Error::new(ErrorKind::Length, at)),
    }
}

/// The number at `at` with the wire type `wire`, which is not that of a length or a group, and the offset after it.
#[inline(always)]
pub(super) fn raw(input: &[u8], at: usize, wire: u32) -> Result<(u64, usize), Error> {
    let rest = &input[at..];
    match wire {
        VARINT => return varint::<10, 1>(input, at, ErrorKind::Varint),
        FIXED32 => rest
            .first_chunk()
            .map(|bytes| (u64::from(u32::from_le_bytes(*bytes)), at + 4)),
        _ => rest.first_chunk().map(|bytes| (u64::from_le_bytes(*bytes), at + 8)),
    }
    .ok_or_else(|| Error::new(ErrorKind::End, at))
}

/// The number at `at` in at most `BYTES` groups of seven bits, and the offset after it. A last group above `LAST` or a
/// longer number gives `kind`.
#[inline(always)]
fn varint<const BYTES: usize, const LAST: u8>(input: &[u8], at: usize, kind: ErrorKind) -> Result<(u64, usize), Error> {
    if let Some(byte @ ..0x80) = input.get(at) {
        return Ok((u64::from(*byte), at + 1));
    }
    match groups::<BYTES, LAST>(input, at) {
        (early, 0) => Err(Error::new(if early == 0 { kind } else { ErrorKind::End }, at)),
        found => Ok(found),
    }
}

/// The number of [`varint`], and the offset after it. An offset of 0 is no number: the value is then 1 if `input` ends too
/// early. The result fits two registers.
#[cold]
fn groups<const BYTES: usize, const LAST: u8>(input: &[u8], at: usize) -> (u64, usize) {
    if let Some(number) = short(input, at) {
        return number;
    }
    let bytes = &input[at..];
    let mut value = 0;
    for (group, &byte) in bytes.iter().take(BYTES).enumerate() {
        value |= u64::from(byte) << (7 * group);
        if byte < 0x80 && (group < BYTES - 1 || byte <= LAST) {
            return (value, at + group + 1);
        }
        value ^= 0x80 << (7 * group);
    }
    (u64::from(bytes.len() < BYTES), 0)
}

/// The number at `at` from one word, and the offset after it. `None` is a number of more than four bytes, or an input that
/// ends in the word.
#[inline(always)]
fn short(input: &[u8], at: usize) -> Option<(u64, usize)> {
    let word = u32::from_le_bytes(*input[at..].first_chunk()?);
    let ends = !word & 0x8080_8080;
    if ends == 0 {
        return None;
    }
    let number = join(u64::from(word & (ends - 1)));
    Some((number, at + ends.trailing_zeros() as usize / 8 + 1))
}

/// The number at the start of `bytes`, and the count of its bytes, 9 or 10, or `None` for a shorter one.
#[inline(always)]
fn long(bytes: &[u8]) -> Option<(u64, usize)> {
    let (word, rest) = bytes.split_first_chunk()?;
    let word = u64::from_le_bytes(*word);
    if word & MORE != MORE {
        return None;
    }
    match *rest {
        [last @ ..0x80, ..] => Some((join(word) | u64::from(last) << 56, 9)),
        [next, last, ..] => Some((join(word) | u64::from(next & 0x7F) << 56 | u64::from(last) << 63, 10)),
        _ => None,
    }
}

/// Joins the groups of seven bits in the bytes of `word`.
#[inline(always)]
const fn join(word: u64) -> u64 {
    let word = word & 0x007F_007F_007F_007F | (word & 0x7F00_7F00_7F00_7F00) >> 1;
    let word = word & 0x0000_3FFF_0000_3FFF | (word & 0x3FFF_0000_3FFF_0000) >> 2;
    word & 0x0FFF_FFFF | (word & 0x0FFF_FFFF_0000_0000) >> 4
}

/// The count of the numbers in `input` from `at`.
fn count(input: &[u8], mut at: usize) -> Result<usize, Error> {
    if let Some(count) = ends(&input[at..]) {
        return Ok(count);
    }
    let mut count = 0;
    while at < input.len() {
        (_, at) = varint::<10, 1>(input, at, ErrorKind::Varint)?;
        count += 1;
    }
    Ok(count)
}

/// The count of the numbers in `bytes`, or `None` when one has no end or more than 64 bits.
#[inline(always)]
fn ends(bytes: &[u8]) -> Option<usize> {
    let (words, rest) = bytes.as_chunks();
    let (mut at, mut start, mut count) = (0, 0, 0);
    for word in words {
        let ends = !u64::from_le_bytes(*word) & MORE;
        if ends != 0 {
            if !fits(bytes, start, at + ends.trailing_zeros() as usize / 8) {
                return None;
            }
            start = at + 8 - ends.leading_zeros() as usize / 8;
            // The highest byte of the product is the sum of the bytes.
            count += low((ends >> 7).wrapping_mul(0x0101_0101_0101_0101) >> 56) as usize;
        }
        at += 8;
    }
    for byte in rest {
        if *byte < 0x80 {
            if !fits(bytes, start, at) {
                return None;
            }
            start = at + 1;
            count += 1;
        }
        at += 1;
    }
    (start == at).then_some(count)
}

/// Whether the number in `bytes` from `start` to its last byte at `end` has at most 64 bits.
#[inline(always)]
fn fits(bytes: &[u8], start: usize, end: usize) -> bool {
    end - start < 9 || end - start == 9 && bytes[end] <= 1
}

/// The text of `bytes`. Most strings are ASCII, which has a faster check than UTF-8.
#[inline(always)]
fn text(bytes: &[u8]) -> Result<&str, Utf8Error> {
    if !bytes.is_ascii() {
        return str::from_utf8(bytes);
    }
    #[expect(unsafe_code, reason = "ASCII is UTF-8")]
    // SAFETY: Each byte is ASCII, so the bytes are UTF-8.
    Ok(unsafe { str::from_utf8_unchecked(bytes) })
}

/// The offset after the value at `at` of a field with the tag `field`, in a message or a group at `depth`.
#[cold]
fn skip(input: &[u8], mut at: usize, field: u32, depth: u32) -> Result<usize, Error> {
    match field & 7 {
        LEN => span(input, at, None).map(|(_, end)| end),
        START if depth == DEPTH_MAX => Err(Error::new(ErrorKind::Depth, at)),
        START => loop {
            let (inner, value) = tag(input, at, STARTS | 1 << END)?;
            if inner & 7 == END {
                let closes = inner >> 3 == field >> 3;
                return if closes {
                    Ok(value)
                } else {
                    Err(Error::new(ErrorKind::Group, at))
                };
            }
            at = skip(input, value, inner, depth + 1)?;
        },
        wire => raw(input, at, wire).map(|(_, end)| end),
    }
}
