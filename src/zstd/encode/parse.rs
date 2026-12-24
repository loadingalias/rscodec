//! The match search: it turns the bytes of a block into sequences and literals.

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

/// The logarithm of the most slots of the fast search.
pub(super) const SLOTS_BITS: u32 = 14;

/// How the fast search looks up its positions: the bytes of a key, and the logarithm of the slots.
#[derive(Clone, Copy, Debug)]
pub(super) struct Search {
    key: u32,
    log: u32,
}

impl Search {
    /// The search for a frame in which a match reaches at most `reach` bytes back. A long key finds fewer matches, but
    /// each saves more. A small table takes less time to clear.
    pub(super) const fn new(reach: u64) -> Self {
        let bits = u64::BITS - reach.saturating_sub(1).leading_zeros();
        let key = match bits {
            0..=14 => 5,
            15..=18 => 6,
            _ => 7,
        };
        let log = if bits < 10 { 10 } else { bits };
        Self {
            key,
            log: if log < SLOTS_BITS { log } else { SLOTS_BITS },
        }
    }

    /// Clears the slots for a new frame.
    pub(super) fn clear(self, slots: &mut [u32]) {
        slots[..1 << self.log].fill(0);
    }

    /// Moves the start of the data `by` bytes on. A position before it becomes the start, which is as far back as a
    /// match can reach.
    #[expect(clippy::cast_possible_truncation, reason = "a block has fewer than 2^32 bytes")]
    pub(super) fn advance(self, slots: &mut [u32], by: usize) {
        for slot in &mut slots[..1 << self.log] {
            *slot = slot.saturating_sub(by as u32);
        }
    }

    /// Parses `data` from `from` on, and gives the end of the parsed bytes. See [`fast`].
    pub(super) fn parse(
        self,
        slots: &mut [u32],
        data: &[u8],
        from: usize,
        offsets: &mut [usize; 2],
        store: &mut Store<'_>,
    ) -> usize {
        let slots = &mut slots[..1 << self.log];
        match self.key {
            5 => fast::<5>(slots, data, from, offsets, store),
            6 => fast::<6>(slots, data, from, offsets, store),
            _ => fast::<7>(slots, data, from, offsets, store),
        }
    }
}

/// The slot of the key of `KEY` bytes at the low end of `word`, in a table of `mask + 1` slots.
#[inline(always)]
const fn slot<const KEY: u32>(word: u64, mask: usize) -> usize {
    let hash = (word << (64 - 8 * KEY)).wrapping_mul(0x9e37_79b1_85eb_ca87);
    (hash >> (64 - SLOTS_BITS)) as usize & mask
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

/// Whether the four bytes at `old` are the low half of `word`, the word at `at`, and `old` is before `at`. A position
/// past the last pair reads the last pair, so a distance that reaches before the data takes no branch of its own.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the low half of a word")]
fn matches(data: &[u8], old: usize, at: usize, word: u64) -> bool {
    let last = data.len().saturating_sub(9);
    let four = data[old.min(last)..]
        .first_chunk()
        .map(|four| u32::from_le_bytes(*four));
    (four == Some(word as u32)) & (old < at)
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

/// Parses `data` from `from` on with a table of one position for each hash of `KEY` bytes. The bytes before `from` are
/// the history that a match can reach. Each entry is a position in `data`. `offsets` holds the last two distances.
/// Gives the end of the parsed bytes, which is before the end of `data` only when the store is full.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a window and a block have fewer than 2^32 bytes"
)]
pub(super) fn fast<const KEY: u32>(
    slots: &mut [u32],
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 2],
    store: &mut Store<'_>,
) -> usize {
    let mask = slots.len() - 1;
    let [mut near, mut far] = *offsets;
    // An empty slot holds the position 0, so the search of a frame starts after it.
    let (mut anchor, mut at) = (from, from.max(2));
    // The search looks at two adjacent positions for each turn, and at the last distance once. The step to the next
    // two grows the longer it finds no match.
    'search: while let Some((mut first, mut second)) = pair(data, at) {
        if store.count == store.sequences.len() {
            *offsets = [near, far];
            return anchor;
        }
        let old = at.wrapping_sub(far);
        if at == anchor && matches(data, old, at, first) {
            // Without a literal, the offset value 1 is the second last distance.
            let length = equal(data, old, at).min(MATCH_MAX);
            (near, far) = (far, near);
            slots[slot::<KEY>(first, mask)] = at as u32;
            store.push(data, at, 0, 1, length);
            at += length;
            anchor = at;
            continue;
        }
        let mut step = 2usize;
        let mut ahead = at.wrapping_add(2);
        let mut grow = at.wrapping_add(128);
        let (mut new, mut old) = loop {
            let Some((third, fourth)) = pair(data, ahead) else {
                break 'search;
            };
            let after = at.wrapping_add(1);
            // Each lookup puts the new position in the slot.
            let old = replace(&mut slots[slot::<KEY>(first, mask)], at as u32) as usize;
            let old_after = replace(&mut slots[slot::<KEY>(second, mask)], after as u32) as usize;
            let repeat = ahead.wrapping_sub(near);
            let found = if matches(data, repeat, ahead, third) {
                (ahead, repeat)
            } else if matches(data, old, at, first) {
                (at, old)
            } else if matches(data, old_after, after, second) {
                (after, old_after)
            } else {
                (at, first, second) = (ahead, third, fourth);
                ahead = ahead.wrapping_add(step);
                if ahead >= grow {
                    cold_path();
                    step = step.wrapping_add(1);
                    grow = grow.wrapping_add(128);
                }
                continue;
            };
            // A match skips its positions, so the next two go into the table here.
            slots[slot::<KEY>(third, mask)] = ahead as u32;
            slots[slot::<KEY>(fourth, mask)] = ahead.wrapping_add(1) as u32;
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
        if let Some((word, _)) = pair(data, at - 2) {
            slots[slot::<KEY>(word, mask)] = (at - 2) as u32;
        }
    }
    store.literals(&data[anchor..]);
    *offsets = [near, far];
    data.len()
}
