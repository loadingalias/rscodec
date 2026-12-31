//! The match search: it turns the bytes of a block into sequences and literals.

use super::optimal::{self, optimal};
use super::sparse::Sparse;
use super::{Level, OFFSETS, least};
use crate::finder::{HASH, Matches, Trees};
use crate::load;
use crate::rows::{Rows, WIDE, lazy, past};
use crate::store::{MATCH_MAX, Store, UNKNOWN, extend, fit, next, sequence, value_of};
use core::hint::{black_box, cold_path, select_unpredictable};
use core::mem::replace;

/// The tables of a dictionary, which is the start of the data. They do not change, and the number of an entry is one more
/// than its position. The own tables of a frame hold the positions after the dictionary.
#[derive(Clone, Copy)]
pub(super) struct Known<'d> {
    pub(super) search: Search,
    pub(super) slots: &'d [u32],
    /// The bytes of the dictionary.
    pub(super) len: usize,
}

/// Parses `data` from the given position on into the store. The bytes before it are the history that a match can reach.
/// The offsets are the last three distances. Gives the end of the last match. The parse stops there when the store is
/// full, or at the [next far match](Rows::next). Without both, the bytes after it are literals.
pub(super) type Parse =
    fn(Search, &mut [u32], Option<Known<'_>>, &[u8], usize, &mut [usize; 3], &mut Store<'_>) -> usize;

/// How a frame is searched.
#[derive(Clone, Copy, Debug)]
pub(super) struct Search {
    /// The parse of a block. The second form also takes the tables of a dictionary, and an `origin` in the data.
    pub(super) parse: [Parse; 2],
    /// The tables of [`fast`] or of [`lazy`].
    pub(super) rows: Rows,
    /// For [`fast`], the first bytes of a block, in which its step does not grow. Then the turns without a match after which
    /// it grows, and the bytes by which it grows at least.
    pub(super) grow: [usize; 3],
    /// For [`fast`] with keys of five bytes, the distance up to which it takes a match of fewer than seven bytes.
    pub(super) far: usize,
    /// For [`optimal`], the trees. For the others, none.
    pub(super) trees: Trees,
    /// The words of the table of [`Sparse`]. Without long-distance matching, 0.
    pub(super) sparse: usize,
    /// The position of the data in the frame, modulo the size of the address space.
    pub(super) base: usize,
}

impl Search {
    /// The search of no frame.
    pub(super) const NONE: Self = Self {
        parse: [optimal; 2],
        rows: Rows::NONE,
        grow: [0; 3],
        far: 0,
        trees: Trees {
            positions: 0,
            depth: 0,
            nice: 0,
            stride: 1,
            short: 0,
        },
        sparse: 0,
        base: 0,
    };

    /// The search of `level` for a frame in which a match reaches at most `reach` bytes back. A long key finds fewer
    /// matches, but each saves more. A small table takes less time to clear. With `long`, a sparse table covers the reach.
    pub(super) const fn new(level: Level, reach: u64, long: bool) -> Self {
        let bits = u64::BITS - (reach.saturating_sub(1) | 0x3ff).leading_zeros();
        let reach = 1 << bits;
        // The trees take the most memory, so they cover at most the own window of the level.
        let near = least(reach, 1 << level.window_bits_max());
        let level = level.0;
        // The step of a lower level grows sooner, and by more.
        let n = if level < 0 {
            2 * level.unsigned_abs() as usize
        } else {
            1
        };
        let search = match (level, bits) {
            (3, ..=14) => Self::with::<5, 14, 13>(),
            (3, ..=17) => Self::with::<5, 16, 16>(),
            (3, _) => Self::with::<5, 16, 17>(),
            (..=-5, ..=12) => Self::with::<6, 12, 0>(),
            (..=-5, ..=14) => Self::with::<6, 14, 0>(),
            (..=2, ..=12) => Self::with::<5, 12, 0>(),
            (..=2, ..=14) => Self::with::<5, 14, 0>(),
            (2, ..=16) | (-1, 17..=18) => Self::with::<6, 15, 0>(),
            (2, ..=17) => Self::with::<6, 16, 0>(),
            (2, _) => Self::with::<7, 17, 0>(),
            (1, 17..) | (-1, 19..) => Self::with::<7, 15, 0>(),
            (..=1, ..=18) => Self::with::<6, 14, 0>(),
            (..=1, _) => Self::with::<7, 14, 0>(),
            // One slot for each position. A second one saves 0.3% of 1 MiB, for up to a tenth of the time.
            (4, _) => Self::rows::<1, 1>(reach / 2, 1),
            (5, _) => Self::rows::<1, 2>(reach, 1),
            (6, 11..) => Self::rows::<2, 2>(reach, 2),
            // Up to 1 KiB, these rows take about 5% more time than those of level 6, and save up to 1% of the bytes.
            (6 | 7, _) => Self::rows::<2, 4>(reach, 2),
            // Up to 1 MiB, longer rows take up to 1.7 times the time, and save less than 1% of the bytes.
            (8 | 9, _) | (10..=12, ..=20) => Self::rows::<4, 8>(reach, 2),
            (10 | 11, _) => Self::rows::<4, 16>(reach, 2),
            (12, _) => Self::rows::<4, 32>(reach, 2),
            (13, _) => Self::trees(near, 16, 384),
            (14, _) => Self::trees(near, 24, 384),
            (15, _) => Self::trees(near, 32, 1000),
            // More steps save nothing, so these levels differ only by their windows.
            _ => Self::trees(near, 64, 1000),
        };
        Self {
            grow: [192 / n.saturating_mul(n), 32usize.div_ceil(n), 1 + n / 16],
            sparse: if long { Sparse::words(bits) } else { 0 },
            ..search
        }
    }

