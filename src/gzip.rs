//! gzip ([RFC 1952](https://www.rfc-editor.org/rfc/rfc1952.html)) encoding and decoding into caller-owned
//! buffers.
//!
//! A gzip stream is a series of members. Each member holds a header, a raw DEFLATE stream, and a trailer with
//! the CRC-32 and the length of its data. The [`Encoder`] writes one member, and the [`Decoder`] reads each
//! member up to the limit of the caller. The CRC-32 comes from rscrypto. Each call returns the
//! [`Progress`] of [`deflate`].

use core::{fmt, num::NonZero};

use rscrypto::checksum::{Checksum, Crc32};

use crate::{
    deflate::{self, Flush, Level},
    stream::{Progress, Status},
    wrapper::{self, Body, Check, Frame},
};

/// ID1 and ID2, the first bytes of each member.
const ID: [u8; 2] = [0x1f, 0x8b];
/// CM 8, DEFLATE, the only compression method of RFC 1952.
const DEFLATE: u8 = 8;
const FHCRC: u8 = 1 << 1;
const FEXTRA: u8 = 1 << 2;
const FNAME: u8 = 1 << 3;
const FCOMMENT: u8 = 1 << 4;
/// The bits of FLG that RFC 1952 reserves.
const RESERVED: u8 = 0b1110_0000;
/// The fixed bytes of a member header: ID1, ID2, CM, FLG, MTIME, XFL, and OS.
const FIXED: usize = 10;
/// OS 255, unknown: the header of the encoder tells nothing about the host.
const OS_UNKNOWN: u8 = 255;

/// The CRC-32 and the length modulo 2³² of the data of a member.
#[derive(Clone, Copy, Default)]
struct Sum {
    crc: Crc32,
    len: u64,
}

impl Check for Sum {
    fn header(level: Level) -> Frame {
        // XFL as zlib and libdeflate write it: 4 for the fastest level, 2 for the smallest output.
        let xfl = match level {
            Level::L1 => 4,
            Level::L6 => 0,
            Level::L9 => 2,
        };
        Frame::new([ID[0], ID[1], DEFLATE, 0, 0, 0, 0, 0, xfl, OS_UNKNOWN])
    }

    fn update(&mut self, data: &[u8]) {
        self.crc.update(data);
        self.len = self.len.wrapping_add(data.len() as u64);
    }

    fn trailer(&self) -> Frame {
        let [c0, c1, c2, c3] = self.crc.finalize().to_le_bytes();
        let [l0, l1, l2, l3, ..] = self.len.to_le_bytes();
        Frame::new([c0, c1, c2, c3, l0, l1, l2, l3])
    }
}

/// A gzip encoder for one member at a time, about 650 KiB: a [`deflate::Encoder`], the header, and the trailer.
///
/// The header has 10 bytes: no optional field, MTIME 0, and OS 255. XFL is 4 at [`Level::L1`] and 2 at
/// [`Level::L9`], as zlib and libdeflate write it. So the member depends only on the input, the level, and the
/// flush points, as the stream of [`deflate::Encoder`] does.
///
/// Call [`encode`](Self::encode) until it gives [`Status::Done`]. One call with the whole input,
/// [`Flush::Finish`], and an output of [`bound`](Self::bound) bytes encodes the member at once. A session gives
/// the input in pieces and can give a short output, also one of 1 byte.
#[derive(Debug)]
pub struct Encoder(wrapper::Encoder<Sum>);

impl Encoder {
    /// An encoder at the start of a member at `level`.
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

    /// The most bytes that a member of `len` input bytes takes, when no call gives [`Flush::Sync`]: the bound of
    /// [`deflate::Encoder`], the header, and the trailer.
    #[must_use]
    pub const fn bound(len: usize) -> usize {
        deflate::Encoder::bound(len).saturating_add(FIXED + 8)
    }

    /// Returns to the start of a member at `level`.
    pub fn reset(&mut self, level: Level) {
        self.0.reset(level);
    }

    /// Encodes `input` into `output`. `flush` tells what the input ends with, as for
    /// [`deflate::Encoder::encode`].
    ///
    /// [`Status::Done`] means that the output so far holds the whole member, with its trailer. A call that gives
    /// [`Status::Output`] filled the output: call again with more output, the unread input, and the same flush.
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        self.0.encode(input, output, flush)
    }
}

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A member header breaks RFC 1952: CM is not 8, FLG sets a reserved bit, or ID1 or ID2 of the first member
    /// is wrong. After a member, a wrong ID1 or ID2 gives [`TrailingData`](Self::TrailingData).
    Header,
    /// The DEFLATE stream of a member breaks RFC 1951, for this cause.
    Deflate(deflate::ErrorKind),
    /// The CRC-32 in the trailer of a member, or the header CRC of FHCRC, is not that of the bytes.
    Checksum,
    /// ISIZE in the trailer of a member is not the length of its data modulo 2³².
    Length,
    /// The bytes after a member do not start another member, as zero padding does. The offset is the first of
    /// them.
    TrailingData,
    /// Another member starts after the limit of [`Decoder::new`]. The offset is its first byte.
    Members,
    /// The buffer of [`Decoder::decode_at`] does not continue the stream: `at` is not where the last call left
    /// it, or the stream started with [`Decoder::decode`]. The call changes nothing, so a call with the right
    /// buffer continues. The offset is the next byte to read.
    Buffer,
}

