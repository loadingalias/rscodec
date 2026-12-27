//! A match finder for an encoder that compares the prices of matches. The positions whose next four bytes have one hash
//! are a binary search tree in the order of their data, with the newest position at the top. The walk of a new position
//! down its tree meets the longest match, and the nearest match of each length. Data is low when it sorts first. The
//! module knows no format.

use core::hint::{cold_path, select_unpredictable};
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

    /// Finds the matches of the data at `at` with the first positions of the data, whose trees are in `words` and do not
    /// change. They are as [`Finder::matches`] states.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(crate) fn look<'f>(
        self,
        words: &[u32],
        data: &[u8],
        at: usize,
        found: &'f mut [Match; MATCHES],
    ) -> &'f [Match] {
        let (roots, links) = words[2 + self.short()..self.words()].split_at(self.roots());
        let mask = links.len().wrapping_sub(1) as u32;
        let limit = self.nice.min((data.len() - at) as u32);
        let mut old = load(data, at).map_or(0, |word| roots[slot::<4>(word, roots)]);
        let (mut low_len, mut high_len, mut longest, mut count) = (0, 0, 3, 0);
        for _ in 0..self.depth {
            // The first position has the number 1.
            let Some(first) = old.checked_sub(1) else {
                break;
            };
            let (length, lower) = compare(data, [first as usize, at], low_len.min(high_len), limit);
            if length > longest {
                let distance = at as u32 - first;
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
            place,
            short,
            roots,
            links,
            found: [[Match::default(); MATCHES]; BATCH],
            counts: [0; BATCH],
            start: 0,
            end: 0,
        }
    }
}

/// The trees of a frame, in lent words. Each position has a number, which grows by one from position to position, and no
/// number is 0.
pub(crate) struct Finder<'s> {
    trees: Trees,
    /// The number of the start of the data, and of the first position that is not in the trees.
    place: &'s mut [u32],
    short: &'s mut [u32],
    roots: &'s mut [u32],
    /// For each position in reach, the next position down the tree with lower data, and the next one with higher data.
    links: &'s mut [u32],
    /// The matches of the last batch, its first position, and the first position after it.
    found: [[Match; MATCHES]; BATCH],
    counts: [u32; BATCH],
    start: usize,
    end: usize,
}

impl Finder<'_> {
    /// The matches of the data at `at`, each longer and farther than the one before it. A match of `nice` bytes or more can
    /// be longer than its length tells. The caller asks for positions in order, and can skip some.
    #[inline(always)]
    pub(crate) fn matches(&mut self, data: &[u8], at: usize) -> &[Match] {
        if at >= self.end {
            self.fill(data, at);
        }
        // A long match can skip positions past the batch.
        let slot = at.wrapping_sub(self.start);
        if slot >= BATCH {
            return &[];
        }
        &self.found[slot][..(self.counts[slot] as usize).min(MATCHES)]
    }

    /// Puts the positions from `at` on in the trees, at most [`BATCH`], and finds their matches.
    #[inline(never)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    fn fill(&mut self, data: &[u8], at: usize) {
        let (base, next) = (self.place[0], self.place[1]);
        let start = next.max((base + at as u32).saturating_sub(EDGE)).max(base);
        // A walk starts with a load of eight bytes.
        let end = (base + data.len().saturating_sub(7) as u32).min(start + BATCH as u32);
        self.counts = [0; BATCH];
        assert!(
            [&*self.short, self.roots, self.links]
                .iter()
                .all(|table| table.len().is_power_of_two())
        );
        let batch = Batch {
            trees: self.trees,
            data,
            base,
            start,
            end,
            floor: base.max(end.saturating_sub(self.trees.positions as u32 - 1)),
            short: self.short,
            roots: self.roots,
            links: self.links,
            found: &mut self.found,
            counts: &mut self.counts,
        };
        let next = if self.trees.positions > CACHED {
            batch.turns()
        } else {
            batch.descend()
        };
        self.place[1] = next;
        (self.start, self.end) = ((start - base) as usize, (next - base) as usize);
    }
}

/// Positions that go in the trees together.
struct Batch<'b> {
    trees: Trees,
    data: &'b [u8],
    /// The number of the start of the data, of the first position, and of the first one after the last.
    base: u32,
    start: u32,
    end: u32,
    /// The first position whose links no newer position takes.
    floor: u32,
    short: &'b mut [u32],
    roots: &'b mut [u32],
    links: &'b mut [u32],
    found: &'b mut [[Match; MATCHES]; BATCH],
    counts: &'b mut [u32; BATCH],
}

/// The walk of a new position down its tree. The position becomes the top, and splits the tree in the positions with lower
/// data and the positions with higher data.
#[derive(Clone, Copy, Default)]
struct Walk {
    /// The new position. A walk at its end has the number 0.
    number: u32,
    /// The next position to compare.
    old: u32,
    /// The links that wait for the next position with lower data, and for the next one with higher data.
    low: usize,
    high: usize,
    /// The bytes that the new position shares with the last position of each side, and with all positions below.
    low_len: u32,
    high_len: u32,
    longest: u32,
    count: u32,
    /// The length that ends the walk, and its last steps.
    limit: u32,
    left: u32,
}

