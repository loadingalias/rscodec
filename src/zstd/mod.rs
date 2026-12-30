//! Zstandard frames in caller-owned buffers. [`Decoder`] reads them, and [`Encoder`] writes them.
//! The destination of a decoder supplies match history. Treat its contents as provisional until the frame succeeds.

mod block;
mod encode;
mod entropy;
mod session;
pub use crate::stream::Flush;
#[cfg(target_has_atomic = "64")]
pub use block::stage::{Check, Frame, Job, Sequence, Worker};
pub use encode::{EncodeError, Encoder, EncoderDictionary, Level, Settings, train};
pub use session::Session;

use crate::stream::{Progress, Status};
use block::{Output, Room, Tables};
use core::fmt;
use core::hash::Hasher as _;
use rscrypto::{FastHash, Xxh64, Xxh64Hasher};

const MAGIC: u64 = 0xfd2f_b528;
const DICTIONARY_MAGIC: u32 = 0xec30_a437;
const BLOCK_MAX: usize = 128 << 10;

/// The cause of a frame refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The enclosing input ends before this frame does.
    Truncated,
    /// The magic number, header, block, or entropy code is invalid.
    Data,
    /// The declared window exceeds the caller's limit.
    Window,
    /// The caller's destination cannot hold the decoded data.
    Output,
    /// The literals section or session needs a larger caller-owned workspace.
    Workspace {
        /// The number of bytes this section requires.
        required: usize,
    },
    /// The frame requests a different dictionary.
    Dictionary {
        /// The identifier in the frame.
        expected: u32,
    },
    /// The supplied dictionary has an invalid header, table, or repeat offset.
    DictionaryFormat,
    /// The decoded size differs from the frame's content size.
    ContentSize,
    /// The content checksum differs from the low 32 bits of seed-zero XXH64.
    Checksum,
    /// Decoding the frame would exceed the caller's work limit.
    Work,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Truncated => f.write_str("incomplete frame"),
            Self::Data => f.write_str("invalid frame header or block"),
            Self::Window => f.write_str("window exceeds the admitted size"),
            Self::Output => f.write_str("output exceeds the destination limit"),
            Self::Workspace { required } => write!(f, "workspace requires {required} bytes"),
            Self::Dictionary { expected } => write!(f, "frame requires dictionary {expected}"),
            Self::DictionaryFormat => f.write_str("invalid dictionary"),
            Self::ContentSize => f.write_str("decoded length differs from the frame header"),
            Self::Checksum => f.write_str("content checksum mismatch"),
            Self::Work => f.write_str("work exceeds the admitted limit"),
        }
    }
}

impl core::error::Error for ErrorKind {}

/// A frame refusal and the byte offset of the affected header, block, or checksum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The cause of the refusal.
    pub kind: ErrorKind,
    /// The offset from the start of the frame. For missing input, this is the input length.
    pub offset: u64,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at Zstandard frame byte {}", self.kind, self.offset)
    }
}
impl core::error::Error for Error {}

/// Limits for one frame. The destination length limits decoded bytes.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum declared window in bytes. HTTP content coding permits up to 8 MiB.
    pub window_bytes_max: u64,
    /// Budget for input, output, regenerated literals, entropy table entries, and checksum bytes.
    pub work_max: u64,
}

/// The dictionary that a frame can reach. Its decoder needs the one of its encoder.
#[derive(Clone, Copy, Debug, Default)]
pub enum Dictionary<'a> {
    /// No dictionary.
    #[default]
    None,
    /// Use these bytes as match history. Raw dictionaries have at least eight bytes and no identifier.
    Raw(&'a [u8]),
    /// Read entropy tables, repeat offsets, and match history from a trained dictionary.
    Formatted(&'a [u8]),
}

/// The metadata needed to admit one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHeader {
    /// A standard frame.
    Data {
        /// Number of bytes through the last header field.
        header_bytes: usize,
        /// Maximum distance into previously decoded output.
        window_bytes: u64,
        /// The declared content size, when the encoder includes it.
        content_bytes: Option<u64>,
        /// Dictionary ID, or zero when the frame specifies none.
        dictionary_id: u32,
        /// The frame carries a four-byte checksum after its last block.
        checksum: bool,
    },
    /// A metadata frame. Its payload follows an eight-byte header.
    Skippable {
        /// Length of the payload to skip.
        payload_bytes: u32,
    },
}

