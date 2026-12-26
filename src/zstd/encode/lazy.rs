//! The lazy parse: before a match goes out, the search looks for a better one at the next positions.

use super::parse::{HASH, Search, Store, equal, pair};
use super::sequences::MATCH_MAX;
use crate::cache::{LINE_WORDS, prefetch};

/// The bits of a hash that an entry has below its position.
pub(super) const TAG_BITS: u32 = 8;
const TAG: u32 = (1 << TAG_BITS) - 1;

/// The entries of a row, the newest first, and the tag of the key that the search looks for.
type Entries<const WAYS: usize> = ([u32; WAYS], u32);

/// The last `WAYS` positions of the keys of each row. An entry has the position above its tag, more bits of the hash, so
/// the search reads the data of almost no other key.
struct Table<'s, const WAYS: usize> {
    rows: &'s mut [[u32; WAYS]],
    /// The bits of a word above the key.
    above: u32,
    /// The bits of a hash below the row and the tag.
    below: u32,
}

impl<'s, const WAYS: usize> Table<'s, WAYS> {
    /// The table of the keys of `bytes` bytes.
    fn new(slots: &'s mut [u32], bytes: u32) -> Self {
        let rows = slots.as_chunks_mut().0;
        let below = u64::BITS - TAG_BITS - rows.len().ilog2();
        Self {
            rows,
            above: 64 - 8 * bytes,
            below,
        }
    }

    /// The row and the tag of the key at the low end of `word`.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the tag is in the low bits")]
    fn place(&self, word: u64) -> (usize, u32) {
        let hash = word
            .wrapping_shl(self.above)
            .wrapping_mul(HASH)
            .wrapping_shr(self.below);
        ((hash >> TAG_BITS) as usize, hash as u32 & TAG)
    }

    /// Starts the load of the row of `word`.
    #[inline(always)]
    fn prefetch(&self, word: u64) {
        let row = &self.rows[self.place(word).0];
        row.iter().step_by(LINE_WORDS).for_each(prefetch);
    }

    /// Enters `at`, the position of `word`. Gives the entries before it.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a position has fewer than 24 bits")]
    fn enter(&mut self, word: u64, at: usize) -> Entries<WAYS> {
        let (row, tag) = self.place(word);
        let row = &mut self.rows[row];
        let old = *row;
        row[1..].copy_from_slice(&old[..WAYS - 1]);
        row[0] = (at as u32) << TAG_BITS | tag;
        (old, tag)
    }
}

/// Whether an entry has the tag.
#[inline(always)]
fn tagged<const WAYS: usize>((entries, tag): &Entries<WAYS>) -> bool {
    entries
        .iter()
        .fold(false, |tagged, entry| tagged | ((entry ^ tag) & TAG == 0))
}

/// The word at `at`.
#[inline(always)]
fn load(data: &[u8], at: usize) -> Option<u64> {
    pair(data, at).map(|(word, _)| word)
}

/// The words of tables that the 2 MiB of an L2 cache of a server cannot hold.
const FAR_WORDS: usize = 1 << 19;

/// The tables of the short keys and of the keys of eight bytes.
struct Tables<'s, const SHORT: usize, const LONG: usize> {
    short: Table<'s, SHORT>,
    long: Table<'s, LONG>,
    /// Whether the tables have [`FAR_WORDS`], so the load of a row starts eight positions early. In small tables, the
    /// second hash takes more time than it saves.
    far: bool,
}

impl<const SHORT: usize, const LONG: usize> Tables<'_, SHORT, LONG> {
    /// Enters `at`. Gives the word there, and the entries of its keys. The last 8 positions have no word.
    #[inline(always)]
    fn enter(&mut self, data: &[u8], at: usize) -> Option<(u64, Entries<SHORT>, Entries<LONG>)> {
        let word = load(data, at)?;
        if LONG > 2
            && self.far
            && let Some(ahead) = load(data, at.wrapping_add(8))
        {
            self.short.prefetch(ahead);
            self.long.prefetch(ahead);
        }
        Some((word, self.short.enter(word, at), self.long.enter(word, at)))
    }
}

/// A match that the parse can take. Without one, all fields are zero.
#[derive(Clone, Copy, Default)]
struct Match {
    start: usize,
    length: usize,
    distance: usize,
    value: usize,
}

/// Twice the bits that a match saves: four for each byte, less the extra bits of its offset value.
#[inline(always)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "a window bounds both"
)]
fn gain(length: usize, value: usize) -> i32 {
    (length as i32)
        .wrapping_mul(8)
        .wrapping_sub(2 * (value as u32 | 1).ilog2() as i32)
}

