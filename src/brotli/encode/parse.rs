//! The parse: commands of literals and copies, RFC 7932 Section 5. A hash of the data seen finds each copy, and the
//! static dictionary gives a word where the data has no copy.

use core::ops::Range;

use super::super::tables::{DICTIONARY, DOFFSET, NDBITS};
use super::{clock, history::InputBytes};

/// The distance codes below 16 name a distance by the ring of the last four distances, RFC 7932 Section 4.
const SHORT_CODES: usize = 16;

/// The last four distances at the start of a stream, RFC 7932 Section 4.
pub(super) const INITIAL_DISTANCES: [usize; 4] = [4, 11, 15, 16];

/// The largest distance that the distance codes of a stream with no postfix and no direct codes give.
const DISTANCE_MAX: usize = (1 << 26) - 4;

/// Caller-owned storage for one command.
pub(super) type PackedCommand = [u32; 3];

/// One command: a run of literals, then a copy.
#[derive(Clone, Copy, Default)]
pub(super) struct Command {
    pub(super) insert: u32,
    /// The bytes that the copy writes. The command that ends a meta-block with literals copies nothing.
    pub(super) copy: u32,
    /// The insert-and-copy symbol.
    pub(super) symbol: u16,
    /// The distance code: a code of the ring of the last distances below 16, else the distance plus 15.
    pub(super) code: u32,
    /// The copy length that the symbol gives: the length of a dictionary word before its cut.
    pub(super) copy_code: u32,
}

/// The insert length code of `len`, RFC 7932 Section 5.
#[inline]
const fn insert_code(len: usize) -> usize {
    if len < 6 {
        len
    } else if len < 130 {
        let bits = floor_log2(len - 2) - 1;
        (bits << 1) + ((len - 2) >> bits) + 2
    } else if len < 2114 {
        floor_log2(len - 66) + 10
    } else if len < 6210 {
        21
    } else if len < 22594 {
        22
    } else {
        23
    }
}

/// The copy length code of `len`.
#[inline]
const fn copy_code(len: usize) -> usize {
    if len < 10 {
        len - 2
    } else if len < 134 {
        let bits = floor_log2(len - 6) - 1;
        (bits << 1) + ((len - 6) >> bits) + 4
    } else if len < 2118 {
        floor_log2(len - 70) + 12
    } else {
        23
    }
}

#[inline]
pub(super) const fn floor_log2(n: usize) -> usize {
    (usize::BITS - 1 - n.leading_zeros()) as usize
}

/// The insert-and-copy symbol of an insert code and a copy code. With `last`, a copy of the last distance takes
/// the symbols below 128, which need no distance symbol.
#[inline]
const fn command_symbol(insert: usize, copy: usize, last: bool) -> u16 {
    let low = (copy & 7) | ((insert & 7) << 3);
    #[expect(clippy::cast_possible_truncation, reason = "a symbol is below 704")]
    if last && insert < 8 && copy < 16 {
        (if copy < 8 { low } else { low | 64 }) as u16
    } else {
        // The cells of 64 symbols above 128 in the order of RFC 7932 Section 5.
        const CELL: [usize; 9] = [2, 3, 6, 4, 5, 8, 7, 9, 10];
        ((CELL[(copy >> 3) + 3 * (insert >> 3)] << 6) | low) as u16
    }
}

impl Command {
    /// The low ten bits hold the insert-and-copy symbol. The remaining bits hold the literal count.
    const SYMBOL_BITS: u32 = 10;

    #[inline]
    pub(super) fn pack(self) -> PackedCommand {
        const {
            assert!(super::code::ALPHABET_MAX <= 1 << Command::SYMBOL_BITS);
            assert!(super::meta::META_MAX <= (u32::MAX >> Command::SYMBOL_BITS) as usize);
        }
        [
            (self.insert << Self::SYMBOL_BITS) | u32::from(self.symbol),
            self.copy | ((self.copy_code - self.copy) << 25),
            self.code,
        ]
    }

    #[inline]
    pub(super) fn unpack(w: PackedCommand) -> Self {
        let copy = w[1] & 0x1FF_FFFF;
        Self {
            insert: w[0] >> Self::SYMBOL_BITS,
            copy,
            symbol: (w[0] & ((1 << Self::SYMBOL_BITS) - 1)) as u16,
            code: w[2],
            copy_code: copy + (w[1] >> 25),
        }
    }

    /// A command of `insert` literals and a copy of `copy` bytes with the distance code `code`. A dictionary word
    /// of `copy_code` bytes, cut to `copy`, gives its length in the symbol.
    #[inline]
    fn new(insert: usize, copy: usize, code_len: usize, code: usize) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "a meta-block holds at most 2^24 bytes")]
        Self {
            insert: insert as u32,
            copy: copy as u32,
            symbol: command_symbol(insert_code(insert), copy_code(code_len), code == 0),
            code: code as u32,
            copy_code: code_len as u32,
        }
    }

    /// The command that ends a meta-block with `insert` literals. Its symbol gives a copy of 4, which the meta-block
    /// ends before.
    pub(super) fn insert_only(insert: usize) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "a meta-block holds at most 2^24 bytes")]
        Self {
            insert: insert as u32,
            copy: 0,
            symbol: command_symbol(insert_code(insert), copy_code(4), false),
            code: 16,
            copy_code: 4,
        }
    }
}

/// The distance parameters of a meta-block, RFC 7932 Section 4: the postfix bits and the direct distance codes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Distances {
    pub(super) postfix: u32,
    pub(super) direct: u32,
}

impl Distances {
    /// The distance symbols.
    #[inline]
    pub(super) const fn alphabet(self) -> usize {
        SHORT_CODES + self.direct as usize + (48 << self.postfix)
    }

