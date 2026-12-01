//! The match finders and parsers of the encoder. A parser turns the data of a block into sequences: a run of
//! literals, then a match. Level 1 searches a hash table of one position for each hash. Levels 6 and 9
//! search hash chains and take a match only if the next position has no better one, as libdeflate does.
//!
//! The tables hold each position as a `u32` value: its data index plus [`Matcher::origin`]. A new stream
//! starts its values more than 32 KiB above the last value of the stream before it, so a reused encoder
//! clears no table: each older value is out of the window.
//!
//! Each decision reads only the data from 32 KiB before its position up to [`AHEAD`] bytes after it, and
//! the end of the data when it is known. So a session, which parses only up to [`AHEAD`] bytes before the
//! end of its window until it knows the end, makes the decisions of one call.

use super::WINDOW;
use super::table::{DIST_BASE, DIST_EXTRA, LENGTH_BASE, MATCH_MAX};

/// The longest distance that the match finders take: below 32 KiB, as in libdeflate.
const DIST_MAX: usize = WINDOW - 1;

/// The bits of the hash of 4 bytes.
const HASH_BITS: u32 = 16;

/// The bits of the hash of 3 bytes. Its table of 64 KiB holds as many bytes as that of libdeflate.
const HASH3_BITS: u32 = HASH_BITS - 2;

/// A block that the data ends within this many bytes of takes matches of 4.
const SHORT_4: usize = 2048;

/// A block that the data ends within this many bytes of takes matches of 5.
const SHORT_5: usize = 8192;

/// The fewest and the most bits of the hash of a small stream.
const HASH_BITS_MIN: u32 = 10;
const HASH_BITS_SMALL: u32 = 14;

/// A block ends by its statistics only after this many bytes, and only this far or further from the end of
/// the data, as in libdeflate.
pub(super) const BLOCK_MIN: usize = 5000;

/// A block ends at this length unless the data ends less than [`BLOCK_MIN`] bytes after it.
const BLOCK_SOFT: usize = 1 << 16;

/// The length at which a level 1 block ends, unless the data ends less than [`BLOCK_MIN`] bytes after it. A
/// skip stops there, so the next block searches its first positions, as in libdeflate.
const BLOCK_SOFT_FAST: usize = u16::MAX as usize;

/// The most bytes that one step of a parser passes: a lazy chain of [`LAZY_MAX`] positions and a match, or
/// a skip of [`SKIP_MAX`] positions.
const STEP_MAX: usize = 2048;

/// The longest block.
pub(super) const BLOCK_MAX: usize = BLOCK_SOFT + BLOCK_MIN + STEP_MAX;

/// The data that a decision reads after its position: a step and the [`BLOCK_MIN`] after it, or the 4 KiB
/// that set the minimum match length of a block.
pub(super) const AHEAD: usize = BLOCK_MIN + 2 * STEP_MAX;

/// The sequences of a block at levels 6 and 9.
pub(super) const SEQ_MAX: usize = 1 << 14;

/// The sequences of a block at level 1. Shorter blocks let the codes follow the data, as in libdeflate.
const SEQ_MAX_FAST: usize = 1 << 13;

/// A match at level 1 this long takes no look at the next position.
const NICE_FAST: u32 = 32;

/// The data after a level 1 position that its step can read: a lazy chain, which each step lengthens to at
/// most [`NICE_FAST`], and the longest match after it.
const FAST_MARGIN: usize = NICE_FAST as usize + MATCH_MAX + 8;

/// The most positions that level 1 skips after a run of misses.
const SKIP_MAX: usize = 1024;

/// The most positions that a lazy chain passes before it takes its match.
const LAZY_MAX: u32 = 32;

/// The data after a level 6 or 9 position that its step can read: a lazy chain and the longest match after it.
const LAZY_MARGIN: usize = LAZY_MAX as usize + MATCH_MAX + 8;

const _: () = assert!(SKIP_MAX + 2 * MATCH_MAX < STEP_MAX && LAZY_MAX as usize + MATCH_MAX < STEP_MAX);
const _: () = assert!(AHEAD >= STEP_MAX + BLOCK_MIN && AHEAD >= STEP_MAX + 4096);
// A session knows the end of the data before it parses within `SHORT_5` bytes of it, so it caps as one call does.
const _: () = assert!(SHORT_5 <= AHEAD);

/// The value of a table entry that is no position: each position value is at least this far above it.
const ORIGIN_MIN: u32 = 1 << 16;

/// A link of a hash chain that leaves the window.
const FAR: u16 = u16::MAX;

/// The values that a new stream skips after the last value of the stream before it: no older value is then
/// in the window of the new stream.
const GAP: u32 = 1 << 15 | 1;
const _: () = assert!(GAP as usize == WINDOW + 1);

/// The highest value that a stream starts below. Above it, a stream moves its values down, and a new stream
/// clears the tables.
const ORIGIN_MAX: u32 = 1 << 31;

/// A run of literals, then a match of `len` bytes at `dist`. The last sequence of a block has no match, and
/// its literals are in [`Block::lits`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Seq {
    pub(super) lits: u32,
    pub(super) len: u16,
    pub(super) dist: u16,
}

/// The length symbol of each match length, minus 257.
pub(super) const LEN_SLOT: [u8; MATCH_MAX + 1] = {
    let mut slots = [0u8; MATCH_MAX + 1];
    let (mut len, mut slot) = (3, 0);
    while len <= MATCH_MAX {
        while slot + 1 < LENGTH_BASE.len() && LENGTH_BASE[slot + 1] as usize <= len {
            slot += 1;
        }
        #[expect(clippy::cast_possible_truncation, reason = "a length symbol is below 29")]
        {
            slots[len] = slot as u8;
        }
        len += 1;
    }
    slots
};

