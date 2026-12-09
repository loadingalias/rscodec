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
    /// The command in four words: the insert, the copy with its cut above bit 25, the symbol, and the distance
    /// code.
    #[inline]
    pub(super) fn pack(self) -> [u32; 4] {
        [
            self.insert,
            self.copy | ((self.copy_code - self.copy) << 25),
            u32::from(self.symbol),
            self.code,
        ]
    }

    #[inline]
    pub(super) fn unpack(w: [u32; 4]) -> Self {
        let copy = w[1] & 0x1FF_FFFF;
        #[expect(clippy::cast_possible_truncation, reason = "the symbol is below 704")]
        Self {
            insert: w[0],
            copy,
            symbol: w[2] as u16,
            code: w[3],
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

/// The best copy found at a position.
#[derive(Clone, Copy)]
pub(super) struct Found {
    len: usize,
    /// The length of the dictionary word, or `len`.
    code_len: usize,
    distance: usize,
    score: usize,
}

impl Found {
    const fn long(self) -> bool {
        self.distance != 0 && self.len >= LONG_FROM
    }

    const fn none(len: usize) -> Self {
        Self {
            len,
            code_len: len,
            distance: 0,
            score: MIN_SCORE,
        }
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

    /// Checks both dictionary slots for a word at `at` that can beat `out`.
    #[inline]
    fn search<const FOUR_DIGITS: bool>(
        &mut self,
        data: impl InputBytes,
        at: usize,
        max_length: usize,
        max_backward: usize,
        out: &mut Found,
    ) {
        if self.matches < self.lookups >> 7 {
            return;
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
            return;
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
                    && word::<FOUR_DIGITS>(
                        head,
                        (entry & 0x1F) as usize,
                        ((entry >> 5) & 0x7FF) as usize,
                        max_length,
                        max_backward,
                        out,
                    )
                {
                    self.matches += 1;
                }
            }
        }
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

/// Tests the dictionary word `index` of `len` bytes, and its cuts of up to 9 bytes, against the data `head`.
#[inline]
fn word<const FOUR_DIGITS: bool>(
    head: [u64; 3],
    len: usize,
    index: usize,
    max_length: usize,
    max_backward: usize,
    out: &mut Found,
) -> bool {
    if len > max_length {
        return false;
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
        return false;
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
        return false;
    }
    // In a run of decimal digits, four literals can cost fewer bits than a short dictionary reference.
    if !FOUR_DIGITS && len < 8 && matched == 4 && head[0].to_le_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let cut = len - matched;
    let transform = (cut << 2) + ((CUT_TRANSFORMS >> (cut * 6)) & 0x3F) as usize;
    let distance = max_backward + 1 + index + (transform << NDBITS[len]);
    if distance > DISTANCE_MAX {
        return false;
    }
    let score = score(matched, distance);
    if score < out.score {
        return false;
    }
    *out = Found {
        len: matched,
        code_len: len,
        distance,
        score,
    };
    true
}

/// A match finder: a hash of the positions seen, which gives the longest copy at a position.
pub(super) trait Finder {
    /// Quality 4 starts a lazy search at the previous length. It checks older recent distances after choosing a copy.
    const QUALITY_FOUR: bool;

    /// A quality-4 search can use the short table after a miss in the long table.
    const PROBE_MISSES: bool = false;

    fn probe_miss(&mut self, _data: impl InputBytes, _at: usize, _reach: usize, _out: &mut Found) {}

    /// The bytes from `at` that the hash of `at` reads.
    fn reach(&self, at: usize) -> usize;

    fn store(&mut self, data: impl InputBytes, at: usize);

    /// Indexes the positions of a copy that have enough bytes for their hash.
    fn store_range(&mut self, data: impl InputBytes, range: Range<usize>, end: usize) {
        for at in range {
            if at + self.reach(at) <= end {
                self.store(data, at);
            }
        }
    }

    /// Visits the distances in the hash row. The long search checks each distance against the window.
    fn distances(&self, data: impl InputBytes, at: usize, visit: impl FnMut(usize));

    /// Finds the best copy at `at` that beats `out`. A long search reads the row before it stores `at`.
    #[expect(clippy::too_many_arguments, reason = "the limits of one search")]
    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
        dictionary: usize,
        out: &mut Found,
    );
}

const MUL32: u32 = 0x1E35_A7BD;
const MUL64: u64 = 0x1FE3_5A7B_D357_9BD3;

/// The top `bits` bits, at most 32, of a hash of the first `bytes` bytes at `at`.
#[inline]
fn hash_bytes(data: impl InputBytes, at: usize, bytes: u32, bits: u32) -> u32 {
    if bytes == 4 {
        load32(data, at).wrapping_mul(MUL32) >> (32 - bits)
    } else {
        #[expect(clippy::cast_possible_truncation, reason = "the hash keeps at most 32 bits")]
        let hash = ((load64(data, at) << (64 - 8 * bytes)).wrapping_mul(MUL64) >> (64 - bits)) as u32;
        hash
    }
}

/// The last four positions of each hash, newest first.
pub(super) struct Recent<'a, const KEYS: usize, const BYTES: u32, const DICTIONARY: bool> {
    pub(super) slots: &'a mut [[u32; 4]; KEYS],
    /// The value of the first byte of the data. Each value below the first position of the stream belongs to an
    /// earlier stream.
    pub(super) origin: u32,
    pub(super) lookups: Lookups,
}

impl<const KEYS: usize, const BYTES: u32, const DICTIONARY: bool> Recent<'_, KEYS, BYTES, DICTIONARY> {
    #[inline]
    fn hash(data: impl InputBytes, at: usize) -> usize {
        // A four-byte key can find a binary word even when its fifth byte differs.
        let bytes = if BYTES == 5 && load32(data, at) & 0x8080_8080 != 0 {
            4
        } else {
            BYTES
        };
        hash_bytes(data, at, bytes, KEYS.trailing_zeros()) as usize
    }

    #[inline]
    fn push(&mut self, key: usize, here: u32) {
        let slots = &mut self.slots[key];
        *slots = [here, slots[0], slots[1], slots[2]];
    }
}

impl<const KEYS: usize, const BYTES: u32, const DICTIONARY: bool> Finder for Recent<'_, KEYS, BYTES, DICTIONARY> {
    const QUALITY_FOUR: bool = true;
    const PROBE_MISSES: bool = BYTES == 5;

    fn probe_miss(&mut self, data: impl InputBytes, at: usize, reach: usize, out: &mut Found) {
        // After the switch, each slot keeps the newest position of a separate five-byte hash.
        let key = hash_bytes(data, at, BYTES, KEYS.trailing_zeros() + 2) as usize;
        let here = self.origin.wrapping_add(clock(at));
        let prev = core::mem::replace(&mut self.slots[key >> 2][key & 3], here);
        let distance = here.wrapping_sub(prev) as usize;
        if distance != 0 && distance <= reach && out.len <= 5 {
            let score = score(5, distance);
            // Both positions have eight bytes for the hash. Shift out the three bytes after the key.
            if score > out.score && (load64(data, at.wrapping_sub(distance)) ^ load64(data, at)) << 24 == 0 {
                *out = Found {
                    len: 5,
                    code_len: 5,
                    distance,
                    score,
                };
            }
        }
    }

    fn reach(&self, _: usize) -> usize {
        8
    }

    fn distances(&self, data: impl InputBytes, at: usize, mut visit: impl FnMut(usize)) {
        let key = Self::hash(data, at);
        let here = self.origin.wrapping_add(clock(at));
        for &stored in &self.slots[key] {
            visit(here.wrapping_sub(stored) as usize);
        }
    }

    fn store(&mut self, data: impl InputBytes, at: usize) {
        self.push(Self::hash(data, at), self.origin.wrapping_add(clock(at)));
    }

    fn store_range(&mut self, data: impl InputBytes, range: Range<usize>, end: usize) {
        let stop = range.end.min(end.saturating_sub(7));
        if range.start >= stop {
            return;
        }
        let count = stop - range.start;
        if BYTES == 5
            && let Some(bytes) = data.tail(range.start).get(..count + 7)
        {
            let origin = self.origin.wrapping_add(clock(range.start));
            let mut i = 0;
            while i < count {
                let word = bytes[i..].first_chunk::<8>().expect("each hash has eight bytes");
                let key = Self::hash(word.as_slice(), 0);
                let value = u64::from_le_bytes(*word);
                if value == value.rotate_left(8) && count - i >= 4 {
                    // Eight equal bytes give four equal five-byte keys. Only the last four positions survive.
                    i += 4 + bytes.matching(i + 7, i + 8, count - i - 4);
                    let last = origin.wrapping_add(clock(i - 1));
                    self.slots[key] = [last, last.wrapping_sub(1), last.wrapping_sub(2), last.wrapping_sub(3)];
                } else {
                    self.push(key, origin.wrapping_add(clock(i)));
                    i += 1;
                }
            }
        } else {
            for at in range.start..stop {
                self.store(data, at);
            }
        }
    }

    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
        dictionary: usize,
        out: &mut Found,
    ) {
        let key = Self::hash(data, at);
        let min_score = out.score;
        let mut best_score = out.score;
        let mut best_len = out.len;
        let mut next = data.get_byte(at.wrapping_add(best_len));
        let cached = ring[0];
        // The window limit is at most the stream position, which `at` is not after the window slides.
        if cached != 0 && cached <= max_backward {
            let prev = at.wrapping_sub(cached);
            if next == Some(data.byte(prev.wrapping_add(best_len))) {
                let len = data.matching(prev, at, max_length);
                // A short copy at the last distance can omit the distance symbol.
                if len >= 4 || (BYTES == 5 && len >= 2) {
                    let score = score_last(len);
                    if best_score < score {
                        *out = Found {
                            len,
                            code_len: len,
                            distance: cached,
                            score,
                        };
                        best_len = len;
                        best_score = score;
                        next = data.get_byte(at.wrapping_add(len));
                    }
                }
            }
        }
        let here = self.origin.wrapping_add(clock(at));
        for stored in self.slots[key] {
            let backward = here.wrapping_sub(stored) as usize;
            if backward > max_backward {
                break;
            }
            if backward == 0 {
                continue;
            }
            let prev = at.wrapping_sub(backward);
            if next.is_none() || next != data.get_byte(prev.wrapping_add(best_len)) {
                continue;
            }
            let len = data.matching(prev, at, max_length);
            if len >= 4 {
                let score = score(len, backward);
                if best_score < score {
                    best_len = len;
                    best_score = score;
                    next = data.get_byte(at.wrapping_add(len));
                    *out = Found {
                        len,
                        code_len: len,
                        distance: backward,
                        score,
                    };
                }
            }
        }
        if DICTIONARY && min_score == out.score {
            self.lookups.search::<false>(data, at, max_length, dictionary, out);
        }
        if !out.long() {
            self.push(key, here);
        }
    }
}

