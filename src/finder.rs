//! A match finder for an encoder that compares the prices of matches. The positions whose next four bytes have one hash
//! are a binary search tree in the order of their data, with the newest position at the top. The walk of a new position
//! down its tree meets the longest match, and the nearest match of each length. Data is low when it sorts first. The
//! module knows no format.

use core::hint::{cold_path, select_unpredictable};
use core::mem::replace;

use crate::cache::prefetch;
use crate::load;

/// Bytes that are equal to the bytes `distance` before them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Match {
    pub(crate) length: u32,
    pub(crate) distance: u32,
}

/// The most matches of a position. The longest one is always among them.
const MATCHES: usize = 16;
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
/// The mean of the longest matches of a batch, with at most [`FAR`] bytes of each, from which one walk at a time is the fastest
/// in each tree: the data repeats itself, so its trees are in the caches.
const LONG: u32 = 20;
const FAR: u32 = 64;
/// The most bytes of an own match inside of which each position also takes a walk in the trees of a dictionary.
const INSIDE: u32 = 8;
/// The words that a step compares without a branch between them. One word often leaves the length open, and then an x86-64 CPU
/// loses more time with a wrong guess than with a second word.
const WORDS: usize = if cfg!(target_arch = "x86_64") { 2 } else { 1 };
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
    /// The words of the last position of each hash of three bytes. A far match of three bytes saves nothing. In a long
    /// window, most of these matches make the codes of the others longer than they save.
    const fn short(self) -> usize {
        match self.positions {
            0..0x4000 => self.positions,
            0x4000..0x10_0000 => 1 << 14,
            _ => 1 << 10,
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

    /// The finder of the next data. When the data starts with a dictionary, `known` has the count of the positions of its
    /// trees, and their words.
    pub(crate) fn finder<'s>(self, words: &'s mut [u32], known: Option<(usize, &'s [u32])>) -> Finder<'s> {
        let (place, tables) = words[..self.words()].split_at_mut(2);
        let (short, tables) = tables.split_at_mut(self.short());
        let (roots, links) = tables.split_at_mut(self.roots());
        Finder {
            trees: self,
            place,
            short,
            roots,
            links,
            known: known.map(|(positions, words)| {
                let trees = Self { positions, ..self };
                words[2 + trees.short()..trees.words()].split_at(trees.roots())
            }),
            found: [[Match::default(); MATCHES]; BATCH],
            counts: [0; BATCH],
            start: 0,
            end: 0,
            reach: 0,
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
    /// The roots and the links of a dictionary.
    known: Option<(&'s [u32], &'s [u32])>,
    /// The matches of the last batch, its first position, and the first position after it.
    found: [[Match; MATCHES]; BATCH],
    counts: [u32; BATCH],
    start: usize,
    end: usize,
    /// The bytes that its longest matches have together.
    reach: u32,
}

impl Finder<'_> {
    /// The matches of the data at `at`, each longer and farther than the one before it. The first one can have no bytes. A
    /// match of `nice` bytes or more can be longer than its length tells. The caller asks for positions in order, and can skip
    /// some.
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
        let turns = self.trees.positions > CACHED && self.reach < LONG * BATCH as u32;
        self.counts = [0; BATCH];
        let next;
        (next, self.reach) = self.run::<false>(data, base, start, turns);
        if self.known.is_some() {
            // The first position of a dictionary has the number 1.
            self.run::<true>(data, 1, start - base + 1, true);
        }
        self.place[1] = next;
        (self.start, self.end) = ((start - base) as usize, (next - base) as usize);
    }

    /// Walks from the positions from `start` on, in turns or one after the other. The data starts at `base`. Gives the first
    /// position after the batch, and the bytes that its longest matches have together.
    #[inline(never)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    fn run<const KNOWN: bool>(&mut self, data: &[u8], base: u32, start: u32, turns: bool) -> (u32, u32) {
        // A walk starts with a load of eight bytes.
        let end = (base + data.len().saturating_sub(7) as u32).min(start + BATCH as u32);
        let floor = end.saturating_sub(self.trees.positions as u32 - 1).clamp(base, start);
        let mut batch = Batch::<KNOWN> {
            trees: self.trees,
            data,
            base,
            start,
            end,
            floor: if KNOWN { base } else { floor },
            short: self.short,
            roots: self.roots,
            links: self.links,
            known: self.known.unwrap_or_default(),
            found: self.found.as_flattened_mut(),
            counts: &mut self.counts,
            reach: 0,
            before: 0,
        };
        // Each unchecked access relies on this.
        let (roots, links) = batch.tables();
        assert!(roots.len().is_power_of_two() && links.len().is_power_of_two() && links.len() > 1);
        assert!(self.trees.nice >= 8);
        let next = if turns { batch.turns() } else { batch.descend() };
        (next, batch.reach)
    }
}

/// Positions that take their walks together, in the own trees, or with `KNOWN` in those of the dictionary.
struct Batch<'b, const KNOWN: bool> {
    trees: Trees,
    data: &'b [u8],
    /// The number of the start of the data, of the first position, and of the first one after the last.
    base: u32,
    start: u32,
    end: u32,
    /// The first position whose links no newer position takes. It is not before `base` or after `start`.
    floor: u32,
    short: &'b mut [u32],
    roots: &'b mut [u32],
    links: &'b mut [u32],
    known: (&'b [u32], &'b [u32]),
    found: &'b mut [Match],
    counts: &'b mut [u32; BATCH],
    reach: u32,
    /// For a dictionary, the longest own match of the position before.
    before: u32,
}