/// The distance symbol of a distance from 1 to 32,768: twice the position of the high bit of `dist - 1`, plus
/// the bit below it. Distances 1 and 2 give their own symbols, 0 and 1. No branch depends on the distance.
#[inline(always)]
pub(super) const fn dist_slot(dist: u32) -> usize {
    let x = dist - 1;
    let bits = 31 - (x | 1).leading_zeros();
    (2 * bits + ((x >> bits.saturating_sub(1)) & 1)) as usize
}

const _: () = {
    let mut slot = 0;
    while slot < DIST_BASE.len() {
        assert!(dist_slot(DIST_BASE[slot]) == slot);
        slot += 1;
    }
    assert!(dist_slot(32768) == 29);
};

/// The statistics of libdeflate's block split: literals in eight classes by their two high bits and their low
/// bit, and matches shorter than 9 bytes and longer. A block ends where the classes of the newest symbols
/// differ from those of the block so far.
#[derive(Clone, Copy, Debug)]
struct Split {
    /// The counts of each class at the last check.
    seen: [u32; 10],
    /// The symbols up to the last check.
    seen_count: u32,
    /// The symbols since the last check.
    new_count: u32,
}

/// The symbols between two checks of the block split.
const SPLIT_STEP: u32 = 512;

impl Split {
    const NEW: Self = Self {
        seen: [0; 10],
        seen_count: 0,
        new_count: 0,
    };

    /// Whether the newest symbols differ enough to end a block of `len` bytes, with the symbol counts `litlen`.
    fn differs(&mut self, len: usize, litlen: &[u32; 288]) -> bool {
        let mut totals = [0u32; 10];
        // Each quarter of the literals, by their even and odd values, so the sums vectorize.
        for (quarter, lits) in litlen[..256].as_chunks::<64>().0.iter().enumerate() {
            for pair in lits.as_chunks::<2>().0 {
                totals[2 * quarter] += pair[0];
                totals[2 * quarter + 1] += pair[1];
            }
        }
        let short = 257 + usize::from(LEN_SLOT[9]);
        totals[8] = litlen[257..short].iter().sum();
        totals[9] = litlen[short..286].iter().sum();
        if self.seen_count > 0 {
            let (seen, new) = (u64::from(self.seen_count), u64::from(self.new_count));
            let delta: u64 = (self.seen.iter().zip(&totals))
                .map(|(&old, &total)| (u64::from(old) * new).abs_diff(u64::from(total - old) * seen))
                .sum();
            let items = seen + new;
            let mut cutoff = new * 200 / 512 * seen;
            if len < 10_000 && items < 8192 {
                cutoff += cutoff * (8192 - items) / 8192;
            }
            if delta + (len as u64 / 4096) * seen >= cutoff {
                return true;
            }
        }
        self.seen = totals;
        self.seen_count += core::mem::take(&mut self.new_count);
        false
    }
}

/// The block that the parser fills.
#[derive(Debug)]
pub(super) struct Block {
    /// The data index of the first byte of the block.
    pub(super) start: usize,
    /// The sequences with a match.
    pub(super) seqs: usize,
    /// The literals after the last match.
    pub(super) lits: u32,
    /// The count of each literal and length symbol. The end of block is not counted.
    pub(super) litlen: [u32; 288],
    /// The count of each distance symbol.
    pub(super) dist: [u32; 32],
    split: Split,
    /// The shortest match that levels 6 and 9 take.
    min_len: u32,
    /// The block length at which levels 6 and 9 set `min_len` again.
    recalc: usize,
}

impl Block {
    const NEW: Self = Self {
        start: 0,
        seqs: 0,
        lits: 0,
        litlen: [0; 288],
        dist: [0; 32],
        split: Split::NEW,
        min_len: 4,
        recalc: 0,
    };
}

/// The match finder of one encoder and the block that it fills.
pub(super) struct Matcher {
    /// The newest position of each hash of 4 bytes.
    head: [u32; 1 << HASH_BITS],
    /// The newest position of each hash of 3 bytes, while a block of levels 6 and 9 takes matches of 3.
    head3: [u32; 1 << HASH3_BITS],
    /// The distance from each position to the next older position with its hash, at the position modulo
    /// 32 KiB, or [`FAR`] for none in the window. Levels 6 and 9 only.
    prev: [u16; WINDOW],
    pub(super) seqs: [Seq; SEQ_MAX],
    pub(super) block: Block,
    /// The data index of the next position to parse.
    pub(super) pos: usize,
    /// The value of data index 0 in the tables.
    origin: u32,
    /// The highest value of the stream so far.
    top: u32,
    /// The stream offset of data index 0.
    pub(super) stream: u64,
    /// The level 1 positions in a row without a match, which set the skip.
    misses: u32,
    /// The shift of the hash: 32 less its bits.
    hash_shift: u32,
}

/// The level parameters of the chain parser: the depth of a search and the length that stops it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Chain {
    pub(super) depth: u32,
    pub(super) nice: u32,
}

/// The hash of 4 bytes: the high `32 - shift` bits of a product, at most [`HASH_BITS`].
#[inline(always)]
const fn hash(seq: u32, shift: u32) -> usize {
    (seq.wrapping_mul(0x1e35_a7bd) >> shift) as usize & ((1 << HASH_BITS) - 1)
}

