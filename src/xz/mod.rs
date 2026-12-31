//! Incremental decoding of [`.xz` files](https://tukaani.org/xz/xz-file-format.txt) with each filter of the format, and
//! of [`.lzma` files](https://github.com/tukaani-project/xz/blob/master/doc/lzma-file-format.txt). Encoding of `.xz` files.
//!
//! The caller lends the dictionary. The output of a [`Decoder`] remains provisional until the index and the footer pass.
//! An [`Encoder`] writes a file in one call or in pieces.

mod encode;
mod filter;
mod frame;
mod lzma;

use core::fmt;

pub use crate::stream::Flush;
pub use encode::{EncodeError, Encoder, Preset, Settings};
use filter::Chain;
pub use frame::Check;
use frame::{Block, BlockCheck, HEADER_MAX, SIZE_MAX};
use lzma::{LOOKAHEAD, Lzma, Stop};
use rscrypto::{
    Sha256,
    checksum::{Checksum, Crc32Ieee},
};

use crate::stream::{Progress, Status};

/// The number of 16-bit probability values in one literal context.
pub const LITERAL_CONTEXT_WORDS: usize = 0x300;

/// The largest number of literal contexts in an LZMA2 chunk, and in a `.lzma` file that XZ Utils can read.
pub const LITERAL_CONTEXTS_MAX: usize = 16;

/// The smallest dictionary that a `.lzma` file can use. Its header can declare less.
const DICTIONARY_MIN: u32 = 4096;

/// The input and expanded output that one file, or one stream, may consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum compressed bytes, including the framing.
    pub input_bytes: u64,
    /// Maximum bytes after decompression.
    pub output_bytes: u64,
}

/// The XZ block checks the caller admits. Every present check is verified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockChecks {
    /// Require CRC-32, CRC-64/XZ, or SHA-256.
    #[default]
    Required,
    /// Also accept check ID zero when the caller verifies the archive separately.
    AllowNone,
}

/// The reason the decoder stopped. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Invalid stream or block header, block padding, header CRC-32, or `.lzma` property.
    Header,
    /// The format has no such filter, properties, or order of filters.
    Filter,
    /// The stream requests a check outside the selected profile.
    UnsupportedCheck,
    /// The block or the `.lzma` file needs a dictionary of this many bytes. A dictionary of [`Limits::output_bytes`] is
    /// always enough.
    Dictionary(u32),
    /// The chunk or the `.lzma` file needs more 16-bit probability values than the caller supplied.
    LiteralWorkspace {
        /// Minimum length of the literal workspace, in `u16` values.
        required_words: usize,
    },
    /// Invalid LZMA2 chunk, symbol, distance, end marker, or range-coder termination.
    Data,
    /// A size disagrees with the decoded block or exceeds the XZ format limit.
    BlockSize,
    /// The check of an expanded block failed.
    BlockCheck,
    /// The index count, records, padding, or CRC-32 failed.
    Index,
    /// The footer magic, flags, index size, or CRC-32 failed.
    Footer,
    /// The bytes after a stream are not another stream, or their zero padding is not a multiple of four bytes. The
    /// offset is the end of the stream. [`Decoder::one_stream`] leaves such bytes to the caller.
    TrailingData,
    /// The next field or data byte exceeds the input limit.
    InputLimit,
    /// The next block or chunk would exceed the expanded output limit.
    OutputLimit,
    /// The call exhausted its work allowance.
    Work,
    /// The caller ended the input before the stream or the `.lzma` file ended.
    Truncated,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::Header => "invalid header",
            Self::Filter => "invalid filter chain",
            Self::UnsupportedCheck => "absent or unsupported block check",
            Self::Dictionary(bytes) => return write!(f, "dictionary requires {bytes} bytes"),
            Self::LiteralWorkspace { required_words } => {
                return write!(f, "literal workspace requires {required_words} values");
            }
            Self::Data => "invalid LZMA data",
            Self::BlockSize => "block size mismatch",
            Self::BlockCheck => "block check mismatch",
            Self::Index => "invalid index",
            Self::Footer => "invalid footer",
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
    /// Compressed offset of the field or chunk at which the decoder stopped.
    pub offset: u64,
    /// Bytes consumed from this call's input.
    pub read: usize,
    /// Provisional bytes written to this call's output.
    pub written: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at XZ byte {}", self.kind, self.offset)
    }
}

