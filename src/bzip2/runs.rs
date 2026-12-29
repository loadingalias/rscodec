//! The expansion of the runs in the text of a block. Four equal bytes start a run, and the byte after them counts the
//! rest of it.
//!
//! The steps take a piece of the text at a time. First, masks find each start of a run in the piece, and the starts go
//! to a list. Then a loop follows the list: it copies the bytes before a run, and writes the run. The list stays for
//! the next call when the output is full.

use core::hint::cold_path;

use super::{ErrorKind, block::word};
#[cfg(target_arch = "x86_64")]
use crate::cpu::{
    self, Caps,
    x86::{AVX2, AVX512BW, AVX512VBMI2, BMI1, BMI2, LZCNT, POPCNT},
};

/// The equal bytes that start a run.
const RUN: usize = 4;

/// The bytes in which one mask finds each start of a run. The mask has 64 bits, and a start takes three of them.
const WINDOW: usize = 64 - (RUN - 2);

/// The windows of a piece.
const WINDOWS: usize = 64;

/// The slots for the runs of a window.
const SLOTS: usize = 16;

/// The most runs of a piece, and the slots that a window writes past them.
const STARTS: usize = WINDOWS * WINDOW.div_ceil(RUN + 1) + SLOTS;

/// The bytes that a step copies at one time, and the bytes that it fills. Most steps need no more.
const COPY: usize = 64;
const FILL: usize = 32;
const _: () = assert!(FILL <= COPY);

/// The bytes that a mask or a copy can read past the end of the text.
const SLACK: usize = 64;

/// The place in the text of a block.
pub(super) struct Runs {
    /// The output takes `copies` of `byte`, and then the text from `at` on.
    copies: usize,
    byte: u8,
    at: usize,
    /// The start and the end of the piece of the text.
    start: usize,
    end: usize,
    /// The places of the runs in the piece, `count` of them. The next one is `next`.
    places: [u16; STARTS],
    next: usize,
    count: usize,
}

impl Runs {
    pub(super) const fn new() -> Self {
        Self {
            copies: 0,
            byte: 0,
            at: 0,
            start: 0,
            end: 0,
            places: [0; STARTS],
            next: 0,
            count: 0,
        }
    }

    /// Starts at the first byte of a text.
    pub(super) const fn begin(&mut self) {
        (self.copies, self.at, self.end, self.next, self.count) = (0, 0, 0, 0, 0);
    }

    /// What is left of the text: copies of a byte, and then the text from a place on.
    pub(super) const fn rest(&self) -> (usize, u8, usize) {
        (self.copies, self.byte, self.at)
    }

    /// Goes on with copies of a byte, and then with a text from its first byte on.
    pub(super) const fn go_on(&mut self, copies: usize, byte: u8) {
        self.begin();
        (self.copies, self.byte) = (copies, byte);
    }

    /// Writes the text with expanded runs. The text is the first `len` bytes of `memory`, which has `SLACK` bytes more.
    /// Gives the count of the bytes, and whether the text ended.
    pub(super) fn write(&mut self, memory: &[u8], len: usize, output: &mut [u8]) -> Result<(usize, bool), ErrorKind> {
        let mut written = 0;
        loop {
            let count = self.copies.min(output.len() - written);
            output[written..written + count].fill(self.byte);
            self.copies -= count;
            written += count;
            if self.copies != 0 {
                return Ok((written, false));
            }
            written += self.steps(memory, len, &mut output[written..]);
            // The next step does not fit in the output, or the text ends.
            let run = self.places[self.next..self.count].first();
            let run = run.map(|&place| self.start + usize::from(place));
            let end = run.unwrap_or_else(|| self.end.max(self.at));
            let count = (end - self.at).min(output.len() - written);
            output[written..written + count].copy_from_slice(&memory[self.at..self.at + count]);
            self.at += count;
            written += count;
            if self.at < end {
                return Ok((written, false));
            }
            if let Some(run) = run {
                let Some(&count) = memory[..len].get(run + RUN) else {
                    // The refusal comes after the bytes before it.
                    return if written == 0 {
                        Err(ErrorKind::Run)
                    } else {
                        Ok((written, false))
                    };
                };
                (self.copies, self.byte) = (RUN + usize::from(count), memory[run]);
                self.at = run + RUN + 1;
                self.next += 1;
            } else if end == len {
                return Ok((written, true));
            }
        }
    }

