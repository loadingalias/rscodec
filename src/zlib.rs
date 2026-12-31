//! zlib ([RFC 1950](https://www.rfc-editor.org/rfc/rfc1950.html)) encoding and decoding into caller-owned
//! buffers. HTTP `deflate` is this format.
//!
//! A zlib stream holds a 2-byte header, a raw DEFLATE stream, and the Adler-32 of its data. The decoder refuses
//! a preset dictionary (FDICT) and each byte after the trailer. The Adler-32 comes from rscrypto. Each call
//! returns the [`Progress`] of [`deflate`].

use core::fmt;

use rscrypto::checksum::{Adler32, Checksum};

use crate::{
    deflate::{self, Flush, Level},
    stream::{Progress, Status},
    wrapper::{self, Body, Check, Frame},
};

/// CM 8, DEFLATE, the only compression method of RFC 1950.
const DEFLATE: u8 = 8;
/// CINFO 7, a window of 32 KiB, the largest of RFC 1950.
const CINFO_MAX: u8 = 7;
/// The flag of a preset dictionary.
const FDICT: u8 = 1 << 5;

impl Check for Adler32 {
    fn header(level: Level) -> Frame {
        // CINFO 7, and FLEVEL as zlib and libdeflate write it: 0, 2, and 3. FCHECK makes the pair a multiple of 31.
        let flg = match level {
            Level::L1 => 0x01,
            Level::L6 => 0x9c,
            Level::L9 => 0xda,
        };
        Frame::new([CINFO_MAX << 4 | DEFLATE, flg])
    }

    fn update(&mut self, data: &[u8]) {
        Checksum::update(self, data);
    }

    fn trailer(&self) -> Frame {
        Frame::new(self.finalize().to_be_bytes())
    }
}

/// A zlib encoder for one stream at a time, about 650 KiB: a [`deflate::Encoder`], the header, and the trailer.
///
/// The header never sets FDICT. Its FLEVEL is 0 at [`Level::L1`], 2 at [`Level::L6`], and 3 at [`Level::L9`],
/// as zlib and libdeflate write it. So the stream depends only on the input, the level, and the flush points,
/// as the stream of [`deflate::Encoder`] does.
///
/// Call [`encode`](Self::encode) until it gives [`Status::Done`]. One call with the whole input,
/// [`Flush::Finish`], and an output of [`bound`](Self::bound) bytes encodes the stream at once. A session gives
/// the input in pieces and can give a short output, also one of 1 byte.
#[derive(Debug)]
pub struct Encoder(wrapper::Encoder<Adler32>);

impl Encoder {
    /// An encoder at the start of a stream at `level`.
    #[must_use]
    #[expect(
        clippy::large_unopt_stack_frames,
        reason = "the caller places the encoder; `in_box` uses no stack for it"
    )]
    pub fn new(level: Level) -> Self {
        Self(wrapper::Encoder::new(level))
    }

    /// Initializes the caller's box at `level`. The match tables and buffers stay off the thread stack.
    #[cfg(feature = "std")]
    #[must_use]
    #[expect(unsafe_code, reason = "the wrapper initializes the only field of the boxed encoder")]
    pub fn in_box(mut storage: std::boxed::Box<core::mem::MaybeUninit<Self>>, level: Level) -> std::boxed::Box<Self> {
        // SAFETY: The box owns the whole encoder. Its single field occupies its final address.
        unsafe {
            wrapper::Encoder::write_at(&raw mut (*storage.as_mut_ptr()).0, level);
            storage.assume_init()
        }
    }

    /// The most bytes that a stream of `len` input bytes takes, when no call gives [`Flush::Sync`]: the bound of
    /// [`deflate::Encoder`], the header, and the trailer.
    #[must_use]
    pub const fn bound(len: usize) -> usize {
        deflate::Encoder::bound(len).saturating_add(2 + 4)
    }

    /// Returns to the start of a stream at `level`.
    pub fn reset(&mut self, level: Level) {
        self.0.reset(level);
    }

    /// Encodes `input` into `output`. `flush` tells what the input ends with, as for
    /// [`deflate::Encoder::encode`].
    ///
    /// [`Status::Done`] means that the output so far holds the whole stream, with its trailer. A call that gives
    /// [`Status::Output`] filled the output: call again with more output, the unread input, and the same flush.
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        self.0.encode(input, output, flush)
    }
}

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The header breaks RFC 1950: CM is not 8, CINFO is above 7, or FCHECK does not make the header a multiple
    /// of 31. A raw DEFLATE stream gives this kind.
    Header,
    /// The header sets FDICT. HTTP defines no preset dictionary, and the decoder takes none.
    Dictionary,
    /// The DEFLATE stream breaks RFC 1951, for this cause.
    Deflate(deflate::ErrorKind),
    /// The Adler-32 in the trailer is not that of the data.
    Checksum,
    /// A byte follows the trailer.
    TrailingData,
    /// The buffer of [`Decoder::decode_at`] does not continue the stream: `at` is not where the last call left
    /// it, or the stream started with [`Decoder::decode`]. The call changes nothing, so a call with the right
    /// buffer continues. The offset is the next byte to read.
    Buffer,
}