/// A match finder where each of `KEYS` hashes of `BYTES` bytes keeps its last `SLOTS` positions in a ring, with an
/// 8-bit tag of the hash for each, so a search compares the data only where the tags agree.
pub(super) struct Tagged<'a, const KEYS: usize, const SLOTS: usize, const BYTES: u32> {
    /// The positions stored for each hash, which also set the next slot.
    pub(super) counts: &'a mut [u32; KEYS],
    pub(super) positions: &'a mut [[u32; SLOTS]; KEYS],
    pub(super) tags: &'a mut [[u8; SLOTS]; KEYS],
    /// The value of the first position of the stream. Each value below it belongs to an earlier stream.
    pub(super) origin: u32,
    pub(super) lookups: Lookups,
}

impl<const KEYS: usize, const SLOTS: usize, const BYTES: u32> Tagged<'_, KEYS, SLOTS, BYTES> {
    /// The key of the ring and the tag of the bytes at `at`.
    #[inline]
    fn hash(data: impl InputBytes, at: usize) -> (usize, u8) {
        let h = hash_bytes(data, at, BYTES, KEYS.trailing_zeros() + 8);
        #[expect(clippy::cast_possible_truncation, reason = "the tag is the low 8 bits")]
        let tag = h as u8;
        ((h >> 8) as usize & (KEYS - 1), tag)
    }
}