    /// The search with [`fast`].
    const fn with<const KEY: u32, const SHORT: u32, const LONG: u32>() -> Self {
        let mut search = Self::NONE;
        search.parse = [fast::<KEY, SHORT, LONG, false>, fast::<KEY, SHORT, LONG, true>];
        search.rows.slots = Self::sizes::<SHORT, LONG>();
        search
    }

    const fn sizes<const SHORT: u32, const LONG: u32>() -> [usize; 2] {
        [1 << SHORT, if LONG > 0 { 1 << LONG } else { 0 }]
    }

    /// The search with [`lazy`].
    const fn rows<const SHORT: usize, const LONG: usize>(reach: usize, step: usize) -> Self {
        Self {
            parse: [by_rows::<SHORT, LONG, false>, by_rows::<SHORT, LONG, true>],
            rows: Rows::new::<SHORT, LONG>(reach, step),
            ..Self::NONE
        }
    }

    /// A lazy search of `reach` bytes in small tables, for the first counts of [`optimal`].
    pub(super) const fn quick(reach: usize) -> Self {
        let slots = 1 << (usize::BITS - (reach | 0x3ff).leading_zeros());
        let mut search = Self::rows::<1, 1>(reach, 1);
        search.rows.slots = [least(slots, 1 << 13); 2];
        search
    }

    /// The search with [`optimal`]. A window of more than 16 MiB has trees for its last half, which bounds the memory. A far
    /// match of three bytes saves nothing. In a long window, most of these matches make the codes of the others longer than
    /// they save.
    const fn trees(reach: usize, depth: u32, nice: u32) -> Self {
        let positions = if reach > 1 << 24 { reach / 2 } else { reach };
        Self {
            trees: Trees {
                positions,
                depth,
                nice,
                stride: 1,
                short: if positions < 1 << 20 {
                    least(positions, 1 << 14)
                } else {
                    1 << 10
                },
            },
            ..Self::NONE
        }
    }

    /// The words of the tables.
    pub(super) const fn words(self) -> usize {
        self.level_words() + self.sparse
    }

    /// The words of the tables of the level, which come first.
    pub(super) const fn level_words(self) -> usize {
        if self.trees.positions > 0 {
            return optimal::WORDS + self.trees.words();
        }
        self.rows.words()
    }

    /// Makes this search, whose data ended at `end`, that of the next frame in the same slots, as [`Self::new`] gives it. The
    /// keys are those of the dictionary, or fit the `first` block of the frame.
    pub(super) fn restart(
        &mut self,
        end: usize,
        (level, reach, long): (Level, u64, bool),
        known: Option<Known<'_>>,
        slots: &mut [u32],
        first: &[u8],
    ) {
        let last = replace(self, Self::new(level, reach, long));
        // In a frame of 8 KiB, the other key saves less than its choice costs.
        if self.rows.key > 0 && known.is_none() && reach > 1 << 13 {
            self.rows.key = Rows::key(reach, first);
        }
        if let Some(known) = known {
            (self.parse, self.rows.key) = (known.search.parse, known.search.rows.key);
            if self.continues(&known) {
                let (slots, sparse) = slots[..self.words()].split_at_mut(self.level_words());
                slots.copy_from_slice(&known.slots[..slots.len()]);
                return sparse.fill(0);
            }
            // Only this parse takes tables of each size, also after the dictionary leaves the window.
            self.parse[0] = self.parse[1];
        }
        let reach = reach + known.map_or(0, |known| known.len as u64);
        if self.trees.positions == 0 && self.sparse == 0 && reach <= WIDE as u64 / 2 {
            return self.rows.restart(&last.rows, end, slots);
        }
        self.clear(slots);
    }