impl core::error::Error for Error {}

/// Reads at most the first 1,036 bytes to find the dictionary that the first block declares, in bytes.
///
/// `None` requests more input. A stream with no blocks requires zero bytes.
/// The smaller of this size and [`Limits::output_bytes`] is enough for the block. Each later block declares its own
/// dictionary. If it needs more than the decoder has, the decoder returns [`ErrorKind::Dictionary`].
///
/// # Errors
///
/// Returns the cause of an invalid header or filter, or of an unsupported check.
pub fn dictionary_bytes(prefix: &[u8]) -> Result<Option<u32>, ErrorKind> {
    BlockChecks::Required.dictionary_bytes(prefix)
}

impl BlockChecks {
    /// Reads the first dictionary size under this policy. See [`dictionary_bytes`] for the prefix and result.
    ///
    /// # Errors
    ///
    /// Returns the cause of an invalid header or filter, or of an unsupported check.
    pub fn dictionary_bytes(self, prefix: &[u8]) -> Result<Option<u32>, ErrorKind> {
        let Some(stream) = prefix.first_chunk::<12>() else {
            return Ok(None);
        };
        frame::stream_header(stream, self)?;
        let Some(&size) = prefix.get(12) else { return Ok(None) };
        if size == 0 {
            return Ok(Some(0));
        }
        let need = (usize::from(size) + 1) * 4;
        let Some(header) = prefix[12..].get(..need) else {
            return Ok(None);
        };
        Ok(Some(frame::block_header(header, &mut Chain::new())?.dictionary))
    }
}

/// The header of a `.lzma` file: what its decoder needs, and what the file gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LzmaHeader {
    /// The dictionary that the decoder needs, in bytes. A file with a known size needs no more than that size.
    pub dictionary_bytes: u32,
    /// The literal workspace that the decoder needs, in `u16` values. [`Decoder::new`] has room for sixteen contexts.
    pub literal_words: usize,
    /// The size of the output, or `None` if an end marker ends it.
    pub output_bytes: Option<u64>,
}

impl LzmaHeader {
    /// Reads the first 13 bytes of a `.lzma` file.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Header`] for a property byte that the format does not have. An `.xz` file starts with such a
    /// byte.
    pub fn read(bytes: &[u8; 13]) -> Result<Self, ErrorKind> {
        let [property, d0, d1, d2, d3, size @ ..] = *bytes;
        if property >= 9 * 5 * 5 {
            return Err(ErrorKind::Header);
        }
        let size = u64::from_le_bytes(size);
        let dictionary = u32::from_le_bytes([d0, d1, d2, d3]).max(DICTIONARY_MIN);
        Ok(Self {
            dictionary_bytes: usable(dictionary, size),
            literal_words: LITERAL_CONTEXT_WORDS << (property % 9 + property / 9 % 5),
            output_bytes: (size != u64::MAX).then_some(size),
        })
    }
}

/// The bytes of a dictionary that an output of `size` bytes can use.
fn usable(dictionary: u32, size: u64) -> u32 {
    u32::try_from(size).map_or(dictionary, |size| dictionary.min(size))
}

/// What the input of a decoder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Each stream of an `.xz` file, and the padding between them.
    File,
    /// One stream of an `.xz` file.
    Stream,
    /// A `.lzma` file.
    Lzma,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The header of a stream, or of a `.lzma` file.
    Stream,
    Block,
    BlockHeader(usize),
    Chunk,
    Stored,
    RangeStart,
    Symbols,
    RangeEnd,
    Filters,
    Trailer,
    Index(IndexPart),
    Footer,
    /// After a stream, with its padding, or after a `.lzma` file.
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexPart {
    Count,
    Records,
    End,
}

