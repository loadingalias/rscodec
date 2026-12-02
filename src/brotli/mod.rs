//! Brotli ([RFC 7932](https://www.rfc-editor.org/rfc/rfc7932.html)) decoding into caller-owned buffers.
//!
//! The caller lends the [`Decoder`] its table arena and its window, and owns the decoder itself, about 40 KiB.
//! Decoding allocates nothing. Each call counts the bytes that it writes against the work limit of the call.

mod prefix;
mod tables;

use core::fmt;

use prefix::{CodeReader, TABLE_COMMAND, TABLE_COUNTS, TABLE_DISTANCE, TABLE_LITERAL, TABLE_MAP, TABLE_TYPES, lookup};
use tables::{BLOCK_COUNT, COMMAND_CELLS, CONTEXT, COPY, DICTIONARY, DOFFSET, INSERT, NDBITS, TRANSFORMS, WORD_MAX};

use crate::stream::{Progress, Status};

/// The table entries that the largest meta-block needs: 256 codes of literals, of commands, and of distances.
/// A smaller arena serves each meta-block whose codes fit it.
pub const TABLES_MAX: usize = 256 * (TABLE_LITERAL + TABLE_COMMAND + TABLE_DISTANCE);

/// The largest window of RFC 7932, `(1 << 24) - 16` bytes.
pub const WINDOW_MAX: usize = (1 << 24) - 16;

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The window of the stream is larger than the window that the caller lent to [`Decoder::decode`]. The
    /// decoder refuses at the stream header, before it writes a table.
    Window,
    /// A header field breaks RFC 7932: a reserved value, a padding bit that is not zero, or a length with
    /// a needless last byte or nibble.
    Header,
    /// A prefix code is not complete, repeats past its alphabet, or gives a symbol twice or past its alphabet.
    /// A context map run that passes the end of its map is a [`ErrorKind::Header`].
    CodeLengths,
    /// An insert, a copy, or a dictionary word passes the end of its meta-block.
    Length,
    /// A distance is zero or negative, or a dictionary reference names no word.
    Distance,
    /// The codes of a meta-block need more table entries than the arena holds. The decoder refuses before it
    /// writes the table that does not fit.
    Workspace,
    /// The call passed its work limit: the bytes that it writes to the output, the tables, and the context maps.
    Work,
    /// The buffer of [`Decoder::decode_at`] does not continue the stream: `at` is not where the last call
    /// left it, or the stream started with [`Decoder::decode`]. The call changes nothing, so a call with
    /// the right buffer continues. The offset is the next byte to read.
    Buffer,
}

/// A refusal: its cause and the offset in the stream of the unit that holds it. After a refusal, each call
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

    /// The offset in the stream of the byte that holds the first bit of the unit with the cause. A unit is
    /// one header field, one prefix code length, one block switch, or one symbol with its extra bits.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.kind {
            ErrorKind::Window => "a window larger than the lent window",
            ErrorKind::Header => "a header field that RFC 7932 forbids",
            ErrorKind::CodeLengths => "code lengths that give no prefix code",
            ErrorKind::Length => "a length past the end of its meta-block",
            ErrorKind::Distance => "a distance that names no byte and no word",
            ErrorKind::Workspace => "codes larger than the table arena",
            ErrorKind::Work => "more work than the limit of the call",
            ErrorKind::Buffer => "a buffer that does not continue it",
        };
        write!(f, "Brotli stream has {cause} at byte {}", self.offset)
    }
}

impl core::error::Error for Error {}

/// The input ends inside a unit, or the unit holds a refusal.
pub(crate) enum Stop {
    Input,
    Refuse(ErrorKind),
    /// A refusal of the fast path, with the bit of the stream that starts its unit.
    At(ErrorKind, u64),
}

impl From<ErrorKind> for Stop {
    fn from(kind: ErrorKind) -> Self {
        Self::Refuse(kind)
    }
}

/// A refusal and the bit of the stream that starts its unit.
type Refusal = (ErrorKind, u64);

/// The bits of the input of one call, after the bits that the last call kept.
pub(crate) struct Reader<'i> {
    input: &'i [u8],
    rest: &'i [u8],
    buf: u64,
    /// The valid bits of `buf`, at most 64. Bits above them are zero.
    n: u32,
    /// The bits read since the start of the stream.
    bits: u64,
}

const fn mask(bits: u32) -> u64 {
    (1 << bits) - 1
}

impl Reader<'_> {
    /// Gives at least 57 valid bits while the input lasts. No unit holds more.
    fn refill(&mut self) {
        while self.n <= 56
            && let Some((&byte, rest)) = self.rest.split_first()
        {
            self.buf |= u64::from(byte) << self.n;
            self.rest = rest;
            self.n += 8;
        }
    }

    /// The next `bits` bits, or [`Stop::Input`] when the input ended before them. After a refill, a unit of at
    /// most 57 bits stops only at the end of the input.
    fn peek(&self, bits: u32) -> Result<u64, Stop> {
        if bits > self.n {
            return Err(Stop::Input);
        }
        Ok(self.buf & mask(bits))
    }

    /// The next `bits` bits, with zeros past the valid bits.
    const fn peek_some(&self, bits: u32) -> u64 {
        self.buf & mask(bits)
    }

    fn consume(&mut self, bits: u32) {
        self.buf >>= bits;
        self.n -= bits;
        self.bits += u64::from(bits);
    }

    /// One field of `bits` bits as one unit.
    fn read(&mut self, bits: u32) -> Result<u32, Stop> {
        self.refill();
        let value = self.peek(bits)?;
        self.consume(bits);
        #[expect(clippy::cast_possible_truncation, reason = "a field has at most 24 bits")]
        Ok(value as u32)
    }

    /// The bytes of the input read so far.
    const fn pos(&self) -> usize {
        self.input.len() - self.rest.len()
    }

    /// Skips the bits up to the next byte boundary of the stream, which must be zero. The bits of the
    /// current byte are in the buffer.
    fn align(&mut self) -> Result<(), Stop> {
        let pad = ((8 - self.bits % 8) % 8) as u32;
        if self.peek(pad)? != 0 {
            return Err(Stop::Refuse(ErrorKind::Header));
        }
        self.consume(pad);
        Ok(())
    }

    /// The next whole byte, from the buffer or the input.
    fn byte(&mut self) -> Option<u8> {
        if self.n >= 8 {
            let byte = (self.buf & 0xff) as u8;
            self.consume(8);
            return Some(byte);
        }
        let (&byte, rest) = self.rest.split_first()?;
        self.rest = rest;
        self.bits += 8;
        Some(byte)
    }
}