    /// Writes the text in whole steps, while the output has the room for each. Gives the count of the bytes.
    fn steps(&mut self, memory: &[u8], len: usize, output: &mut [u8]) -> usize {
        #[cfg(target_arch = "x86_64")]
        #[expect(unsafe_code, reason = "each copy runs only on a CPU that has its features")]
        if cpu::caps().has(AVX512) {
            // SAFETY: the condition checked the features.
            return unsafe { self.steps_avx512(memory, len, output) };
        } else if cpu::caps().has(AVX2_BITS) {
            // SAFETY: the condition checked the features.
            return unsafe { self.steps_avx2(memory, len, output) };
        }
        self.steps_with(memory, len, output, equal_pairs, add_places)
    }

    /// [`Self::steps_with`] with AVX-512.
    ///
    /// # Safety
    /// The CPU must support the features of `AVX512`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,avx512bw,avx512vbmi2,bmi1,bmi2,lzcnt,popcnt")]
    fn steps_avx512(&mut self, memory: &[u8], len: usize, output: &mut [u8]) -> usize {
        self.steps_with(
            memory,
            len,
            output,
            |bytes| equal_pairs_avx512(bytes),
            |at, starts, places| add_places_avx512(at, starts, places),
        )
    }

    /// [`Self::steps_with`] compiled for AVX2 and the instructions that count and move bits.
    ///
    /// # Safety
    /// The CPU must support the features of `AVX2_BITS`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
    fn steps_avx2(&mut self, memory: &[u8], len: usize, output: &mut [u8]) -> usize {
        self.steps_with(memory, len, output, |bytes| equal_pairs_avx2(bytes), add_places)
    }

    /// `equal_pairs` gives a bit for each of 64 bytes that equals the byte after it. `add` is a form of [`add_places`].
    #[inline(always)]
    fn steps_with(
        &mut self,
        memory: &[u8],
        len: usize,
        output: &mut [u8],
        equal_pairs: impl Fn(&[u8; 65]) -> u64,
        add: impl Fn(usize, u64, &mut [u16; SLOTS]),
    ) -> usize {
        assert!(memory.len() >= len + SLACK);
        let mut written = 0;
        while self.at < len {
            if self.at >= self.end {
                let left = len - self.at;
                let windows = left.div_ceil(WINDOW).min(WINDOWS);
                self.count = starts(&memory[self.at..], windows, &mut self.places, &equal_pairs, &add);
                // The bytes after the text can end a run of it, or start one. The text has neither.
                while let Some(&place) = self.places[..self.count].last()
                    && usize::from(place) + RUN > left
                {
                    self.count -= 1;
                }
                self.next = 0;
                self.start = self.at;
                self.end = len.min(self.at + windows * WINDOW);
            }
            let text = &memory[self.start..];
            // A run before this place has its count in the text.
            let limit = (len - self.start).saturating_sub(RUN);
            let mut at = self.at - self.start;
            for &place in &self.places[self.next..self.count] {
                let place = usize::from(place);
                assert!(at <= place);
                if place >= limit {
                    break;
                }
                let before = place - at;
                #[expect(unsafe_code, reason = "a check for each copy costs as much as the copy")]
                // SAFETY: the text has the count after the run, and the memory has `SLACK` bytes after the text. So it
                // has `COPY` bytes from each place up to `place`. The output has `before + run + COPY` bytes from
                // `written` on. A copy starts at most at `before`, and the run starts there.
                unsafe {
                    const { assert!(COPY <= SLACK) };
                    let from = text.as_ptr().add(at);
                    let run = RUN + usize::from(*from.add(before + RUN));
                    if output.len() - written < before + run + COPY {
                        break;
                    }
                    let to = output.as_mut_ptr().add(written);
                    let mut done = 0;
                    // The last copy writes more, and the run writes over it.
                    loop {
                        let bytes = from.add(done).cast::<[u8; COPY]>().read();
                        to.add(done).cast::<[u8; COPY]>().write(bytes);
                        done += COPY;
                        if done >= before {
                            break;
                        }
                    }
                    let (byte, to) = (*from.add(before), to.add(before));
                    to.cast::<[u8; FILL]>().write([byte; FILL]);
                    if run > FILL {
                        to.write_bytes(byte, run);
                    }
                    written += before + run;
                }
                at = place + RUN + 1;
                self.next += 1;
            }
            self.at = self.start + at;
            if self.next < self.count {
                break;
            }
            let count = self.end.saturating_sub(self.at).min(output.len() - written);
            output[written..written + count].copy_from_slice(&memory[self.at..self.at + count]);
            written += count;
            self.at += count;
            if self.at < self.end {
                break;
            }
        }
        written
    }
}