#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
impl Batch<'_> {
    /// One walk after the other. Gives the first position after the batch.
    #[inline(always)]
    fn descend(mut self) -> u32 {
        let mut next = self.start;
        while next < self.end {
            let mut walk = self.walk(next);
            next = next.wrapping_add(self.trees.stride as u32);
            let rest = loop {
                // A branch lets the CPU start the next step of the only walk before this one ends.
                if let Some(rest) = self.step::<true>(&mut walk) {
                    break rest;
                }
            };
            next = next.max(self.finish(&walk, rest));
        }
        next
    }

    /// Walks that take turns, and each loads its next step ahead. Gives the first position after the batch.
    #[inline(always)]
    fn turns(mut self) -> u32 {
        let mut next = self.start;
        let mut walks = [Walk::default(); LANES];
        // The positions of the batch whose walks are not at their end.
        let mut busy = 0u64;
        while busy != 0 || next < self.end {
            // Idle walks wait while the next position needs the tree of another walk.
            let mut wait = false;
            for walk in &mut walks {
                if walk.number == 0 {
                    if wait || next >= self.end {
                        continue;
                    }
                    // The top of a later tree is not in the caches either.
                    prefetch(&self.roots[self.root(next.wrapping_add(LANES as u32))]);
                    // The top of a tree has no links until its walk ends.
                    let top = self.roots[self.root(next)];
                    if top >= self.start && busy.wrapping_shr(top.wrapping_sub(self.start)) & 1 == 1 {
                        wait = true;
                        continue;
                    }
                    *walk = self.walk(next);
                    busy |= 1u64.wrapping_shl(next.wrapping_sub(self.start));
                    next = next.wrapping_add(self.trees.stride as u32);
                } else if let Some(rest) = self.step::<false>(walk) {
                    busy &= !1u64.wrapping_shl(walk.number.wrapping_sub(self.start));
                    next = next.max(self.finish(walk, rest));
                    walk.number = 0;
                    continue;
                }
                prefetch(&self.links[self.node(walk.old)]);
                // The CPU cannot predict the end of a walk, so the last step also loads some byte.
                let next = self.at(walk.old).wrapping_add(walk.low_len.min(walk.high_len) as usize);
                prefetch(&self.data[next.min(self.data.len() - 1)]);
            }
        }
        next
    }

    /// The place in the data of a position.
    #[inline(always)]
    fn at(&self, number: u32) -> usize {
        number.wrapping_sub(self.base) as usize
    }

    /// The first link of a position.
    #[inline(always)]
    fn node(&self, number: u32) -> usize {
        (number as usize).wrapping_mul(2) & self.links.len().wrapping_sub(1)
    }

    /// The slot of the top of the tree of a position.
    #[inline(always)]
    fn root(&self, number: u32) -> usize {
        slot::<4>(load(self.data, self.at(number)).unwrap_or_default(), self.roots)
    }

    /// Makes `number` the top of its tree. Its walk goes down from the old top.
    #[inline(always)]
    fn walk(&mut self, number: u32) -> Walk {
        let word = load(self.data, self.at(number)).unwrap_or_default();
        let root = self.root(number);
        let near = replace(&mut self.short[slot::<3>(word, self.short)], number);
        // The tree has each longer match. The check has no branch, because the CPU cannot predict it.
        let same = load(self.data, self.at(near)).unwrap_or(!word) ^ word;
        self.found[self.slot(number)][0] = Match {
            length: 3,
            distance: number.wrapping_sub(near),
        };
        let own = self.node(number);
        Walk {
            number,
            old: replace(&mut self.roots[root], number),
            low: own,
            high: own | 1,
            low_len: 0,
            high_len: 0,
            longest: 3,
            count: u32::from((same.trailing_zeros() / 8 == 3) & (near >= self.base)),
            limit: self.trees.nice.min((self.data.len() - self.at(number)) as u32),
            left: self.trees.depth,
        }
    }

    /// The place in the batch of a position.
    #[inline(always)]
    fn slot(&self, number: u32) -> usize {
        number.wrapping_sub(self.start) as usize % BATCH
    }

    /// Goes past the next position of `walk`. At the end of the walk, gives the last links.
    #[inline(always)]
    fn step<const BRANCH: bool>(&mut self, walk: &mut Walk) -> Option<[u32; 2]> {
        let Walk {
            old,
            low,
            high,
            low_len,
            high_len,
            ..
        } = *walk;
        if old < self.floor || walk.left == 0 {
            cold_path();
            if old < self.base || walk.left == 0 {
                return Some([0; 2]);
            }
            let (length, lower) = self.compare(walk);
            return Some(match lower {
                _ if length >= walk.limit => [0; 2],
                // The old position stays in the tree, with nothing below it.
                true => [old, 0],
                false => [0, old],
            });
        }
        let mask = self.links.len().wrapping_sub(1);
        let node = self.node(old);
        let (length, lower) = self.compare(walk);
        if length >= walk.limit {
            // The new position takes the place of an equal one. At the end of the data, the order of the two is not known, so
            // the tree loses the positions below.
            return Some(if length >= self.trees.nice {
                [self.links[node & mask], self.links[(node | 1) & mask]]
            } else {
                [0; 2]
            });
        }
        walk.left = walk.left.wrapping_sub(1);
        if BRANCH {
            if lower {
                self.links[low & mask] = old;
                (walk.low, walk.low_len) = (node | 1, length);
                walk.old = self.links[(node | 1) & mask];
            } else {
                self.links[high & mask] = old;
                (walk.high, walk.high_len) = (node, length);
                walk.old = self.links[node & mask];
            }
        } else {
            self.links[select_unpredictable(lower, low, high) & mask] = old;
            walk.low = select_unpredictable(lower, node | 1, low);
            walk.high = select_unpredictable(lower, high, node);
            walk.low_len = select_unpredictable(lower, length, low_len);
            walk.high_len = select_unpredictable(lower, high_len, length);
            walk.old = self.links[(node | usize::from(lower)) & mask];
        }
        None
    }

    /// Compares the next position of `walk`, and takes it when it is the longest match. Gives the equal bytes, and if the next
    /// position has lower data.
    #[inline(always)]
    fn compare(&mut self, walk: &mut Walk) -> (u32, bool) {
        let at = [walk.old, walk.number].map(|number| self.at(number));
        let (length, lower) = compare(self.data, at, walk.low_len.min(walk.high_len), walk.limit);
        let longer = length > walk.longest;
        let distance = walk.number.wrapping_sub(walk.old);
        // The place after the list takes each match, and the count takes only a longer one. A branch would cost more, because
        // the CPU cannot predict it.
        let list = &mut self.found[self.slot(walk.number)];
        list[walk.count as usize % MATCHES] = Match { length, distance };
        walk.count = walk.count.wrapping_add(u32::from(longer));
        walk.longest = select_unpredictable(longer, length, walk.longest);
        if walk.count as usize == MATCHES {
            // The longest match takes the last place of a full list.
            cold_path();
            list[MATCHES - 2] = list[MATCHES - 1];
            walk.count -= 1;
        }
        (length, lower)
    }

    /// Ends `walk` with its last links. Gives the next position that needs a walk.
    #[inline(always)]
    fn finish(&mut self, walk: &Walk, rest: [u32; 2]) -> u32 {
        let mask = self.links.len().wrapping_sub(1);
        [self.links[walk.low & mask], self.links[walk.high & mask]] = rest;
        let slot = self.slot(walk.number);
        self.counts[slot] = walk.count;
        if walk.longest < COVER {
            return 0;
        }
        // A match longer than its distance repeats itself, as a run of one byte does. The next positions find nothing better,
        // so only the last ones that it covers go in the trees.
        let list = &self.found[slot][..(walk.count as usize).min(MATCHES)];
        let covers = list.iter().map(|one| one.length.saturating_sub(one.distance));
        let cover = covers.fold(0, u32::max);
        if cover < COVER { 0 } else { walk.number + cover - EDGE }
    }
}

