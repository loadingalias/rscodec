//! The progress of a streaming codec: DEFLATE, gzip, zlib, Brotli, and XZ. One driver loop serves each of them.

/// What the decoder or the encoder needs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    /// The call read all of its input, and the stream continues. Call again with more input.
    Input,
    /// The output is full. Call again with more output and the unread input.
    Output,
    /// The stream ended. For the decoder, the bytes read end with the last byte of the stream. For the
    /// encoder, the output so far holds the whole stream.
    Done,
}

/// The result of one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Progress {
    /// The bytes of the input that the call read.
    pub read: usize,
    /// The bytes at the start of the output that the call wrote. Bytes after them are unspecified.
    pub written: usize,
    /// What the decoder or the encoder needs next.
    pub status: Status,
}
