//! Raw DEFLATE encoding into caller-owned buffers. See [`Encoder`].

use core::fmt;

use super::parse::{AHEAD, BLOCK_MAX, BLOCK_MIN, Chain, LEN_SLOT, Matcher, Seq, dist_slot};
use super::table::{DIST_BASE, DIST_EXTRA, LENGTH_BASE, LENGTH_EXTRA};
use super::{Flush, ORDER, Progress, Status, WINDOW};
use crate::huffman::Ranking;

/// The window of a session: 32 KiB of history or the open block, and the input that the parser has not
/// reached. A slide keeps at most the longest block and [`AHEAD`], so it frees at least 32 KiB.
const CAP: usize = 1 << 17;
const _: () = assert!(CAP >= BLOCK_MAX + AHEAD + WINDOW && BLOCK_MAX >= WINDOW);

/// The longest literal and length codeword. At 14 bits, one flush of the bit buffer holds four literals,
/// as in libdeflate.
const LITLEN_LEN_MAX: u32 = 14;
const DIST_LEN_MAX: u32 = 15;
const CODES_LEN_MAX: u32 = 7;

/// The bytes past the end of a write that the 8-byte stores of the bit buffer can change.
const SLACK: usize = 8;

/// The largest emission: a block of [`BLOCK_MAX`] bytes in stored blocks, and the stores of its last flush.
const PENDING: usize = BLOCK_MAX + 5 * BLOCK_MAX.div_ceil(65_535) + 1 + SLACK;

/// A level of compression, on the scale of zlib.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Level {
    /// Level 1, the fastest.
    L1,
    /// Level 6, zlib's default.
    L6,
    /// Level 9, the deepest match search.
    L9,
}

impl Level {
    /// The parameters of the chain parser, or `None` for the hash table of level 1.
    const fn chain(self) -> Option<Chain> {
        match self {
            Self::L1 => None,
            Self::L6 => Some(Chain { depth: 16, nice: 48 }),
            Self::L9 => Some(Chain { depth: 48, nice: 96 }),
        }
    }
}

/// Where the stream is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The stream takes input.
    Open,
    /// A call with this flush read all of its input. The flush ends before the stream takes more input.
    Ending(Flush),
    /// The last block and its padding are written, or in the pending bytes.
    Done,
}

/// The codes of a block: the codeword length and the bit-reversed codeword of each symbol.
struct Code {
    litlen_lens: [u8; 288],
    litlen: [u16; 288],
    dist_lens: [u8; 32],
    dist: [u16; 32],
}

/// The fixed code of RFC 1951 §3.2.6.
static FIXED: Code = {
    let mut code = Code {
        litlen_lens: [8; 288],
        litlen: [0; 288],
        dist_lens: [5; 32],
        dist: [0; 32],
    };
    let mut symbol = 144;
    while symbol < 288 {
        code.litlen_lens[symbol] = match symbol {
            144..256 => 9,
            256..280 => 7,
            _ => 8,
        };
        symbol += 1;
    }
    codewords(&code.litlen_lens, &mut code.litlen);
    codewords(&code.dist_lens, &mut code.dist);
    code
};

/// The dynamic header of a block: its code-length code and the run-length items of its codeword lengths.
struct Header {
    /// `HLIT + 257`, `HDIST + 1`, and `HCLEN + 4`.
    counts: (usize, usize, usize),
    /// The codeword lengths in the order of the header, and 8 bytes past them that no length equals, so a run
    /// stops at the end.
    all: [u8; 286 + 30 + 8],
    /// Each item: a code-length symbol in the low 5 bits, and the value of its extra bits above them.
    items: [u16; 286 + 30],
    len: usize,
    lens: [u8; 19],
    /// The code-length symbols with a codeword, in order.
    used: [u16; 19],
    used_len: usize,
    /// The bits of the header after the block type.
    bits: u32,
}

/// The extra bits of each code-length symbol.
const fn codes_extra(symbol: usize) -> u32 {
    match symbol {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    }
}

impl Header {
    const NEW: Self = Self {
        counts: (0, 0, 0),
        all: [0; 286 + 30 + 8],
        items: [0; 286 + 30],
        len: 0,
        lens: [0; 19],
        used: [0; 19],
        used_len: 0,
        bits: 0,
    };