/// The literal, insert-and-copy, and distance block categories.
const LITERAL: usize = 0;
const COMMAND: usize = 1;
const DISTANCE: usize = 2;

/// The block types of one category, RFC 7932 Section 6.
struct Category {
    types: u32,
    current: u32,
    previous: u32,
    /// The commands, literals, or distances left in the current block.
    left: u32,
    type_table: [u32; TABLE_TYPES],
    count_table: [u32; TABLE_COUNTS],
}

impl Category {
    const EMPTY: Self = Self {
        types: 1,
        current: 0,
        previous: 1,
        left: u32::MAX,
        type_table: [0; TABLE_TYPES],
        count_table: [0; TABLE_COUNTS],
    };
}

/// The next unit of the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Stream,
    Header,
    Metadata(u32),
    Uncompressed,
    /// The block type count of a category.
    Types(usize),
    TypeCode(usize),
    CountCode(usize),
    FirstCount(usize),
    Postfix,
    Modes(u32),
    /// The tree count of the literal or the distance context map.
    Trees(usize),
    MapCode(usize),
    Map(usize, usize),
    Imtf(usize),
    /// The code of one tree of the literals, the commands, or the distances.
    Code(usize, u32),
    Command,
    Extra,
    Literals,
    Distance,
    Copy,
    Word,
    End,
    Done,
}

/// The input that the fast path takes before it leaves: one refill of 8 bytes, twice.
const FAST_INPUT: usize = 16;

/// The bits of a block switch: a type code, a count code, and 24 extra bits.
const SWITCH_BITS: u32 = 15 + 15 + 24;

/// The work of a byte written to the arena: one table entry.
const ENTRY_WORK: usize = 4;

/// A Brotli decoder for one stream at a time.
///
/// Call [`decode`](Self::decode) until it gives [`Status::Done`]. One call with the whole input and an output
/// for all of it decodes the stream at once. A session can split the input and the output anywhere, also into
/// single bytes, and gives the same bytes. A caller that keeps the output in one buffer can call
/// [`decode_at`](Self::decode_at) instead, which reads each copy from that buffer and needs no window.
pub struct Decoder<T, W> {
    tables: T,
    window: W,
    /// The next byte of the window to write, for [`Decoder::decode`].
    ring: usize,
    step: Step,
    buf: u64,
    n: u32,
    bits: u64,
    /// The bytes written since the start of the stream.
    total: u64,
    window_size: usize,
    failed: Option<Error>,
    /// The bytes that the stream fills in the buffer of [`Decoder::decode_at`], or `None` for a stream of
    /// [`Decoder::decode`].
    filled: Option<usize>,
    /// The work left in the call.
    work: usize,
    last: bool,
    /// The bytes left in the meta-block.
    left: u32,
    cats: [Category; 3],
    postfix: u32,
    direct: u32,
    distance_alphabet: u32,
    modes: [u8; 256],
    trees: [u32; 2],
    rle: u32,
    map_l: [u8; 64 * 256],
    map_d: [u8; 4 * 256],
    map_table: [u32; TABLE_MAP],
    reader: CodeReader,
    /// The arena offset of each code of the literals, the commands, and the distances.
    offsets: [[u32; 256]; 3],
    used: usize,
    /// The command: insert length and copy length, or the parts of its symbol before its extra bits.
    insert: u32,
    copy: u32,
    insert_code: u32,
    copy_code: u32,
    implicit: bool,
    distance: usize,
    word: [u8; WORD_MAX],
    word_len: usize,
    word_at: usize,
    last_distances: [u32; 4],
    p1: u8,
    p2: u8,
    /// The arena offset of the literal code of each context ID in the current literal block, and its mode.
    literal_codes: [u32; 64],
    literal_mode: usize,
}

impl<T, W> fmt::Debug for Decoder<T, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("read_bits", &self.bits)
            .field("written", &self.total)
            .field("step", &self.step)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl<T, W> Decoder<T, W>
