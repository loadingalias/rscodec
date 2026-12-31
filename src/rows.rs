//! The match search of the low and the middle levels. It keeps the last positions of each key in a row, and takes the first
//! good match. Before a match goes out, it looks for a better one at the next positions.

use crate::cache::{LINE_WORDS, prefetch};
use crate::finder::HASH;
use crate::load;
use crate::price::{BIT, log2};
use crate::store::{Store, extend, fit};
use core::hint::{cold_path, select_unpredictable};

/// The bits of a hash that an entry has above its number.
const TAG: u32 = 8;
/// The most pieces of the first data that [`Rows::key`] looks at.
const PIECES: usize = 32;
/// The numbers that an entry tells apart. It has a tag of its key above them.
pub(crate) const WIDE: usize = 1 << (32 - TAG);

/// The tables of a search in lent slots, and what the search looks at.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rows {
    /// The slots of the short keys, and of the long keys.
    pub(crate) slots: [usize; 2],
    /// The slots of the keys of three bytes, which come first. Only the parser of `xz` that compares prices has them.
    pub(crate) thirds: usize,
    /// The bytes of a short key.
    pub(crate) key: u32,
    /// The positions after a match that can give a better one.
    step: usize,
    /// The position that the entries count from, modulo the size of the address space. It is before the data, so an empty
    /// entry gives no position. In a window of more than [`WIDE`] bytes, it can move into the data.
    pub(crate) origin: usize,
    /// The words that hold only entries from this data and the data before it, or empty ones.
    clean: usize,
    /// The start of the last far match of the block, or the largest number. The search enters its positions with this
    /// stride.
    pub(crate) gap: usize,
    pub(crate) stride: usize,
    /// The start and the end of the next far match, or the largest number and 0. From the start on, a parse takes only a match
    /// that ends there or later.
    pub(crate) next: [usize; 2],
}

/// The tables of a dictionary, which is the start of the data. They do not change, and the number of an entry is one more
/// than its position. The own tables hold the positions after the dictionary.
pub(crate) type Known<'d> = (Rows, &'d [u32]);