impl FrameHeader {
    /// Read one header and check its window before using a dictionary or workspace.
    pub fn read(input: &[u8], window_bytes_max: u64) -> Result<Self, Error> {
        Self::parse(input, window_bytes_max)
    }

    /// The header for a decoder. Inside its caller the fields stay in registers: a header that returns through memory
    /// makes the caller wait on the stores of its fields.
    #[inline(always)]
    fn parse(input: &[u8], window_bytes_max: u64) -> Result<Self, Error> {
        /// The next `n` bytes as a little-endian value.
        #[inline(always)]
        fn next(input: &[u8], at: &mut usize, n: usize) -> Result<u64, Error> {
            let value = le(&input[*at..], n).ok_or(Error {
                kind: ErrorKind::Truncated,
                offset: input.len() as u64,
            })?;
            *at += n;
            Ok(value)
        }
        let mut at = 0;
        let mut field = |n| next(input, &mut at, n);
        match field(4)? {
            0x184d_2a50..=0x184d_2a5f => {
                return Ok(Self::Skippable {
                    payload_bytes: u32::try_from(field(4)?).unwrap_or(u32::MAX),
                });
            }
            MAGIC => {}
            _ => {
                return Err(Error {
                    kind: ErrorKind::Data,
                    offset: 0,
                });
            }
        }
        let flags = field(1)?.to_le_bytes()[0];
        if flags & 8 != 0 {
            return Err(Error {
                kind: ErrorKind::Data,
                offset: 4,
            });
        }
        let single = flags & 32 != 0;
        let window = if single {
            0
        } else {
            let descriptor = field(1)?;
            let base = 1u64 << (10 + (descriptor >> 3));
            let size = base + (base >> 3) * (descriptor & 7);
            if size > window_bytes_max {
                return Err(Error {
                    kind: ErrorKind::Window,
                    offset: 5,
                });
            }
            size
        };
        let dictionary_id = u32::try_from(field((1 << (flags & 3)) >> 1)?).unwrap_or(u32::MAX);
        let n = match flags >> 6 {
            0 => usize::from(single),
            code => 1 << code,
        };
        let content_bytes = if n == 0 {
            None
        } else {
            Some(field(n)? + if n == 2 { 256 } else { 0 })
        };
        let window_bytes = if single { content_bytes.unwrap_or(0) } else { window };
        let header_bytes = at;
        if window_bytes > window_bytes_max {
            return Err(Error {
                kind: ErrorKind::Window,
                offset: (header_bytes - n) as u64,
            });
        }
        Ok(Self::Data {
            header_bytes,
            window_bytes,
            content_bytes,
            dictionary_id,
            checksum: flags & 4 != 0,
        })
    }

    /// Scratch bytes sufficient for every literals section in this frame.
    #[must_use]
    pub fn literal_bytes_max(self) -> usize {
        match self {
            Self::Data { window_bytes, .. } => usize::try_from(window_bytes).unwrap_or(usize::MAX).min(BLOCK_MAX),
            Self::Skippable { .. } => 0,
        }
    }

    /// The sequences of the largest block of this frame: the length of the slice that a [`Job`] needs for each block.
    #[cfg(target_has_atomic = "64")]
    #[must_use]
    pub fn sequences_max(self) -> usize {
        self.literal_bytes_max() / 3
    }
}

#[derive(Clone, Copy, Debug)]
struct Block {
    kind: u8,
    size: usize,
    last: bool,
}

impl Block {
    /// A block from the three bytes of its header.
    fn read(field: u32, maximum: usize) -> Result<Self, ErrorKind> {
        let size = (field >> 3) as usize;
        let kind = (field.to_le_bytes()[0] >> 1) & 3;
        if size > maximum || kind == 3 {
            return Err(ErrorKind::Data);
        }
        Ok(Self {
            size,
            kind,
            last: field & 1 != 0,
        })
    }

    fn encoded(self) -> usize {
        if self.kind == 1 { 1 } else { self.size }
    }