    /// The distance symbol of a distance code, the count of its extra bits, and their value.
    #[expect(clippy::cast_possible_truncation, reason = "a distance code is below 2^27")]
    #[inline]
    pub(super) const fn symbol(self, code: u32) -> (u16, u32, u32) {
        let (direct, postfix) = (self.direct, self.postfix);
        let short = SHORT_CODES as u32 + direct;
        if code < short {
            return (code as u16, 0, 0);
        }
        // Nothing below overflows: `dist` is at least 2^(postfix + 2) and below 2^28, and `postfix` is at most 3. The
        // wrapping forms leave out the checks of a loop over each distance.
        let dist = code.wrapping_sub(short).wrapping_add(1 << (postfix + 2));
        let bucket = (u32::BITS - 2).wrapping_sub(dist.leading_zeros());
        let postfix_bits = dist & ((1 << postfix) - 1);
        let prefix = dist.wrapping_shr(bucket) & 1;
        let offset = (2 + prefix).wrapping_shl(bucket);
        let bits = bucket.wrapping_sub(postfix);
        let high = (2_u32.wrapping_mul(bits).wrapping_sub(2) + prefix).wrapping_shl(postfix);
        let symbol = short.wrapping_add(high).wrapping_add(postfix_bits);
        (symbol as u16, bits, dist.wrapping_sub(offset).wrapping_shr(postfix))
    }
}

/// The distance code of `distance`: a code of the ring of the last distances where one names it.
#[inline]
fn distance_code(distance: usize, max_distance: usize, ring: &[usize; 4]) -> usize {
    if distance <= max_distance {
        let plus3 = distance + 3;
        let (offset0, offset1) = (plus3.wrapping_sub(ring[0]), plus3.wrapping_sub(ring[1]));
        if distance == ring[0] {
            return 0;
        } else if distance == ring[1] {
            return 1;
        } else if offset0 < 7 {
            return (0x975_0468 >> (4 * offset0)) & 0xF;
        } else if offset1 < 7 {
            return (0xFDB_1ACE >> (4 * offset1)) & 0xF;
        } else if distance == ring[2] {
            return 2;
        } else if distance == ring[3] {
            return 3;
        }
    }
    distance + SHORT_CODES - 1
}

/// The score of a copy: 135 for each byte, less 30 for each bit of the distance.
const SCORE_BASE: usize = 30 * 8 * 8;
const MIN_SCORE: usize = SCORE_BASE + 100;

#[inline]
const fn score(len: usize, backward: usize) -> usize {
    SCORE_BASE + 135 * len - 30 * floor_log2(backward)
}

#[inline]
const fn score_last(len: usize) -> usize {
    135 * len + SCORE_BASE + 15
}

/// The best copy found at a position, as two words. A pair of words stays in registers and returns in them. On
/// Xeon, a result of four words went through memory, and the load of two of its words after their separate stores
/// held 4% of the cycles of 1 MiB text.
#[derive(Clone, Copy)]
pub(super) struct Found {
    /// The length, and in the high half the length of the dictionary word, or the same length.
    lengths: u64,
    /// The distance, and in the high half the score.
    scored: u64,
}

impl Found {
    const NONE: Self = Self::new(0, 0, 0, MIN_SCORE);

    /// A length is at most `SEARCH_BYTES`, a distance at most `DISTANCE_MAX`, and a score below 2^16.
    const fn new(len: usize, code_len: usize, distance: usize, score: usize) -> Self {
        Self {
            lengths: len as u64 | (code_len as u64) << 32,
            scored: distance as u64 | (score as u64) << 32,
        }
    }

    #[expect(clippy::cast_possible_truncation, reason = "the low half")]
    const fn len(self) -> usize {
        self.lengths as u32 as usize
    }

    const fn code_len(self) -> usize {
        (self.lengths >> 32) as usize
    }

    #[expect(clippy::cast_possible_truncation, reason = "the low half")]
    const fn distance(self) -> usize {
        self.scored as u32 as usize
    }

    const fn score(self) -> usize {
        (self.scored >> 32) as usize
    }

    const fn long(self) -> bool {
        self.distance() != 0 && self.len() >= LONG_FROM
    }
}

/// The 8 bytes at `i`.
#[inline]
fn load64(data: impl InputBytes, i: usize) -> u64 {
    u64::from_le_bytes(data.word(i))
}

#[inline]
fn load32(data: impl InputBytes, i: usize) -> u32 {
    u32::from_le_bytes(data.word(i))
}

/// The hash of the first 4 bytes of a dictionary word, and of the data that the search compares with it: the slot of
/// the word, and 16 more bits that tell its first 4 bytes from those of other data in the slot.
#[inline]
const fn hash14(word: u32) -> (usize, u32) {
    let product = word.wrapping_mul(0x1E35_A7BD);
    ((product >> 18) as usize, (product >> 2) & 0xFFFF)
}

/// For each hash of the first 4 bytes of a word, two words with that hash: the shortest and the longest, each the
/// first of its length. One slot holds words of 8 bytes or more, and one shorter words. Each entry holds the length
/// of the word in its low 5 bits, the word index above them, and the 16 more bits of its hash above bit 16. An
/// empty entry is 0. Two words find more matches than one: on text cut at 512 B to 64 KiB, 0.8% to 1.6% fewer bytes
/// than the shortest word alone.
static WORDS: [[u32; 2]; 1 << 15] = {
    let mut table = [[0_u32; 2]; 1 << 15];
    let mut len = 4;
    while len <= 24 {
        let mut word = 1 << NDBITS[len];
        while word > 0 {
            word -= 1;
            let at = DOFFSET[len] as usize + len * word;
            let bytes = [
                DICTIONARY[at],
                DICTIONARY[at + 1],
                DICTIONARY[at + 2],
                DICTIONARY[at + 3],
            ];
            let (key, more) = hash14(u32::from_le_bytes(bytes));
            let slot = (key << 1) + if len < 8 { 1 } else { 0 };
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a word index is below 2^11, and a length below 25"
            )]
            let entry = (more << 16) | ((word as u32) << 5) | len as u32;
            // Lengths go up and indexes down, so the last word written is the first of its length: the longest
            // word is the last one, and the shortest the last one of the first length.
            table[slot][1] = entry;
            if table[slot][0] == 0 || table[slot][0] & 0x1F == entry & 0x1F {
                table[slot][0] = entry;
            }
        }
        len += 1;
    }
    table
};

