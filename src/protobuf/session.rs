use super::{
    DEPTH_MAX, END, Error, ErrorKind, FIXED32, FIXED64, LEN, START, VARINT, convert, low,
    read::{STARTS, length, raw, tag},
};

/// The bytes of the longest header: a tag of 5 bytes and a number of 10 bytes.
const HEADER_MAX: usize = 15;

/// A reader of one message that arrives in pieces of any size.
///
/// The session holds no byte of a field, so a byte field of up to 2 GiB needs no buffer. It gives a nested message as a
/// byte field: read it with a second session, or collect its bytes and [`read`](super::read) them.
///
/// ```
/// use rscodec::protobuf::{Error, Session};
///
/// /// Appends the field `bytes data = 10` of a `ReadResponse` that arrives in pieces.
/// fn read_response(len: usize, pieces: &[&[u8]], data: &mut Vec<u8>) -> Result<(), Error> {
///     let mut session = Session::new(len);
///     for mut piece in pieces.iter().copied() {
///         while let Some(part) = session.next(&mut piece)? {
///             if part.number() == 10 {
///                 data.extend_from_slice(part.bytes()?);
///             }
///         }
///     }
///     session.finish()
/// }
///
/// let mut data = Vec::new();
/// read_response(7, &[b"\x52", b"\x05he", b"llo"], &mut data)?;
/// assert_eq!(data, b"hello");
/// # Ok::<(), Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Session {
    len: usize,
    /// The offset of the next header, or of the next byte of a byte field.
    at: usize,
    /// The last byte field: its tag, the offset of its value, and the count of its bytes to come.
    tag: u32,
    value: usize,
    left: usize,
    /// The start of a header that the pieces so far do not hold in full.
    header: [u8; HEADER_MAX],
    held: usize,
    /// The numbers of the open groups.
    groups: [u32; DEPTH_MAX as usize],
    open: u32,
}

impl Session {
    /// A session at the start of a message of `len` bytes. The framing of the message gives this length.
    #[must_use]
    pub const fn new(len: usize) -> Self {
        Self {
            len,
            at: 0,
            tag: 0,
            value: 0,
            left: 0,
            header: [0; HEADER_MAX],
            held: 0,
            groups: [0; DEPTH_MAX as usize],
            open: 0,
        }
    }

    /// The next number or the next bytes of a byte field, or `None` when the session needs another piece or the message
    /// is complete. Moves `piece` past the bytes that it read. Bytes after the end of the message stay in `piece`.
    ///
    /// # Errors
    ///
    /// The refusals of [`Message::next`](super::Message::next), with the same offsets. A field whose length passes the
    /// end of the message gives [`ErrorKind::End`] before its first byte. The same call gives the same refusal again.
    pub fn next<'p>(&mut self, piece: &mut &'p [u8]) -> Result<Option<Part<'p>>, Error> {
        loop {
            if self.left > 0 {
                let (bytes, rest) = piece.split_at(self.left.min(piece.len()));
                if bytes.is_empty() {
                    return Ok(None);
                }
                *piece = rest;
                self.at += bytes.len();
                self.left -= bytes.len();
                if self.open == 0 {
                    return Ok(Some(self.part(self.left as u64, bytes)));
                }
                continue;
            }
            let rest = self.len - self.at;
            if rest == 0 && self.open == 0 {
                return Ok(None);
            }
            let held = self.held;
            let count = piece.len().min(HEADER_MAX.min(rest) - held);
            self.header[held..held + count].copy_from_slice(&piece[..count]);
            let refuse = |kind, offset| Err(Error::new(kind, self.at + offset));
            let (tag, value, number, end) = match header(&self.header[..held + count]) {
                Ok(header) => header,
                Err(error) if error.kind() == ErrorKind::End && held + count < rest => {
                    *piece = &piece[count..];
                    self.held += count;
                    return Ok(None);
                }
                Err(error) => return refuse(error.kind(), error.offset()),
            };
            let wire = tag & 7;
            match wire {
                LEN if number > (rest - end) as u64 => return refuse(ErrorKind::End, value),
                START if self.open == DEPTH_MAX => return refuse(ErrorKind::Depth, value),
                END if self.groups[..self.open as usize].last() != Some(&(tag >> 3)) => {
                    return refuse(ErrorKind::Group, 0);
                }
                _ => {}
            }
            *piece = &piece[end - held..];
            self.held = 0;
            (self.tag, self.value) = (tag, self.at + value);
            self.at += end;
            match wire {
                START => {
                    self.groups[self.open as usize] = tag >> 3;
                    self.open += 1;
                }
                END => self.open -= 1,
                LEN if number > 0 => self.left = low(number) as usize,
                _ if self.open == 0 => return Ok(Some(self.part(number, &[]))),
                _ => {}
            }
        }
    }

    /// Checks that the pieces so far held the whole message.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::End`] at the length of the pieces so far.
    pub const fn finish(self) -> Result<(), Error> {
        if self.at == self.len {
            return Ok(());
        }
        Err(Error::new(ErrorKind::End, self.at + self.held))
    }

    const fn part<'p>(&self, raw: u64, bytes: &'p [u8]) -> Part<'p> {
        Part {
            tag: self.tag,
            value: self.value,
            raw,
            bytes,
        }
    }
}

/// A number, or the next bytes of a byte field, from a [`Session`]. Take it with the method of its declared type.
#[derive(Clone, Copy, Debug)]
pub struct Part<'p> {
    tag: u32,
    value: usize,
    /// The number, or the count of the bytes to come.
    raw: u64,
    bytes: &'p [u8],
}

impl<'p> Part<'p> {
    /// The field number, 1 to 536,870,911.
    #[must_use]
    pub const fn number(&self) -> u32 {
        self.tag >> 3
    }

    /// The next bytes of a `string`, `bytes`, message, or packed field. They are empty only for an empty field. The
    /// session does not check that a string is UTF-8.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] for a number.
    pub const fn bytes(&self) -> Result<&'p [u8], Error> {
        if self.tag & 7 != LEN {
            return Err(Error::new(ErrorKind::Type, self.value));
        }
        Ok(self.bytes)
    }

    /// The count of the bytes of the field after this part. So the first part of a field gives the length of the field:
    /// this count and the length of [`bytes`](Self::bytes). A number gives 0.
    #[must_use]
    pub const fn left(&self) -> usize {
        if self.tag & 7 == LEN { low(self.raw) as usize } else { 0 }
    }
}

macro_rules! parts {
    ($($name:ident $repeated:ident $optional:ident $type:ident $wire:ident $from:expr, $into:expr;)*) => {
        impl Part<'_> {
            $(
                #[doc = concat!("The value of a field with the type `", stringify!($name), "`.")]
                ///
                /// # Errors
                ///
                /// [`ErrorKind::Type`].
                pub fn $name(&self) -> Result<$type, Error> {
                    if self.tag & 7 != $wire {
                        return Err(Error::new(ErrorKind::Type, self.value));
                    }
                    Ok(convert(self.raw, $from))
                }
            )*
        }
    };
}
scalars!(parts);

/// The header at the start of `bytes`: its tag, the offset after the tag, its number or length, and the offset after
/// that.
fn header(bytes: &[u8]) -> Result<(u32, usize, u64, usize), Error> {
    let (tag, value) = tag(bytes, 0, STARTS | 1 << END)?;
    let (number, end) = match tag & 7 {
        START | END => (0, value),
        LEN => length(bytes, value).map(|(len, end)| (len as u64, end))?,
        wire => raw(bytes, value, wire)?,
    };
    Ok((tag, value, number, end))
}