struct Call<'i, 'o> {
    input: &'i [u8],
    output: &'o mut [u8],
    start: u64,
    read: usize,
    written: usize,
    work: usize,
}

impl<'i> Call<'i, '_> {
    fn offset(&self) -> u64 {
        self.start + self.read as u64
    }

    fn charge(&mut self, cost: usize) -> Result<(), ErrorKind> {
        self.work = self.work.checked_sub(cost).ok_or(ErrorKind::Work)?;
        Ok(())
    }

    fn metadata(&mut self, n: usize) -> Result<&'i [u8], ErrorKind> {
        self.charge(n)?;
        let bytes = &self.input[self.read..self.read + n];
        self.read += n;
        Ok(bytes)
    }
}

/// A decoder of an `.xz` file: each stream in turn, and the padding between them.
///
/// [`Self::one_stream`] decodes one stream inside another format, and [`Self::lzma`] a `.lzma` file.
///
/// The caller supplies the dictionary. The decoder holds sixteen literal contexts by default, which are enough for each
/// `.xz` file. [`Self::with_workspace`] uses the caller's literal workspace instead.
pub struct Decoder<W, L = [u16; LITERAL_CONTEXTS_MAX * LITERAL_CONTEXT_WORDS]> {
    window: W,
    literals: L,
    limits: Limits,
    checks: BlockChecks,
    mode: Mode,
    lzma: Lzma,
    filters: Chain,
    step: Step,
    field_offset: u64,
    read: u64,
    expanded: u64,
    failed: Option<(ErrorKind, u64)>,
    header: [u8; HEADER_MAX],
    have: usize,
    method: Check,
    flags: u8,
    check: BlockCheck,
    block: Block,
    block_start: u64,
    data_start: u64,
    output_start: u64,
    packed_left: u64,
    output_left: u64,
    prefix: [u8; LOOKAHEAD],
    prefix_len: usize,
    blocks: u64,
    record_bytes: u64,
    records: Sha256,
    expected: [u8; 32],
    index_start: u64,
    index_crc: Crc32Ieee,
}

impl<W, L> fmt::Debug for Decoder<W, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("step", &self.step)
            .field("read", &self.read)
            .field("expanded", &self.expanded)
            .finish_non_exhaustive()
    }
}

impl<W: AsMut<[u8]>> Decoder<W> {
    /// Starts a file that requires block checks, with the supplied dictionary and byte limits.
    #[must_use]
    pub fn new(dictionary: W, limits: Limits) -> Self {
        Self::with_checks(dictionary, limits, BlockChecks::Required)
    }

    /// Starts a file under the selected block check policy. [`Self::reset`] retains the policy.
    #[must_use]
    pub fn with_checks(dictionary: W, limits: Limits, checks: BlockChecks) -> Self {
        Self::from_parts(
            dictionary,
            [0; LITERAL_CONTEXTS_MAX * LITERAL_CONTEXT_WORDS],
            limits,
            checks,
        )
    }
}

impl<'a, W: AsMut<[u8]>> Decoder<W, &'a mut [u16]> {
    /// Starts a file with caller-supplied literal probabilities. Their initial values do not matter.
    ///
    /// Each literal context needs [`LITERAL_CONTEXT_WORDS`] values. Stored chunks need none.
    /// A chunk that needs more returns [`ErrorKind::LiteralWorkspace`] before it writes output.
    #[must_use]
    pub fn with_workspace(dictionary: W, literals: &'a mut [u16], limits: Limits, checks: BlockChecks) -> Self {
        Self::from_parts(dictionary, literals, limits, checks)
    }
}