/// The base-2 logarithm of `x`, which is at least 1, in sixteenths of a bit. The fraction is linear in `x` and cut
/// to sixteenths, so the result is at most 0.15 bits below the exact value.
#[inline(always)]
const fn log2_16(x: u32) -> u32 {
    let int = x.ilog2();
    let frac = if int >= 4 { x >> (int - 4) } else { x << (4 - int) };
    int * 16 + (frac & 15)
}

/// The hash of the first 3 bytes of `seq`, with [`HASH3_BITS`] for each [`HASH_BITS`] of the hash of 4 bytes of shift
/// `shift`.
#[inline(always)]
const fn hash3(seq: u32, shift: u32) -> usize {
    ((seq << 8).wrapping_mul(0x1e35_a7bd) >> (shift + HASH_BITS - HASH3_BITS)) as usize & ((1 << HASH3_BITS) - 1)
}

/// Adds one to a count of a block, which stays below the length of the block, so it wraps never. The parse
/// loops count with it, so no overflow check takes their registers.
#[inline(always)]
fn bump(count: &mut u32) {
    *count = count.wrapping_add(1);
}

#[inline(always)]
fn load32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(*data[at..].first_chunk().expect("the data holds 4 bytes"))
}

/// The link from the position of value `value` to the older position of value `node`. A link past the window
/// becomes [`FAR`], which the chain walk stops at.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the distance is below `FAR`")]
const fn link(value: u32, node: u32) -> u16 {
    let dist = value.wrapping_sub(node);
    if dist < FAR as u32 { dist as u16 } else { FAR }
}

/// The position of the high bit of a distance.
#[inline(always)]
const fn bsr(dist: u32) -> i32 {
    31 - dist.leading_zeros().cast_signed()
}

/// Whether a match of `next_len` at `next_dist`, one position later, beats a match of `len` at `dist`, as in
/// libdeflate: each byte of length counts 4, and each bit of distance 1.
#[inline(always)]
const fn better(len: u32, dist: u32, next_len: u32, next_dist: u32) -> bool {
    next_len >= len && 4 * (next_len - len).cast_signed() + bsr(dist) - bsr(next_dist) > 2
}

/// The shortest match worth taking with `used` distinct literals, from libdeflate: with few distinct
/// literals, a literal is cheap and a short match does not pay. A shallow search finds few long matches.
fn choose_min_len(used: usize, depth: u32) -> u32 {
    #[rustfmt::skip]
    const MIN_LENS: [u8; 80] = [
        9, 9, 9, 9, 9, 9, 8, 8, 7, 7, 6, 6, 6, 6, 6, 6,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4,
        4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
        4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    ];
    let min_len = MIN_LENS.get(used).map_or(3, |&len| u32::from(len));
    match depth {
        0..10 => min_len.min(5),
        10..16 => min_len.min(7),
        _ => min_len,
    }
}

impl Matcher {
    pub(super) const NEW: Self = Self {
        head: [0; 1 << HASH_BITS],
        head3: [0; 1 << HASH3_BITS],
        prev: [FAR; WINDOW],
        seqs: [Seq {
            lits: 0,
            len: 0,
            dist: 0,
        }; SEQ_MAX],
        block: Block::NEW,
        pos: 0,
        origin: ORIGIN_MIN,
        top: ORIGIN_MIN,
        stream: 0,
        misses: 0,
        hash_shift: 32 - HASH_BITS,
    };

    /// Starts a stream. Its values start above each value of the stream before it, so the tables need no
    /// clearing, until the values reach [`ORIGIN_MAX`].
    pub(super) fn reset(&mut self) {
        match self.top.checked_add(GAP) {
            Some(origin) if origin < ORIGIN_MAX => self.origin = origin,
            _ => {
                self.head.fill(0);
                self.head3.fill(0);
                self.origin = ORIGIN_MIN;
            }
        }
        self.top = self.origin;
        self.pos = 0;
        self.stream = 0;
        self.misses = 0;
        self.hash_shift = 32 - HASH_BITS;
        self.block = Block::NEW;
    }

    /// Sizes the hash to a whole stream of `len` bytes, before its first parse: up to eight slots for each
    /// position and at most 2^14 slots. So a small stream touches a small part of the table, as in sirocco. A
    /// stream longer than [`AHEAD`] keeps the full hash, because a session can parse it before it knows its
    /// length.
    pub(super) fn fit(&mut self, len: usize) {
        if len <= AHEAD {
            let bits = usize::BITS - len.leading_zeros() + 2;
            self.hash_shift = 32 - bits.clamp(HASH_BITS_MIN, HASH_BITS_SMALL);
        }
    }

    /// Moves data index `by` to index 0: a session that drops the start of its window calls it.
    pub(super) fn shift(&mut self, by: usize) {
        #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
        {
            self.origin = self.origin.wrapping_add(by as u32);
        }
        self.stream += by as u64;
        self.pos -= by;
        self.block.start -= by;
    }

    /// The table value of data index `at`.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
    const fn value(&self, at: usize) -> u32 {
        self.origin.wrapping_add(at as u32)
    }

    /// Moves each value down when the parse nears the top of the `u32` range. Each value out of the window
    /// becomes 0, which stays out of it.
    fn rebase(&mut self) {
        let now = self.value(self.pos);
        if now < u32::MAX - (1 << 20) {
            return;
        }
        let delta = now - ORIGIN_MIN;
        for value in self.head.iter_mut().chain(&mut self.head3) {
            *value = value.saturating_sub(delta);
        }
        self.origin = self.origin.wrapping_sub(delta);
    }

