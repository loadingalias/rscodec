//! The parts that the gzip and zlib wrappers share: the DEFLATE stream of a decoder at either entry point, the
//! bytes of a header or a trailer, and the encoder.

use core::fmt;

use crate::{
    deflate::{self, Flush, Level},
    stream::{Progress, Status},
};

/// The longest header or trailer: the 10 fixed bytes of a gzip member header.
const FRAME_MAX: usize = 10;

/// The check of a wrapper over its data, and the header of its encoder.
pub(crate) trait Check: Default {
    /// The header that the encoder writes at `level`.
    fn header(level: Level) -> Frame;
    /// Takes the next bytes of the data.
    fn update(&mut self, data: &[u8]);
    /// The trailer of the data so far.
    fn trailer(&self) -> Frame;
}

/// The bytes of a header or a trailer, and the count of them that an output or an input took.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    bytes: [u8; FRAME_MAX],
    len: usize,
    at: usize,
}

impl Frame {
    pub(crate) fn new<const N: usize>(bytes: [u8; N]) -> Self {
        const { assert!(N <= FRAME_MAX) };
        let mut frame = Self {
            bytes: [0; FRAME_MAX],
            len: N,
            at: 0,
        };
        frame.bytes[..N].copy_from_slice(&bytes);
        frame
    }

    /// The bytes that no output or input took.
    fn rest(&self) -> &[u8] {
        &self.bytes[self.at..self.len]
    }

    pub(crate) const fn is_done(&self) -> bool {
        self.at == self.len
    }

    /// Copies the rest to the start of `output`. Gives the count of bytes copied.
    fn put(&mut self, output: &mut [u8]) -> usize {
        let n = self.rest().len().min(output.len());
        output[..n].copy_from_slice(&self.rest()[..n]);
        self.at += n;
        n
    }

    /// Takes the bytes at the start of `input` that the rest starts with. Gives their count, or the index in the
    /// frame of the first byte that differs.
    pub(crate) fn take(&mut self, input: &[u8]) -> Result<usize, usize> {
        let rest = self.rest();
        if let Some(i) = rest.iter().zip(input).position(|(want, got)| want != got) {
            return Err(self.at + i);
        }
        let n = rest.len().min(input.len());
        self.at += n;
        Ok(n)
    }
}

/// The DEFLATE stream of a wrapper stream, through either entry point of [`deflate::Decoder`]. A gzip stream
/// starts a DEFLATE stream in each member.
#[derive(Debug)]
pub(crate) struct Body {
    deflate: deflate::Decoder,
    /// The `at` of the next call of `decode_at`, or `None` while the wrapper stream has no call of it.
    filled: Option<usize>,
    /// Where the output of the DEFLATE stream starts in the buffer of `decode_at`.
    base: usize,
}

impl Body {
    pub(crate) const fn new() -> Self {
        Self {
            deflate: deflate::Decoder::new(),
            filled: None,
            base: 0,
        }
    }

    /// Returns to the start of a wrapper stream.
    pub(crate) const fn reset(&mut self) {
        self.deflate.reset();
        self.filled = None;
        self.base = 0;
    }

    /// Whether a call continues the wrapper stream: `at` is `None` for `decode`, `len` is the length of the
    /// output, and `fresh` means that the stream read nothing. A stream keeps the entry point that it started
    /// with, and each call of `decode_at` gives the `at` where the last call left the buffer.
    pub(crate) fn admits(&self, at: Option<usize>, len: usize, fresh: bool) -> bool {
        match at {
            None => self.filled.is_none(),
            Some(at) => at <= len && self.filled.or_else(|| fresh.then_some(0)) == Some(at),
        }
    }

    /// Starts a DEFLATE stream at `pos` in the output.
    pub(crate) const fn start(&mut self, pos: usize) {
        self.deflate.reset();
        self.base = pos;
    }

