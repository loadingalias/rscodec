//! Raw DEFLATE ([RFC 1951](https://www.rfc-editor.org/rfc/rfc1951.html)) encoding and decoding into
//! caller-owned buffers.
//!
//! The caller owns the [`Encoder`] and the [`Decoder`]: their history and their tables. Neither allocates.
//! The work of each call is linear in the lengths of its input and output.

mod encode;
mod parse;
mod table;

use core::fmt;

pub use crate::stream::Flush;
pub use encode::{Encoder, Level};

use crate::stream::{Progress, Status};
use table::{
    Alphabet, DIST_BITS, DIST_ENOUGH, FIXED, LINK, LITERAL, LITLEN_BITS, LITLEN_ENOUGH, MATCH_MAX, SPECIAL, Tables,
    codeword, consume, literal, value,
};

/// A distance reaches at most 32 KiB back.
const WINDOW: usize = 1 << 15;

/// The bytes of the history that repeat after its end: the longest match and the overrun of its copy. A
/// multiple of 64 keeps the fields after the history on their cache lines. At 306 bytes, small streams
/// took up to 14% longer.
const MIRROR: usize = (258 + OVERRUN).next_multiple_of(64);

/// The bytes past a match that the fast loop can write: each pass of a copy stores 48 bytes.
const OVERRUN: usize = 48;

/// The input of one fast iteration: two refills, which read 8 bytes and advance at most 7 each.
const FAST_INPUT: usize = 7 + 8;

/// A distance codeword and its extra bits.
const DIST_CONSUME_MAX: u32 = 15 + 13;

/// A distance codeword of the main table and its extra bits.
const DIST_MAIN_CONSUME_MAX: u32 = DIST_BITS + 13;

/// The longest repeat of a codeword length in a dynamic header: code 18 with all of its extra bits.
const REPEAT_MAX: usize = 138;

/// A dynamic header length takes at most seven code bits and seven extra bits.
const LENGTH_UNIT_BITS_MAX: u32 = 7 + 7;

/// The output past the margin of the main loop that pays for widening a narrow table.
const WIDEN_ROOM: usize = 2048;

/// The order of the code-length codewords in a dynamic header, RFC 1951 §3.2.7.
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The block type is 3, which RFC 1951 reserves.
    BlockType,
    /// The length of a stored block is not the complement of its `NLEN`.
    StoredLength,
    /// The codeword lengths of a dynamic header give no prefix code, pass their count, repeat
    /// nothing, or give the end of block no codeword.
    CodeLengths,
    /// A codeword means a symbol that no stream can hold: literal and length 286 or 287, or
    /// distance 30 or 31.
    Code,
    /// A distance reaches behind the start of the stream.
    Distance,
    /// The buffer of [`Decoder::decode_at`] does not continue the stream: `at` is not where the last call
    /// left it, or the stream started with [`Decoder::decode`]. The call changes nothing, so a call with
    /// the right buffer continues. The offset is the next byte to read.
    Buffer,
}

/// A refusal: its cause and the offset in the stream of the unit that holds it. After a refusal,
/// each call gives it again until [`Decoder::reset`].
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

    /// The offset in the stream of the byte that holds the first bit of the unit with the cause. A
    /// unit is one header field, one codeword length, or one symbol with its distance.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.kind {
            ErrorKind::BlockType => "a reserved block type",
            ErrorKind::StoredLength => "a stored block length that does not match NLEN",
            ErrorKind::CodeLengths => "codeword lengths that give no prefix code",
            ErrorKind::Code => "a symbol that no DEFLATE stream holds",
            ErrorKind::Distance => "a distance behind the start of the stream",
            ErrorKind::Buffer => "a buffer that does not continue it",
        };
        write!(f, "DEFLATE stream has {cause} at byte {}", self.offset)
    }
}

impl core::error::Error for Error {}

/// The next unit of the stream. A dynamic header is several units, so no unit holds more than 48 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Header,
    /// The alignment, `LEN`, and `NLEN` of a stored block.
    StoredLength,
    Stored(usize),
    /// `HLIT`, `HDIST`, and `HCLEN` of a dynamic header.
    Counts,
    /// The code-length codeword lengths that the header gave so far.
    CodeLengths(usize),
    /// The literal, length, and distance codeword lengths that the header gave so far.
    Lengths(usize),
    Fixed,
    Dynamic,
    Done,
}

/// A raw DEFLATE decoder for one stream at a time, about 44 KiB.
///
/// Call [`decode`](Self::decode) until it gives [`Status::Done`]. One call with the whole input and
/// an output for all of it decodes the stream at once. A session can split the input and the output
/// anywhere, also into single bytes, and gives the same bytes. A caller that keeps the output in one
/// buffer can call [`decode_at`](Self::decode_at) instead, which reads each match from that buffer.
pub struct Decoder {
    /// The last bytes of the output, at the offset of their position in the stream modulo 32 KiB. The
    /// first [`MIRROR`] bytes repeat after the end, so a copy that wraps reads on.
    history: [u8; WINDOW + MIRROR],
    /// The bytes written since the start of the stream.
    total: u64,
    /// The bytes read since the start of the stream.
    offset: u64,
    state: State,
    last: bool,
    /// The bits that the last call read and did not use: the start of a unit, or the rest of a byte.
    buf: u64,
    n: u32,
    /// The length and distance of a match that the last output could not hold.
    copy: (usize, usize),
    /// The codeword counts of a dynamic header: literal and length, distance, and code length.
    counts: (usize, usize, usize),
    /// The codeword lengths of a dynamic header, and room for the longest repeat past them.
    lens: [u8; 286 + 30 + REPEAT_MAX],
    codes: [u32; 1 << 7],
    codes_bits: u32,
    tables: Tables,
    litlen_bits: u32,
    failed: Option<Error>,
    /// The bytes that the stream fills in the buffer of [`Decoder::decode_at`], or `None` for a stream of
    /// [`Decoder::decode`], whose history the decoder keeps.
    filled: Option<usize>,
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("read", &self.offset)
            .field("written", &self.total)
            .field("state", &self.state)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The input of one call and its 64-bit bit buffer, least significant bit first.
#[derive(Clone, Copy)]
struct Reader<'i> {
    input: &'i [u8],
    /// The unread end of `input`. Its length bounds each read, so the compiler can drop the checks.
    rest: &'i [u8],
    buf: u64,
    /// The valid bits of `buf`, at most 63. Bits above them can hold the next bytes of the input. In
    /// the fast loop only the low byte counts, as in libdeflate.
    n: u32,
}

/// The input ends inside a unit, or the unit holds a refusal.
enum Stop {
    Input,
    Refuse(ErrorKind),
}

impl From<ErrorKind> for Stop {
    fn from(kind: ErrorKind) -> Self {
        Self::Refuse(kind)
    }
}

/// A refusal and the [`Reader::bits`] at the start of its unit.
type Refusal = (ErrorKind, usize);

impl Reader<'_> {
    /// The bits read since 64 bits before the start of the input. The offset keeps the bits of an
    /// earlier call, at most 47, above zero.
    const fn bits(&self) -> usize {
        self.pos() * 8 + 64 - (self.n & 0xff) as usize
    }

    /// The bytes of the input read so far.
    const fn pos(&self) -> usize {
        self.input.len() - self.rest.len()
    }

    /// Gives back the last `bytes` bytes read.
    fn unread(&mut self, bytes: usize) {
        self.rest = &self.input[self.pos() - bytes..];
    }

    /// Gives at least 56 valid bits while 8 bytes of input remain, and else all of the input up to 56 bits.
    #[inline(always)]
    fn refill(&mut self) {
        if self.rest.len() >= 8 {
            self.refill_fast();
        } else {
            while self.n < 56
                && let Some((&byte, rest)) = self.rest.split_first()
            {
                self.buf |= u64::from(byte) << self.n;
                self.rest = rest;
                self.n += 8;
            }
        }
    }

    /// Gives at least 56 valid bits from the first 8 bytes of `rest`, which the caller holds.
    #[inline(always)]
    fn refill_fast(&mut self) {
        let word = self.rest.first_chunk().expect("the input holds 8 bytes");
        self.buf |= u64::from_le_bytes(*word) << (self.n & 63);
        // The whole bytes that fit, (63 - n) / 8, for n below 64.
        self.rest = &self.rest[(!self.n >> 3 & 7) as usize..];
        self.n |= 56;
    }

    /// Decodes four fixed eight-bit codewords when all four are literals in 0..=143.
    #[inline(always)]
    const fn fixed_literals(&self) -> Option<[u8; 4]> {
        let [a, b, c, d, ..] = self.buf.to_le_bytes();
        let raw = u32::from_le_bytes([a, b, c, d]);
        // Each codeword arrives with its first bit lowest. A code from 0xc0 starts with 11. A code below 0x30 starts
        // with 00 and then has at most one of its next two bits. The test needs no bit reversal, which x86-64 has no
        // instruction for, so a refused group of binary bytes costs a few operations.
        let pair = raw & (raw >> 1);
        if (pair | !(raw | (raw >> 1) | (pair >> 2))) & 0x0101_0101 == 0 {
            Some(raw.reverse_bits().swap_bytes().wrapping_sub(0x3030_3030).to_le_bytes())
        } else {
            None
        }
    }

    /// Consumes the codeword of `entry` in the fast loop. The whole entry leaves its consume field in
    /// the low byte of `n`, and wrapping in the bytes above it is the contract.
    #[inline(always)]
    const fn consume_fast(&mut self, entry: u32) {
        self.buf >>= consume(entry);
        self.n = self.n.wrapping_sub(entry);
    }

    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a peek reads at most 15 bits")]
    const fn peek(&self, bits: u32) -> usize {
        (self.buf & ((1 << bits) - 1)) as usize
    }

    #[inline(always)]
    const fn need(&self, bits: u32) -> Result<(), Stop> {
        if self.n < bits { Err(Stop::Input) } else { Ok(()) }
    }

    #[inline(always)]
    const fn consume(&mut self, bits: u32) {
        self.buf >>= bits;
        self.n -= bits;
    }

    fn take(&mut self, bits: u32) -> Result<usize, Stop> {
        self.refill();
        self.need(bits)?;
        let value = self.peek(bits);
        self.consume(bits);
        Ok(value)
    }

    /// The value of the extra bits of `entry`, which follow its codeword.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "extra bits are at most 13 bits")]
    const fn extra(&self, entry: u32) -> usize {
        ((self.buf & ((1 << consume(entry)) - 1)) >> codeword(entry)) as usize
    }

    /// The index in the subtable of `link` of the codeword that the buffer starts with.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a subtable index has at most 15 bits")]
    const fn sub(&self, link: u32) -> usize {
        value(link) as usize + ((self.buf >> consume(link)) & ((1 << codeword(link)) - 1)) as usize
    }

    /// Looks up the next codeword, through a subtable for a long one. A subtable entry holds the whole
    /// codeword, so the lookup consumes nothing.
    #[inline(always)]
    fn lookup(&self, table: &[u32], bits: u32) -> u32 {
        let entry = table[self.peek(bits)];
        if entry & LINK == 0 {
            entry
        } else {
            table[self.sub(entry)]
        }
    }

    /// Goes back from a unit that stops for input to its start, and keeps the rest of the input in the
    /// buffer. The rest is shorter than the unit, at most 48 bits, so the buffer holds all of it.
    fn rewind(&mut self, mark: Self) {
        *self = mark;
        self.refill();
    }

    /// Runs one unit. `None` means that the input ends inside it, and the next call runs it again.
    fn unit<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T, Stop>) -> Result<Option<T>, Refusal> {
        let mark = *self;
        match run(self) {
            Ok(value) => Ok(Some(value)),
            Err(Stop::Input) => {
                self.rewind(mark);
                Ok(None)
            }
            Err(Stop::Refuse(kind)) => Err((kind, mark.bits())),
        }
    }
}

