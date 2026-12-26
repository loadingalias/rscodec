//! Incremental decoding of one [XZ stream](https://tukaani.org/xz/xz-file-format.txt): LZMA2, and each filter of the
//! format before it.
//!
//! The caller lends the dictionary. Output remains provisional until the index and footer pass.

mod filter;
mod frame;
mod lzma;

use core::fmt;

use filter::Chain;
use frame::{Block, BlockCheck, HEADER_MAX, Method, SIZE_MAX};
use lzma::{LOOKAHEAD, Lzma};
use rscrypto::{
    Sha256,
    checksum::{Checksum, Crc32Ieee},
};

use crate::stream::{Progress, Status};

/// The number of 16-bit probability values in one LZMA2 literal context.
pub const LITERAL_CONTEXT_WORDS: usize = 0x300;

/// The largest number of literal contexts in an LZMA2 chunk.
pub const LITERAL_CONTEXTS_MAX: usize = 16;

/// The input and expanded output that one stream may consume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum compressed bytes, including the footer.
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

/// The reason an XZ stream stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Invalid stream or block header, padding, or header CRC-32.
    Header,
    /// The format has no such filter, properties, or order of filters.
    Filter,
    /// The stream requests a check outside the selected profile.
    UnsupportedCheck,
    /// The block needs more dictionary storage. The value is its declared dictionary size.
    Dictionary(u32),
    /// The chunk needs more 16-bit probability values than the caller supplied.
    LiteralWorkspace {
        /// Minimum length of the literal workspace for this chunk, in `u16` values.
        required_words: usize,
    },
    /// Invalid LZMA2 chunk, symbol, distance, or range-coder termination.
    Data,
    /// A size disagrees with the decoded block or exceeds the XZ format limit.
    BlockSize,
    /// The check of an expanded block failed.
    BlockCheck,
    /// The index count, records, padding, or CRC-32 failed.
    Index,
    /// The footer magic, flags, index size, or CRC-32 failed.
    Footer,
    /// The next field or data byte exceeds the input limit.
    InputLimit,
    /// The next block or chunk would exceed the expanded output limit.
    OutputLimit,
    /// The call exhausted its work allowance.
    Work,
    /// The caller ended the input before the stream ended.
    Truncated,
}

/// A terminal refusal and the progress in the call that returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// Why the stream stopped.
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
        write!(f, "XZ decoder stopped at byte {} ({:?})", self.offset, self.kind)
    }
}

impl core::error::Error for Error {}

/// Reads at most the first 1,036 bytes to find the dictionary size of the first block.
///
/// `None` requests more input. A stream with no blocks requires zero bytes.
/// Each later block declares its own size. The decoder checks it against the supplied dictionary.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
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

/// A decoder of one or more consecutive blocks in one XZ stream.
///
/// The caller supplies the dictionary. The decoder holds all sixteen literal contexts by default.
/// [`Self::with_workspace`] uses the caller's literal workspace instead.
pub struct Decoder<W, L = [u16; LITERAL_CONTEXTS_MAX * LITERAL_CONTEXT_WORDS]> {
    window: W,
    literals: L,
    limits: Limits,
    checks: BlockChecks,
    lzma: Lzma,
    filters: Chain,
    step: Step,
    field_offset: u64,
    read: u64,
    expanded: u64,
    failed: Option<(ErrorKind, u64)>,
    header: [u8; HEADER_MAX],
    have: usize,
    method: Method,
    flags: u8,
    check: BlockCheck,
    block: Block,
    block_start: u64,
    data_start: u64,
    output_start: u64,
    packed_left: usize,
    output_left: usize,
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
    /// Starts a stream that requires a block check, with the supplied dictionary and byte limits.
    #[must_use]
    pub fn new(dictionary: W, limits: Limits) -> Self {
        Self::with_checks(dictionary, limits, BlockChecks::Required)
    }

    /// Starts a stream under the selected block check policy. [`Self::reset`] retains the policy.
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
    /// Starts a stream with caller-supplied literal probabilities. Their initial values do not matter.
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
            lzma: Lzma::new(),
            filters: Chain::new(),
            step: Step::Stream,
            field_offset: 0,
            read: 0,
            expanded: 0,
            failed: None,
            header: [0; HEADER_MAX],
            have: 0,
            method: Method::None,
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

