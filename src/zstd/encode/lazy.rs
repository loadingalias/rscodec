//! The lazy parse: before a match goes out, the search looks for a better one at the next positions.

use super::parse::{HASH, Known, Search, Store, equal, fit, pair};
use crate::cache::{LINE_WORDS, prefetch};
use core::hint::select_unpredictable;
use core::ops::Deref;

/// The bits of a hash that an entry has above its number.
pub(super) const TAG: u32 = 8;

/// The entries of a row, the newest first, and the tag of the key that the search looks for.
pub(super) type Entries<const WAYS: usize> = ([u32; WAYS], u32);

/// The last `WAYS` positions of the keys of each row. An entry has the number of its position below its tag, `BITS` more
/// bits of the hash, so the search reads the data of almost no other key.
pub(super) struct Table<R, const WAYS: usize, const BITS: u32 = TAG> {
    rows: R,
    /// The bits of a product below the row and the tag.
    below: u32,
}

impl<R: Deref<Target = [[u32; WAYS]]>, const WAYS: usize, const BITS: u32> Table<R, WAYS, BITS> {
    /// The table of the keys of `bytes` bytes.
    pub(super) fn new(rows: R, bytes: u32) -> Self {
        let below = 8 * bytes - BITS - rows.len().ilog2();
        Self { rows, below }
    }

    /// The row and the tag of a key, from the [product](HASH) of its word. The low bits of a product come only from the low
    /// bits of the word, so one product serves the keys of each length.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the tag is in the low bits of the hash")]
    fn place(&self, product: u64) -> (usize, u32) {
        let hash = product.wrapping_shr(self.below);
        let row = (hash >> BITS) as usize & self.rows.len().wrapping_sub(1);
        (row, (hash as u32) << (u32::BITS - BITS))
    }

    /// Starts the load of the row of a product.
    #[inline(always)]
    pub(super) fn prefetch(&self, product: u64) {
        let row = &self.rows[self.place(product).0];
        row.iter().step_by(LINE_WORDS).for_each(prefetch);
    }

    /// The entries of the key of a product.
    pub(super) fn peek(&self, product: u64) -> Entries<WAYS> {
        let (row, tag) = self.place(product);
        (self.rows[row], tag)
    }
}

impl<const WAYS: usize, const BITS: u32> Table<&mut [[u32; WAYS]], WAYS, BITS> {
    /// Enters `number`, which has no bit of a tag, for the word of a product. Gives the entries before it.
    #[inline(always)]
    pub(super) fn enter(&mut self, product: u64, number: u32) -> Entries<WAYS> {
        let (row, tag) = self.place(product);
        let row = &mut self.rows[row];
        let old = *row;
        row.copy_within(..WAYS - 1, 1);
        row[0] = tag | number;
        (old, tag)
    }
}

/// In a row of more entries, a loop over the [`hits`] of a long key takes less time than a look at all [`places`].
const MANY: usize = 4;

/// What an equal tag gives above the number of an entry. As a signed number, no other tag gives more.
const SAME: u32 = u32::MAX >> 1 & !(u32::MAX >> TAG);

/// The places of the entries that have the tag and at least the number `first`, from that number on.
#[inline(always)]
#[expect(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "the comparison is one of signed numbers"
)]
fn hits<const WAYS: usize>((entries, tag): Entries<WAYS>, first: u32) -> impl Iterator<Item = u32> {
    let (tag, first) = (tag ^ SAME, (first | SAME) as i32);
    let mask = |entries: &[u32]| {
        let mut mask = 0u32;
        for (i, entry) in entries.iter().enumerate() {
            mask |= u32::from((entry ^ tag) as i32 >= first) << i;
        }
        mask
    };
    // For 32 entries in one mask, the compiler loads each entry by itself.
    let (new, old) = entries.split_at(WAYS.min(16));
    let mut hits = mask(new) | mask(old) << 16;
    core::iter::from_fn(move || {
        let i = hits.trailing_zeros() as usize;
        hits &= hits.wrapping_sub(1);
        entries.get(i).map(|entry| (entry ^ tag).wrapping_sub(first as u32))
    })
}