    /// Plans the header of the code `litlen_lens` and `dist_lens`.
    #[expect(clippy::cast_possible_truncation, reason = "a repeat is at most 138")]
    fn plan(&mut self, litlen_lens: &[u8; 288], dist_lens: &[u8; 32], ranking: &mut Ranking) {
        let used = |lens: &[u8]| lens.iter().rposition(|&len| len > 0).map_or(0, |last| last + 1);
        let counts_lit = used(&litlen_lens[..286]).max(257);
        let counts_dist = used(&dist_lens[..30]).max(1);
        let total = counts_lit + counts_dist;
        self.all[..counts_lit].copy_from_slice(&litlen_lens[..counts_lit]);
        self.all[counts_lit..total].copy_from_slice(&dist_lens[..counts_dist]);
        self.all[total..total + 8].fill(u8::MAX);
        let (all, items) = (&self.all, &mut self.items);
        let mut freqs = [0u32; 19];
        let mut len_items = 0;
        let mut push = |symbol: usize, extra: usize| {
            items[len_items] = (symbol | extra << 5) as u16;
            len_items += 1;
            freqs[symbol] += 1;
        };
        let mut i = 0;
        while i < total {
            let len = all[i];
            // The run of `len` from `i`, 8 lengths at a time: the first byte that differs ends it.
            let mut run = 0;
            loop {
                let word = u64::from_le_bytes(*all[i + run..].first_chunk().expect("the padding holds 8 bytes"));
                let differ = word ^ (u64::from(len) * 0x0101_0101_0101_0101);
                if differ != 0 {
                    run += (differ.trailing_zeros() / 8) as usize;
                    break;
                }
                run += 8;
            }
            let mut left = run;
            if len == 0 {
                while left >= 11 {
                    let repeat = left.min(138);
                    push(18, repeat - 11);
                    left -= repeat;
                }
                if left >= 3 {
                    push(17, left - 3);
                    left = 0;
                }
            } else {
                push(usize::from(len), 0);
                left -= 1;
                while left >= 3 {
                    let repeat = left.min(6);
                    push(16, repeat - 3);
                    left -= repeat;
                }
            }
            for _ in 0..left {
                push(usize::from(len), 0);
            }
            i += run;
        }
        self.counts = (counts_lit, counts_dist, 0);
        self.len = len_items;
        self.used_len = ranking.rank(&freqs, &mut self.used);
        ranking.lengths(CODES_LEN_MAX, &mut self.lens);
        let counts_codes = ORDER
            .iter()
            .rposition(|&symbol| self.lens[symbol] > 0)
            .map_or(0, |last| last + 1);
        self.counts.2 = counts_codes.max(4);
        self.bits = 5 + 5 + 4 + 3 * self.counts.2 as u32;
        for (symbol, &freq) in freqs.iter().enumerate() {
            self.bits += freq * (u32::from(self.lens[symbol]) + codes_extra(symbol));
        }
    }
}

/// A target of the bit buffer: the caller's output or the pending bytes, from `at`.
struct Out<'o> {
    buf: &'o mut [u8],
    at: usize,
    bits: u64,
    /// The valid bits of `bits`, at most 63. The bits above them are zero.
    n: u32,
}

impl Out<'_> {
    #[inline(always)]
    const fn put(&mut self, value: u64, count: u32) {
        self.bits |= value << self.n;
        self.n += count;
    }

    /// Stores 8 bytes and keeps the bits past the whole bytes.
    #[inline(always)]
    fn flush(&mut self) {
        self.buf[self.at..self.at + 8].copy_from_slice(&self.bits.to_le_bytes());
        let whole = self.n >> 3;
        self.at += whole as usize;
        self.bits >>= whole << 3;
        self.n &= 7;
    }

    /// Pads the bits with zeros to the next byte boundary and stores them.
    fn align(&mut self) {
        self.n = (self.n + 7) & !7;
        self.flush();
    }
}

/// The bits of `bytes` in stored blocks, after `n` bits of the current byte.
fn stored_bits(n: u32, bytes: usize) -> u64 {
    let mut at = u64::from(n);
    let start = at;
    let mut left = bytes;
    loop {
        let chunk = left.min(65_535);
        at = (at + 3).next_multiple_of(8) + 32 + 8 * chunk as u64;
        left -= chunk;
        if left == 0 {
            return at - start;
        }
    }
}

