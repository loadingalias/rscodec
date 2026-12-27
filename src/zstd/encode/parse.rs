//! The match search: it turns the bytes of a block into sequences and literals.

use super::lazy::{self, lazy};
use super::optimal::{self, next, optimal};
use super::sequences::{MATCH_MAX, Sequence, sequence};
use super::sparse::Sparse;
use super::{Level, OFFSETS, least};
pub(super) use crate::finder::HASH;
use crate::finder::Trees;
use core::hint::cold_path;
use core::mem::replace;

/// The sequences and the literals of one block, in the lent workspace.
pub(super) struct Store<'a> {
    pub(super) sequences: &'a mut [Sequence],
    pub(super) literals: &'a mut [u8],
    pub(super) count: usize,
    pub(super) filled: usize,
}

impl Store<'_> {
    pub(super) const fn full(&self) -> bool {
        self.count == self.sequences.len()
    }

    pub(super) fn literals(&mut self, literals: &[u8]) {
        let end = self.filled + literals.len();
        self.literals[self.filled..end].copy_from_slice(literals);
        self.filled = end;
    }

    /// Adds the sequence of the `literals` bytes of `data` at `from`, and of a match of `length` bytes after them.
    #[inline(always)]
    pub(super) fn push(&mut self, data: &[u8], from: usize, literals: usize, value: u32, length: usize) {
        match (
            data[from..].first_chunk::<16>(),
            self.literals[self.filled..].first_chunk_mut::<16>(),
        ) {
            (Some(from), Some(to)) if literals <= 16 => {
                *to = *from;
                self.filled += literals;
            }
            _ => self.literals(&data[from..from + literals]),
        }
        self.sequences[self.count] = sequence(literals, value, length);
        self.count += 1;
    }
}

/// The tables of a dictionary, which is the start of the data. They do not change. The own tables of a frame hold the
/// positions after it.
#[derive(Clone, Copy)]
pub(super) struct Known<'d> {
    pub(super) search: Search,
    pub(super) slots: &'d [u32],
}

/// Parses `data` from the given position on into the store. The bytes before it are the history that a match can reach.
/// The offsets are the last three distances. Gives the end of the last match. The parse stops there when the store is
/// full. Without that, the bytes after it are literals.
pub(super) type Parse =
    fn(Search, &mut [u32], Option<Known<'_>>, &[u8], usize, &mut [usize; 3], &mut Store<'_>) -> usize;

/// How a frame is searched.
#[derive(Clone, Copy, Debug)]
pub(super) struct Search {
    pub(super) parse: Parse,
    /// The slots of the short keys, and of the long keys.
    pub(super) slots: [usize; 2],
    /// The bytes of a short key of [`lazy`], which puts a tag below the position in each slot. For [`fast`], 0.
    pub(super) key: u32,
    /// For [`fast`], the distance between the first two pairs of positions after a match. For [`lazy`], the positions
    /// after a match that can give a better one.
    pub(super) step: usize,
    /// For [`optimal`], the trees, and the passes over the first block. For the others, no trees and 0.
    pub(super) trees: Trees,
    pub(super) passes: u32,
    /// The words of the table of [`Sparse`]. Without long-distance matching, 0.
    pub(super) sparse: usize,
    /// The position of the data in the frame, modulo the size of the address space.
    pub(super) base: usize,
    /// The position in the data that the entries of [`lazy`] count from. In a window of at most 16 MiB, 0.
    pub(super) origin: usize,
    /// The start of the last far match of the block, or the largest number. The search enters its positions with this
    /// stride.
    pub(super) gap: usize,
    pub(super) stride: usize,
}

/// The most positions that an entry of [`lazy`] tells apart.
const WIDE: usize = 1 << (32 - lazy::TAG);

impl Search {
    /// The search of no frame.
    pub(super) const NONE: Self = Self {
        parse: optimal,
        slots: [0; 2],
        key: 0,
        step: 0,
        trees: Trees {
            positions: 0,
            depth: 0,
            nice: 0,
            stride: 1,
        },
        passes: 0,
        sparse: 0,
        base: 0,
        origin: 0,
        gap: usize::MAX,
        stride: 16,
    };