/// One decoded symbol.
enum Symbol {
    Literal(u8),
    Match { len: usize, dist: usize },
    End,
}

/// The code tables of one block.
#[derive(Clone, Copy)]
struct Codes<'t> {
    tables: &'t Tables,
    litlen_bits: u32,
}

impl Codes<'_> {
    /// Decodes one symbol and checks each step against the valid bits.
    #[inline(always)]
    fn symbol(self, r: &mut Reader<'_>) -> Result<Symbol, Stop> {
        let entry = r.lookup(&self.tables.litlen, self.litlen_bits);
        r.need(consume(entry))?;
        if entry & LITERAL != 0 {
            r.consume(consume(entry));
            return Ok(Symbol::Literal(literal(entry)));
        }
        if entry & SPECIAL != 0 {
            if value(entry) != 0 {
                return Err(ErrorKind::Code.into());
            }
            r.consume(consume(entry));
            return Ok(Symbol::End);
        }
        let len = value(entry) as usize + r.extra(entry);
        r.consume(consume(entry));
        r.refill();
        let entry = r.lookup(&self.tables.dist, DIST_BITS);
        r.need(consume(entry))?;
        if entry & SPECIAL != 0 {
            return Err(ErrorKind::Code.into());
        }
        let dist = value(entry) as usize + r.extra(entry);
        r.consume(consume(entry));
        Ok(Symbol::Match { len, dist })
    }

    /// Decodes the distance of a match in the fast loop, which holds its bits. `unit` counts the bits of the
    /// length. Gives the distance and the bits of the whole unit, for the offset of a refusal.
    #[inline(always)]
    fn distance(self, b: &mut Reader<'_>, unit: usize) -> Result<(usize, usize), Refusal> {
        let mut entry = self.tables.dist[low(b.buf, (1 << DIST_BITS) - 1)];
        // A long codeword and a symbol that no stream holds share one test.
        if entry & (LINK | SPECIAL) != 0 {
            b.refill_fast();
            if entry & LINK != 0 {
                entry = self.tables.dist[b.sub(entry)];
            }
            if entry & SPECIAL != 0 {
                return Err((ErrorKind::Code, b.bits() - unit));
            }
        } else if (b.n & 0xff) < DIST_MAIN_CONSUME_MAX + LITLEN_BITS {
            // Most distances and the next lookup fit in the bits left, so they skip the refill, as in libdeflate.
            b.refill_fast();
        }
        let dist = value(entry) as usize + b.extra(entry);
        b.consume_fast(entry);
        Ok((dist, unit + consume(entry) as usize))
    }
}

/// How a block stopped.
enum Flow {
    End,
    Input,
    /// The output is full. A match can still have the length and distance to copy.
    Output(usize, usize),
}