where
    T: AsRef<[u32]> + AsMut<[u32]>,
    W: AsRef<[u8]> + AsMut<[u8]>,
{
    /// A decoder with a table arena of any size and a window, each owned or borrowed: a `Vec`, a boxed slice,
    /// an array, or `&mut` of one. [`TABLES_MAX`] entries serve each stream. The window of
    /// [`decode`](Self::decode) must hold the window of the stream, at most [`WINDOW_MAX`] bytes. A decoder
    /// that only calls [`decode_at`](Self::decode_at) can take an empty window.
    #[must_use]
    pub const fn new(tables: T, window: W) -> Self {
        Self {
            tables,
            window,
            ring: 0,
            step: Step::Stream,
            buf: 0,
            n: 0,
            bits: 0,
            total: 0,
            window_size: 0,
            failed: None,
            filled: None,
            work: 0,
            last: false,
            left: 0,
            cats: [Category::EMPTY, Category::EMPTY, Category::EMPTY],
            postfix: 0,
            direct: 0,
            distance_alphabet: 0,
            modes: [0; 256],
            trees: [1, 1],
            rle: 0,
            map_l: [0; 64 * 256],
            map_d: [0; 4 * 256],
            map_table: [0; TABLE_MAP],
            reader: CodeReader::EMPTY,
            offsets: [[0; 256]; 3],
            used: 0,
            insert: 0,
            copy: 0,
            insert_code: 0,
            copy_code: 0,
            implicit: false,
            distance: 0,
            word: [0; WORD_MAX],
            word_len: 0,
            word_at: 0,
            last_distances: [4, 11, 15, 16],
            p1: 0,
            p2: 0,
            literal_codes: [0; 64],
            literal_mode: 0,
        }
    }

    /// Returns to the start of a stream. The decoder keeps its arena and its window.
    pub const fn reset(&mut self) {
        self.ring = 0;
        self.step = Step::Stream;
        self.buf = 0;
        self.n = 0;
        self.bits = 0;
        self.total = 0;
        self.window_size = 0;
        self.failed = None;
        self.filled = None;
        self.last_distances = [4, 11, 15, 16];
        self.p1 = 0;
        self.p2 = 0;
    }

    /// Decodes the stream from `input` into `output`, and writes at most `work` bytes: output bytes, table
    /// entries of 4 bytes, and context map bytes. A meta-block header of a few bytes can build MiB of tables,
    /// so the lengths of the input and the output alone do not bound the work.
    ///
    /// A call that gives [`Status::Input`] read all of its input. A call that gives [`Status::Output`] or
    /// [`Status::Done`] can leave input unread: after `Done`, the bytes that follow the stream.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 7932, its window is larger than the lent window, its codes do not fit the arena,
    /// or the call passed `work`. The output of the stream is then incomplete.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8], work: usize) -> Result<Progress, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.filled.is_some() {
            return Err(self.buffer_error());
        }
        let mut r = self.reader(input);
        let mut pos = 0;
        self.work = work;
        let result = self.run(&mut r, output, &mut pos);
        if result.is_ok() {
            self.remember(&output[..pos]);
        }
        self.settle(r, result, pos)
    }

    /// Decodes the stream from `input` into `buf` from `at`, and reads each copy from `buf`, so the stream
    /// needs no window. A caller that keeps the output in one buffer saves the copy into the window that each
    /// call of [`decode`](Self::decode) makes.
    ///
    /// The first call of a stream gives `at = 0`. Each later call gives the `at` of the last call plus the
    /// bytes that it wrote, so `buf[..at]` holds the output so far, or its last window after
    /// [`slide`](Self::slide). The output of a call is `buf[at..at + written]`. [`Status::Output`] means a full
    /// buffer: call [`slide`](Self::slide), then call again. `work` limits the call as for `decode`.
    ///
    /// # Errors
    ///
    /// The stream breaks RFC 7932, its codes do not fit the arena, or the call passed `work`, as for
    /// [`decode`](Self::decode). Or `at` and `buf` do not continue the stream, which [`ErrorKind::Buffer`]
    /// gives without a change.
    pub fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize, work: usize) -> Result<Progress, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let expected = match self.filled {
            Some(filled) => Some(filled),
            None if self.step == Step::Stream && self.bits == 0 => Some(0),
            None => None,
        };
        if expected != Some(at) || at > buf.len() {
            return Err(self.buffer_error());
        }
        self.filled = Some(at);
        let mut r = self.reader(input);
        let mut pos = at;
        self.work = work;
        let result = self.run(&mut r, buf, &mut pos);
        let progress = self.settle(r, result, pos - at)?;
        self.filled = Some(pos);
        Ok(progress)
    }

    /// Makes room in the full buffer of [`decode_at`](Self::decode_at): moves the last window of the output to
    /// the front, and gives the `at` of the next call. While the output is at most one window, it moves
    /// nothing, so a buffer needs room past the window of its stream.
    pub fn slide(&mut self, buf: &mut [u8]) -> usize {
        let Some(at) = self.filled else { return 0 };
        let keep = self.window_size;
        if keep == 0 || at <= keep || at > buf.len() {
            return at;
        }
        buf.copy_within(at - keep..at, 0);
        self.filled = Some(keep);
        keep
    }

    const fn reader<'i>(&self, input: &'i [u8]) -> Reader<'i> {
        Reader {
            input,
            rest: input,
            buf: self.buf,
            n: self.n,
            bits: self.bits,
        }
    }

    const fn buffer_error(&self) -> Error {
        Error {
            kind: ErrorKind::Buffer,
            offset: (self.bits + self.n as u64) / 8,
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
                if status != Status::Input {
                    let back = (r.n / 8).min(u32::try_from(r.pos()).unwrap_or(u32::MAX));
                    r.rest = &r.input[r.pos() - back as usize..];
                    r.n -= back * 8;
                    r.buf &= mask(r.n);
                }
                self.buf = r.buf;
                self.n = r.n;
                self.bits = r.bits;
                Ok(Progress {
                    read: r.pos(),
                    written,
                    status,
                })
            }
            Err((kind, at)) => {
                let error = Error { kind, offset: at / 8 };
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    /// Appends the output of a call of [`Decoder::decode`] to the window.
    fn remember(&mut self, bytes: &[u8]) {
        let window = self.window.as_mut();
        let len = window.len();
        if len == 0 || bytes.is_empty() {
            return;
        }
        let kept = bytes.len().min(len);
        let start = (self.ring + (bytes.len() - kept)) % len;
        let bytes = &bytes[bytes.len() - kept..];
        let first = (len - start).min(kept);
        window[start..start + first].copy_from_slice(&bytes[..first]);
        window[..kept - first].copy_from_slice(&bytes[first..]);
        self.ring = (start + kept) % len;
    }

    /// Takes `bytes` of the work of the call.
    const fn charge(&mut self, bytes: usize) -> Result<(), Stop> {
        if bytes > self.work {
            return Err(Stop::Refuse(ErrorKind::Work));
        }
        self.work -= bytes;
        Ok(())
    }

    /// Writes one byte of the meta-block. The caller checked the room in `out`.
    fn put(&mut self, out: &mut [u8], pos: &mut usize, byte: u8) -> Result<(), Stop> {
        self.charge(1)?;
        out[*pos] = byte;
        *pos += 1;
        self.p2 = self.p1;
        self.p1 = byte;
        self.total += 1;
        self.left -= 1;
        Ok(())
    }

    fn run(&mut self, r: &mut Reader<'_>, out: &mut [u8], pos: &mut usize) -> Result<Status, Refusal> {
        loop {
            let start = r.bits;
            match self.step(r, out, pos) {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {}
                Err(Stop::Input) => return Ok(Status::Input),
                Err(Stop::Refuse(kind)) => return Err((kind, start)),
                Err(Stop::At(kind, bits)) => return Err((kind, bits)),
            }
        }
    }

    /// Decodes one unit. Gives the status that ends the call, or `None` to go on.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm for each unit of RFC 7932 keeps the format in one place"
    )]
    fn step(&mut self, r: &mut Reader<'_>, out: &mut [u8], pos: &mut usize) -> Result<Option<Status>, Stop> {
        match self.step {
            Step::Stream => {
                r.refill();
                let bits = r.peek_some(7);
                let (len, wbits) = if bits & 1 == 0 {
                    (1, 16)
                } else if bits >> 1 & 7 != 0 {
                    (4, 17 + (bits >> 1 & 7))
                } else if bits >> 4 & 7 == 1 {
                    // 0010001 is the large window of RFC 9841, which this decoder does not take.
                    r.peek(7)?;
                    return Err(Stop::Refuse(ErrorKind::Header));
                } else if bits >> 4 & 7 != 0 {
                    (7, 8 + (bits >> 4 & 7))
                } else {
                    (7, 17)
                };
                r.peek(len)?;
                let size = (1usize << wbits) - 16;
                if self.filled.is_none() && size > self.window.as_ref().len() {
                    return Err(Stop::Refuse(ErrorKind::Window));
                }
                r.consume(len);
                self.window_size = size;
                self.step = Step::Header;
            }
            Step::Header => self.header(r)?,
            Step::Metadata(left) => {
                let mut left = left;
                while left > 0 {
                    if r.byte().is_none() {
                        self.step = Step::Metadata(left);
                        return Err(Stop::Input);
                    }
                    left -= 1;
                }
                self.end_meta_block();
            }
            Step::Uncompressed => {
                while self.left > 0 {
                    if *pos == out.len() {
                        return Ok(Some(Status::Output));
                    }
                    let Some(byte) = r.byte() else {
                        return Err(Stop::Input);
                    };
                    self.put(out, pos, byte)?;
                }
                self.end_meta_block();
            }
            Step::Types(cat) => {
                let types = read_count(r)?;
                let category = &mut self.cats[cat];
                category.types = types;
                category.current = 0;
                category.previous = 1;
                category.left = u32::MAX;
                if types >= 2 {
                    self.reader.start(types + 2);
                    self.step = Step::TypeCode(cat);
                } else {
                    self.next_category(cat);
                }
            }
            Step::TypeCode(cat) => {
                self.reader.read(r)?;
                let size = self.reader.code.prepare();
                self.charge(size * ENTRY_WORK)?;
                self.reader.code.build(&mut self.cats[cat].type_table);
                self.reader.start(26);
                self.step = Step::CountCode(cat);
            }
            Step::CountCode(cat) => {
                self.reader.read(r)?;
                let size = self.reader.code.prepare();
                self.charge(size * ENTRY_WORK)?;
                self.reader.code.build(&mut self.cats[cat].count_table);
                self.step = Step::FirstCount(cat);
            }
            Step::FirstCount(cat) => {
                r.refill();
                let found = lookup(&self.cats[cat].count_table, r.buf);
                let len = found & 0xff;
                let (base, extra) = BLOCK_COUNT[(found >> 16) as usize];
                #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 24")]
                let value = (r.peek(len + extra)? >> len) as u32;
                r.consume(len + extra);
                self.cats[cat].left = base + value;
                self.next_category(cat);
            }
            Step::Postfix => {
                let bits = r.read(6)?;
                self.postfix = bits & 3;
                self.direct = (bits >> 2) << self.postfix;
                self.distance_alphabet = 16 + self.direct + (48 << self.postfix);
                self.step = Step::Modes(0);
            }
            Step::Modes(at) => {
                let mut at = at;
                while at < self.cats[LITERAL].types {
                    let Ok(mode) = r.read(2) else {
                        self.step = Step::Modes(at);
                        return Err(Stop::Input);
                    };
                    #[expect(clippy::cast_possible_truncation, reason = "a mode has 2 bits")]
                    let mode = mode as u8;
                    self.modes[at as usize] = mode;
                    at += 1;
                }
                self.step = Step::Trees(0);
            }
            Step::Trees(map) => {
                let trees = read_count(r)?;
                self.trees[map] = trees;
                if trees >= 2 {
                    self.step = Step::MapCode(map);
                    self.rle = u32::MAX;
                } else {
                    let size = self.map_size(map);
                    self.charge(size)?;
                    self.map_mut(map)[..size].fill(0);
                    self.after_map(map);
                }
            }
            Step::MapCode(map) => {
                if self.rle == u32::MAX {
                    r.refill();
                    let bits = r.peek(1)?;
                    let rle = if bits == 0 {
                        r.consume(1);
                        0
                    } else {
                        #[expect(clippy::cast_possible_truncation, reason = "the field has 4 bits")]
                        let rle = (r.peek(5)? >> 1) as u32 + 1;
                        r.consume(5);
                        rle
                    };
                    self.rle = rle;
                    self.reader.start(self.trees[map] + rle);
                }
                self.reader.read(r)?;
                let size = self.reader.code.prepare();
                self.charge(size * ENTRY_WORK)?;
                self.reader.code.build(&mut self.map_table);
                self.step = Step::Map(map, 0);
            }
            Step::Map(map, at) => {
                let size = self.map_size(map);
                let mut at = at;
                while at < size {
                    r.refill();
                    let found = lookup(&self.map_table, r.buf);
                    let len = found & 0xff;
                    let sym = found >> 16;
                    if sym == 0 || sym > self.rle {
                        if r.peek(len).is_err() {
                            self.step = Step::Map(map, at);
                            return Err(Stop::Input);
                        }
                        r.consume(len);
                        self.charge(1)?;
                        #[expect(clippy::cast_possible_truncation, reason = "a tree index is below 256")]
                        let value = sym.saturating_sub(self.rle) as u8;
                        self.map_mut(map)[at] = value;
                        at += 1;
                    } else {
                        let Ok(bits) = r.peek(len + sym) else {
                            self.step = Step::Map(map, at);
                            return Err(Stop::Input);
                        };
                        #[expect(clippy::cast_possible_truncation, reason = "the run has at most 2^17 zeros")]
                        let run = ((1 << sym) + (bits >> len)) as usize;
                        if at + run > size {
                            return Err(Stop::Refuse(ErrorKind::Header));
                        }
                        r.consume(len + sym);
                        self.charge(run)?;
                        self.map_mut(map)[at..at + run].fill(0);
                        at += run;
                    }
                }
                self.step = Step::Imtf(map);
            }
            Step::Imtf(map) => {
                if r.read(1)? == 1 {
                    let size = self.map_size(map);
                    self.charge(size)?;
                    inverse_move_to_front(&mut self.map_mut(map)[..size]);
                }
                self.after_map(map);
            }
            Step::Code(group, at) => {
                self.reader.read(r)?;
                let size = self.reader.code.prepare();
                if size > self.tables.as_ref().len() - self.used {
                    return Err(Stop::Refuse(ErrorKind::Workspace));
                }
                self.charge(size * ENTRY_WORK)?;
                self.reader.code.build(&mut self.tables.as_mut()[self.used..]);
                #[expect(clippy::cast_possible_truncation, reason = "an arena offset fits u32 on each target")]
                let offset = self.used as u32;
                self.offsets[group][at as usize] = offset;
                self.used += size;
                self.next_code(group, at + 1);
            }
            Step::Command => {
                if r.rest.len() >= FAST_INPUT && *pos < out.len() && self.work > 0 {
                    self.fast(r, out, pos)?;
                    return Ok(None);
                }
                if self.cats[COMMAND].left == 0 {
                    self.switch(r, COMMAND)?;
                }
                r.refill();
                let table =
                    &self.tables.as_ref()[self.offsets[COMMAND][self.cats[COMMAND].current as usize] as usize..];
                let found = lookup(table, r.buf);
                let len = found & 0xff;
                r.peek(len)?;
                r.consume(len);
                self.cats[COMMAND].left -= 1;
                let sym = found >> 16;
                let (insert, copy, implicit) = COMMAND_CELLS[(sym >> 6) as usize];
                self.insert_code = u32::from(insert) + (sym >> 3 & 7);
                self.copy_code = u32::from(copy) + (sym & 7);
                self.implicit = implicit;
                self.step = Step::Extra;
            }
            Step::Extra => {
                let (insert_base, insert_bits) = INSERT[self.insert_code as usize];
                let (copy_base, copy_bits) = COPY[self.copy_code as usize];
                r.refill();
                let bits = r.peek(insert_bits + copy_bits)?;
                #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
                let (insert_extra, copy_extra) = ((bits & mask(insert_bits)) as u32, (bits >> insert_bits) as u32);
                let insert = insert_base + insert_extra;
                if insert > self.left {
                    return Err(Stop::Refuse(ErrorKind::Length));
                }
                r.consume(insert_bits + copy_bits);
                self.insert = insert;
                self.copy = copy_base + copy_extra;
                self.step = Step::Literals;
            }
            Step::Literals => {
                while self.insert > 0 {
                    if *pos == out.len() {
                        return Ok(Some(Status::Output));
                    }
                    if self.cats[LITERAL].left == 0 {
                        self.switch(r, LITERAL)?;
                        self.literal_block();
                    }
                    let context = &CONTEXT[self.literal_mode];
                    let id = context[0][usize::from(self.p1)] | context[1][usize::from(self.p2)];
                    r.refill();
                    let offset = self.literal_codes[usize::from(id)] as usize;
                    let found = lookup(&self.tables.as_ref()[offset..], r.buf);
                    let len = found & 0xff;
                    r.peek(len)?;
                    r.consume(len);
                    self.cats[LITERAL].left -= 1;
                    #[expect(clippy::cast_possible_truncation, reason = "a literal is below 256")]
                    let byte = (found >> 16) as u8;
                    self.put(out, pos, byte)?;
                    self.insert -= 1;
                }
                if self.left == 0 {
                    self.end_meta_block();
                } else {
                    self.step = Step::Distance;
                }
            }
            Step::Distance => {
                let distance = if self.implicit {
                    self.last_distances[0]
                } else {
                    if self.cats[DISTANCE].left == 0 {
                        self.switch(r, DISTANCE)?;
                    }
                    let context = (self.copy.min(5) - 2) as usize;
                    let tree = self.map_d[4 * self.cats[DISTANCE].current as usize + context];
                    r.refill();
                    let offset = self.offsets[DISTANCE][usize::from(tree)] as usize;
                    let found = lookup(&self.tables.as_ref()[offset..], r.buf);
                    let len = found & 0xff;
                    let code = found >> 16;
                    let extra_bits = distance_bits(code, self.postfix, self.direct);
                    let bits = r.peek(len + extra_bits)?;
                    #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 24")]
                    let extra = (bits >> len) as u32;
                    let distance = distance_of(code, extra, self.postfix, self.direct, &self.last_distances)
                        .ok_or(Stop::Refuse(ErrorKind::Distance))?;
                    r.consume(len + extra_bits);
                    self.cats[DISTANCE].left -= 1;
                    if code != 0 && u64::from(distance) <= self.max_distance() {
                        self.last_distances = [
                            distance,
                            self.last_distances[0],
                            self.last_distances[1],
                            self.last_distances[2],
                        ];
                    }
                    distance
                };
                self.start_copy(distance)?;
            }
            Step::Copy => {
                let len = (self.copy as usize).min(out.len() - *pos);
                self.charge(len)?;
                copy_match(out, *pos, self.distance, len, self.window.as_ref(), self.ring);
                *pos += len;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a copy fits its meta-block, at most 2^24 bytes"
                )]
                let copied = len as u32;
                self.copy -= copied;
                self.left -= copied;
                self.total += len as u64;
                if len >= 2 {
                    (self.p1, self.p2) = (out[*pos - 1], out[*pos - 2]);
                } else if len == 1 {
                    (self.p1, self.p2) = (out[*pos - 1], self.p1);
                }
                if self.copy > 0 {
                    return Ok(Some(Status::Output));
                }
                self.after_command();
            }
            Step::Word => {
                while self.word_at < self.word_len {
                    if *pos == out.len() {
                        return Ok(Some(Status::Output));
                    }
                    let byte = self.word[self.word_at];
                    self.put(out, pos, byte)?;
                    self.word_at += 1;
                }
                self.after_command();
            }
            Step::End => {
                r.refill();
                r.align()?;
                self.step = Step::Done;
            }
            Step::Done => return Ok(Some(Status::Done)),
        }
        Ok(None)
    }

    /// The arena offsets of the literal codes of the current literal block, for each context ID.
    fn literal_block(&mut self) {
        let block = self.cats[LITERAL].current as usize;
        self.literal_mode = usize::from(self.modes[block]);
        for (code, &tree) in self
            .literal_codes
            .iter_mut()
            .zip(&self.map_l[64 * block..64 * block + 64])
        {
            *code = self.offsets[LITERAL][usize::from(tree)];
        }
    }

    /// Decodes whole commands while 8 bytes of input remain and the output and the work have room. Leaves at a
    /// unit boundary with the step that continues there, so the checked steps go on from the same state.
    fn fast(&mut self, r: &mut Reader<'_>, out: &mut [u8], pos: &mut usize) -> Result<(), Stop> {
        let end = out.len().min(pos.saturating_add(self.work));
        let start = *pos;
        let result = self.fast_commands(r, out, pos, end);
        self.work -= *pos - start;
        result
    }

    /// The commands of the fast path, with each hot value in a local value. A rare block switch, distance, or
    /// word goes through a helper of plain values, so no value of the loop needs to live in memory.
    #[inline(never)]
    #[expect(
        clippy::too_many_lines,
        reason = "one loop keeps the hot values of a command in registers"
    )]
    fn fast_commands(&mut self, r: &mut Reader<'_>, out: &mut [u8], pos: &mut usize, end: usize) -> Result<(), Stop> {
        let Self {
            tables,
            window: history,
            ring,
            cats,
            map_d,
            map_l,
            modes,
            offsets,
            literal_codes,
            literal_mode,
            last_distances,
            left: meta_left,
            total,
            p1,
            p2,
            step,
            insert: insert_state,
            copy: copy_state,
            insert_code: insert_code_state,
            copy_code: copy_code_state,
            implicit: implicit_state,
            distance: distance_state,
            word,
            word_len,
            word_at,
            window_size,
            postfix,
            direct,
            ..
        } = self;
        let tables: &[u32] = (*tables).as_ref();
        let (postfix, direct, window) = (*postfix, *direct, *window_size as u64);
        let (mut buf, mut n, mut rest) = (r.buf, r.n, r.rest);
        let (rest_start, n_start, bits_start) = (rest.len(), n, r.bits);
        let mut at = *pos;
        let (mut last, mut before) = (*p1, *p2);
        let mut left = *meta_left;
        let mut written = *total;
        let mut distances = *last_distances;
        let mut codes = *literal_codes;
        let mut mode = *literal_mode;
        let mut command_table = offsets[COMMAND][cats[COMMAND].current as usize] as usize;
        let mut mark;

        // Gives `$bits` valid bits from the next 8 bytes, or leaves the loop with `$exit`.
        macro_rules! ensure {
            ($label:lifetime, $bits:expr) => {
                ensure!($label, $bits, ())
            };
            ($label:lifetime, $bits:expr, $exit:expr) => {
                if n < $bits {
                    let Some(chunk) = rest.first_chunk::<8>() else {
                        break $label($exit);
                    };
                    let take = (64 - n) >> 3;
                    buf |= (u64::from_le_bytes(*chunk) & (u64::MAX >> (64 - take * 8))) << n;
                    n += take * 8;
                    rest = &rest[take as usize..];
                }
            };
        }
        macro_rules! consume {
            ($bits:expr) => {{
                let bits = $bits;
                buf >>= bits;
                n -= bits;
            }};
        }
        macro_rules! position {
            () => {
                bits_start + ((rest_start - rest.len()) as u64) * 8 + u64::from(n_start) - u64::from(n)
            };
        }

        let result: Result<Step, (ErrorKind, u64)> = 'run: loop {
            // A block switch of 54 bits when the block ends, then a command symbol of 15 bits.
            if cats[COMMAND].left == 0 {
                ensure!('run, SWITCH_BITS, Ok(Step::Command));
                let used = block_switch(&mut cats[COMMAND], buf, n).unwrap_or(n);
                consume!(used);
                command_table = offsets[COMMAND][cats[COMMAND].current as usize] as usize;
            }
            ensure!('run, 15, Ok(Step::Command));
            let found = lookup(&tables[command_table..], buf);
            consume!(found & 0xff);
            cats[COMMAND].left -= 1;
            let sym = found >> 16;
            let (insert_cell, copy_cell, implicit) = COMMAND_CELLS[(sym >> 6) as usize];
            let insert_code = u32::from(insert_cell) + (sym >> 3 & 7);
            let copy_code = u32::from(copy_cell) + (sym & 7);
            let (insert_base, insert_bits) = INSERT[insert_code as usize];
            let (copy_base, copy_bits) = COPY[copy_code as usize];
            mark = position!();
            ensure!('run, insert_bits + copy_bits, {
                *insert_code_state = insert_code;
                *copy_code_state = copy_code;
                *implicit_state = implicit;
                Ok(Step::Extra)
            });
            #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
            let insert = insert_base + (buf & mask(insert_bits)) as u32;
            #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
            let copy = copy_base + (buf >> insert_bits & mask(copy_bits)) as u32;
            if insert > left {
                break 'run Err((ErrorKind::Length, mark));
            }
            consume!(insert_bits + copy_bits);

            // The literals, in stretches that stay inside one literal block.
            let mut todo = insert;
            while todo > 0 {
                if cats[LITERAL].left == 0 {
                    ensure!('run, SWITCH_BITS, {
                        *insert_state = todo;
                        *copy_state = copy;
                        *implicit_state = implicit;
                        Ok(Step::Literals)
                    });
                    let used = block_switch(&mut cats[LITERAL], buf, n).unwrap_or(n);
                    consume!(used);
                    let block = cats[LITERAL].current as usize;
                    mode = usize::from(modes[block]);
                    for (code, &tree) in codes.iter_mut().zip(&map_l[64 * block..64 * block + 64]) {
                        *code = offsets[LITERAL][usize::from(tree)];
                    }
                }
                let run = todo
                    .min(cats[LITERAL].left)
                    .min(u32::try_from(end - at).unwrap_or(u32::MAX));
                let context = &CONTEXT[mode];
                let mut done = 0;
                'literals: loop {
                    if done == run {
                        break 'literals;
                    }
                    ensure!('literals, 15);
                    let id = context[0][usize::from(last)] | context[1][usize::from(before)];
                    let found = lookup(&tables[codes[usize::from(id & 63)] as usize..], buf);
                    consume!(found & 0xff);
                    #[expect(clippy::cast_possible_truncation, reason = "a literal is below 256")]
                    let byte = (found >> 16) as u8;
                    out[at] = byte;
                    at += 1;
                    before = last;
                    last = byte;
                    done += 1;
                }
                cats[LITERAL].left -= done;
                todo -= done;
                left -= done;
                written += u64::from(done);
                if done < run || at == end {
                    break;
                }
            }
            if todo > 0 {
                *insert_state = todo;
                *copy_state = copy;
                *implicit_state = implicit;
                break 'run Ok(Step::Literals);
            }
            if left == 0 {
                break 'run Ok(Step::Header);
            }

            // The distance.
            mark = position!();
            let distance = if implicit {
                distances[0]
            } else {
                if cats[DISTANCE].left == 0 {
                    ensure!('run, SWITCH_BITS, {
                        *copy_state = copy;
                        *implicit_state = false;
                        Ok(Step::Distance)
                    });
                    let used = block_switch(&mut cats[DISTANCE], buf, n).unwrap_or(n);
                    consume!(used);
                }
                ensure!('run, 15 + 24, {
                    *copy_state = copy;
                    *implicit_state = false;
                    Ok(Step::Distance)
                });
                let context = (copy.min(5) - 2) as usize;
                let tree = map_d[4 * cats[DISTANCE].current as usize + context];
                let found = lookup(&tables[offsets[DISTANCE][usize::from(tree)] as usize..], buf);
                let len = found & 0xff;
                let code = found >> 16;
                let extra_bits = distance_bits(code, postfix, direct);
                #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 24")]
                let extra = (buf >> len & mask(extra_bits)) as u32;
                let Some(distance) = distance_of(code, extra, postfix, direct, &distances) else {
                    break 'run Err((ErrorKind::Distance, mark));
                };
                consume!(len + extra_bits);
                cats[DISTANCE].left -= 1;
                if code != 0 && u64::from(distance) <= written.min(window) {
                    distances = [distance, distances[0], distances[1], distances[2]];
                }
                distance
            };

            // The copy, or the word of the dictionary past the farthest distance.
            let max = written.min(window);
            let room = end - at;
            let len = if u64::from(distance) <= max {
                if copy > left {
                    break 'run Err((ErrorKind::Length, mark));
                }
                let (len, distance) = (copy as usize, distance as usize);
                if len > room {
                    *copy_state = copy;
                    *distance_state = distance;
                    break 'run Ok(Step::Copy);
                }
                copy_match(out, at, distance, len, history.as_ref(), *ring);
                len
            } else {
                let len = match dictionary_word(copy as usize, u64::from(distance) - max - 1, word) {
                    Ok(len) => len,
                    Err(kind) => break 'run Err((kind, mark)),
                };
                if len > left as usize {
                    break 'run Err((ErrorKind::Length, mark));
                }
                if len > room {
                    *word_len = len;
                    *word_at = 0;
                    break 'run Ok(Step::Word);
                }
                out[at..at + len].copy_from_slice(&word[..len]);
                len
            };
            at += len;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a copy fits its meta-block, at most 2^24 bytes"
            )]
            let copied = len as u32;
            left -= copied;
            written += len as u64;
            if len >= 2 {
                last = out[at - 1];
                before = out[at - 2];
            } else if len == 1 {
                before = last;
                last = out[at - 1];
            }
            if left == 0 {
                break 'run Ok(Step::Header);
            }
        };
        r.bits = position!();
        (r.buf, r.n, r.rest) = (buf, n, rest);
        *pos = at;
        (*p1, *p2) = (last, before);
        *meta_left = left;
        *total = written;
        *last_distances = distances;
        *literal_codes = codes;
        *literal_mode = mode;
        match result {
            Ok(Step::Header) => {
                self.end_meta_block();
                Ok(())
            }
            Ok(next) => {
                *step = next;
                Ok(())
            }
            Err((kind, bits)) => Err(Stop::At(kind, bits)),
        }
    }

    /// The meta-block header up to its data or its first code: one unit of at most 31 bits.
    fn header(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        r.refill();
        let mut at = 0;
        let mut field = |bits: u32| -> Result<u32, Stop> {
            if at + bits > r.n {
                return Err(Stop::Input);
            }
            #[expect(clippy::cast_possible_truncation, reason = "a field has at most 8 bits")]
            let value = ((r.buf >> at) & mask(bits)) as u32;
            at += bits;
            Ok(value)
        };
        let last = field(1)? == 1;
        if last && field(1)? == 1 {
            r.consume(at);
            self.last = true;
            self.step = Step::End;
            return Ok(());
        }
        let nibbles = field(2)?;
        if nibbles == 3 {
            if field(1)? != 0 {
                return Err(Stop::Refuse(ErrorKind::Header));
            }
            let bytes = field(2)?;
            let mut len = 0;
            for i in 0..bytes {
                let byte = field(8)?;
                if bytes > 1 && i + 1 == bytes && byte == 0 {
                    return Err(Stop::Refuse(ErrorKind::Header));
                }
                len |= byte << (8 * i);
            }
            r.consume(at);
            r.align()?;
            self.last = last;
            self.step = Step::Metadata(if bytes == 0 { 0 } else { len + 1 });
            return Ok(());
        }
        let nibbles = nibbles + 4;
        let mut len = 0;
        for i in 0..nibbles {
            let nibble = field(4)?;
            if nibbles > 4 && i + 1 == nibbles && nibble == 0 {
                return Err(Stop::Refuse(ErrorKind::Header));
            }
            len |= nibble << (4 * i);
        }
        let uncompressed = !last && field(1)? == 1;
        r.consume(at);
        self.last = last;
        self.left = len + 1;
        if uncompressed {
            r.align()?;
            self.step = Step::Uncompressed;
        } else {
            self.used = 0;
            self.step = Step::Types(LITERAL);
        }
        Ok(())
    }

    const fn next_category(&mut self, cat: usize) {
        self.step = if cat == DISTANCE {
            Step::Postfix
        } else {
            Step::Types(cat + 1)
        };
    }

    const fn map_size(&self, map: usize) -> usize {
        if map == 0 {
            64 * self.cats[LITERAL].types as usize
        } else {
            4 * self.cats[DISTANCE].types as usize
        }
    }

    fn map_mut(&mut self, map: usize) -> &mut [u8] {
        if map == 0 { &mut self.map_l } else { &mut self.map_d }
    }

    fn after_map(&mut self, map: usize) {
        if map == 0 {
            self.step = Step::Trees(1);
        } else {
            self.next_code(LITERAL, 0);
        }
    }

    /// Starts the code `at` of `group`, or the next group, or the commands.
    fn next_code(&mut self, group: usize, at: u32) {
        let (count, alphabet) = match group {
            LITERAL => (self.trees[0], 256),
            COMMAND => (self.cats[COMMAND].types, 704),
            _ => (self.trees[1], self.distance_alphabet),
        };
        if at < count {
            self.reader.start(alphabet);
            self.step = Step::Code(group, at);
        } else if group == DISTANCE {
            self.literal_block();
            self.step = Step::Command;
        } else {
            self.next_code(group + 1, 0);
        }
    }

    /// A block switch of `cat`: its type code and its count, one unit of at most 54 bits.
    fn switch(&mut self, r: &mut Reader<'_>, cat: usize) -> Result<(), Stop> {
        r.refill();
        let used = block_switch(&mut self.cats[cat], r.buf, r.n).ok_or(Stop::Input)?;
        r.consume(used);
        Ok(())
    }

    /// The farthest distance that names a byte: the window, or the output so far.
    fn max_distance(&self) -> u64 {
        self.total.min(self.window_size as u64)
    }

    /// Starts the copy of a command: a backward copy, or a word of the dictionary past the farthest distance.
    fn start_copy(&mut self, distance: u32) -> Result<(), Stop> {
        let max = self.max_distance();
        if u64::from(distance) <= max {
            if self.copy > self.left {
                return Err(Stop::Refuse(ErrorKind::Length));
            }
            self.distance = distance as usize;
            self.step = Step::Copy;
            return Ok(());
        }
        self.word_len = dictionary_word(self.copy as usize, u64::from(distance) - max - 1, &mut self.word)?;
        if self.word_len > self.left as usize {
            return Err(Stop::Refuse(ErrorKind::Length));
        }
        self.word_at = 0;
        self.step = Step::Word;
        Ok(())
    }

    const fn after_command(&mut self) {
        if self.left == 0 {
            self.end_meta_block();
        } else {
            self.step = Step::Command;
        }
    }

    const fn end_meta_block(&mut self) {
        self.step = if self.last { Step::End } else { Step::Header };
    }
}