/// A bit for each slot of `WORDS` that holds a word. A search reads these 4 KiB before the table: on data with no
/// word of the dictionary, two slots in three are empty.
static USED: [u64; 1 << 9] = {
    let mut bits = [0_u64; 1 << 9];
    let mut slot = 0;
    while slot < 1 << 15 {
        if WORDS[slot][1] != 0 {
            bits[slot >> 6] |= 1 << (slot & 63);
        }
        slot += 1;
    }
    bits
};

/// The transforms that cut the last 0 to 9 bytes of a word, as cut times 4 plus the low six bits here.
const CUT_TRANSFORMS: u64 = 0x071B_520A_DA2D_3200;

/// The lookups of the dictionary and the words that matched. A search stops looking up the dictionary while fewer
/// than one lookup in 128 matches.
#[derive(Clone, Copy, Default)]
pub(super) struct Lookups {
    lookups: u64,
    matches: u64,
}

impl Lookups {
    pub(super) const EMPTY: Self = Self { lookups: 0, matches: 0 };

    /// Checks both dictionary slots for a word at `at` that can beat `best`, and gives the better of them. Inlined,
    /// qualities 5 and 6 took a median 1.3% less time on Graviton4 and the same time on Xeon.
    #[inline(always)]
    fn search(
        &mut self,
        prefix: Prefix,
        data: impl InputBytes,
        at: usize,
        max_length: usize,
        max_backward: usize,
        mut best: Found,
    ) -> Found {
        if self.matches < self.lookups >> 7 {
            return best;
        }
        // The 24 bytes that the longest word compares, as three words. The zeros after the end of the data stand
        // past `max_length`, so no match counts them.
        let rest = data.tail(at);
        let mut padded = [0; WORD_MAX];
        let head = rest.first_chunk().unwrap_or_else(|| {
            let n = (data.len() - at).min(WORD_MAX);
            data.copy_to(at, &mut padded[..n]);
            &padded
        });
        let head = words3(head);
        #[expect(clippy::cast_possible_truncation, reason = "the hash takes the first 4 bytes")]
        let (key, more) = hash14(head[0] as u32);
        let key = key << 1;
        self.lookups += 2;
        // The key is even, so the bits of both slots are in one word.
        let used = (USED[key >> 6] >> (key & 63)) & 3;
        if used == 0 {
            return best;
        }
        for (slot, &[shortest, longest]) in WORDS[key..key + 2].iter().enumerate() {
            if used & (1 << slot) == 0 {
                continue;
            }
            // The shortest word goes second, so it wins a tie of scores.
            let words = if shortest == longest { 1 } else { 2 };
            for entry in [longest, shortest].into_iter().take(words) {
                // A word with other hash bits differs in its first 4 bytes, and matches nothing.
                if entry >> 16 == more
                    && let Some(found) = word(
                        prefix,
                        head,
                        (entry & 0x1F) as usize,
                        ((entry >> 5) & 0x7FF) as usize,
                        max_length,
                        max_backward,
                        best.score(),
                    )
                {
                    best = found;
                    self.matches += 1;
                }
            }
        }
        best
    }
}

/// The longest word of the dictionary.
const WORD_MAX: usize = 24;

/// 24 bytes as three words.
#[inline]
fn words3(bytes: &[u8; WORD_MAX]) -> [u64; 3] {
    let (chunks, _) = bytes.as_chunks::<8>();
    [
        u64::from_le_bytes(chunks[0]),
        u64::from_le_bytes(chunks[1]),
        u64::from_le_bytes(chunks[2]),
    ]
}

/// Tests the dictionary word `index` of `len` bytes, and its cuts of up to 9 bytes, against the data `head`. Gives
/// the copy when its score is at least `floor`.
#[inline]
fn word(
    prefix: Prefix,
    head: [u64; 3],
    len: usize,
    index: usize,
    max_length: usize,
    max_backward: usize,
    floor: usize,
) -> Option<Found> {
    if len > max_length {
        return None;
    }
    let start = DOFFSET[len] as usize + len * index;
    // The last word of the dictionary has 24 bytes, so each word has 24 bytes from its start.
    let word = words3(
        DICTIONARY[start..]
            .first_chunk()
            .expect("24 bytes from the start of each word"),
    );
    let diff = [head[0] ^ word[0], head[1] ^ word[1], head[2] ^ word[2]];
    // A match of fewer than 4 bytes scores below each copy that the parse takes: its cut puts the distance past
    // 2^12, and the score of 3 bytes needs a distance below 2^11.
    #[expect(clippy::cast_possible_truncation, reason = "the first 4 bytes")]
    if diff[0] as u32 != 0 {
        return None;
    }
    let same = |d: u64| (d.trailing_zeros() / 8) as usize;
    let matched = if diff[0] != 0 {
        same(diff[0])
    } else if diff[1] != 0 {
        8 + same(diff[1])
    } else {
        16 + same(diff[2])
    };
    let matched = matched.min(len);
    if matched + 10 <= len {
        return None;
    }
    // In a run of decimal digits, four literals can cost fewer bits than a short dictionary reference.
    if len < 8 && matched == 4 && prefix != Prefix::Binary && head[0].to_le_bytes()[..4].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let cut = len - matched;
    let transform = (cut << 2) + ((CUT_TRANSFORMS >> (cut * 6)) & 0x3F) as usize;
    let distance = max_backward + 1 + index + (transform << NDBITS[len]);
    if distance > DISTANCE_MAX {
        return None;
    }
    let score = score(matched, distance);
    if score < floor {
        return None;
    }
    Some(Found::new(matched, len, distance, score))
}