    /// The search of `level` for a frame in which a match reaches at most `reach` bytes back. A long key finds fewer
    /// matches, but each saves more. A small table takes less time to clear. With `long`, a sparse table covers the reach.
    /// With `known`, the parse also looks in the tables of a dictionary.
    pub(super) const fn new(level: Level, reach: u64, long: bool, known: bool) -> Self {
        let bits = u64::BITS - (reach.saturating_sub(1) | 0x3ff).leading_zeros();
        let reach = 1 << bits;
        // The trees take the most memory, so they cover at most the own window of the level.
        let near = least(reach, 1 << level.window_bits_max());
        let level = level.0;
        let step = if level < 0 {
            1 + level.unsigned_abs() as usize
        } else {
            2
        };
        let search = match (level, bits) {
            (3, ..=14) => Self::with::<4, 13, 13>(reach / 2, step, known),
            (3, _) => Self::with::<5, 16, 17>(reach / 2, step, known),
            (..=2, ..=14) => Self::with::<5, 14, 0>(reach, step, known),
            (2, _) => Self::with::<6, 16, 0>(reach, step, known),
            (..=1, ..=18) => Self::with::<6, 14, 0>(reach, step, known),
            (..=1, _) => Self::with::<7, 14, 0>(reach, step, known),
            (4, _) => Self::rows::<1, 1>(reach, 1, known),
            (5, _) => Self::rows::<1, 2>(reach, 1, known),
            (6, _) => Self::rows::<2, 2>(reach, 2, known),
            (7, _) => Self::rows::<2, 4>(reach, 2, known),
            (8 | 9, _) => Self::rows::<4, 8>(reach, 2, known),
            (10, _) => Self::rows::<4, 16>(reach, 2, known),
            (11, _) => Self::rows::<8, 16>(reach, 2, known),
            (12, _) => Self::rows::<8, 32>(reach, 2, known),
            (13, _) => Self::trees(near, 16, 256, 1),
            (14, _) => Self::trees(near, 24, 256, 1),
            (15, _) => Self::trees(near, 32, 1000, 1),
            // More steps save nothing, so these levels differ only by their windows.
            _ => Self::trees(near, 64, 1000, 2),
        };
        Self {
            sparse: if long { Sparse::words(bits) } else { 0 },
            ..search
        }
    }

    /// The search with [`fast`] in at most `slots` slots for each table.
    const fn with<const KEY: u32, const SHORT: u32, const LONG: u32>(slots: usize, step: usize, known: bool) -> Self {
        Self {
            parse: if known {
                fast::<KEY, SHORT, LONG, true>
            } else {
                fast::<KEY, SHORT, LONG, false>
            },
            slots: [
                least(slots, 1 << SHORT),
                if LONG > 0 { least(slots, 1 << LONG) } else { 0 },
            ],
            step,
            ..Self::NONE
        }
    }

    /// The search with [`lazy`]: two slots for each position in reach, in at most 2^17 rows for each table. A reach above
    /// 2 MiB has 2^18 rows of short keys, which find most matches of binary data. A far match of four bytes saves little,
    /// so a long reach has keys of five.
    const fn rows<const SHORT: usize, const LONG: usize>(reach: usize, step: usize, known: bool) -> Self {
        Self {
            parse: if reach > WIDE || known {
                lazy::<SHORT, LONG, true>
            } else {
                lazy::<SHORT, LONG, false>
            },
            slots: [
                least(2 * reach, SHORT << if reach > 1 << 21 { 18 } else { 17 }),
                least(2 * reach, LONG << 17),
            ],
            key: if reach > 1 << 17 { 5 } else { 4 },
            step,
            ..Self::NONE
        }
    }

    /// The search with [`optimal`]. A window of more than 16 MiB has trees for its last half, which bounds the memory.
    const fn trees(reach: usize, depth: u32, nice: u32, passes: u32) -> Self {
        Self {
            trees: Trees {
                positions: if reach > 1 << 24 { reach / 2 } else { reach },
                depth,
                nice,
                stride: 1,
            },
            passes,
            ..Self::NONE
        }
    }