    /// Starts the next block at the parse position. Its first parse sets its minimum match length. Level 1
    /// searches each position again until a block has a run of misses.
    pub(super) fn next_block(&mut self) {
        self.block = Block {
            start: self.pos,
            ..Block::NEW
        };
        self.misses = 0;
    }

    /// Sets the minimum match length of a block from the distinct literals in its first 4 KiB, as libdeflate
    /// does. A block that the data ends within 512 bytes of takes matches of 3. Short data, as a shallow
    /// search, finds few long matches: a block that the data ends within [`SHORT_4`] bytes of takes matches
    /// of 4, and within [`SHORT_5`] bytes, of 5.
    fn first_min_len(&mut self, data: &[u8], end: Option<usize>, depth: u32) {
        let pos = self.pos;
        let rest = end.map_or(usize::MAX, |end| end - pos);
        self.block.min_len = if rest < 512 {
            3
        } else {
            let mut used = [false; 256];
            for &byte in &data[pos..pos + rest.min(4096)] {
                used[usize::from(byte)] = true;
            }
            let min_len = choose_min_len(used.iter().filter(|&&used| used).count(), depth);
            match rest {
                0..SHORT_4 => min_len.min(4),
                SHORT_4..SHORT_5 => min_len.min(5),
                _ => min_len,
            }
        };
        self.block.recalc = rest.min(10_000);
    }

    /// Whether the block of levels 6 and 9 ends at `pos`, after the checks of the parse loop found it possible:
    /// the store is full, the block reached its soft length, or its statistics changed. A block does not end
    /// within [`BLOCK_MIN`] bytes of the end of the data, unless its store is full.
    #[cold]
    #[inline(never)]
    fn ends(&mut self, pos: usize, end: Option<usize>) -> bool {
        let block = &mut self.block;
        if block.seqs >= SEQ_MAX {
            return true;
        }
        if end.is_some_and(|end| end - pos < BLOCK_MIN) {
            return false;
        }
        let len = pos - block.start;
        len >= BLOCK_SOFT
            || (block.split.new_count >= SPLIT_STEP && len >= BLOCK_MIN && block.split.differs(len, &block.litlen))
    }

    /// Parses from the parse position up to `limit` or the end of the block. `data` ends at the end of the
    /// stream or of a flush when `end` gives it, and else holds [`AHEAD`] bytes past `limit`. Gives whether
    /// the block ends.
    pub(super) fn parse(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Option<Chain>) -> bool {
        if self.pos >= limit {
            return false;
        }
        assert!(
            limit <= data.len() && end.is_none_or(|end| end == data.len()),
            "the parse stays in the data"
        );
        self.rebase();
        if let Some(chain) = chain
            && self.pos == self.block.start
            && self.block.seqs == 0
        {
            self.first_min_len(data, end, chain.depth);
        }
        let ended = cfg_select! {
            target_arch = "x86_64" => bmi2::parse(self, data, limit, end, chain),
            _ => match chain {
                None => self.fast_portable(data, limit, end),
                Some(chain) => self.lazy_portable(data, limit, end, chain),
            },
        };
        self.top = self.value(self.pos);
        ended
    }

    /// The level 1 parse, compiled for any CPU, apart from its caller, so its registers serve the loop.
    #[inline(never)]
    fn fast_portable(&mut self, data: &[u8], limit: usize, end: Option<usize>) -> bool {
        self.fast(data, limit, end)
    }

    /// The level 6 and 9 parse, compiled for any CPU, apart from its caller, so its registers serve the loop.
    #[inline(never)]
    fn lazy_portable(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        self.lazy(data, limit, end, chain)
    }

    /// Level 1: a hash table of one position for each hash. A match gives way to a longer one at the next
    /// position. Only the last position of a match enters the table. After a run of misses, the parser skips
    /// positions, as lz4 does, but not in the first 32 KiB of a stream, where the table is still empty.
    #[inline(always)]
    fn fast(&mut self, data: &[u8], limit: usize, end: Option<usize>) -> bool {
        let soft_end = self.block.start + BLOCK_SOFT_FAST;
        let block_end = if end.is_some_and(|end| end < soft_end + BLOCK_MIN) {
            usize::MAX
        } else {
            soft_end
        };
        let stop = limit.min(block_end);
        let bulk = stop.min(data.len().saturating_sub(FAST_MARGIN));
        // The data index from which the table holds a window of the stream, so a miss counts.
        let warm = usize::try_from((WINDOW as u64).saturating_sub(self.stream)).unwrap_or(usize::MAX);
        let full = self.fast_run::<false, false>(data, bulk.min(warm), block_end)
            || self.fast_run::<false, true>(data, bulk, block_end)
            || self.fast_run::<true, false>(data, stop.min(warm), block_end)
            || self.fast_run::<true, true>(data, stop, block_end);
        full || self.pos >= block_end
    }