    /// Decodes from `input` into `out` at `pos`, through `decode_at` if the call gave an `at`.
    pub(crate) fn decode(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        pos: usize,
        at: Option<usize>,
    ) -> Result<Progress, deflate::Error> {
        match at {
            // `base <= pos <= out.len()`: the DEFLATE stream started at `base`, and `admits` checked `at`.
            Some(_) => self.deflate.decode_at(input, &mut out[self.base..], pos - self.base),
            None => self.deflate.decode(input, &mut out[pos..]),
        }
    }

    /// Records where a call of `decode_at` left the buffer.
    pub(crate) const fn settle(&mut self, at: Option<usize>, written: usize) {
        if let Some(at) = at {
            self.filled = Some(at + written);
        }
    }

    /// Moves the last 32 KiB of the output of the open DEFLATE stream to the front of `buf`, and gives the `at`
    /// of the next call. `open` means that the wrapper stream is inside a DEFLATE stream, which can need its
    /// history. Outside one, no byte of the buffer is history, so the next call starts at 0.
    pub(crate) fn slide(&mut self, buf: &mut [u8], open: bool) -> usize {
        let Some(at) = self.filled else { return 0 };
        if at > buf.len() {
            return at;
        }
        let kept = if open {
            self.deflate.slide(&mut buf[self.base..])
        } else {
            0
        };
        if self.base > 0 {
            buf.copy_within(self.base..self.base + kept, 0);
            self.base = 0;
        }
        self.filled = Some(kept);
        kept
    }
}

/// The encoder of a wrapper: the header, the DEFLATE stream, and the trailer of the check `C`.
pub(crate) struct Encoder<C> {
    deflate: deflate::Encoder,
    check: C,
    /// The header until the output takes it, and the trailer after the DEFLATE stream.
    frame: Frame,
    /// The DEFLATE stream ended, so `frame` holds the trailer.
    ended: bool,
}

impl<C> fmt::Debug for Encoder<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("deflate", &self.deflate)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl<C: Check> Encoder<C> {
    #[expect(
        clippy::large_unopt_stack_frames,
        reason = "the caller places the encoder; `in_box` uses no stack for it"
    )]
    pub(crate) fn new(level: Level) -> Self {
        Self {
            check: C::default(),
            frame: C::header(level),
            // Build the workspace last. Otherwise the checksum call can leave the match tables on the Wasm stack.
            deflate: deflate::Encoder::new(level),
            ended: false,
        }
    }

    /// Initializes the raw encoder and wrapper fields at their final addresses.
    ///
    /// # Safety
    /// `dst` must point to aligned, writable storage for one wrapper under exclusive access.
    #[cfg(feature = "std")]
    #[expect(unsafe_code, reason = "the caller owns the complete wrapper storage")]
    pub(crate) unsafe fn write_at(dst: *mut Self, level: Level) {
        let header = C::header(level);
        let check = C::default();
        // SAFETY: Each projection addresses a separate field. The raw encoder initializes all its fields.
        unsafe {
            deflate::Encoder::write_at(&raw mut (*dst).deflate, level);
            (&raw mut (*dst).frame).write(header);
            (&raw mut (*dst).check).write(check);
            (&raw mut (*dst).ended).write(false);
        }
    }

    pub(crate) fn reset(&mut self, level: Level) {
        self.deflate.reset(level);
        self.check = C::default();
        self.frame = C::header(level);
        self.ended = false;
    }

    pub(crate) fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        let mut written = self.frame.put(output);
        if !self.frame.is_done() {
            return Progress {
                read: 0,
                written,
                status: Status::Output,
            };
        }
        let mut read = 0;
        if !self.ended {
            let progress = self.deflate.encode(input, &mut output[written..], flush);
            self.check.update(&input[..progress.read]);
            read = progress.read;
            written += progress.written;
            if progress.status != Status::Done {
                return Progress {
                    read,
                    written,
                    status: progress.status,
                };
            }
            self.ended = true;
            self.frame = self.check.trailer();
            written += self.frame.put(&mut output[written..]);
        }
        let status = if self.frame.is_done() {
            Status::Done
        } else {
            Status::Output
        };
        Progress { read, written, status }
    }
}