/// The slot in `table` of the first `BYTES` bytes of `word`.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the shift leaves the bits of a slot")]
fn slot<const BYTES: u32>(word: u64, table: &[u32]) -> usize {
    let hash = word.wrapping_shl(64 - 8 * BYTES).wrapping_mul(HASH);
    let slot = hash.wrapping_shr(table.len().leading_zeros().wrapping_add(65 - usize::BITS)) as usize;
    // The hash has no more bits. This only shows it to the compiler.
    slot & table.len().wrapping_sub(1)
}

#[inline(always)]
fn load(data: &[u8], at: usize) -> Option<u64> {
    // One comparison covers the start and the end of the word.
    let last = data.len().checked_sub(8)?;
    if at > last {
        return None;
    }
    data[at..].first_chunk().map(|bytes| u64::from_le_bytes(*bytes))
}

/// The equal bytes of two positions, of which `length` are known, and if the first one has lower data. The count can be
/// up to seven bytes past `limit`.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn compare(data: &[u8], [old, new]: [usize; 2], length: u32, limit: u32) -> (u32, bool) {
    let mut length = length as usize;
    while let (Some(a), Some(b)) = (
        load(data, old.wrapping_add(length)),
        load(data, new.wrapping_add(length)),
    ) {
        if a != b {
            let equal = (a ^ b).trailing_zeros() / 8;
            return ((length as u32).wrapping_add(equal), a.swap_bytes() < b.swap_bytes());
        }
        length = length.wrapping_add(8);
        if length >= limit as usize {
            return (length as u32, false);
        }
    }
    // The last bytes of the data.
    cold_path();
    let (old, new) = (&data[old + length..], &data[new + length..]);
    let equal = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    (
        (length + equal) as u32,
        new.get(equal).is_some_and(|new| old[equal] < *new),
    )
}
