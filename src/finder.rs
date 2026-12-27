//! A match finder for an encoder that compares the prices of matches. The positions whose next four bytes have one hash
//! are a binary search tree in the order of their data, with the newest position at the top. The walk of a new position
//! down its tree meets the longest match, and the nearest match of each length. Data is low when it sorts first. The
//! module knows no format.

use core::hint::select_unpredictable;
use core::mem::replace;

use crate::cache::prefetch;

/// Bytes that are equal to the bytes `distance` before them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Match {
    pub(crate) length: u32,
    pub(crate) distance: u32,
}

/// The most matches of a position. The longest one is always among them.
pub(crate) const MATCHES: usize = 16;
/// The positions that go in the trees at once. A word has a bit for each.
const BATCH: usize = 64;
/// The last positions of a long match that go in the trees. The others cost more time than they save bytes.
const EDGE: u32 = 8;
/// The fewest positions that a match covers before the finder leaves positions out.
const COVER: u32 = 24;
/// The walks that take turns when the trees are larger than the caches. A walk waits for memory at each step.
const LANES: usize = 8;
/// The most positions of trees in which one walk at a time is the fastest.
const CACHED: usize = 1 << 19;
/// The multiplier of a hash. The top bits of the product are the hash.
pub(crate) const HASH: u64 = 0x9e37_79b1_85eb_ca87;

/// The size of the trees of a frame, and the limits of a walk.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Trees {
    /// The last positions that keep their links: a power of two. A walk ends at an older position.
    pub(crate) positions: usize,
    /// The most steps of a walk.
    pub(crate) depth: u32,
    /// The length of a match that ends a walk.
    pub(crate) nice: u32,
    /// One of so many positions goes in the trees.
    pub(crate) stride: usize,
}

impl Trees {
    /// The words of the last position of each hash of three bytes. A far match of three bytes saves nothing.
    const fn short(self) -> usize {
        if self.positions < 1 << 14 {
            self.positions
        } else {
            1 << 14
        }
    }

    /// The words of the top of each tree.
    const fn roots(self) -> usize {
        match self.positions {
            0..0x1_0000 => 2 * self.positions,
            0x1_0000..0x8_0000 => 1 << 17,
            0x8_0000..0x100_0000 => self.positions / 4,
            _ => 1 << 22,
        }
    }

    /// The words that hold the trees of a frame.
    pub(crate) const fn words(self) -> usize {
        2 + self.short() + self.roots() + 2 * self.positions
    }

    /// Empties the trees for a new frame. A walk writes the links of a position before another one reads them.
    pub(crate) fn clear(self, words: &mut [u32]) {
        words[..2].fill(1);
        words[2..][..self.short() + self.roots()].fill(0);
    }

    /// Moves the start of the data `by` bytes on. The positions keep their numbers until the numbers are large.
    #[expect(clippy::cast_possible_truncation, reason = "the trees have at most 2^26 positions")]
    pub(crate) fn advance(self, words: &mut [u32], by: u32) {
        words[0] += by;
        // A multiple of the positions keeps the place of each link.
        let cycle = self.positions as u32;
        let past = (words[0] - 1) / cycle * cycle;
        if past >= 8 * cycle {
            for number in &mut words[..self.words()] {
                *number = number.saturating_sub(past);
            }
        }
    }

    /// Forgets each position, as [`clear`](Self::clear) does, but reads and writes only two words.
    pub(crate) fn forget(words: &mut [u32]) {
        words[0] = words[1];
    }