/// A refusal: its cause and the offset in the zlib stream of the byte that holds it. After a refusal, each call
/// gives it again until [`Decoder::reset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Error {
    kind: ErrorKind,
    offset: u64,
}

impl Error {
    /// The cause.
    #[must_use]
    pub const fn kind(self) -> ErrorKind {
        self.kind
    }

    /// The offset of the byte with the cause, from the start of the zlib stream. For a refusal of the DEFLATE
    /// stream, the byte that holds the first bit of the unit with the cause. For the Adler-32, the first byte of
    /// the trailer.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.kind {
            ErrorKind::Header => "a header that breaks RFC 1950",
            ErrorKind::Dictionary => "a preset dictionary",
            ErrorKind::Deflate(_) => "a DEFLATE stream that breaks RFC 1951",
            ErrorKind::Checksum => "an Adler-32 that does not match",
            ErrorKind::TrailingData => "a byte after the trailer",
            ErrorKind::Buffer => "a buffer that does not continue it",
        };
        write!(f, "zlib stream has {cause} at byte {}", self.offset)
    }
}

impl core::error::Error for Error {}

/// The part of the stream that the next byte is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Cmf,
    Flg,
    Body,
    Trailer,
    /// The trailer passed.
    End,
}

/// A zlib decoder for one stream at a time, about 44 KiB: a [`deflate::Decoder`], the header, and the trailer.
///
/// Call [`decode`](Self::decode) with each piece of the stream. The pieces can split the stream anywhere, also
/// into single bytes, and each split gives the same bytes. A caller that keeps the output in one buffer can call
/// [`decode_at`](Self::decode_at) instead.
///
/// The output is not verified until the trailer passes. The stream is complete only if the last call gives
/// [`Status::Done`].
pub struct Decoder {
    body: Body,
    sum: Adler32,
    part: Part,
    cmf: u8,
    /// The trailer that the stream must end with.
    trailer: Frame,
    /// The bytes read since the start of the stream.
    offset: u64,
    /// The offset of the start of the part.
    from: u64,
    failed: Option<Error>,
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("read", &self.offset)
            .field("part", &self.part)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// A decoder at the start of a stream.
    #[must_use]
    pub fn new() -> Self {
        Self {
            body: Body::new(),
            sum: Adler32::new(),
            part: Part::Cmf,
            cmf: 0,
            trailer: Frame::new([]),
            offset: 0,
            from: 0,
            failed: None,
        }
    }

    /// Returns to the start of a stream.
    pub const fn reset(&mut self) {
        self.body.reset();
        self.part = Part::Cmf;
        self.offset = 0;
        self.from = 0;
        self.failed = None;
    }

