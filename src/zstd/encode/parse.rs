//! The match search: it turns the bytes of a block into sequences and literals.

use super::least;
use super::sequences::{MATCH_MAX, Sequence, sequence};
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
    pub(super) fn literals(&mut self, literals: &[u8]) {
        let end = self.filled + literals.len();
        self.literals[self.filled..end].copy_from_slice(literals);
        self.filled = end;
    }

    /// Adds the sequence of the `literals` bytes of `data` at `from`, and of a match of `length` bytes after them.
    #[inline(always)]
    fn push(&mut self, data: &[u8], from: usize, literals: usize, value: u32, length: usize) {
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

/// Parses a block. See [`fast`].
type Parse = fn(Search, &mut [u32], &[u8], usize, &mut [usize; 2], &mut Store<'_>) -> usize;

/// How a frame is searched.
#[derive(Clone, Copy, Debug)]
pub(super) struct Search {
    pub(super) parse: Parse,
    /// The slots of the short keys, and of the long keys.
    slots: [usize; 2],
    /// The distance between the first two pairs of positions after a match.
    step: usize,
}

impl Search {
    /// The search of `level` for a frame in which a match reaches at most `reach` bytes back. A long key finds fewer
    /// matches, but each saves more. A small table takes less time to clear.
    pub(super) const fn new(level: i32, reach: u64) -> Self {
        let bits = u64::BITS - (reach.saturating_sub(1) | 0x3ff).leading_zeros();
        let reach = 1 << bits;
        let step = if level < 0 {
            1 + level.unsigned_abs() as usize
        } else {
            2
        };
        match (level, bits) {
            (3, ..=14) => Self::with::<4, 13, 13>(reach / 2, step),
            (3, _) => Self::with::<5, 16, 17>(reach / 2, step),
            (_, ..=14) => Self::with::<5, 14, 0>(reach, step),
            (2, _) => Self::with::<6, 16, 0>(reach, step),
            (_, ..=18) => Self::with::<6, 14, 0>(reach, step),
            _ => Self::with::<7, 14, 0>(reach, step),
        }
    }

    /// The search with [`fast`] in at most `slots` slots for each table.
    const fn with<const KEY: u32, const SHORT: u32, const LONG: u32>(slots: usize, step: usize) -> Self {
        Self {
            parse: fast::<KEY, SHORT, LONG>,
            slots: [
                least(slots, 1 << SHORT),
                if LONG > 0 { least(slots, 1 << LONG) } else { 0 },
            ],
            step,
        }
    }

    /// The words of the tables.
    pub(super) const fn words(self) -> usize {
        self.slots[0] + self.slots[1]
    }

    /// Clears the slots for a new frame.
    pub(super) fn clear(self, slots: &mut [u32]) {
        slots[..self.words()].fill(0);
    }

    /// Moves the start of the data `by` bytes on. A position before it becomes the start, which is as far back as a
    /// match can reach.
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    pub(super) fn advance(self, slots: &mut [u32], by: usize) {
        for slot in &mut slots[..self.words()] {
            *slot = slot.saturating_sub(by as u32);
        }
    }
}

/// The last position of each hash of `KEY` bytes in at most `1 << SHORT` slots, and of each hash of 8 bytes in at most
/// `1 << LONG`. Without `LONG`, there is no second table.
struct Tables<'s, const KEY: u32, const SHORT: u32, const LONG: u32> {
    slots: [&'s mut [u32]; 2],
    masks: [usize; 2],
}

impl<const KEY: u32, const SHORT: u32, const LONG: u32> Tables<'_, KEY, SHORT, LONG> {
    /// Puts `at`, the position of `word`, in its slots, and gives the positions that they held.
    #[inline(always)]
    fn put(&mut self, word: u64, at: usize) -> [usize; 2] {
        let ([short, long], [mask, long_mask]) = (&mut self.slots, self.masks);
        let old = put::<KEY, SHORT>(short, mask, word, at);
        [
            old,
            if LONG > 0 {
                put::<8, LONG>(long, long_mask, word, at)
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
fn put<const KEY: u32, const BITS: u32>(slots: &mut [u32], mask: usize, word: u64, at: usize) -> usize {
    let hash = (word << (64 - 8 * KEY)).wrapping_mul(0x9e37_79b1_85eb_ca87);
    replace(&mut slots[(hash >> (64 - BITS)) as usize & mask], at as u32) as usize
}

/// The words at `at` and at the next byte, with one comparison for both.
#[inline(always)]
fn pair(data: &[u8], at: usize) -> Option<(u64, u64)> {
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

/// The equal bytes at `old` and at `new`, which is after it. The first four are equal.
#[inline(always)]
fn equal(data: &[u8], old: usize, new: usize) -> usize {
    let new = &data[new.wrapping_add(4)..];
    let old = &data[old.wrapping_add(4)..][..new.len()];
    let mut length = 0usize;
    for (a, b) in old.as_chunks::<8>().0.iter().zip(new.as_chunks::<8>().0) {
        let differ = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*b);
        if differ != 0 {
            return length.wrapping_add((differ.trailing_zeros() / 8) as usize + 4);
        }
        length = length.wrapping_add(8);
    }
    let rest = old[length..].iter().zip(&new[length..]);
    length + 4 + rest.take_while(|(a, b)| a == b).count()
}

/// Parses `data` from `from` on with a table of one position for each hash of `KEY` bytes. With `LONG`, a second table
/// has the hashes of 8 bytes, and its matches go first. The bytes before `from` are the history that a match can reach.
/// Each entry is a position in `data`. `offsets` holds the last two distances. Gives the end of the parsed bytes, which
/// is before the end of `data` only when the store is full.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn fast<const KEY: u32, const SHORT: u32, const LONG: u32>(
    search: Search,
    slots: &mut [u32],
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 2],
    store: &mut Store<'_>,
) -> usize {
    let (short, long) = slots[..search.words()].split_at_mut(search.slots[0]);
    let masks = [short.len() - 1, if LONG > 0 { long.len() - 1 } else { 0 }];
    let mut tables = Tables::<KEY, SHORT, LONG> {
        slots: [short, long],
        masks,
    };
    let [mut near, mut far] = *offsets;
    // An empty slot holds the position 0, so the search of a frame starts after it.
    let (mut anchor, mut at) = (from, from.max(2));
    // The search looks at two adjacent positions for each turn, and at the last distance once. The step to the next
    // two grows the longer it finds no match.
    'search: while let Some((mut first, mut second)) = pair(data, at) {
        if store.count == store.sequences.len() {
            *offsets = [near, far];
            return anchor - from;
        }
        let old = at.wrapping_sub(far);
        if at == anchor && matches::<false>(data, old, at, first) {
            // Without a literal, the offset value 1 is the second last distance.
            let length = equal(data, old, at).min(MATCH_MAX);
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
        let end = new + equal(data, old, new);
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
    store.literals(&data[anchor..]);
    *offsets = [near, far];
    data.len() - from
}