/// A match finder: a hash of the positions seen, which gives the longest copy at a position.
pub(super) trait Finder {
    /// Searches until a copy needs more input or the parser reaches a bound.
    fn search(&mut self, data: impl InputBytes, bounds: Bounds, state: &mut Parse, out: &mut Commands<'_>) -> Stop
    where
        Self: Sized,
    {
        parse_with(self, data, bounds, state, out)
    }

    /// The bytes from `at` that the hash of `at` reads.
    fn reach(&self, at: usize) -> usize;

    fn store(&mut self, data: impl InputBytes, at: usize);

    /// Stores each position of `range` in order.
    fn store_each(&mut self, data: impl InputBytes, range: Range<usize>) {
        for at in range {
            self.store(data, at);
        }
    }

    /// Indexes the positions of a copy that have enough bytes for their hash.
    fn store_range(&mut self, data: impl InputBytes, mut range: Range<usize>, end: usize) {
        // The hash width can only increase. Each position before the last complete hash also fits.
        while !range.is_empty() && range.end - 1 + self.reach(range.end - 1) > end {
            range.end -= 1;
        }
        self.store_each(data, range);
    }

    /// Visits the distances in the hash row. The long search checks each distance against the window.
    fn distances(&self, data: impl InputBytes, at: usize, visit: impl FnMut(usize));

    /// Starts the loads of the hash row that a search at `at` reads. The tables of a long stream are larger than
    /// the nearest caches, and the row of a search is known one search before it.
    fn prefetch(&self, data: impl InputBytes, at: usize);

    /// Finds the best copy at `at`. A long search reads the row before it stores `at`.
    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
    ) -> Found;
}

/// Starts the load of the cache line of `target`. The instruction reads no value and accepts each address.
#[inline(always)]
fn prefetch<T>(target: &T) {
    let line = core::ptr::from_ref(target);
    #[cfg(target_arch = "x86_64")]
    #[expect(
        unsafe_code,
        reason = "`_mm_prefetch` needs SSE, and the x86-64 architecture puts SSE in each CPU"
    )]
    // SAFETY: the only condition of the call is SSE at run time, and each x86-64 CPU has it. The intrinsic is safe
    // for each pointer: PREFETCHT0 only hints at a load and faults on no address.
    unsafe {
        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(line.cast());
    }
    #[cfg(target_arch = "aarch64")]
    #[expect(
        unsafe_code,
        reason = "PRFM reads no value, faults on no address, and changes no register or flag"
    )]
    // SAFETY: PRFM is in the A64 base instruction set. It only hints at a load, faults on no address, and writes no
    // memory, register, or flag, as the options state.
    unsafe {
        core::arch::asm!("prfm pldl1keep, [{line}]", line = in(reg) line, options(nostack, preserves_flags, readonly));
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = line;
}

const MUL32: u32 = 0x1E35_A7BD;
const MUL64: u64 = 0x1FE3_5A7B_D357_9BD3;

/// The multiplier that hashes the first `bytes` bytes of a word of 8: the top bits of the product are the hash. Its
/// shift drops the bytes after the key. For 4 bytes the product holds the 32-bit product with `MUL32` in its top half.
const fn multiplier(bytes: u32) -> u64 {
    if bytes == 4 {
        (MUL32 as u64) << 32
    } else {
        MUL64 << (64 - 8 * bytes)
    }
}

/// The prefix selects the long hash width and the cost rule for four decimal digits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Prefix {
    Binary,
    Numbers,
    Words,
}

impl Prefix {
    pub(super) fn classify(sample: &[u8]) -> Self {
        let mut letters = 0;
        let mut digits = 0;
        for &b in sample {
            if !b.is_ascii_graphic() && !b.is_ascii_whitespace() {
                return Self::Binary;
            }
            letters += usize::from(b.is_ascii_alphabetic() || b == b' ');
            digits += usize::from(b.is_ascii_digit());
        }
        if digits >= letters
            && sample
                .array_windows::<5>()
                .any(|key| key.iter().all(u8::is_ascii_digit))
        {
            Self::Numbers
        } else {
            Self::Words
        }
    }
}

/// A match finder where each of `KEYS` hashes of `BYTES` bytes keeps its last `SLOTS` positions in a ring, with an
/// 8-bit tag of the hash for each, so a search compares the data only where the tags agree.
pub(super) struct Tagged<'a, const KEYS: usize, const SLOTS: usize, const BYTES: u32> {
    /// The insertion cursor wraps modulo the number of slots in the row.
    cursors: &'a mut [u8; KEYS],
    positions: &'a mut [[u32; SLOTS]; KEYS],
    tags: &'a mut [[u8; SLOTS]; KEYS],
    /// The value of the first position of the stream. Each value below it belongs to an earlier stream.
    origin: u32,
    pub(super) lookups: Lookups,
    prefix: Prefix,
    /// The multiplier of the key that the prefix selects.
    multiplier: u64,
    /// The mask of the rows that the stream uses: a power of two at most `KEYS`, less one.
    rows: usize,
}