    /// Finds the matches of the data at `at` with the first positions of the data, whose trees are in `words` and do not
    /// change. Each is longer than the one before it. A match of `nice` bytes or more can be longer than its length tells.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(crate) fn look<'f>(
        self,
        words: &[u32],
        data: &[u8],
        at: usize,
        found: &'f mut [Match; MATCHES],
    ) -> &'f [Match] {
        let (roots, links) = words[2 + self.short()..self.words()].split_at(self.roots());
        let (at, mask) = (at as u32, links.len().wrapping_sub(1) as u32);
        let limit = self.nice.min((data.len() as u32).saturating_sub(at + 8));
        let mut old = load(data, at).map_or(0, |word| roots[slot::<4>(word, roots)]);
        let (mut low_len, mut high_len, mut longest, mut count) = (0, 0, 3, 0);
        for _ in 0..self.depth {
            // The first position has the number 1.
            let Some(first) = old.checked_sub(1) else {
                break;
            };
            let (length, lower) = compare(data, [first, at], low_len.min(high_len), limit);
            if length > longest {
                let distance = at - first;
                found[count.min(MATCHES - 1)] = Match { length, distance };
                (longest, count) = (length, count + 1);
            }
            if length >= limit {
                break;
            }
            *(if lower { &mut low_len } else { &mut high_len }) = length;
            old = links[(old.wrapping_mul(2) & mask | u32::from(lower)) as usize];
        }
        &found[..count.min(MATCHES)]
    }

    /// The finder of the next data.
    pub(crate) fn finder(self, words: &mut [u32]) -> Finder<'_> {
        let (place, tables) = words[..self.words()].split_at_mut(2);
        let (short, tables) = tables.split_at_mut(self.short());
        let (roots, links) = tables.split_at_mut(self.roots());
        Finder {
            trees: self,
            start: place[1],
            place,
            short,
            roots,
            links,
            found: [[Match::default(); MATCHES]; BATCH],
            counts: [0; BATCH],
        }
    }
}

/// The trees of a frame, in lent words. Each position has a number, which grows by one from position to position, and no
/// number is 0.
pub(crate) struct Finder<'s> {
    pub(crate) trees: Trees,
    /// The number of the start of the data, and of the first position that is not in the trees.
    place: &'s mut [u32],
    short: &'s mut [u32],
    roots: &'s mut [u32],
    /// For each position in reach, the next position down the tree with lower data, and the next one with higher data.
    links: &'s mut [u32],
    /// The matches of the last batch, and the number of its first position.
    found: [[Match; MATCHES]; BATCH],
    counts: [u32; BATCH],
    start: u32,
}

/// The walk of a new position down its tree. The position becomes the top, and splits the tree in the positions with lower
/// data and the positions with higher data.
#[derive(Clone, Copy)]
struct Walk {
    /// The new position. A walk at its end has the number 0.
    number: u32,
    /// The next position to compare.
    old: u32,
    /// The links that wait for the next position with lower data, and for the next one with higher data.
    low: u32,
    high: u32,
    /// The bytes that the new position shares with the last position of each side, and with all positions below.
    low_len: u32,
    high_len: u32,
    longest: u32,
    count: u32,
    /// The length that ends the walk, and its last steps.
    limit: u32,
    left: u32,
}