    /// Decodes the stream from `input` into `output`.
    ///
    /// A call that gives [`Status::Input`] read all of its input. [`Status::Done`] means the same, and that the
    /// input ended at the end of the trailer. A call that gives [`Status::Output`] filled the output: call again
    /// with more output and the unread input.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 1950 or RFC 1951, sets FDICT, has a wrong Adler-32, or has a byte after its
    /// trailer. The output of the stream is then not verified.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        self.admit(None, output.len())?;
        self.run(input, output, None)
    }

    /// Decodes the stream from `input` into `buf` from `at`, and reads each match from `buf`, as
    /// [`deflate::Decoder::decode_at`] does.
    ///
    /// The first call of a stream gives `at = 0`. Each later call gives the `at` of the last call plus the bytes
    /// that it wrote. The output of a call is `buf[at..at + written]`. [`Status::Output`] means a full buffer:
    /// call [`slide`](Self::slide), then call again.
    ///
    /// # Errors
    ///
    /// The refusals of [`decode`](Self::decode). Or `at` and `buf` do not continue the stream, which
    /// [`ErrorKind::Buffer`] gives without a change.
    pub fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize) -> Result<Progress, Error> {
        self.admit(Some(at), buf.len())?;
        self.run(input, buf, Some(at))
    }

    /// Makes room in the full buffer of [`decode_at`](Self::decode_at): moves the last 32 KiB of the output to the
    /// front, and gives the `at` of the next call. While the output is at most 32 KiB, it moves nothing.
    pub fn slide(&mut self, buf: &mut [u8]) -> usize {
        self.body.slide(buf, self.part == Part::Body)
    }

    fn admit(&self, at: Option<usize>, len: usize) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.body.admits(at, len, self.offset == 0) {
            Ok(())
        } else {
            Err(Error {
                kind: ErrorKind::Buffer,
                offset: self.offset,
            })
        }
    }

    fn run(&mut self, input: &[u8], out: &mut [u8], at: Option<usize>) -> Result<Progress, Error> {
        let start = at.unwrap_or(0);
        let (mut rest, mut pos) = (input, start);
        let status = loop {
            // The DEFLATE stream can end with no more input, from the bits that it holds.
            if rest.is_empty() && self.part != Part::Body {
                break if self.part == Part::End {
                    Status::Done
                } else {
                    Status::Input
                };
            }
            match self.part {
                Part::Cmf => {
                    let cmf = rest[0];
                    if cmf & 0x0f != DEFLATE || cmf >> 4 > CINFO_MAX {
                        return Err(self.fail(ErrorKind::Header, self.offset));
                    }
                    self.cmf = cmf;
                    rest = self.read(rest, 1);
                    self.part = Part::Flg;
                }
                Part::Flg => {
                    let flg = rest[0];
                    if (u16::from(self.cmf) << 8 | u16::from(flg)) % 31 != 0 {
                        return Err(self.fail(ErrorKind::Header, self.offset));
                    }
                    if flg & FDICT != 0 {
                        return Err(self.fail(ErrorKind::Dictionary, self.offset));
                    }
                    rest = self.read(rest, 1);
                    self.body.start(pos);
                    self.sum = Adler32::new();
                    self.enter(Part::Body);
                }
                Part::Body => {
                    let progress = match self.body.decode(rest, out, pos, at) {
                        Ok(progress) => progress,
                        Err(error) => {
                            return Err(self.fail(ErrorKind::Deflate(error.kind()), self.from + error.offset()));
                        }
                    };
                    Check::update(&mut self.sum, &out[pos..pos + progress.written]);
                    pos += progress.written;
                    rest = self.read(rest, progress.read);
                    if progress.status != Status::Done {
                        break progress.status;
                    }
                    self.trailer = self.sum.trailer();
                    self.enter(Part::Trailer);
                }
                Part::Trailer => match self.trailer.take(rest) {
                    Ok(taken) => {
                        rest = self.read(rest, taken);
                        if self.trailer.is_done() {
                            self.part = Part::End;
                        }
                    }
                    Err(_) => return Err(self.fail(ErrorKind::Checksum, self.from)),
                },
                Part::End => return Err(self.fail(ErrorKind::TrailingData, self.offset)),
            }
        };
        self.body.settle(at, pos - start);
        Ok(Progress {
            read: input.len() - rest.len(),
            written: pos - start,
            status,
        })
    }

    const fn enter(&mut self, part: Part) {
        self.part = part;
        self.from = self.offset;
    }

    /// Counts `n` bytes as read, and gives the input after them.
    fn read<'i>(&mut self, rest: &'i [u8], n: usize) -> &'i [u8] {
        self.offset += n as u64;
        &rest[n..]
    }

    fn fail(&mut self, kind: ErrorKind, offset: u64) -> Error {
        let error = Error { kind, offset };
        self.failed = Some(error);
        error
    }
}
