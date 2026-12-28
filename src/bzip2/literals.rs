//! The literals of a piece: the place of each one, and the rows of the literal before it.
//!
//! The digits of a run have the values 1 and 2, and the lowest digit comes first. So `n` digits give `2^n - 1` rows,
//! and `2^k` more for a digit 2 at place `k`. The literal before the run gives one more row. The sum is a binary
//! number: the digits, and a one above them. The symbol of a digit is its bit, and the symbol of the literal after the
//! run is not zero. So the number is a field in the mask of the symbols that are not zero: from the first digit up to
//! that literal.

use core::{array, hint::cold_path};

use super::{
    block::{split_array, word},
    symbols::{LITERAL, PIECE, PIECE_SLOTS, Piece},
    words::{STRIP_MIN, Strip},
};
use crate::cache::LINE_BYTES;
#[cfg(target_arch = "x86_64")]
use crate::cpu::{self, x86::AVX2};

/// The digits of the longest run. One more digit gives more rows than the largest block has.
const DIGITS_MAX: usize = 20;

/// The most digits of a run whose count of rows fits in a byte.
const DIGITS_SHORT: usize = 7;

/// The most long runs of a piece, in whole cache lines, so that the next part of the memory starts at one. A literal
/// follows each long run.
const LONG_MAX: usize = (PIECE / (DIGITS_SHORT + 2) + 1).next_multiple_of(LINE_BYTES / 4);

/// The memory of [`Literals`].
pub(super) const LITERALS_BYTES: usize = 3 * PIECE_SLOTS + 4 * LONG_MAX;

/// The literals of a piece.
pub(super) struct Literals<'w> {
    /// The place of each literal in the list of the last uses.
    pub(super) places: &'w mut [u8; PIECE_SLOTS],
    /// The byte of each literal.
    pub(super) bytes: &'w mut [u8; PIECE_SLOTS],
    /// The rows of the literal before each one, with those of the run after it. Zero stands for more than 255 rows.
    pub(super) counts: &'w mut [u8; PIECE_SLOTS],
    pub(super) len: usize,
    /// The rows of each count that does not fit in a byte, in order.
    long: &'w mut [[u8; 4]],
    long_len: usize,
}

impl<'w> Literals<'w> {
    /// Takes the memory of the literals from the start of `memory`. Gives the rest too.
    pub(super) fn new(memory: &'w mut [u8]) -> (Self, &'w mut [u8]) {
        let (places, memory) = split_array(memory);
        let (bytes, memory) = split_array(memory);
        let (counts, memory) = split_array(memory);
        let (long, memory) = memory.split_at_mut(4 * LONG_MAX);
        let literals = Self {
            places,
            bytes,
            counts,
            len: 0,
            long: long.as_chunks_mut().0,
            long_len: 0,
        };
        (literals, memory)
    }

    /// Takes the literals of a piece. The digits after the last one start the next piece. Gives `false` if they give
    /// too many rows.
    pub(super) fn take(&mut self, piece: &mut Piece<'_>) -> bool {
        // A vector step reads past the end, where digits add nothing.
        piece.symbols[piece.len..piece.len + 64].fill(0);
        self.split(piece.symbols, piece.len);
        let (mut at, mut index) = (0, 0);
        for &last in &piece.lasts[..piece.lasts_len] {
            let last = usize::from(u16::from_le_bytes(last));
            let count = |count: u16, &symbol| count.wrapping_add(u16::from(symbol >= LITERAL));
            index += usize::from(piece.symbols[at..last].iter().fold(0, count));
            self.places[index] = 0xff;
            at = last;
        }
        piece.lasts_len = 0;
        let digits = piece.symbols[..piece.len]
            .iter()
            .rev()
            .take_while(|&&symbol| symbol < LITERAL)
            .count();
        if digits > DIGITS_MAX {
            return false;
        }
        piece.symbols.copy_within(piece.len - digits..piece.len, 0);
        piece.len = digits;
        true
    }