    /// The loop of [`fast`](Self::fast) up to `limit`. Gives whether the store of sequences is full. Unless
    /// `NEAR`, each position starts [`FAST_MARGIN`] bytes or more before the end of the data, so the loop
    /// checks no end of the data. Only a loop that `SKIP`s counts misses.
    #[inline(always)]
    fn fast_run<const NEAR: bool, const SKIP: bool>(&mut self, data: &[u8], limit: usize, block_end: usize) -> bool {
        let data_end = data.len();
        let skip_end = data_end.min(block_end);
        let origin = self.origin;
        let (mut n, mut lits) = (self.block.seqs, self.block.lits);
        let mut misses = self.misses;
        let shift = self.hash_shift;
        let (head, seqs, litlen, dist_counts) = (
            &mut self.head,
            &mut self.seqs,
            &mut self.block.litlen,
            &mut self.block.dist,
        );
        let mut pos = self.pos;
        let mut full = false;
        // The hash and the table entry of the next position, loaded before the branch on a match, so a wrong
        // prediction does not delay the load. Valid while `ahead` is set, which is always away from the end.
        let (mut ahead, mut next_h, mut next_node) = (false, 0, 0);
        macro_rules! probe {
            ($at:expr) => {{
                next_h = hash(load32(data, $at), shift);
                next_node = head[next_h];
            }};
        }
        if !NEAR && pos < limit {
            probe!(pos);
            ahead = true;
        }
        while pos < limit {
            let rest = if NEAR { data_end - pos } else { FAST_MARGIN };
            if NEAR && rest < 4 {
                bump(&mut litlen[usize::from(data[pos])]);
                bump(&mut lits);
                pos += 1;
                continue;
            }
            #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
            let value = origin.wrapping_add(pos as u32);
            if !ahead {
                probe!(pos);
            }
            let (h, node) = (next_h, next_node);
            head[h] = value;
            ahead = !NEAR || rest >= 5;
            if ahead {
                probe!(pos + 1);
            }
            let mut dist = value.wrapping_sub(node);
            #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
            let mut len = hot::candidate(data, pos, dist, rest.min(MATCH_MAX) as u32);
            if len == 0 {
                bump(&mut litlen[usize::from(data[pos])]);
                bump(&mut lits);
                pos += 1;
                if SKIP {
                    bump(&mut misses);
                    let step = (misses as usize * 12 / 64).min(SKIP_MAX);
                    if step > 0 {
                        let to = (pos + step).min(skip_end);
                        for &byte in &data[pos..to] {
                            bump(&mut litlen[usize::from(byte)]);
                        }
                        #[expect(clippy::cast_possible_truncation, reason = "a skip is at most SKIP_MAX")]
                        {
                            lits += (to - pos) as u32;
                        }
                        pos = to;
                        // Away from the end, the loop goes on only below `limit`, so `ahead` stays set.
                        ahead = !NEAR;
                        if !NEAR && pos < limit {
                            probe!(pos);
                        }
                    }
                }
            } else {
                // The next position, while the match is short of nice.
                let mut steps = 0;
                while ahead && len < NICE_FAST && steps < LAZY_MAX {
                    let next = pos + 1;
                    #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
                    let value = origin.wrapping_add(next as u32);
                    head[next_h] = value;
                    let next_dist = value.wrapping_sub(next_node);
                    #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                    let max = if NEAR {
                        (data_end - next).min(MATCH_MAX)
                    } else {
                        MATCH_MAX
                    } as u32;
                    let next_len = hot::candidate(data, next, next_dist, max);
                    if !(next_len > len && better(len, dist, next_len, next_dist)) {
                        break;
                    }
                    bump(&mut litlen[usize::from(data[pos])]);
                    bump(&mut lits);
                    (pos, len, dist) = (next, next_len, next_dist);
                    steps += 1;
                    ahead = !NEAR || data_end - pos >= 5;
                    if ahead {
                        probe!(pos + 1);
                    }
                }
                #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                {
                    seqs[n] = Seq {
                        lits,
                        len: len as u16,
                        dist: dist as u16,
                    };
                }
                n += 1;
                lits = 0;
                bump(&mut litlen[257 + usize::from(LEN_SLOT[len as usize])]);
                bump(&mut dist_counts[dist_slot(dist)]);
                let last = pos + len as usize - 1;
                if !NEAR || data_end - last >= 4 {
                    #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
                    let value = origin.wrapping_add(last as u32);
                    head[hash(load32(data, last), shift)] = value;
                }
                pos += len as usize;
                misses = 0;
                if n >= SEQ_MAX_FAST {
                    full = true;
                    break;
                }
                ahead = !NEAR;
                if !NEAR && pos < limit {
                    probe!(pos);
                }
            }
        }
        (self.block.seqs, self.block.lits) = (n, lits);
        self.misses = misses;
        self.pos = pos;
        full
    }

    /// Inserts the positions `from..to` in their hash chains, each that has 4 bytes in the data, and if `LEN3`
    /// in the table of the hashes of 3 bytes.
    #[inline(always)]
    fn insert<const LEN3: bool>(&mut self, data: &[u8], from: usize, to: usize) {
        let to = to.min(data.len().saturating_sub(3));
        if from >= to {
            return;
        }
        #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
        let mut value = self.origin.wrapping_add(from as u32);
        let shift = self.hash_shift;
        for seq in data[from..to + 3].array_windows::<4>() {
            let seq = u32::from_le_bytes(*seq);
            let h = hash(seq, shift);
            self.prev[value as usize & (WINDOW - 1)] = link(value, self.head[h]);
            self.head[h] = value;
            if LEN3 {
                self.head3[hash3(seq, shift)] = value;
            }
            value = value.wrapping_add(1);
        }
    }

    /// Levels 6 and 9: hash chains. A match gives way to a better one at the next position, which a search of
    /// half the depth finds.
    #[inline(always)]
    fn lazy(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        let bulk = limit.min(data.len().saturating_sub(LAZY_MARGIN));
        self.lazy_class::<false>(data, bulk, end, chain) || self.lazy_class::<true>(data, limit, end, chain)
    }

    /// Runs the loop of the class of the minimum match length of the block: with matches of 3 or without. A
    /// block without them so runs no work of theirs. A loop returns `None` when a recalculation changes the
    /// class, and only after it parses up to the next one, so this loop ends.
    #[inline(always)]
    fn lazy_class<const NEAR: bool>(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        loop {
            let ended = if self.block.min_len == 3 {
                self.lazy_run::<NEAR, true>(data, limit, end, chain)
            } else {
                self.lazy_run::<NEAR, false>(data, limit, end, chain)
            };
            if let Some(ended) = ended {
                return ended;
            }
        }
    }

    /// The loop of [`lazy`](Self::lazy) up to `limit`, for a block that takes matches of 3 if `LEN3`. Unless
    /// `NEAR`, each position starts [`LAZY_MARGIN`] bytes or more before the end of the data, so the loop checks
    /// no end of the data. Gives whether the block ends, or `None` when the class of the block changes.
    #[inline(always)]
    fn lazy_run<const NEAR: bool, const LEN3: bool>(
        &mut self,
        data: &[u8],
        limit: usize,
        end: Option<usize>,
        chain: Chain,
    ) -> Option<bool> {
        let data_end = data.len();
        let Chain { depth, nice } = chain;
        let half = (depth / 2).max(1);
        let start = self.block.start;
        let (mut n, mut lits, mut items) = (self.block.seqs, self.block.lits, self.block.split.new_count);
        // The position after the last search, its hash, and its chain head, loaded with that search.
        let mut ahead = (usize::MAX, 0, 0);
        let mut pos = self.pos;
        let mut ended = false;
        while pos < limit {
            let rest = if NEAR { data_end - pos } else { LAZY_MARGIN };
            if NEAR && rest < 4 {
                bump(&mut self.block.litlen[usize::from(data[pos])]);
                bump(&mut lits);
                bump(&mut items);
                pos += 1;
                continue;
            }
            if pos - start >= self.block.recalc {
                self.block.min_len = self.recalc_min_len(depth);
                self.block.recalc += (pos - start).max(1);
                if (self.block.min_len == 3) != LEN3 {
                    (self.block.seqs, self.block.lits, self.block.split.new_count) = (n, lits, items);
                    self.pos = pos;
                    return None;
                }
            }
            let min_len = self.block.min_len;
            #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
            let max = rest.min(MATCH_MAX) as u32;
            let (mut len, mut dist) = self.search::<LEN3>(data, pos, max, min_len - 1, nice, depth, &mut ahead);
            if len < min_len
                || (LEN3 && len == 3 && !self.len3_pays(data, pos, dist, self.block.split.seen_count + items, n))
            {
                bump(&mut self.block.litlen[usize::from(data[pos])]);
                bump(&mut lits);
                bump(&mut items);
                pos += 1;
            } else {
                let mut steps = 0;
                // `pos` is the position after the start of the match.
                pos += 1;
                let skip = loop {
                    if len >= nice.min(max) || (NEAR && data_end - pos < 4) || steps == LAZY_MAX {
                        break 1;
                    }
                    #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                    let next_max = if NEAR {
                        (data_end - pos).min(MATCH_MAX)
                    } else {
                        MATCH_MAX
                    } as u32;
                    let (next_len, next_dist) =
                        self.search::<LEN3>(data, pos, next_max, len - 1, nice, half, &mut ahead);
                    pos += 1;
                    if next_dist != 0 && better(len, dist, next_len, next_dist) {
                        bump(&mut self.block.litlen[usize::from(data[pos - 2])]);
                        bump(&mut lits);
                        bump(&mut items);
                        (len, dist) = (next_len, next_dist);
                        steps += 1;
                        continue;
                    }
                    break 2;
                };
                #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                {
                    self.seqs[n] = Seq {
                        lits,
                        len: len as u16,
                        dist: dist as u16,
                    };
                }
                n += 1;
                lits = 0;
                bump(&mut items);
                bump(&mut self.block.litlen[257 + usize::from(LEN_SLOT[len as usize])]);
                bump(&mut self.block.dist[dist_slot(dist)]);
                // The positions of the match after those that the searches inserted. Inside a match at `dist`,
                // the 4 bytes at each position repeat `dist` later. So once the last `depth * dist + 3` positions
                // are in, each earlier one is behind `depth` newer entries of its chain, which no search
                // reaches, as in sirocco: the parse is the same without it.
                let to = pos + len as usize - skip;
                let keep = depth as usize * dist as usize + 3;
                let from = if to - pos >= keep + 32 { to - keep } else { pos };
                self.insert::<LEN3>(data, from, to);
                pos = to;
                // The next search is at `pos`. Its entry, loaded now, spares that search a branch on whether a
                // match came before it.
                if data_end - pos >= 4 {
                    let h = hash(load32(data, pos), self.hash_shift);
                    ahead = (pos, h, self.head[h]);
                }
            }
            let len = pos - start;
            if (n >= SEQ_MAX || len >= BLOCK_SOFT || (items >= SPLIT_STEP && len >= BLOCK_MIN)) && {
                (self.block.seqs, self.block.lits, self.block.split.new_count) = (n, lits, items);
                let ends = self.ends(pos, end);
                items = self.block.split.new_count;
                ends
            } {
                ended = true;
                break;
            }
        }
        (self.block.seqs, self.block.lits, self.block.split.new_count) = (n, lits, items);
        self.pos = pos;
        Some(ended)
    }

    /// Inserts the position `at` in its hash chain and gives the longest match there longer than `best`, up
    /// to `max`, or `best` and distance 0. The search stops at `nice` or after `depth` candidates.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the parse loop keeps each argument in a register"
    )]
    fn search<const LEN3: bool>(
        &mut self,
        data: &[u8],
        at: usize,
        max: u32,
        best: u32,
        nice: u32,
        depth: u32,
        ahead: &mut (usize, usize, u32),
    ) -> (u32, u32) {
        #[expect(clippy::cast_possible_truncation, reason = "the tables count modulo 2^32")]
        let value = self.origin.wrapping_add(at as u32);
        let (h, node) = if ahead.0 == at {
            (ahead.1, ahead.2)
        } else {
            let h = hash(load32(data, at), self.hash_shift);
            (h, self.head[h])
        };
        self.head[h] = value;
        self.prev[value as usize & (WINDOW - 1)] = link(value, node);
        // The next search is most often at the next position: after a literal, and for the lazy look.
        *ahead = if data.len() - at >= 5 {
            let h = hash(load32(data, at + 1), self.hash_shift);
            (at + 1, h, self.head[h])
        } else {
            (usize::MAX, 0, 0)
        };
        if !LEN3 {
            return hot::longest(&self.prev, data, at, value, node, max, best, nice, depth);
        }
        // A block that takes matches of 3 keeps the newest position of each hash of 3 bytes.
        let node3 = core::mem::replace(&mut self.head3[hash3(load32(data, at), self.hash_shift)], value);
        let found = hot::longest(&self.prev, data, at, value, node, max, best.max(3), nice, depth);
        if found.1 != 0 || best >= 3 {
            return found;
        }
        // No match of 4 bytes or more: a match of 3 in the window, which the parse takes only if it pays.
        let dist = value.wrapping_sub(node3);
        if (dist.wrapping_sub(1) as usize) < DIST_MAX.min(at)
            && load32(data, at - dist as usize) << 8 == load32(data, at) << 8
        {
            (3, dist)
        } else {
            (best, 0)
        }
    }

    /// Whether a match of 3 at `at` and `dist` costs fewer bits than its 3 literals, by the counts of the
    /// block so far: `symbols` literals and lengths, of which `matches` are lengths. Each count counts one more,
    /// so a symbol not yet seen has a finite cost.
    #[inline(never)]
    fn len3_pays(&self, data: &[u8], at: usize, dist: u32, symbols: u32, matches: usize) -> bool {
        let bits = |count: u32, total: u32| log2_16(total + 1) - log2_16(count.min(total) + 1);
        let litlen = &self.block.litlen;
        let lits: u32 = data[at..at + 3]
            .iter()
            .map(|&byte| bits(litlen[usize::from(byte)], symbols))
            .sum();
        let slot = dist_slot(dist);
        #[expect(clippy::cast_possible_truncation, reason = "a block holds fewer than 2^32 matches")]
        let matches = matches as u32;
        bits(litlen[257], symbols) + bits(self.block.dist[slot], matches) + 16 * DIST_EXTRA[slot] < lits
    }

    /// The shortest match worth taking from the literals of the block so far. Literals used rarely do not
    /// count.
    fn recalc_min_len(&self, depth: u32) -> u32 {
        let lits = &self.block.litlen[..256];
        let cutoff = lits.iter().sum::<u32>() >> 10;
        choose_min_len(lits.iter().filter(|&&count| count > cutoff).count(), depth)
    }
}

