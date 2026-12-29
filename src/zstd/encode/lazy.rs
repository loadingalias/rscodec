//! The lazy parse: before a match goes out, the search looks for a better one at the next positions.

use super::parse::{HASH, Known, Search, Store, extend, fit};
use crate::cache::{LINE_WORDS, prefetch};
use crate::load;
#[cfg(target_arch = "x86_64")]
use crate::zstd::bmi2;
use core::hint::{cold_path, select_unpredictable};

/// The bits of a hash that an entry has above its number.
pub(super) const TAG: u32 = 8;

/// Makes `entry` the newest one of a row.
#[inline(always)]
pub(super) fn push<const WAYS: usize>(row: &mut [u32; WAYS], entry: u32) {
    row.copy_within(..WAYS - 1, 1);
    row[0] = entry;
}

/// The smallest place in a row whose entries are `base` above their places.
#[inline(always)]
fn least<const WAYS: usize>(row: &[u32; WAYS], base: u32) -> u32 {
    row.iter()
        .fold(u32::MAX, |least, entry| least.min(entry.wrapping_sub(base)))
}

/// The places of a row whose entries are `base` above them. A call of `map` with 32 entries is not inlined.
#[inline(always)]
fn places<const WAYS: usize>(row: &[u32; WAYS], base: u32) -> [u32; WAYS] {
    let mut places = *row;
    for place in &mut places {
        *place = place.wrapping_sub(base);
    }
    places
}

/// A bit for each place before `here`.
#[inline(always)]
fn hits<const WAYS: usize>(places: &[u32; WAYS], here: u32) -> u32 {
    let mut hits = 0;
    for (i, &place) in places.iter().enumerate() {
        hits |= u32::from(place < here) << i;
    }
    hits
}

/// Puts the places of a row of a dictionary where `places` has none. The newest ones go to the end, which fills last.
#[inline(always)]
fn fill<const WAYS: usize>(places: &mut [u32; WAYS], known: &[u32; WAYS], base: u32, here: u32) {
    for (place, entry) in places.iter_mut().zip(known.iter().rev()) {
        *place = select_unpredictable(*place < here, *place, entry.wrapping_sub(base));
    }
}

/// The words of tables that leave the L2 cache of a server too little room.
const FAR_WORDS: usize = if cfg!(target_arch = "aarch64") {
    3 << 17
} else {
    1 << 18
};
/// The positions between the start of the load of a row and its use.
const AHEAD: usize = 24;

/// Finds the rows of a word in two tables. The low bits of a product come only from the low bits of the word, so one product
/// serves the keys of each length, and one tag the entries of both tables.
#[derive(Clone, Copy)]
struct Hash {
    /// The bits of the product below the row of the short key, and the mask of that row. The tag is below it.
    below: u32,
    mask: usize,
    /// The bits of the product below the row of the key of eight bytes.
    long: u32,
    /// The number of the first position that an entry can give.
    first: u32,
}

/// The word at a position, the rows of its keys, and what an entry there is above its place.
#[derive(Clone, Copy)]
struct Look {
    word: u64,
    short: usize,
    long: usize,
    base: u32,
}

impl Hash {
    /// The hash for tables of `short` and `long` rows, and for short keys of `key` bytes.
    fn new(short: usize, long: usize, key: u32, first: u32) -> Self {
        assert!(short.is_power_of_two() && long.is_power_of_two() && long > 1);
        Self {
            below: 8 * key - short.ilog2(),
            mask: short - 1,
            long: u64::BITS - long.ilog2(),
            first,
        }
    }

    #[inline(always)]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the tag is in the low bits of the product"
    )]
    fn look(self, word: u64) -> Look {
        let product = word.wrapping_mul(HASH);
        let tag = (product as u32).wrapping_shl(self.below.wrapping_neg()) & !(u32::MAX >> TAG);
        Look {
            word,
            short: product.wrapping_shr(self.below) as usize & self.mask,
            long: product.wrapping_shr(self.long) as usize,
            base: tag.wrapping_add(self.first),
        }
    }
}