impl<const KEYS: usize, const SLOTS: usize, const BYTES: u32> Finder for Tagged<'_, KEYS, SLOTS, BYTES> {
    const QUALITY_FOUR: bool = false;

    fn reach(&self, _: usize) -> usize {
        if BYTES == 4 { 4 } else { 8 }
    }

    fn distances(&self, data: impl InputBytes, at: usize, mut visit: impl FnMut(usize)) {
        let (key, tag) = Self::hash(data, at);
        let here = self.origin.wrapping_add(clock(at));
        // A reused row starts at another physical slot. Tied copies keep the same order by age.
        let count = self.counts[key];
        let head = count.wrapping_neg() as usize;
        for age in 0..(count as usize).min(SLOTS) {
            let slot = head.wrapping_add(age) & (SLOTS - 1);
            if self.tags[key][slot] == tag {
                visit(here.wrapping_sub(self.positions[key][slot]) as usize);
            }
        }
    }

    // The arithmetic of a store and a search wraps: positions, lengths, and slots stay far below the limits of their
    // types, and an index past a table fails its bounds check.
    fn store(&mut self, data: impl InputBytes, at: usize) {
        let (key, tag) = Self::hash(data, at);
        let count = self.counts[key];
        let slot = !count as usize & (SLOTS - 1);
        self.counts[key] = count.checked_add(1).unwrap_or(clock(SLOTS));
        let value = self.origin.wrapping_add(clock(at));
        self.positions[key][slot] = value;
        self.tags[key][slot] = tag;
    }

    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
        dictionary: usize,
        out: &mut Found,
    ) {
        let min_score = out.score;
        let mut best_score = out.score;
        let mut best_len = out.len;
        let (key, tag) = Self::hash(data, at);
        // The tags of the ring first, so that their load overlaps the test of the last distances.
        #[expect(clippy::cast_possible_truncation, reason = "a ring has 16 or 32 slots")]
        let size = SLOTS as u32;
        let mask = size - 1;
        let count = self.counts[key];
        // The newest position is in the slot after the next one, and the older ones follow it.
        let head = count.wrapping_neg() & mask;
        let filled = count.min(size);
        // Repeat the mask so a shift visits the live slots from newest to oldest across the wrap.
        let matches = tag_matches(&self.tags[key], tag);
        let mut matches = ((matches | (matches << size)) >> head) & ((1_u64 << filled) - 1);
        out.len = 0;
        out.code_len = 0;
        // The last distances first: a copy of one of them takes a short code.
        // The finder has at least four bytes at both positions, including during a lazy search.
        let prefix = load32(data, at);
        for (i, &backward) in ring.iter().enumerate() {
            if backward == 0 || backward > max_backward {
                continue;
            }
            let prev = at.wrapping_sub(backward);
            let diff = prefix ^ load32(data, prev);
            if diff & 0xFFFF != 0 || best_len >= max_length {
                continue;
            }
            let len = if diff == 0 {
                4 + data.matching(prev + 4, at + 4, max_length - 4)
            } else {
                (diff.trailing_zeros() / 8) as usize
            };
            if len >= 3 || (len == 2 && i < 2) {
                let mut score = score_last(len);
                if best_score < score {
                    if i != 0 {
                        score = score.wrapping_sub(39 + ((0x1CA10 >> (i & 0xE)) & 0xE));
                    }
                    if best_score < score {
                        best_score = score;
                        best_len = len;
                        *out = Found {
                            len,
                            code_len: len,
                            distance: backward,
                            score,
                        };
                    }
                }
            }
        }
        // Copies of at least 4 bytes, so each candidate compares the 4 bytes that end one past the best length.
        best_len = best_len.max(3);
        let here = self.origin.wrapping_add(clock(at));
        while matches != 0 {
            let slot = (head.wrapping_add(matches.trailing_zeros()) & mask) as usize;
            matches &= matches.wrapping_sub(1);
            let backward = here.wrapping_sub(self.positions[key][slot]) as usize;
            if backward > max_backward || best_len >= max_length {
                break;
            }
            let prev = at.wrapping_sub(backward);
            let last = best_len.wrapping_sub(3);
            if load32(data, at.wrapping_add(last)) != load32(data, prev.wrapping_add(last)) {
                continue;
            }
            let len = data.matching(prev, at, max_length);
            if len >= 4 {
                let score = score(len, backward);
                if best_score < score {
                    best_score = score;
                    best_len = len;
                    *out = Found {
                        len,
                        code_len: len,
                        distance: backward,
                        score,
                    };
                }
            }
        }
        if out.long() {
            return;
        }
        let slot = (!count & mask) as usize;
        self.positions[key][slot] = here;
        self.tags[key][slot] = tag;
        self.counts[key] = count.checked_add(1).unwrap_or(clock(SLOTS));
        if min_score == out.score {
            self.lookups.search::<true>(data, at, max_length, dictionary, out);
        }
    }
}