    /// Whether the slots start with the positions of the dictionary. Tables of one size allow it. A lookup in one table gives
    /// the same matches as a lookup in two, and takes less time.
    fn continues(&self, known: &Known<'_>) -> bool {
        self.trees.positions == 0 && self.rows.slots == known.search.rows.slots
    }

    /// Clears the slots.
    pub(super) fn clear(self, slots: &mut [u32]) {
        let (slots, sparse) = slots[..self.words()].split_at_mut(self.level_words());
        sparse.fill(0);
        if self.trees.positions > 0 {
            let (words, trees) = slots.split_at_mut(optimal::WORDS);
            // The first count is 0 until the first block.
            words[0] = 0;
            return self.trees.clear(trees);
        }
        slots.fill(0);
    }

    /// Enters the history `data` in cleared slots: one of `stride` positions from `from` on. Before that, it enters the
    /// marks of the sparse table, or one of 16 positions without that table.
    pub(super) fn learn(self, slots: &mut [u32], data: &[u8], from: usize, stride: usize) {
        let (slots, sparse) = slots.split_at_mut(self.level_words());
        let mut start = 0;
        if self.sparse > 0 {
            Sparse::new(&mut sparse[..self.sparse], self.base, 0).next(data, data.len());
            start = from;
        }
        // The parse ends at once in a store with no room.
        let mut store = Store::new(&mut [], &mut []);
        for (gap, end, stride) in [(start, from, self.rows.stride), (from, data.len(), stride)] {
            if self.trees.positions > 0 {
                let mut finder = Trees { stride, ..self.trees }.finder(&mut slots[optimal::WORDS..], None, data.len());
                // The trees of a long window drop the positions before this one.
                let gap = gap.max(data.len().saturating_sub(self.trees.positions));
                for at in (gap..end).step_by(stride) {
                    finder.matches(data, at);
                }
            } else {
                let mut search = self;
                (search.rows.gap, search.rows.stride) = (gap, stride);
                self.parse[1](search, slots, None, &data[..end], end, &mut { OFFSETS }, &mut store);
            }
        }
    }

    /// Drops the start of the data, which ends at `end`: the bytes before its last `window`, which no match can reach.
    /// Gives their count.
    pub(super) fn shorten(&mut self, slots: &mut [u32], window: usize, end: usize) -> usize {
        let dropped = past(window, end);
        let by = if self.trees.positions == 0 {
            past(WIDE, end.wrapping_sub(self.rows.origin))
        } else {
            dropped
        };
        self.advance(slots, by, dropped);
        dropped
    }

    /// Drops the first `past` bytes of the data, and moves the entries by `by`.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(super) fn advance(&mut self, slots: &mut [u32], by: usize, past: usize) {
        self.base = self.base.wrapping_add(past);
        if self.trees.positions == 0 {
            self.rows.advance(slots, by, past);
        } else if by > 0 {
            self.trees.advance(&mut slots[optimal::WORDS..], by as u32);
        }
    }

    /// Parses the bytes of `data` from `from` on into the store, as [`Parse`] states. Gives the count of the parsed bytes,
    /// which stop before the end of `data` only when the store is full.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(super) fn run(
        mut self,
        slots: &mut [u32],
        known: Option<Known<'_>>,
        data: &[u8],
        from: usize,
        offsets: &mut [usize; 3],
        store: &mut Store<'_>,
    ) -> usize {
        let known = known.filter(|known| !self.continues(known));
        // A position before the data is in the upper half of the address space.
        let parse = self.parse[usize::from(known.is_some() || self.rows.origin < usize::MAX / 2)];
        let mut end = from;
        // The level parses the bytes before a far match, and takes a match there that is as long. Only [`optimal`] compares a
        // far match with all others.
        if self.sparse > 0 && self.trees.positions == 0 {
            let (slots, sparse) = slots.split_at_mut(self.level_words());
            let mut sparse = Sparse::new(&mut sparse[..self.sparse], self.base, from);
            while let Some((start, length, distance)) = sparse.next(data, end) {
                self.rows.next = [start, start + length];
                end = parse(self, slots, known, data, end, offsets, store);
                if store.full() {
                    return end - from;
                }
                self.rows.gap = usize::MAX;
                if end > start {
                    continue;
                }
                let bare = start == end;
                let value = value_of(offsets, distance, bare);
                let length = length.min(MATCH_MAX);
                store.push(data, end, start - end, value, length);
                *offsets = next(offsets.map(|last| last as u32), value, bare).map(|last| last as usize);
                (self.rows.gap, end) = (start, start + length);
            }
            self.rows.next = Rows::NO_FAR;
        }
        end = parse(self, slots, known, data, end, offsets, store);
        if store.full() {
            return end - from;
        }
        if store.count > 0 {
            store.literals(&data[end..]);
        }
        data.len() - from
    }
}

