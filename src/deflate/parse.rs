//! The match finders and parsers of the encoder. A parser turns the data of a block into sequences: a run of
//! literals, then a match. Level 1 searches one position per hash. Levels 6 and 9 use a four-byte chain.
//! When a broad alphabet makes literals expensive, a second index finds three-byte matches.
//!
//! Wide positions start each stream beyond the previous window. Compact positions count modulo 64 KiB.
//! Each compact match checks the source bytes in the current window. A stream initializes only the index range it uses.
//!
//! Each decision reads only the data from 32 KiB before its position up to [`AHEAD`] bytes after it, and
//! the end of the data when it is known. So a session, which parses only up to [`AHEAD`] bytes before the
//! end of its window until it knows the end, makes the decisions of one call.

use super::WINDOW;
use super::table::{DIST_BASE, LENGTH_BASE, MATCH_MAX};

/// The longest distance that the match finders take: below 32 KiB, as in libdeflate.
const DIST_MAX: usize = WINDOW - 1;

/// The bits of the hash of 4 bytes.
const HASH_BITS: u32 = 16;

/// Bytes in one sample of the literal alphabet.
const SAMPLE: usize = 4096;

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
const _: () = assert!(AHEAD >= STEP_MAX + BLOCK_MIN && AHEAD >= STEP_MAX + SAMPLE && AHEAD >= 2 * SAMPLE);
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
    head: Heads,
    /// The distance from each position to the next older position with its hash, at the position modulo
    /// 32 KiB, or [`FAR`] for none in the window. Levels 6 and 9 only.
    prev: [u16; WINDOW],
    pub(super) seqs: [Seq; SEQ_MAX],
    pub(super) block: Block,
    /// The data index of the next position to parse.
    pub(super) pos: usize,
    /// The value of data index 0 in the tables.
    origin: u32,
    /// The stream offset of data index 0.
    pub(super) stream: u64,
    /// The level 1 positions in a row without a match, which set the skip.
    misses: u32,
    /// The shift of the hash: 32 less its bits.
    hash_shift: u32,
    search_mode: SearchMode,
    /// Bits of the largest usable wide table. Zero means that the compact index occupied it.
    wide_prefix_bits: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    /// The first bytes select the index.
    Unset,
    /// The stream uses wide positions for four-byte prefixes.
    Wide,
    /// The stream uses separate three-byte and four-byte indexes.
    Compact,
}

// The wide table shares its allocation with the two compact tables.
#[repr(align(4))]
struct Heads([[u16; 2]; 1 << HASH_BITS]);

impl Heads {
    #[inline(always)]
    fn wide(&self, h: usize) -> u32 {
        let [lo, hi] = self.0[h];
        u32::from(lo) | (u32::from(hi) << 16)
    }
    #[inline(always)]
    fn set_wide(&mut self, h: usize, v: u32) {
        let [a, b, c, d] = v.to_le_bytes();
        self.0[h] = [u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])];
    }
}

const SHORT_BASE: usize = 1 << HASH_BITS;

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

/// The smallest alphabet for which three independent literals need more than 22 bits.
const BROAD: usize = 162;

/// The positions of a sample that must repeat three bytes of an earlier position, with another fourth byte, for
/// the compact index to pay on a longer stream. Data with a broad alphabet and fewer such positions has no
/// structure that a three-byte match can use, as compressed data has none.
const TRIPLES_MIN: usize = SAMPLE / 16;

/// The bits of the hash of 3 bytes in [`repeats_triples`].
const TRIPLE_BITS: u32 = 12;

/// Whether [`TRIPLES_MIN`] positions of `sample` repeat the three bytes of an earlier position with another
/// fourth byte. Only the compact index finds these matches. The table holds the last position of each hash.
fn repeats_triples(sample: &[u8]) -> bool {
    let mut last = [u16::MAX; 1 << TRIPLE_BITS];
    let mut found = 0;
    for (at, bytes) in sample.array_windows::<4>().enumerate() {
        let word = u32::from_le_bytes(*bytes);
        let slot = &mut last[((word << 8).wrapping_mul(0x1e35_a7bd) >> (32 - TRIPLE_BITS)) as usize];
        if let Some(earlier) = sample.get(usize::from(*slot)..)
            && let Some(bytes) = earlier.first_chunk::<4>()
        {
            let diff = u32::from_le_bytes(*bytes) ^ word;
            if diff << 8 == 0 && diff != 0 {
                found += 1;
                if found == TRIPLES_MIN {
                    return true;
                }
            }
        }
        #[expect(clippy::cast_possible_truncation, reason = "a sample has at most 4,096 positions")]
        {
            *slot = at as u16;
        }
    }
    false
}

