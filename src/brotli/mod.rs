//! Brotli ([RFC 7932](https://www.rfc-editor.org/rfc/rfc7932.html)) decoding into caller-owned buffers.
//!
//! The caller lends the [`Decoder`] its table arena and its window, and owns the decoder itself, about 40 KiB.
//! Decoding allocates nothing. Each call counts the bytes that it writes against the work limit of the call.

mod encode;
mod prefix;
mod tables;

pub use crate::stream::Flush;
pub use encode::{Encoder, Quality, SetupError};

use core::fmt;

use prefix::{
    CodeReader, ROOT, ROOT_BITS, TABLE_COMMAND, TABLE_COUNTS, TABLE_DISTANCE, TABLE_LITERAL, TABLE_MAP, TABLE_TYPES,
    WIDE, WIDE_BITS, WIDE_COMMAND, WIDE_DISTANCE, WIDE_LITERAL, lookup, lookup_root,
};
use tables::{
    BLOCK_COUNT, COMMANDS, CommandEntry, DICTIONARY, DOFFSET, IMPLICIT_END, LITERAL_CLASSES, LiteralContext, NDBITS,
    TRANSFORMS, WORD_BUFFER,
};

use crate::stream::{Progress, Status};

/// The table entries that the largest meta-block needs: 256 codes of literals, of commands, and of distances.
/// A smaller arena serves each meta-block whose codes fit it. A meta-block whose codes fit the arena with 10-bit
/// roots in the worst case gets them, and decodes faster: one with a few codes of each kind needs some 10,000.
pub const TABLES_MAX: usize = 256 * (TABLE_LITERAL + TABLE_COMMAND + TABLE_DISTANCE);

/// The window that [`Decoder::decode`] needs for each stream: `1 << 24` bytes. A stream whose header gives
/// `WBITS` needs `1 << WBITS` bytes, 16 more than its window, so a copy can move 16 bytes at a time.
pub const WINDOW_MAX: usize = 1 << 24;

/// Reads the first byte of a stream and gives the window that [`Decoder::decode`] needs for it: `1 << WBITS`
/// bytes. It decodes nothing, so a caller can check the size against its limit and lend exactly that window.
///
/// `None` requests more input. Only an empty prefix gives it, because the first byte holds each window field.
///
/// # Errors
///
/// The refusal of the decoder for the reserved large-window field: [`ErrorKind::Header`] at byte 0.
pub fn window_bytes(prefix: &[u8]) -> Result<Option<usize>, Error> {
    let Some(&first) = prefix.first() else { return Ok(None) };
    match window_header(u64::from(first)) {
        (_, 0) => Err(Error {
            kind: ErrorKind::Header,
            offset: 0,
        }),
        (_, bits) => Ok(Some(1 << bits)),
    }
}

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The stream needs a larger window than the caller lent to [`Decoder::decode`]: `1 << WBITS` bytes for the
    /// `WBITS` of its header. The decoder refuses at the stream header, before it writes a table.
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
    /// A table that exceeds the workspace or work limit reports the start of its prefix code.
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
    /// A refusal at the first bit of its unit.
    At(ErrorKind, u64),
}

impl Stop {
    /// Gives a refusal the start of its unit before the reader advances to the next one.
    const fn at(self, bits: u64) -> Self {
        match self {
            Self::Refuse(kind) => Self::At(kind, bits),
            stop => stop,
        }
    }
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
    /// Above the valid bits, the next bits of `rest`, or zero.
    buf: u64,
    /// The valid bits of `buf`, at most 63.
    n: u32,
    /// The bits consumed or buffered before this call.
    input_bits: u64,
}

const fn mask(bits: u32) -> u64 {
    (1 << bits) - 1
}

/// The width and value of WBITS in RFC 7932 Section 9.1. The reserved large-window encoding has value zero.
const fn window_header(bits: u64) -> (u32, u32) {
    let group = ((bits >> 1) & 7) as u32;
    let tail = ((bits >> 4) & 7) as u32;
    if bits & 1 == 0 {
        (1, 16)
    } else if group != 0 {
        (4, 17 + group)
    } else {
        (
            7,
            match tail {
                0 => 17,
                1 => 0,
                _ => 8 + tail,
            },
        )
    }
}

/// Decodes this length field when its highest nibble is canonical, as required by RFC 7932 Section 9.2.
const fn meta_length(width: u32, raw: u32) -> Option<u32> {
    if width > 16 && raw >> (width - 4) == 0 {
        None
    } else {
        Some(raw + 1)
    }
}

/// A complete uncompressed meta-block followed by an empty final meta-block.
/// Checks the two headers and their zero padding before lending the payload.
fn stored_stream(input: &[u8]) -> Option<(&[u8], usize, usize)> {
    let bits = u64::from_le_bytes(*input.first_chunk::<8>()?);
    let (window_bits, window) = window_header(bits);
    let block = bits >> window_bits;
    let nibbles = ((block >> 1) & 3) as u32;
    if window == 0 || block & 1 != 0 || nibbles == 3 {
        return None;
    }
    let width = 16 + 4 * nibbles;
    #[expect(clippy::cast_possible_truncation, reason = "the length field has at most 24 bits")]
    let raw = ((block >> 3) & mask(width)) as u32;
    let len = meta_length(width, raw)? as usize;
    let header_bits = window_bits + width + 4;
    let header = header_bits.div_ceil(8);
    // The stored flag is the last header bit. Each following bit up to the next byte must be zero.
    if (bits >> (header_bits - 1)) & mask(1 + 8 * header - header_bits) != 1 {
        return None;
    }
    let end = header as usize + len;
    (*input.get(end)? == 3).then(|| (&input[header as usize..end], end + 1, (1usize << window) - 16))
}

impl Reader<'_> {
    /// Gives at least 56 valid bits while the input lasts. No unit holds more.
    fn refill(&mut self) {
        if let Some(chunk) = self.rest.first_chunk::<8>() {
            self.buf |= u64::from_le_bytes(*chunk) << self.n;
            self.rest = &self.rest[((63 - self.n) >> 3) as usize..];
            self.n |= 56;
            return;
        }
        while self.n < 56
            && let Some((&byte, rest)) = self.rest.split_first()
        {
            self.buf |= u64::from(byte) << self.n;
            self.rest = rest;
            self.n += 8;
        }
    }

    /// The next `bits` bits, or [`Stop::Input`] when the input ended before them. After a refill, a unit of at
    /// most 56 bits stops only at the end of the input.
    fn peek(&self, bits: u32) -> Result<u64, Stop> {
        if bits > self.n {
            return Err(Stop::Input);
        }
        Ok(self.buf & mask(bits))
    }

    /// The next `bits` bits, which can pass the valid bits.
    const fn peek_some(&self, bits: u32) -> u64 {
        self.buf & mask(bits)
    }

    /// Takes `bits` valid bits, which a peek checked, so nothing wraps.
    const fn consume(&mut self, bits: u32) {
        self.buf = self.buf.wrapping_shr(bits);
        self.n = self.n.wrapping_sub(bits);
    }

    /// One field of `bits` bits as one unit.
    fn read(&mut self, bits: u32) -> Result<u32, Stop> {
        self.refill();
        let value = self.peek(bits)?;
        self.consume(bits);
        #[expect(clippy::cast_possible_truncation, reason = "a field has at most 24 bits")]
        Ok(value as u32)
    }

    /// Returns whole buffered bytes to this call's input. A stored block starts on a byte boundary.
    #[inline(always)]
    fn unread<const ALIGNED: bool>(&mut self) {
        let read = self.pos();
        let buffered = (self.n >> 3) as usize;
        if let Some(at) = read.checked_sub(buffered) {
            self.rest = &self.input[at..];
            self.n = if ALIGNED { 0 } else { self.n & 7 };
        } else {
            self.rest = self.input;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "read is below the buffered byte count, at most seven"
            )]
            let read = read as u32;
            self.n -= read << 3;
        }
        self.buf &= mask(self.n);
    }

    /// The bytes of the input read so far.
    const fn pos(&self) -> usize {
        self.input.len() - self.rest.len()
    }

    /// The cursor counts whole input bytes. The buffered bits have yet to be consumed.
    fn position(&self) -> u64 {
        self.input_bits
            .wrapping_add((self.pos() as u64).wrapping_mul(8))
            .wrapping_sub(u64::from(self.n))
    }

    /// Skips the bits up to the next byte boundary of the stream, which must be zero. The bits of the
    /// current byte are in the buffer.
    fn align(&mut self) -> Result<(), Stop> {
        let pad = self.n & 7;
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
        // The buffer held no valid bit, and its other bits are of the byte that this takes.
        self.buf = 0;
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

/// Graviton4 reads short fields faster from buffered bits. The Xeon runs faster with an eager refill.
const CHECK_BUFFERED_BITS: bool = cfg!(target_arch = "aarch64");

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
    state: State,
}