    fn decode(
        self,
        body: &[u8],
        literals: &mut [u8],
        tables: &mut Tables,
        out: &mut Output<'_>,
        work: &mut Work,
    ) -> Result<(), ErrorKind> {
        match self.kind {
            0 => out.put(body, work),
            1 => out.fill(body[0], self.size, work),
            _ => tables.decode(body, literals, out, work),
        }
    }
}

#[derive(Debug)]
struct Work(u64);

impl Work {
    fn charge(&mut self, n: usize) -> Result<(), ErrorKind> {
        self.0 = self.0.checked_sub(n as u64).ok_or(ErrorKind::Work)?;
        Ok(())
    }
}

/// The CPU has BMI2 and LZCNT, which the kernels need. The macro of `std` caches its detection.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn bmi2() -> bool {
    cfg_select! {
        feature = "std" => std::arch::is_x86_feature_detected!("bmi2") && std::arch::is_x86_feature_detected!("lzcnt"),
        _ => cfg!(all(target_feature = "bmi2", target_feature = "lzcnt")),
    }
}

fn padded<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut word = [0; N];
    word[..bytes.len()].copy_from_slice(bytes);
    word
}

/// The first `n` bytes of `bytes` as a little-endian value, for `n` up to 8, or `None` when fewer bytes are there.
/// With eight bytes there, one load and a mask give the value. A copy of a variable length into a word makes the
/// load of that word wait on the copy.
fn le(bytes: &[u8], n: usize) -> Option<u64> {
    let n = n.min(8);
    match bytes.first_chunk::<8>() {
        Some(word) => {
            let mask = u64::MAX
                .checked_shr(64 - 8 * u32::try_from(n).unwrap_or(8))
                .unwrap_or(0);
            Some(u64::from_le_bytes(*word) & mask)
        }
        None => Some(u64::from_le_bytes(padded(bytes.get(..n)?))),
    }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], ErrorKind> {
    let (bytes, rest) = input.split_at_checked(n).ok_or(ErrorKind::Data)?;
    *input = rest;
    Ok(bytes)
}

fn byte(input: &mut &[u8]) -> Result<u8, ErrorKind> {
    Ok(take(input, 1)?[0])
}

/// Reusable entropy tables for an archive decoder. It allocates nothing.
#[derive(Debug)]
pub struct Decoder {
    tables: Tables,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The ID of a formatted dictionary, and the bytes after it.
fn dictionary_id(bytes: &[u8]) -> Result<(u32, &[u8]), ErrorKind> {
    let (header, tables) = bytes.split_first_chunk::<8>().ok_or(ErrorKind::DictionaryFormat)?;
    let id = u32::from_le_bytes(padded(&header[4..]));
    if header[..4] != DICTIONARY_MAGIC.to_le_bytes() || id == 0 {
        return Err(ErrorKind::DictionaryFormat);
    }
    Ok((id, tables))
}

impl Decoder {
    /// Make empty tables. Each frame starts new entropy and offset histories.
    #[must_use]
    pub const fn new() -> Self {
        Self { tables: Tables::EMPTY }
    }