impl<W: AsMut<[u8]>, L: AsMut<[u16]>> Decoder<W, L> {
    fn from_parts(dictionary: W, literals: L, limits: Limits, checks: BlockChecks) -> Self {
        Self {
            window: dictionary,
            literals,
            limits,
            checks,
            mode: Mode::File,
            lzma: Lzma::new(),
            filters: Chain::new(),
            step: Step::Stream,
            field_offset: 0,
            read: 0,
            expanded: 0,
            failed: None,
            header: [0; HEADER_MAX],
            have: 0,
            method: Check::None,
            flags: 0,
            check: BlockCheck::None,
            block: Block::default(),
            block_start: 0,
            data_start: 0,
            output_start: 0,
            packed_left: 0,
            output_left: 0,
            prefix: [0; LOOKAHEAD],
            prefix_len: 0,
            blocks: 0,
            record_bytes: 0,
            records: Sha256::new(),
            expected: [0; 32],
            index_start: 0,
            index_crc: Crc32Ieee::new(),
        }
    }

    /// Stops at the end of the first stream, for a stream inside another format.
    ///
    /// [`Status::Done`] then leaves the bytes after the footer to the caller. [`Self::reset`] retains the choice.
    #[must_use]
    pub fn one_stream(mut self) -> Self {
        self.mode = Mode::Stream;
        self.reset();
        self
    }

    /// Decodes a `.lzma` file instead, the format before `.xz`. [`LzmaHeader`] gives the memory that it needs.
    ///
    /// The format has no check, so verify the output in another way. [`Status::Done`] leaves the bytes after the file
    /// to the caller. [`Self::reset`] retains the choice.
    #[must_use]
    pub fn lzma(mut self) -> Self {
        self.mode = Mode::Lzma;
        self.reset();
        self
    }

    /// Starts another file or stream with the same workspace, limits, and choices.
    pub fn reset(&mut self) {
        self.read = 0;
        self.expanded = 0;
        self.failed = None;
        self.prefix_len = 0;
        self.begin_stream(0);
    }

    fn begin_stream(&mut self, offset: u64) {
        self.blocks = 0;
        self.record_bytes = 0;
        self.records.reset();
        self.field(Step::Stream, offset);
    }

    fn field(&mut self, step: Step, offset: u64) {
        self.step = step;
        self.field_offset = offset;
        self.have = 0;
    }

    fn fill(&mut self, c: &mut Call<'_, '_>, need: usize) -> Result<bool, ErrorKind> {
        let count = (need - self.have).min(c.input.len() - c.read);
        self.header[self.have..self.have + count].copy_from_slice(c.metadata(count)?);
        self.have += count;
        Ok(self.have == need)
    }