/// Each bit names a slot whose tag equals `tag`. Each group contains sixteen slots.
// Inlining made the M1 Pro build load each tag separately.
#[inline(never)]
fn tag_matches<const SLOTS: usize>(tags: &[u8; SLOTS], tag: u8) -> u64 {
    const { assert!(SLOTS == 16 || SLOTS == 32) }
    let mut matches = 0;
    for (group, tags) in tags.as_chunks::<16>().0.iter().enumerate() {
        let bits = tags
            .iter()
            .enumerate()
            .fold(0_u16, |mask, (i, &value)| mask | (u16::from(value == tag) << i));
        matches |= u64::from(bits) << (16 * group);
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
    pub(super) short_copies: bool,
    /// Positions below this offset have entered the long table or are outside the window.
    pub(super) indexed: usize,
}

impl<S: Finder, L: Finder> Switch<S, L> {
    /// Stores each position of the first window once, in the same order for every input split.
    pub(super) fn index_to(&mut self, data: impl InputBytes, to: usize) {
        let end = to.min(self.from);
        for at in self.indexed.max(self.from.saturating_sub(self.history))..end {
            self.long.store(data, at);
        }
        self.indexed = self.indexed.max(end);
    }
}

impl<S: Finder, L: Finder> Finder for Switch<S, L> {
    const QUALITY_FOUR: bool = S::QUALITY_FOUR;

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

    fn distances(&self, data: impl InputBytes, at: usize, visit: impl FnMut(usize)) {
        if at < self.from {
            self.short.distances(data, at, visit);
        } else {
            self.long.distances(data, at, visit);
        }
    }

    fn find(
        &mut self,
        data: impl InputBytes,
        ring: &[usize; 4],
        at: usize,
        max_length: usize,
        max_backward: usize,
        dictionary: usize,
        out: &mut Found,
    ) {
        if at < self.from {
            self.short
                .find(data, ring, at, max_length, max_backward, dictionary, out);
        } else {
            self.index_to(data, self.from);
            self.long
                .find(data, ring, at, max_length, max_backward, dictionary, out);
            if S::PROBE_MISSES && self.short_copies && out.distance == 0 {
                self.short.probe_miss(data, at, max_backward, out);
            }
        }
    }
}

/// The commands of a meta-block.
pub(super) struct Commands<'a> {
    pub(super) list: &'a mut [[u32; 4]],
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

/// The literals in a row after which the parse stores and searches fewer positions.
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

/// Parses from `state.pos` into commands, up to the stream position `frontier` or the end of the meta-block at
/// `block_end`. `data` holds the stream from the position `base`. A copy reaches back at most `window` bytes. Copies that a
/// later position beats by enough are dropped for a literal, up to 4 in a row.
#[expect(clippy::too_many_arguments, reason = "the parts of one parse")]
pub(super) fn parse<S: Finder, L: Finder>(
    finder: &mut Switch<S, L>,
    data: impl InputBytes,
    base: usize,
    frontier: usize,
    block_end: usize,
    window: usize,
    state: &mut Parse,
    out: &mut Commands<'_>,
) -> Stop {
    let end = block_end.min(base + data.len());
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
                if range.end <= finder.from {
                    finder.short.store_range(data, range, end - base);
                } else {
                    finder.store_range(data, range, end - base);
                }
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
        let stop = if end - base <= finder.from {
            parse_with(&mut finder.short, data, base, frontier, end, window, state, out)
        } else if !(S::PROBE_MISSES && finder.short_copies)
            && finder.indexed >= finder.from
            && state.pos - base >= finder.from
        {
            parse_with(&mut finder.long, data, base, frontier, end, window, state, out)
        } else {
            parse_with(finder, data, base, frontier, end, window, state, out)
        };
        if !state.extending() {
            return stop;
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "the parts of one parse")]
fn parse_with<F: Finder>(
    finder: &mut F,
    data: impl InputBytes,
    base: usize,
    frontier: usize,
    end: usize,
    window: usize,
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
        let mut found = Found::none(0);
        let reach = (base + pos).min(window);
        finder.find(data, &state.ring, pos, max_length, reach, reach, &mut found);
        if found.score > MIN_SCORE {
            let mut delayed = 0;
            max_length -= 1;
            while !found.long() {
                let from = if F::QUALITY_FOUR {
                    (found.len - 1).min(max_length)
                } else {
                    0
                };
                let mut later = Found::none(from);
                let reach = (base + pos + 1).min(window);
                finder.find(data, &state.ring, pos + 1, max_length, reach, reach, &mut later);
                if later.long() || later.score >= found.score + 175 {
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
                    found.distance,
                ));
                finder.store(data, pos);
                pos += LONG_FROM;
                break Stop::Frontier;
            }
            random_from = pos + 2 * found.len + SPREE;
            let mut code = distance_code(found.distance, reach, &state.ring);
            // An older recent distance can encode the same copy with a short code.
            if F::QUALITY_FOUR && code >= SHORT_CODES && found.distance <= reach {
                for &distance in &state.ring[1..] {
                    if distance <= reach && data.matching(pos.wrapping_sub(distance), pos, found.len) == found.len {
                        found.distance = distance;
                        code = distance_code(distance, reach, &state.ring);
                        break;
                    }
                }
            }
            state.command(out, found.len, found.code_len, found.distance, reach, code);
            // A run copied from close by stores only its last positions, which keeps the hash useful.
            let range_end = pos + found.len;
            let mut range_start = pos + 2;
            if found.distance < found.len >> 2 {
                range_start = range_end.min(range_start.max(pos + found.len - (found.distance << 2)));
            }
            finder.store_range(data, range_start..range_end, end);
            pos += found.len;
        } else {
            state.insert += 1;
            pos += 1;
            // Long runs of literals store fewer positions and search fewer: such data rarely has copies.
            if pos > random_from {
                let (step, span) = if pos > random_from + 4 * SPREE { (4, 16) } else { (2, 8) };
                let margin = (finder.reach(pos) - 1).max(step);
                let jump = (pos + span).min(end - margin);
                while pos < jump {
                    finder.store(data, pos);
                    state.insert += step;
                    pos += step;
                }
            }
        }
    };
    state.pos = base + pos;
    state.random_from = base + random_from;
    stop
}
