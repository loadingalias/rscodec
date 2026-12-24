use core::{fmt, hint::cold_path};

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The tag at the offset names no field: its number is 0, its wire type is 6 or 7, or it has more than 32 bits or
    /// five bytes. The writer: the field number is 0 or above 536,870,911.
    Tag,
    /// The number at the offset has more than 64 bits.
    Varint,
    /// The length at the offset is 2 GiB or more, which each official parser refuses. The writer gives it for a value
    /// or a message of that length.
    Length,
    /// The message ends before the tag, the number, or the bytes at the offset end, or before the end of a group.
    End,
    /// The end of a group at the offset has no start with its number in this message.
    Group,
    /// The bytes of a string from the offset are not UTF-8.
    Utf8,
    /// The message or the group at the offset is the 101st inside another. The official C++ and Java parsers have this
    /// limit.
    Depth,
    /// The value at the offset has another wire type than the method reads. The reader can continue: the next call of
    /// [`Message::next`](super::Message::next) skips the value, as for an unknown field.
    Type,
    /// The writer: the output has no room at the offset.
    Full,
}

/// A refusal: its cause and the offset of the cause in the input. It holds no byte of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Error {
    kind: ErrorKind,
    offset: usize,
}

impl Error {
    /// The refusal of `kind` at `offset`. A reader that refuses a valid message, for example one that lacks a field that
    /// its type needs, gives its own refusal with it.
    #[must_use]
    #[inline(always)]
    pub const fn new(kind: ErrorKind, offset: usize) -> Self {
        cold_path();
        Self { kind, offset }
    }

    /// The cause.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The byte offset in the outermost message. For a value, the offset after its tag. For the writer, the written
    /// length at the refusal, with its room for the lengths of the open messages.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Protocol Buffers {:?} at byte {}", self.kind, self.offset)
    }
}

impl core::error::Error for Error {}