/// On a short stream a dominant byte makes literals cheap. On a longer stream, count only recurring symbols,
/// and take the compact index only when the sample repeats three-byte prefixes.
fn prefer_triples(sample: &[u8], rest: usize) -> bool {
    let mut counts = [0_u16; 256];
    for &byte in sample {
        counts[usize::from(byte)] += 1;
    }
    if rest < SHORT_5 {
        counts.iter().all(|&count| 3 * usize::from(count) <= sample.len())
    } else {
        counts.iter().filter(|&&count| count >= 3).count() >= BROAD && repeats_triples(sample)
    }
}

/// The shortest match worth taking with `used` distinct literals, from libdeflate: with few distinct
/// literals, a literal is cheap and a short match does not pay. A shallow search finds few long matches.
fn choose_min_len(used: usize, depth: u32) -> u32 {
    #[rustfmt::skip]
    const MIN_LENS: [u8; 45] = [
        9, 9, 9, 9, 9, 9, 8, 8, 7, 7, 6, 6, 6, 6, 6, 6,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
        5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    ];
    let min_len = MIN_LENS.get(used).map_or(4, |&len| u32::from(len));
    match depth {
        0..10 => min_len.min(5),
        10..16 => min_len.min(7),
        _ => min_len,
    }
}

impl Matcher {
    pub(super) const NEW: Self = {
        let mut slot = core::mem::MaybeUninit::uninit();
        // SAFETY: The slot has space for Self. write_at initializes every field.
        #[expect(unsafe_code, reason = "the complete match finder occupies the local slot")]
        unsafe {
            Self::write_at(slot.as_mut_ptr());
            slot.assume_init()
        }
    };