impl Decoder {
    /// A decoder at the start of a stream.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            history: [0; WINDOW + MIRROR],
            total: 0,
            offset: 0,
            state: State::Header,
            last: false,
            buf: 0,
            n: 0,
            copy: (0, 0),
            counts: (0, 0, 0),
            lens: [0; 286 + 30 + REPEAT_MAX],
            codes: [0; 1 << 7],
            codes_bits: 0,
            tables: Tables {
                litlen: [0; LITLEN_ENOUGH],
                dist: [0; DIST_ENOUGH],
            },
            litlen_bits: 0,
            failed: None,
            filled: None,
        }
    }

    /// Returns to the start of a stream.
    pub const fn reset(&mut self) {
        self.total = 0;
        self.offset = 0;
        self.state = State::Header;
        self.last = false;
        self.buf = 0;
        self.n = 0;
        self.copy = (0, 0);
        self.failed = None;
        self.filled = None;
    }

    /// Decodes the stream from `input` into `output`.
    ///
    /// A call that gives [`Status::Input`] read all of its input. A call that gives
    /// [`Status::Output`] or [`Status::Done`] can leave input unread: after `Done`, the bytes that
    /// follow the stream.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 1951. The output of the stream is then incomplete.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.filled.is_some() {
            return Err(self.buffer_error());
        }
        let mut r = self.reader(input);
        let mut written = 0;
        let result = self.run(&mut r, output, &mut written);
        if result.is_ok_and(|status| status != Status::Done) {
            self.remember(&output[..written]);
        }
        self.settle(r, result, written)
    }

    /// Decodes the stream from `input` into `buf` from `at`, and reads each match from `buf`, so the stream
    /// keeps no history apart from it. A caller that keeps the output in one buffer saves the copy of the
    /// history that each call of [`decode`](Self::decode) makes.
    ///
    /// The first call of a stream gives `at = 0`. Each later call gives the `at` of the last call plus the
    /// bytes that it wrote, so `buf[..at]` holds the output so far, or its last 32 KiB after
    /// [`slide`](Self::slide). The output of a call is `buf[at..at + written]`. [`Status::Output`] means a
    /// full buffer: call [`slide`](Self::slide), then call again.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 1951, as for [`decode`](Self::decode). Or `at` and `buf` do not continue the
    /// stream, which [`ErrorKind::Buffer`] gives without a change.
    pub fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize) -> Result<Progress, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let expected = match self.filled {
            Some(filled) => Some(filled),
            None if self.offset == 0 => Some(0),
            None => None,
        };
        if expected != Some(at) || at > buf.len() {
            return Err(self.buffer_error());
        }
        let mut r = self.reader(input);
        // Each position in `buf` counts from the stream position of `buf[0]`, so each check of a distance
        // holds. `buf[..at]` holds at least the last 32 KiB of the stream, or all of it, so each valid
        // distance reads from `buf`.
        let total = self.total;
        self.total = total - at as u64;
        let mut pos = at;
        let result = self.run(&mut r, buf, &mut pos);
        self.total = total;
        let progress = self.settle(r, result, pos - at)?;
        self.filled = Some(pos);
        Ok(progress)
    }

    /// Makes room in the full buffer of [`decode_at`](Self::decode_at): moves the last 32 KiB of the output
    /// to the front, and gives the `at` of the next call. While the output is at most 32 KiB, it moves
    /// nothing.
    pub fn slide(&mut self, buf: &mut [u8]) -> usize {
        let Some(at) = self.filled else { return 0 };
        if at <= WINDOW || at > buf.len() {
            return at;
        }
        buf.copy_within(at - WINDOW..at, 0);
        self.filled = Some(WINDOW);
        WINDOW
    }

    /// The input of a call, after the bits that the last call kept.
    const fn reader<'i>(&self, input: &'i [u8]) -> Reader<'i> {
        Reader {
            input,
            rest: input,
            buf: self.buf,
            n: self.n,
        }
    }

    /// The refusal of a buffer that does not continue the stream, at the next byte to read.
    const fn buffer_error(&self) -> Error {
        Error {
            kind: ErrorKind::Buffer,
            offset: self.offset,
        }
    }

    /// Ends a call: gives back the whole bytes past the bits in use, and counts the bytes read and written.
    fn settle(
        &mut self,
        mut r: Reader<'_>,
        result: Result<Status, Refusal>,
        written: usize,
    ) -> Result<Progress, Error> {
        match result {
            Ok(status) => {
                if status == Status::Input {
                    assert!(
                        r.rest.is_empty(),
                        "a unit that stops for input keeps the rest of the input"
                    );
                } else {
                    // Whole bytes past the bits in use go back to the input. A unit that stopped for input in
                    // the last call can leave whole bytes of that input, and a call without room before its
                    // next symbol reads none of its own. Those bytes stay in the buffer for the next call.
                    let back = (r.n / 8).min(u32::try_from(r.pos()).unwrap_or(u32::MAX));
                    r.unread(back as usize);
                    r.n = if status == Status::Done { 0 } else { r.n - 8 * back };
                    r.buf &= (1 << r.n) - 1;
                }
                self.total += written as u64;
                self.offset += r.pos() as u64;
                (self.buf, self.n) = (r.buf, r.n);
                Ok(Progress {
                    read: r.pos(),
                    written,
                    status,
                })
            }
            Err((kind, bits)) => {
                let error = Error {
                    kind,
                    offset: (self.offset + (bits / 8) as u64).saturating_sub(8),
                };
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    fn run(&mut self, r: &mut Reader<'_>, out: &mut [u8], pos: &mut usize) -> Result<Status, Refusal> {
        loop {
            let (len, dist) = self.copy;
            if len > 0 {
                let copied = self.copy_match(out, *pos, dist, len);
                *pos += copied;
                self.copy = (len - copied, dist);
                if copied < len {
                    return Ok(Status::Output);
                }
            }
            match self.state {
                State::Done => return Ok(Status::Done),
                State::Header => {
                    let head = r.unit(|r| match r.take(3)? {
                        head if head >> 1 == 3 => Err(ErrorKind::BlockType.into()),
                        head => Ok(head),
                    })?;
                    let Some(head) = head else { return Ok(Status::Input) };
                    self.last = head & 1 == 1;
                    self.state = [State::StoredLength, State::Fixed, State::Counts][head >> 1];
                }
                State::StoredLength => {
                    let len = r.unit(|r| {
                        r.take(r.n % 8)?;
                        let len = r.take(16)?;
                        if r.take(16)? == !len & 0xffff {
                            Ok(len)
                        } else {
                            Err(ErrorKind::StoredLength.into())
                        }
                    })?;
                    let Some(len) = len else { return Ok(Status::Input) };
                    // The stored bytes follow. The whole bytes of the buffer are of this input.
                    r.unread((r.n / 8) as usize);
                    (r.buf, r.n) = (0, 0);
                    self.state = State::Stored(len);
                }
                State::Stored(left) => {
                    let n = left.min(r.rest.len()).min(out.len() - *pos);
                    let (stored, rest) = r.rest.split_at(n);
                    out[*pos..*pos + n].copy_from_slice(stored);
                    r.rest = rest;
                    *pos += n;
                    if left == n {
                        self.state = self.after_block();
                    } else {
                        self.state = State::Stored(left - n);
                        return Ok(if *pos == out.len() {
                            Status::Output
                        } else {
                            Status::Input
                        });
                    }
                }
                State::Counts => {
                    let counts = r.unit(|r| {
                        let counts = (r.take(5)? + 257, r.take(5)? + 1, r.take(4)? + 4);
                        if counts.0 > 286 || counts.1 > 30 {
                            Err(ErrorKind::CodeLengths.into())
                        } else {
                            Ok(counts)
                        }
                    })?;
                    let Some(counts) = counts else { return Ok(Status::Input) };
                    self.counts = counts;
                    // Only the code-length codewords need zeros. The lengths after them write each position.
                    self.lens[..19].fill(0);
                    self.state = State::CodeLengths(0);
                }
                State::CodeLengths(mut i) => {
                    while i < self.counts.2 {
                        let Some(len) = r.unit(|r| r.take(3))? else {
                            self.state = State::CodeLengths(i);
                            return Ok(Status::Input);
                        };
                        self.lens[ORDER[i]] = len.to_le_bytes()[0];
                        i += 1;
                    }
                    let built = table::build(&mut self.codes, &self.lens[..19], Alphabet::Codes, 7);
                    self.codes_bits = built.ok_or_else(|| (ErrorKind::CodeLengths, r.bits()))?;
                    self.state = State::Lengths(0);
                }
                State::Lengths(i) => {
                    let total = self.counts.0 + self.counts.1;
                    let i = self.read_lengths(r, i, total)?;
                    if i < total {
                        self.state = State::Lengths(i);
                        return Ok(Status::Input);
                    }
                    self.tables().map_err(|kind| (kind, r.bits()))?;
                    self.state = State::Dynamic;
                }
                State::Fixed | State::Dynamic => {
                    // The main loop needs a table of `LITLEN_BITS` main bits. Only a call whose main loop can decode
                    // `WIDEN_ROOM` bytes widens a narrow table: on a small stream, the copy of up to 2,048 entries
                    // costs more than the loop saves.
                    if self.state == State::Dynamic
                        && self.litlen_bits < LITLEN_BITS
                        && out.len() - *pos >= main::ROOM + WIDEN_ROOM
                        && r.rest.len() >= FAST_INPUT
                    {
                        self.litlen_bits = table::widen(&mut self.tables.litlen, self.litlen_bits);
                    }
                    let flow = if self.state == State::Fixed {
                        self.block::<true>(r, out, pos)
                    } else {
                        self.block::<false>(r, out, pos)
                    };
                    match flow? {
                        Flow::End => self.state = self.after_block(),
                        Flow::Input => return Ok(Status::Input),
                        Flow::Output(len, dist) => {
                            self.copy = (len, dist);
                            return Ok(Status::Output);
                        }
                    }
                }
            }
        }
    }

    /// The state after a block. A header that stops for input reads its final bit again, so only an
    /// ended block reads `last`.
    const fn after_block(&self) -> State {
        if self.last { State::Done } else { State::Header }
    }

    /// Reads complete codeword lengths. Returns the next index and keeps the bits of an incomplete entry.
    fn read_lengths(&mut self, r: &mut Reader<'_>, mut i: usize, total: usize) -> Result<usize, Refusal> {
        while i < total {
            if r.n < LENGTH_UNIT_BITS_MAX {
                r.refill();
            }
            let entry = self.codes[r.peek(self.codes_bits)];
            let bits = consume(entry);
            if r.n < bits {
                break;
            }
            if entry & SPECIAL != 0 {
                return Err((ErrorKind::CodeLengths, r.bits()));
            }
            let symbol = value(entry);
            if symbol < 16 {
                self.lens[i] = symbol.to_le_bytes()[0];
                i += 1;
            } else {
                let extra = r.extra(entry);
                let (len, repeat) = match symbol {
                    16 if i > 0 => (self.lens[i - 1], 3 + extra),
                    16 => return Err((ErrorKind::CodeLengths, r.bits())),
                    17 => (0, 3 + extra),
                    _ => (0, 11 + extra),
                };
                if repeat > total - i {
                    return Err((ErrorKind::CodeLengths, r.bits()));
                }
                // Each repeat has room for its longest run. The following lengths overwrite the excess.
                if repeat <= 10 {
                    self.lens[i..i + 10].fill(len);
                } else {
                    self.lens[i..i + REPEAT_MAX].fill(len);
                }
                i += repeat;
            }
            r.consume(bits);
        }
        Ok(i)
    }

    /// Builds the tables of a dynamic block from its codeword lengths.
    fn tables(&mut self) -> Result<(), ErrorKind> {
        let (litlen, dist, _) = self.counts;
        if self.lens[256] == 0 {
            return Err(ErrorKind::CodeLengths);
        }
        let lens = &self.lens[..litlen];
        self.litlen_bits =
            table::build(&mut self.tables.litlen, lens, Alphabet::Litlen, LITLEN_BITS).ok_or(ErrorKind::CodeLengths)?;
        let lens = &self.lens[litlen..litlen + dist];
        table::build(&mut self.tables.dist, lens, Alphabet::Dist, DIST_BITS).ok_or(ErrorKind::CodeLengths)?;
        Ok(())
    }

    /// Decodes the symbols of a block with the copy of the loop for this CPU.
    fn block<const FIXED_CODES: bool>(
        &self,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
    ) -> Result<Flow, Refusal> {
        #[cfg(target_arch = "x86_64")]
        if let Some(flow) = bmi2::block::<FIXED_CODES>(self, r, out, pos) {
            return flow;
        }
        self.symbols::<FIXED_CODES>(r, out, pos, |r, out, pos, codes| {
            main::portable::<FIXED_CODES>(self, r, out, pos, codes)
        })
    }

    /// Decodes the symbols of a block: the copy `main` of the main loop for this CPU while the input and
    /// output are far from their ends, then the checked loops.
    #[inline(always)]
    fn symbols<const FIXED_CODES: bool>(
        &self,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        main: impl Fn(&mut Reader<'_>, &mut [u8], &mut usize, Codes<'_>) -> Option<Result<Flow, Refusal>>,
    ) -> Result<Flow, Refusal> {
        let codes = if FIXED_CODES {
            Codes {
                tables: &FIXED,
                litlen_bits: LITLEN_BITS,
            }
        } else {
            Codes {
                tables: &self.tables,
                litlen_bits: self.litlen_bits,
            }
        };
        if let Some(stop) = main(r, out, pos, codes) {
            return stop;
        }
        if let Some(stop) = self.fast::<FIXED_CODES>(r, out, pos, codes) {
            return stop;
        }
        // The input and output can only get shorter within this call.
        loop {
            let mark = *r;
            r.refill();
            match codes.symbol(r) {
                // A full output ends the call before a symbol that writes, and not before the end of the
                // block, so an output of the exact length takes the whole stream.
                Ok(Symbol::Literal(_) | Symbol::Match { .. }) if *pos == out.len() => {
                    *r = mark;
                    return Ok(Flow::Output(0, 0));
                }
                Ok(Symbol::Literal(byte)) => {
                    out[*pos] = byte;
                    *pos += 1;
                }
                Ok(Symbol::Match { len, dist }) => {
                    if dist as u64 > self.total + *pos as u64 {
                        return Err((ErrorKind::Distance, mark.bits()));
                    }
                    let copied = self.copy_match(out, *pos, dist, len);
                    *pos += copied;
                    if copied < len {
                        return Ok(Flow::Output(len - copied, dist));
                    }
                }
                Ok(Symbol::End) => return Ok(Flow::End),
                Err(Stop::Input) => {
                    r.rewind(mark);
                    return Ok(Flow::Input);
                }
                Err(Stop::Refuse(kind)) => return Err((kind, mark.bits())),
            }
        }
    }

    /// Decodes while [`FAST_INPUT`] bytes of input remain and the output holds the next symbol, as
    /// libdeflate does. Each iteration starts with at least 56 valid bits and the entry of its first
    /// codeword. After one literal, four fixed eight-bit literals can share one read. The other paths
    /// decode three literals or up to two literals followed by a match. A match needs at most 20 + 28 bits
    /// with a refill between its length and distance. It looks up the next entry before it refills and copies,
    /// so the lookup does not wait for either. A match with [`OVERRUN`] bytes of room after it copies in
    /// passes, and else exactly. `None` means the end of that room, at the start of a symbol.
    #[inline(always)]
    fn fast<const FIXED_CODES: bool>(
        &self,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        codes: Codes<'_>,
    ) -> Option<Result<Flow, Refusal>> {
        let (mut b, mut op) = (*r, *pos);
        // The last output position at which an iteration starts.
        let out_end = out.len().checked_sub(3)?;
        if b.rest.len() < FAST_INPUT || op > out_end {
            return None;
        }
        // The constant masks bound each main-table index below the table length.
        let litlen_mask = ((1 << codes.litlen_bits) - 1) & ((1 << LITLEN_BITS) - 1);
        b.refill_fast();
        let mut entry = codes.tables.litlen[low(b.buf, litlen_mask)];
        let stop = 'fast: loop {
            if b.rest.len() < FAST_INPUT || op > out_end {
                break None;
            }
            let mut k = 0;
            while entry & LITERAL != 0 {
                b.consume_fast(entry);
                out[op + k] = literal(entry);
                k += 1;
                entry = codes.tables.litlen[low(b.buf, litlen_mask)];
                if FIXED_CODES
                    && k == 1
                    && entry & LITERAL != 0
                    && let Some(bytes) = b.fixed_literals()
                    && let Some(dst) = out[op + 1..].first_chunk_mut::<4>()
                {
                    *dst = bytes;
                    op += 5;
                    b.consume_fast(32);
                    entry = codes.tables.litlen[low(b.buf, litlen_mask)];
                    b.refill_fast();
                    continue 'fast;
                }
                if k == 3 {
                    op += k;
                    b.refill_fast();
                    continue 'fast;
                }
            }
            op += k;
            // A long codeword, the end of the block, and a symbol that no stream holds share one test.
            if entry & (LINK | SPECIAL) != 0 {
                if entry & LINK != 0 {
                    entry = codes.tables.litlen[b.sub(entry)];
                    if entry & LITERAL != 0 {
                        b.consume_fast(entry);
                        out[op] = literal(entry);
                        op += 1;
                        entry = codes.tables.litlen[low(b.buf, litlen_mask)];
                        b.refill_fast();
                        continue;
                    }
                }
                if entry & SPECIAL != 0 {
                    if value(entry) != 0 {
                        break Some(Err((ErrorKind::Code, b.bits())));
                    }
                    b.consume_fast(entry);
                    break Some(Ok(Flow::End));
                }
            }
            let len = value(entry) as usize + b.extra(entry);
            // The slow path splits a match that the output cannot hold. The loop keeps `op` below `out.len()`.
            if out.len().wrapping_sub(op) < len {
                break None;
            }
            // The bits of the unit so far, for the offset of a refusal.
            let unit = consume(entry) as usize;
            b.consume_fast(entry);
            let (dist, unit) = match codes.distance(&mut b, unit) {
                Ok(distance) => distance,
                Err(refusal) => break Some(Err(refusal)),
            };
            const { assert!(56 - DIST_CONSUME_MAX >= LITLEN_BITS) };
            entry = codes.tables.litlen[low(b.buf, litlen_mask)];
            b.refill_fast();
            // One window from the source to the overrun past the match. A source behind the start of the
            // call wraps the start past the end, so one check refuses it and a match without the overrun. The
            // end cannot wrap: `op` is below `out.len()`, and `len` is at most 258.
            let Some(window) = out.get_mut(op.wrapping_sub(dist)..op.wrapping_add(len + OVERRUN)) else {
                if dist as u64 > self.total + op as u64 {
                    break Some(Err((ErrorKind::Distance, b.bits() - unit)));
                }
                op += self.copy_near(out, op, dist, len);
                continue;
            };
            if dist >= 16 {
                chunks(window, dist, len);
            } else {
                repeat(window, dist, len);
            }
            op += len;
        };
        b.n &= 0xff;
        (*r, *pos) = (b, op);
        stop
    }

    /// Copies a match of the fast loops that reaches behind the start of the call or ends near the end of
    /// `out`. Out of line, it keeps the loops small. The six hot values of the main loop fit in the registers
    /// that a call keeps.
    #[inline(never)]
    fn copy_near(&self, out: &mut [u8], op: usize, dist: usize, len: usize) -> usize {
        if dist <= op || dist - op < len || out.len() - op < len + OVERRUN {
            return self.copy_match(out, op, dist, len);
        }
        // The whole match is in the history, and the mirror holds its bytes past the wrap.
        let at = ring(self.total + op as u64 - dist as u64);
        copy_from(
            &self.history[at..at + len + OVERRUN],
            &mut out[op..op + len + OVERRUN],
            len,
        );
        len
    }

    /// Copies a match of `len` bytes from `dist` back to `out[pos..]`, at most to the end of `out`,
    /// and returns the bytes copied. It writes no byte past them.
    fn copy_match(&self, out: &mut [u8], mut pos: usize, dist: usize, len: usize) -> usize {
        let len = len.min(out.len() - pos);
        let mut left = len;
        // The part of the match behind the start of the call comes from the history.
        if dist > pos {
            let behind = (dist - pos).min(left);
            let at = ring(self.total + pos as u64 - dist as u64);
            out[pos..pos + behind].copy_from_slice(&self.history[at..at + behind]);
            pos += behind;
            left -= behind;
            if left == 0 {
                return len;
            }
        }
        let src = pos - dist;
        if dist == 1 {
            let byte = out[src];
            out[pos..pos + left].fill(byte);
            return len;
        }
        if left <= 16 {
            for i in 0..left {
                out[pos + i] = out[src + i];
            }
            return len;
        }
        // Each step copies only finished bytes, and doubles them while they are fewer than the rest. The
        // bytes copied stay a multiple of the distance, so each step continues the repeat.
        let mut copied = 0;
        while copied < left {
            let n = (left - copied).min(dist + copied);
            out.copy_within(src..src + n, pos + copied);
            copied += n;
        }
        len
    }

    /// Keeps the last 32 KiB of the output of a call for the distances of the next calls.
    fn remember(&mut self, out: &[u8]) {
        let tail = &out[out.len().saturating_sub(WINDOW)..];
        let at = ring(self.total + (out.len() - tail.len()) as u64);
        let first = tail.len().min(WINDOW - at);
        self.history[at..at + first].copy_from_slice(&tail[..first]);
        self.history[..tail.len() - first].copy_from_slice(&tail[first..]);
        let (ring, mirror) = self.history.split_at_mut(WINDOW);
        mirror.copy_from_slice(&ring[..MIRROR]);
    }
}

/// The block loop compiled for BMI2, as libdeflate does. A shift or mask by a bit count from the input
/// is then one instruction.
#[cfg(target_arch = "x86_64")]
#[expect(unsafe_code, reason = "the BMI2 copy of the loop runs only on a CPU that has BMI2")]
mod bmi2 {
    use super::{Codes, Decoder, Flow, Reader, Refusal, main};

    /// Decodes the symbols of a block, or gives `None` if the CPU does not have BMI2 and SSSE3.
    #[inline(always)]
    pub(super) fn block<const FIXED_CODES: bool>(
        decoder: &Decoder,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
    ) -> Option<Result<Flow, Refusal>> {
        // The macro of `std` caches its detection. The kernel of the main loop also needs SSSE3, which each CPU
        // with BMI2 has.
        let bmi2 = cfg_select! {
            feature = "std" => {
                std::arch::is_x86_feature_detected!("bmi2") && std::arch::is_x86_feature_detected!("ssse3")
            }
            _ => cfg!(target_feature = "bmi2") && cfg!(target_feature = "ssse3"),
        };
        // SAFETY: the CPU has BMI2 and SSSE3.
        bmi2.then(|| unsafe { symbols::<FIXED_CODES>(decoder, r, out, pos) })
    }

    /// # Safety
    /// The CPU must support BMI2 and SSSE3.
    #[target_feature(enable = "bmi2")]
    fn symbols<const FIXED_CODES: bool>(
        decoder: &Decoder,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
    ) -> Result<Flow, Refusal> {
        decoder.symbols::<FIXED_CODES>(r, out, pos, |r, out, pos, codes| {
            main_loop::<FIXED_CODES>(decoder, r, out, pos, codes)
        })
    }

    /// The main loop with its kernel, apart from the block loop, so that its registers serve the hot loop.
    ///
    /// # Safety
    ///
    /// The CPU must support BMI2 and SSSE3.
    #[target_feature(enable = "bmi2")]
    #[inline(never)]
    fn main_loop<const FIXED_CODES: bool>(
        decoder: &Decoder,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        codes: Codes<'_>,
    ) -> Option<Result<Flow, Refusal>> {
        main::run::<FIXED_CODES, true>(decoder, r, out, pos, codes)
    }
}

/// The main loop of a block: the loop of [`Decoder::fast`] with unchecked accesses, in the structure of
/// libdeflate. An iteration starts only while [`FAST_INPUT`] bytes of input and [`ROOM`](main::ROOM) bytes
/// of output remain, so no access of the iteration needs a check. A match checks only its distance.
///
/// On little-endian AArch64, and on x86-64 with BMI2 and SSSE3, an assembly kernel is the main loop. It has
/// the refill points and the margins of the Rust loop. It consumes each entry before the test of its kind, and
/// reads both entries that can follow it before that test, so a wrong prediction of the kind does not delay
/// the next table read.
#[expect(
    unsafe_code,
    reason = "each access stays in the input or the output: an iteration starts only with `FAST_INPUT` bytes of \
              input and `ROOM` bytes of output left, a length is at most `MATCH_MAX`, and a source starts in the output"
)]
mod main {
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    use core::arch::asm;