/// The starts of runs in a window, from the bytes that equal the next one. `skip` has the bits that belong to the run
/// before.
#[inline(always)]
fn firsts(pairs: u64, skip: &mut u32) -> u64 {
    let starts = pairs & pairs >> 1 & pairs >> 2 & u64::MAX << *skip;
    // More than four equal bytes give several bits, and the run starts at the first one. The four bits after it are in
    // the run.
    let mut firsts = starts & !(starts << 1);
    let within = firsts.wrapping_mul(0b11110);
    if firsts & within | starts & !(firsts | within) != 0 {
        cold_path();
        firsts = 0;
        let mut left = starts;
        while left != 0 {
            let start = left.trailing_zeros();
            firsts |= 1 << start;
            left &= u64::MAX.checked_shl(start + word(RUN + 1)).unwrap_or(0);
        }
    }
    *skip = u64::BITS - (firsts >> (WINDOW - RUN)).leading_zeros();
    firsts
}

/// A place in a piece.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a piece has less than 2^12 bytes")]
const fn place(at: usize) -> u16 {
    const { assert!(WINDOWS * WINDOW < 1 << 12) };
    at as u16
}

/// Finds the runs in the first windows of a text. Gives their count.
#[inline(always)]
fn starts(
    text: &[u8],
    windows: usize,
    places: &mut [u16; STARTS],
    equal_pairs: impl Fn(&[u8; 65]) -> u64,
    add: impl Fn(usize, u64, &mut [u16; SLOTS]),
) -> usize {
    let (mut count, mut skip) = (0, 0);
    for at in (0..windows * WINDOW).step_by(WINDOW) {
        let starts = firsts(text[at..].first_chunk().map_or(0, &equal_pairs), &mut skip);
        if let Some(places) = places[count..].first_chunk_mut() {
            add(at, starts, places);
        }
        count += starts.count_ones() as usize;
    }
    count
}

/// Writes the places of the runs of the window at `at`, four at a time. The slots after them can change too.
#[inline(always)]
fn add_places(at: usize, starts: u64, places: &mut [u16; SLOTS]) {
    let mut left = starts;
    for places in places.as_chunks_mut::<4>().0 {
        if left == 0 {
            break;
        }
        for slot in places {
            *slot = place(at + left.trailing_zeros() as usize);
            left &= left.wrapping_sub(1);
        }
    }
}

/// The features of [`Runs::steps_avx2`].
#[cfg(target_arch = "x86_64")]
const AVX2_BITS: Caps = AVX2.union(BMI1).union(BMI2).union(LZCNT).union(POPCNT);

/// The features of [`Runs::steps_avx512`].
#[cfg(target_arch = "x86_64")]
const AVX512: Caps = AVX2_BITS.union(AVX512BW).union(AVX512VBMI2);

/// [`add_places`] with AVX-512, in one step.
///
/// # Safety
/// The CPU must support AVX512BW and AVX512VBMI2.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx512bw,avx512vbmi2")]
fn add_places_avx512(at: usize, starts: u64, places: &mut [u16; SLOTS]) {
    use core::arch::x86_64::{
        _mm256_add_epi16, _mm256_cvtepu8_epi16, _mm256_set1_epi16, _mm256_storeu_si256, _mm512_castsi512_si128,
        _mm512_maskz_compress_epi8,
    };

    use super::places::LANES;
    use crate::vector::x86::load64;

    let lanes = _mm512_maskz_compress_epi8(starts, load64::<0, _>(&LANES));
    let found = _mm256_add_epi16(
        _mm256_cvtepu8_epi16(_mm512_castsi512_si128(lanes)),
        _mm256_set1_epi16(place(at).cast_signed()),
    );
    #[expect(unsafe_code, reason = "the slots have the bytes of the store")]
    // SAFETY: 16 slots of two bytes are 32 bytes.
    unsafe {
        _mm256_storeu_si256(places.as_mut_ptr().cast(), found);
    }
}