/// The kind of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Stored,
    Fixed,
    Dynamic,
}

/// A raw DEFLATE encoder for one stream at a time, about 650 KiB.
///
/// Call [`encode`](Self::encode) until it gives [`Status::Done`]. One call with the whole input,
/// [`Flush::Finish`], and an output of [`bound`](Self::bound) bytes encodes the stream at once, and copies
/// no input. A session gives the input in pieces and can give a short output. Each split of the input and of
/// the output gives the bytes of one call, so two encodes of one input at one level give equal bytes.
pub struct Encoder {
    m: Matcher,
    /// The data of a session: 32 KiB of history or the open block, then the input that is not parsed yet.
    window: [u8; CAP],
    /// The bytes of a block or a flush that the output could not hold.
    pending: [u8; PENDING],
    s: State,
    w: Work,
}

/// The state of a stream.
struct State {
    level: Level,
    stage: Stage,
    /// The window bytes in use.
    filled: usize,
    /// The bits after the last whole byte written.
    bits: u64,
    n: u32,
    /// The unread pending bytes.
    pending: (usize, usize),
    /// Data entered the stream after the last sync flush or the start.
    unsynced: bool,
    /// The stream took input or wrote output.
    started: bool,
    read: u64,
    written: u64,
}

/// The work arrays of the blocks. Each block fills the parts that it reads, so a new stream clears none.
struct Work {
    /// The dynamic code of the last block, and its symbols with a codeword.
    code: Code,
    used_litlen: [u16; 288],
    used_dist: [u16; 32],
    header: Header,
    ranking: Ranking,
}

impl Work {
    const NEW: Self = Self {
        code: Code {
            litlen_lens: [0; 288],
            litlen: [0; 288],
            dist_lens: [0; 32],
            dist: [0; 32],
        },
        used_litlen: [0; 288],
        used_dist: [0; 32],
        header: Header::NEW,
        ranking: Ranking::NEW,
    };
}