    use super::{
        Codes, Decoder, ErrorKind, FAST_INPUT, Flow, LITLEN_BITS, MATCH_MAX, OVERRUN, Reader, Refusal, consume, low,
        value,
    };
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    use super::{DIST_MAIN_CONSUME_MAX, LINK, LITERAL, REPEAT, SPECIAL, literal};

    /// The output of one iteration: two literals, the longest match, and the overrun of its last pass.
    pub(super) const ROOM: usize = 2 + MATCH_MAX + OVERRUN - 1;

    // Each kernel masks a main-table index with these widths, and reads both tables for each entry.
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    const _: () = assert!(
        LITLEN_BITS == 11
            && super::DIST_BITS == 8
            && super::LITLEN_ENOUGH >= 1 << LITLEN_BITS
            && super::DIST_ENOUGH >= 1 << super::DIST_BITS
    );

    /// The main loop compiled for any CPU, apart from the block loop, so that its registers serve the hot loop.
    #[inline(never)]
    pub(super) fn portable<const FIXED_CODES: bool>(
        decoder: &Decoder,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        codes: Codes<'_>,
    ) -> Option<Result<Flow, Refusal>> {
        run::<FIXED_CODES, false>(decoder, r, out, pos, codes)
    }

    /// Decodes while [`FAST_INPUT`] bytes of input remain and the output holds [`ROOM`] bytes. The literal and
    /// length table must have [`LITLEN_BITS`] main bits. `None` means the end of that room, at the start of a
    /// symbol. With `BMI2`, which only a caller on a CPU with BMI2 and SSSE3 sets, x86-64 runs its kernel.
    #[inline(always)]
    pub(super) fn run<const FIXED_CODES: bool, const BMI2: bool>(
        decoder: &Decoder,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        codes: Codes<'_>,
    ) -> Option<Result<Flow, Refusal>> {
        if codes.litlen_bits != LITLEN_BITS {
            return None;
        }
        let input = r.input;
        let in_limit = input.len().checked_sub(FAST_INPUT)?;
        let out_limit = out.len().checked_sub(ROOM)?;
        let (mut b, start) = (*r, r.pos());
        if start > in_limit || *pos > out_limit {
            return None;
        }
        // One pointer for each buffer, as in libdeflate, keeps a register free for the loop.
        let inp = input.as_ptr();
        // The loop writes only through `base`, so a copy of a match behind the start of the call takes a slice
        // from it, and `base` stays valid.
        let (base, out_len) = (out.as_mut_ptr(), out.len());
        // SAFETY: each offset is at most the length of its buffer.
        let (in_end, out_end, mut ip, mut op) =
            unsafe { (inp.add(in_limit), base.add(out_limit), inp.add(start), base.add(*pos)) };
        let litlen = &codes.tables.litlen;
        let dist_table = &codes.tables.dist;
        let mask = (1 << LITLEN_BITS) - 1;
        // The bits read since 64 bits before the start of the input, as `Reader::bits` counts them. A macro
        // keeps the reader in registers: a closure call that took it would put it in memory.
        macro_rules! bits {
            () => {
                (ip.addr() - inp.addr()) * 8 + 64 - (b.n & 0xff) as usize
            };
        }
        // An iteration starts at `ip <= in_end` and refills at most twice. Each refill reads 8 bytes and
        // advances at most 7, so each read ends at most at the end of the input.
        macro_rules! refill {
            () => {{
                // SAFETY: the 8 bytes at `ip` are in the input, as above.
                let word = unsafe { ip.cast::<u64>().read_unaligned() };
                b.buf |= u64::from_le(word) << (b.n & 63);
                // SAFETY: as above, `ip` stays in the input.
                ip = unsafe { ip.add((!b.n >> 3 & 7) as usize) };
                b.n |= 56;
            }};
        }
        // An iteration starts at `op <= out_end`, so it can write `ROOM` bytes from `op`.
        #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
        macro_rules! store {
            ($at:expr, $entry:expr) => {
                // SAFETY: the byte at `op + $at` is among the `ROOM` bytes of the iteration.
                unsafe { op.add($at).write(literal($entry)) }
            };
        }
        macro_rules! advance {
            ($n:expr) => {
                // SAFETY: the `ROOM` bytes of the iteration hold the bytes that it writes.
                op = unsafe { op.add($n) }
            };
        }
        refill!();
        let mut entry = litlen[low(b.buf, mask)];
        // The refill of the kernel, as `refill!` above.
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        macro_rules! kernel_refill {
            () => {
                "   ldr {t2}, [{ip}]
                    lsl {t2}, {t2}, {n:x}
                    orr {buf}, {buf}, {t2}
                    mvn {t3:w}, {n:w}
                    ubfx {t3:w}, {t3:w}, #3, #3
                    add {ip}, {ip}, {t3}
                    orr {n:w}, {n:w}, #56"
            };
        }
        // The exits of a kernel: the end of its room, the end of the block or a symbol that no stream holds, and a
        // match whose distance needs a check. After that check and its copy, the kernel continues.
        #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
        macro_rules! kernel_exit {
            ($exit:expr, $len:expr, $dist:expr, $unit:expr) => {
                match $exit {
                    0 => break None,
                    1 => {
                        if value(entry) != 0 {
                            break Some(Err((ErrorKind::Code, bits!())));
                        }
                        b.consume_fast(entry);
                        break Some(Ok(Flow::End));
                    }
                    _ => {
                        let (len, dist, unit) = ($len, $dist, $unit);
                        let at = op.addr().wrapping_sub(base.addr());
                        if dist == 0 {
                            break Some(Err((ErrorKind::Code, bits!() - unit)));
                        }
                        if dist as u64 > decoder.total + at as u64 {
                            break Some(Err((ErrorKind::Distance, bits!() - unit)));
                        }
                        // SAFETY: `base` and `out_len` are of `out`, and no other access of `out` is live.
                        let out = unsafe { core::slice::from_raw_parts_mut(base, out_len) };
                        advance!(decoder.copy_near(out, at, dist, len));
                    }
                }
            };
        }
        // The kernel of AArch64 is the whole main loop.
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        let stop = {
            // After one literal of a fixed code, the four eight-bit literals of `fixed_literals` in one read.
            macro_rules! aarch64_group {
                () => {
                    concat!(
                        "   tbz {next:w}, #12, 33f
                            lsr {t0:w}, {buf:w}, #1
                            and {t1:w}, {buf:w}, {t0:w}
                            orr {t0:w}, {buf:w}, {t0:w}
                            orr {t0:w}, {t0:w}, {t1:w}, lsr #2
                            orn {t0:w}, {t1:w}, {t0:w}
                            tst {t0:w}, #0x01010101
                            b.ne 33f
                            rbit {t0:w}, {buf:w}
                            rev {t0:w}, {t0:w}
                            mov {t1:w}, #0x30303030
                            sub {t0:w}, {t0:w}, {t1:w}
                            str {t0:w}, [{op}], #4
                            lsr {buf}, {buf}, #32
                            sub {n:w}, {n:w}, #32
                            and {t1}, {buf}, #0x7ff
                            ldr {entry:w}, [{litlen}, {t1}, lsl #2]
",
                        kernel_refill!(),
                        "
                            b 2b
                        33:"
                    )
                };
            }
            // One step consumes an entry before the test of its kind, and looks up both entries that can follow
            // it: the next literal or length, and the distance of a length. So neither lookup waits for the
            // branch on the kind, and after a wrong prediction the entry of the right path is there. `saved`
            // keeps the bits before the consume, for the extra bits of a length and for a link.
            macro_rules! aarch64_step {
                ($entry:literal, $next:literal) => {
                    concat!(
                        "   mov {saved}, {buf}
                        lsr {buf}, {buf}, {",
                        $entry,
                        ":x}
                        sub {n:w}, {n:w}, {",
                        $entry,
                        ":w}
                        and {t1}, {buf}, #0x7ff
                        ldr {",
                        $next,
                        ":w}, [{litlen}, {t1}, lsl #2]
                        and {t1}, {buf}, #0xff
                        ldr {dist_entry:w}, [{dist_table}, {t1}, lsl #2]"
                    )
                };
            }
            macro_rules! aarch64_store {
                ($entry:literal) => {
                    concat!(
                        "   lsr {t0:w}, {",
                        $entry,
                        ":w}, #16
                        strb {t0:w}, [{op}], #1"
                    )
                };
            }
            // The kernel has one head, at 2. Each literal falls into the next step, and a length reaches the
            // match at 30 with one jump.
            macro_rules! aarch64_kernel {
                ($exit:ident, $len:ident, $dist:ident, $len_entry:ident, $dist_entry:ident $(, $group:expr)*) => {
                    asm!(
                        "   b 2f",
                        // Windows on Arm stores the length of each function, and LLVM cannot calculate it across an
                        // alignment. The kernels of XZ and Zstandard have the same attribute.
                        #[cfg(not(windows))]
                        "   .p2align 6",
                        // A length in the second entry.
                        "31:",
                        "   mov {entry:w}, {next:w}",
                        // A link, the end of the block, and a symbol that no stream holds share one test.
                        "30:",
                        "   tst {entry:w}, #0xc000",
                        "   b.ne 7f",
                        // A length: its extra bits come from the bits before the consume.
                        "20:",
                        "   lsl {t0}, {ones}, {entry:x}",
                        "   bic {t0}, {saved}, {t0}",
                        "   lsr {t1:w}, {entry:w}, #8",
                        "   lsr {t0}, {t0}, {t1}",
                        "   add {len:w}, {t0:w}, {entry:w}, lsr #16",
                        "   mov {len_entry:w}, {entry:w}",
                        "   tbnz {dist_entry:w}, #14, 9f",
                        // Refill unless the distance and the next lookup fit: fewer than 32 valid bits.
                        "   tst {n:w}, #0xe0",
                        "   b.ne 21f",
                        kernel_refill!(),
                        // A distance. A symbol that no stream holds decodes to distance 0.
                        "21:",
                        "   lsl {t0}, {ones}, {dist_entry:x}",
                        "   bic {t0}, {buf}, {t0}",
                        "   lsr {buf}, {buf}, {dist_entry:x}",
                        "   sub {n:w}, {n:w}, {dist_entry:w}",
                        "   and {t1}, {buf}, #0x7ff",
                        "   ldr {entry:w}, [{litlen}, {t1}, lsl #2]",
                        "   lsr {t1:w}, {dist_entry:w}, #8",
                        "   lsr {t0}, {t0}, {t1}",
                        "   add {dist:w}, {t0:w}, {dist_entry:w}, lsr #16",
                        kernel_refill!(),
                        // A source behind the start of the call leaves the kernel. Distance 0 passes this check
                        // and leaves at 6, with the distances below 16.
                        "   sub {t0}, {op}, {base}",
                        "   cmp {t0}, {dist}",
                        "   b.lo 92f",
                        "   sub {src}, {op}, {dist}",
                        "   add {end}, {op}, {len}",
                        "   cmp {dist}, #16",
                        "   b.lo 6f",
                        // Each chunk reads only bytes that earlier chunks wrote, because the distance is at
                        // least 16. A pass writes up to 47 bytes past the match.
                        "5:",
                        "   ldr q0, [{src}]",
                        "   str q0, [{op}]",
                        "   ldr q0, [{src}, #16]",
                        "   str q0, [{op}, #16]",
                        "   ldr q0, [{src}, #32]",
                        "   str q0, [{op}, #32]",
                        "   add {src}, {src}, #48",
                        "   add {op}, {op}, #48",
                        "   cmp {op}, {end}",
                        "   b.lo 5b",
                        "   mov {op}, {end}",
                        // The head: an iteration needs `ip <= in_end` and `op <= out_end`.
                        "2:",
                        "   cmp {ip}, {in_end}",
                        "   ccmp {op}, {out_end}, #2, ls",
                        "   b.hi 90f",
                        // Up to three literals.
                        aarch64_step!("entry", "next"),
                        "   tbz {entry:w}, #12, 30b",
                        aarch64_store!("entry"),
                        $($group,)*
                        aarch64_step!("next", "entry"),
                        "   tbz {next:w}, #12, 31b",
                        aarch64_store!("next"),
                        aarch64_step!("entry", "next"),
                        "   tbz {entry:w}, #12, 30b",
                        aarch64_store!("entry"),
                        "   mov {entry:w}, {next:w}",
                        kernel_refill!(),
                        "   b 2b",
                        // A distance below 16: one 16-byte pattern of its first bytes at each multiple of
                        // the distance. Row 0 of `SPREAD` holds the step of each distance.
                        "6:",
                        "   cbz {dist}, 92f",
                        "   ldr q0, [{src}]",
                        "   add {t0}, {spread}, {dist}, lsl #4",
                        "   ldr q1, [{t0}]",
                        "   ldrb {t1:w}, [{spread}, {dist}]",
                        "   tbl v0.16b, {{v0.16b}}, v1.16b",
                        "   add {t0}, {t1}, {t1}, lsl #1",
                        "   add {src}, {t1}, {t1}",
                        "13:",
                        "   str q0, [{op}]",
                        "   str q0, [{op}, {t1}]",
                        "   str q0, [{op}, {src}]",
                        "   add {op}, {op}, {t0}",
                        "   cmp {op}, {end}",
                        "   b.lo 13b",
                        "   mov {op}, {end}",
                        "   b 2b",
                        // A link, the end of the block, or a symbol that no stream holds: first undo the consume
                        // of the step. The end and the symbol exit unconsumed. A subtable entry holds the whole
                        // codeword.
                        "7:",
                        "   mov {buf}, {saved}",
                        "   add {n:w}, {n:w}, {entry:w}",
                        "   tbz {entry:w}, #14, 91f",
                        "   lsr {t0}, {buf}, {entry:x}",
                        "   lsr {t1:w}, {entry:w}, #8",
                        "   lsl {t1}, {ones}, {t1}",
                        "   bic {t0}, {t0}, {t1}",
                        "   add {t0:w}, {t0:w}, {entry:w}, lsr #16",
                        "   ldr {entry:w}, [{litlen}, {t0}, lsl #2]",
                        "   tbz {entry:w}, #12, 8f",
                        "   lsr {buf}, {buf}, {entry:x}",
                        "   sub {n:w}, {n:w}, {entry:w}",
                        "   lsr {t0:w}, {entry:w}, #16",
                        "   and {t1}, {buf}, #0x7ff",
                        "   ldr {entry:w}, [{litlen}, {t1}, lsl #2]",
                        "   strb {t0:w}, [{op}], #1",
                        kernel_refill!(),
                        "   b 2b",
                        // A length with a long codeword: consume it and look up its distance, as a step does.
                        "8:",
                        "   tbnz {entry:w}, #15, 91f",
                        "   mov {saved}, {buf}",
                        "   lsr {buf}, {buf}, {entry:x}",
                        "   sub {n:w}, {n:w}, {entry:w}",
                        "   and {t1}, {buf}, #0xff",
                        "   ldr {dist_entry:w}, [{dist_table}, {t1}, lsl #2]",
                        "   b 20b",
                        // A distance link refills first, as the loop below does.
                        "9:",
                        kernel_refill!(),
                        "   lsr {t0}, {buf}, {dist_entry:x}",
                        "   lsr {t1:w}, {dist_entry:w}, #8",
                        "   lsl {t1}, {ones}, {t1}",
                        "   bic {t0}, {t0}, {t1}",
                        "   add {t0:w}, {t0:w}, {dist_entry:w}, lsr #16",
                        "   ldr {dist_entry:w}, [{dist_table}, {t0}, lsl #2]",
                        "   b 21b",
                        "90:",
                        "   mov {exit}, #0",
                        "   b 99f",
                        "91:",
                        "   mov {exit}, #1",
                        "   b 99f",
                        "92:",
                        "   mov {exit}, #2",
                        "99:",
                        buf = inout(reg) b.buf,
                        n = inout(reg) b.n,
                        ip = inout(reg) ip,
                        op = inout(reg) op,
                        entry = inout(reg) entry,
                        next = out(reg) _,
                        saved = out(reg) _,
                        in_end = in(reg) in_end,
                        out_end = in(reg) out_end,
                        base = in(reg) base,
                        litlen = in(reg) litlen.as_ptr(),
                        dist_table = in(reg) dist_table.as_ptr(),
                        spread = in(reg) super::SPREAD.as_ptr(),
                        ones = in(reg) u64::MAX,
                        exit = out(reg) $exit,
                        len = out(reg) $len,
                        dist = out(reg) $dist,
                        len_entry = out(reg) $len_entry,
                        dist_entry = out(reg) $dist_entry,
                        t0 = out(reg) _,
                        t1 = out(reg) _,
                        t2 = out(reg) _,
                        t3 = out(reg) _,
                        src = out(reg) _,
                        end = out(reg) _,
                        out("v0") _,
                        out("v1") _,
                        options(nostack),
                    );
                };
            }
            loop {
                let (exit, len, dist, len_entry, dist_entry): (usize, usize, usize, u32, u32);
                // SAFETY: an iteration starts with `ip <= in_end` and `op <= out_end`, and it refills at most
                // twice, so each read of 8 bytes ends in the input and each store lies in the `ROOM` bytes from
                // `op`. A main-table index is masked below the length of its table. A subtable index lies in
                // its table, because `table::build` refuses a code whose subtables pass the end of the table.
                // A copy reads from `op - dist`, which the distance check keeps at or after `base`.
                unsafe {
                    if FIXED_CODES {
                        aarch64_kernel!(exit, len, dist, len_entry, dist_entry, aarch64_group!());
                    } else {
                        aarch64_kernel!(exit, len, dist, len_entry, dist_entry);
                    }
                }
                kernel_exit!(exit, len, dist, (consume(len_entry) + consume(dist_entry)) as usize);
            }
        };
        #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
        let stop = 'main: loop {
            // The kernel of x86-64 replaces the loop on a CPU with BMI2: it runs in the first pass and ends the loop.
            // It keeps the values that it reads least in `Context`.
            #[cfg(target_arch = "x86_64")]
            if BMI2 {
                // The fields at the offsets of the kernel template: 0, 8, 16, 24, and 32.
                #[repr(C)]
                struct Context {
                    in_end: *const u8,
                    out_end: *const u8,
                    base: *const u8,
                    spread: *const u8,
                    len_entry: u32,
                }
                let mut context = Context {
                    in_end,
                    out_end: out_end.cast_const(),
                    base: base.cast_const(),
                    spread: super::SPREAD.as_ptr().cast(),
                    len_entry: 0,
                };
                // The refill of the kernel, as `refill!` above.
                macro_rules! x86_refill {
                    () => {
                        "   mov {t1}, qword ptr [{ip}]
                            shlx {t1}, {t1}, {n:r}
                            or {buf}, {t1}
                            mov {t1:e}, {n:e}
                            not {t1:e}
                            shr {t1:e}, 3
                            and {t1:e}, 7
                            add {ip}, {t1}
                            or {n:e}, 56"
                    };
                }
                // After one literal of a fixed code, the four eight-bit literals of `fixed_literals` in one read.
                macro_rules! x86_group {
                    () => {
                        concat!(
                            "   test {next:e}, 0x1000
                            jz 35f
                            mov {t0:e}, {buf:e}
                            mov {t1:e}, {t0:e}
                            shr {t1:e}, 1
                            mov {dist:e}, {t0:e}
                            and {dist:e}, {t1:e}
                            or {t1:e}, {t0:e}
                            mov {len:e}, {dist:e}
                            shr {len:e}, 2
                            or {t1:e}, {len:e}
                            not {t1:e}
                            or {t1:e}, {dist:e}
                            test {t1:e}, 0x01010101
                            jnz 35f
                            mov {t1:e}, {t0:e}
                            shr {t1:e}, 1
                            and {t1:e}, 0x55555555
                            and {t0:e}, 0x55555555
                            add {t0:e}, {t0:e}
                            or {t0:e}, {t1:e}
                            mov {t1:e}, {t0:e}
                            shr {t1:e}, 2
                            and {t1:e}, 0x33333333
                            and {t0:e}, 0x33333333
                            shl {t0:e}, 2
                            or {t0:e}, {t1:e}
                            mov {t1:e}, {t0:e}
                            shr {t1:e}, 4
                            and {t1:e}, 0x0f0f0f0f
                            and {t0:e}, 0x0f0f0f0f
                            shl {t0:e}, 4
                            or {t0:e}, {t1:e}
                            sub {t0:e}, 0x30303030
                            mov dword ptr [{op}], {t0:e}
                            add {op}, 4
                            shr {buf}, 32
                            sub {n:e}, 32
                            mov {t1:e}, {buf:e}
                            and {t1:e}, 0x7ff
                            mov {entry:e}, dword ptr [{tables} + 4*{t1} + {LITLEN}]
",
                            x86_refill!(),
                            "
                            jmp 2b
                        35:"
                        )
                    };
                }
                // One step consumes an entry before the test of its kind, and looks up both entries that can follow
                // it: the next literal or length, and the distance of a length. So neither lookup waits for the
                // branch on the kind, and after a wrong prediction the entry of the right path is there. `t0`
                // keeps the bits before the consume, for the extra bits of a length and for a link.
                macro_rules! x86_step {
                    ($entry:literal, $next:literal) => {
                        concat!(
                            "   mov {t0}, {buf}
                            shrx {buf}, {buf}, {",
                            $entry,
                            ":r}
                            sub {n:e}, {",
                            $entry,
                            ":e}
                            mov {t1:e}, {buf:e}
                            and {t1:e}, 0x7ff
                            mov {",
                            $next,
                            ":e}, dword ptr [{tables} + 4*{t1} + {LITLEN}]
                            movzx {t1:e}, {buf:l}
                            mov {dist_entry:e}, dword ptr [{tables} + 4*{t1} + {DIST}]"
                        )
                    };
                }
                macro_rules! x86_store {
                    ($entry:literal) => {
                        concat!(
                            "   shr {",
                            $entry,
                            ":e}, 16
                            mov byte ptr [{op}], {",
                            $entry,
                            ":l}
                            add {op}, 1"
                        )
                    };
                }
                // The kernel has one head, at 2. Each literal falls into the next step, and a length reaches the
                // match at 30 with one jump.
                macro_rules! x86_kernel {
                    ($exit:ident, $len:ident, $dist:ident, $dist_entry:ident $(, $group:expr)*) => {
                            asm!(
                                "   jmp 2f",
                                "   .p2align 6",
                                // A length in the second entry.
                                "31:",
                                "   mov {entry:e}, {next:e}",
                                // A link, the end of the block, and a symbol that no stream holds share one test.
                                "30:",
                                "   test {entry:e}, 0xc000",
                                "   jnz 7f",
                                // A length: its extra bits come from the bits before the consume.
                                "20:",
                                "   bzhi {t0}, {t0}, {entry:r}",
                                "   mov dword ptr [{context} + 32], {entry:e}",
                                "   rorx {t1:e}, {entry:e}, 8",
                                "   shrx {t0}, {t0}, {t1:r}",
                                "   shr {entry:e}, 16",
                                "   lea {len:e}, [{entry:r} + {t0}]",
                                "   test {dist_entry:e}, 0x4000",
                                "   jnz 9f",
                                // Refill unless the distance and the next lookup fit: fewer than 32 valid bits.
                                "   test {n:e}, 0xe0",
                                "   jnz 21f",
                                x86_refill!(),
                                // A distance. A symbol that no stream holds decodes to distance 0.
                                "21:",
                                "   bzhi {t0}, {buf}, {dist_entry:r}",
                                "   shrx {buf}, {buf}, {dist_entry:r}",
                                "   sub {n:e}, {dist_entry:e}",
                                "   mov {t1:e}, {buf:e}",
                                "   and {t1:e}, 0x7ff",
                                "   mov {entry:e}, dword ptr [{tables} + 4*{t1} + {LITLEN}]",
                                "   rorx {t1:e}, {dist_entry:e}, 8",
                                "   shrx {t0}, {t0}, {t1:r}",
                                "   mov {dist:e}, {dist_entry:e}",
                                "   shr {dist:e}, 16",
                                "   add {dist}, {t0}",
                                x86_refill!(),
                                // A source behind the start of the call leaves the kernel. Distance 0 passes this
                                // check and leaves at 6, with the distances below 16.
                                "   mov {t0}, {op}",
                                "   sub {t0}, qword ptr [{context} + 16]",
                                "   cmp {t0}, {dist}",
                                "   jb 92f",
                                "   mov {t1}, {op}",
                                "   sub {t1}, {dist}",
                                // From here `len` is the end of the match.
                                "   add {len}, {op}",
                                "   cmp {dist}, 16",
                                "   jb 6f",
                                // Each chunk reads only bytes that earlier chunks wrote, because the distance is at
                                // least 16. A pass writes up to 47 bytes past the match.
                                "5:",
                                "   movdqu xmm0, xmmword ptr [{t1}]",
                                "   movdqu xmmword ptr [{op}], xmm0",
                                "   movdqu xmm0, xmmword ptr [{t1} + 16]",
                                "   movdqu xmmword ptr [{op} + 16], xmm0",
                                "   movdqu xmm0, xmmword ptr [{t1} + 32]",
                                "   movdqu xmmword ptr [{op} + 32], xmm0",
                                "   add {t1}, 48",
                                "   add {op}, 48",
                                "   cmp {op}, {len}",
                                "   jb 5b",
                                "   mov {op}, {len}",
                                // The head: an iteration needs `ip <= in_end` and `op <= out_end`.
                                "2:",
                                "   cmp {ip}, qword ptr [{context}]",
                                "   ja 90f",
                                "   cmp {op}, qword ptr [{context} + 8]",
                                "   ja 90f",
                                // Up to three literals.
                                x86_step!("entry", "next"),
                                "   test {entry:e}, 0x1000",
                                "   jz 30b",
                                x86_store!("entry"),
                                $($group,)*
                                x86_step!("next", "entry"),
                                "   test {next:e}, 0x1000",
                                "   jz 31b",
                                x86_store!("next"),
                                x86_step!("entry", "next"),
                                "   test {entry:e}, 0x1000",
                                "   jz 30b",
                                x86_store!("entry"),
                                "   mov {entry:e}, {next:e}",
                                x86_refill!(),
                                "   jmp 2b",
                                // A distance below 16: one 16-byte pattern of its first bytes at each multiple of
                                // the distance. Row 0 of `SPREAD` holds the step of each distance.
                                "6:",
                                "   test {dist}, {dist}",
                                "   jz 93f",
                                "   movdqu xmm0, xmmword ptr [{t1}]",
                                "   mov {t0}, qword ptr [{context} + 24]",
                                "   mov {next:r}, {dist}",
                                "   shl {next:r}, 4",
                                "   movdqu xmm1, xmmword ptr [{t0} + {next:r}]",
                                "   pshufb xmm0, xmm1",
                                "   movzx {next:e}, byte ptr [{t0} + {dist}]",
                                "   lea {dist}, [{next:r} + 2*{next:r}]",
                                "13:",
                                "   movdqu xmmword ptr [{op}], xmm0",
                                "   movdqu xmmword ptr [{op} + {next:r}], xmm0",
                                "   movdqu xmmword ptr [{op} + 2*{next:r}], xmm0",
                                "   add {op}, {dist}",
                                "   cmp {op}, {len}",
                                "   jb 13b",
                                "   mov {op}, {len}",
                                "   jmp 2b",
                                // A link, the end of the block, or a symbol that no stream holds: first undo the
                                // consume of the step. The end and the symbol exit unconsumed. A subtable entry holds
                                // the whole codeword.
                                "7:",
                                "   mov {buf}, {t0}",
                                "   add {n:e}, {entry:e}",
                                "   test {entry:e}, 0x4000",
                                "   jz 91f",
                                "   shrx {t0}, {buf}, {entry:r}",
                                "   mov {t1:e}, {entry:e}",
                                "   shr {t1:e}, 8",
                                "   and {t1:e}, 0xf",
                                "   bzhi {t0}, {t0}, {t1:r}",
                                "   mov {t1:e}, {entry:e}",
                                "   shr {t1:e}, 16",
                                "   add {t0}, {t1}",
                                "   mov {entry:e}, dword ptr [{tables} + 4*{t0} + {LITLEN}]",
                                "   test {entry:e}, 0x1000",
                                "   jz 8f",
                                "   shrx {buf}, {buf}, {entry:r}",
                                "   sub {n:e}, {entry:e}",
                                "   shr {entry:e}, 16",
                                "   mov {t1:e}, {buf:e}",
                                "   and {t1:e}, 0x7ff",
                                "   mov byte ptr [{op}], {entry:l}",
                                "   mov {entry:e}, dword ptr [{tables} + 4*{t1} + {LITLEN}]",
                                "   add {op}, 1",
                                x86_refill!(),
                                "   jmp 2b",
                                // A length with a long codeword: consume it and look up its distance, as a step does.
                                "8:",
                                "   test {entry:e}, 0x8000",
                                "   jnz 91f",
                                "   mov {t0}, {buf}",
                                "   shrx {buf}, {buf}, {entry:r}",
                                "   sub {n:e}, {entry:e}",
                                "   movzx {t1:e}, {buf:l}",
                                "   mov {dist_entry:e}, dword ptr [{tables} + 4*{t1} + {DIST}]",
                                "   jmp 20b",
                                // A distance link refills first, as the loop below does.
                                "9:",
                                x86_refill!(),
                                "   shrx {t0}, {buf}, {dist_entry:r}",
                                "   mov {t1:e}, {dist_entry:e}",
                                "   shr {t1:e}, 8",
                                "   and {t1:e}, 0xf",
                                "   bzhi {t0}, {t0}, {t1:r}",
                                "   mov {t1:e}, {dist_entry:e}",
                                "   shr {t1:e}, 16",
                                "   add {t0}, {t1}",
                                "   mov {dist_entry:e}, dword ptr [{tables} + 4*{t0} + {DIST}]",
                                "   jmp 21b",
                                "90:",
                                "   mov {t0:e}, 0",
                                "   jmp 99f",
                                "91:",
                                "   mov {t0:e}, 1",
                                "   jmp 99f",
                                // Distance 0: `len` is the length again.
                                "93:",
                                "   sub {len}, {op}",
                                "92:",
                                "   mov {t0:e}, 2",
                                "99:",
                                buf = inout(reg) b.buf,
                                n = inout(reg) b.n,
                                ip = inout(reg) ip,
                                op = inout(reg) op,
                                entry = inout(reg) entry,
                                next = out(reg) _,
                                tables = in(reg) core::ptr::from_ref(codes.tables),
                                context = in(reg) &raw mut context,
                                t0 = out(reg) $exit,
                                t1 = out(reg) _,
                                len = out(reg) $len,
                                dist = out(reg) $dist,
                                dist_entry = out(reg) $dist_entry,
                                LITLEN = const core::mem::offset_of!(super::Tables, litlen),
                                DIST = const core::mem::offset_of!(super::Tables, dist),
                                out("xmm0") _,
                                out("xmm1") _,
                                options(nostack),
                            )

                    };
                }
                let stop = loop {
                    let (exit, len, dist, dist_entry): (usize, usize, usize, u32);
                    // SAFETY: the kernel has the accesses of the loop below. An iteration starts with
                    // `ip <= in_end` and `op <= out_end`, and it refills at most twice, so each read of 8 bytes
                    // ends in the input and each store lies in the `ROOM` bytes from `op`. A main-table index is
                    // masked below the length of its table, and a subtable index lies in its table, because
                    // `table::build` refuses a code whose subtables pass the end of the table. `tables` reaches
                    // both tables. A copy reads from `op - dist`, which the distance check keeps at or after
                    // `base`. The CPU has BMI2 and SSSE3, as `BMI2` states. The fields of `context` are at the
                    // offsets that the template reads, and the kernel writes only `len_entry` of them.
                    unsafe {
                        if FIXED_CODES {
                            x86_kernel!(exit, len, dist, dist_entry, x86_group!());
                        } else {
                            x86_kernel!(exit, len, dist, dist_entry);
                        }
                    }
                    kernel_exit!(
                        exit,
                        len,
                        dist,
                        (consume(context.len_entry) + consume(dist_entry)) as usize
                    );
                };
                break 'main stop;
            }
            if ip > in_end || op > out_end {
                break None;
            }
            if entry & LITERAL != 0 {
                b.consume_fast(entry);
                store!(0, entry);
                entry = litlen[low(b.buf, mask)];
                if entry & LITERAL == 0 {
                    advance!(1);
                } else {
                    if FIXED_CODES && let Some(bytes) = b.fixed_literals() {
                        // SAFETY: bytes one through four are within the ROOM bytes of this iteration.
                        unsafe { op.add(1).cast::<[u8; 4]>().write(bytes) };
                        advance!(5);
                        b.consume_fast(32);
                        entry = litlen[low(b.buf, mask)];
                        refill!();
                        continue;
                    }
                    b.consume_fast(entry);
                    store!(1, entry);
                    entry = litlen[low(b.buf, mask)];
                    if entry & LITERAL == 0 {
                        advance!(2);
                    } else {
                        b.consume_fast(entry);
                        store!(2, entry);
                        entry = litlen[low(b.buf, mask)];
                        advance!(3);
                        refill!();
                        continue 'main;
                    }
                }
            }
            // A long codeword, the end of the block, and a symbol that no stream holds share one test.
            if entry & (LINK | SPECIAL) != 0 {
                if entry & LINK != 0 {
                    entry = litlen[b.sub(entry)];
                    if entry & LITERAL != 0 {
                        b.consume_fast(entry);
                        store!(0, entry);
                        advance!(1);
                        entry = litlen[low(b.buf, mask)];
                        refill!();
                        continue;
                    }
                }
                if entry & SPECIAL != 0 {
                    if value(entry) != 0 {
                        break Some(Err((ErrorKind::Code, bits!())));
                    }
                    b.consume_fast(entry);
                    break Some(Ok(Flow::End));
                }
            }
            let len = value(entry) as usize + b.extra(entry);
            let unit = consume(entry) as usize;
            b.consume_fast(entry);
            let mut entry_dist = dist_table[low(b.buf, (1 << super::DIST_BITS) - 1)];
            if entry_dist & LINK != 0 {
                refill!();
                entry_dist = dist_table[b.sub(entry_dist)];
            } else if (b.n & 0xff) < DIST_MAIN_CONSUME_MAX + LITLEN_BITS {
                refill!();
            }
            // A symbol that no stream holds decodes to distance 0.
            let dist = value(entry_dist) as usize + b.extra(entry_dist);
            let unit = unit + consume(entry_dist) as usize;
            b.consume_fast(entry_dist);
            entry = litlen[low(b.buf, mask)];
            refill!();
            // One check refuses distance 0 and finds a source behind the start of the call.
            // The position of `op` in the output. `op` never moves before `base`.
            let at = op.addr().wrapping_sub(base.addr());
            if at.wrapping_sub(dist) >= at {
                if dist == 0 {
                    break Some(Err((ErrorKind::Code, bits!() - unit)));
                }
                if dist as u64 > decoder.total + at as u64 {
                    break Some(Err((ErrorKind::Distance, bits!() - unit)));
                }
                // SAFETY: `base` and `out_len` are of `out`, and no other access of `out` is live.
                let out = unsafe { core::slice::from_raw_parts_mut(base, out_len) };
                advance!(decoder.copy_near(out, at, dist, len));
                continue;
            }
            // SAFETY: the source starts `dist` bytes back, in the output. The last pass of each copy ends at most
            // `OVERRUN - 1` bytes past the match, which `ROOM` holds, and the source ends before it.
            unsafe { copy(op.sub(dist), op, dist, len) };
            advance!(len);
        };
        b.rest = &input[ip.addr() - inp.addr()..];
        b.n &= 0xff;
        (*r, *pos) = (b, op.addr() - base.addr());
        stop
    }

    /// Copies a match of `len` bytes from `src` to `dst`, `dist` bytes after it, in passes that write up to
    /// `OVERRUN - 1` bytes past the match.
    ///
    /// # Safety
    /// The bytes from `src` to `len + OVERRUN - 1` bytes past `dst` must be valid for reads and writes.
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    #[inline(always)]
    unsafe fn copy(mut src: *mut u8, mut dst: *mut u8, dist: usize, len: usize) {
        // SAFETY: the end of the match is in the bytes that the caller holds.
        let end = unsafe { dst.add(len) };
        if dist >= 16 {
            // Each chunk reads only bytes that earlier chunks wrote, because the distance is at least 16.
            loop {
                // SAFETY: a pass starts before `end` and ends at most `OVERRUN - 1` bytes past it, as the caller
                // holds.
                unsafe {
                    // A `u128` needs no array on the stack, which LLVM kept as a dead store.
                    for at in [0, 16, 32] {
                        let chunk = src.add(at).cast::<u128>().read_unaligned();
                        dst.add(at).cast::<u128>().write_unaligned(chunk);
                    }
                    (src, dst) = (src.add(48), dst.add(48));
                }
                if dst >= end {
                    return;
                }
            }
        }
        // A distance below 16 repeats a pattern of its first bytes at each multiple of the distance. A pass of
        // three stores advances `3 * step`, at most 48 bytes.
        let (spread, step) = REPEAT[dist];
        let step = usize::from(step);
        // SAFETY: the 16 bytes from `src` end before `dst + 16`, as the caller holds.
        let first = u128::from_le_bytes(unsafe { src.cast::<[u8; 16]>().read_unaligned() });
        let pattern = (first & !(u128::MAX << (8 * dist))).wrapping_mul(spread).to_le_bytes();
        loop {
            // SAFETY: a pass starts before `end` and ends at most `OVERRUN - 1` bytes past it, because `step` is
            // at most 16, as the caller holds.
            unsafe {
                for at in [0, step, 2 * step] {
                    dst.add(at).cast::<[u8; 16]>().write_unaligned(pattern);
                }
                dst = dst.add(3 * step);
            }
            if dst >= end {
                return;
            }
        }
    }
}

/// The offset in the history of the byte at stream position `at`.
#[expect(clippy::cast_possible_truncation, reason = "a remainder of 32 KiB fits usize")]
const fn ring(at: u64) -> usize {
    (at % WINDOW as u64) as usize
}

/// The bits of `buf` under `mask`, as an index.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "each mask has at most 15 bits")]
const fn low(buf: u64, mask: u64) -> usize {
    (buf & mask) as usize
}

/// Copies `len` bytes from the start of `window` to `window[dist..]`, in passes of three 16-byte chunks.
/// Each chunk reads bytes that the earlier chunks wrote, because `dist` is at least 16. Each pass is the
/// first `dist + 48` bytes of the rest of the window, so its chunks have constant bounds. The last pass
/// writes up to 47 bytes past the match.
#[inline(always)]
fn chunks(mut window: &mut [u8], dist: usize, mut len: usize) {
    let span = dist + 48;
    loop {
        let pass = &mut window[..span];
        for at in [0, 16, 32] {
            let chunk = *pass[at..].first_chunk::<16>().expect("the pass holds the chunk");
            *pass[dist + at..].first_chunk_mut().expect("the pass holds the chunk") = chunk;
        }
        if len <= 48 {
            break;
        }
        len -= 48;
        window = &mut core::mem::take(&mut window)[48..];
    }
}

/// Copies `len` bytes from `source` to `target` in passes of 48 bytes. Both hold the overrun of the last
/// pass.
#[inline(always)]
fn copy_from(source: &[u8], target: &mut [u8], len: usize) {
    let mut i = 0;
    loop {
        target[i..i + 48].copy_from_slice(&source[i..i + 48]);
        i += 48;
        if i >= len {
            break;
        }
    }
}

/// For each distance below 16: the multiplier that repeats the bytes of the distance over 16 bytes, and
/// the largest multiple of the distance up to 16. The `u8` bounds the passes without overflow checks.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a multiple of the distance up to 16 fits u8"
)]
const REPEAT: [(u128, u8); 16] = {
    let mut table = [(0, 0); 16];
    let mut dist = 1;
    while dist < 16 {
        let mut at = 0;
        while at < 16 {
            table[dist].0 |= 1 << (8 * at);
            at += dist;
        }
        table[dist].1 = (16 - 16 % dist) as u8;
        dist += 1;
    }
    table
};

/// For each distance below 16, the `tbl` or `pshufb` indexes that repeat its first bytes over 16 bytes. Row 0, which no
/// distance uses, holds the step of each distance from [`REPEAT`].
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
#[expect(clippy::cast_possible_truncation, reason = "an index below 16 fits u8")]
static SPREAD: [[u8; 16]; 16] = {
    let mut table = [[0; 16]; 16];
    let mut dist = 1;
    while dist < 16 {
        let mut at = 0;
        while at < 16 {
            table[dist][at] = (at % dist) as u8;
            at += 1;
        }
        table[0][dist] = REPEAT[dist].1;
        dist += 1;
    }
    table
};

/// Copies `len` bytes from the start of `window` to `window[dist..]` for a distance below 16. The match
/// repeats the first `dist` bytes, so one 16-byte pattern of them goes to each multiple of the distance,
/// and no store waits for an earlier one. One slice holds each pass of three stores, and the last pass
/// writes up to 47 bytes past the match.
#[inline(always)]
fn repeat(window: &mut [u8], dist: usize, len: usize) {
    let (spread, step) = REPEAT[dist];
    let step = usize::from(step);
    let first: [u8; 16] = window[..16].try_into().expect("the window holds 16 bytes");
    let pattern = (u128::from_le_bytes(first) & !(u128::MAX << (8 * dist)))
        .wrapping_mul(spread)
        .to_le_bytes();
    let mut rest = &mut window[dist..];
    let mut len = len;
    loop {
        let pass = &mut rest[..2 * step + 16];
        for at in [0, step, 2 * step] {
            *pass[at..].first_chunk_mut().expect("the pass holds the pattern") = pattern;
        }
        if len <= 3 * step {
            break;
        }
        len -= 3 * step;
        rest = &mut core::mem::take(&mut rest)[3 * step..];
    }
}