/// The parse loops compiled for BMI2 on x86_64, as the loops of the decoder are. A shift by a count from
/// the data is then one instruction.
#[cfg(target_arch = "x86_64")]
#[expect(
    unsafe_code,
    reason = "the BMI2 copies of the parse loops run only on a CPU that has BMI2"
)]
mod bmi2 {
    use super::{Chain, Matcher};

    /// Runs the parse loop of `chain`, the BMI2 copy if the CPU has BMI2.
    #[inline(always)]
    pub(super) fn parse(m: &mut Matcher, data: &[u8], limit: usize, end: Option<usize>, chain: Option<Chain>) -> bool {
        // The macro of `std` caches its detection. BMI2 implies no other feature.
        let bmi2 = cfg_select! {
            feature = "std" => std::arch::is_x86_feature_detected!("bmi2"),
            _ => cfg!(target_feature = "bmi2"),
        };
        match (chain, bmi2) {
            // SAFETY: the CPU has BMI2.
            (None, true) => unsafe { fast(m, data, limit, end) },
            (None, false) => m.fast_portable(data, limit, end),
            // SAFETY: the CPU has BMI2.
            (Some(chain), true) => unsafe { lazy(m, data, limit, end, chain) },
            (Some(chain), false) => m.lazy_portable(data, limit, end, chain),
        }
    }