/// A bit for each of 64 bytes that equals the byte after it.
#[inline(always)]
#[cfg_attr(
    any(target_arch = "aarch64", target_arch = "x86_64"),
    expect(unsafe_code, reason = "the target has the feature of the vector form")
)]
fn equal_pairs(bytes: &[u8; 65]) -> u64 {
    cfg_select! {
        // SAFETY: the target has Neon.
        target_arch = "aarch64" => unsafe { equal_pairs_neon(bytes) },
        // SAFETY: each x86-64 CPU has SSE2.
        target_arch = "x86_64" => unsafe { equal_pairs_sse2(bytes) },
        _ => {
            let word = |at: usize| u64::from_le_bytes(core::array::from_fn(|byte| bytes[at + byte]));
            (0..8).fold(0, |pairs, index| {
                let differs = word(8 * index) ^ word(8 * index + 1);
                let low = u64::from_ne_bytes([0x7f; 8]);
                // The top bit of each byte is set if the byte is zero.
                let zeros = !(((differs & low) + low) | differs | low);
                pairs | (zeros >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56 << (8 * index)
            })
        }
    }
}

/// [`equal_pairs`] with Neon.
///
/// # Safety
/// The CPU must support Neon.
#[cfg(target_arch = "aarch64")]
#[inline]
#[target_feature(enable = "neon")]
fn equal_pairs_neon(bytes: &[u8; 65]) -> u64 {
    use core::arch::aarch64::{
        uint8x16_t, vandq_u8, vceqq_u8, vdupq_n_u64, vgetq_lane_u64, vpaddq_u8, vreinterpretq_u8_u64,
        vreinterpretq_u64_u8,
    };

    use crate::vector::aarch64::load16;

    let places = vreinterpretq_u8_u64(vdupq_n_u64(0x8040_2010_0804_0201));
    let pairs = |low: uint8x16_t, next: uint8x16_t| vandq_u8(vceqq_u8(low, next), places);
    let first = vpaddq_u8(
        pairs(load16::<0, _>(bytes), load16::<1, _>(bytes)),
        pairs(load16::<16, _>(bytes), load16::<17, _>(bytes)),
    );
    let second = vpaddq_u8(
        pairs(load16::<32, _>(bytes), load16::<33, _>(bytes)),
        pairs(load16::<48, _>(bytes), load16::<49, _>(bytes)),
    );
    let all = vpaddq_u8(first, second);
    vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(all, all)))
}

/// [`equal_pairs`] with SSE2.
///
/// # Safety
/// The CPU must support SSE2.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
fn equal_pairs_sse2(bytes: &[u8; 65]) -> u64 {
    use core::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_movemask_epi8};

    use crate::vector::x86::load16;

    let pairs = |low: __m128i, next: __m128i| u64::from(_mm_movemask_epi8(_mm_cmpeq_epi8(low, next)).cast_unsigned());
    pairs(load16::<0, _>(bytes), load16::<1, _>(bytes))
        | pairs(load16::<16, _>(bytes), load16::<17, _>(bytes)) << 16
        | pairs(load16::<32, _>(bytes), load16::<33, _>(bytes)) << 32
        | pairs(load16::<48, _>(bytes), load16::<49, _>(bytes)) << 48
}

/// [`equal_pairs`] with AVX-512.
///
/// # Safety
/// The CPU must support AVX512BW.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx512bw")]
fn equal_pairs_avx512(bytes: &[u8; 65]) -> u64 {
    use core::arch::x86_64::_mm512_cmpeq_epi8_mask;

    use crate::vector::x86::load64;

    _mm512_cmpeq_epi8_mask(load64::<0, _>(bytes), load64::<1, _>(bytes))
}