type Rows<'a, const WAYS: usize> = &'a [[u32; WAYS]];

/// A table of the last `SHORT` positions of each short key, one of the last `LONG` positions of each key of eight bytes, and
/// those of a dictionary. A row has the newest position first. An entry is the number of its position below a tag of eight
/// more bits of the hash, so the search reads the data of almost no other key. A place counts from `start`.
struct Tables<'s, const SHORT: usize, const LONG: usize> {
    short: &'s mut [[u32; SHORT]],
    long: &'s mut [[u32; LONG]],
    hash: Hash,
    known: Option<(Rows<'s, SHORT>, Rows<'s, LONG>, Hash)>,
    /// The first position of the data that an entry can give.
    start: usize,
    /// The last position with a word, or the start of the next far match.
    last: usize,
    /// The end of the positions whose rows are loaded ahead: none in tables below [`FAR_WORDS`] or with rows of one entry,
    /// where the second hash takes more time than it saves.
    far: usize,
}

impl<'s, const SHORT: usize, const LONG: usize> Tables<'s, SHORT, LONG> {
    #[inline(always)]
    fn new<const MORE: bool>(
        search: &Search,
        slots: &'s mut [u32],
        known: Option<Known<'s>>,
        data: &[u8],
    ) -> Option<Self> {
        let (short, long) = slots.split_at_mut(search.slots[0]);
        let (short, long) = (short.as_chunks_mut().0, long[..search.slots[1]].as_chunks_mut().0);
        let first = search.first();
        let start = if MORE {
            search.origin.wrapping_add(first as usize)
        } else {
            0
        };
        // Below the tag, an entry has room for the number of each position.
        assert!(start <= data.len() && data.len() - start <= (u32::MAX >> TAG) as usize - first as usize);
        let last = data.len().checked_sub(8)?.min(search.next[0]);
        Some(Self {
            hash: Hash::new(short.len(), long.len(), search.key, first),
            short,
            long,
            known: known.filter(|_| MORE).map(|Known { search, slots, .. }| {
                let (short, long) = slots.split_at(search.slots[0]);
                let (short, long) = (short.as_chunks().0, long[..search.slots[1]].as_chunks().0);
                (short, long, Hash::new(short.len(), long.len(), search.key, 1))
            }),
            start,
            last,
            far: if LONG == 1 || search.slots[0] + search.slots[1] < FAR_WORDS {
                0
            } else {
                last + 1
            },
        })
    }

    /// The place of `at`. An entry has a place before it, or none.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the constructor bounds the numbers")]
    fn here(&self, at: usize) -> u32 {
        at.wrapping_sub(self.start) as u32
    }

    /// The rows of a look, which `self.hash` gave.
    #[inline(always)]
    #[expect(unsafe_code, reason = "a check for each row costs a twentieth of a search")]
    fn rows(&self, look: Look) -> (&[u32; SHORT], &[u32; LONG]) {
        debug_assert!(look.short < self.short.len() && look.long < self.long.len());
        // SAFETY: `Hash::new` had the rows of these tables, so its mask and its shift give a row of each.
        unsafe { (self.short.get_unchecked(look.short), self.long.get_unchecked(look.long)) }
    }

    /// Finds the rows of the keys at `at`, and starts the load of those at `next`.
    ///
    /// # Safety
    ///
    /// `at` is at most `last`, and `data` is that of the constructor.
    #[inline(always)]
    #[expect(unsafe_code, reason = "the search checks each position once")]
    unsafe fn look<const BOTH: bool>(&self, data: &[u8], at: usize, next: usize) -> Look {
        if next < self.far {
            // SAFETY: `next` is at most `last`.
            let (short, long) = self.rows(self.hash.look(unsafe { load::word(data, next) }));
            short.iter().step_by(LINE_WORDS).for_each(prefetch);
            if BOTH {
                long.iter().step_by(LINE_WORDS).for_each(prefetch);
            }
        }
        // SAFETY: the caller gives a position with a word.
        self.hash.look(unsafe { load::word(data, at) })
    }