/// A refusal: its cause and the offset in the gzip stream of the byte that holds it. After a refusal, each call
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

    /// The offset of the byte with the cause, from the start of the gzip stream. For a refusal of a DEFLATE
    /// stream, the byte that holds the first bit of the unit with the cause. For a check, the first byte of its
    /// field.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.kind {
            ErrorKind::Header => "a member header that breaks RFC 1952",
            ErrorKind::Deflate(_) => "a DEFLATE stream that breaks RFC 1951",
            ErrorKind::Checksum => "a CRC that does not match",
            ErrorKind::Length => "an ISIZE that does not match",
            ErrorKind::TrailingData => "bytes after a member that do not start a member",
            ErrorKind::Members => "a member after the limit",
            ErrorKind::Buffer => "a buffer that does not continue it",
        };
        write!(f, "gzip stream has {cause} at byte {}", self.offset)
    }
}

impl core::error::Error for Error {}

/// The part of a member that the next byte is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The fixed bytes of the header, with the count read.
    Fixed(usize),
    /// XLEN, with the count read.
    ExtraLength(usize),
    /// The bytes of the extra field that remain.
    Extra(usize),
    Name,
    Comment,
    /// The header CRC, with the count read.
    HeaderCrc(usize),
    Body,
    Trailer,
}

/// A gzip decoder for one stream at a time, about 44 KiB: a [`deflate::Decoder`] and the state of a member.
///
/// Call [`decode`](Self::decode) with each piece of the stream. A call reads on through each member that ends in
/// its input, up to the limit of members. The pieces can split the stream anywhere, also into single bytes, and
/// each split gives the same bytes. A caller that keeps the output in one buffer can call
/// [`decode_at`](Self::decode_at) instead.
///
/// The output of a member is not verified until its trailer passes. The stream is complete only if the last call
/// gives [`Status::Done`].
pub struct Decoder {
    body: Body,
    sum: Sum,
    /// The CRC-32 of the header so far, while FHCRC is set.
    header: Crc32,
    part: Part,
    /// The bytes of the fixed header, of XLEN, or of the header CRC.
    field: [u8; FIXED],
    /// FLG, without the bits of the optional parts that the header passed.
    flags: u8,
    /// The trailer that the member must end with.
    trailer: Frame,
    /// The members that ended.
    members: u32,
    /// The limit of members, or `None` to stop at the end of the first.
    members_max: Option<NonZero<u32>>,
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
            .field("members", &self.members)
            .field("members_max", &self.members_max)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decoder at the start of a stream of at most `members_max` members.
    #[must_use]
    pub fn new(members_max: NonZero<u32>) -> Self {
        Self {
            body: Body::new(),
            sum: Sum::default(),
            header: Crc32::new(),
            part: Part::Fixed(0),
            field: [0; FIXED],
            flags: 0,
            trailer: Frame::new([]),
            members: 0,
            members_max: Some(members_max),
            offset: 0,
            from: 0,
            failed: None,
        }
    }

    /// A decoder that stops at the end of the first member and leaves the bytes after it to the caller.
    ///
    /// [`Status::Done`] then means that the member ended. [`Progress::read`] counts to its last byte, and a later
    /// call reads and writes nothing until [`reset`](Self::reset).
    #[must_use]
    pub fn one_member() -> Self {
        let mut decoder = Self::new(NonZero::<u32>::MIN);
        decoder.members_max = None;
        decoder
    }

    /// Returns to the start of a stream, with the same limit of members.
    pub const fn reset(&mut self) {
        self.body.reset();
        self.part = Part::Fixed(0);
        self.members = 0;
        self.offset = 0;
        self.from = 0;
        self.failed = None;
    }

    /// Decodes the stream from `input` into `output`.
    ///
    /// A call that gives [`Status::Input`] read all of its input. [`Status::Done`] means the same, and that the
    /// input ended at the end of a member, so the stream can end there. If more input follows, it must start
    /// another member. A call that gives [`Status::Output`] filled the output: call again with more output and
    /// the unread input.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 1952 or RFC 1951, a check fails, or a member starts after the limit. The output of
    /// the member is then not verified.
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