/// The places of the entries that have the tag and at least the number `first`, from that number on. Each other entry gives
/// the place 0. Without such an entry, there is no place.
#[inline(always)]
#[expect(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "the comparison is one of signed numbers"
)]
fn places<const WAYS: usize>((entries, tag): Entries<WAYS>, first: u32) -> Option<[u32; WAYS]> {
    let (tag, first) = (tag ^ SAME, (first | SAME) as i32);
    let entries = entries.map(|entry| (entry ^ tag) as i32);
    let any = if cfg!(target_arch = "x86_64") && WAYS <= MANY {
        // From so few comparisons, the compiler would make a branch for each entry, not vector code.
        entries.iter().fold(i32::MIN, |most, &entry| most.max(entry)) >= first
    } else {
        entries.iter().fold(false, |any, &entry| any | (entry >= first))
    };
    any.then(|| entries.map(|entry| select_unpredictable(entry >= first, entry.wrapping_sub(first) as u32, 0)))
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
    /// The position in the data that the entries count from, modulo the size of the address space.
    origin: usize,
    /// Whether the tables have [`FAR_WORDS`], so the load of a row starts eight positions early. In small tables, the
    /// second hash takes more time than it saves.
    far: bool,
}

impl<'s, const SHORT: usize, const LONG: usize> Tables<'s, SHORT, LONG> {
    #[inline(always)]
    fn new<const MORE: bool>(search: &Search, slots: &'s mut [u32], known: Option<Known<'s>>) -> Self {
        let (short, long) = slots[..search.level_words()].split_at_mut(search.slots[0]);
        Self {
            short: Table::new(short.as_chunks_mut().0, search.key),
            long: Table::new(long.as_chunks_mut().0, 8),
            known: known.filter(|_| MORE).map(|Known { search, slots }| {
                let (short, long) = slots.split_at(search.slots[0]);
                (
                    Table::new(short.as_chunks().0, search.key),
                    Table::new(long.as_chunks().0, 8),
                )
            }),
            origin: search.origin,
            far: search.level_words() >= FAR_WORDS,
        }
    }