    /// The rows of all counts.
    pub(super) fn rows(&self) -> usize {
        // The sum of a piece is far below `u32::MAX`. Without a check for each step, it takes vectors.
        let short = self.counts[..self.len]
            .iter()
            .fold(0, |sum: u32, &count| sum.wrapping_add(u32::from(count)));
        let long = self.long[..self.long_len].iter().map(|&rows| u32::from_le_bytes(rows));
        (short + long.sum::<u32>()) as usize
    }

    /// Adds the rows of the long run before the literal at `end`. Gives their lowest byte.
    fn add_long(&mut self, symbols: &[u8; PIECE_SLOTS], end: usize) -> u8 {
        let digits = symbols[..end].iter().rev().take_while(|&&symbol| symbol < LITERAL);
        let rows = digits
            .take(DIGITS_MAX + 1)
            .fold(1_u32, |rows, &digit| rows << 1 | u32::from(digit));
        self.long[self.long_len] = rows.to_le_bytes();
        self.long_len += 1;
        rows.to_le_bytes()[0]
    }

    /// Writes the place of each literal and the rows before it. The symbols from `len` on are digits.
    fn split(&mut self, symbols: &[u8; PIECE_SLOTS], len: usize) {
        self.len = 0;
        self.long_len = 0;
        #[cfg_attr(
            any(target_arch = "aarch64", target_arch = "x86_64"),
            expect(unsafe_code, reason = "the CPU has the features of each vector form")
        )]
        {
            cfg_select! {
                // SAFETY: the target has Neon.
                target_arch = "aarch64" => unsafe { self.split_neon(symbols, len) },
                target_arch = "x86_64" => {
                    if cpu::caps().has(AVX2) {
                        // SAFETY: the condition checked the feature.
                        unsafe { self.split_avx2(symbols, len) }
                    } else {
                        self.split_plain(symbols, len);
                    }
                }
                _ => self.split_plain(symbols, len),
            }
        }
    }

    /// Splits 64 symbols at a time. Each window starts after a literal, so it has the whole run before each of its
    /// literals.
    #[cfg_attr(
        all(target_arch = "aarch64", not(test)),
        expect(dead_code, reason = "each AArch64 CPU has Neon")
    )]
    fn split_plain(&mut self, symbols: &[u8; PIECE_SLOTS], len: usize) {
        let mut at = 0;
        while at < len
            && let Some(window) = symbols[at..].first_chunk()
        {
            let (mut literals, ones) = masks(window);
            let mut start = 0;
            while literals != 0 {
                let end = literals.trailing_zeros();
                // The symbols from the first digit up to the literal.
                let count = (ones & (literals ^ (literals - 1))) >> start;
                self.counts[self.len] = u8::try_from(count).unwrap_or_else(|_| {
                    cold_path();
                    self.add_long(symbols, at + end as usize);
                    0
                });
                self.places[self.len] = window[end as usize].wrapping_sub(1);
                self.len += 1;
                literals &= literals - 1;
                start = end + 1;
            }
            // 64 digits are too many for a run, and the caller refuses them.
            if start == 0 {
                return;
            }
            at += start as usize;
        }
    }
}

/// The rows that one store writes. So a run can write past its last row.
pub(super) const ROWS: usize = 8;

/// The place in the rows of a block. The rows of a piece are written while the next piece is read.
pub(super) struct Fill<'w> {
    rows: &'w mut [u32],
    /// For each byte value, its next row.
    next: &'w mut [u32; 256],
    /// The slot of the next row. Its byte is `front`, the literal before the next one.
    pub(super) at: usize,
    front: u8,
    /// The literals and the long runs of the piece that are done.
    done: usize,
    long: usize,
    /// The long runs of the last column.
    strips: &'w mut [Strip],
    pub(super) strips_len: usize,
}