impl State {
    const fn new(level: Level) -> Self {
        Self {
            level,
            stage: Stage::Open,
            filled: 0,
            bits: 0,
            n: 0,
            pending: (0, 0),
            unsynced: false,
            started: false,
            read: 0,
            written: 0,
        }
    }
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("level", &self.s.level)
            .field("read", &self.s.read)
            .field("written", &self.s.written)
            .field("stage", &self.s.stage)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder at the start of a stream at `level`.
    #[must_use]
    #[expect(
        clippy::large_unopt_stack_frames,
        reason = "the caller places the encoder; `in_box` uses no stack for it"
    )]
    pub const fn new(level: Level) -> Self {
        Self {
            m: Matcher::NEW,
            window: [0; CAP],
            pending: [0; PENDING],
            s: State::new(level),
            w: Work::NEW,
        }
    }

    /// Initializes the caller's box at `level`. The match tables and buffers stay off the thread stack.
    #[cfg(feature = "std")]
    #[must_use]
    #[expect(unsafe_code, reason = "write_at initializes the entire boxed encoder")]
    pub fn in_box(mut storage: std::boxed::Box<core::mem::MaybeUninit<Self>>, level: Level) -> std::boxed::Box<Self> {
        // SAFETY: The box owns aligned space for one encoder.
        unsafe {
            Self::write_at(storage.as_mut_ptr(), level);
            storage.assume_init()
        }
    }

    /// Initializes an encoder at its final address.
    ///
    /// # Safety
    /// `dst` must point to aligned, writable storage for one encoder under exclusive access.
    #[cfg(feature = "std")]
    #[expect(unsafe_code, reason = "each field is initialized inside the caller's allocation")]
    pub(crate) unsafe fn write_at(dst: *mut Self, level: Level) {
        // SAFETY: Each projection addresses a separate field. Both buffers contain bytes.
        unsafe {
            Matcher::write_at(&raw mut (*dst).m);
            (&raw mut (*dst).window).write_bytes(0, 1);
            (&raw mut (*dst).pending).write_bytes(0, 1);
            (&raw mut (*dst).s).write(State::new(level));
            (&raw mut (*dst).w).write(Work::NEW);
        }
    }

    /// The most bytes that a stream of `len` input bytes takes, when no call gives [`Flush::Sync`]. An output
    /// of this length holds the whole stream in one call.
    #[must_use]
    pub const fn bound(len: usize) -> usize {
        // Each block but the last holds at least `BLOCK_MIN` bytes, and no block takes more than its stored
        // form: 5 bytes for each 65,535 bytes, and the byte that its header starts in. The stores of the bit
        // buffer need `SLACK` bytes past the end.
        let blocks = len / BLOCK_MIN + 1;
        len.saturating_add(6 * (blocks + len / 65_535 + 1) + SLACK)
    }

    /// Returns to the start of a stream at `level`. The tables need no clearing, so a reset costs no work
    /// for the size of the encoder.
    pub fn reset(&mut self, level: Level) {
        self.m.reset();
        self.s = State::new(level);
    }

    /// Encodes `input` into `output`. `flush` tells what the input ends with.
    ///
    /// A call that gives [`Status::Input`] read all of its input. With [`Flush::Sync`], the output then
    /// holds all of the input so far. A call that gives [`Status::Output`] filled the output: call again with
    /// more output, the unread input, and the same flush. A flush takes effect when a call reads all of its
    /// input. After that, a call with [`Flush::Finish`] reads no more input until [`Status::Done`].
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        let progress = if flush == Flush::Finish && !self.s.started {
            self.once(input, output)
        } else {
            self.session(input, output, 0, flush)
        };
        self.s.started = true;
        self.s.read += progress.read as u64;
        self.s.written += progress.written as u64;
        progress
    }

    /// Encodes a whole stream from the caller's input, which the parser reads in place. If a block does not
    /// fit the output, the rest of the stream goes on as a session.
    fn once(&mut self, input: &[u8], output: &mut [u8]) -> Progress {
        let chain = self.s.level.chain();
        let end = Some(input.len());
        self.m.fit(input.len());
        let mut written = 0;
        loop {
            let last = !self.m.parse(input, input.len(), end, chain);
            let direct = Self::end_block(
                &mut self.m,
                &mut self.s,
                &mut self.w,
                &mut self.pending,
                input,
                last,
                output,
                &mut written,
            );
            if last {
                self.s.stage = Stage::Done;
                written += self.drain(&mut output[written..]);
                let status = if self.s.pending.0 < self.s.pending.1 {
                    Status::Output
                } else {
                    Status::Done
                };
                return Progress {
                    read: input.len(),
                    written,
                    status,
                };
            }
            if !direct {
                // The rest goes through the window, after the history that it can match.
                let pos = self.m.pos;
                let from = pos.saturating_sub(WINDOW);
                self.window[..pos - from].copy_from_slice(&input[from..pos]);
                self.s.filled = pos - from;
                self.m.shift(from);
                let rest = self.session(&input[pos..], output, written, Flush::Finish);
                return Progress {
                    read: pos + rest.read,
                    ..rest
                };
            }
        }
    }

    /// Takes the input through the window. `written` counts the output that this call wrote before.
    fn session(&mut self, input: &[u8], output: &mut [u8], mut written: usize, flush: Flush) -> Progress {
        let chain = self.s.level.chain();
        let mut read = 0;
        loop {
            written += self.drain(&mut output[written..]);
            if self.s.pending.0 < self.s.pending.1 {
                return Progress {
                    read,
                    written,
                    status: Status::Output,
                };
            }
            let filled = self.s.filled;
            match self.s.stage {
                Stage::Done => {
                    return Progress {
                        read,
                        written,
                        status: Status::Done,
                    };
                }
                Stage::Ending(kind) => {
                    // A stream that ends before its first parse is whole.
                    if kind == Flush::Finish && self.m.pos == 0 && self.m.stream == 0 {
                        self.m.fit(filled);
                    }
                    let data = &self.window[..filled];
                    let end = Some(filled);
                    if self.m.pos < filled && self.m.parse(data, filled, end, chain) {
                        Self::end_block(
                            &mut self.m,
                            &mut self.s,
                            &mut self.w,
                            &mut self.pending,
                            data,
                            false,
                            output,
                            &mut written,
                        );
                        continue;
                    }
                    if kind == Flush::Finish {
                        Self::end_block(
                            &mut self.m,
                            &mut self.s,
                            &mut self.w,
                            &mut self.pending,
                            data,
                            true,
                            output,
                            &mut written,
                        );
                        self.s.stage = Stage::Done;
                        continue;
                    }
                    if self.m.pos > self.m.block.start {
                        Self::end_block(
                            &mut self.m,
                            &mut self.s,
                            &mut self.w,
                            &mut self.pending,
                            data,
                            false,
                            output,
                            &mut written,
                        );
                        continue;
                    }
                    Self::marker(&mut self.s, &mut self.pending, output, &mut written);
                    self.s.unsynced = false;
                    self.s.stage = Stage::Open;
                }
                Stage::Open => {
                    if read < input.len() {
                        if filled == CAP {
                            self.slide();
                        }
                        let filled = self.s.filled;
                        let n = (CAP - filled).min(input.len() - read);
                        self.window[filled..filled + n].copy_from_slice(&input[read..read + n]);
                        self.s.filled += n;
                        read += n;
                        self.s.unsynced = true;
                    }
                    if read == input.len() && flush != Flush::None {
                        if flush == Flush::Sync && !self.s.unsynced {
                            return Progress {
                                read,
                                written,
                                status: Status::Input,
                            };
                        }
                        self.s.stage = Stage::Ending(flush);
                        continue;
                    }
                    let filled = self.s.filled;
                    let limit = filled.saturating_sub(AHEAD);
                    if self.m.pos < limit {
                        let data = &self.window[..filled];
                        if self.m.parse(data, limit, None, chain) {
                            Self::end_block(
                                &mut self.m,
                                &mut self.s,
                                &mut self.w,
                                &mut self.pending,
                                data,
                                false,
                                output,
                                &mut written,
                            );
                        }
                        continue;
                    }
                    if read == input.len() {
                        return Progress {
                            read,
                            written,
                            status: Status::Input,
                        };
                    }
                }
            }
        }
    }

    /// Drops the start of a full window: the bytes before the open block and before the last 32 KiB.
    fn slide(&mut self) {
        let from = self.m.block.start.min(self.m.pos.saturating_sub(WINDOW));
        self.window.copy_within(from..self.s.filled, 0);
        self.s.filled -= from;
        self.m.shift(from);
    }

    /// Copies the pending bytes to the start of `output`. Gives the bytes copied.
    fn drain(&mut self, output: &mut [u8]) -> usize {
        let (start, end) = self.s.pending;
        let n = (end - start).min(output.len());
        output[..n].copy_from_slice(&self.pending[start..start + n]);
        self.s.pending = if start + n == end { (0, 0) } else { (start + n, end) };
        n
    }

    /// The target of an emission of `bits` bits: the output from `written` if the emission and the stores of
    /// its flushes fit there, and else the empty pending bytes. Gives whether it is the output.
    fn sink<'o>(
        s: &State,
        pending: &'o mut [u8; PENDING],
        output: &'o mut [u8],
        written: usize,
        bits: u64,
    ) -> (Out<'o>, bool) {
        let need = (u64::from(s.n) + bits).div_ceil(8) + SLACK as u64;
        if need <= (output.len() - written) as u64 {
            let out = Out {
                buf: output,
                at: written,
                bits: s.bits,
                n: s.n,
            };
            return (out, true);
        }
        assert!(
            s.pending == (0, 0) && need <= PENDING as u64,
            "the pending bytes are empty and hold each emission"
        );
        let out = Out {
            buf: pending,
            at: 0,
            bits: s.bits,
            n: s.n,
        };
        (out, false)
    }

    /// Keeps the bits of `out` after an emission and counts its bytes.
    fn settle(s: &mut State, out: &Out<'_>, direct: bool, written: &mut usize) {
        s.bits = out.bits;
        s.n = out.n;
        if direct {
            *written = out.at;
        } else {
            s.pending = (0, out.at);
        }
    }

    /// Writes the empty stored block of a sync flush.
    fn marker(s: &mut State, pending: &mut [u8; PENDING], output: &mut [u8], written: &mut usize) {
        let bits = (u64::from(s.n) + 3).next_multiple_of(8) + 32 - u64::from(s.n);
        let (mut out, direct) = Self::sink(s, pending, output, *written, bits);
        out.put(0, 3);
        out.align();
        out.buf[out.at..out.at + 4].copy_from_slice(&[0, 0, 0xff, 0xff]);
        out.at += 4;
        Self::settle(s, &out, direct, written);
    }

    /// Writes the open block, up to the parse position, and starts the next block there. A last block ends
    /// with the padding of the stream. The block goes to the output if it fits there, and else to the pending
    /// bytes. Gives whether it went to the output.
    #[expect(
        clippy::too_many_arguments,
        reason = "the fields of the encoder that a block uses, borrowed apart"
    )]
    fn end_block(
        m: &mut Matcher,
        s: &mut State,
        w: &mut Work,
        pending: &mut [u8; PENDING],
        data: &[u8],
        last: bool,
        output: &mut [u8],
        written: &mut usize,
    ) -> bool {
        let block = &mut m.block;
        let bytes = &data[block.start..m.pos];
        block.litlen[256] += 1;
        let (code, ranking) = (&mut w.code, &mut w.ranking);
        let used_litlen = ranking.rank(&block.litlen, &mut w.used_litlen);
        ranking.lengths(LITLEN_LEN_MAX, &mut code.litlen_lens);
        let used_dist = ranking.rank(&block.dist, &mut w.used_dist);
        ranking.lengths(DIST_LEN_MAX, &mut code.dist_lens);
        w.header.plan(&code.litlen_lens, &code.dist_lens, ranking);
        let (code, header) = (&w.code, &w.header);
        let used_litlen = &w.used_litlen[..used_litlen];
        let used_dist = &w.used_dist[..used_dist];
        // The bits of the symbols in the dynamic and the fixed code, and their extra bits: sums over whole
        // alphabets, which vectorize.
        let dynamic = dot(&block.litlen, code.litlen_lens.iter().map(|&len| u32::from(len)))
            + dot(&block.dist, code.dist_lens.iter().map(|&len| u32::from(len)));
        let fixed = dot(&block.litlen, FIXED.litlen_lens.iter().map(|&len| u32::from(len)))
            + dot(&block.dist, core::iter::repeat(5));
        let extra = dot(&block.litlen[257..286], LENGTH_EXTRA) + dot(&block.dist[..30], DIST_EXTRA);
        let dynamic = 3 + u64::from(header.bits) + u64::from(dynamic) + u64::from(extra);
        let fixed = 3 + u64::from(fixed) + u64::from(extra);
        let stored = stored_bits(s.n, bytes.len());
        let (kind, bits) = if stored < dynamic.min(fixed) {
            (Kind::Stored, stored)
        } else if fixed <= dynamic {
            (Kind::Fixed, fixed)
        } else {
            (Kind::Dynamic, dynamic)
        };
        let pad = if last { (8 - (u64::from(s.n) + bits) % 8) % 8 } else { 0 };
        let (mut out, direct) = Self::sink(s, pending, output, *written, bits + pad);
        let seqs = &m.seqs[..block.seqs];
        match kind {
            Kind::Stored => write_stored(&mut out, bytes, last),
            Kind::Fixed => {
                out.put(u64::from(last) | 1 << 1, 3);
                body(&mut out, bytes, seqs, &FIXED);
            }
            Kind::Dynamic => {
                let code = &mut w.code;
                used_codewords(&w.used_litlen[..used_litlen.len()], &code.litlen_lens, &mut code.litlen);
                used_codewords(&w.used_dist[..used_dist.len()], &code.dist_lens, &mut code.dist);
                out.put(u64::from(last) | 2 << 1, 3);
                write_header(&mut out, &w.header);
                body(&mut out, bytes, seqs, &w.code);
            }
        }
        if last {
            out.align();
        }
        Self::settle(s, &out, direct, written);
        m.next_block();
        direct
    }
}