impl<'a, const KEYS: usize, const SLOTS: usize, const BYTES: u32> Tagged<'a, KEYS, SLOTS, BYTES> {
    /// A finder over the first `rows` rows of the table, a power of two at most `KEYS`.
    pub(super) fn new(
        words: &'a mut [u32],
        tags: &'a mut [u8],
        origin: u32,
        lookups: Lookups,
        prefix: Prefix,
        rows: usize,
    ) -> Self {
        assert!(
            rows.is_power_of_two() && rows <= KEYS,
            "the rows in use are a power of two in the table"
        );
        let (cursors, positions) = words.split_at_mut(KEYS / size_of::<u32>());
        Self {
            cursors: crate::stream::word_bytes(cursors)
                .try_into()
                .expect("one cursor per hash row"),
            positions: positions.as_chunks_mut().0.try_into().expect("one position per slot"),
            tags: tags.as_chunks_mut().0.try_into().expect("one tag per slot"),
            origin,
            lookups,
            prefix,
            multiplier: multiplier(Self::key_bytes(prefix)),
            rows: rows - 1,
        }
    }

    #[inline]
    const fn key_bytes(prefix: Prefix) -> u32 {
        // Decimal data fills the rows of four-byte keys with short copies of digits.
        match (BYTES, prefix) {
            (5, Prefix::Words) => 6,
            (4, Prefix::Numbers) => 5,
            _ => BYTES,
        }
    }

    /// The key of the ring and the tag of the 8 bytes `word`: the top bits of the product, with the tag in the low 8.
    /// The mask `rows` keeps the key in the rows that the stream uses.
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the shift leaves the bits of the key and the tag, and the tag is the low 8"
    )]
    const fn keyed(word: u64, multiplier: u64, rows: usize) -> (usize, u8) {
        let h = (word.wrapping_mul(multiplier) >> (56 - KEYS.trailing_zeros())) as usize;
        ((h >> 8) & rows & (KEYS - 1), h as u8)
    }

    /// The key of the ring and the tag of the bytes at `at`. A key of 4 bytes reads only those bytes.
    #[inline]
    fn hash(&self, data: impl InputBytes, at: usize) -> (usize, u8) {
        let word = if self.reach(at) == 4 {
            u64::from(load32(data, at))
        } else {
            load64(data, at)
        };
        Self::keyed(word, self.multiplier, self.rows)
    }
}

/// Writes `value` and `tag` to the next slot of the row `key`. One index serves both tables.
#[inline]
fn put<const KEYS: usize, const SLOTS: usize>(
    cursors: &mut [u8; KEYS],
    positions: &mut [[u32; SLOTS]; KEYS],
    tags: &mut [[u8; SLOTS]; KEYS],
    (key, tag): (usize, u8),
    value: u32,
) {
    const { assert!((KEYS * SLOTS).is_power_of_two()) }
    let cursor = cursors[key];
    cursors[key] = cursor.wrapping_add(1);
    // The mask is the size of both tables, so it bounds the index.
    let slot = (key * SLOTS + (usize::from(!cursor) & (SLOTS - 1))) & (KEYS * SLOTS - 1);
    positions.as_flattened_mut()[slot] = value;
    tags.as_flattened_mut()[slot] = tag;
}