    /// Starts another stream with the same workspace, limits, and block check policy.
    pub fn reset(&mut self) {
        self.step = Step::Stream;
        self.field_offset = 0;
        self.read = 0;
        self.expanded = 0;
        self.failed = None;
        self.have = 0;
        self.prefix_len = 0;
        self.blocks = 0;
        self.record_bytes = 0;
        self.records.reset();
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

    /// Decodes up to the end of the first stream. An input suffix belongs to the caller.
    ///
    /// Give more input after [`Status::Input`]. After [`Status::Output`], give more output and the unread input.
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
        let left = self.limits.input_bytes.min(SIZE_MAX) - self.read;
        let input = &input[..input.len().min(usize::try_from(left).unwrap_or(usize::MAX))];
        let mut call = Call {
            input,
            output,
            start: self.read,
            read: 0,
            written: 0,
            work,
        };
        let mut result = self.run(&mut call);
        self.read = call.offset();
        if result == Ok(Status::Input) && self.read == self.limits.input_bytes.min(SIZE_MAX) {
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

    fn run(&mut self, c: &mut Call<'_, '_>) -> Result<Status, ErrorKind> {
        loop {
            match self.step {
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
                    self.block = frame::block_header(&self.header[..size], &mut self.filters)?;
                    if self
                        .block
                        .packed
                        .is_some_and(|n| n > self.limits.input_bytes.min(SIZE_MAX) - c.offset())
                    {
                        return Err(ErrorKind::InputLimit);
                    }
                    let dictionary = self.block.dictionary as usize;
                    if dictionary > self.window.as_mut().len() {
                        return Err(ErrorKind::Dictionary(self.block.dictionary));
                    }
                    if self
                        .block
                        .expanded
                        .is_some_and(|n| n > self.limits.output_bytes.min(SIZE_MAX) - self.expanded)
                    {
                        return Err(ErrorKind::OutputLimit);
                    }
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
                    self.step = Step::Symbols;
                }
                Step::Symbols | Step::Stored => {
                    if let Some(status) = self.body(c)? {
                        return Ok(status);
                    }
                }
                Step::RangeEnd => {
                    let n = self.lzma.final_bytes();
                    if self.packed_left + self.prefix_len != n {
                        return Err(ErrorKind::Data);
                    }
                    if self.prefix_len < n {
                        if c.read == c.input.len() {
                            return Ok(Status::Input);
                        }
                        self.prefix[0] = c.input[c.read];
                        c.read += 1;
                    }
                    self.lzma.end_range(&self.prefix[..n])?;
                    self.prefix_len = 0;
                    self.field(Step::Chunk, c.offset());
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
                Step::Done => return Ok(Status::Done),
            }
        }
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
        self.packed_left = packed;
        self.output_left = expanded;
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
        let count = self.filters.take(&mut c.output[c.written..]);
        self.give(c, count);
        if c.written == c.output.len() {
            return Ok(Some(Status::Output));
        }
        let fresh_len = self.packed_left.min(c.input.len() - c.read);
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
            .min(self.output_left)
            .min(self.filters.room(c.output.len() - c.written))
            .min(c.work);
        if room == 0 {
            return Err(ErrorKind::Work);
        }
        let at = self.lzma.position();
        let fresh = &c.input[c.read..c.read + fresh_len];
        if self.step == Step::Stored {
            let n = fresh_len.min(room);
            self.lzma.store(window, &fresh[..n]);
            c.read += n;
            self.packed_left -= n;
        } else if self.prefix_len != 0 || (fresh_len < LOOKAHEAD && fresh_len < self.packed_left) {
            let saved = self.prefix_len;
            let n = (LOOKAHEAD - saved).min(fresh_len);
            let available = saved + n;
            self.prefix[saved..available].copy_from_slice(&fresh[..n]);
            let last = n == self.packed_left;
            let read = self.lzma.run(
                &self.prefix[..available],
                last,
                window,
                at + room,
                self.literals.as_mut(),
            )?;
            // Keep a short input tail. Otherwise leave unused lookahead in the caller's slice.
            let consumed = if available < LOOKAHEAD && !last {
                n
            } else {
                read.saturating_sub(saved)
            };
            let keep = saved + consumed;
            self.prefix.copy_within(read..keep, 0);
            self.prefix_len = keep - read;
            c.read += consumed;
            self.packed_left -= consumed;
        } else {
            let read = self.lzma.run(
                fresh,
                fresh_len == self.packed_left,
                window,
                at + room,
                self.literals.as_mut(),
            )?;
            self.packed_left -= read;
            c.read += read;
        }
        let bytes = &window[at..self.lzma.position()];
        if bytes.is_empty() {
            return Ok(Some(Status::Input));
        }
        self.expanded += bytes.len() as u64;
        self.output_left -= bytes.len();
        c.work -= bytes.len();
        let count = self.filters.put(bytes, &mut c.output[c.written..]);
        self.give(c, count);
        if self.output_left == 0 {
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
        if !self.check.matches(&self.header[padding..need]) {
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