/// The walk of a new position down its tree. The position becomes the top, and splits the tree in the positions with lower
/// data and the positions with higher data. A walk is in one cache line.
#[derive(Clone, Copy, Default)]
#[repr(align(64))]
struct Walk {
    /// The new position, and the next position to compare.
    number: u32,
    old: u32,
    /// The bytes that the two share at least.
    len: u32,
    /// The length that ends the walk, and its last steps.
    limit: u32,
    left: u32,
    longest: u32,
    /// The place of the next match in the lists of the batch.
    place: u32,
    /// The links that wait for the next position with higher data, and for the next one with lower data.
    links: [u32; 2],
    /// What the links get at the end of the walk.
    rest: [u32; 2],
    /// The bytes that the new position shares with the last position of each side.
    lens: [u32; 2],
}

#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
#[expect(
    unsafe_code,
    reason = "`Finder::run` proves the places of a batch once, and each walk loads there many times"
)]
impl<const KNOWN: bool> Batch<'_, KNOWN> {
    /// The roots and the links of the trees.
    #[inline(always)]
    fn tables(&self) -> (&[u32], &[u32]) {
        if KNOWN { self.known } else { (self.roots, self.links) }
    }

    /// One walk after the other. Gives the first position after the batch.
    #[inline(always)]
    fn descend(&mut self) -> u32 {
        let mut next = self.start;
        while next < self.end {
            let mut walk = self.open(next, self.word(next));
            if self.goes(&walk) {
                // A branch lets the CPU start the next step of the only walk before this one ends.
                while self.step::<true>(&mut walk) {}
            }
            next = next.wrapping_add(self.trees.stride as u32).max(self.finish(&mut walk));
        }
        next
    }

    /// Walks that take turns, and each loads its next step ahead. Gives the first position after the batch.
    #[inline(always)]
    fn turns(&mut self) -> u32 {
        let mut walks = [Walk::default(); LANES];
        // The next position, and the positions whose walks are not at their end.
        let (mut next, mut busy) = (self.start, 0u64);
        while next < self.end || busy > 0 {
            let mut waits = false;
            for walk in &mut walks {
                // A lane with no step left is free.
                if walk.left > 0 {
                    if self.step::<false>(walk) {
                        self.ahead(walk);
                        continue;
                    }
                    busy &= !1u64.wrapping_shl(walk.number.wrapping_sub(self.start));
                    next = next.max(self.finish(walk));
                    walk.left = 0;
                }
                waits = waits || !self.start(walk, &mut next, &mut busy);
            }
        }
        next
    }

    /// Gives a free lane the next walk with a step, and tells whether there is one. There is none while the next position
    /// needs the tree of another walk.
    #[inline(always)]
    fn start(&mut self, walk: &mut Walk, next: &mut u32, busy: &mut u64) -> bool {
        while *next < self.end {
            let (roots, number) = (self.tables().0, *next);
            let word = self.word(number);
            let top = roots[slot::<4>(word, roots)].wrapping_sub(self.start);
            if top < BATCH as u32 && busy.wrapping_shr(top) & 1 == 1 {
                return false;
            }
            // The top of a later tree is not in the caches either.
            let later = self.word(number.saturating_add(LANES as u32).min(self.end - 1));
            prefetch(&roots[slot::<4>(later, roots)]);
            *next = number.wrapping_add(self.trees.stride as u32);
            let mut new = self.open(number, word);
            if self.goes(&new) {
                *busy |= 1u64.wrapping_shl(number.wrapping_sub(self.start));
                self.ahead(&new);
                *walk = new;
                return true;
            }
            self.finish(&mut new);
        }
        false
    }

    /// Starts the loads of the next step of a walk.
    #[inline(always)]
    fn ahead(&self, walk: &Walk) {
        prefetch(self.link(self.node(walk.old)));
        // SAFETY: the new position has more than `len` bytes, and so does the old one, which is before it.
        prefetch(unsafe { &*self.place(walk.old).wrapping_add(walk.len as usize) });
    }

    /// The place in the data of a position.
    #[inline(always)]
    fn place(&self, number: u32) -> *const u8 {
        debug_assert!(number.wrapping_sub(self.base) as usize <= self.data.len());
        // The first difference is the same for each position of a batch.
        self.data
            .as_ptr()
            .wrapping_sub(self.base as usize)
            .wrapping_add(number as usize)
    }

    /// The word of a position from the start of the data to the end of the batch.
    #[inline(always)]
    fn word(&self, number: u32) -> u64 {
        // SAFETY: `Finder::run` proves eight bytes at each of these positions.
        unsafe { load::word(self.data, number.wrapping_sub(self.base) as usize) }
    }

    /// The first link of a position.
    #[inline(always)]
    fn node(&self, number: u32) -> u32 {
        number.wrapping_mul(2) & (self.tables().1.len() as u32).wrapping_sub(1)
    }

    /// The link at a place that [`Self::node`] gave, or at the one after it.
    #[inline(always)]
    fn link(&self, place: u32) -> &u32 {
        let links = self.tables().1;
        debug_assert!((place as usize) < links.len());
        // SAFETY: the count of the links is a power of two and even. So the place of a node is below it, and so is the next one.
        unsafe { links.get_unchecked(place as usize) }
    }

    #[inline(always)]
    fn put(&mut self, place: u32, number: u32) {
        if !KNOWN {
            debug_assert!((place as usize) < self.links.len());
            // SAFETY: as in `link`.
            *unsafe { self.links.get_unchecked_mut(place as usize) } = number;
        }
    }

    /// The first place in the lists of the batch for the matches of a position.
    #[inline(always)]
    fn list(&self, number: u32) -> u32 {
        number.wrapping_sub(self.start) % BATCH as u32 * MATCHES as u32
    }

    /// The walk of `number`, which has the bytes of `word`, from the top of its tree down. The position becomes the top.
    #[inline(always)]
    fn open(&mut self, number: u32, word: u64) -> Walk {
        let (node, list, roots) = (self.node(number), self.list(number), self.tables().0);
        let root = slot::<4>(word, roots);
        let old = roots[root];
        let limit = self
            .trees
            .nice
            .min((self.base + self.data.len() as u32).wrapping_sub(number));
        let (mut place, mut longest, mut left) = (list + 1, 3, self.trees.depth);
        if KNOWN {
            // The matches in a dictionary come after the own ones, and are longer. Inside of a long match, a position seldom
            // starts a better one.
            let count = self.counts[list as usize / MATCHES];
            place = list + count;
            longest = self.found[place.max(list + 1) as usize - 1].length.max(3);
            let before = replace(&mut self.before, longest);
            if count == 0 || longest >= limit || before > longest.max(INSIDE) {
                left = 0;
            }
        } else {
            self.roots[root] = number;
            let short = slot::<3>(word, self.short);
            let near = replace(&mut self.short[short], number);
            // The tree has each longer match. A position out of reach gives the new position, which has more equal bytes. The
            // check has no branch, because the CPU cannot predict it.
            let near = near
                .wrapping_sub(self.base)
                .min(number.wrapping_sub(self.base))
                .wrapping_add(self.base);
            let same = (self.word(near) ^ word).trailing_zeros().wrapping_sub(24) < 8;
            // Without this match, its length is 0.
            self.found[list as usize] = Match {
                length: select_unpredictable(same, 3, 0),
                distance: number.wrapping_sub(near),
            };
        }
        Walk {
            number,
            old,
            len: 0,
            limit,
            left,
            longest,
            place,
            links: [node | 1, node],
            rest: [0; 2],
            lens: [0; 2],
        }
    }

    /// Whether the next position of the walk is before the new one, and has links.
    #[inline(always)]
    fn goes(&self, walk: &Walk) -> bool {
        walk.left > 0 && walk.old.wrapping_sub(self.floor) < walk.number.wrapping_sub(self.floor)
    }

    /// Goes past the next position of `walk`. Gives whether the walk goes on.
    #[inline(always)]
    fn step<const BRANCH: bool>(&mut self, walk: &mut Walk) -> bool {
        let node = self.node(walk.old);
        let (length, lower) = self.compare(walk);
        if length >= walk.limit {
            if length >= self.trees.nice {
                // The new position takes the place of an equal one. At the end of the data, the order of the two is not
                // known, so the tree loses the positions below.
                walk.rest = [*self.link(node | 1), *self.link(node)];
            }
            return false;
        }
        walk.left = walk.left.wrapping_sub(1);
        if BRANCH && lower {
            self.pass(walk, node, length, 1);
        } else if BRANCH {
            self.pass(walk, node, length, 0);
        } else {
            self.pass(walk, node, length, usize::from(lower));
        }
        self.goes(walk)
    }

    /// Takes the old position to its side of the new one: `lower` is 1 for lower data. The walk goes on below it, toward the
    /// new position.
    #[inline(always)]
    fn pass(&mut self, walk: &mut Walk, node: u32, length: u32, lower: usize) {
        self.put(walk.links[lower], walk.old);
        (walk.links[lower], walk.lens[lower]) = (node | lower as u32, length);
        walk.len = walk.lens[0].min(walk.lens[1]);
        walk.old = *self.link(node | lower as u32);
    }

    /// Compares the next position of `walk`, and takes it when it is the longest match. Gives the equal bytes, and if the next
    /// position has lower data.
    #[inline(always)]
    fn compare(&mut self, walk: &mut Walk) -> (u32, bool) {
        let places = [walk.old, walk.number].map(|number| self.place(number));
        // SAFETY: the old position is before the new one, which has `limit` bytes: at least eight, and more than `len`.
        let (length, lower) = unsafe { equal(places, walk.len, walk.limit) };
        let longer = length > walk.longest;
        let distance = walk.number.wrapping_sub(walk.old);
        // The place after the list takes each match, and the list takes only a longer one. A branch would cost more, because
        // the CPU cannot predict it.
        self.found[walk.place as usize % (BATCH * MATCHES)] = Match { length, distance };
        walk.place = walk.place.wrapping_add(u32::from(longer));
        walk.longest = select_unpredictable(longer, length, walk.longest);
        if (walk.place as usize).is_multiple_of(MATCHES) {
            // The longest match takes the last place of a full list.
            cold_path();
            walk.place -= 1;
            self.found[walk.place as usize - 1] = self.found[walk.place as usize];
        }
        (length, lower)
    }

    /// Ends the walk, and keeps its matches. Gives the next position that needs a walk.
    #[inline(always)]
    fn finish(&mut self, walk: &mut Walk) -> u32 {
        if walk.old.wrapping_sub(self.base) < self.floor.wrapping_sub(self.base) && walk.left > 0 {
            // The position is too old for links. It stays in the tree, with nothing below it.
            cold_path();
            let (length, lower) = self.compare(walk);
            if length < walk.limit {
                walk.rest[usize::from(lower)] = walk.old;
            }
        }
        self.put(walk.links[0], walk.rest[0]);
        self.put(walk.links[1], walk.rest[1]);
        let list = self.list(walk.number);
        self.counts[list as usize / MATCHES] = walk.place.wrapping_sub(list);
        self.reach = self.reach.wrapping_add(walk.longest.min(FAR));
        // The first match of the tree is the nearest one.
        if walk.longest < self.found[list as usize + 1].distance.saturating_add(COVER) {
            return 0;
        }
        cold_path();
        // A match longer than its distance repeats itself, as a run of one byte does. The next positions find nothing better,
        // so only the last ones that it covers go in the trees.
        let covers = self.found[list as usize..walk.place as usize]
            .iter()
            .map(|one| one.length.saturating_sub(one.distance));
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

/// The equal bytes at two places, at most `limit`, of which `length` are known, and whether the first place has lower data.
///
/// # Safety
///
/// Each place has `limit` bytes, which are at least eight and more than `length`.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
#[expect(unsafe_code, reason = "the caller proves the places")]
unsafe fn equal(places: [*const u8; 2], length: u32, limit: u32) -> (u32, bool) {
    debug_assert!(limit >= 8 && length < limit);
    let (mut length, last) = (length as usize, (limit as usize).wrapping_sub(8));
    // SAFETY: `at` is at most `last`, so eight bytes are left.
    let words = |at: usize| places.map(|place| u64::from_le_bytes(unsafe { *place.wrapping_add(at).cast() }));
    let end = |length: usize, [a, b]: [u64; 2]| {
        let equal = (a ^ b).trailing_zeros() as usize / 8;
        (length.wrapping_add(equal) as u32, a.swap_bytes() < b.swap_bytes())
    };
    while length.wrapping_add(8 * WORDS - 8) <= last {
        let mut both = words(length);
        if WORDS > 1 {
            let same = both[0] == both[1];
            let next = words(length.wrapping_add(8));
            both = [0, 1].map(|i| select_unpredictable(same, next[i], both[i]));
            length = select_unpredictable(same, length.wrapping_add(8), length);
        }
        if both[0] != both[1] {
            return end(length, both);
        }
        length = length.wrapping_add(8);
    }
    // The last word can start with known bytes.
    cold_path();
    length = length.min(last);
    loop {
        let both = words(length);
        if both[0] != both[1] || length == last {
            return end(length, both);
        }
        length = last;
    }
}