impl<'w> Fill<'w> {
    pub(super) const fn new(
        rows: &'w mut [u32],
        next: &'w mut [u32; 256],
        at: usize,
        front: u8,
        strips: &'w mut [Strip],
        strips_len: usize,
    ) -> Self {
        Self {
            rows,
            next,
            at,
            front,
            done: 0,
            long: 0,
            strips,
            strips_len,
        }
    }

    /// Starts at the first literal of a piece.
    pub(super) const fn begin(&mut self) {
        self.done = 0;
        self.long = 0;
    }

    /// Writes the rows before each of the next literals, at most `most` of them.
    #[inline(always)]
    pub(super) fn step(&mut self, literals: &Literals<'_>, most: usize) {
        let end = literals.len.min(self.done.wrapping_add(most));
        let (mut at, mut front) = (self.at, self.front);
        let (counts, bytes) = (&literals.counts[self.done..end], &literals.bytes[self.done..end]);
        for (&count, &byte) in counts.iter().zip(bytes) {
            let mut count = u32::from(count);
            let next = &mut self.next[usize::from(front)];
            let mut entry = *next;
            let end = &mut self.rows[at..];
            // Most literals have few rows, so the first store has all of them.
            end[..ROWS].copy_from_slice(&ramp(entry));
            let first = entry;
            if count.wrapping_sub(1) >= word(ROWS) {
                if count == 0 {
                    count = u32::from_le_bytes(literals.long[self.long]);
                    self.long += 1;
                }
                if count as usize > STRIP_MIN {
                    // The slot before the first row is no row. Only a walk without words reads the other rows of a
                    // strip, so it writes them.
                    let first = at.max(1);
                    self.strips[self.strips_len] = [word(first) - 1, word(at) + count - 1, self.rows[first]];
                    self.strips_len += 1;
                } else {
                    for rows in end[ROWS..(count as usize).next_multiple_of(ROWS)].as_chunks_mut().0 {
                        entry = entry.wrapping_add(word(ROWS));
                        *rows = ramp(entry);
                    }
                }
            }
            *next = first.wrapping_add(count);
            at = at.wrapping_add(count as usize);
            front = byte;
        }
        (self.at, self.front, self.done) = (at, front, end);
    }
}

/// The entries of `ROWS` rows with the same byte.
#[inline(always)]
fn ramp(entry: u32) -> [u32; ROWS] {
    array::from_fn(|row| entry.wrapping_add(word(row)))
}

/// A bit for each of 64 symbols: the literals, and the symbols that are not zero.
#[cfg_attr(
    all(target_arch = "aarch64", not(test)),
    expect(dead_code, reason = "each AArch64 CPU has Neon")
)]
fn masks(symbols: &[u8; 64]) -> (u64, u64) {
    let (mut literals, mut ones) = (0, 0);
    for (index, word) in symbols.as_chunks().0.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        // The top bit of each byte is set if the byte is more than one, or not zero.
        let low = u64::from_ne_bytes([0x7f; 8]);
        let more = |least: u8| (((word & low) + u64::from_ne_bytes([0x80 - least; 8])) | word) & !low;
        let bits = |tops: u64| (tops >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56 << (8 * index);
        literals |= bits(more(LITERAL));
        ones |= bits(more(1));
    }
    (literals, ones)
}

