//! Incremental decoding of [bzip2](https://sourceware.org/bzip2/) files, with the bytes and the refusals of bzip2
//! 1.0.8.
//!
//! The caller lends the memory of one block. The output of a stream remains provisional until its checksum passes.

mod block;
mod literals;
mod places;
mod runs;
mod stage;
mod symbols;
mod text;
mod words;

use core::fmt;

use block::Block;
use rscrypto::checksum::{Checksum, Crc32Bzip2};
pub use stage::{Job, Scan, Start, Worker};

use crate::stream::{Progress, Status};

/// The bytes that each level adds to the largest block of a stream.
const LEVEL_BYTES: usize = 100_000;

/// The 48 bits before each block: the digits of pi.
const BLOCK: u64 = 0x3141_5926_5359;

/// The 48 bits at the end of a stream: the digits of the square root of pi.
const END: u64 = 0x1772_4538_5090;

/// The bytes of the output that go to the checksum at one time, so that they are still in the first cache.
const PIECE: usize = 16 << 10;

/// The memory of a stream of level 9, in `u32` words. It is enough for each stream.
pub const WORKSPACE_WORDS_MAX: usize = block::words(9 * LEVEL_BYTES);

/// Reads the first four bytes of a file. Gives the memory that its first stream needs, in `u32` words.
///
/// `None` requests more input. If a later stream has a higher level, the decoder returns [`ErrorKind::Workspace`].
///
/// # Errors
///
/// Returns [`ErrorKind::Header`] if the file does not start with a bzip2 stream.
pub fn workspace_words(prefix: &[u8]) -> Result<Option<usize>, ErrorKind> {
    let limit = block_bytes(&prefix[..prefix.len().min(4)]).ok_or(ErrorKind::Header)?;
    Ok(limit.map(block::words))
}

/// The largest block of a stream, from the first bytes of its header, at most four. `Some(None)` asks for more bytes,
/// and `None` refuses the header.
fn block_bytes(header: &[u8]) -> Option<Option<usize>> {
    match header {
        [b'B', b'Z', b'h', level @ b'1'..=b'9'] => Some(Some(usize::from(level - b'0') * LEVEL_BYTES)),
        [] | [b'B'] | [b'B', b'Z'] | [b'B', b'Z', b'h'] => Some(None),
        _ => None,
    }
}

/// The input and expanded output that one file, or one stream, may consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum compressed bytes, including the framing.
    pub input_bytes: u64,
    /// Maximum bytes after decompression.
    pub output_bytes: u64,
}

/// The reason the decoder stopped. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The file does not start with `BZh` and a level from 1 to 9.
    Header,
    /// The level of the stream needs more memory than the caller supplied.
    Workspace {
        /// Minimum length of the workspace, in `u32` words. [`WORKSPACE_WORDS_MAX`] is always enough.
        required_words: usize,
    },
    /// The next 48 bits start no block and do not end the stream.
    Magic,
    /// The block uses no byte value, or it does not have two to six code tables.
    Tables,
    /// The block has no selector, or a selector names no table.
    Selector,
    /// The length of a code is not from 1 to 20.
    CodeLength,
    /// The next bits are no code of the table, or the selectors end before the block.
    Code,
    /// The block has more bytes than the level of its stream permits.
    BlockSize,
    /// The block is empty, or its text starts at no row of it.
    Start,
    /// The block ends after four equal bytes, without the count of the bytes that follow them.
    Run,
    /// The CRC-32 of a block failed.
    BlockCheck,
    /// The CRC-32 of a stream failed. It covers the CRC-32 of each block, in order.
    StreamCheck,
    /// The bytes after a stream are not another stream. The offset is the end of the stream.
    /// [`Decoder::one_stream`] leaves such bytes to the caller.
    TrailingData,
    /// The next field exceeds the input limit.
    InputLimit,
    /// The next byte exceeds the expanded output limit.
    OutputLimit,
    /// The call exhausted its work allowance.
    Work,
    /// The caller ended the input before the stream ended.
    Truncated,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::Header => "invalid header",
            Self::Workspace { required_words } => return write!(f, "workspace requires {required_words} words"),
            Self::Magic => "no block and no end of the stream",
            Self::Tables => "invalid byte map or count of code tables",
            Self::Selector => "invalid table selector",
            Self::CodeLength => "invalid code length",
            Self::Code => "invalid code",
            Self::BlockSize => "block exceeds the size of its level",
            Self::Start => "invalid start of the block text",
            Self::Run => "incomplete run at the end of a block",
            Self::BlockCheck => "block check mismatch",
            Self::StreamCheck => "stream check mismatch",
            Self::TrailingData => "bytes after a stream that do not start a stream",
            Self::InputLimit => "input exceeds the limit",
            Self::OutputLimit => "output exceeds the limit",
            Self::Work => "work exceeds the admitted limit",
            Self::Truncated => "incomplete input",
        })
    }
}