impl<const KEYS: usize, const SLOTS: usize, const BYTES: u32> Finder for Tagged<'_, KEYS, SLOTS, BYTES> {
    fn reach(&self, _: usize) -> usize {
        if Self::key_bytes(self.prefix) == 4 { 4 } else { 8 }
    }

    fn distances(&self, data: impl InputBytes, at: usize, mut visit: impl FnMut(usize)) {
        let (key, tag) = self.hash(data, at);
        let here = self.origin.wrapping_add(clock(at));
        // A reused row starts at another physical slot. Tied copies keep the same order by age.
        let head = usize::from(self.cursors[key].wrapping_neg());
        for age in 0..SLOTS {
            let slot = head.wrapping_add(age) & (SLOTS - 1);
            if self.tags[key][slot] == tag {
                visit(here.wrapping_sub(self.positions[key][slot]) as usize);
            }
        }
    }

    #[inline]
    fn prefetch(&self, data: impl InputBytes, at: usize) {
        let (key, _) = self.hash(data, at);
        prefetch(&self.tags[key]);
        // A row of 32 positions holds two cache lines.
        for line in self.positions[key].as_chunks::<16>().0 {
            prefetch(line);
        }
    }

    // The arithmetic of a store and a search wraps: positions, lengths, and slots stay far below the limits of their
    // types, and an index past a table fails its bounds check.
    fn store(&mut self, data: impl InputBytes, at: usize) {
        let hash = self.hash(data, at);
        let value = self.origin.wrapping_add(clock(at));
        put(self.cursors, self.positions, self.tags, hash, value);
    }

    // Out of line, so that the loop keeps its tables and the hash constant in registers.
    #[inline(never)]
    fn store_each(&mut self, data: impl InputBytes, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let (multiplier, rows) = (self.multiplier, self.rows);
        let (cursors, positions, tags) = (&mut *self.cursors, &mut *self.positions, &mut *self.tags);
        // Each window of 8 contiguous bytes loads with no bounds check.
        let tail = data.tail(range.start);
        let whole = range.len().min(tail.len().saturating_sub(7));
        let mut value = self.origin.wrapping_add(clock(range.start));
        for word in tail.get(..whole + 7).unwrap_or(&[]).array_windows() {
            put(
                cursors,
                positions,
                tags,
                Self::keyed(u64::from_le_bytes(*word), multiplier, rows),
                value,
            );
            value = value.wrapping_add(1);
        }
        // The last positions of a key of 4 bytes, and the positions at a wrap of the history.
        for at in range.start + whole..range.end {
            self.store(data, at);
        }
    }

    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
    ) -> Found {
        let mut best = Found::NONE;
        let (key, tag) = self.hash(data, at);
        // The tags of the ring first, so that their load overlaps the test of the last distances.
        #[expect(clippy::cast_possible_truncation, reason = "a ring has 16 or 32 slots")]
        let size = SLOTS as u32;
        let mask = size - 1;
        let cursor = self.cursors[key];
        let head = u32::from(cursor.wrapping_neg()) & mask;
        // Visit newest first. Unwritten and expired positions fall outside the backward window.
        // Both row sizes divide 32. The slot mask maps the wrapped high bits back to a 16-slot row.
        let mut matches = tag_matches(&self.tags[key], tag).rotate_right(head);
        // The last distances first: a copy of one of them takes a short code.
        // The finder has at least four bytes at both positions, including during a lazy search.
        let prefix = load32(data, at);
        let [d0, d1, d2, d3] = *ring;
        // One probe for each distance, written out, so each probe holds its rank as a constant. As a loop, the
        // probes took 6% more instructions on the M1 Pro.
        best = recent(data, at, prefix, (0, d0), max_length, max_backward, best);
        best = recent(data, at, prefix, (1, d1), max_length, max_backward, best);
        best = recent(data, at, prefix, (2, d2), max_length, max_backward, best);
        best = recent(data, at, prefix, (3, d3), max_length, max_backward, best);
        // Copies of at least 4 bytes, so each candidate compares the 4 bytes that end one past the best length. Those
        // bytes at `at` change only with the best copy, so each candidate loads only its own.
        let here = self.origin.wrapping_add(clock(at));
        let mut last = best.len().max(3).wrapping_sub(3);
        if matches != 0 && last + 3 < max_length {
            let row = &self.positions[key];
            // The window ends with the word at `at`. The word of a candidate ends `backward` bytes before that end,
            // so one comparison with the length of the window bounds its load.
            let mut window = data.before(at + last + 4);
            let mut word = load32(data, at.wrapping_add(last));
            while matches != 0 {
                let slot = (head.wrapping_add(matches.trailing_zeros()) & mask) as usize;
                matches &= matches.wrapping_sub(1);
                let backward = here.wrapping_sub(row[slot]) as usize;
                if backward > max_backward {
                    break;
                }
                let other = match window
                    .len()
                    .checked_sub(backward + 4)
                    .and_then(|start| window[start..].first_chunk())
                {
                    Some(bytes) => u32::from_le_bytes(*bytes),
                    // A wrapped history holds this word in its other part.
                    None => load32(data, at.wrapping_add(last).wrapping_sub(backward)),
                };
                if word != other {
                    continue;
                }
                let len = data.matching(at.wrapping_sub(backward), at, max_length);
                if len >= 4 {
                    let score = score(len, backward);
                    if best.score() < score {
                        best = Found::new(len, len, backward, score);
                        if len >= max_length {
                            break;
                        }
                        last = len - 3;
                        window = data.before(at + last + 4);
                        word = load32(data, at + last);
                    }
                }
            }
        }
        if best.long() {
            return best;
        }
        let slot = usize::from(!cursor) & (SLOTS - 1);
        self.positions[key][slot] = here;
        self.tags[key][slot] = tag;
        self.cursors[key] = cursor.wrapping_add(1);
        if best.distance() == 0 {
            best = self
                .lookups
                .search(self.prefix, data, at, max_length, max_backward, best);
        }
        best
    }
}

/// The better of `best` and the copy at the last distance `backward`, which has the rank `i` in the ring.
#[inline(always)]
fn recent(
    data: impl InputBytes,
    at: usize,
    prefix: u32,
    (i, backward): (usize, usize),
    max_length: usize,
    max_backward: usize,
    best: Found,
) -> Found {
    if backward == 0 || backward > max_backward {
        return best;
    }
    let prev = at.wrapping_sub(backward);
    let diff = prefix ^ load32(data, prev);
    if diff & 0xFFFF != 0 || best.len() >= max_length {
        return best;
    }
    let len = if diff == 0 {
        4 + data.matching(prev + 4, at + 4, max_length - 4)
    } else {
        (diff.trailing_zeros() / 8) as usize
    };
    if len >= 3 || (len == 2 && i < 2) {
        let mut score = score_last(len);
        if best.score() < score {
            if i != 0 {
                score = score.wrapping_sub(39 + ((0x1CA10 >> (i & 0xE)) & 0xE));
            }
            if best.score() < score {
                return Found::new(len, len, backward, score);
            }
        }
    }
    best
}

/// Each bit names a slot whose tag equals `tag`. Each group contains sixteen slots.
// Inlining made the M1 Pro build load each tag separately.
#[inline(never)]
fn tag_matches<const SLOTS: usize>(tags: &[u8; SLOTS], tag: u8) -> u32 {
    const { assert!(SLOTS == 16 || SLOTS == 32) }
    let mut matches = 0;
    for (group, tags) in tags.as_chunks::<16>().0.iter().enumerate() {
        let bits = tags
            .iter()
            .enumerate()
            .fold(0_u16, |mask, (i, &value)| mask | (u16::from(value == tag) << i));
        matches |= u32::from(bits) << (16 * group);
    }
    matches
}

/// Two match finders: the short one searches the positions of the stream before `from`, and the long one the
/// positions after it. The switch depends only on the position, so each split of the input gives the same parse.
/// A session fills the long table in input order as it approaches the switch.
pub(super) struct Switch<S, L> {
    pub(super) short: S,
    pub(super) long: L,
    pub(super) from: usize,
    pub(super) history: usize,
    /// Positions below this offset have entered the long table or are outside the window.
    pub(super) indexed: usize,
}

impl<S: Finder, L: Finder> Switch<S, L> {
    /// Stores each position of the first window once, in the same order for every input split.
    pub(super) fn index_to(&mut self, data: impl InputBytes, to: usize) {
        let end = to.min(self.from);
        self.long
            .store_each(data, self.indexed.max(self.from.saturating_sub(self.history))..end);
        self.indexed = self.indexed.max(end);
    }
}