/// Copies `len` bytes from `distance` bytes behind `at`: the part behind the start of `out` from the window of
/// [`Decoder::decode`], which ends at `ring`, and the rest inside `out`.
#[inline(always)]
fn copy_match(out: &mut [u8], at: usize, distance: usize, len: usize, window: &[u8], ring: usize) {
    if distance <= at {
        copy_back(out, at, distance, len);
        return;
    }
    // Only a call of `decode` reads behind its output, and its window holds each valid distance.
    let behind = distance - at;
    assert!(behind <= window.len(), "the window holds each distance behind the call");
    let first = behind.min(len);
    let start = (ring + window.len() - behind) % window.len();
    let part = first.min(window.len() - start);
    out[at..at + part].copy_from_slice(&window[start..start + part]);
    out[at + part..at + first].copy_from_slice(&window[..first - part]);
    if len > first {
        copy_back(out, at + first, distance, len - first);
    }
}

/// Copies `len` bytes from `distance` bytes behind `pos`, all inside `out`. With 16 bytes of room past the
/// copy, it moves 16 or 8 bytes at a time and can write past the copy, where the output is unspecified.
#[inline(always)]
fn copy_back(out: &mut [u8], pos: usize, distance: usize, len: usize) {
    let source = pos - distance;
    let room = pos + len + 16 <= out.len();
    if room && distance >= 16 {
        let mut at = 0;
        while at < len {
            out.copy_within(source + at..source + at + 16, pos + at);
            at += 16;
        }
    } else if room && distance >= 8 {
        let mut at = 0;
        while at < len {
            out.copy_within(source + at..source + at + 8, pos + at);
            at += 8;
        }
    } else if distance == 1 {
        let byte = out[source];
        out[pos..pos + len].fill(byte);
    } else if distance >= len {
        out.copy_within(source..source + len, pos);
    } else {
        for at in pos..pos + len {
            out[at] = out[at - distance];
        }
    }
}

