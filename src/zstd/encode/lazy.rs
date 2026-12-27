//! The lazy parse: before a match goes out, the search looks for a better one at the next positions.

use super::parse::{HASH, Known, Search, Store, equal, fit, pair};
use crate::cache::{LINE_WORDS, prefetch};
use core::ops::Deref;

/// The bits of a hash that an entry has below its position.
pub(super) const TAG: u32 = 8;

/// The entries of a row, the newest first, and the tag of the key that the search looks for.
pub(super) type Entries<const WAYS: usize> = ([u32; WAYS], u32);

/// The last `WAYS` positions of the keys of each row. An entry has the position above its tag, `BITS` more bits of the
/// hash, so the search reads the data of almost no other key.
pub(super) struct Table<R, const WAYS: usize, const BITS: u32 = TAG> {
    rows: R,
    /// The bits of a word above the key.
    above: u32,
    /// The bits of a hash below the row and the tag.
    below: u32,
}

impl<R: Deref<Target = [[u32; WAYS]]>, const WAYS: usize, const BITS: u32> Table<R, WAYS, BITS> {
    /// The table of the keys of `bytes` bytes.
    pub(super) fn new(rows: R, bytes: u32) -> Self {
        let below = u64::BITS - BITS - rows.len().ilog2();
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
        ((hash >> BITS) as usize, hash as u32 & ((1 << BITS) - 1))
    }

    /// Starts the load of the row of `word`.
    #[inline(always)]
    pub(super) fn prefetch(&self, word: u64) {
        let row = &self.rows[self.place(word).0];
        row.iter().step_by(LINE_WORDS).for_each(prefetch);
    }

    /// The entries of the key of `word`.
    pub(super) fn peek(&self, word: u64) -> Entries<WAYS> {
        let (row, tag) = self.place(word);
        (self.rows[row], tag)
    }
}

impl<const WAYS: usize, const BITS: u32> Table<&mut [[u32; WAYS]], WAYS, BITS> {
    /// Enters `at`, the position of `word`. Gives the entries before it.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "an entry has the low bits of a position")]
    pub(super) fn enter(&mut self, word: u64, at: usize) -> Entries<WAYS> {
        let (row, tag) = self.place(word);
        let row = &mut self.rows[row];
        let old = *row;
        row[1..].copy_from_slice(&old[..WAYS - 1]);
        row[0] = (at as u32) << BITS | tag;
        (old, tag)
    }
}

/// Whether an entry has the tag.
#[inline(always)]
fn tagged<const WAYS: usize>((entries, tag): &Entries<WAYS>) -> bool {
    entries
        .iter()
        .fold(false, |tagged, entry| tagged | ((entry ^ tag) % (1 << TAG) == 0))
}

/// The word at `at`.
#[inline(always)]
fn load(data: &[u8], at: usize) -> Option<u64> {
    pair(data, at).map(|(word, _)| word)
}

/// The words of tables that the 2 MiB of an L2 cache of a server cannot hold.
const FAR_WORDS: usize = 1 << 19;

/// Puts the entries of a dictionary in the empty places of a row. The newest ones go to the end, which fills last.
#[inline(always)]
fn fill<const WAYS: usize>((entries, tag): &mut Entries<WAYS>, (known, known_tag): Entries<WAYS>) {
    for (entry, known) in entries.iter_mut().zip(known.into_iter().rev()) {
        // An equal tag becomes the tag of the row.
        let known = known ^ known_tag ^ *tag;
        *entry = if *entry == 0 { known } else { *entry };
    }
}

/// A table of a dictionary, which does not change.
type Fixed<'s, const WAYS: usize> = Table<&'s [[u32; WAYS]], WAYS>;

/// The tables of the short keys and of the keys of eight bytes, and those of a dictionary.
struct Tables<'s, const SHORT: usize, const LONG: usize> {
    short: Table<&'s mut [[u32; SHORT]], SHORT>,
    long: Table<&'s mut [[u32; LONG]], LONG>,
    known: Option<(Fixed<'s, SHORT>, Fixed<'s, LONG>)>,
    /// The position in the data that the entries count from.
    origin: usize,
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
        let at = at.wrapping_sub(self.origin);
        let (mut shorts, mut longs) = (self.short.enter(word, at), self.long.enter(word, at));
        if let Some((short, long)) = &self.known {
            fill(&mut shorts, short.peek(word));
            fill(&mut longs, long.peek(word));
        }
        Some((word, shorts, longs))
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
/// no better one. With `MORE`, there can be a dictionary, and the window can be larger than an entry can hold. So the
/// entries count from `search.origin`.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
pub(super) fn lazy<const SHORT: usize, const LONG: usize, const MORE: bool>(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let origin = if MORE { search.origin } else { 0 };
    let (short, long) = slots[..search.level_words()].split_at_mut(search.slots[0]);
    let mut tables = Tables::<SHORT, LONG> {
        short: Table::new(short.as_chunks_mut().0, search.key),
        long: Table::new(long.as_chunks_mut().0, 8),
        known: known.filter(|_| MORE).map(|Known { search, slots }| {
            let (short, long) = slots.split_at(search.slots[0]);
            (
                Table::new(short.as_chunks().0, search.key),
                Table::new(long.as_chunks().0, 8),
            )
        }),
        origin,
        far: search.level_words() >= FAR_WORDS,
    };
    // The positions of a far match are not in the tables. Some of them find most of the later matches.
    for at in (search.gap..from).step_by(search.stride) {
        tables.enter(data, at);
    }
    let known = &data[origin..];
    let [mut near, mut far, mut third] = *offsets;
    // An empty entry has the position 0, so the search of a frame starts after it.
    let (mut anchor, mut at) = (from, from.max(1));
    while !store.full() {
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
            let here = at.wrapping_sub(origin);
            let mut found = 0u64;
            if tagged(&longs) {
                for entry in longs.0 {
                    let old = (entry >> TAG) as usize;
                    if load(known, old) == Some(word) {
                        found = found.max((equal::<4>(known, old, here) as u64) << 32 | old as u64);
                    }
                }
            }
            // A match below eight bytes is not better than one of ten.
            if found == 0 && best.length < 10 && tagged(&shorts) {
                for entry in shorts.0 {
                    let old = entry >> TAG;
                    let differ = load(known, old as usize).unwrap_or(0) ^ word;
                    found = found.max(u64::from(differ.trailing_zeros() / 8) << 32 | u64::from(old));
                }
            }
            let (length, distance) = ((found >> 32) as usize, here.wrapping_sub(found as u32 as usize));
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
        // Each position in the tables is before the search, so a match has a distance.
        assert!((1..=start).contains(&distance));
        if value > 3 {
            // The bytes before a new match can be equal too.
            let before = data[anchor..start]
                .iter()
                .rev()
                .zip(data[..start - distance].iter().rev());
            let back = before.take_while(|(a, b)| a == b).count();
            (start, length) = (start - back, length + back);
        }
        let (start, end) = fit(start, start + length, at);
        store.push(data, anchor, start - anchor, value as u32, end - start);
        match value + usize::from(start == anchor) {
            1 => {}
            2 => (near, far) = (far, near),
            _ => (near, far, third) = (distance, near, far),
        }
        // Each of the next eight positions goes into the tables, and then each fourth.
        let dense = at + 8;
        anchor = end;
        while at < anchor && tables.enter(data, at).is_some() {
            at += if at < dense { 1 } else { 4 };
        }
        at = anchor;
    }
    *offsets = [near, far, third];
    anchor
}