impl<S: Finder, L: Finder> Finder for Switch<S, L> {
    fn search(&mut self, data: impl InputBytes, bounds: Bounds, state: &mut Parse, out: &mut Commands<'_>) -> Stop {
        if bounds.end - bounds.base <= self.from {
            parse_with(&mut self.short, data, bounds, state, out)
        } else if self.indexed >= self.from && state.pos - bounds.base >= self.from {
            parse_with(&mut self.long, data, bounds, state, out)
        } else {
            parse_with(self, data, bounds, state, out)
        }
    }

    fn reach(&self, at: usize) -> usize {
        if at < self.from {
            self.short.reach(at)
        } else {
            self.long.reach(at)
        }
    }

    fn store(&mut self, data: impl InputBytes, at: usize) {
        if at < self.from {
            self.short.store(data, at);
        } else {
            self.index_to(data, self.from);
            self.long.store(data, at);
        }
    }

    fn store_each(&mut self, data: impl InputBytes, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let switch = self.from.clamp(range.start, range.end);
        self.short.store_each(data, range.start..switch);
        if switch < range.end {
            self.index_to(data, self.from);
            self.long.store_each(data, switch..range.end);
        }
    }

    fn distances(&self, data: impl InputBytes, at: usize, visit: impl FnMut(usize)) {
        if at < self.from {
            self.short.distances(data, at, visit);
        } else {
            self.long.distances(data, at, visit);
        }
    }

    #[inline]
    fn prefetch(&self, data: impl InputBytes, at: usize) {
        if at < self.from {
            self.short.prefetch(data, at);
        } else {
            self.long.prefetch(data, at);
        }
    }

    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
    ) -> Found {
        if at < self.from {
            self.short.find(data, ring, at, max_length, max_backward)
        } else {
            self.index_to(data, self.from);
            self.long.find(data, ring, at, max_length, max_backward)
        }
    }
}

/// The commands of a meta-block.
pub(super) struct Commands<'a> {
    pub(super) list: &'a mut [PackedCommand],
    pub(super) len: usize,
}

impl Commands<'_> {
    #[inline]
    pub(super) fn push(&mut self, command: Command) {
        self.list[self.len] = command.pack();
        self.len += 1;
    }
}

/// The match search compares at most this many bytes before it chooses a distance.
const SEARCH_BYTES: usize = 256;
/// Four lazy steps can shorten the search by four bytes.
const LONG_FROM: usize = SEARCH_BYTES - 4;
/// A chosen distance can extend to this copy length as more input arrives.
const MATCH_MAX: usize = 1 << 16;
/// The search also needs room for the lazy steps, hash loads, and skipped literals.
pub(super) const LOOKAHEAD: usize = SEARCH_BYTES + 64;

/// The number of consecutive literals after which the parse skips searches.
const SPREE: usize = 64;

/// A long copy keeps its matching distances until the next bytes distinguish them.
#[derive(Clone, Copy)]
struct LongCopy {
    start: usize,
    indexed: usize,
    period: usize,
    /// Up to 32 hash positions and four recent distances can match the first `LONG_FROM` bytes.
    distances: [usize; 36],
    count: usize,
}

impl LongCopy {
    fn new(
        finder: &impl Finder,
        data: impl InputBytes,
        base: usize,
        at: usize,
        reach: usize,
        ring: &[usize; 4],
        first: usize,
    ) -> Self {
        let mut copy = Self {
            start: base + at,
            indexed: base + at + 2,
            period: if first < LONG_FROM / 4 { first } else { 0 },
            distances: [0; 36],
            count: 1,
        };
        copy.distances[0] = first;
        let mut add = |distance| {
            if distance != 0 && distance <= reach && !copy.distances[..copy.count].contains(&distance) {
                let prev = at - distance;
                if data.matching(prev, at, LONG_FROM) == LONG_FROM {
                    copy.distances[copy.count] = distance;
                    copy.count += 1;
                }
            }
        };
        for &distance in ring {
            add(distance);
        }
        finder.distances(data, at, add);
        copy
    }

    /// Extends each live distance over the new bytes and keeps those that reach the end.
    fn extend(&mut self, data: impl InputBytes, at: usize, more: usize) -> (usize, usize) {
        let (mut longest, mut best, mut kept) = (0, self.distances[0], 0);
        for i in 0..self.count {
            let distance = self.distances[i];
            let len = data.matching(at, at - distance, more);
            if len > longest {
                longest = len;
                best = distance;
            }
            if len == more {
                self.distances[kept] = distance;
                kept += 1;
            }
        }
        self.count = kept;
        (longest, best)
    }
}

/// The state of a parse that continues over calls.
#[derive(Clone, Copy)]
pub(super) struct Parse {
    /// The stream position of the next byte to parse.
    pub(super) pos: usize,
    /// The last four distances.
    pub(super) ring: [usize; 4],
    /// The literals after the last command.
    pub(super) insert: usize,
    /// The stream position after which a run of literals stores and searches fewer positions.
    random_from: usize,
    long: Option<LongCopy>,
}

impl Parse {
    pub(super) const START: Self = Self {
        pos: 0,
        ring: INITIAL_DISTANCES,
        insert: 0,
        random_from: SPREE,
        long: None,
    };

    /// Moves the outstanding copy and search positions to the next range of local offsets.
    pub(super) fn rebase(&mut self, by: usize) {
        self.pos -= by;
        self.random_from = self.random_from.saturating_sub(by);
        if let Some(copy) = &mut self.long {
            copy.start -= by;
            copy.indexed -= by;
        }
    }

    /// Starts a meta-block at the current position.
    pub(super) const fn meta_block(&mut self) {
        self.random_from = self.pos + SPREE;
    }

    pub(super) const fn extending(&self) -> bool {
        self.long.is_some()
    }

