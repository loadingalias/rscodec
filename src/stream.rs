//! Shared progress for DEFLATE, gzip, zlib, Brotli, bzip2, XZ, and Zstandard streams, and for the escapes of a JSON
//! string.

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

/// What the input of an encoder call ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flush {
    /// More input follows. The encoder can keep the end of the input for later calls.
    None,
    /// The output ends on a byte boundary with all of the input so far, so a decoder gives all of it. The open block
    /// ends there, which costs a few bytes. DEFLATE adds an empty stored block, `00 00 ff ff`, and Brotli an empty
    /// metadata block.
    Sync,
    /// The input ends the stream.
    Finish,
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

/// Gives each byte of `words`. `align_to_mut` does not promise all bytes in its middle slice, so it does not serve.
#[cfg(any(feature = "brotli", feature = "bzip2", feature = "xz", feature = "zstd"))]
#[expect(unsafe_code, reason = "all bytes of a caller-owned word can store data of a codec")]
pub(crate) fn word_bytes(words: &mut [u32]) -> &mut [u8] {
    // SAFETY: the span is the initialized memory of `words`, and `u8` has alignment one. Each byte value keeps each
    // word valid. The result borrows `words` exclusively for its lifetime.
    unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), size_of_val(words)) }
}