pub(crate) const fn least(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

/// The bytes to drop from the start of data that ends at `end`, so that the last `reach` bytes stay. A drop has at least an
/// eighth of the reach, because it can visit all slots.
pub(crate) fn past(reach: usize, end: usize) -> usize {
    end.saturating_sub(reach).next_multiple_of(reach / 8)
}

impl Rows {
    /// The [`next`](Self::next) of a search without a far match.
    pub(crate) const NO_FAR: [usize; 2] = [usize::MAX, 0];
    /// No tables.
    pub(crate) const NONE: Self = Self {
        slots: [0; 2],
        thirds: 0,
        key: 0,
        step: 0,
        origin: usize::MAX,
        clean: 0,
        gap: usize::MAX,
        stride: 16,
        next: Self::NO_FAR,
    };

    /// The tables of [`lazy`]: two slots for each position in reach, in at most 2^17 rows for each table. Above 512 KiB,
    /// the short keys have 2^18 rows, because they find most matches of binary data. A far match of four bytes saves
    /// little, so above 128 KiB the keys of a dictionary have five. Without one, [`Self::key`] decides.
    pub(crate) const fn new<const SHORT: usize, const LONG: usize>(reach: usize, step: usize) -> Self {
        Self {
            slots: [
                least(2 * reach, SHORT << if reach > 1 << 19 { 18 } else { 17 }),
                least(2 * reach, LONG << 17),
            ],
            key: if reach > 1 << 17 { 5 } else { 4 },
            step,
            stride: 8,
            ..Self::NONE
        }
    }

    pub(crate) const fn words(&self) -> usize {
        self.thirds + self.slots[0] + self.slots[1]
    }

    /// Starts new data after that of `last`, which ended at `end`. The entries count on. An entry of `last` then points before
    /// the data, so the slots need no clear until half of the numbers are gone.
    pub(crate) fn restart(&mut self, last: &Self, end: usize, slots: &mut [u32]) {
        let (words, next) = (self.words(), end.wrapping_sub(last.origin));
        if last.clean == 0 || next > WIDE / 2 {
            slots[..words].fill(0);
            self.clean = words;
            return;
        }
        if last.clean < words {
            slots[last.clean..words].fill(0);
        }
        (self.origin, self.clean) = (next.wrapping_neg(), words.max(last.clean));
    }

    /// The bytes of a short key for data that starts with `first`: five when four literals take fewer bits than
    /// a far match of four bytes. Its pieces tell the entropy of a byte. A byte that repeats the one before it is
    /// seldom a literal, so it does not count.
    pub(crate) fn key(reach: u64, first: &[u8]) -> u32 {
        let mut counts = [0u32; 256];
        for piece in first.chunks(64).step_by(64).take(PIECES) {
            for [last, byte] in piece.array_windows() {
                counts[usize::from(*byte)] += u32::from(byte != last);
            }
        }
        let (mut total, mut saved) = (0, 0);
        for count in counts {
            total += count;
            saved += count * log2(count.max(1));
        }
        let bits = total * log2(total.max(1)) - saved;
        // Measured: 16.5 bits for four literals at 16 KiB, 4 more for each four times the reach, and at most 26.
        if 8 * bits < total * BIT * (4 * (reach | 0x3ff).ilog2() - 23).min(52) {
            5
        } else {
            4
        }
    }

    /// The number of the first position that an entry of [`lazy`] can give: that of the start of the data, or 1 when the
    /// numbers start later.
    #[expect(clippy::cast_possible_truncation, reason = "a number is below `WIDE`")]
    pub(crate) const fn first(&self) -> u32 {
        let start = self.origin.wrapping_neg();
        if start == 0 || start >= WIDE { 1 } else { start as u32 }
    }

    /// Drops the first `past` bytes of the data, and moves the entries by `by`. A position before the new start becomes the
    /// start, which is as far back as a match can reach.
    #[expect(clippy::cast_possible_truncation, reason = "a number is below `WIDE`")]
    pub(crate) fn advance(&mut self, slots: &mut [u32], by: usize, past: usize) {
        self.origin = self.origin.wrapping_add(by).wrapping_sub(past);
        if by > 0 {
            self.clean = least(self.clean, self.words());
            for slot in &mut slots[..self.words()] {
                let old = *slot & (WIDE as u32 - 1) <= by as u32;
                *slot = if old { 0 } else { slot.wrapping_sub(by as u32) };
            }
        }
    }
}

/// Makes `entry` the newest one of a row.
#[inline(always)]
pub(crate) fn push<const WAYS: usize>(row: &mut [u32; WAYS], entry: u32) {
    row.copy_within(..WAYS - 1, 1);
    row[0] = entry;
}

/// The smallest place in a row whose entries are `base` above their places.
#[inline(always)]
fn least_place<const WAYS: usize>(row: &[u32; WAYS], base: u32) -> u32 {
    row.iter()
        .fold(u32::MAX, |least, entry| least.min(entry.wrapping_sub(base)))
}

/// The places of a row whose entries are `base` above them. A call of `map` with 32 entries is not inlined.
#[inline(always)]
pub(crate) fn places<const WAYS: usize>(row: &[u32; WAYS], base: u32) -> [u32; WAYS] {
    let mut places = *row;
    for place in &mut places {
        *place = place.wrapping_sub(base);
    }
    places
}

/// A bit for each place before `here`.
#[inline(always)]
pub(crate) fn hits<const WAYS: usize>(places: &[u32; WAYS], here: u32) -> u32 {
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
pub(crate) const AHEAD: usize = 24;

/// Finds the rows of a word in two tables. The low bits of a product come only from the low bits of the word, so one product
/// serves the keys of each length, and one tag the entries of both tables.
#[derive(Clone, Copy)]
pub(crate) struct Hash {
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
pub(crate) struct Look {
    pub(crate) word: u64,
    pub(crate) short: usize,
    long: usize,
    pub(crate) base: u32,
}

impl Hash {
    /// The hash for tables of `short` and `long` rows, and for short keys of `key` bytes.
    pub(crate) fn new(short: usize, long: usize, key: u32, first: u32) -> Self {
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
    pub(crate) fn look(self, word: u64) -> Look {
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

/// The rows of a table that does not change.
type Table<'s, const WAYS: usize> = &'s [[u32; WAYS]];

/// A table of the last `SHORT` positions of each short key, one of the last `LONG` positions of each key of eight bytes, and
/// those of a dictionary. A row has the newest position first. An entry is the number of its position below a tag of eight
/// more bits of the hash, so the search reads the data of almost no other key. A place counts from `start`.
pub(crate) struct Tables<'s, const SHORT: usize, const LONG: usize> {
    short: &'s mut [[u32; SHORT]],
    long: &'s mut [[u32; LONG]],
    hash: Hash,
    known: Option<(Table<'s, SHORT>, Table<'s, LONG>, Hash)>,
    /// The first position of the data that an entry can give.
    pub(crate) start: usize,
    /// The last position with a word, or the start of the next far match.
    pub(crate) last: usize,
    /// The end of the positions whose rows are loaded ahead: none in tables below [`FAR_WORDS`] or with rows of one entry,
    /// where the second hash takes more time than it saves.
    far: usize,
}

impl<'s, const SHORT: usize, const LONG: usize> Tables<'s, SHORT, LONG> {
    #[inline(always)]
    pub(crate) fn new<const MORE: bool>(
        rows: &Rows,
        slots: &'s mut [u32],
        known: Option<Known<'s>>,
        data: &[u8],
    ) -> Option<Self> {
        let (short, long) = slots.split_at_mut(rows.slots[0]);
        let (short, long) = (short.as_chunks_mut().0, long[..rows.slots[1]].as_chunks_mut().0);
        let first = rows.first();
        let start = if MORE {
            rows.origin.wrapping_add(first as usize)
        } else {
            0
        };
        // Below the tag, an entry has room for the number of each position.
        assert!(start <= data.len() && data.len() - start <= WIDE - first as usize);
        let last = data.len().checked_sub(8)?.min(rows.next[0]);
        Some(Self {
            hash: Hash::new(short.len(), long.len(), rows.key, first),
            short,
            long,
            known: known.filter(|_| MORE).map(|(rows, slots)| {
                let (short, long) = slots.split_at(rows.slots[0]);
                let (short, long) = (short.as_chunks().0, long[..rows.slots[1]].as_chunks().0);
                (short, long, Hash::new(short.len(), long.len(), rows.key, 1))
            }),
            start,
            last,
            far: if LONG == 1 || rows.words() < FAR_WORDS {
                0
            } else {
                last + 1
            },
        })
    }

    /// The place of `at`. An entry has a place before it, or none.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the constructor bounds the numbers")]
    pub(crate) fn here(&self, at: usize) -> u32 {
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
    pub(crate) unsafe fn look<const BOTH: bool>(&self, data: &[u8], at: usize, next: usize) -> Look {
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
            least_place(short, look.base).min(least_place(long, look.base)) < here
        } else {
            least_place(short, look.base) < here || (BOTH && least_place(long, look.base) < here)
        };
        own || self.known.is_some_and(|(short, long, hash)| {
            let look = hash.look(look.word);
            least_place(&short[look.short], look.base) < here
                || (BOTH && least_place(&long[look.long], look.base) < here)
        })
    }

    /// The places of the keys of a look. Only a place before `here` is one.
    #[inline(always)]
    pub(crate) fn places<const BOTH: bool>(&self, look: Look, here: u32) -> ([u32; SHORT], [u32; LONG]) {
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
    pub(crate) fn enter<const BOTH: bool>(&mut self, look: Look, here: u32) {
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

/// Parses `data` from the given position on into the store, with a table of the last `SHORT` positions of each short key, and
/// of the last `LONG` positions of each key of eight bytes. The bytes before the position are the history that a match can
/// reach, and `offsets` are the last three distances. A match goes out when the `rows.step` positions after it give no better
/// one. After a span where the long keys do not [pay](pays), the next one uses only the short keys. The entries count from
/// `rows.origin`, so an entry of earlier data gives no position in this data. With `MORE`, there can be a dictionary, or an
/// origin in the data.
///
/// Gives the end of the last match. The parse stops there when the store is full, or at the [next far match](Rows::next).
/// Without both, the bytes after it are literals.
pub(crate) fn lazy<const SHORT: usize, const LONG: usize, const MORE: bool>(
    rows: Rows,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    // The positions of a far match are not in the tables. Some of them find most of the later matches.
    if let Some(mut tables) = Tables::<SHORT, LONG>::new::<MORE>(&rows, slots, known, data) {
        for at in (rows.gap..from.min(tables.last + 1)).step_by(rows.stride) {
            // SAFETY: the range ends after the last position with a word.
            #[expect(unsafe_code, reason = "the range has the positions with a word")]
            let look = unsafe { tables.look::<true>(data, at, at + 64 * rows.stride) };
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
        let covered = unsafe { spans[usize::from(both)](&rows, slots, known, data, &mut at, offsets, store) };
        let Some((long, all)) = covered else {
            return at;
        };
        both = pays::<LONG>(at, at - start, long, all);
    }
}

/// A [`span`] for the CPU.
type Span = unsafe fn(
    &Rows,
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
    cfg_select! {
        feature = "std" => {
            use std::arch::is_x86_feature_detected as has;
            has!("avx2") && has!("bmi1") && has!("bmi2") && has!("lzcnt")
        }
        _ => cfg!(all(
            target_feature = "avx2",
            target_feature = "bmi1",
            target_feature = "bmi2",
            target_feature = "lzcnt"
        )),
    }
}

/// [`span`] with AVX2 and BMI2, which most x86-64 CPUs have. It takes up to a tenth less time.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
fn wide<const SHORT: usize, const LONG: usize, const MORE: bool, const BOTH: bool>(
    rows: &Rows,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: &mut usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> Option<(usize, usize)> {
    span::<SHORT, LONG, MORE, BOTH>(rows, slots, known, data, from, offsets, store)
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
    rows: &Rows,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: &mut usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> Option<(usize, usize)> {
    let mut tables = Tables::<SHORT, LONG>::new::<MORE>(rows, slots, known, data)?;
    let (start, last, step) = (tables.start, tables.last, rows.step);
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
        if length == 0 || start >= rows.next[0] && start + length < rows.next[1] {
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