/// Parses with [`lazy`].
fn by_rows<const SHORT: usize, const LONG: usize, const MORE: bool>(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let known = known.map(|known| (known.search.rows, known.slots));
    lazy::<SHORT, LONG, MORE>(search.rows, slots, known, data, from, offsets, store)
}

/// The tables of [`fast`]: the last position of each hash of `KEY` bytes in `1 << SHORT` slots, and of each hash of 8 bytes in
/// `1 << LONG`. With `KNOWN`, a slot without a position of the key has that of a dictionary, and the tables can have another
/// size.
struct Tables<'s, const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool> {
    slots: [&'s mut [u32]; 2],
    known: [&'s [u32]; 2],
    /// [`Rows::origin`], modulo 2^32.
    origin: u32,
    /// [`HASH`], unknown to the compiler for two tables. It would replace the shift of the product by a second product.
    hash: u64,
}

impl<const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool> Tables<'_, KEY, SHORT, LONG, KNOWN> {
    /// Puts `at`, the position of `word`, in its slots, and gives the positions that they held. A position of another key, or
    /// of an earlier frame, is after `at`.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    fn put(&mut self, word: u64, at: usize) -> [usize; 2] {
        // The low bits of the product come only from the low bits of the word. So one product has the hash of each key.
        let product = word.wrapping_mul(self.hash);
        let [short, long] = &mut self.slots;
        let (key, origin) = (if LONG > 0 { product << (64 - 8 * KEY) } else { product }, self.origin);
        let short = put::<SHORT, KNOWN>(short, self.known[0], key, at as u32, origin);
        let long = if LONG > 0 {
            put::<LONG, KNOWN>(long, self.known[1], product, at as u32, origin)
        } else {
            u32::MAX
        };
        [short as usize, long as usize]
    }
}

/// Puts `at` in the slot of `hash`, the top `BITS`, and gives the position that it held. An entry is the number of a position,
/// and above it a tag: the next bits of the hash. The origin less the tag makes a position of an entry of the same key, and
/// one after `at` of each other entry. So one addition after the load of the slot gives the place to compare.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the low half of the shifted hash")]
#[expect(
    unsafe_code,
    reason = "a check for each entry costs two instructions of the hot loop"
)]
fn put<const BITS: u32, const KNOWN: bool>(slots: &mut [u32], known: &[u32], hash: u64, at: u32, origin: u32) -> u32 {
    let tag = (hash >> (32 - BITS)) as u32 & !(WIDE as u32 - 1);
    let origin = origin.wrapping_sub(tag);
    let (slot, entry) = (load::opaque((hash >> (64 - BITS)) as usize), at.wrapping_sub(origin));
    if KNOWN {
        // A frame can have more slots than its dictionary. The tag gives the other bits of the slot.
        let own = slot | ((tag / WIDE as u32) as usize) << BITS;
        let own = replace(&mut slots[own & (slots.len() - 1)], entry).wrapping_add(origin);
        // The number of an entry of the dictionary is one more than its position.
        let old = known[slot & known.len().wrapping_sub(1)]
            .wrapping_sub(1)
            .wrapping_sub(tag);
        // A branch would skip a load, but no CPU predicts which slots a short frame has filled.
        return select_unpredictable(own < at, own, old);
    }
    // SAFETY: the table has `1 << BITS` slots.
    replace(unsafe { slots.get_unchecked_mut(slot) }, entry).wrapping_add(origin)
}