    /// Makes room in the full buffer of [`decode_at`](Self::decode_at): moves the last 32 KiB of the output of the
    /// member to the front, and gives the `at` of the next call. Outside the DEFLATE stream of a member, no byte
    /// of the buffer is history, and the next call starts at 0.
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
            let stopped = self.members > 0 && self.members_max.is_none();
            // The DEFLATE stream can end with no more input, from the bits that it holds.
            if (rest.is_empty() || stopped) && self.part != Part::Body {
                break if self.part == Part::Fixed(0) && self.members > 0 {
                    Status::Done
                } else {
                    Status::Input
                };
            }
            match self.part {
                Part::Body => {
                    let progress = match self.body.decode(rest, out, pos, at) {
                        Ok(progress) => progress,
                        Err(error) => {
                            return Err(self.fail(ErrorKind::Deflate(error.kind()), self.from + error.offset()));
                        }
                    };
                    self.sum.update(&out[pos..pos + progress.written]);
                    pos += progress.written;
                    rest = self.read(rest, progress.read);
                    if progress.status != Status::Done {
                        break progress.status;
                    }
                    self.trailer = self.sum.trailer();
                    self.enter(Part::Trailer);
                }
                Part::Fixed(i) => {
                    let byte = rest[0];
                    self.check_fixed(i, byte)?;
                    self.field[i] = byte;
                    rest = self.read(rest, 1);
                    if i + 1 < FIXED {
                        self.part = Part::Fixed(i + 1);
                    } else {
                        self.flags = self.field[3];
                        if self.flags & FHCRC != 0 {
                            self.header = Crc32::new();
                            self.header.update(&self.field);
                        }
                        self.next(pos);
                    }
                }
                Part::ExtraLength(i) => {
                    let byte = rest[0];
                    self.field[i] = byte;
                    self.hash(&[byte]);
                    rest = self.read(rest, 1);
                    if i == 0 {
                        self.part = Part::ExtraLength(1);
                    } else {
                        self.extra(usize::from(u16::from_le_bytes([self.field[0], byte])), pos);
                    }
                }
                Part::Extra(n) => {
                    let taken = n.min(rest.len());
                    self.hash(&rest[..taken]);
                    rest = self.read(rest, taken);
                    self.extra(n - taken, pos);
                }
                Part::Name | Part::Comment => {
                    let end = rest.iter().position(|&b| b == 0);
                    let taken = end.map_or(rest.len(), |i| i + 1);
                    self.hash(&rest[..taken]);
                    rest = self.read(rest, taken);
                    if end.is_some() {
                        self.next(pos);
                    }
                }
                Part::HeaderCrc(i) => {
                    self.field[i] = rest[0];
                    rest = self.read(rest, 1);
                    if i == 0 {
                        self.part = Part::HeaderCrc(1);
                    } else if self.field[..2] == self.header.finalize().to_le_bytes()[..2] {
                        self.next(pos);
                    } else {
                        return Err(self.fail(ErrorKind::Checksum, self.from));
                    }
                }
                Part::Trailer => match self.trailer.take(rest) {
                    Ok(taken) => {
                        rest = self.read(rest, taken);
                        if self.trailer.is_done() {
                            self.members += 1;
                            self.enter(Part::Fixed(0));
                        }
                    }
                    Err(..4) => return Err(self.fail(ErrorKind::Checksum, self.from)),
                    Err(_) => return Err(self.fail(ErrorKind::Length, self.from + 4)),
                },
            }
        };
        self.body.settle(at, pos - start);
        Ok(Progress {
            read: input.len() - rest.len(),
            written: pos - start,
            status,
        })
    }

    /// Refuses byte `i` of the fixed header if it breaks RFC 1952, or if it shows a member after the limit.
    fn check_fixed(&mut self, i: usize, byte: u8) -> Result<(), Error> {
        let later = self.members > 0;
        let (kind, offset) = match i {
            0 | 1 if byte != ID[i] && later => (ErrorKind::TrailingData, self.from),
            0 | 1 if byte != ID[i] => (ErrorKind::Header, self.offset),
            1 if self.members_max.is_some_and(|max| self.members == max.get()) => (ErrorKind::Members, self.from),
            2 if byte != DEFLATE => (ErrorKind::Header, self.offset),
            3 if byte & RESERVED != 0 => (ErrorKind::Header, self.offset),
            _ => return Ok(()),
        };
        Err(self.fail(kind, offset))
    }

    /// Enters the next optional part of the header that FLG sets, or the DEFLATE stream at `pos` in the output.
    fn next(&mut self, pos: usize) {
        let part = if self.flags & FEXTRA != 0 {
            self.flags &= !FEXTRA;
            Part::ExtraLength(0)
        } else if self.flags & FNAME != 0 {
            self.flags &= !FNAME;
            Part::Name
        } else if self.flags & FCOMMENT != 0 {
            self.flags &= !FCOMMENT;
            Part::Comment
        } else if self.flags & FHCRC != 0 {
            self.flags &= !FHCRC;
            Part::HeaderCrc(0)
        } else {
            self.body.start(pos);
            self.sum = Sum::default();
            Part::Body
        };
        self.enter(part);
    }

    /// Continues the extra field with `n` bytes left, or the header after it.
    fn extra(&mut self, n: usize, pos: usize) {
        if n == 0 {
            self.next(pos);
        } else {
            self.part = Part::Extra(n);
        }
    }

    /// Takes header bytes into the header CRC, while FHCRC is set.
    fn hash(&mut self, bytes: &[u8]) {
        if self.flags & FHCRC != 0 {
            self.header.update(bytes);
        }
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