impl Finder<'_> {
    /// The matches of the data at `at`, each longer and farther than the one before it. A match of `nice` bytes or more can
    /// be longer than its length tells. The caller asks for positions in order, and can skip some.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(crate) fn matches(&mut self, data: &[u8], at: usize) -> &[Match] {
        let number = self.place[0].wrapping_add(at as u32);
        if number >= self.place[1] {
            self.start = self.place[1].max(number.saturating_sub(EDGE)).max(self.place[0]);
            if self.trees.positions > CACHED {
                self.fill::<LANES>(data);
            } else {
                self.fill::<1>(data);
            }
        }
        let slot = number.wrapping_sub(self.start) as usize;
        // A long match can skip positions past the batch.
        if slot >= BATCH {
            return &[];
        }
        &self.found[slot][..(self.counts[slot] as usize).min(MATCHES)]
    }

    /// Puts the positions from `start` on in the trees, at most [`BATCH`], and finds their matches.
    #[inline(never)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    fn fill<const LANES: usize>(&mut self, data: &[u8]) {
        let Trees {
            depth, nice, stride, ..
        } = self.trees;
        let (base, start) = (self.place[0], self.start);
        let (short, roots, links) = (&mut *self.short, &mut *self.roots, &mut *self.links);
        let found = &mut self.found;
        self.counts = [0; BATCH];
        // Each comparison loads eight bytes, so no walk starts in the last eight.
        let room = data.len().saturating_sub(8) as u32;
        let end = base.wrapping_add(room).min(start.wrapping_add(BATCH as u32));
        let mut next = start;
        let mask = links.len().wrapping_sub(1) as u32;
        // A newer position has, or gets, the links of each position before it.
        let floor = base.max(end.saturating_sub(mask / 2));
        let mut walks = [Walk::END; LANES];
        // The positions of the batch whose walks are not at their end.
        let mut busy = 0u64;
        while busy != 0 || next < end {
            // Idle walks wait while the next position needs the tree of another walk.
            let mut wait = false;
            for walk in &mut walks {
                if walk.number == 0 {
                    if wait || next >= end {
                        continue;
                    }
                    let at = next.wrapping_sub(base);
                    let word = load(data, at).unwrap_or_default();
                    if LANES > 1 {
                        // The top of a later tree is not in the caches either.
                        let later = load(data, at.wrapping_add(LANES as u32)).unwrap_or_default();
                        prefetch(&roots[slot::<4>(later, roots)]);
                    }
                    let root = &mut roots[slot::<4>(word, roots)];
                    // The top of a tree has no links until its walk ends.
                    if LANES > 1 && *root >= start && busy.wrapping_shr(root.wrapping_sub(start)) & 1 == 1 {
                        wait = true;
                        continue;
                    }
                    let bit = next.wrapping_sub(start);
                    let old = replace(root, next);
                    let near = replace(&mut short[slot::<3>(word, short)], next);
                    let own = next.wrapping_mul(2) & mask;
                    *walk = Walk {
                        number: next,
                        old,
                        low: own,
                        high: own | 1,
                        longest: 3,
                        limit: nice.min(room.wrapping_sub(at)),
                        left: depth,
                        ..Walk::END
                    };
                    // The tree has each longer match.
                    if near >= base
                        && let Some(old) = load(data, near.wrapping_sub(base))
                        && (word ^ old).trailing_zeros() / 8 == 3
                    {
                        let distance = next.wrapping_sub(near);
                        found[bit as usize % BATCH][0] = Match { length: 3, distance };
                        walk.count = 1;
                    }
                    busy |= 1u64.wrapping_shl(bit);
                    next = next.wrapping_add(stride as u32);
                    if LANES > 1 {
                        fetch(links, mask, data, old, old.wrapping_sub(base));
                        continue;
                    }
                }
                let Walk {
                    number,
                    old,
                    low,
                    high,
                    low_len,
                    high_len,
                    longest,
                    count,
                    limit,
                    left,
                } = *walk;
                let slot = number.wrapping_sub(start) as usize % BATCH;
                let mut rest = [0; 2];
                if old >= base && left > 0 {
                    let node = old.wrapping_mul(2) & mask;
                    let at = [old, number].map(|number| number.wrapping_sub(base));
                    let (length, lower) = compare(data, at, low_len.min(high_len), limit);
                    let distance = number.wrapping_sub(old);
                    let longer = length > longest;
                    // The longest match takes the last place of a full list.
                    let last = &mut found[slot][(count as usize).min(MATCHES - 1)];
                    *last = select_unpredictable(longer, Match { length, distance }, *last);
                    walk.count = count.wrapping_add(u32::from(longer));
                    // A match longer than its distance repeats itself, as a run of one byte does. The next positions find
                    // nothing better, so only the last ones that it covers go in the trees.
                    let cover = length.saturating_sub(distance);
                    if cover >= COVER {
                        next = next.max(number.wrapping_add(cover).wrapping_sub(EDGE));
                    }
                    if length < limit && old < floor {
                        // The old position stays in the tree, with nothing below it.
                        rest = if lower { [old, 0] } else { [0, old] };
                    } else if length < limit {
                        walk.longest = longest.max(length);
                        walk.left = left.wrapping_sub(1);
                        if LANES > 1 {
                            links[select_unpredictable(lower, low, high) as usize] = old;
                            walk.low = select_unpredictable(lower, node | 1, low);
                            walk.high = select_unpredictable(lower, high, node);
                            walk.low_len = select_unpredictable(lower, length, low_len);
                            walk.high_len = select_unpredictable(lower, high_len, length);
                            walk.old = links[(node | u32::from(lower)) as usize];
                            let known = walk.low_len.min(walk.high_len);
                            fetch(
                                links,
                                mask,
                                data,
                                walk.old,
                                walk.old.wrapping_sub(base).wrapping_add(known),
                            );
                        } else if lower {
                            // A branch lets the CPU start the next step of the only walk before this one ends.
                            links[low as usize] = old;
                            (walk.low, walk.low_len) = (node | 1, length);
                            walk.old = links[node as usize | 1];
                        } else {
                            links[high as usize] = old;
                            (walk.high, walk.high_len) = (node, length);
                            walk.old = links[node as usize];
                        }
                        continue;
                    } else if limit == nice && old >= floor {
                        // The new position takes the place of an equal one. At the end of the data, the order of the two is
                        // not known, so the tree loses the positions below.
                        rest = [links[node as usize], links[node as usize | 1]];
                    }
                }
                [links[low as usize], links[high as usize]] = rest;
                self.counts[slot] = walk.count;
                busy &= !1u64.wrapping_shl(number.wrapping_sub(start));
                walk.number = 0;
            }
        }
        self.place[1] = next;
    }
}