impl core::error::Error for ErrorKind {}

/// A terminal refusal and the progress in the call that returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// Why the decoder stopped.
    pub kind: ErrorKind,
    /// Compressed offset of the stream header, the block, or the end of the stream at which the decoder stopped. A
    /// block can start inside this byte.
    pub offset: u64,
    /// Bytes consumed from this call's input.
    pub read: usize,
    /// Provisional bytes written to this call's output.
    pub written: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at bzip2 byte {}", self.kind, self.offset)
    }
}

impl core::error::Error for Error {}

/// Why a step does not go on.
enum Stop {
    /// The input ended inside a field. Each byte of it is read.
    Input,
    Refused(ErrorKind),
}

impl From<ErrorKind> for Stop {
    fn from(kind: ErrorKind) -> Self {
        Self::Refused(kind)
    }
}

/// The input of one call, and the bits that the decoder took from it and did not use.
struct Reader<'i> {
    input: &'i [u8],
    read: usize,
    /// The next bits, from the top. The bits after them can be there too. If the input ends before them, they are zero.
    bits: u64,
    /// The count of the next bits.
    have: u32,
}

impl Reader<'_> {
    /// Takes bytes until the next `need` bits are there, at most 57.
    fn fill(&mut self, need: u32) -> Result<(), Stop> {
        while self.have < need {
            let &byte = self.input.get(self.read).ok_or(Stop::Input)?;
            self.bits |= u64::from(byte) << (56 - self.have);
            self.have += 8;
            self.read += 1;
        }
        Ok(())
    }

    fn skip(&mut self, count: u32) {
        self.bits <<= count;
        self.have -= count;
    }

    /// Takes bytes until at least 56 bits are there, or the input ends.
    fn refill(&mut self) {
        if let Some(word) = self.input[self.read..].first_chunk() {
            self.bits |= u64::from_be_bytes(*word) >> self.have;
            self.read += (63 - self.have) as usize / 8;
            self.have |= 56;
        } else {
            while self.have < 56 && self.fill(self.have + 1).is_ok() {}
        }
    }

    /// Gives back the whole bytes of the next bits, after a field. This call took them: a call that stops keeps fewer bits
    /// than its next field has.
    fn give_back(&mut self) {
        let bytes = self.have / 8;
        self.read -= bytes as usize;
        self.have -= 8 * bytes;
        self.bits &= !(u64::MAX >> self.have);
    }

    /// Reads a number of `count` bits, from 1 to 32.
    fn take(&mut self, count: u32) -> Result<u32, Stop> {
        self.fill(count)?;
        let value = (self.bits >> 32) as u32 >> (32 - count);
        self.skip(count);
        Ok(value)
    }

    /// Reads the 48 bits before a block, or at the end of a stream.
    fn magic(&mut self) -> Result<u64, Stop> {
        self.fill(48)?;
        let magic = self.bits >> 16;
        self.skip(48);
        Ok(magic)
    }
}

/// What the input of a decoder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Each stream of a file.
    File,
    /// One stream.
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The header of a stream.
    Stream,
    /// The start of a block, or the end of the stream.
    Magic,
    Block,
    /// The text of the block goes to the output.
    Text,
    /// The checksum of the stream.
    End,
    /// After a stream.
    Done,
}

struct Call<'i, 'o> {
    reader: Reader<'i>,
    output: &'o mut [u8],
    start: u64,
    written: usize,
    work: usize,
}