#[cfg(target_arch = "x86_64")]
impl Literals<'_> {
    /// Splits 32 symbols at a time. A symbol that is not zero counts as the power of two of its place in its number.
    /// The passes take the sums of all symbols so far, modulo 256. The difference between the sums of two literals is
    /// the number of the second one.
    ///
    /// # Safety
    /// The CPU must support AVX2.
    #[target_feature(enable = "avx2")]
    fn split_avx2(&mut self, symbols: &[u8; PIECE_SLOTS], len: usize) {
        use core::arch::x86_64::{
            _mm_shuffle_epi8, _mm256_add_epi8, _mm256_alignr_epi8, _mm256_and_si256, _mm256_andnot_si256,
            _mm256_cmpeq_epi8, _mm256_max_epu8, _mm256_movemask_epi8, _mm256_permute2x128_si256,
            _mm256_permute4x64_epi64, _mm256_set_epi64x, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_shuffle_epi8,
            _mm256_slli_si256, _mm256_sub_epi8,
        };

        use super::places::{PACK, load8};
        use crate::vector::x86::{load32, store_low, store32};

        /// The slots after a literal that the stores of a window can write.
        const SLOTS: usize = 64 + 8;
        const POWERS: i64 = 0x8040_2010_0804_0201_u64.cast_signed();
        let (none, one, literal) = (
            _mm256_setzero_si256(),
            _mm256_set1_epi8(1),
            _mm256_set1_epi8(LITERAL.cast_signed()),
        );
        let powers = _mm256_set_epi64x(0, POWERS, 0, POWERS);
        let to_end = _mm256_set1_epi8(15);
        // The digits up to each symbol of the last window, back to a literal, after each step.
        let mut before = [none; 4];
        // The sum of all windows before, in each byte.
        let mut sum = none;
        self.counts[0] = 0;
        for (index, window) in symbols.as_chunks::<32>().0.iter().enumerate().take(len.div_ceil(32)) {
            let window = load32::<0, _>(window);
            let is_literal = _mm256_cmpeq_epi8(_mm256_max_epu8(window, literal), window);
            let mut digits = _mm256_andnot_si256(is_literal, one);
            // The digits up to the symbol so many places before.
            macro_rules! back {
                ($step:literal $offset:literal) => {
                    _mm256_alignr_epi8::<$offset>(
                        digits,
                        _mm256_permute2x128_si256::<0x21>(before[$step], digits),
                    )
                };
            }
            macro_rules! join {
                ($step:literal $width:literal $offset:literal) => {
                    let is_full = _mm256_cmpeq_epi8(digits, _mm256_set1_epi8($width));
                    let joined = _mm256_add_epi8(digits, _mm256_and_si256(back!($step $offset), is_full));
                    before[$step] = digits;
                    digits = joined;
                };
            }
            join!(0 1 15);
            join!(1 2 14);
            join!(2 4 12);
            let places = back!(3 15);
            before[3] = digits;
            let mut sums = _mm256_andnot_si256(_mm256_cmpeq_epi8(window, none), _mm256_shuffle_epi8(powers, places));
            let bits = |bytes| _mm256_movemask_epi8(bytes).cast_unsigned();
            let literals = bits(is_literal);
            let mut long = literals & bits(_mm256_cmpeq_epi8(places, _mm256_set1_epi8(8)));
            if long != 0 {
                cold_path();
                // The first eight digits of a long run have a sum. The literal takes it away, so its count is zero.
                let mut first = [0; 32];
                while long != 0 {
                    let end = long.trailing_zeros() as usize;
                    first[end] = self.add_long(symbols, 32 * index + end);
                    long &= long - 1;
                }
                sums = _mm256_sub_epi8(sums, load32::<0, _>(&first));
            }
            sums = _mm256_add_epi8(sums, _mm256_slli_si256::<1>(sums));
            sums = _mm256_add_epi8(sums, _mm256_slli_si256::<2>(sums));
            sums = _mm256_add_epi8(sums, _mm256_slli_si256::<4>(sums));
            sums = _mm256_add_epi8(sums, _mm256_slli_si256::<8>(sums));
            // Each half has its own sums so far, so the second one takes the last sum of the first one.
            let ends = _mm256_shuffle_epi8(sums, to_end);
            sums = _mm256_add_epi8(sums, _mm256_permute2x128_si256::<0x08>(ends, ends));
            sums = _mm256_add_epi8(sums, sum);
            sum = _mm256_permute4x64_epi64::<0xff>(_mm256_shuffle_epi8(sums, to_end));
            let (Some(counts), Some(to)) = (
                self.counts[self.len + 1..].first_chunk_mut::<SLOTS>(),
                self.places[self.len..].first_chunk_mut::<SLOTS>(),
            ) else {
                return;
            };
            let (mut part_sums, mut part_places) = ([0; 32], [0; 32]);
            store32::<0, _>(&mut part_sums, sums);
            store32::<0, _>(&mut part_places, _mm256_sub_epi8(window, one));
            let parts = part_sums.as_chunks().0.iter().zip(part_places.as_chunks().0);
            let mut at = 0;
            for ((sums, places), set) in parts.zip(literals.to_le_bytes()) {
                let (order, count) = (load8(&PACK.0[usize::from(set)]), PACK.1[usize::from(set)]);
                // A window has 32 literals at most. The mask shows the compiler that each store is in its array.
                let slots = at & 63..(at & 63) + 8;
                store_low(
                    split_array(&mut counts[slots.clone()]).0,
                    _mm_shuffle_epi8(load8(sums), order),
                );
                store_low(split_array(&mut to[slots]).0, _mm_shuffle_epi8(load8(places), order));
                at += usize::from(count);
            }
            self.len += at;
        }
        let sums = &mut self.counts[..=self.len];
        for at in 1..sums.len() {
            sums[at - 1] = sums[at].wrapping_sub(sums[at - 1]);
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl Literals<'_> {
    /// Splits 16 symbols at a time. Each step joins the digits at a symbol to as many digits before them: 1, 2, and
    /// then 4.
    ///
    /// # Safety
    /// The CPU must support Neon.
    #[target_feature(enable = "neon")]
    #[expect(unsafe_code, reason = "each store stays in its array, as its comment states")]
    fn split_neon(&mut self, symbols: &[u8; PIECE_SLOTS], len: usize) {
        use core::arch::aarch64::{
            uint8x16_t, vaddq_u8, vandq_u8, vbicq_u8, vceqq_u8, vcgtq_u8, vdupq_n_u8, vdupq_n_u64, vextq_u8,
            vget_high_u8, vget_low_u8, vgetq_lane_u16, vmaxvq_u8, vorrq_u8, vpaddq_u8, vreinterpretq_s8_u8,
            vreinterpretq_u8_u64, vreinterpretq_u16_u8, vshlq_u8, vst1_u8, vsubq_u8, vtbl1_u8,
        };

        use super::places::{PACK, load8};
        use crate::vector::aarch64::load16;

        let (none, one) = (vdupq_n_u8(0), vdupq_n_u8(1));
        let places_of_bits = vreinterpretq_u8_u64(vdupq_n_u64(0x8040_2010_0804_0201));
        // A bit for each byte that is not zero.
        let bits = |bytes: uint8x16_t| {
            let bits = vandq_u8(bytes, places_of_bits);
            let bits = vpaddq_u8(bits, bits);
            let bits = vpaddq_u8(bits, bits);
            vgetq_lane_u16::<0>(vreinterpretq_u16_u8(vpaddq_u8(bits, bits)))
        };
        // The digits before each symbol of the last window, back to a literal: their count and their value.
        let mut before = [(none, none); 4];
        for (index, window) in symbols.as_chunks::<16>().0.iter().enumerate().take(len.div_ceil(16)) {
            let window = load16::<0, _>(window);
            let is_literal = vcgtq_u8(window, one);
            let count = vaddq_u8(is_literal, one);
            let mut digits = (count, vandq_u8(window, count));
            macro_rules! join {
                ($step:literal $width:literal $offset:literal) => {
                    let (count, value) = digits;
                    let is_full = vceqq_u8(count, vdupq_n_u8($width));
                    let more = vandq_u8(vextq_u8::<$offset>(before[$step].0, count), is_full);
                    let low = vandq_u8(vextq_u8::<$offset>(before[$step].1, value), is_full);
                    before[$step] = digits;
                    digits = (
                        vaddq_u8(count, more),
                        vorrq_u8(vshlq_u8(value, vreinterpretq_s8_u8(more)), low),
                    );
                };
            }
            join!(0 1 15);
            join!(1 2 14);
            join!(2 4 12);
            let count = vextq_u8::<15>(before[3].0, digits.0);
            let value = vextq_u8::<15>(before[3].1, digits.1);
            before[3] = digits;
            let is_long = vceqq_u8(count, vdupq_n_u8(8));
            let rows = vbicq_u8(vorrq_u8(value, vshlq_u8(one, vreinterpretq_s8_u8(count))), is_long);
            let places = vsubq_u8(window, one);
            let long = vandq_u8(is_long, is_literal);
            if vmaxvq_u8(long) != 0 {
                cold_path();
                let mut long = bits(long);
                while long != 0 {
                    self.add_long(symbols, 16 * index + long.trailing_zeros() as usize);
                    long &= long - 1;
                }
            }
            let [low, high] = bits(is_literal).to_le_bytes();
            for (set, places, rows) in [
                (low, vget_low_u8(places), vget_low_u8(rows)),
                (high, vget_high_u8(places), vget_high_u8(rows)),
            ] {
                let pack = load8(&PACK.0[usize::from(set)]);
                // SAFETY: `self.len` starts at zero, and each half of a window adds at most its 8 symbols. So a store
                // ends at the end of its half or before, and the arrays have a slot for each symbol.
                unsafe {
                    vst1_u8(self.places.as_mut_ptr().add(self.len), vtbl1_u8(places, pack));
                    vst1_u8(self.counts.as_mut_ptr().add(self.len), vtbl1_u8(rows, pack));
                }
                self.len += usize::from(PACK.1[usize::from(set)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{vec, vec::Vec};

    use super::{DIGITS_MAX, LITERAL, LITERALS_BYTES, Literals, PIECE, PIECE_SLOTS};

    /// Each form of the split gives the places and the rows of a plain count. The decoder runs only one form on a CPU.
    #[test]
    fn each_form_gives_the_place_of_each_literal_and_the_rows_before_it() {
        check(|literals, symbols, len| literals.split(symbols, len));
        check(|literals, symbols, len| literals.split_plain(symbols, len));
    }

    fn check(split: impl Fn(&mut Literals<'_>, &[u8; PIECE_SLOTS], usize)) {
        let mut state = 1_u64;
        let mut random = |limit: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            usize::try_from(state >> 33).expect("31 bits") % limit
        };
        for _ in 0..4000 {
            let mut symbols = [0; PIECE_SLOTS];
            let (len, literals, long) = (random(PIECE + 1), 1 + random(8), 1 + random(60));
            let (mut places, mut counts, mut rows) = (Vec::new(), Vec::new(), Vec::new());
            let (mut count, mut digits) = (1_u32, 0);
            // The digits of a run before its next literal: few of them, or up to the longest run.
            let mut left = 0;
            for symbol in &mut symbols[..len] {
                if left > 0 && digits < DIGITS_MAX {
                    *symbol = u8::from(random(2) == 0);
                    count += (1 + u32::from(*symbol)) << digits;
                    digits += 1;
                    left -= 1;
                } else {
                    *symbol = LITERAL + random(254).to_le_bytes()[0];
                    places.push(*symbol - 1);
                    counts.push(u8::try_from(count).unwrap_or(0));
                    if count > 255 {
                        rows.push(count);
                    }
                    (count, digits) = (1, 0);
                    left = if random(long) == 0 {
                        random(DIGITS_MAX + 1)
                    } else {
                        random(8) / literals
                    };
                }
            }
            let mut memory = vec![0x5a; LITERALS_BYTES];
            let (mut taken, _) = Literals::new(&mut memory);
            split(&mut taken, &symbols, len);
            let long: Vec<u32> = taken.long[..taken.long_len]
                .iter()
                .map(|&rows| u32::from_le_bytes(rows))
                .collect();
            assert!(taken.places[..taken.len] == places, "the places of {len} symbols");
            assert!(taken.counts[..taken.len] == counts, "the rows of {len} symbols");
            assert_eq!(long, rows, "the rows of the long runs");
        }
    }
}