    fn command(
        &mut self,
        out: &mut Commands<'_>,
        len: usize,
        code_len: usize,
        distance: usize,
        reach: usize,
        code: usize,
    ) {
        if distance <= reach && code > 0 {
            self.ring = [distance, self.ring[0], self.ring[1], self.ring[2]];
        }
        out.push(Command::new(self.insert, len, code_len, code));
        self.insert = 0;
    }
}

/// Why a parse stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    /// It reached `frontier`, before the end.
    Frontier,
    /// The list of commands has room for only the last.
    Full,
    /// The positions left before `end` are too few to search: they are literals.
    End,
}

/// Stream offsets and the largest backward distance for one search.
#[derive(Clone, Copy)]
pub(super) struct Bounds {
    base: usize,
    frontier: usize,
    end: usize,
    window: usize,
}

/// Parses from `state.pos` into commands, up to the stream position `frontier` or the end of the meta-block at
/// `block_end`. `data` holds the stream from the position `base`. A copy reaches back at most `window` bytes. Copies that a
/// later position beats by enough are dropped for a literal, up to 4 in a row.
#[expect(clippy::too_many_arguments, reason = "the parts of one parse")]
pub(super) fn parse(
    finder: &mut impl Finder,
    data: impl InputBytes,
    base: usize,
    frontier: usize,
    block_end: usize,
    window: usize,
    state: &mut Parse,
    out: &mut Commands<'_>,
) -> Stop {
    let end = block_end.min(base + data.len());
    let bounds = Bounds {
        base,
        frontier,
        end,
        window,
    };
    loop {
        if let Some(copy) = &mut state.long {
            // Eight more bytes determine every hash in a copy. At the block end only complete hashes enter.
            let until = if end == block_end { end } else { end.saturating_sub(8) };
            let until = until.min(copy.start + MATCH_MAX);
            let at = state.pos - base;
            let more = until - state.pos;
            let (len, distance) = copy.extend(data, at, more);
            state.pos += len;
            let waiting = len == more && state.pos < copy.start + MATCH_MAX && end < block_end;
            // A nearby repeat needs only its last four periods. Other copies enter the hash as they grow.
            if copy.period != 0 && !waiting {
                copy.indexed = copy.indexed.max(state.pos.saturating_sub(4 * copy.period));
            }
            if copy.period == 0 || !waiting {
                let range = copy.indexed - base..state.pos - base;
                finder.store_range(data, range, end - base);
                copy.indexed = state.pos;
            }
            if waiting {
                return Stop::Frontier;
            }
            let start = copy.start;
            let len = state.pos - start;
            let reach = start.min(window);
            let code = distance_code(distance, reach, &state.ring);
            state.command(out, len, len, distance, reach, code);
            state.random_from = state.pos + len + SPREE;
            state.long = None;
        }
        let stop = finder.search(data, bounds, state, out);
        if !state.extending() {
            return stop;
        }
    }
}

fn parse_with(
    finder: &mut impl Finder,
    data: impl InputBytes,
    Bounds {
        base,
        frontier,
        end,
        window,
    }: Bounds,
    state: &mut Parse,
    out: &mut Commands<'_>,
) -> Stop {
    let (frontier, end) = (frontier - base, end - base);
    let mut pos = state.pos - base;
    let mut random_from = state.random_from.saturating_sub(base);
    let stop = loop {
        if pos + finder.reach(pos) >= end {
            break Stop::End;
        }
        if pos >= frontier {
            break Stop::Frontier;
        }
        if out.len + 2 > out.list.len() {
            break Stop::Full;
        }
        let mut max_length = (end - pos).min(SEARCH_BYTES);
        let reach = (base + pos).min(window);
        // The next search is at the next byte, unless this one finds a copy.
        finder.prefetch(data, pos + 1);
        let mut found = finder.find(data, &state.ring, pos, max_length, reach);
        if found.score() > MIN_SCORE {
            let mut delayed = 0;
            max_length -= 1;
            while !found.long() {
                let reach = (base + pos + 1).min(window);
                finder.prefetch(data, pos + 2);
                let later = finder.find(data, &state.ring, pos + 1, max_length, reach);
                if later.long() || later.score() >= found.score() + 175 {
                    pos += 1;
                    state.insert += 1;
                    found = later;
                    delayed += 1;
                    if delayed < 4 && pos + finder.reach(pos) < end {
                        max_length -= 1;
                        continue;
                    }
                }
                break;
            }
            let reach = (base + pos).min(window);
            if found.long() {
                state.long = Some(LongCopy::new(
                    finder,
                    data,
                    base,
                    pos,
                    reach,
                    &state.ring,
                    found.distance(),
                ));
                finder.store(data, pos);
                pos += LONG_FROM;
                break Stop::Frontier;
            }
            let (len, distance) = (found.len(), found.distance());
            random_from = pos + 2 * len + SPREE;
            finder.prefetch(data, pos + len);
            let code = distance_code(distance, reach, &state.ring);
            state.command(out, len, found.code_len(), distance, reach, code);
            // A run copied from close by stores only its last positions, which keeps the hash useful.
            let range_end = pos + len;
            let mut range_start = pos + 2;
            if distance < len >> 2 {
                range_start = range_end.min(range_start.max(pos + len - (distance << 2)));
            }
            finder.store_range(data, range_start..range_end, end);
            pos += len;
        } else {
            state.insert += 1;
            pos += 1;
            // Skip searches first. Keep each position for later copies until the run persists.
            if pos > random_from {
                let (step, span) = if pos > random_from + 4 * SPREE { (4, 16) } else { (1, 8) };
                let margin = (finder.reach(pos) - 1).max(step);
                let jump = (pos + span).min(end - margin);
                let run = pos;
                while pos < jump {
                    finder.store(data, pos);
                    pos += step;
                }
                state.insert += pos - run;
            }
        }
    };
    state.pos = base + pos;
    state.random_from = base + random_from;
    stop
}