/// What a match must save more for each position that it starts later.
const LATER: i32 = 3;

/// Parses as [`Parse`](super::parse::Parse) states, with a table of the last `SHORT` positions of each short key, and of
/// the last `LONG` positions of each key of eight bytes. A match goes out when the `search.step` positions after it give
/// no better one.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
pub(super) fn lazy<const SHORT: usize, const LONG: usize>(
    search: Search,
    slots: &mut [u32],
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let (short, long) = slots[..search.words()].split_at_mut(search.slots[0]);
    let mut tables = Tables::<SHORT, LONG> {
        short: Table::new(short, search.key),
        long: Table::new(long, 8),
        far: search.words() >= FAR_WORDS,
    };
    let [mut near, mut far, mut third] = *offsets;
    // An empty entry has the position 0, so the search of a frame starts after it.
    let (mut anchor, mut at) = (from, from.max(1));
    while store.count < store.sequences.len() {
        // The match to take, what a better one must exceed, and the positions that can still give one. The first match
        // can lose bits by the count of `gain`, because the literals of binary data take more than four for each byte.
        let (mut best, mut need, mut left) = (Match::default(), -8, 0usize);
        while let Some((word, shorts, longs)) = tables.enter(data, at) {
            let mut better = false;
            // Without a literal, the offset values count from the second last distance.
            let repeats = if at == anchor {
                [far, third, 0]
            } else {
                [near, far, third]
            };
            let again = |back: usize| {
                let old = at.checked_sub(back).and_then(|old| load(data, old));
                old.is_some_and(|old| old as u32 == word as u32) & (back > 0)
            };
            if again(repeats[0]) | again(repeats[1]) | again(repeats[2]) {
                for (i, distance) in repeats.into_iter().enumerate() {
                    if again(distance) {
                        let length = equal::<4>(data, at - distance, at);
                        let gain = gain(length, i + 1);
                        if gain > need {
                            (need, better) = (gain, true);
                            best = Match {
                                start: at,
                                length,
                                distance,
                                value: i + 1,
                            };
                        }
                    }
                }
            }
            // The longest match, and the nearest of two: a length above a position.
            let mut found = 0u64;
            if tagged(&longs) {
                for entry in longs.0 {
                    let old = (entry >> TAG_BITS) as usize;
                    if load(data, old) == Some(word) {
                        found = found.max((equal::<4>(data, old, at) as u64) << 32 | old as u64);
                    }
                }
            }
            // A match below eight bytes is not better than one of ten.
            if found == 0 && best.length < 10 && tagged(&shorts) {
                for entry in shorts.0 {
                    let old = entry >> TAG_BITS;
                    let differ = load(data, old as usize).unwrap_or(0) ^ word;
                    found = found.max(u64::from(differ.trailing_zeros() / 8) << 32 | u64::from(old));
                }
            }
            let (length, distance) = ((found >> 32) as usize, at.wrapping_sub(found as u32 as usize));
            if length >= 4 {
                let value = distance.wrapping_add(3);
                let gain = gain(length, value);
                if gain > need {
                    (need, better) = (gain, true);
                    best = Match {
                        start: at,
                        length,
                        distance,
                        value,
                    };
                }
            }
            left = if better { search.step } else { left.wrapping_sub(1) };
            if best.length > 0 {
                need = need.wrapping_add(LATER);
                at = at.wrapping_add(1);
                if left == 0 {
                    break;
                }
            } else {
                at = at.wrapping_add((at.wrapping_sub(anchor) >> 8).wrapping_add(1));
            }
        }
        let Match {
            mut start,
            mut length,
            distance,
            value,
        } = best;
        if length == 0 {
            break;
        }
        if value > 3 {
            // The bytes before a new match can be equal too.
            let before = data[anchor..start]
                .iter()
                .rev()
                .zip(data[..start - distance].iter().rev());
            let back = before.take_while(|(a, b)| a == b).count();
            (start, length) = (start - back, length + back);
        }
        length = length.min(MATCH_MAX);
        store.push(data, anchor, start - anchor, value as u32, length);
        match value + usize::from(start == anchor) {
            1 => {}
            2 => (near, far) = (far, near),
            _ => (near, far, third) = (distance, near, far),
        }
        // Each of the next eight positions goes into the tables, and then each fourth.
        let dense = at + 8;
        anchor = start + length;
        while at < anchor && tables.enter(data, at).is_some() {
            at += if at < dense { 1 } else { 4 };
        }
        at = anchor;
    }
    *offsets = [near, far, third];
    if store.count == store.sequences.len() {
        return anchor - from;
    }
    store.literals(&data[anchor..]);
    data.len() - from
}