/// Copies many literals. Inline, LLVM makes one call of `memcpy` from this copy and the short one.
///
/// # Safety
///
/// Both places have `count` bytes, and do not overlap.
#[cold]
#[inline(never)]
#[expect(unsafe_code, reason = "the caller proves the places")]
unsafe fn copy_long(from: *const u8, to: *mut u8, count: usize) {
    // SAFETY: the caller proves it.
    unsafe { to.copy_from_nonoverlapping(from, count) };
}

/// Parses as [`Parse`] states, with a table of one position for each hash of `KEY` bytes. With `LONG`, a second table has
/// the hashes of 8 bytes, and its matches go first. The search looks only at the last two distances. With `KNOWN`, there
/// can be a dictionary.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
#[expect(unsafe_code, reason = "a check for each load costs a fifth of the search")]
fn fast<const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool>(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    // The last position that has a word at the next byte. A turn looks at two positions, and needs the ones after them.
    let Some(last) = data.len().checked_sub(9) else {
        return from;
    };
    let last = last.min(search.rows.next[0].saturating_add(2));
    // With constant sizes, one register serves both tables.
    let sizes = if KNOWN {
        search.rows.slots
    } else {
        Search::sizes::<SHORT, LONG>()
    };
    let (short, long) = slots[..sizes[0] + sizes[1]].split_at_mut(sizes[0]);
    let mut tables = Tables::<KEY, SHORT, LONG, KNOWN> {
        slots: [short, long],
        known: known.map_or([&[0]; 2], |known| {
            known.slots.split_at(known.search.rows.slots[0]).into()
        }),
        origin: search.rows.origin as u32,
        hash: black_box(if LONG > 0 { HASH } else { HASH << (64 - 8 * KEY) }),
    };
    // A longer match can start at one of the bytes after a short match. In small tables, only the first of them pays.
    let later = match LONG {
        0 => 0,
        1..=13 => 2,
        _ => 4,
    };
    // SAFETY: each position is at most `last + 1`.
    let word = |at: usize| unsafe { load::word(data, at) };
    for at in (search.rows.gap..from.min(last)).step_by(search.rows.stride) {
        tables.put(word(at), at);
    }
    if store.full() {
        return from;
    }
    // Each literal is a byte of the data from `from` on, so a copy of 32 bytes at the end of the literals fits.
    assert!(store.literals.len() - store.filled >= data.len() - from + 32);
    let mut free = store.literals.as_mut_ptr().wrapping_add(store.filled);
    // The start of the last match.
    let mut prior = from - store.matched();
    let mut room = store.sequences[store.count..].iter_mut();
    let [mut near, far, _] = *offsets;
    let (mut anchor, mut at) = (from, from.max(2));
    // The step from one turn to the next grows after some turns without a match, and each match halves it. So data with few
    // matches takes little time, and where matches start again, the search soon looks at each position.
    // Only a level with one table has other numbers. With constants, level 3 takes 2.5% less time on Xeon.
    let [first, turns, more] = if LONG > 0 { [192, 32, 1] } else { search.grow };
    let (mut step, steady) = (2, from.wrapping_add(first));
    // The first turn looks for a match without a literal, so it needs a start after the first two bytes of the data.
    let mut far = if at > from { UNKNOWN } else { far };
    'search: while at <= last && !room.as_slice().is_empty() {
        // A match skips its positions. The last of them go into the tables here.
        tables.put(word(at.wrapping_sub(2)), at.wrapping_sub(2));
        if LONG > 0 {
            tables.put(word(at.wrapping_sub(1)), at.wrapping_sub(1));
        }
        let mut first = word(at);
        // Without a literal, the offset value 1 is the second last distance.
        if at >= far && word(at.wrapping_sub(far)) as u32 == first as u32 {
            // SAFETY: a distance is not 0, and `at` is at most `last`.
            let end = unsafe { load::match_end(data, at.wrapping_sub(far), at) }.min(at.wrapping_add(MATCH_MAX));
            (near, far) = (far, near);
            tables.put(first, at);
            if let Some(slot) = room.next() {
                *slot = sequence(0, 1, end.wrapping_sub(at));
            }
            (prior, at, anchor) = (at, end, end);
            continue;
        }
        // The search looks at two adjacent positions for each turn, and at the last distance once.
        let mut stop = last.min(at.wrapping_add(turns.wrapping_mul(step)).max(steady));
        // A last distance that is not known, or that reaches before the data, gives the distance to the start of the data.
        let reach = near.min(at);
        let behind = data.as_ptr().wrapping_sub(reach);
        let (new, old, ahead) = 'found: loop {
            let mut ahead = at.wrapping_add(step);
            if ahead > stop {
                cold_path();
                step = step.wrapping_add(more.wrapping_add(step / 8));
                ahead = at.wrapping_add(step);
                if ahead > last {
                    break 'search;
                }
                stop = last.min(ahead.wrapping_add(turns.wrapping_mul(step)));
            }
            let (next, after) = (word(ahead), at.wrapping_add(1));
            let second = if LONG > 0 { word(after) } else { first >> 8 };
            for (new, key) in [(at, first), (after, second)] {
                // Each lookup puts the new position in the slot.
                let [short, long] = tables.put(key, new);
                // SAFETY: `reach` is at most `ahead`.
                if new == at && unsafe { *behind.wrapping_add(ahead).cast::<[u8; 4]>() } == (next as u32).to_le_bytes()
                {
                    cold_path();
                    break 'found (ahead, ahead.wrapping_sub(reach), ahead);
                }
                if LONG > 0 && long < new {
                    cold_path();
                    if word(long) == key {
                        break 'found (new, long, ahead);
                    }
                }
                if short < new {
                    cold_path();
                    let differ = word(short) ^ key;
                    // A far match of five bytes takes more bits than its literals, but a short message has few others.
                    if differ as u32 == 0
                        && (KNOWN || KEY > 5 || new.wrapping_sub(short) <= search.far || differ << 8 == 0)
                    {
                        for next in new.wrapping_add(1)..at.wrapping_add(later) {
                            let key = word(next);
                            let [_, long] = tables.put(key, next);
                            if long < next && word(long) == key {
                                break 'found (next, long, ahead);
                            }
                        }
                        break 'found (new, short, ahead);
                    }
                }
            }
            (at, first) = (ahead, next);
        };
        // Each position in the tables is before the search.
        assert!(old < new);
        // SAFETY: `old` is before `new`, and `new` is at most `last`.
        let end = unsafe { load::match_end(data, old, new) };
        if end < search.rows.next[1] && new >= search.rows.next[0] {
            break;
        }
        if ahead < end {
            tables.put(word(ahead), ahead);
        }
        // The offset value 1 is the last distance only after a literal. The next search needs the distances first, so they do
        // not wait for the comparison of the bytes before the match.
        let (distance, bare) = (new.wrapping_sub(old), new.wrapping_sub(anchor));
        let same = (distance == near) & (bare > 0);
        let mut value = select_unpredictable(same, 1, (distance as u32).wrapping_add(3));
        let last = [near, far, UNKNOWN];
        (near, far) = (distance, select_unpredictable(same, far, near));
        // SAFETY: as before, and the last match and the literals are before `new`.
        let (start, covers) = unsafe { extend(data, new, distance, [prior, anchor], usize::from(same)) };
        let (mut start, to) = fit(start, end, || end.min(ahead.wrapping_add(2)));
        if covers {
            cold_path();
            let left = room.len();
            store.count = store.sequences.len() - left;
            store.filled = free.addr() - store.literals.as_ptr().addr();
            let (first, second);
            ([first, second, _], anchor, start, value) = store.absorb(data, last, anchor, start, to, distance);
            far = if value == 1 && start > anchor { second } else { first };
            free = store.literals.as_mut_ptr().wrapping_add(store.filled);
            room = store.sequences[store.count..].iter_mut();
        }
        let bare = start.wrapping_sub(anchor);
        // SAFETY: the literals are in the data, 32 bytes are left at both places of the short copy, and `free` has room for
        // all bytes that are left.
        unsafe {
            let from = data.as_ptr().add(anchor);
            if bare <= 32 && anchor.wrapping_add(32) <= data.len() {
                free.cast::<[u8; 32]>().write(from.cast::<[u8; 32]>().read());
            } else {
                copy_long(from, free, bare);
            }
            free = free.add(bare);
        }
        if let Some(slot) = room.next() {
            *slot = sequence(bare, value, to.wrapping_sub(start));
        }
        step = (step / 2).max(2);
        (prior, at, anchor) = (start, to, to);
    }
    let left = room.len();
    store.count = store.sequences.len() - left;
    store.filled = free.addr() - store.literals.as_ptr().addr();
    *offsets = [near, far, UNKNOWN];
    anchor
}