/// A block switch of `category` from the bits of `buf`, of which `n` are valid: its type code and its count, one
/// unit of at most 54 bits. Gives the bits that it takes, or `None` and no change when `n` holds fewer.
#[inline(always)]
fn block_switch(category: &mut Category, buf: u64, n: u32) -> Option<u32> {
    let found = lookup(&category.type_table, buf);
    let type_len = found & 0xff;
    let counted = lookup(&category.count_table, buf >> type_len);
    let count_len = counted & 0xff;
    let (base, extra) = BLOCK_COUNT[(counted >> 16) as usize];
    let used = type_len + count_len + extra;
    if used > n {
        return None;
    }
    let sym = found >> 16;
    let next = match sym {
        0 => category.previous,
        1 => (category.current + 1) % category.types,
        _ => sym - 2,
    };
    category.previous = category.current;
    category.current = next;
    #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 24")]
    let value = (buf >> (type_len + count_len) & mask(extra)) as u32;
    category.left = base + value;
    Some(used)
}

/// The extra bits of a distance code.
#[inline(always)]
const fn distance_bits(code: u32, postfix: u32, direct: u32) -> u32 {
    if code < 16 + direct {
        0
    } else {
        1 + ((code - direct - 16) >> (postfix + 1))
    }
}

/// The distance of a code and its extra bits, RFC 7932 Section 4, or `None` for a distance of zero or less.
#[inline(always)]
fn distance_of(code: u32, extra: u32, postfix: u32, direct: u32, last: &[u32; 4]) -> Option<u32> {
    const INDEX: [usize; 16] = [0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1];
    const DELTA: [i64; 16] = [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];
    if code < 16 {
        let distance = i64::from(last[INDEX[code as usize]]) + DELTA[code as usize];
        return u32::try_from(distance).ok().filter(|&distance| distance > 0);
    }
    if code < 16 + direct {
        return Some(code - 15);
    }
    let rest = code - direct - 16;
    let bits = 1 + (rest >> (postfix + 1));
    let high = rest >> postfix;
    let low = rest & ((1 << postfix) - 1);
    let offset = ((2 + (high & 1)) << bits) - 4;
    Some(((offset + extra) << postfix) + low + direct + 1)
}