impl Call<'_, '_> {
    /// The offset of the byte with the next bit.
    fn offset(&self) -> u64 {
        self.start + self.reader.read as u64 - u64::from(self.reader.have.div_ceil(8))
    }
}

/// A decoder of a bzip2 file: each stream in turn. [`Self::one_stream`] decodes one stream inside another format.
///
/// The caller supplies the memory of one block, as `u32` words. Its contents do not matter. [`workspace_words`] gives
/// its size.
pub struct Decoder<W> {
    workspace: W,
    limits: Limits,
    mode: Mode,
    step: Step,
    /// The offset of the stream header, the block, or the end of the stream.
    field_offset: u64,
    read: u64,
    expanded: u64,
    failed: Option<(ErrorKind, u64)>,
    bits: u64,
    have: u32,
    block: Block,
    check: Crc32Bzip2,
    /// The checksum of the blocks so far.
    stream_check: u32,
}

impl<W> fmt::Debug for Decoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("step", &self.step)
            .field("read", &self.read)
            .field("expanded", &self.expanded)
            .finish_non_exhaustive()
    }
}

impl<W: AsMut<[u32]>> Decoder<W> {
    /// Starts a file with the supplied workspace and byte limits.
    #[must_use]
    pub fn new(workspace: W, limits: Limits) -> Self {
        Self {
            workspace,
            limits,
            mode: Mode::File,
            step: Step::Stream,
            field_offset: 0,
            read: 0,
            expanded: 0,
            failed: None,
            bits: 0,
            have: 0,
            block: Block::new(),
            check: Crc32Bzip2::new(),
            stream_check: 0,
        }
    }

    /// Stops at the end of the first stream, for a stream inside another format.
    ///
    /// [`Status::Done`] then leaves the bytes after the stream to the caller. [`Self::reset`] retains the choice.
    #[must_use]
    pub fn one_stream(mut self) -> Self {
        self.mode = Mode::Stream;
        self
    }

    /// Starts another file or stream with the same workspace, limits, and choice.
    pub fn reset(&mut self) {
        self.step = Step::Stream;
        self.field_offset = 0;
        self.read = 0;
        self.expanded = 0;
        self.failed = None;
        self.bits = 0;
        self.have = 0;
    }