    /// Whether a key of a look has a place before `here`.
    #[inline(always)]
    fn hit<const BOTH: bool>(&self, look: Look, here: u32) -> bool {
        let (short, long) = self.rows(look);
        let own = if LONG == 1 && BOTH {
            // One comparison for two single entries takes less time than two.
            least(short, look.base).min(least(long, look.base)) < here
        } else {
            least(short, look.base) < here || (BOTH && least(long, look.base) < here)
        };
        own || self.known.is_some_and(|(short, long, hash)| {
            let look = hash.look(look.word);
            least(&short[look.short], look.base) < here || (BOTH && least(&long[look.long], look.base) < here)
        })
    }

    /// The places of the keys of a look. Only a place before `here` is one.
    #[inline(always)]
    fn places<const BOTH: bool>(&self, look: Look, here: u32) -> ([u32; SHORT], [u32; LONG]) {
        let (short, long) = self.rows(look);
        let (mut shorts, mut longs) = (places(short, look.base), places(long, look.base));
        if let Some((short, long, hash)) = self.known {
            let look = hash.look(look.word);
            fill(&mut shorts, &short[look.short], look.base, here);
            if BOTH {
                fill(&mut longs, &long[look.long], look.base, here);
            }
        }
        (shorts, longs)
    }

    /// Enters the position of a look, which has the place `here`.
    #[inline(always)]
    #[expect(unsafe_code, reason = "a check for each row costs a twentieth of a search")]
    fn enter<const BOTH: bool>(&mut self, look: Look, here: u32) {
        debug_assert!(look.short < self.short.len() && look.long < self.long.len());
        let entry = look.base.wrapping_add(here);
        // SAFETY: as in `rows`.
        push(unsafe { self.short.get_unchecked_mut(look.short) }, entry);
        if BOTH {
            // SAFETY: as in `rows`.
            push(unsafe { self.long.get_unchecked_mut(look.long) }, entry);
        }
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
    // The positions of a far match are not in the tables. Some of them find most of the later matches.
    if let Some(mut tables) = Tables::<SHORT, LONG>::new::<MORE>(&search, slots, known, data) {
        for at in (search.gap..from.min(tables.last + 1)).step_by(search.stride) {
            // SAFETY: the range ends after the last position with a word.
            #[expect(unsafe_code, reason = "the range has the positions with a word")]
            let look = unsafe { tables.look::<true>(data, at, at + 64 * search.stride) };
            tables.enter::<true>(look, tables.here(at));
        }
    }
    let spans: [Span; 2] = cfg_select! {
        target_arch = "x86_64" => {
            if wide_cpu() {
                [wide::<SHORT, LONG, MORE, false>, wide::<SHORT, LONG, MORE, true>]
            } else {
                [span::<SHORT, LONG, MORE, false>, span::<SHORT, LONG, MORE, true>]
            }
        }
        _ => [span::<SHORT, LONG, MORE, false>, span::<SHORT, LONG, MORE, true>],
    };
    let (mut at, mut both) = (from, true);
    loop {
        let start = at;
        // SAFETY: the CPU has the instructions of the selected function.
        #[expect(unsafe_code, reason = "a pointer to a function with target features is unsafe")]
        let covered = unsafe { spans[usize::from(both)](&search, slots, known, data, &mut at, offsets, store) };
        let Some((long, all)) = covered else {
            return at;
        };
        both = pays::<LONG>(at, at - start, long, all);
    }
}

/// A [`span`] for the CPU.
type Span = unsafe fn(
    &Search,
    &mut [u32],
    Option<Known<'_>>,
    &[u8],
    &mut usize,
    &mut [usize; 3],
    &mut Store<'_>,
) -> Option<(usize, usize)>;

/// The CPU has the instructions of [`wide`].
#[cfg(target_arch = "x86_64")]
fn wide_cpu() -> bool {
    bmi2()
        && cfg_select! {
            feature = "std" => {
                std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("bmi1")
            }
            _ => cfg!(all(target_feature = "avx2", target_feature = "bmi1")),
        }
}

/// [`span`] with AVX2 and BMI2, which most x86-64 CPUs have. It takes up to a tenth less time.
///
/// # Safety
///
/// The CPU passes [`wide_cpu`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
fn wide<const SHORT: usize, const LONG: usize, const MORE: bool, const BOTH: bool>(
    search: &Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: &mut usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> Option<(usize, usize)> {
    span::<SHORT, LONG, MORE, BOTH>(search, slots, known, data, from, offsets, store)
}

/// The longest match, and the nearest of two, as a length above a place: `found`, or the one at `start + place`.
///
/// # Safety
///
/// `start + place` is before `at`, and `data` has `word` there.
#[inline(always)]
#[expect(unsafe_code, reason = "the caller proves the places")]
unsafe fn longer(found: u64, data: &[u8], start: usize, place: u32, at: usize, word: u64) -> u64 {
    let old = start.wrapping_add(place as usize);
    // SAFETY: the caller proves it, and the match has the eight bytes of `word`.
    unsafe {
        if load::word(data, old) != word {
            return found;
        }
        found.max((load::equal(data, old, at, 8) as u64) << 32 | u64::from(place))
    }
}

/// Parses at least [`SPAN`] bytes from `from` on, and moves it to the end of the last match. Without `BOTH`, it uses only the
/// short keys. Gives the bytes in matches of eight bytes or more and in all matches, or `None` at the end of the data or of
/// the store. The span makes its own [`Tables`], because fields behind a reference cost a load in each turn.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a comparison of four bytes")]
#[expect(
    unsafe_code,
    reason = "each position is at most `last`, and each place and each distance is before its position"
)]
fn span<const SHORT: usize, const LONG: usize, const MORE: bool, const BOTH: bool>(
    search: &Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: &mut usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> Option<(usize, usize)> {
    let mut tables = Tables::<SHORT, LONG>::new::<MORE>(search, slots, known, data)?;
    let (start, last, step) = (tables.start, tables.last, search.step);
    let later = if BOTH { LATER } else { LATER_SHORT };
    let [mut near, mut far, mut third] = *offsets;
    // The place 0 is that of no entry, so the search of a frame starts after it.
    let (mut anchor, mut at) = (*from, (*from).max(1));
    let end = anchor + SPAN;
    let (mut long, mut all) = (0, 0);
    'block: while !store.full() && anchor < end {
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
        let mut single = at == anchor || at < near;
        loop {
            let look = if single {
                if at > last {
                    break;
                }
                // SAFETY: `at` is at most `last`.
                unsafe { tables.look::<BOTH>(data, at, at.wrapping_add(AHEAD)) }
            } else {
                // Most positions have no place that can give a match. After each 256 of them, the stride grows by one.
                let (mut stride, mut limit) = (0, at);
                loop {
                    if at >= limit {
                        if at > last {
                            break 'block;
                        }
                        stride = (at.wrapping_sub(anchor) >> 8).wrapping_add(1);
                        limit = anchor.wrapping_add(stride << 8).min(last.wrapping_add(1));
                    }
                    // SAFETY: `at` is at most `last`.
                    let look = unsafe { tables.look::<BOTH>(data, at, at.wrapping_add(AHEAD)) };
                    let here = tables.here(at);
                    // SAFETY: `near` is at most `at`, which has a word.
                    let again = unsafe { load::word_back(data, at, near) } as u32 == look.word as u32;
                    if again || tables.hit::<BOTH>(look, here) {
                        cold_path();
                        break look;
                    }
                    tables.enter::<BOTH>(look, here);
                    at = at.wrapping_add(stride);
                }
            };
            let (word, here) = (look.word, tables.here(at));
            let (shorts, longs) = tables.places::<BOTH>(look, here);
            tables.enter::<BOTH>(look, here);
            let mut better = false;
            for (i, distance) in repeats.into_iter().enumerate() {
                // SAFETY: the distance is at most `at`, which has a word.
                if distance <= at && unsafe { load::word_back(data, at, distance) } as u32 == word as u32 {
                    // SAFETY: as above, and four bytes are equal.
                    let length = unsafe { load::equal(data, at.wrapping_sub(distance), at, 4) };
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
            // The longest match, and the nearest of two: a length above a place.
            let mut found = 0u64;
            let mut places = match longs.as_chunks().0 {
                _ if !BOTH => 0,
                // For simd128, LLVM before 23.1.8 reverses the parts of a mask of 32 places.
                [new, old] if cfg!(target_feature = "simd128") => hits::<16>(new, here) | hits::<16>(old, here) << 16,
                _ => hits(&longs, here),
            };
            if LONG > 2 {
                while let Some(&place) = longs.get(places.trailing_zeros() as usize) {
                    places &= places.wrapping_sub(1);
                    // SAFETY: the place is before `here`, so the position is before `at`, which has `word`.
                    found = unsafe { longer(found, data, start, place, at, word) };
                }
            } else if places != 0 {
                // A branch for each of two places takes more time than a second comparison.
                for place in longs {
                    // SAFETY: as above.
                    found = unsafe {
                        longer(
                            found,
                            data,
                            start,
                            select_unpredictable(place < here, place, 0),
                            at,
                            word,
                        )
                    };
                }
            }
            // A match below eight bytes is not better than one of ten.
            if found == 0 && best.length < 10 && hits(&shorts, here) != 0 {
                for place in shorts {
                    let place = select_unpredictable(place < here, place, 0);
                    // SAFETY: the place is before `here`.
                    let differ = unsafe { load::word(data, start.wrapping_add(place as usize)) } ^ word;
                    found = found.max(u64::from(differ.trailing_zeros() / 8) << 32 | u64::from(place));
                }
            }
            let (length, distance) = ((found >> 32) as usize, here.wrapping_sub(found as u32) as usize);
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
            if best.length > 0 {
                left = if better { step } else { left.wrapping_sub(1) };
                need = need.wrapping_add(later);
                at = at.wrapping_add(1);
                if left == 0 {
                    break;
                }
            } else {
                at = at.wrapping_add((at.wrapping_sub(anchor) >> 8).wrapping_add(1));
            }
            single = best.length > 0 || at < near;
        }
        let Match {
            mut start,
            mut length,
            distance,
            mut value,
        } = best;
        if length == 0 || start >= search.next[0] && start + length < search.next[1] {
            break;
        }
        // Each position in the tables is before the search, so a match has a distance.
        assert!((1..=start).contains(&distance));
        if length == 8 {
            // The search compares only eight bytes for a short key.
            // SAFETY: eight bytes are equal.
            length = unsafe { load::equal(data, start - distance, start, 8) };
        }
        let (end, mut covers) = (start + length, false);
        if value > 3 {
            // The bytes before a new match can be equal too.
            // SAFETY: the match is before `start`, which has a word, and so is the last match.
            (start, covers) = unsafe { extend(data, start, distance, [anchor - store.matched(), anchor], 0) };
        }
        let (mut start, to) = fit(start, end, || at);
        if covers {
            let new;
            let last = [near, far, third];
            ([near, far, third], anchor, start, new) = store.absorb(data, last, anchor, start, to, distance);
            value = new as usize;
        }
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
        let dense = at + if LONG > 4 { 24 } else { 8 };
        anchor = to;
        let head = at + if anchor - at > SKIP { HEAD } else { SKIP };
        while at < anchor && at <= last {
            // SAFETY: `at` is at most `last`.
            let look = unsafe { tables.look::<BOTH>(data, at, at.wrapping_add(AHEAD)) };
            tables.enter::<BOTH>(look, tables.here(at));
            at += if at < dense { 1 } else { 4 };
            if at >= head {
                at = at.max(anchor - TAIL);
            }
        }
        at = anchor;
    }
    *offsets = [near, far, third];
    *from = anchor;
    (anchor >= end && !store.full()).then_some((long, all))
}