/// [`equal_pairs`] with AVX2.
///
/// # Safety
/// The CPU must support AVX2.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
fn equal_pairs_avx2(bytes: &[u8; 65]) -> u64 {
    use core::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_movemask_epi8};

    use crate::vector::x86::load32;

    let pairs =
        |low: __m256i, next: __m256i| u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(low, next)).cast_unsigned());
    pairs(load32::<0, _>(bytes), load32::<1, _>(bytes)) | pairs(load32::<32, _>(bytes), load32::<33, _>(bytes)) << 32
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{vec, vec::Vec};

    use super::{ErrorKind, RUN, Runs, SLACK, add_places, equal_pairs};

    /// Each form of the steps gives the start of the plain expansion. The decoder runs only one form on a CPU.
    #[test]
    fn each_form_expands_the_runs_of_the_text_that_it_takes() {
        check(|runs, memory, len, output| runs.steps_with(memory, len, output, equal_pairs, add_places));
        #[cfg(target_arch = "x86_64")]
        #[expect(unsafe_code, reason = "the CPU has the features of each form")]
        {
            let caps = crate::cpu::caps();
            if caps.has(super::AVX2_BITS) {
                // SAFETY: the condition checked the features.
                check(|runs, memory, len, output| unsafe { runs.steps_avx2(memory, len, output) });
            }
            if caps.has(super::AVX512) {
                // SAFETY: the condition checked the features.
                check(|runs, memory, len, output| unsafe { runs.steps_avx512(memory, len, output) });
            }
        }
    }

    fn check(steps: impl Fn(&mut Runs, &[u8], usize, &mut [u8]) -> usize) {
        let (mut random, mut taken) = (random(), 0);
        for _ in 0..3000 {
            let (memory, len) = text(&mut random, 9000);
            let (mut runs, mut output) = (Runs::new(), vec![0; random(40_000)]);
            let written = steps(&mut runs, &memory, len, &mut output);
            let expected = (output[..written].to_vec(), Ok(()));
            assert!(expand(&memory[..runs.at]) == expected, "{} of {len} bytes", runs.at);
            taken += runs.at;
        }
        assert!(taken > 3_000_000, "the steps take most of the text: {taken}");
    }

    /// The output can end at each byte of the text and of its runs.
    #[test]
    fn any_pieces_of_the_output_give_the_plain_expansion() {
        let mut random = random();
        for _ in 0..3000 {
            let (memory, len) = text(&mut random, 600);
            let (mut runs, mut bytes, most) = (Runs::new(), Vec::new(), 1 + random(400));
            let end = loop {
                let mut output = vec![0; 1 + random(most)];
                match runs.write(&memory, len, &mut output) {
                    Ok((count, is_end)) => {
                        bytes.extend_from_slice(&output[..count]);
                        if is_end {
                            break Ok(());
                        }
                    }
                    Err(kind) => break Err(kind),
                }
            };
            assert!(expand(&memory[..len]) == (bytes, end), "{len} bytes");
        }
    }

    fn random() -> impl FnMut(usize) -> usize {
        let mut state = 1_u64;
        move |limit| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            usize::try_from(state >> 33).expect("31 bits") % limit
        }
    }

    /// A text and the bytes after it, and the length of the text. Few values give many runs, also from the text into
    /// the bytes after it, and a count can equal the byte of its run.
    fn text(random: &mut impl FnMut(usize) -> usize, limit: usize) -> (Vec<u8>, usize) {
        let (len, values, rare) = (random(limit), 1 + random(5), 1 + random(300));
        let memory = (0..len + SLACK)
            .map(|_| if random(rare) == 0 { random(256) } else { random(values) }.to_le_bytes()[0])
            .collect();
        (memory, len)
    }

    /// The plain expansion of a text. A run without its count gives no byte.
    fn expand(text: &[u8]) -> (Vec<u8>, Result<(), ErrorKind>) {
        let (mut bytes, mut equal) = (Vec::new(), 0);
        for &byte in text {
            if equal == RUN {
                let last = bytes[bytes.len() - 1];
                bytes.extend(core::iter::repeat_n(last, usize::from(byte)));
                equal = 0;
            } else {
                equal = if bytes.last() == Some(&byte) && equal > 0 {
                    equal + 1
                } else {
                    1
                };
                bytes.push(byte);
            }
        }
        if equal < RUN {
            return (bytes, Ok(()));
        }
        bytes.truncate(bytes.len() - RUN);
        (bytes, Err(ErrorKind::Run))
    }
}