    /// The words of the tables.
    pub(super) const fn words(self) -> usize {
        self.level_words() + self.sparse
    }

    /// The words of the tables of the level, which come first.
    pub(super) const fn level_words(self) -> usize {
        if self.passes > 0 {
            return optimal::WORDS + self.trees.words();
        }
        self.slots[0] + self.slots[1]
    }

    /// Clears the slots for a new frame.
    pub(super) fn clear(self, slots: &mut [u32]) {
        let (slots, sparse) = slots[..self.words()].split_at_mut(self.level_words());
        sparse.fill(0);
        if self.passes > 0 {
            let (words, trees) = slots.split_at_mut(optimal::WORDS);
            words.fill(0);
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
        let mut store = Store {
            sequences: &mut [],
            literals: &mut [],
            count: 0,
            filled: 0,
        };
        for (gap, end, stride) in [(start, from, self.stride), (from, data.len(), stride)] {
            if self.passes > 0 {
                let mut finder = Trees { stride, ..self.trees }.finder(&mut slots[optimal::WORDS..]);
                // The trees of a long window drop the positions before this one.
                let gap = gap.max(data.len().saturating_sub(self.trees.positions));
                for at in (gap..end).step_by(stride) {
                    finder.matches(data, at);
                }
            } else {
                let search = Self { gap, stride, ..self };
                (self.parse)(search, slots, None, &data[..end], end, &mut { OFFSETS }, &mut store);
            }
        }
    }

    /// Drops the start of the data, which ends at `end`: the bytes before its last `window`, which no match can reach.
    /// Gives their count. This visits all slots of the level, so it takes a multiple of an eighth of their reach.
    pub(super) fn shorten(&mut self, slots: &mut [u32], window: usize, end: usize) -> usize {
        let past = |reach: usize, end: usize| end.saturating_sub(reach).next_multiple_of(reach / 8);
        let reach = if self.key > 0 { least(window, WIDE) } else { window };
        let (by, past) = (past(reach, end - self.origin), past(window, end));
        self.advance(slots, by, past);
        past
    }

    /// Drops the first `past` bytes of the data, and moves the entries by `by`. A position before the new start becomes the
    /// start, which is as far back as a match can reach.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(super) fn advance(&mut self, slots: &mut [u32], by: usize, past: usize) {
        self.base = self.base.wrapping_add(past);
        self.origin = self.origin + by - past;
        let slots = &mut slots[..self.level_words()];
        if by > 0 && self.passes > 0 {
            self.trees.advance(&mut slots[optimal::WORDS..], by as u32);
        } else if by > 0 {
            let by = (by as u32) << if self.key > 0 { lazy::TAG } else { 0 };
            for slot in slots {
                *slot = slot.saturating_sub(by);
            }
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
        let mut end = from;
        // A far match cuts the block. The level searches the bytes between two of them. Only [`optimal`] compares a far
        // match with the others.
        if self.sparse > 0 && self.passes == 0 {
            let (slots, sparse) = slots.split_at_mut(self.level_words());
            let mut sparse = Sparse::new(&mut sparse[..self.sparse], self.base, from);
            while let Some((start, length, distance)) = sparse.next(data, end) {
                end = (self.parse)(self, slots, known, &data[..start], end, offsets, store);
                if store.full() {
                    return end - from;
                }
                let bare = start == end;
                let value = match offsets.iter().position(|&last| last == distance) {
                    Some(i) if !bare => i + 1,
                    Some(i @ 1..) => i,
                    _ => distance + 3,
                } as u32;
                let length = length.min(MATCH_MAX);
                store.push(data, end, start - end, value, length);
                *offsets = next(offsets.map(|last| last as u32), value, bare).map(|last| last as usize);
                (self.gap, end) = (start, start + length);
            }
        }
        end = (self.parse)(self, slots, known, data, end, offsets, store);
        if store.full() {
            return end - from;
        }
        store.literals(&data[end..]);
        data.len() - from
    }
}

/// The last position of each hash of `KEY` bytes in at most `1 << SHORT` slots, and of each hash of 8 bytes in at most
/// `1 << LONG`. Without `LONG`, there is no second table. With `KNOWN`, an empty slot has the position of a dictionary.
struct Tables<'s, const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool> {
    slots: [&'s mut [u32]; 2],
    known: [&'s [u32]; 2],
    masks: [usize; 2],
}

impl<const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool> Tables<'_, KEY, SHORT, LONG, KNOWN> {
    /// Puts `at`, the position of `word`, in its slots, and gives the positions that they held.
    #[inline(always)]
    fn put(&mut self, word: u64, at: usize) -> [usize; 2] {
        let ([short, long], [mask, long_mask]) = (&mut self.slots, self.masks);
        let old = put::<KEY, SHORT, KNOWN>(short, self.known[0], mask, word, at);
        [
            old,
            if LONG > 0 {
                put::<8, LONG, KNOWN>(long, self.known[1], long_mask, word, at)
            } else {
                0
            },
        ]
    }
}

/// Puts `at` in the slot of the key of `KEY` bytes at the low end of `word`, and gives the position that it held.
#[inline(always)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a hash and a position have fewer than 32 bits"
)]
fn put<const KEY: u32, const BITS: u32, const KNOWN: bool>(
    slots: &mut [u32],
    known: &[u32],
    mask: usize,
    word: u64,
    at: usize,
) -> usize {
    let hash = ((word << (64 - 8 * KEY)).wrapping_mul(HASH) >> (64 - BITS)) as usize;
    let old = replace(&mut slots[hash & mask], at as u32);
    if KNOWN && old == 0 {
        return known[hash & (known.len() - 1)] as usize;
    }
    old as usize
}