    /// # Safety
    ///
    /// The CPU must support BMI2.
    #[target_feature(enable = "bmi2")]
    #[inline(never)]
    fn fast(m: &mut Matcher, data: &[u8], limit: usize, end: Option<usize>) -> bool {
        m.fast(data, limit, end)
    }

    /// # Safety
    ///
    /// The CPU must support BMI2.
    #[target_feature(enable = "bmi2")]
    #[inline(never)]
    fn lazy(m: &mut Matcher, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        m.lazy(data, limit, end, chain)
    }
}

/// The reads of the match finders without bounds checks. Each function checks once that its span
/// `at..at + max` lies in the data. Each candidate starts before `at` and no further back than `at`, so each
/// read of a candidate, at an offset below `max`, lies in the data too.
#[expect(
    unsafe_code,
    reason = "each read lies in the data: the span of a search is checked once, and each candidate starts before it"
)]
mod hot {
    use super::{DIST_MAX, WINDOW};

    /// The 4 bytes at `p`.
    ///
    /// # Safety
    ///
    /// The 4 bytes lie in the data.
    #[inline(always)]
    unsafe fn read32(p: *const u8) -> u32 {
        // SAFETY: the caller proves that the 4 bytes lie in the data.
        u32::from_le_bytes(unsafe { p.cast::<[u8; 4]>().read() })
    }