    /// Decode one complete frame. The `read` count leaves following frames or container fields unread.
    /// Supply up to [`FrameHeader::literal_bytes_max`] scratch bytes. A raw block uses none.
    /// After an error, discard partial output. The decoder can immediately start another frame.
    /// Bytes of `output` after the written count are unspecified: fixed-width copies can change them.
    pub fn decode(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        literals: &mut [u8],
        dictionary: Dictionary<'_>,
        limits: Limits,
    ) -> Result<Progress, Error> {
        let header = FrameHeader::parse(input, limits.window_bytes_max)?;
        let mut work = Work(limits.work_max);
        let truncated = Error {
            kind: ErrorKind::Truncated,
            offset: input.len() as u64,
        };
        let (header_bytes, window_bytes, content_bytes, dictionary_id, checksum) = match header {
            FrameHeader::Data {
                header_bytes,
                window_bytes,
                content_bytes,
                dictionary_id,
                checksum,
            } => (header_bytes, window_bytes, content_bytes, dictionary_id, checksum),
            FrameHeader::Skippable { payload_bytes } => {
                let read = (payload_bytes as usize)
                    .checked_add(8)
                    .filter(|&n| n <= input.len())
                    .ok_or(truncated)?;
                work.charge(read).map_err(|kind| Error { kind, offset: 0 })?;
                return Ok(Progress {
                    read,
                    written: 0,
                    status: Status::Done,
                });
            }
        };
        let declared = content_bytes.unwrap_or(u64::MAX);
        if content_bytes.is_some_and(|n| n > output.len() as u64) {
            return Err(Error {
                kind: ErrorKind::Output,
                offset: 4,
            });
        }
        let at_header = |kind| Error { kind, offset: 4 };
        work.charge(header_bytes).map_err(at_header)?;
        self.tables.reset();
        let history = self.history(dictionary, dictionary_id, &mut work).map_err(at_header)?;
        let mut out = Output {
            limit: output.len(),
            buf: Room::new(output),
            prior: 0,
            ring: 0,
            pos: 0,
            start: 0,
            maximum: header.literal_bytes_max(),
            declared,
            window: window_bytes,
            dictionary: history,
        };
        let mut rest = &input[header_bytes..];
        // A frame of several blocks hashes each block while the cache holds it. One block takes the one-call hash.
        let mut hash: Option<Xxh64Hasher> = None;
        loop {
            let offset = (input.len() - rest.len()) as u64;
            let here = |kind| Error { kind, offset };
            let field = le(rest, 3).ok_or(truncated)?;
            rest = &rest[3..];
            let block = Block::read(u32::try_from(field).unwrap_or(u32::MAX), out.maximum).map_err(here)?;
            let body = take(&mut rest, block.encoded()).map_err(|_| truncated)?;
            work.charge(3 + body.len()).map_err(here)?;
            out.start = out.pos;
            block
                .decode(body, literals, &mut self.tables, &mut out, &mut work)
                .map_err(here)?;
            if block.last {
                break;
            }
            if checksum {
                work.charge(out.pos - out.start).map_err(here)?;
                hash.get_or_insert_with(Xxh64Hasher::new)
                    .write(out.buf.range(out.start..out.pos));
            }
        }
        let offset = (input.len() - rest.len()) as u64;
        if content_bytes.is_some_and(|n| n != out.pos as u64) {
            return Err(Error {
                kind: ErrorKind::ContentSize,
                offset,
            });
        }
        if checksum {
            let expected = take(&mut rest, 4).map_err(|_| truncated)?;
            let from = if hash.is_some() { out.start } else { 0 };
            work.charge(4 + (out.pos - from))
                .map_err(|kind| Error { kind, offset })?;
            let digest = match hash {
                Some(mut hash) => {
                    hash.write(out.buf.range(from..out.pos));
                    hash.finish()
                }
                None => Xxh64::hash_with_seed(0, out.buf.range(0..out.pos)),
            };
            if digest.to_le_bytes()[..4] != *expected {
                return Err(Error {
                    kind: ErrorKind::Checksum,
                    offset,
                });
            }
        }
        Ok(Progress {
            read: input.len() - rest.len(),
            written: out.pos,
            status: Status::Done,
        })
    }

    /// The history before the output. Inside its caller the slice stays in registers, as the fields of a header do.
    #[inline(always)]
    fn history<'a>(&mut self, dict: Dictionary<'a>, expected: u32, work: &mut Work) -> Result<&'a [u8], ErrorKind> {
        match dict {
            Dictionary::None if expected == 0 => Ok(&[]),
            Dictionary::Raw(bytes) if expected == 0 && bytes.len() >= 8 => Ok(bytes),
            Dictionary::Raw(_) if expected == 0 => Err(ErrorKind::DictionaryFormat),
            Dictionary::Formatted(bytes) => {
                let (id, tables) = dictionary_id(bytes)?;
                if expected != 0 && expected != id {
                    return Err(ErrorKind::Dictionary { expected });
                }
                self.tables.dictionary(tables, work).map_err(|kind| {
                    if kind == ErrorKind::Work {
                        kind
                    } else {
                        ErrorKind::DictionaryFormat
                    }
                })
            }
            _ => Err(ErrorKind::Dictionary { expected }),
        }
    }
}