/// The sum of each count times its bits. A block counts fewer than 2^18 symbols, each of at most 15 bits and 13
/// extra bits, so the sum wraps never.
#[inline(always)]
fn dot(counts: &[u32], bits: impl IntoIterator<Item = u32>) -> u32 {
    counts
        .iter()
        .zip(bits)
        .fold(0, |sum, (&count, bits)| sum.wrapping_add(count.wrapping_mul(bits)))
}

/// Writes `bytes` in stored blocks of at most 65,535 bytes. Only the last of them is final, if `last`.
fn write_stored(out: &mut Out<'_>, bytes: &[u8], last: bool) {
    let mut rest = bytes;
    loop {
        let (chunk, after) = rest.split_at(rest.len().min(65_535));
        out.put(u64::from(last && after.is_empty()), 3);
        out.align();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a stored block holds at most 65,535 bytes"
        )]
        let len = chunk.len() as u16;
        out.buf[out.at..out.at + 2].copy_from_slice(&len.to_le_bytes());
        out.buf[out.at + 2..out.at + 4].copy_from_slice(&(!len).to_le_bytes());
        out.buf[out.at + 4..out.at + 4 + chunk.len()].copy_from_slice(chunk);
        out.at += 4 + chunk.len();
        rest = after;
        if rest.is_empty() {
            return;
        }
    }
}