/// The words at `at` and at the next byte, with one comparison for both.
#[inline(always)]
pub(super) fn pair(data: &[u8], at: usize) -> Option<(u64, u64)> {
    let last = data.len().checked_sub(9)?;
    if at > last {
        return None;
    }
    let bytes = data[at..].first_chunk::<9>()?;
    let [first @ .., _] = bytes;
    let [_, second @ ..] = bytes;
    Some((u64::from_le_bytes(*first), u64::from_le_bytes(*second)))
}

/// Whether the four bytes at `old`, or with `LONG` the eight, start `word`, the word at `at`, and `old` is before `at`.
/// A position past the last pair reads the last pair, so a distance that reaches before the data takes no branch of its
/// own.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the low half of a word")]
fn matches<const LONG: bool>(data: &[u8], old: usize, at: usize, word: u64) -> bool {
    let bytes = &data[old.min(data.len().saturating_sub(9))..];
    let equal = if LONG {
        bytes.first_chunk().map(|bytes| u64::from_le_bytes(*bytes)) == Some(word)
    } else {
        bytes.first_chunk().map(|bytes| u32::from_le_bytes(*bytes)) == Some(word as u32)
    };
    equal & (old < at)
}

/// The equal bytes at `old` and at `new`, which is after it. The first `KNOWN` are equal.
#[inline(always)]
pub(super) fn equal<const KNOWN: usize>(data: &[u8], old: usize, new: usize) -> usize {
    let new = &data[new.wrapping_add(KNOWN)..];
    let old = &data[old.wrapping_add(KNOWN)..][..new.len()];
    let mut length = 0usize;
    for (a, b) in old.as_chunks::<8>().0.iter().zip(new.as_chunks::<8>().0) {
        let differ = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*b);
        if differ != 0 {
            return length.wrapping_add((differ.trailing_zeros() / 8) as usize + KNOWN);
        }
        length = length.wrapping_add(8);
    }
    let rest = old[length..].iter().zip(&new[length..]);
    length + KNOWN + rest.take_while(|(a, b)| a == b).count()
}

/// The start and the end of the bytes of a match that one sequence holds. The tables can have each position before `past`. A
/// search there would find its own position, so the sequence ends at `past` or later.
#[inline(always)]
pub(super) fn fit(start: usize, end: usize, past: usize) -> (usize, usize) {
    if end - start <= MATCH_MAX {
        return (start, end);
    }
    cold_path();
    let start = start.max(past.saturating_sub(MATCH_MAX));
    (start, start + MATCH_MAX)
}