impl Walk {
    const END: Self = Self {
        number: 0,
        old: 0,
        low: 0,
        high: 0,
        low_len: 0,
        high_len: 0,
        longest: 0,
        count: 0,
        limit: 0,
        left: 0,
    };
}

/// The slot in `table` of the first `BYTES` bytes of `word`.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the shift leaves the bits of a slot")]
fn slot<const BYTES: u32>(word: u64, table: &[u32]) -> usize {
    let hash = word.wrapping_shl(64 - 8 * BYTES).wrapping_mul(HASH);
    hash.wrapping_shr(table.len().leading_zeros().wrapping_add(65 - usize::BITS)) as usize
}

#[inline(always)]
fn load(data: &[u8], at: u32) -> Option<u64> {
    let at = at as usize;
    let bytes = data.get(at..at.wrapping_add(8))?.first_chunk()?;
    Some(u64::from_le_bytes(*bytes))
}

/// Starts the loads of the next step of a walk: the links of `old`, and the data at `at`.
#[inline(always)]
fn fetch(links: &[u32], mask: u32, data: &[u8], old: u32, at: u32) {
    prefetch(&links[(old.wrapping_mul(2) & mask) as usize]);
    if let Some(byte) = data.get(at as usize) {
        prefetch(byte);
    }
}

/// The equal bytes of two positions, of which `length` are known, and if the first one has lower data. The count can be
/// up to seven bytes past `limit`.
#[inline(always)]
fn compare(data: &[u8], [old, new]: [u32; 2], mut length: u32, limit: u32) -> (u32, bool) {
    while let (Some(a), Some(b)) = (
        load(data, old.wrapping_add(length)),
        load(data, new.wrapping_add(length)),
    ) {
        if a != b {
            let equal = (a ^ b).trailing_zeros() / 8;
            return (length.wrapping_add(equal), a.swap_bytes() < b.swap_bytes());
        }
        length = length.wrapping_add(8);
        if length >= limit {
            break;
        }
    }
    (length, false)
}