/// Writes the counts, the code-length code, and the codeword lengths of a dynamic block.
fn write_header(out: &mut Out<'_>, header: &Header) {
    let mut code = [0u16; 19];
    used_codewords(&header.used[..header.used_len], &header.lens, &mut code);
    let (litlen, dist, codes) = header.counts;
    out.put((litlen - 257) as u64, 5);
    out.put((dist - 1) as u64, 5);
    out.put((codes - 4) as u64, 4);
    out.flush();
    for (i, &symbol) in ORDER[..codes].iter().enumerate() {
        out.put(u64::from(header.lens[symbol]), 3);
        if i % 8 == 7 {
            out.flush();
        }
    }
    out.flush();
    for (i, &item) in header.items[..header.len].iter().enumerate() {
        let symbol = usize::from(item & 0x1f);
        out.put(u64::from(code[symbol]), u32::from(header.lens[symbol]));
        out.put(u64::from(item >> 5), codes_extra(symbol));
        if i % 4 == 3 {
            out.flush();
        }
    }
    out.flush();
}

/// Writes the sequences of a block, its last literals, and the end of the block: on x86_64 the BMI2 copy if
/// the CPU has BMI2, as the decoder does.
fn body(out: &mut Out<'_>, bytes: &[u8], seqs: &[Seq], code: &Code) {
    cfg_select! {
        target_arch = "x86_64" => bmi2::body(out, bytes, seqs, code),
        _ => write_body(out, bytes, seqs, code),
    }
}