    /// Enters `at`. Gives the word there, and the entries of its keys. The last 8 positions have no word. Without `BOTH`, the
    /// long key has no entry.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the search bounds the numbers")]
    fn enter<const BOTH: bool>(&mut self, data: &[u8], at: usize) -> Option<(u64, Entries<SHORT>, Entries<LONG>)> {
        let word = load(data, at)?;
        if LONG > 2
            && self.far
            && let Some(ahead) = load(data, at.wrapping_add(8))
        {
            let ahead = ahead.wrapping_mul(HASH);
            self.short.prefetch(ahead);
            if BOTH {
                self.long.prefetch(ahead);
            }
        }
        let number = at.wrapping_sub(self.origin) as u32;
        let product = word.wrapping_mul(HASH);
        let mut shorts = self.short.enter(product, number);
        let mut longs = if BOTH {
            self.long.enter(product, number)
        } else {
            ([0; LONG], 0)
        };
        if let Some((short, long)) = &self.known {
            fill(&mut shorts, short.peek(product));
            if BOTH {
                fill(&mut longs, long.peek(product));
            }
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

/// What a match must save more for each position that it starts later. In data with few long matches, the literals before it
/// take more bits.
const LATER: i32 = 3;
const LATER_SHORT: i32 = 7;
/// Of a match with more bytes than `SKIP`, only the positions in the first `HEAD` and the last `TAIL` go into the tables.
const SKIP: usize = 384;
const HEAD: usize = 96;
const TAIL: usize = 32;
/// The bytes between two choices of the tables.
const SPAN: usize = 1 << 13;

/// Whether the table of `LONG` ways saves more than it costs, in `bytes` bytes that end at `at`. Of them, `long` are in
/// matches of eight bytes or more, and `all` in any match.
const fn pays<const LONG: usize>(at: usize, bytes: usize, long: usize, all: usize) -> bool {
    // The start of the data has fewer long matches than the rest, and a table of one or two ways costs less.
    let start = if at < 1 << 17 { 2 } else { 1 };
    let small = if LONG > 2 { 1 } else { 2 };
    4 * start * small * long >= bytes || 3 * long >= 2 * all
}

/// Parses as [`Parse`](super::parse::Parse) states, with a table of the last `SHORT` positions of each short key, and of
/// the last `LONG` positions of each key of eight bytes. A match goes out when the `search.step` positions after it give
/// no better one. After a span where the long keys do not [pay](pays), the next one uses only the short keys. The entries
/// count from `search.origin`, so an entry of an earlier frame gives no position in the data. With `MORE`, there can be a
/// dictionary.
pub(super) fn lazy<const SHORT: usize, const LONG: usize, const MORE: bool>(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let mut tables = Tables::<SHORT, LONG>::new::<MORE>(&search, slots, known);
    // The positions of a far match are not in the tables. Some of them find most of the later matches.
    for at in (search.gap..from).step_by(search.stride) {
        tables.enter::<true>(data, at);
    }
    let (mut at, mut both) = (from, true);
    loop {
        let start = at;
        let covered = if both {
            span::<SHORT, LONG, MORE, true>(&search, slots, known, data, &mut at, offsets, store)
        } else {
            span::<SHORT, LONG, MORE, false>(&search, slots, known, data, &mut at, offsets, store)
        };
        let Some((long, all)) = covered else {
            return at;
        };
        both = pays::<LONG>(at, at - start, long, all);
    }
}

/// Parses at least [`SPAN`] bytes from `from` on, and moves it to the end of the last match. Without `BOTH`, it uses only the
/// short keys. Gives the bytes in matches of eight bytes or more and in all matches, or `None` at the end of the data or of
/// the store. The span makes its own [`Tables`], because fields behind a reference cost a load in each turn.
#[inline(never)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn span<const SHORT: usize, const LONG: usize, const MORE: bool, const BOTH: bool>(
    search: &Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: &mut usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> Option<(usize, usize)> {
    let mut tables = Tables::<SHORT, LONG>::new::<MORE>(search, slots, known);
    let (origin, step) = (tables.origin, search.step);
    let later = if BOTH { LATER } else { LATER_SHORT };
    let [mut near, mut far, mut third] = *offsets;
    let first = search.first();
    let start = if MORE { origin.wrapping_add(first as usize) } else { 0 };
    let known = &data[start..];
    // The place 0 is that of no entry, so the search of a frame starts after it.
    let (mut anchor, mut at) = (*from, (*from).max(1));
    let end = anchor + SPAN;
    let (mut long, mut all) = (0, 0);
    while !store.full() && anchor < end {
        // The match to take, what a better one must exceed, and the positions that can still give one. The first match
        // can lose bits by the count of `gain`, because the literals of binary data take more than four for each byte.
        let (mut best, mut need, mut left) = (Match::default(), -8, 0usize);
        // Without a literal, the offset values 1 and 2 give the second and the third last distance. The third place is then
        // the second one again, and an equal match does not replace the one before it.
        let mut repeats = if at == anchor {
            [far, third, third]
        } else {
            [near, far, third]
        };
        while let Some((word, shorts, longs)) = tables.enter::<BOTH>(data, at) {
            let mut better = false;
            let again = |back: usize| {
                let old = at.checked_sub(back).and_then(|old| load(data, old));
                old.is_some_and(|old| old as u32 == word as u32)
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
            let here = at.wrapping_sub(start);
            let mut found = 0u64;
            let look = |old: u32| {
                let place = old as usize;
                if load(known, place) == Some(word) {
                    found = found.max((equal::<8>(known, place, here) as u64) << 32 | u64::from(old));
                }
            };
            if BOTH && LONG > MANY {
                hits(longs, first).for_each(look);
            } else if BOTH && let Some(places) = places(longs, first) {
                places.into_iter().for_each(look);
            }
            // A match below eight bytes is not better than one of ten.
            if found == 0
                && best.length < 10
                && let Some(places) = places(shorts, first)
            {
                for old in places {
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
            repeats = [near, far, third];
            left = if better { step } else { left.wrapping_sub(1) };
            if best.length > 0 {
                need = need.wrapping_add(later);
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
        if !BOTH && length == 8 {
            // Without the long keys, the search compares only eight bytes.
            length = equal::<8>(data, start - distance, start);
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
        let (start, to) = fit(start, start + length, at);
        let length = to - start;
        store.push(data, anchor, start - anchor, value as u32, length);
        long += if length >= 8 { length } else { 0 };
        all += length;
        match value + usize::from(start == anchor) {
            1 => {}
            2 => (near, far) = (far, near),
            _ => (near, far, third) = (distance, near, far),
        }
        // Each of the next positions goes into the tables, and then each fourth. A deep search gains more from each position.
        // The middle of a long match is in the tables with its first occurrence.
        let dense = at + if LONG > 4 { 16 } else { 8 };
        anchor = to;
        if anchor - at > SKIP {
            let head = at + HEAD;
            while at < head && tables.enter::<BOTH>(data, at).is_some() {
                at += if at < dense { 1 } else { 4 };
            }
            at = anchor - TAIL;
        }
        while at < anchor && tables.enter::<BOTH>(data, at).is_some() {
            at += if at < dense { 1 } else { 4 };
        }
        at = anchor;
    }
    *offsets = [near, far, third];
    *from = anchor;
    (anchor >= end && !store.full()).then_some((long, all))
}