    /// Initializes each match table at its final address.
    ///
    /// # Safety
    /// `dst` must point to aligned, writable storage for one match finder under exclusive access.
    #[expect(
        unsafe_code,
        reason = "the caller owns aligned storage for the complete match finder"
    )]
    pub(super) const unsafe fn write_at(dst: *mut Self) {
        // SAFETY: Each projection addresses a separate field. Seq contains three integers.
        unsafe {
            (&raw mut (*dst).head).write_bytes(0, 1);
            (&raw mut (*dst).prev).write_bytes(u8::MAX, 1);
            (&raw mut (*dst).seqs).write_bytes(0, 1);
            (&raw mut (*dst).block).write(Block::NEW);
            (&raw mut (*dst).pos).write(0);
            (&raw mut (*dst).origin).write(ORIGIN_MIN);
            (&raw mut (*dst).stream).write(0);
            (&raw mut (*dst).misses).write(0);
            (&raw mut (*dst).hash_shift).write(32 - HASH_BITS);
            (&raw mut (*dst).wide_prefix_bits).write(HASH_BITS.to_le_bytes()[0]);
            (&raw mut (*dst).search_mode).write(SearchMode::Unset);
        }
    }

    /// Starts a stream without clearing its tables. The first parse selects the index and sizes its active range.
    pub(super) fn reset(&mut self) {
        self.origin = match self.value(self.pos).checked_add(GAP) {
            Some(origin) if origin < ORIGIN_MAX => origin,
            _ => {
                self.wide_prefix_bits = 0;
                ORIGIN_MIN
            }
        };
        self.pos = 0;
        self.stream = 0;
        self.misses = 0;
        self.hash_shift = 32 - HASH_BITS;
        self.search_mode = SearchMode::Unset;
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

    /// The prefix that contains wide positions or untouched zero entries.
    fn wide_len(&self) -> usize {
        match self.wide_prefix_bits {
            0 => 0,
            bits => 1 << bits,
        }
    }

    /// Moves each value down when the parse nears the top of the `u32` range. Each value out of the window
    /// becomes 0, which stays out of it.
    fn rebase(&mut self) {
        let now = self.value(self.pos);
        if now < u32::MAX - (1 << 20) {
            return;
        }
        // Each older link stays in its slot in the 32 KiB ring.
        let delta = (now - ORIGIN_MIN) & (u32::MAX << WINDOW.ilog2());
        if self.search_mode != SearchMode::Compact {
            for h in 0..self.wide_len() {
                self.head.set_wide(h, self.head.wide(h).saturating_sub(delta));
            }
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
    /// does. Short data, as a shallow search, finds few long matches: a block that the data ends within
    /// [`SHORT_4`] bytes of takes matches of 4, and within [`SHORT_5`] bytes, of 5.
    fn first_min_len(&mut self, data: &[u8], end: Option<usize>, depth: u32) {
        let pos = self.pos;
        let rest = end.map_or(usize::MAX, |end| end - pos);
        if self.search_mode == SearchMode::Compact {
            return;
        }
        self.block.min_len = if rest < SHORT_4 {
            4
        } else {
            let sample = &data[pos..pos + rest.min(SAMPLE)];
            let mut used = [false; 256];
            for &byte in sample {
                used[usize::from(byte)] = true;
            }
            let distinct = used.iter().filter(|&&present| present).count();
            // A narrow header can hide a broad body. Count a second sample only if its first
            // four-byte prefix introduces a new literal. The first sample still sets the minimum length.
            let triples = match self.search_mode {
                SearchMode::Unset if distinct >= BROAD => prefer_triples(sample, rest),
                SearchMode::Unset if rest >= 2 * SAMPLE => {
                    let next = &data[pos + SAMPLE..pos + 2 * SAMPLE];
                    next[..4].iter().any(|&byte| !used[usize::from(byte)]) && prefer_triples(next, rest)
                }
                _ => false,
            };
            if triples {
                let size = 1usize << (32 - self.hash_shift);
                let heads = self.head.0.as_flattened_mut();
                heads[..size].fill(0);
                heads[SHORT_BASE..SHORT_BASE + size].fill(0);
                // An empty head stays out of reach for the first window. A later wrap can reach an unused link.
                if rest > WINDOW {
                    self.prev.fill(FAR);
                }
                self.wide_prefix_bits = 0;
                self.search_mode = SearchMode::Compact;
                return;
            }
            let min_len = choose_min_len(distinct, depth).max(4);
            if rest < SHORT_5 { min_len.min(5) } else { min_len }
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
            // No split on symbol statistics can occur this close to a known end.
            block.split.new_count = 0;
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
        if self.search_mode == SearchMode::Unset {
            let bits = 32 - self.hash_shift;
            let size = 1 << bits;
            let valid = self.wide_len();
            if valid < size {
                self.head.0[valid..size].fill([0; 2]);
                self.wide_prefix_bits = u8::try_from(bits).expect("the hash uses at most 16 bits");
            }
            self.search_mode = SearchMode::Wide;
        }
        cfg_select! {
            target_arch = "x86_64" => bmi2::parse(self, data, limit, end, chain),
            _ => match chain {
                None => self.fast_portable(data, limit, end),
                Some(chain) => self.lazy_portable(data, limit, end, chain),
            },
        }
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
                next_node = head.wide(next_h);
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
            head.set_wide(h, value);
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
                    head.set_wide(next_h, value);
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
                    head.set_wide(hash(load32(data, last), shift), value);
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

    /// Inserts the positions `from..to` in their hash chains, each that has 4 bytes in the data.
    #[inline(always)]
    fn insert(&mut self, data: &[u8], from: usize, to: usize) {
        let to = to.min(data.len().saturating_sub(3));
        if from >= to {
            return;
        }
        if self.hash_shift == 32 - HASH_BITS {
            self.insert_span(data, from, to, 32 - HASH_BITS);
        } else {
            self.insert_span(data, from, to, self.hash_shift);
        }
    }

    #[inline(always)]
    fn insert_span(&mut self, data: &[u8], from: usize, to: usize, shift: u32) {
        let mut value = self.value(from);
        let mut put = |h| {
            self.prev[value as usize & (WINDOW - 1)] = link(value, self.head.wide(h));
            self.head.set_wide(h, value);
            value = value.wrapping_add(1);
        };
        // Four overlapping words span seven bytes. Keep the writes in order when hashes collide.
        let mut bytes = &data[from..to + 3];
        while let Some(group) = bytes.first_chunk::<7>() {
            let a = hash(load32(group, 0), shift);
            let b = hash(load32(group, 1), shift);
            let c = hash(load32(group, 2), shift);
            let d = hash(load32(group, 3), shift);
            put(a);
            put(b);
            put(c);
            put(d);
            bytes = &bytes[4..];
        }
        for seq in bytes.array_windows::<4>() {
            put(hash(u32::from_le_bytes(*seq), shift));
        }
    }

    /// Levels 6 and 9 let a better match at the next position replace the current match.
    #[inline(always)]
    fn lazy(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        if self.search_mode == SearchMode::Compact {
            return if self.hash_shift == 32 - HASH_BITS {
                self.compact::<HASH_BITS>(data, limit, end, chain)
            } else {
                // Only a stream of at least SHORT_4 bytes selects compact positions. Its small index has the full 14 bits.
                assert_eq!(self.hash_shift, 32 - HASH_BITS_SMALL);
                self.compact::<HASH_BITS_SMALL>(data, limit, end, chain)
            };
        }
        let bulk = limit.min(data.len().saturating_sub(LAZY_MARGIN));
        self.lazy_run::<false>(data, bulk, end, chain) || self.lazy_run::<true>(data, limit, end, chain)
    }

    /// Numbers positions modulo 64 KiB. An empty slot is out of reach for the first 32 KiB.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "compact positions count modulo 2^16")]
    const fn compact_position(absolute: u64) -> u16 {
        absolute as u16 ^ 0x8000
    }

    /// Each four-byte insertion sets the three-byte head. Check that head before both
    /// searches so a wrapped position across a sync flush cannot change a split decision.
    #[inline(always)]
    fn prefix_distance(code: u16, head: u16, at: usize) -> Option<u32> {
        let distance = u32::from(code.wrapping_sub(head));
        ((distance.wrapping_sub(1) as usize) < at.min(DIST_MAX)).then_some(distance)
    }

    #[inline(always)]
    fn compact_heads<const BITS: u32>(&self, word: u32) -> (usize, u16, usize, u16) {
        let long = hash(word, 32 - BITS);
        let short = SHORT_BASE + hash(word << 8, 32 - BITS);
        let heads = self.head.0.as_flattened();
        (long, heads[long], short, heads[short])
    }

    /// The loop reads these heads only when four bytes remain at this position.
    #[inline(always)]
    fn compact_at<const BITS: u32>(&self, data: &[u8], pos: usize) -> (usize, u16, usize, u16) {
        data[pos..]
            .first_chunk()
            .map(|bytes| self.compact_heads::<BITS>(u32::from_le_bytes(*bytes)))
            .unwrap_or_default()
    }

    #[inline(always)]
    fn insert_compact<const BITS: u32>(&mut self, data: &[u8], from: usize, to: usize) {
        let end = to.saturating_add(3).min(data.len());
        let mut code = Self::compact_position(self.stream.wrapping_add(from as u64));
        for bytes in data[from..end].array_windows::<4>() {
            let (long, _, short, _) = self.compact_heads::<BITS>(u32::from_le_bytes(*bytes));
            let heads = self.head.0.as_flattened_mut();
            self.prev[usize::from(code) & (WINDOW - 1)] = code.wrapping_sub(heads[long]);
            heads[short] = code;
            heads[long] = code;
            code = code.wrapping_add(1);
        }
    }

    /// A shallow chain checks both positions. A three-byte match competes with the next four-byte chain.
    #[inline(never)]
    fn compact<const BITS: u32>(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
        let depth = if chain.depth <= 16 { 8 } else { 12 };
        let nice = chain.nice;
        let start = self.block.start;
        let mut pos = self.pos;
        let (mut n, mut lits, mut items) = (self.block.seqs, self.block.lits, self.block.split.new_count);
        let mut ahead = self.compact_at::<BITS>(data, pos);
        let mut cached = (0, 0);
        while pos < limit {
            let mut found = core::mem::take(&mut cached);
            if let Some(bytes) = data[pos..].first_chunk::<4>() {
                let word = u32::from_le_bytes(*bytes);
                let absolute = self.stream.wrapping_add(pos as u64);
                #[expect(clippy::cast_possible_truncation, reason = "chain positions count modulo 2^32")]
                let value = absolute as u32;
                let code = Self::compact_position(absolute);
                let (long_slot, long_code, short_slot, short_code) = ahead;
                let heads = self.head.0.as_flattened_mut();
                heads[short_slot] = code;
                heads[long_slot] = code;
                let back = code.wrapping_sub(long_code);
                self.prev[value as usize & (WINDOW - 1)] = back;
                let long_node = value.wrapping_sub(u32::from(back));
                ahead = self.compact_at::<BITS>(data, pos + 1);
                #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                let max = (data.len() - pos).min(MATCH_MAX) as u32;
                if found.1 == 0
                    && let Some(distance) = Self::prefix_distance(code, short_code, pos)
                {
                    found = hot::longest(&self.prev, data, pos, value, long_node, max, 3, nice, depth);
                    if found.1 == 0 && (load32(data, pos - distance as usize) ^ word) << 8 == 0 {
                        found = (3, distance);
                    }
                }
                // The next head already includes the current position. Reuse it if this match gives way.
                if found.1 != 0
                    && found.0 < nice
                    && max > 4
                    && Self::prefix_distance(code.wrapping_add(1), ahead.3, pos + 1).is_some()
                {
                    let next_code = ahead.1;
                    let distance = u32::from(code.wrapping_add(1).wrapping_sub(next_code));
                    let next = value.wrapping_add(1);
                    // A winning lookahead becomes the next match. It can still span all 258 bytes.
                    #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
                    let next_max = (data.len() - pos - 1).min(MATCH_MAX) as u32;
                    let (length, distance) = hot::longest(
                        &self.prev,
                        data,
                        pos + 1,
                        next,
                        next.wrapping_sub(distance),
                        next_max,
                        (found.0 - 1).max(3),
                        nice,
                        depth,
                    );
                    if distance != 0 && (found.0 == 3 || better(found.0, found.1, length, distance)) {
                        // The next search would visit the same chain. Its lower minimum cannot improve this match.
                        cached = (length, distance);
                        found = (0, 0);
                    }
                }
            }
            let (len, dist) = found;
            if dist == 0 {
                bump(&mut self.block.litlen[usize::from(data[pos])]);
                bump(&mut lits);
                pos += 1;
            } else {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "the length is at most 258 and the distance fits the window"
                )]
                {
                    self.seqs[n] = Seq {
                        lits,
                        len: len as u16,
                        dist: dist as u16,
                    };
                }
                n += 1;
                lits = 0;
                bump(&mut self.block.litlen[257 + usize::from(LEN_SLOT[len as usize])]);
                bump(&mut self.block.dist[dist_slot(dist)]);
                let next = pos + len as usize;
                let keep = depth as usize * dist as usize + 3;
                self.insert_compact::<BITS>(data, (pos + 1).max(next.saturating_sub(keep)), next);
                pos = next;
                ahead = self.compact_at::<BITS>(data, pos);
            }
            bump(&mut items);
            let span = pos - start;
            if n >= SEQ_MAX || span >= BLOCK_SOFT || items >= SPLIT_STEP && span >= BLOCK_MIN {
                (self.block.seqs, self.block.lits, self.block.split.new_count) = (n, lits, items);
                if self.ends(pos, end) {
                    self.pos = pos;
                    return true;
                }
                items = self.block.split.new_count;
            }
        }
        (self.block.seqs, self.block.lits, self.block.split.new_count) = (n, lits, items);
        self.pos = pos;
        false
    }

    /// The loop of [`lazy`](Self::lazy) up to `limit`. Unless `NEAR`, each position starts [`LAZY_MARGIN`]
    /// bytes or more before the end of the data, so the loop checks no end of the data.
    #[inline(always)]
    fn lazy_run<const NEAR: bool>(&mut self, data: &[u8], limit: usize, end: Option<usize>, chain: Chain) -> bool {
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
            }
            let min_len = self.block.min_len;
            #[expect(clippy::cast_possible_truncation, reason = "a match is at most 258 bytes")]
            let max = rest.min(MATCH_MAX) as u32;
            let (mut len, mut dist) = self.search(data, pos, max, min_len - 1, nice, depth, &mut ahead);
            if len < min_len {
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
                    let (next_len, next_dist) = self.search(data, pos, next_max, len - 1, nice, half, &mut ahead);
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
                self.insert(data, from, to);
                pos = to;
                // The next search is at `pos`. Its entry, loaded now, spares that search a branch on whether a
                // match came before it.
                if data_end - pos >= 4 {
                    let h = hash(load32(data, pos), self.hash_shift);
                    ahead = (pos, h, self.head.wide(h));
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
        ended
    }

    /// Inserts the position `at` in its hash chain and gives the longest match there longer than `best`, up
    /// to `max`, or `best` and distance 0. The search stops at `nice` or after `depth` candidates.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the parse loop keeps each argument in a register"
    )]
    fn search(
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
            (h, self.head.wide(h))
        };
        self.head.set_wide(h, value);
        self.prev[value as usize & (WINDOW - 1)] = link(value, node);
        // The next search is most often at the next position: after a literal, and for the lazy look.
        *ahead = if data.len() - at >= 5 {
            let h = hash(load32(data, at + 1), self.hash_shift);
            (at + 1, h, self.head.wide(h))
        } else {
            (usize::MAX, 0, 0)
        };
        hot::longest(&self.prev, data, at, value, node, max, best, nice, depth)
    }

    /// The shortest match worth taking from the literals of the block so far. Literals used rarely do not
    /// count.
    fn recalc_min_len(&self, depth: u32) -> u32 {
        let lits = &self.block.litlen[..256];
        let cutoff = lits.iter().sum::<u32>() >> 10;
        choose_min_len(lits.iter().filter(|&&count| count > cutoff).count(), depth).max(4)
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

#[cfg(test)]
mod tests {
    use super::Matcher;

    #[test]
    fn a_longer_copy_after_a_three_byte_match_takes_priority_even_at_a_greater_distance() {
        // A narrow header precedes a body with a broad alphabet. Each record of the body repeats the three bytes
        // of the record 80 before it, with another fourth byte, so the stream takes the compact index.
        let mut data = [0; 8192];
        data[..21].copy_from_slice(b"0BCDE1234567ABCxABCDE");
        let records = data[4096..].as_chunks_mut::<4>().0.iter_mut();
        for (turn, (record, prefix)) in records.zip((0..80u8).cycle()).enumerate() {
            let last = 241 + u8::try_from(turn / 80).expect("the body has 13 turns");
            *record = [3 * prefix, 3 * prefix + 1, 3 * prefix + 2, last];
        }
        // At byte 16, ABC is four bytes back. At byte 17, BCDE is 16 bytes back.
        let mut matcher = Matcher::NEW;
        matcher.fit(data.len());
        let chain = super::Chain { depth: 16, nice: 48 };
        matcher.parse(&data, data.len(), Some(data.len()), Some(chain));
        let first = matcher.seqs[0];
        assert_eq!((first.lits, first.len, first.dist), (17, 4, 16));
    }

    #[test]
    fn renumbering_positions_preserves_an_older_longer_match() {
        let mut data = [0; 68];
        data[..12].copy_from_slice(b"abcdefghijkl");
        data[24..28].copy_from_slice(b"abcd");
        data[56..].copy_from_slice(b"abcdefghijkl");

        let mut matcher = Matcher::NEW;
        matcher.origin = u32::MAX - (1 << 20) - 48;
        matcher.insert(&data, 0, 1);
        matcher.insert(&data, 24, 25);
        matcher.pos = 56;
        matcher.rebase();

        let mut ahead = (usize::MAX, 0, 0);
        assert_eq!(matcher.search(&data, 56, 12, 3, 12, 16, &mut ahead), (12, 56));
    }
}