/// Parses as [`Parse`] states, with a table of one position for each hash of `KEY` bytes. With `LONG`, a second table has
/// the hashes of 8 bytes, and its matches go first. The search looks only at the last two distances. With `KNOWN`, there
/// can be a dictionary.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn fast<const KEY: u32, const SHORT: u32, const LONG: u32, const KNOWN: bool>(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let (short, long) = slots[..search.level_words()].split_at_mut(search.slots[0]);
    let masks = [short.len() - 1, if LONG > 0 { long.len() - 1 } else { 0 }];
    let mut tables = Tables::<KEY, SHORT, LONG, KNOWN> {
        slots: [short, long],
        known: known.map_or([&[0]; 2], |Known { search, slots }| {
            slots.split_at(search.slots[0]).into()
        }),
        masks,
    };
    for at in (search.gap..from).step_by(search.stride) {
        if let Some((word, _)) = pair(data, at) {
            tables.put(word, at);
        }
    }
    let [mut near, mut far, _] = *offsets;
    // An empty slot holds the position 0, so the search of a frame starts after it.
    let (mut anchor, mut at) = (from, from.max(2));
    // The search looks at two adjacent positions for each turn, and at the last distance once. The step to the next
    // two grows the longer it finds no match.
    'search: while let Some((mut first, mut second)) = pair(data, at) {
        if store.full() {
            break;
        }
        let old = at.wrapping_sub(far);
        if at == anchor && matches::<false>(data, old, at, first) {
            // Without a literal, the offset value 1 is the second last distance.
            let length = equal::<4>(data, old, at).min(MATCH_MAX);
            (near, far) = (far, near);
            tables.put(first, at);
            store.push(data, at, 0, 1, length);
            at += length;
            anchor = at;
            continue;
        }
        let mut step = search.step;
        let mut ahead = at.wrapping_add(step);
        let mut grow = at.wrapping_add(128);
        let (mut new, mut old) = loop {
            let Some((third, fourth)) = pair(data, ahead) else {
                break 'search;
            };
            let after = at.wrapping_add(1);
            // Each lookup puts the new position in the slot.
            let [old, old_long] = tables.put(first, at);
            let [old_after, old_after_long] = tables.put(second, after);
            let repeat = ahead.wrapping_sub(near);
            let found = if matches::<false>(data, repeat, ahead, third) {
                (ahead, repeat)
            } else if LONG > 0 && matches::<true>(data, old_long, at, first) {
                (at, old_long)
            } else if LONG > 0 && matches::<true>(data, old_after_long, after, second) {
                // `ahead - step` is `at`. As `after`, the position would take a register in each turn.
                (ahead.wrapping_sub(step).wrapping_add(1), old_after_long)
            } else if matches::<false>(data, old, at, first) {
                (at, old)
            } else if matches::<false>(data, old_after, after, second) {
                (ahead.wrapping_sub(step).wrapping_add(1), old_after)
            } else {
                (at, first, second) = (ahead, third, fourth);
                if ahead >= grow {
                    cold_path();
                    step = step.wrapping_add(1);
                    grow = grow.wrapping_add(128);
                }
                ahead = ahead.wrapping_add(step);
                continue;
            };
            // A match skips its positions, so the next two go into the table here.
            tables.put(third, ahead);
            tables.put(fourth, ahead.wrapping_add(1));
            break found;
        };
        let end = new + equal::<4>(data, old, new);
        let repeat = new - old == near && new > anchor;
        // The offset value 1 is the last distance only after a literal.
        let literals = data[anchor + usize::from(repeat)..new].iter().rev();
        let back = literals
            .zip(data[..old].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        (new, old) = (new - back, old - back);
        at = end.min(new + MATCH_MAX);
        let value = if repeat {
            1
        } else {
            (far, near) = (near, new - old);
            near as u32 + 3
        };
        store.push(data, anchor, new - anchor, value, at - new);
        anchor = at;
        if let Some((word, next)) = pair(data, at - 2) {
            tables.put(word, at - 2);
            if LONG > 0 {
                tables.put(next, at - 1);
            }
        }
    }
    *offsets = [near, far, 0];
    anchor
}