    /// Decodes the input into the output, up to the end of the file.
    ///
    /// Give more input after [`Status::Input`]. After [`Status::Output`], give more output and the unread input.
    /// [`Status::Done`] means that a file can end here. If it goes on, give the rest: another stream.
    /// The call charges one work unit per byte of a block before its runs expand, and per expanded byte.
    ///
    /// # Errors
    ///
    /// A malformed stream or an exhausted limit returns a terminal [`Error`]. Discard the output of the failed stream.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8], work: usize) -> Result<Progress, Error> {
        if let Some((kind, offset)) = self.failed {
            return Err(Error {
                kind,
                offset,
                read: 0,
                written: 0,
            });
        }
        let limit = self.limits.input_bytes;
        let left = usize::try_from(limit - self.read).unwrap_or(usize::MAX);
        let mut call = Call {
            reader: Reader {
                input: &input[..input.len().min(left)],
                read: 0,
                bits: self.bits,
                have: self.have,
            },
            output,
            start: self.read,
            written: 0,
            work,
        };
        let mut result = match self.run(&mut call) {
            Ok(status) => Ok(status),
            Err(Stop::Input) => Ok(Status::Input),
            Err(Stop::Refused(kind)) => Err(kind),
        };
        let (read, written) = (call.reader.read, call.written);
        self.bits = call.reader.bits;
        self.have = call.reader.have;
        self.read += read as u64;
        let goes_on = match result {
            Ok(Status::Input) => true,
            Ok(Status::Done) => self.mode == Mode::File && input.len() > left,
            _ => false,
        };
        if goes_on && self.read == limit {
            result = Err(ErrorKind::InputLimit);
        }
        match result {
            Ok(status) => Ok(Progress { read, written, status }),
            Err(kind) => {
                let offset = self.field_offset;
                self.failed = Some((kind, offset));
                Err(Error {
                    kind,
                    offset,
                    read,
                    written,
                })
            }
        }
    }

    /// Confirms the end of input after [`Status::Done`], or reports truncation after [`Status::Input`].
    ///
    /// # Errors
    ///
    /// An incomplete stream returns [`ErrorKind::Truncated`]. An earlier refusal retains its cause.
    pub fn finish(&mut self) -> Result<(), Error> {
        if self.step == Step::Done && self.failed.is_none() {
            return Ok(());
        }
        let (kind, offset) = *self.failed.get_or_insert((ErrorKind::Truncated, self.read));
        Err(Error {
            kind,
            offset,
            read: 0,
            written: 0,
        })
    }

    fn run(&mut self, c: &mut Call<'_, '_>) -> Result<Status, Stop> {
        loop {
            match self.step {
                Step::Stream => {
                    let whole = c.reader.fill(32);
                    let header = &c.reader.bits.to_be_bytes()[..c.reader.have as usize / 8];
                    let limit = block_bytes(header).ok_or(if self.field_offset == 0 {
                        ErrorKind::Header
                    } else {
                        ErrorKind::TrailingData
                    })?;
                    whole?;
                    let limit = limit.ok_or(ErrorKind::Header)?;
                    let required_words = block::words(limit);
                    if self.workspace.as_mut().len() < required_words {
                        return Err(ErrorKind::Workspace { required_words }.into());
                    }
                    c.reader.skip(32);
                    self.block.limit = limit;
                    self.stream_check = 0;
                    self.field(Step::Magic, c);
                }
                Step::Magic => match c.reader.magic()? {
                    BLOCK => {
                        self.block.begin();
                        self.step = Step::Block;
                    }
                    END => self.step = Step::End,
                    _ => return Err(ErrorKind::Magic.into()),
                },
                Step::Block => {
                    let workspace = self.workspace.as_mut();
                    self.block.read(&mut c.reader, workspace)?;
                    c.reader.give_back();
                    c.work = c.work.checked_sub(self.block.len()).ok_or(ErrorKind::Work)?;
                    self.block.invert(workspace);
                    self.check.reset();
                    self.step = Step::Text;
                }
                Step::Text => {
                    if !self.text(c)? {
                        return Ok(Status::Output);
                    }
                    let check = self.check.finalize();
                    if check != self.block.check {
                        return Err(ErrorKind::BlockCheck.into());
                    }
                    self.stream_check = self.stream_check.rotate_left(1) ^ check;
                    self.field(Step::Magic, c);
                }
                Step::End => {
                    if c.reader.take(32)? != self.stream_check {
                        return Err(ErrorKind::StreamCheck.into());
                    }
                    // The stream ends with its last byte.
                    c.reader.skip(c.reader.have);
                    self.field(Step::Done, c);
                }
                Step::Done => {
                    if self.mode == Mode::Stream || c.reader.read == c.reader.input.len() {
                        return Ok(Status::Done);
                    }
                    self.step = Step::Stream;
                }
            }
        }
    }

    /// Starts a field at the next bit.
    fn field(&mut self, step: Step, c: &Call<'_, '_>) {
        self.step = step;
        self.field_offset = c.offset();
    }

    /// Writes the text of the block. Gives `false` when the output is full before the end of the text.
    fn text(&mut self, c: &mut Call<'_, '_>) -> Result<bool, ErrorKind> {
        loop {
            let left = usize::try_from(self.limits.output_bytes - self.expanded).unwrap_or(usize::MAX);
            let room = (c.output.len() - c.written).min(left).min(c.work);
            let piece = &mut c.output[c.written..][..room.min(PIECE)];
            let (count, ended) = self.block.write(self.workspace.as_mut(), piece)?;
            self.check.update(&piece[..count]);
            c.written += count;
            c.work -= count;
            self.expanded += count as u64;
            if ended {
                return Ok(true);
            }
            if room == 0 {
                return match () {
                    () if left == 0 => Err(ErrorKind::OutputLimit),
                    () if c.written == c.output.len() => Ok(false),
                    () => Err(ErrorKind::Work),
                };
            }
        }
    }
}