/// The state of a stream: each part of the decoder apart from the arena and the window that the caller lends.
struct State {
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
    /// The arena offset of each code of the literals, the commands, and the distances, and the bits of their roots.
    offsets: [[u32; 256]; 3],
    used: usize,
    root_bits: u32,
    command_bits: u32,
    /// The command: its insert-and-copy symbol, and its insert length and copy length after its extra bits.
    command: u32,
    insert: u32,
    copy: u32,
    distance: usize,
    word: [u8; WORD_BUFFER],
    word_len: usize,
    word_at: usize,
    last_distances: [u32; 4],
    p1: u8,
    p2: u8,
    /// The arena offset of the literal code of each context ID in the current literal block, and its mode.
    literal_codes: [u32; 64],
    literal_mode: usize,
    /// At least one literal tree in this meta-block encodes each byte in eight bits.
    has_byte_code: bool,
}

impl<T, W> fmt::Debug for Decoder<T, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("read_bits", &self.state.bits)
            .field("written", &self.state.total)
            .field("step", &self.state.step)
            .field("failed", &self.state.failed)
            .finish_non_exhaustive()
    }
}

impl<T, W> Decoder<T, W>
where
    T: AsRef<[u32]> + AsMut<[u32]>,
    W: AsRef<[u8]> + AsMut<[u8]>,
{
    /// A decoder with a table arena of any size and a window, each owned or borrowed: a `Vec`, a boxed slice,
    /// an array, or `&mut` of one. [`TABLES_MAX`] entries and [`WINDOW_MAX`] bytes serve each stream. A stream
    /// with a smaller window needs `1 << WBITS` bytes for the `WBITS` of its header, which [`window_bytes`]
    /// reads from its first byte. A decoder that only calls [`decode_at`](Self::decode_at) can take an empty window.
    #[must_use]
    pub const fn new(tables: T, window: W) -> Self {
        Self {
            tables,
            window,
            state: State::START,
        }
    }

    /// Returns to the start of a stream. The decoder keeps its arena and its window.
    pub const fn reset(&mut self) {
        self.state.reset();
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
    /// The stream breaks RFC 7932, it needs a larger window than the lent window, its codes do not fit the
    /// arena, or the call passed `work`. The output of the stream is then incomplete.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8], work: usize) -> Result<Progress, Error> {
        let Self { tables, window, state } = self;
        if let Some(error) = state.failed {
            return Err(error);
        }
        if state.filled.is_some() {
            return Err(state.buffer_error());
        }
        let (tables, ring) = (tables.as_mut(), window.as_mut());
        let mut r = state.reader(input);
        state.work = work;
        let mut written = 0;
        // Each round decodes into the window, which is a ring, up to its end or to the room of `output`, and copies
        // the new bytes out. So each copy reads one buffer, as in `decode_at`.
        let result = loop {
            let start = state.ring;
            let end = ring.len().min(start + (output.len() - written));
            let mut pos = start;
            let result = state.run(tables, &mut r, ring, &mut pos, end);
            output[written..written + (pos - start)].copy_from_slice(&ring[start..pos]);
            written += pos - start;
            state.ring = if pos == ring.len() { 0 } else { pos };
            if result != Ok(Status::Output) || written == output.len() {
                break result;
            }
        };
        state.settle(&mut r, result, written)
    }

    /// Decodes the stream from `input` into `buf` from `at`, and reads each copy from `buf`, so the stream
    /// needs no window. A caller that keeps the output in one buffer saves the copy from the window to the output
    /// that each call of [`decode`](Self::decode) makes.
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
        let Self { tables, state, .. } = self;
        if let Some(error) = state.failed {
            return Err(error);
        }
        let expected = match state.filled {
            Some(filled) => Some(filled),
            None if state.step == Step::Stream && state.bits == 0 => Some(0),
            None => None,
        };
        if expected != Some(at) || at > buf.len() {
            return Err(state.buffer_error());
        }
        if at == 0
            && state.step == Step::Stream
            && state.bits == 0
            && state.n == 0
            && let Some((bytes, read, window)) = stored_stream(input)
            && bytes.len() <= work
            && bytes.len() <= buf.len()
        {
            let written = bytes.len();
            buf[..written].copy_from_slice(bytes);
            state.step = Step::Done;
            state.window_size = window;
            state.filled = Some(written);
            state.total = written as u64;
            state.bits = (read as u64) * 8;
            return Ok(Progress {
                read,
                written,
                status: Status::Done,
            });
        }
        state.filled = Some(at);
        let mut r = state.reader(input);
        let mut pos = at;
        state.work = work;
        let result = state.run(tables.as_mut(), &mut r, buf, &mut pos, buf.len());
        if result.is_ok() {
            state.filled = Some(pos);
        }
        state.settle(&mut r, result, pos - at)
    }

    /// Makes room in the full buffer of [`decode_at`](Self::decode_at): moves the last window of the output to
    /// the front, and gives the `at` of the next call. While the output is at most one window, it moves
    /// nothing, so a buffer needs room past the window of its stream.
    pub fn slide(&mut self, buf: &mut [u8]) -> usize {
        let state = &mut self.state;
        let Some(at) = state.filled else { return 0 };
        let keep = state.window_size;
        if keep == 0 || at <= keep || at > buf.len() {
            return at;
        }
        buf.copy_within(at - keep..at, 0);
        state.filled = Some(keep);
        keep
    }
}

impl State {
    const START: Self = Self {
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
        root_bits: ROOT_BITS,
        command_bits: ROOT_BITS,
        command: 0,
        insert: 0,
        copy: 0,
        distance: 0,
        word: [0; WORD_BUFFER],
        word_len: 0,
        word_at: 0,
        last_distances: [4, 11, 15, 16],
        p1: 0,
        p2: 0,
        literal_codes: [0; 64],
        literal_mode: 0,
        has_byte_code: false,
    };