/// The block writer compiled for BMI2 on x86_64. Each shift by the length of a codeword is then one
/// instruction.
#[cfg(target_arch = "x86_64")]
#[expect(
    unsafe_code,
    reason = "the BMI2 copy of the block writer runs only on a CPU that has BMI2"
)]
mod bmi2 {
    use super::{Code, Out, Seq, write_body};

    #[inline(always)]
    pub(super) fn body(out: &mut Out<'_>, bytes: &[u8], seqs: &[Seq], code: &Code) {
        // The macro of `std` caches its detection. BMI2 implies no other feature.
        let bmi2 = cfg_select! {
            feature = "std" => std::arch::is_x86_feature_detected!("bmi2"),
            _ => cfg!(target_feature = "bmi2"),
        };
        if bmi2 {
            // SAFETY: the CPU has BMI2.
            unsafe { body_bmi2(out, bytes, seqs, code) }
        } else {
            write_body(out, bytes, seqs, code);
        }
    }

    #[target_feature(enable = "bmi2")]
    #[inline(never)]
    fn body_bmi2(out: &mut Out<'_>, bytes: &[u8], seqs: &[Seq], code: &Code) {
        write_body(out, bytes, seqs, code);
    }
}

/// Writes the sequences of a block, its last literals, and the end of the block. The bit buffer lives in
/// locals, so a store to the output does not make the compiler keep it in memory.
#[inline(always)]
fn write_body(out: &mut Out<'_>, bytes: &[u8], seqs: &[Seq], code: &Code) {
    let buf = &mut *out.buf;
    let (mut at, mut bits, mut n) = (out.at, out.bits, out.n);
    // A flush leaves at most 7 bits, and the puts between two flushes add at most 56: four literals of
    // `LITLEN_LEN_MAX` bits, or a length and a distance with their extra bits. So `n` stays below 64, and
    // each shift and sum wraps never.
    macro_rules! put {
        ($value:expr, $count:expr) => {{
            bits |= u64::from($value).wrapping_shl(n);
            n = n.wrapping_add($count);
        }};
    }
    macro_rules! flush {
        () => {{
            *buf[at..].first_chunk_mut().expect("the output holds the block") = bits.to_le_bytes();
            let whole = n >> 3;
            at = at.wrapping_add(whole as usize);
            bits = bits.wrapping_shr(whole << 3);
            n &= 7;
        }};
    }
    macro_rules! literals {
        ($bytes:expr) => {{
            let (quads, rest) = $bytes.as_chunks::<4>();
            for quad in quads {
                for &byte in quad {
                    put!(
                        code.litlen[usize::from(byte)],
                        u32::from(code.litlen_lens[usize::from(byte)])
                    );
                }
                flush!();
            }
            for &byte in rest {
                put!(
                    code.litlen[usize::from(byte)],
                    u32::from(code.litlen_lens[usize::from(byte)])
                );
            }
            flush!();
        }};
    }
    let mut from = 0;
    for seq in seqs {
        let (lits, len) = (seq.lits as usize, usize::from(seq.len));
        let run = &bytes[from..from + lits + len];
        // The first three literals, with no branch on their count, because most runs are that short: a byte
        // past the run puts no bits. The match after the run holds 3 bytes or more, so the 3 bytes lie in it.
        let first: &[u8; 3] = run.first_chunk().expect("a match follows the literals");
        for (i, &byte) in first.iter().enumerate() {
            let keep = 0u32.wrapping_sub(u32::from(i < lits));
            put!(
                u32::from(code.litlen[usize::from(byte)]) & keep,
                u32::from(code.litlen_lens[usize::from(byte)]) & keep
            );
        }
        flush!();
        if lits > 3 {
            literals!(&run[3..lits]);
        }
        let slot = usize::from(LEN_SLOT[len]);
        put!(code.litlen[257 + slot], u32::from(code.litlen_lens[257 + slot]));
        put!(u32::from(seq.len).wrapping_sub(LENGTH_BASE[slot]), LENGTH_EXTRA[slot]);
        let dist = u32::from(seq.dist);
        let slot = dist_slot(dist);
        put!(code.dist[slot], u32::from(code.dist_lens[slot]));
        put!(dist.wrapping_sub(DIST_BASE[slot]), DIST_EXTRA[slot]);
        flush!();
        from += lits + len;
    }
    literals!(&bytes[from..]);
    put!(code.litlen[256], u32::from(code.litlen_lens[256]));
    flush!();
    (out.at, out.bits, out.n) = (at, bits, n);
}