/// The dictionary word of a copy of `len` bytes and the word ID `id`, after its transform, in `word`. Gives the
/// length of the word.
#[cold]
fn dictionary_word(len: usize, id: u64, word: &mut [u8; WORD_MAX]) -> Result<usize, ErrorKind> {
    if !(4..=24).contains(&len) {
        return Err(ErrorKind::Distance);
    }
    let bits = u32::from(NDBITS[len]);
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps at most 11 bits")]
    let index = (id & mask(bits)) as usize;
    let transform = usize::try_from(id >> bits)
        .ok()
        .and_then(|at| TRANSFORMS.get(at))
        .ok_or(ErrorKind::Distance)?;
    let start = DOFFSET[len] as usize + index * len;
    Ok(transform.apply(&DICTIONARY[start..start + len], word))
}

/// `NBLTYPES` or `NTREES`: a count from 1 to 256 in 1 to 11 bits, RFC 7932 Section 9.2. One unit.
fn read_count(r: &mut Reader<'_>) -> Result<u32, Stop> {
    r.refill();
    if r.peek(1)? == 0 {
        r.consume(1);
        return Ok(1);
    }
    #[expect(clippy::cast_possible_truncation, reason = "the field has 3 bits")]
    let bits = (r.peek(4)? >> 1) as u32;
    if bits == 0 {
        r.consume(4);
        return Ok(2);
    }
    #[expect(clippy::cast_possible_truncation, reason = "the field has at most 7 bits")]
    let extra = (r.peek(4 + bits)? >> 4) as u32;
    r.consume(4 + bits);
    Ok((1 << bits) + extra + 1)
}

/// The inverse move-to-front transform of a context map, RFC 7932 Section 7.3.
fn inverse_move_to_front(map: &mut [u8]) {
    let mut order: [u8; 256] = core::array::from_fn(|at| {
        #[expect(clippy::cast_possible_truncation, reason = "the index is below 256")]
        let value = at as u8;
        value
    });
    for value in map {
        let at = usize::from(*value);
        let found = order[at];
        order.copy_within(..at, 1);
        order[0] = found;
        *value = found;
    }
}