    /// The 8 bytes at `p`.
    ///
    /// # Safety
    ///
    /// The 8 bytes lie in the data.
    #[inline(always)]
    unsafe fn read64(p: *const u8) -> u64 {
        // SAFETY: the caller proves that the 8 bytes lie in the data.
        u64::from_le_bytes(unsafe { p.cast::<[u8; 8]>().read() })
    }

    /// The length of the match between the bytes at `from` and at `here`, which match in their first `start`
    /// bytes, up to `max`. Each sum stays below `max`, so it wraps never.
    ///
    /// # Safety
    ///
    /// `from` is before `here` in the data, the `max` bytes at `here` lie in it, and `start <= max`.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
    unsafe fn extend(from: *const u8, here: *const u8, start: u32, max: u32) -> u32 {
        let (mut len, max) = (start as usize, max as usize);
        while max.wrapping_sub(len) >= 8 {
            // SAFETY: `len + 8 <= max`, and `from` is before `here`, so both reads end at or before `here + max`.
            let diff = unsafe { read64(from.add(len)) ^ read64(here.add(len)) };
            if diff != 0 {
                return len.wrapping_add((diff.trailing_zeros() >> 3) as usize) as u32;
            }
            len = len.wrapping_add(8);
        }
        // SAFETY: as above, byte by byte.
        while len < max && unsafe { *from.add(len) == *here.add(len) } {
            len = len.wrapping_add(1);
        }
        len as u32
    }

    /// The length of the match at `at` with the position `dist` before it, up to `max`, if its first 4 bytes
    /// match, and else 0. A distance of 0, above [`DIST_MAX`], or past the start of the data gives 0.
    #[inline(always)]
    pub(super) fn candidate(data: &[u8], at: usize, dist: u32, max: u32) -> u32 {
        assert!(
            max >= 4 && at.checked_add(max as usize).is_some_and(|end| end <= data.len()),
            "the span lies in the data"
        );
        if dist.wrapping_sub(1) as usize >= DIST_MAX.min(at) {
            return 0;
        }
        // SAFETY: `at + max <= data.len()` with `max >= 4`, and `1 <= dist <= at`.
        unsafe {
            let here = data.as_ptr().add(at);
            let from = here.sub(dist as usize);
            if read32(from) != read32(here) {
                return 0;
            }
            extend(from, here, 4, max)
        }
    }

    /// The longest match at `at`, of table value `value`, longer than `best` and up to `max`, along the hash
    /// chain from `node`, or `best` and distance 0. The search stops at `nice` or after `depth` candidates.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the parse loop keeps each argument in a register"
    )]
    pub(super) fn longest(
        prev: &[u16; WINDOW],
        data: &[u8],
        at: usize,
        value: u32,
        mut node: u32,
        max: u32,
        best: u32,
        nice: u32,
        depth: u32,
    ) -> (u32, u32) {
        assert!(
            best >= 3 && max <= 258 && at.checked_add(max as usize).is_some_and(|end| end <= data.len()),
            "the span lies in the data"
        );
        let (mut best, mut best_node) = (best, value);
        if best >= max {
            return (best, 0);
        }
        #[expect(clippy::cast_possible_truncation, reason = "the reach is at most 32 KiB")]
        let reach = DIST_MAX.min(at) as u32;
        // A node in `low..value` lies in the reach.
        let low = value.wrapping_sub(reach);
        let nice = nice.min(max);
        let mut depth = depth;
        // SAFETY: `at + max <= data.len()`.
        let here = unsafe { data.as_ptr().add(at) };
        // SAFETY: `best + 1 <= max` here and wherever `best` grows below `nice`, so each read at `here` lies in the
        // span.
        let (seq, mut tail) = unsafe { (read32(here), read32(here.add(best as usize - 3))) };
        loop {
            if node.wrapping_sub(low) >= reach {
                break;
            }
            // SAFETY: `1 <= value - node <= reach <= at`, so the candidate starts in the data, before `here`.
            let from = unsafe { here.sub(value.wrapping_sub(node) as usize) };
            // The 4 bytes that end one past the best length, then the first 4. SAFETY: each read is at an offset
            // of the span below `max`, and the candidate is before `here`.
            if unsafe { read32(from.add(best as usize - 3)) == tail && read32(from) == seq } {
                // SAFETY: as above.
                let len = unsafe { extend(from, here, 4, max) };
                if len > best {
                    (best, best_node) = (len, node);
                    if len >= nice {
                        break;
                    }
                    // SAFETY: `best < nice <= max`.
                    tail = unsafe { read32(here.add(best as usize - 3)) };
                }
            }
            // `depth` starts at 1 or more, so it wraps never.
            depth = depth.wrapping_sub(1);
            if depth == 0 {
                break;
            }
            // A link of `FAR` puts the next node out of the reach, which the check above stops at.
            node = node.wrapping_sub(u32::from(prev[node as usize & (WINDOW - 1)]));
        }
        (best, value.wrapping_sub(best_node))
    }
}