impl Default for Encoder {
    #[expect(
        clippy::large_unopt_stack_frames,
        reason = "the caller places the encoder; `in_box` uses no stack for it"
    )]
    fn default() -> Self {
        Self::new(Level::L6)
    }
}

/// The canonical codewords of `lens` (RFC 1951 §3.2.2), bit-reversed, because the stream holds the first bit
/// of a codeword in the low bit.
#[expect(clippy::cast_possible_truncation, reason = "a codeword has at most 15 bits")]
const fn codewords(lens: &[u8], codes: &mut [u16]) {
    let mut counts = [0u32; 16];
    let mut i = 0;
    while i < lens.len() {
        counts[lens[i] as usize] += 1;
        i += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; 16];
    let mut len = 1;
    while len < 16 {
        next[len] = (next[len - 1] + counts[len - 1]) << 1;
        len += 1;
    }
    let mut i = 0;
    while i < lens.len() {
        let len = lens[i] as usize;
        if len > 0 {
            codes[i] = (next[len].reverse_bits() >> (32 - len)) as u16;
            next[len] += 1;
        }
        i += 1;
    }
}

/// The canonical codewords of the symbols `used`, in order, with their lengths in `lens`, as [`codewords`]
/// gives them. Only the codewords of `used` change.
#[expect(clippy::cast_possible_truncation, reason = "a codeword has at most 15 bits")]
fn used_codewords(used: &[u16], lens: &[u8], codes: &mut [u16]) {
    let mut counts = [0u32; 16];
    for &symbol in used {
        counts[usize::from(lens[usize::from(symbol)])] += 1;
    }
    let mut next = [0u32; 16];
    for len in 2..16 {
        next[len] = (next[len - 1] + counts[len - 1]) << 1;
    }
    for &symbol in used {
        let len = usize::from(lens[usize::from(symbol)]);
        codes[usize::from(symbol)] = (next[len].reverse_bits() >> (32 - len)) as u16;
        next[len] += 1;
    }
}