    /// Decodes the input into the output, up to the end of the file.
    ///
    /// Give more input after [`Status::Input`]. After [`Status::Output`], give more output and the unread input.
    /// [`Status::Done`] means that an `.xz` file can end here. If it goes on, give the rest: padding or another stream.
    /// The call charges one work unit per structural byte, expanded byte, and probability initialized by a model reset.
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
        let limit = self.limits.input_bytes.min(SIZE_MAX);
        let left = usize::try_from(limit - self.read).unwrap_or(usize::MAX);
        let mut call = Call {
            input: &input[..input.len().min(left)],
            output,
            start: self.read,
            read: 0,
            written: 0,
            work,
        };
        let count = self.filters.take(call.output);
        self.give(&mut call, count);
        let mut result = self.run(&mut call);
        if result == Ok(Status::Input) && self.filters.is_ready() {
            result = Ok(Status::Output);
        }
        self.read = call.offset();
        let goes_on = match result {
            Ok(Status::Input) => true,
            Ok(Status::Done) => self.mode == Mode::File && input.len() > left,
            _ => false,
        };
        if goes_on && self.read == limit {
            result = Err(ErrorKind::InputLimit);
        }
        match result {
            Ok(status) => Ok(Progress {
                read: call.read,
                written: call.written,
                status,
            }),
            Err(kind) => {
                self.failed = Some((kind, self.field_offset));
                Err(Error {
                    kind,
                    offset: self.field_offset,
                    read: call.read,
                    written: call.written,
                })
            }
        }
    }

    /// Confirms the end of input after [`Status::Done`], or reports truncation after [`Status::Input`].
    ///
    /// # Errors
    ///
    /// An incomplete stream returns [`ErrorKind::Truncated`], and incomplete padding [`ErrorKind::TrailingData`]. An
    /// earlier refusal retains its cause.
    pub fn finish(&mut self) -> Result<(), Error> {
        let ended = self.step == Step::Done;
        if ended && self.failed.is_none() && (self.read - self.field_offset).is_multiple_of(4) {
            return Ok(());
        }
        let (kind, offset) = *self.failed.get_or_insert(if ended {
            (ErrorKind::TrailingData, self.field_offset)
        } else {
            (ErrorKind::Truncated, self.read)
        });
        Err(Error {
            kind,
            offset,
            read: 0,
            written: 0,
        })
    }

    fn run(&mut self, c: &mut Call<'_, '_>) -> Result<Status, ErrorKind> {
        loop {
            match self.step {
                Step::Stream if self.mode == Mode::Lzma => {
                    if !self.fill(c, 13)? {
                        return Ok(Status::Input);
                    }
                    self.begin_lzma(c)?;
                }
                Step::Stream => {
                    if !self.fill(c, 12)? {
                        return Ok(Status::Input);
                    }
                    self.method = frame::stream_header(&self.header[..12], self.checks)?;
                    self.flags = self.header[7];
                    self.field(Step::Block, c.offset());
                }
                Step::Block => {
                    if !self.fill(c, 1)? {
                        return Ok(Status::Input);
                    }
                    let size = self.header[0];
                    if size == 0 {
                        self.index_start = self.field_offset;
                        let mut count = [0; 9];
                        let fields = 1 + frame::write_integer(self.blocks, &mut count).len() as u64 + self.record_bytes;
                        if fields.next_multiple_of(4) + 4 > frame::INDEX_MAX {
                            return Err(ErrorKind::Index);
                        }
                        self.expected = self.records.finalize();
                        self.records.reset();
                        self.index_crc = Crc32Ieee::new();
                        self.index_crc.update(&[0]);
                        self.field(Step::Index(IndexPart::Count), c.offset());
                    } else {
                        self.step = Step::BlockHeader((usize::from(size) + 1) * 4);
                    }
                }
                Step::BlockHeader(size) => {
                    if !self.fill(c, size)? {
                        return Ok(Status::Input);
                    }
                    let block = frame::block_header(&self.header[..size], &mut self.filters)?;
                    self.admit(block, c.offset())?;
                    self.lzma.begin_block();
                    self.check = BlockCheck::new(self.method);
                    self.block_start = self.field_offset;
                    self.data_start = c.offset();
                    self.output_start = self.expanded;
                    self.field(Step::Chunk, c.offset());
                }
                Step::Chunk => {
                    if !self.chunk(c)? {
                        return Ok(Status::Input);
                    }
                }
                Step::RangeStart => {
                    if !self.fill(c, 5)? {
                        return Ok(Status::Input);
                    }
                    self.lzma.begin_range(&self.header[..5])?;
                    self.packed_left -= 5;
                    self.have = 0;
                    // Only a `.lzma` file can have no output.
                    self.step = if self.output_left == 0 {
                        Step::RangeEnd
                    } else {
                        Step::Symbols
                    };
                }
                Step::Symbols | Step::Stored => {
                    if let Some(status) = self.body(c)? {
                        return Ok(status);
                    }
                }
                Step::RangeEnd => {
                    let (is_lzma2, needs_byte) = (self.mode != Mode::Lzma, self.lzma.needs_byte());
                    if is_lzma2 && self.packed_left != u64::from(needs_byte) {
                        return Err(ErrorKind::Data);
                    }
                    if needs_byte {
                        let Some(&byte) = c.input.get(c.read) else {
                            return Ok(Status::Input);
                        };
                        c.read += 1;
                        self.lzma.take_byte(byte);
                    }
                    let is_marked = self.lzma.is_marked();
                    if self.lzma.is_finished() && (is_lzma2 || is_marked || self.block.expanded.is_some()) {
                        self.field(if is_lzma2 { Step::Chunk } else { Step::Done }, c.offset());
                    } else if is_lzma2 || is_marked {
                        return Err(ErrorKind::Data);
                    } else {
                        // Only the end marker can follow.
                        self.step = Step::Symbols;
                    }
                }
                Step::Filters => {
                    let count = self.filters.finish(&mut c.output[c.written..]);
                    self.give(c, count);
                    if !self.filters.is_drained() {
                        return Ok(Status::Output);
                    }
                    self.step = Step::Trailer;
                }
                Step::Trailer => {
                    if !self.trailer(c)? {
                        return Ok(Status::Input);
                    }
                }
                Step::Index(part) => {
                    if !self.index(c, part)? {
                        return Ok(Status::Input);
                    }
                }
                Step::Footer => {
                    if !self.fill(c, 12)? {
                        return Ok(Status::Input);
                    }
                    frame::footer(&self.header[..12], self.flags, self.field_offset - self.index_start)?;
                    self.field(Step::Done, c.offset());
                }
                Step::Done if self.mode != Mode::File => return Ok(Status::Done),
                Step::Done => {
                    let rest = &c.input[c.read..];
                    let zeros = rest.iter().position(|&byte| byte != 0).unwrap_or(rest.len());
                    c.metadata(zeros)?;
                    let is_whole = (c.offset() - self.field_offset).is_multiple_of(4);
                    match rest.get(zeros) {
                        None => return Ok(if is_whole { Status::Done } else { Status::Input }),
                        Some(&byte) if is_whole && byte == frame::MAGIC[0] => self.begin_stream(c.offset()),
                        Some(_) => return Err(ErrorKind::TrailingData),
                    }
                }
            }
        }
    }

    /// Admits a block that starts at `offset`, or a `.lzma` file, before its first byte. Gives the most bytes that it can
    /// put out.
    fn admit(&mut self, mut block: Block, offset: u64) -> Result<u64, ErrorKind> {
        if block
            .packed
            .is_some_and(|n| n > self.limits.input_bytes.min(SIZE_MAX) - offset)
        {
            return Err(ErrorKind::InputLimit);
        }
        let left = self.limits.output_bytes.min(SIZE_MAX) - self.expanded;
        let size = block.expanded.unwrap_or(left);
        if size > left {
            return Err(ErrorKind::OutputLimit);
        }
        block.dictionary = usable(block.dictionary, size);
        if block.dictionary as usize > self.window.as_mut().len() {
            return Err(ErrorKind::Dictionary(block.dictionary));
        }
        self.block = block;
        Ok(size)
    }

    fn begin_lzma(&mut self, c: &mut Call<'_, '_>) -> Result<(), ErrorKind> {
        let header = LzmaHeader::read(self.header.first_chunk().expect("the buffer holds a header"))?;
        let block = Block {
            dictionary: header.dictionary_bytes,
            packed: None,
            expanded: header.output_bytes,
        };
        self.output_left = self.admit(block, c.offset())?;
        self.lzma
            .begin_lzma1(self.header[0], self.literals.as_mut(), &mut c.work)?;
        self.filters.clear();
        self.check = BlockCheck::None;
        self.packed_left = u64::MAX;
        self.field(Step::RangeStart, c.offset());
        Ok(())
    }

    fn chunk(&mut self, c: &mut Call<'_, '_>) -> Result<bool, ErrorKind> {
        if self.have == 0 && !self.fill(c, 1)? {
            return Ok(false);
        }
        let control = self.header[0];
        let header = match control {
            0 => {
                let packed = c.offset() - self.data_start;
                let expanded = self.expanded - self.output_start;
                if self.block.packed.is_some_and(|n| n != packed) || self.block.expanded.is_some_and(|n| n != expanded)
                {
                    return Err(ErrorKind::BlockSize);
                }
                self.field(Step::Filters, c.offset());
                return Ok(true);
            }
            1 | 2 => 3,
            0x80..0xc0 => 5,
            0xc0.. => 6,
            _ => return Err(ErrorKind::Data),
        };
        if !self.fill(c, header)? {
            return Ok(false);
        }
        let size = |at| usize::from(u16::from_be_bytes([self.header[at], self.header[at + 1]])) + 1;
        let (packed, expanded) = if control < 0x80 {
            (size(1), size(1))
        } else {
            (size(3), (usize::from(control & 31) << 16) + size(1))
        };
        let data_bytes = c.offset() - self.data_start + packed as u64;
        let given = self.expanded - self.output_start;
        if self.block.packed.is_some_and(|limit| data_bytes >= limit)
            || self.block.expanded.is_some_and(|limit| given + expanded as u64 > limit)
        {
            return Err(ErrorKind::BlockSize);
        }
        if expanded as u64 > self.limits.output_bytes.min(SIZE_MAX) - self.expanded {
            return Err(ErrorKind::OutputLimit);
        }
        if packed as u64 > self.limits.input_bytes.min(SIZE_MAX) - c.offset() {
            return Err(ErrorKind::InputLimit);
        }
        if control >= 0x80 && packed < 5 {
            return Err(ErrorKind::Data);
        }
        self.lzma
            .chunk(control, self.header[5], self.literals.as_mut(), &mut c.work)?;
        self.packed_left = packed as u64;
        self.output_left = expanded as u64;
        self.have = 0;
        self.step = if control < 0x80 { Step::Stored } else { Step::RangeStart };
        Ok(true)
    }

    /// Checks the next `count` bytes of the output, which the caller gets.
    fn give(&mut self, c: &mut Call<'_, '_>, count: usize) {
        let end = c.written + count;
        self.check.update(&c.output[c.written..end]);
        c.written = end;
    }

    fn body(&mut self, c: &mut Call<'_, '_>) -> Result<Option<Status>, ErrorKind> {
        let is_full = c.written == c.output.len();
        // A `.lzma` file can have an end marker after its last byte, which needs no room. Without its size, any byte
        // can be the last.
        let is_sized = self.mode != Mode::Lzma || self.block.expanded.is_some();
        let needs_room = is_sized && self.output_left != 0;
        if is_full && needs_room {
            return Ok(Some(Status::Output));
        }
        let fresh_len = usize::try_from(self.packed_left)
            .unwrap_or(usize::MAX)
            .min(c.input.len() - c.read);
        if self.step == Step::Stored && fresh_len == 0 {
            return Ok(Some(Status::Input));
        }
        let required = self.block.dictionary;
        let window = self
            .window
            .as_mut()
            .get_mut(..required as usize)
            .ok_or(ErrorKind::Dictionary(required))?;
        let room = self
            .lzma
            .room(window.len())
            .min(usize::try_from(self.output_left).unwrap_or(usize::MAX))
            .min(self.filters.room(c.output.len() - c.written))
            .min(c.work);
        if room == 0 && needs_room {
            return Err(ErrorKind::Work);
        }
        let at = self.lzma.position();
        let fresh = &c.input[c.read..c.read + fresh_len];
        let has_rest = fresh_len as u64 == self.packed_left;
        let (read, stop) = if self.step == Step::Stored {
            let n = fresh_len.min(room);
            self.lzma.store(window, &fresh[..n]);
            (n, Stop::Output)
        } else if self.prefix_len != 0 || (fresh_len < LOOKAHEAD && !has_rest) {
            // The prefix holds the start of a symbol that the last input split.
            let saved = self.prefix_len;
            let n = (LOOKAHEAD - saved).min(fresh_len);
            let available = saved + n;
            self.prefix[saved..available].copy_from_slice(&fresh[..n]);
            let (read, stop) = self.lzma.run(
                &self.prefix[..available],
                has_rest && n == fresh_len,
                window,
                at + room,
                self.literals.as_mut(),
            )?;
            // Keep a split symbol. Otherwise leave each unused byte in the caller's slice.
            let taken = if stop == Stop::Input && available < LOOKAHEAD {
                n
            } else {
                read.saturating_sub(saved)
            };
            self.prefix.copy_within(read..saved + taken, 0);
            self.prefix_len = saved + taken - read;
            (taken, stop)
        } else {
            self.lzma
                .run(fresh, has_rest, window, at + room, self.literals.as_mut())?
        };
        c.read += read;
        self.packed_left -= read as u64;
        let bytes = &window[at..self.lzma.position()];
        if bytes.is_empty() && stop != Stop::Marker {
            return match stop {
                Stop::Input => Ok(Some(Status::Input)),
                _ if self.output_left == 0 && is_sized => Err(ErrorKind::Data),
                _ if self.output_left == 0 => Err(ErrorKind::OutputLimit),
                _ if is_full => Ok(Some(Status::Output)),
                _ => Err(ErrorKind::Work),
            };
        }
        self.expanded += bytes.len() as u64;
        self.output_left -= bytes.len() as u64;
        c.work -= bytes.len();
        let count = self.filters.put(bytes, &mut c.output[c.written..]);
        self.give(c, count);
        if stop == Stop::Marker {
            if is_sized && self.output_left != 0 {
                return Err(ErrorKind::Data);
            }
            self.step = Step::RangeEnd;
        } else if self.output_left == 0 {
            if self.step == Step::Stored {
                self.field(Step::Chunk, c.offset());
            } else {
                self.step = Step::RangeEnd;
            }
        }
        Ok(None)
    }

    fn trailer(&mut self, c: &mut Call<'_, '_>) -> Result<bool, ErrorKind> {
        let packed = self.field_offset - self.data_start;
        let padding = usize::from(packed.wrapping_neg().to_le_bytes()[0] & 3);
        let need = padding + self.method.size();
        if !self.fill(c, need)? {
            return Ok(false);
        }
        if self.header[..padding].iter().any(|&b| b != 0) {
            return Err(ErrorKind::Header);
        }
        if *self.check.write(&mut [0; 32]) != self.header[padding..need] {
            return Err(ErrorKind::BlockCheck);
        }
        let unpadded = self.field_offset - self.block_start + self.method.size() as u64;
        let mut buf = [0; 9];
        for n in [unpadded, self.expanded - self.output_start] {
            let part = frame::write_integer(n, &mut buf);
            self.records.update(part);
            self.record_bytes += part.len() as u64;
        }
        if self.record_bytes >= frame::INDEX_MAX {
            return Err(ErrorKind::Index);
        }
        self.blocks += 1;
        self.field(Step::Block, c.offset());
        Ok(true)
    }

    fn index(&mut self, c: &mut Call<'_, '_>, part: IndexPart) -> Result<bool, ErrorKind> {
        match part {
            IndexPart::Count => {
                let mut buf = [0; 9];
                let count = frame::write_integer(self.blocks, &mut buf);
                if !self.fill(c, count.len())? {
                    return Ok(false);
                }
                if self.header[..self.have] != *count {
                    return Err(ErrorKind::Index);
                }
                self.index_crc.update(count);
                self.field(Step::Index(IndexPart::Records), c.offset());
            }
            IndexPart::Records => {
                let n = (c.input.len() - c.read).min(usize::try_from(self.record_bytes).unwrap_or(usize::MAX));
                let bytes = c.metadata(n)?;
                self.index_crc.update(bytes);
                self.records.update(bytes);
                self.record_bytes -= n as u64;
                if self.record_bytes != 0 {
                    return Ok(false);
                }
                if self.records.finalize() != self.expected {
                    return Err(ErrorKind::Index);
                }
                self.field(Step::Index(IndexPart::End), c.offset());
            }
            IndexPart::End => {
                let size = self.field_offset - self.index_start;
                let padding = usize::from(size.wrapping_neg().to_le_bytes()[0] & 3);
                if !self.fill(c, padding + 4)? {
                    return Ok(false);
                }
                if self.header[..padding].iter().any(|&b| b != 0) {
                    return Err(ErrorKind::Index);
                }
                self.index_crc.update(&self.header[..padding]);
                if self.header[padding..padding + 4] != self.index_crc.finalize().to_le_bytes() {
                    return Err(ErrorKind::Index);
                }
                self.field(Step::Footer, c.offset());
            }
        }
        Ok(true)
    }
}