    const fn reset(&mut self) {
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

    const fn reader<'i>(&self, input: &'i [u8]) -> Reader<'i> {
        Reader {
            input,
            rest: input,
            buf: self.buf,
            n: self.n,
            input_bits: self.bits.wrapping_add(self.n as u64),
        }
    }

    const fn buffer_error(&self) -> Error {
        Error {
            kind: ErrorKind::Buffer,
            offset: (self.bits + self.n as u64) / 8,
        }
    }

    /// Ends a call: gives back the whole bytes past the bits in use, and counts the bytes read and written.
    #[inline]
    fn settle(
        &mut self,
        r: &mut Reader<'_>,
        result: Result<Status, Refusal>,
        written: usize,
    ) -> Result<Progress, Error> {
        match result {
            Ok(status) => {
                if status != Status::Input && r.n >= 8 {
                    r.unread::<false>();
                }
                // The next call reads its input after the valid bits.
                self.buf = r.buf & mask(r.n);
                self.n = r.n;
                self.bits = r.position();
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

    /// Takes `bytes` of the work of the call.
    const fn charge(&mut self, bytes: usize) -> Result<(), Stop> {
        if bytes > self.work {
            return Err(Stop::Refuse(ErrorKind::Work));
        }
        self.work -= bytes;
        Ok(())
    }

    /// Charges the complete table before its first write.
    fn charge_table(&mut self, entries: usize, start: u64) -> Result<(), Stop> {
        self.charge(entries * ENTRY_WORK).map_err(|stop| stop.at(start))
    }

    /// Writes one byte of the meta-block, from the unit that starts at bit `unit`. The caller checked the room in
    /// `out`.
    fn put(&mut self, out: &mut [u8], pos: &mut usize, byte: u8, unit: u64) -> Result<(), Stop> {
        self.charge(1).map_err(|_| Stop::At(ErrorKind::Work, unit))?;
        out[*pos] = byte;
        *pos += 1;
        self.p2 = self.p1;
        self.p1 = byte;
        self.total += 1;
        self.left -= 1;
        Ok(())
    }

    /// Decodes into `out` from `pos` up to `end`. Each copy reads `out`, whose end continues at its start.
    fn run(
        &mut self,
        tables: &mut [u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<Status, Refusal> {
        loop {
            let start = r.position();
            match self.step(tables, r, out, pos, end) {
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
    fn step(
        &mut self,
        tables: &mut [u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<Option<Status>, Stop> {
        match self.step {
            Step::Stream | Step::Header | Step::Uncompressed | Step::End | Step::Done => {
                return self.frame(r, out, pos, end);
            }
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
                let start = self.reader.read(r)?;
                let size = self.reader.code.size(ROOT_BITS);
                self.charge_table(size, start)?;
                self.reader.code.build(&mut self.cats[cat].type_table, ROOT_BITS);
                self.reader.start(26);
                self.step = Step::CountCode(cat);
            }
            Step::CountCode(cat) => {
                let start = self.reader.read(r)?;
                let size = self.reader.code.size(ROOT_BITS);
                self.charge_table(size, start)?;
                self.reader.code.build(&mut self.cats[cat].count_table, ROOT_BITS);
                self.step = Step::FirstCount(cat);
            }
            Step::FirstCount(cat) => {
                r.refill();
                let found = lookup(&self.cats[cat].count_table, r.buf, ROOT_BITS);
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
                    self.after_map(map, tables.len());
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
                let start = self.reader.read(r)?;
                let size = self.reader.code.size(ROOT_BITS);
                self.charge_table(size, start)?;
                self.reader.code.build(&mut self.map_table, ROOT_BITS);
                self.step = Step::Map(map, 0);
            }
            Step::Map(map, at) => {
                let size = self.map_size(map);
                let mut at = at;
                while at < size {
                    r.refill();
                    let found = lookup(&self.map_table, r.buf, ROOT_BITS);
                    let len = found & 0xff;
                    let sym = found >> 16;
                    if sym == 0 || sym > self.rle {
                        if r.peek(len).is_err() {
                            self.step = Step::Map(map, at);
                            return Err(Stop::Input);
                        }
                        self.charge(1).map_err(|stop| stop.at(r.position()))?;
                        r.consume(len);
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
                            return Err(Stop::At(ErrorKind::Header, r.position()));
                        }
                        self.charge(run).map_err(|stop| stop.at(r.position()))?;
                        r.consume(len + sym);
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
                self.after_map(map, tables.len());
            }
            Step::Code(group, at) => {
                let start = self.reader.read(r)?;
                let bits = if group == COMMAND {
                    if self.command_bits == WIDE_BITS && self.cats[COMMAND].types == 1 {
                        self.command_bits = self.reader.code.command_root_bits(self.left);
                    }
                    self.command_bits
                } else {
                    self.root_bits
                };
                let size = self.reader.code.size(bits);
                if size > tables.len() - self.used {
                    return Err(Stop::At(ErrorKind::Workspace, start));
                }
                self.charge_table(size, start)?;
                if group == LITERAL {
                    self.has_byte_code |= self.reader.code.is_byte_code();
                }
                let table = &mut tables[self.used..];
                if group == DISTANCE {
                    let (postfix, direct) = (self.postfix, self.direct);
                    self.reader.code.build_with(table, bits, |len, symbol| {
                        DistanceEntry::encode(len, symbol, postfix, direct)
                    });
                } else if group == COMMAND {
                    self.reader.code.build_commands(table, bits);
                } else if self.trees[0] > 1 {
                    self.reader
                        .code
                        .build_with(table, bits, |len, sym| LITERAL_CLASSES[sym as usize] | len);
                } else {
                    self.reader.code.build(table, bits);
                }
                #[expect(clippy::cast_possible_truncation, reason = "an arena offset fits u32 on each target")]
                let offset = self.used as u32;
                self.offsets[group][at as usize] = offset;
                self.used += size;
                self.next_code(group, at + 1);
            }
            Step::Command => {
                if r.rest.len() >= FAST_INPUT && *pos < end && self.work > 0 {
                    self.fast(tables, r, out, pos, end)?;
                    return Ok(None);
                }
                if self.cats[COMMAND].left == 0 {
                    // A block switch is a unit of its own.
                    self.switch(r, COMMAND)?;
                    return Ok(None);
                }
                r.refill();
                let table = &tables[self.offsets[COMMAND][self.cats[COMMAND].current as usize] as usize..];
                let found = CommandEntry(lookup(table, r.buf, self.command_bits));
                let len = found.code_bits();
                r.peek(len)?;
                r.consume(len);
                self.cats[COMMAND].left -= 1;
                self.command = found.symbol();
                self.step = Step::Extra;
            }
            Step::Extra => {
                let command = COMMANDS[self.command as usize];
                let (insert_bits, copy_bits) = (u32::from(command.insert_bits), command.entry.copy_bits());
                r.refill();
                let bits = r.peek(insert_bits + copy_bits)?;
                #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
                let (insert_extra, copy_extra) = ((bits & mask(insert_bits)) as u32, (bits >> insert_bits) as u32);
                let insert = u32::from(command.insert_base) + insert_extra;
                if insert > self.left {
                    return Err(Stop::Refuse(ErrorKind::Length));
                }
                r.consume(insert_bits + copy_bits);
                self.insert = insert;
                self.copy = command.entry.copy_base() + copy_extra;
                self.step = Step::Literals;
            }
            Step::Literals => {
                if r.rest.len() >= FAST_INPUT && *pos < end && self.work > 0 {
                    self.fast(tables, r, out, pos, end)?;
                    return Ok(None);
                }
                while self.insert > 0 {
                    if *pos == end {
                        return Ok(Some(Status::Output));
                    }
                    if self.cats[LITERAL].left == 0 {
                        self.switch(r, LITERAL)?;
                        self.literal_block();
                    }
                    let unit = r.position();
                    r.refill();
                    let offset = if self.trees[0] == 1 {
                        self.literal_codes[0]
                    } else {
                        let context = LiteralContext::new(self.literal_mode);
                        let recent = context.classes(LITERAL_CLASSES[usize::from(self.p1)]);
                        let before = context.classes(LITERAL_CLASSES[usize::from(self.p2)]);
                        self.literal_codes[((recent | context.older(before)) & 63) as usize]
                    } as usize;
                    let found = lookup(&tables[offset..], r.buf, self.root_bits);
                    let len = found & 15;
                    r.peek(len)?;
                    r.consume(len);
                    self.cats[LITERAL].left -= 1;
                    let byte = found.to_le_bytes()[2];
                    self.put(out, pos, byte, unit)?;
                    self.insert -= 1;
                }
                if self.left == 0 {
                    self.end_meta_block();
                } else {
                    self.step = Step::Distance;
                }
            }
            Step::Distance => {
                let distance = if self.command < IMPLICIT_END {
                    self.last_distances[0]
                } else {
                    if self.cats[DISTANCE].left == 0 {
                        self.switch(r, DISTANCE)?;
                        return Ok(None);
                    }
                    let context = (self.copy.min(5) - 2) as usize;
                    let tree = self.map_d[4 * self.cats[DISTANCE].current as usize + context];
                    r.refill();
                    let offset = self.offsets[DISTANCE][usize::from(tree)] as usize;
                    let found = DistanceEntry(lookup(&tables[offset..], r.buf, self.root_bits));
                    let len = found.code_bits();
                    let extra_bits = found.extra_bits();
                    let bits = r.peek(len + extra_bits)?;
                    #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 24")]
                    let extra = (bits >> len) as u32;
                    let distance = found
                        .distance(extra, self.postfix, self.direct, &self.last_distances)
                        .ok_or(Stop::Refuse(ErrorKind::Distance))?;
                    r.consume(len + extra_bits);
                    self.cats[DISTANCE].left -= 1;
                    if found.updates_history() && u64::from(distance) <= self.max_distance() {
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
                let len = (self.copy as usize).min(end - *pos);
                self.charge(len)?;
                copy_ring(out, *pos, self.distance, len);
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
                    if *pos == end {
                        return Ok(Some(Status::Output));
                    }
                    let byte = self.word[self.word_at];
                    self.put(out, pos, byte, r.position())?;
                    self.word_at += 1;
                }
                self.after_command();
            }
        }
        Ok(None)
    }

    /// The arena offsets of the literal codes of the current literal block, for each context ID.
    fn literal_block(&mut self) {
        if self.trees[0] == 1 {
            self.literal_codes[0] = self.offsets[LITERAL][0];
            return;
        }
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
    fn fast(
        &mut self,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<(), Stop> {
        let end = end.min(pos.saturating_add(self.work));
        let start = *pos;
        // A meta-block with one code and one block type per category never switches tables.
        let single = self.trees == [1, 1] && self.cats.iter().all(|cat| cat.types == 1);
        let result = match (self.root_bits, self.command_bits, single) {
            (WIDE_BITS, WIDE_BITS, true) => self.commands::<WIDE, WIDE, true>(tables, r, out, pos, end),
            (WIDE_BITS, WIDE_BITS, false) => self.commands::<WIDE, WIDE, false>(tables, r, out, pos, end),
            (WIDE_BITS, _, true) => self.commands::<WIDE, ROOT, true>(tables, r, out, pos, end),
            (WIDE_BITS, _, false) => self.commands::<WIDE, ROOT, false>(tables, r, out, pos, end),
            (_, WIDE_BITS, true) => self.commands::<ROOT, WIDE, true>(tables, r, out, pos, end),
            (_, WIDE_BITS, false) => self.commands::<ROOT, WIDE, false>(tables, r, out, pos, end),
            (_, _, true) => self.commands::<ROOT, ROOT, true>(tables, r, out, pos, end),
            (_, _, false) => self.commands::<ROOT, ROOT, false>(tables, r, out, pos, end),
        };
        self.work -= *pos - start;
        result
    }

    /// The loop of the fast path for the CPU: with BMI2 on x86-64, where a shift or a mask by a bit count of the
    /// stream is then one instruction, as in libdeflate.
    #[inline(always)]
    fn commands<const N: usize, const C: usize, const SINGLE: bool>(
        &mut self,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<(), Stop> {
        #[cfg(target_arch = "x86_64")]
        if let Some(result) = bmi2::commands::<N, C, SINGLE>(self, tables, r, out, pos, end) {
            return result;
        }
        self.portable_commands::<N, C, SINGLE>(tables, r, out, pos, end)
    }

    /// The loop of the fast path compiled for any CPU.
    #[inline(never)]
    fn portable_commands<const N: usize, const C: usize, const SINGLE: bool>(
        &mut self,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<(), Stop> {
        self.fast_commands::<N, C, SINGLE>(tables, r, out, pos, end)
    }

    /// The commands of the fast path, with each hot value in a local value. A rare block switch, distance, or
    /// word goes through a helper of plain values, so no value of the loop needs to live in memory.
    ///
    /// A refill gives at least 56 valid bits from the next 8 bytes or leaves the loop.
    /// A command symbol needs at most 15 bits. Three literals need at most 45 bits.
    ///
    /// The arithmetic of the loop wraps where an invariant excludes overflow, because a check in the hot path
    /// costs a branch: `start <= at <= end`, `at <= meta_end`, a count goes down only from above zero, and a
    /// length is below 2^25.
    #[inline(always)]
    #[expect(
        clippy::too_many_lines,
        reason = "one loop keeps the hot values of a command in registers"
    )]
    fn fast_commands<const N: usize, const C: usize, const SINGLE: bool>(
        &mut self,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<(), Stop> {
        let Self {
            cats,
            map_d,
            map_l,
            modes,
            trees,
            offsets,
            literal_codes,
            literal_mode,
            has_byte_code,
            last_distances,
            left: meta_left,
            total,
            p1,
            p2,
            step,
            command: command_state,
            insert: insert_state,
            copy: copy_state,
            distance: distance_state,
            word,
            word_len,
            word_at,
            window_size,
            postfix,
            direct,
            ..
        } = self;
        let (postfix, direct, window) = (*postfix, *direct, *window_size as u64);
        let (mut buf, mut n, mut rest) = (r.buf, r.n, r.rest);
        let (rest_start, n_start, bits_start) = (rest.len(), n, r.position());
        let start = *pos;
        let mut at = start;
        // `at` gives the bytes left in the meta-block, the bytes written since the start of the stream, and the two
        // bytes before it: from `out` after `start`, and from `p1` and `p2` before it.
        let meta_end = start + *meta_left as usize;
        let written_base = *total - start as u64;
        let (p1_start, p2_start) = (*p1, *p2);
        let mut distances = *last_distances;
        let mut codes = *literal_codes;
        let mut mode = *literal_mode;
        let (mut first_root, mut context_roots) = if SINGLE {
            (root::<N>(tables, codes[0]), None)
        } else {
            literal_roots::<N>(tables, &codes, trees[0])
        };
        let context_mask = |root, contexts: Option<&[&[u32; N]; 64]>| {
            if *has_byte_code {
                byte_context_mask(root, contexts)
            } else {
                0
            }
        };
        let mut byte_contexts = context_mask(first_root, context_roots.as_ref());
        let [mut literal_left, mut command_left, mut distance_left] = if SINGLE {
            [u32::MAX; 3]
        } else {
            cats.each_ref().map(|cat| cat.left)
        };
        let mut command_offset = offsets[COMMAND][cats[COMMAND].current as usize];
        let mut command_root = root::<C>(tables, command_offset);
        // The code of each distance context of the current distance block.
        let distance_codes = |block: u32| {
            let start = 4 * block as usize;
            let ids = map_d[start..]
                .first_chunk::<4>()
                .expect("a distance block has four contexts");
            let first = offsets[DISTANCE][usize::from(ids[0])];
            let others = (!SINGLE && trees[1] > 1 && ids[1..].iter().any(|&id| id != ids[0])).then(|| {
                let offsets = ids.map(|id| offsets[DISTANCE][usize::from(id)]);
                (offsets, offsets.map(|offset| root::<N>(tables, offset)))
            });
            ((first, root::<N>(tables, first)), others)
        };
        let (mut first_distance, mut distance_contexts) = distance_codes(cats[DISTANCE].current);

        // Gives at least 56 valid bits from the next 8 bytes, or leaves `$label` with `$exit`. The bits above
        // the valid bits are the next bits of `rest`, so a later refill adds the same bits there.
        macro_rules! refill {
            ($label:lifetime, $exit:expr) => {
                let Some(chunk) = rest.first_chunk::<8>() else {
                    break $label($exit);
                };
                buf |= u64::from_le_bytes(*chunk) << (n & 63);
                rest = &rest[(!n >> 3 & 7) as usize..];
                n |= 56;
            };
        }
        macro_rules! consume {
            ($bits:expr) => {{
                let bits = $bits;
                buf = buf.wrapping_shr(bits);
                n = n.wrapping_sub(bits);
            }};
        }
        macro_rules! position {
            () => {
                bits_start
                    .wrapping_add(((rest_start - rest.len()) as u64) << 3)
                    .wrapping_add(u64::from(n_start))
                    .wrapping_sub(u64::from(n))
            };
        }
        // The two bytes before `out[at]`, for a literal context.
        macro_rules! context_bytes {
            () => {
                if at.wrapping_sub(start) >= 2 {
                    (out[at - 1], out[at - 2])
                } else if at > start {
                    (out[at - 1], p1_start)
                } else {
                    (p1_start, p2_start)
                }
            };
        }
        // Decodes `$dst` with `$literal`, 3 literals for each refill, and gives the count that it decoded.
        macro_rules! literals {
            ($dst:expr, $literal:expr $(, |$group:ident| $direct:block)?) => {
                'literals: {
                    let mut tail = &mut $dst;
                    let mut done = 0u32;
                    while tail.len() >= 3 {
                        let (chunk, next) = tail.split_first_chunk_mut::<3>().expect("three slots remain");
                        tail = next;
                        refill!('literals, done);
                        $(
                            let $group = &mut *chunk;
                            if $direct {
                                done += 3;
                                continue;
                            }
                        )?
                        for slot in chunk {
                            *slot = $literal;
                        }
                        done += 3;
                    }
                    #[expect(clippy::cast_possible_truncation, reason = "at most two literals follow the chunks")]
                    let count = tail.len() as u32;
                    // One refill supplies at least 56 bits. The last two literals need at most 30.
                    if count != 0 && (!CHECK_BUFFERED_BITS || n < count * 15) {
                        refill!('literals, done);
                    }
                    for slot in tail {
                        *slot = $literal;
                    }
                    done.wrapping_add(count)
                }
            };
        }
        macro_rules! literal {
            ($root:expr, $offset:expr) => {{
                let found = lookup_root($root, tables, $offset, buf);
                let bits = found & 15;
                // A single literal tree stores its symbol at bit 16. Its low six bits give the shift count.
                buf = buf.wrapping_shr(if SINGLE { found } else { bits });
                n = n.wrapping_sub(bits);
                found
            }};
        }

        // A call can start in the literals of a command, after an output that ended inside them.
        let mut resume = *step == Step::Literals;
        let result: Result<Step, (ErrorKind, u64)> = 'run: loop {
            let (sym, insert, copy) = if resume {
                resume = false;
                (*command_state, *insert_state, *copy_state)
            } else {
                // A block switch of 54 bits when the block ends, then a command symbol of 15 bits.
                if !SINGLE && command_left == 0 {
                    refill!('run, Ok(Step::Command));
                    let used = block_switch(&mut cats[COMMAND], buf, n).unwrap_or(n);
                    consume!(used);
                    command_left = cats[COMMAND].left;
                    command_offset = offsets[COMMAND][cats[COMMAND].current as usize];
                    command_root = root(tables, command_offset);
                }
                if !CHECK_BUFFERED_BITS || n < 15 {
                    refill!('run, Ok(Step::Command));
                }
                let found = CommandEntry(lookup_root(command_root, tables, command_offset, buf));
                if !SINGLE {
                    command_left = command_left.wrapping_sub(1);
                }
                let sym = found.symbol();
                let prefix = found.code_bits();
                let copy_bits = found.copy_bits();
                let take = prefix + copy_bits;
                // The first six insert lengths need no extra bits. Read the command and its copy length together.
                let (insert, copy, extra) = if found.has_direct_insert() && (!CHECK_BUFFERED_BITS || take <= n) {
                    #[expect(clippy::cast_possible_truncation, reason = "a copy length has at most 24 extra bits")]
                    let copy = found.copy_base().wrapping_add((buf >> prefix & mask(copy_bits)) as u32);
                    consume!(take);
                    (sym >> 3 & 7, copy, copy_bits)
                } else {
                    consume!(prefix);
                    let command = COMMANDS[sym as usize];
                    let insert_bits = u32::from(command.insert_bits);
                    if insert_bits + copy_bits > n {
                        refill!('run, {
                            *command_state = sym;
                            Ok(Step::Extra)
                        });
                    }
                    #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
                    let insert = u32::from(command.insert_base).wrapping_add((buf & mask(insert_bits)) as u32);
                    #[expect(clippy::cast_possible_truncation, reason = "each part has at most 24 bits")]
                    let copy = found
                        .copy_base()
                        .wrapping_add((buf >> insert_bits & mask(copy_bits)) as u32);
                    let extra = insert_bits + copy_bits;
                    consume!(extra);
                    (insert, copy, extra)
                };
                if insert as usize > meta_end.wrapping_sub(at) {
                    break 'run Err((ErrorKind::Length, position!().wrapping_sub(u64::from(extra))));
                }
                (sym, insert, copy)
            };

            // The literals, in stretches that stay inside one literal block.
            let mut todo = insert;
            while todo > 0 {
                if !SINGLE && literal_left == 0 {
                    refill!('run, {
                        (*command_state, *insert_state, *copy_state) = (sym, todo, copy);
                        Ok(Step::Literals)
                    });
                    let used = block_switch(&mut cats[LITERAL], buf, n).unwrap_or(n);
                    consume!(used);
                    literal_left = cats[LITERAL].left;
                    let block = cats[LITERAL].current as usize;
                    mode = usize::from(modes[block]);
                    for (code, &tree) in codes.iter_mut().zip(&map_l[64 * block..64 * block + 64]) {
                        *code = offsets[LITERAL][usize::from(tree)];
                    }
                    (first_root, context_roots) = literal_roots(tables, &codes, trees[0]);
                    byte_contexts = context_mask(first_root, context_roots.as_ref());
                }
                let run = todo
                    .min(literal_left)
                    .min(u32::try_from(end.wrapping_sub(at)).unwrap_or(u32::MAX));
                let run_end = at.wrapping_add(run as usize);
                let done = if byte_contexts == u64::MAX {
                    'bytes: {
                        let (groups, tail) = out[at..run_end].as_chunks_mut::<7>();
                        let mut done = 0u32;
                        for group in groups {
                            if n < 56 {
                                refill!('bytes, done);
                            }
                            // A refill supplies at least 56 bits. Reverse each byte without changing their order.
                            group.copy_from_slice(&buf.reverse_bits().swap_bytes().to_le_bytes()[..7]);
                            consume!(56);
                            done = done.wrapping_add(7);
                        }
                        for byte in tail {
                            if n < 8 {
                                refill!('bytes, done);
                            }
                            *byte = buf.to_le_bytes()[0].reverse_bits();
                            consume!(8);
                            done = done.wrapping_add(1);
                        }
                        done
                    }
                } else if let Some(roots) = &context_roots {
                    let (last, before) = context_bytes!();
                    let context = LiteralContext::new(mode);
                    let classes = |byte: u8| context.classes(LITERAL_CLASSES[usize::from(byte)]);
                    let mut recent = classes(last);
                    let mut older = context.older(classes(before));
                    literals!(
                        out[at..run_end],
                        {
                            let id = ((recent | older) & 63) as usize;
                            older = context.older(recent);
                            let found = literal!(roots[id], codes[id]);
                            recent = context.classes(found);
                            found.to_le_bytes()[2]
                        },
                        |group| {
                            // Each confirmed byte gives the next context. Check all three before consuming any bits.
                            let [a, b, c, ..] = buf.reverse_bits().swap_bytes().to_le_bytes();
                            if byte_contexts == 0 {
                                false
                            } else {
                                let second = classes(a);
                                let third = classes(b);
                                let used = (1u64 << ((recent | older) & 63))
                                    | (1u64 << ((second | context.older(recent)) & 63))
                                    | (1u64 << ((third | context.older(second)) & 63));
                                let direct = used & byte_contexts == used;
                                if direct {
                                    *group = [a, b, c];
                                    recent = classes(c);
                                    older = context.older(third);
                                    consume!(24);
                                }
                                direct
                            }
                        }
                    )
                } else {
                    literals!(out[at..run_end], literal!(first_root, codes[0]).to_le_bytes()[2])
                };
                if !SINGLE {
                    literal_left = literal_left.wrapping_sub(done);
                }
                todo = todo.wrapping_sub(done);
                at = at.wrapping_add(done as usize);
                if done < run || at == end {
                    break;
                }
            }
            if todo > 0 {
                (*command_state, *insert_state, *copy_state) = (sym, todo, copy);
                break 'run Ok(Step::Literals);
            }
            if at == meta_end {
                break 'run Ok(Step::Header);
            }

            // The distance, after its block switch, which is a unit of its own.
            if !SINGLE && sym >= IMPLICIT_END && distance_left == 0 {
                refill!('run, {
                    (*command_state, *copy_state) = (sym, copy);
                    Ok(Step::Distance)
                });
                let used = block_switch(&mut cats[DISTANCE], buf, n).unwrap_or(n);
                consume!(used);
                distance_left = cats[DISTANCE].left;
                (first_distance, distance_contexts) = distance_codes(cats[DISTANCE].current);
            }
            // A refusal from here gives the bit where the distance starts: before the bits that it took.
            let mut taken = 0;
            macro_rules! mark {
                () => {
                    position!().wrapping_sub(u64::from(taken))
                };
            }
            let written = written_base.wrapping_add(at as u64);
            let distance = if sym < IMPLICIT_END {
                distances[0]
            } else {
                // A distance takes at most 15 code bits and 24 extra bits.
                if !CHECK_BUFFERED_BITS || n < 39 {
                    refill!('run, {
                        (*command_state, *copy_state) = (sym, copy);
                        Ok(Step::Distance)
                    });
                }
                let (offset, code_root) = if let Some((offsets, roots)) = &distance_contexts {
                    let context = copy.min(5).wrapping_sub(2) as usize & 3;
                    (offsets[context], roots[context])
                } else {
                    first_distance
                };
                let found = DistanceEntry(lookup_root(code_root, tables, offset, buf));
                let len = found.code_bits();
                let extra_bits = found.extra_bits();
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the extra distance field has at most 24 bits"
                )]
                let extra = (buf.wrapping_shr(len) & mask(extra_bits)) as u32;
                let Some(distance) = found.distance(extra, postfix, direct, &distances) else {
                    break 'run Err((ErrorKind::Distance, mark!()));
                };
                taken = len + extra_bits;
                consume!(taken);
                if !SINGLE {
                    distance_left = distance_left.wrapping_sub(1);
                }
                if found.updates_history() && u64::from(distance) <= written.min(window) {
                    distances = [distance, distances[0], distances[1], distances[2]];
                }
                distance
            };

            // The copy, or the word of the dictionary past the farthest distance.
            let max = written.min(window);
            let room = end.wrapping_sub(at);
            let left = meta_end.wrapping_sub(at);
            let len = if u64::from(distance) <= max {
                if copy as usize > left {
                    break 'run Err((ErrorKind::Length, mark!()));
                }
                let (len, distance) = (copy as usize, distance as usize);
                if len > room {
                    (*command_state, *copy_state, *distance_state) = (sym, copy, distance);
                    break 'run Ok(Step::Copy);
                }
                copy_ring(out, at, distance, len);
                len
            } else {
                let len = match dictionary_word(copy as usize, u64::from(distance) - max - 1, word) {
                    Ok(len) => len,
                    Err(kind) => break 'run Err((kind, mark!())),
                };
                if len > left {
                    break 'run Err((ErrorKind::Length, mark!()));
                }
                if len > room {
                    *word_len = len;
                    *word_at = 0;
                    break 'run Ok(Step::Word);
                }
                put_word(out, at, word, len);
                len
            };
            at = at.wrapping_add(len);
            if at == meta_end {
                break 'run Ok(Step::Header);
            }
        };
        (r.buf, r.n, r.rest) = (buf, n, rest);
        (*p1, *p2) = context_bytes!();
        *pos = at;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the bytes left in a meta-block are at most 2^24"
        )]
        let left = (meta_end - at) as u32;
        *meta_left = left;
        *total = written_base + at as u64;
        if !SINGLE {
            for (cat, left) in cats.iter_mut().zip([literal_left, command_left, distance_left]) {
                cat.left = left;
            }
            *literal_codes = codes;
            *literal_mode = mode;
        }
        *last_distances = distances;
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

    /// Reads consecutive headers and stored blocks without returning to the command decoder between them.
    fn frame(
        &mut self,
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<Option<Status>, Stop> {
        if self.step == Step::Stream {
            r.refill();
            let bits = r.peek_some(7);
            let (len, wbits) = window_header(bits);
            r.peek(len)?;
            if wbits == 0 {
                return Err(Stop::Refuse(ErrorKind::Header));
            }
            // The window of `decode` is the ring `out`, with 16 bytes past the window of the stream, so a copy
            // that writes past its end never overwrites a byte that a later copy reads.
            if self.filled.is_none() && 1 << wbits > out.len() {
                return Err(Stop::Refuse(ErrorKind::Window));
            }
            r.consume(len);
            self.window_size = (1 << wbits) - 16;
            self.step = Step::Header;
        }
        loop {
            if self.step == Step::Header {
                let start = r.position();
                self.header(r).map_err(|stop| stop.at(start))?;
            }
            match self.step {
                Step::Uncompressed => {
                    // The data starts at a byte boundary, so the whole bytes of the buffer go back to the input. Only the
                    // bytes that an earlier call read stay in the buffer.
                    r.unread::<true>();
                    while self.left > 0 {
                        if *pos == end {
                            return Ok(Some(Status::Output));
                        }
                        // After the bytes of the bit buffer, a stretch of the input moves at once. A byte past the work
                        // limit or the input goes through `put` and `byte`, which give its refusal or `Input`.
                        let len = (self.left as usize).min(end - *pos).min(r.rest.len()).min(self.work);
                        if r.n == 0 && len > 0 {
                            out[*pos..*pos + len].copy_from_slice(&r.rest[..len]);
                            r.rest = &r.rest[len..];
                            // The bits above the valid bits were of the bytes that the copy took.
                            r.buf = 0;
                            self.work -= len;
                            self.total += len as u64;
                            #[expect(clippy::cast_possible_truncation, reason = "a meta-block has at most 2^24 bytes")]
                            let copied = len as u32;
                            self.left -= copied;
                            *pos += len;
                            // The final empty meta-block and its padding occupy one byte after stored data.
                            // No later literal needs the last two output bytes.
                            if self.left == 0
                                && let Some((&3, rest)) = r.rest.split_first()
                            {
                                r.rest = rest;
                                self.step = Step::Done;
                                return Ok(Some(Status::Done));
                            }
                            self.p2 = if len >= 2 { out[*pos - 2] } else { self.p1 };
                            self.p1 = out[*pos - 1];
                            continue;
                        }
                        let unit = r.position();
                        let Some(byte) = r.byte() else {
                            return Err(Stop::Input);
                        };
                        self.put(out, pos, byte, unit)?;
                    }
                    self.end_meta_block();
                }
                Step::End => {
                    // The final byte already holds the padding after the last field.
                    r.align().map_err(|stop| stop.at(r.position()))?;
                    self.step = Step::Done;
                    return Ok(Some(Status::Done));
                }
                Step::Done => return Ok(Some(Status::Done)),
                _ => return Ok(None),
            }
        }
    }

    /// The meta-block header up to its data or its first code: one unit of at most 31 bits.
    fn header(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        if r.n < 31 {
            r.refill();
        }
        let mut at = 0;
        let mut field = |bits: u32| -> Result<u32, Stop> {
            if at + bits > r.n {
                return Err(Stop::Input);
            }
            #[expect(clippy::cast_possible_truncation, reason = "a header field has at most 24 bits")]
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
        let width = nibbles * 4;
        let len = meta_length(width, field(width)?).ok_or(Stop::Refuse(ErrorKind::Header))?;
        let uncompressed = !last && field(1)? == 1;
        r.consume(at);
        self.last = last;
        self.left = len;
        if uncompressed {
            r.align()?;
            self.step = Step::Uncompressed;
        } else {
            self.used = 0;
            self.has_byte_code = false;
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

    fn after_map(&mut self, map: usize, arena: usize) {
        if map == 0 {
            self.step = Step::Trees(1);
        } else {
            // The codes of the meta-block take wide roots if their worst case fits the arena, so a wide root never
            // refuses a stream that fits with narrow roots.
            let wide = self.trees[0] as usize * WIDE_LITERAL
                + self.cats[COMMAND].types as usize * WIDE_COMMAND
                + self.trees[1] as usize * WIDE_DISTANCE;
            self.command_bits = if wide <= arena { WIDE_BITS } else { ROOT_BITS };
            // Each extra entry costs one table write. A symbol that fits the wider root saves a second lookup.
            let extra_entries = (self.trees[0] + self.trees[1]) as usize * (WIDE - ROOT);
            self.root_bits = if self.left as usize >= extra_entries {
                self.command_bits
            } else {
                ROOT_BITS
            };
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

/// Copies `len` bytes from `distance` bytes behind `at` in `out`. A source before the start of `out` continues from
/// its end, where the window of [`Decoder::decode`] keeps its older bytes.
#[inline(always)]
fn copy_ring(out: &mut [u8], at: usize, distance: usize, len: usize) {
    if distance <= at {
        copy_back(out, at, distance, len);
        return;
    }
    // Only the window of `decode` holds a source behind `at`, and the window holds each valid distance.
    assert!(distance <= out.len(), "the window holds each distance");
    // The source is ahead of the destination, so a forward copy reads each byte before a write reaches it.
    let from = at + out.len() - distance;
    let first = (out.len() - from).min(len);
    out.copy_within(from..from + first, at);
    if len > first {
        copy_back(out, at + first, distance, len - first);
    }
}

/// Copies a match from earlier bytes in `out`. A short copy can write up to 15 bytes past the match.
#[inline(always)]
fn copy_back(out: &mut [u8], pos: usize, distance: usize, len: usize) {
    let source = pos - distance;
    if distance >= len {
        // All match bytes already exist. A fixed-size copy reads its source before it writes its destination.
        let room = out.len() - pos;
        match len {
            1..=16 if room >= 16 => out.copy_within(source..source + 16, pos),
            17..=32 if room >= 32 => out.copy_within(source..source + 32, pos),
            _ => {
                let (history, next) = out.split_at_mut(pos);
                next[..len].copy_from_slice(&history[source..source + len]);
            }
        }
        return;
    }
    let room = pos
        .checked_add(len)
        .and_then(|end| end.checked_add(16))
        .is_some_and(|end| end <= out.len());
    if room {
        chunks::copy(out, pos, distance, len);
    } else if distance == 1 {
        let byte = out[source];
        out[pos..pos + len].fill(byte);
    } else {
        for at in pos..pos + len {
            out[at] = out[at - distance];
        }
    }
}

/// Writes the first `len` bytes of `word` at `at`, in chunks of 16 bytes while `out` has room for them, as a copy
/// writes past its end.
#[inline(always)]
fn put_word(out: &mut [u8], at: usize, word: &[u8; WORD_BUFFER], len: usize) {
    if let Some(dst) = out.get_mut(at..at + len.next_multiple_of(16)) {
        for (to, from) in dst.as_chunks_mut::<16>().0.iter_mut().zip(word.as_chunks::<16>().0) {
            *to = *from;
        }
    } else {
        out[at..at + len].copy_from_slice(&word[..len]);
    }
}

/// The loop of the fast path compiled for BMI2, as in the DEFLATE decoder.
#[cfg(target_arch = "x86_64")]
#[expect(unsafe_code, reason = "the BMI2 copy of the loop runs only on a CPU that has BMI2")]
mod bmi2 {
    use super::{Reader, State, Stop};

    /// Runs the loop of the fast path, or gives `None` if the CPU does not have BMI2.
    #[inline(always)]
    pub(super) fn commands<const N: usize, const C: usize, const SINGLE: bool>(
        state: &mut State,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Option<Result<(), Stop>> {
        // The macro of `std` caches its detection. BMI2 implies no other feature.
        let bmi2 = cfg_select! {
            feature = "std" => std::arch::is_x86_feature_detected!("bmi2"),
            _ => cfg!(target_feature = "bmi2"),
        };
        // SAFETY: the CPU has BMI2.
        bmi2.then(|| unsafe { run::<N, C, SINGLE>(state, tables, r, out, pos, end) })
    }

    /// # Safety
    ///
    /// The CPU must support BMI2.
    #[target_feature(enable = "bmi2")]
    #[inline(never)]
    fn run<const N: usize, const C: usize, const SINGLE: bool>(
        state: &mut State,
        tables: &[u32],
        r: &mut Reader<'_>,
        out: &mut [u8],
        pos: &mut usize,
        end: usize,
    ) -> Result<(), Stop> {
        state.fast_commands::<N, C, SINGLE>(tables, r, out, pos, end)
    }
}

/// The copies in chunks of 16 bytes, which check their bounds once for each copy.
#[expect(
    unsafe_code,
    reason = "each chunk stays in `out`: the copy checked `distance <= pos` and `pos + len + 16 <= out.len()`, and a \
              chunk starts before `pos + len`"
)]
mod chunks {
    /// Copies `len` bytes from `distance` bytes behind `pos` in chunks of 16 bytes, which write up to 15 bytes past
    /// the copy. A chunk reads only bytes before it, so the copy repeats a source shorter than itself.
    ///
    /// # Panics
    ///
    /// If `distance` is zero or passes `pos`, or `out` has no room for 16 bytes past the copy. The caller checked
    /// each, so these checks fold into its own.
    #[inline(always)]
    pub(super) fn copy(out: &mut [u8], pos: usize, distance: usize, len: usize) {
        assert!(
            distance != 0
                && distance <= pos
                && pos
                    .checked_add(len)
                    .and_then(|end| end.checked_add(16))
                    .is_some_and(|end| end <= out.len()),
            "the copy has its room"
        );
        let base = out.as_mut_ptr();
        let (mut at, mut distance) = (0, distance);
        // Below 16, a chunk gives `distance` right bytes, and the bytes so far repeat the source, so the next chunk
        // can read twice as far back and give twice as many.
        while distance < 16 && at < len {
            // SAFETY: `at < len`, so the chunk at `pos + at` ends before `pos + len + 16`, which is in `out`. The
            // chunk that it reads starts at `pos - distance` of the call, as `at` grows with `distance`.
            unsafe {
                let chunk = base.add(pos + at - distance).cast::<[u8; 16]>().read_unaligned();
                base.add(pos + at).cast::<[u8; 16]>().write_unaligned(chunk);
            }
            at += distance;
            distance *= 2;
        }
        while at < len {
            // SAFETY: as above, and the chunk that it reads ends at most at `pos + at`.
            unsafe {
                let chunk = base.add(pos + at - distance).cast::<[u8; 16]>().read_unaligned();
                base.add(pos + at).cast::<[u8; 16]>().write_unaligned(chunk);
            }
            at += 16;
        }
    }
}

/// A block switch of `category` from the bits of `buf`, of which `n` are valid: its type code and its count, one
/// unit of at most 54 bits. Gives the bits that it takes, or `None` and no change when `n` holds fewer.
#[inline(always)]
fn block_switch(category: &mut Category, buf: u64, n: u32) -> Option<u32> {
    let found = lookup(&category.type_table, buf, ROOT_BITS);
    let type_len = found & 0xff;
    let counted = lookup(&category.count_table, buf >> type_len, ROOT_BITS);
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

/// Resolves the first literal root once. Only a block with different codes needs a root for each context.
fn literal_roots<'t, const N: usize>(
    tables: &'t [u32],
    codes: &[u32; 64],
    trees: u32,
) -> (&'t [u32; N], Option<[&'t [u32; N]; 64]>) {
    let contexts =
        (trees > 1 && codes.iter().any(|&code| code != codes[0])).then(|| codes.map(|code| root(tables, code)));
    (root(tables, codes[0]), contexts)
}

/// Bit `i` is set when context `i` uses the full eight-bit alphabet.
fn byte_context_mask<const N: usize>(first: &[u32; N], contexts: Option<&[&[u32; N]; 64]>) -> u64 {
    // In canonical order, the all-zero and all-one codes have the shortest and longest lengths.
    // If both lengths are eight, all 256 literals have their symbol value as their eight-bit code.
    let byte_code = |root: &[u32; N]| root[0] & 15 == 8 && root[N - 1] & 15 == 8;
    match contexts {
        None => {
            if byte_code(first) {
                u64::MAX
            } else {
                0
            }
        }
        Some(roots) => roots
            .iter()
            .rev()
            .fold(0, |mask, root| (mask << 1) | u64::from(byte_code(root))),
    }
}

/// The root of the code at `offset` in the arena.
fn root<const N: usize>(tables: &[u32], offset: u32) -> &[u32; N] {
    tables[offset as usize..]
        .first_chunk()
        .expect("each code that a block uses has its table in the arena")
}

/// A distance table leaf holds the four-bit prefix length, the five-bit extra width, and a 23-bit payload.
/// The payload gives the base directly when it fits. Its top bit marks a recent or long distance symbol.
#[derive(Clone, Copy)]
struct DistanceEntry(u32);

impl DistanceEntry {
    const SYMBOL: u32 = 1 << 22;

    fn encode(len: u32, symbol: u32, postfix: u32, direct: u32) -> u32 {
        let bits = distance_bits(symbol, postfix, direct);
        let payload = if symbol < 16 {
            Self::SYMBOL | symbol
        } else {
            // Each symbol from 16 gives a positive distance.
            let base = far_distance(symbol, 0, postfix, direct);
            if base < Self::SYMBOL {
                base
            } else {
                Self::SYMBOL | symbol
            }
        };
        (payload << 9) | (bits << 4) | len
    }

    const fn code_bits(self) -> u32 {
        self.0 & 15
    }

    const fn extra_bits(self) -> u32 {
        (self.0 >> 4) & 31
    }

    const fn updates_history(self) -> bool {
        self.0 >> 9 != Self::SYMBOL
    }

    #[inline(always)]
    fn distance(self, extra: u32, postfix: u32, direct: u32, last: &[u32; 4]) -> Option<u32> {
        let payload = self.0 >> 9;
        if payload < Self::SYMBOL {
            Some(payload.wrapping_add(extra.wrapping_shl(postfix)))
        } else {
            distance_of(payload ^ Self::SYMBOL, extra, postfix, direct, last)
        }
    }
}

/// The extra bits of a distance code.
#[inline(always)]
const fn distance_bits(code: u32, postfix: u32, direct: u32) -> u32 {
    // `direct` is at most 120 and `postfix` at most 3, so nothing wraps.
    if code < 16u32.wrapping_add(direct) {
        0
    } else {
        code.wrapping_sub(direct)
            .wrapping_sub(16)
            .wrapping_shr(postfix.wrapping_add(1))
            .wrapping_add(1)
    }
}

/// The distance of a code and its extra bits, RFC 7932 Section 4, or `None` for a distance of zero or less.
#[inline(always)]
fn distance_of(code: u32, extra: u32, postfix: u32, direct: u32, last: &[u32; 4]) -> Option<u32> {
    const INDEX: [usize; 16] = [0, 1, 2, 3, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1];
    const DELTA: [i64; 16] = [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];
    // `direct` is at most 120, `postfix` at most 3, and `extra` has at most 24 bits, so nothing wraps.
    if code < 16 {
        let distance = i64::from(last[INDEX[code as usize]]).wrapping_add(DELTA[code as usize]);
        return u32::try_from(distance).ok().filter(|&distance| distance > 0);
    }
    Some(far_distance(code, extra, postfix, direct))
}

/// The distance of a symbol from 16 upward, including the direct distance codes.
#[inline(always)]
const fn far_distance(code: u32, extra: u32, postfix: u32, direct: u32) -> u32 {
    if code < 16u32.wrapping_add(direct) {
        return code.wrapping_sub(15);
    }
    let rest = code.wrapping_sub(direct).wrapping_sub(16);
    let bits = rest.wrapping_shr(postfix.wrapping_add(1)).wrapping_add(1);
    let high = rest.wrapping_shr(postfix);
    let low = rest & 1u32.wrapping_shl(postfix).wrapping_sub(1);
    let offset = (2 + (high & 1)).wrapping_shl(bits).wrapping_sub(4);
    offset
        .wrapping_add(extra)
        .wrapping_shl(postfix)
        .wrapping_add(low)
        .wrapping_add(direct)
        .wrapping_add(1)
}

/// The dictionary word of a copy of `len` bytes and the word ID `id`, after its transform, in `word`. Gives the
/// length of the word.
#[cold]
fn dictionary_word(len: usize, id: u64, word: &mut [u8; WORD_BUFFER]) -> Result<usize, ErrorKind> {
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
    Ok(transform.apply(&DICTIONARY[start..], len, word))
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
    let mut first = 0;
    for value in map {
        let at = usize::from(*value);
        if at != 0 {
            let next = order[at];
            if at > 1 {
                order.copy_within(1..at, 2);
            }
            order[1] = first;
            first = next;
        }
        *value = first;
    }
}
