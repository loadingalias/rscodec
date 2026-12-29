use core::arch::aarch64::*;

use super::{escape, simd};
use crate::vector::aarch64::{load16, store16};

/// Whether no byte needs an escape.
#[cfg(target_feature = "neon")]
#[expect(unsafe_code, reason = "the build has Neon, the feature of each call")]
#[inline(always)]
pub(super) fn clean(blocks: &[[u8; 16]]) -> bool {
    // SAFETY: the build has Neon, the feature of each call.
    unsafe {
        // The least byte, after the quote moves next to the control characters, and the backslash to zero.
        let least = blocks.iter().fold(vdupq_n_u8(u8::MAX), |least, block| {
            let bytes = load16::<0, 16>(block);
            let moved = vbicq_u8(veorq_u8(bytes, vdupq_n_u8(2)), vceqq_u8(bytes, vdupq_n_u8(b'\\')));
            vminq_u8(least, moved)
        });
        vminvq_u8(least) > b' '
    }
}

/// The letter of each short escape, and else the byte itself.
static LETTERS: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, b'b', b't', b'n', 11, b'f', b'r', 14, 15];

/// Writes the forms of a text in a JSON string, as [`escape::fill`] does.
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
pub(super) fn escape_neon(text: &str, out: &mut [u8]) -> (usize, usize) {
    escape::fill(
        text,
        out,
        |rest, last, count, out| {
            let blocks = simd::blocks(rest, last)
                .map(|(block, places)| vqtbx1q_u8(vdupq_n_u8(b' '), load16::<0, 16>(block), load16::<0, 16>(places)));
            expand(blocks, count, out)
        },
        |chunk, out| {
            let blocks = [
                load16::<0, 64>(chunk),
                load16::<16, 64>(chunk),
                load16::<32, 64>(chunk),
                load16::<48, 64>(chunk),
            ];
            expand(blocks, 64, out)
        },
    )
}

/// Writes the form of the first `count` bytes, as [`escape::fill`] needs it.
#[inline(always)]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn expand(blocks: [uint8x16_t; 4], count: usize, out: &mut [u8; escape::ROOM]) -> Result<usize, u64> {
    let (space, backslash) = (vdupq_n_u8(b' '), vdupq_n_u8(b'\\'));
    let least = |[a, b, c, d]: [uint8x16_t; 4]| vminvq_u8(vminq_u8(vminq_u8(a, b), vminq_u8(c, d)));
    // Each byte that needs an escape becomes a space or less: the quote by the change of a bit.
    let moved = blocks.map(|bytes| vbicq_u8(veorq_u8(bytes, vdupq_n_u8(2)), vceqq_u8(bytes, backslash)));
    if least(moved) > b' ' {
        for (block, dest) in blocks.into_iter().zip(out.as_chunks_mut().0) {
            store16::<0, 16>(dest, block);
        }
        return Ok(count);
    }
    let escaped = shift::bits::<false>(moved.map(|bytes| vcleq_u8(bytes, space))) & u64::MAX >> (64 - count);
    let letters = load16::<0, 16>(&LETTERS);
    let letters = blocks.map(|bytes| vqtbx1q_u8(bytes, letters, bytes));
    if least(letters) < b' ' {
        return Err(escaped);
    }
    Ok(simd::place(escaped, count, out, |eight, places, dest| {
        let places = load16::<0, 16>(places);
        let places = if eight % 2 == 0 {
            places
        } else {
            vorrq_u8(places, vdupq_n_u8(8))
        };
        store16::<0, 16>(dest, vqtbx1q_u8(backslash, letters[eight / 2], places));
    }))
}

#[cfg(target_feature = "neon")]
#[expect(
    unsafe_code,
    reason = "the build has Neon, the feature of each function that it calls"
)]
pub(super) mod digits {
    use core::arch::aarch64::{
        uint8x16_t, vcreate_u32, vdupq_n_u8, vget_lane_u64, vgetq_lane_u64, vmla_n_u32, vmlaq_n_u16, vmlaq_n_u32,
        vorrq_u8, vqdmulh_n_s32, vqdmulhq_n_s16, vqdmulhq_n_s32, vqtbl1q_u8, vreinterpret_s32_u32,
        vreinterpret_u16_u32, vreinterpret_u32_s32, vreinterpret_u64_u8, vreinterpretq_s16_u16, vreinterpretq_s32_u32,
        vreinterpretq_u8_u16, vreinterpretq_u16_s16, vreinterpretq_u16_u8, vreinterpretq_u16_u32,
        vreinterpretq_u32_s32, vreinterpretq_u64_u8, vrev64q_u8, vshll_n_u16, vshr_n_u32, vshrn_n_u16, vtstq_u8,
    };

    use crate::vector::aarch64::{load16, store16};

    static POINTS: [[u8; 16]; 16] = {
        let mut table = [[0; 16]; 16];
        let mut whole: u8 = 1;
        while whole <= 16 {
            let mut at: u8 = 0;
            while at < 16 {
                table[whole as usize - 1][at as usize] = if at < whole {
                    at
                } else if at == whole {
                    0xff
                } else {
                    at - 1
                };
                at += 1;
            }
            whole += 1;
        }
        table
    };

    #[inline(always)]
    pub(in super::super) fn sixteen(value: u64) -> (u64, u64) {
        // SAFETY: the build has Neon, the feature of `split` and of each intrinsic here.
        unsafe {
            let words = vreinterpretq_u64_u8(split(value));
            (vgetq_lane_u64::<0>(words), vgetq_lane_u64::<1>(words))
        }
    }

    #[inline(always)]
    pub(in super::super) fn mantissa(digits: u64, extra: u8, whole: usize, dest: &mut [u8]) -> usize {
        // SAFETY: the build has Neon, the feature of `text`, `load16`, `store`, and `vqtbl1q_u8`.
        let count = unsafe {
            let (text, count) = text(digits, extra);
            store(dest, 1, text);
            store(dest, 0, vqtbl1q_u8(text, load16::<0, 16>(&POINTS[whole - 1])));
            count
        };
        dest[whole] = b'.';
        dest[17] = b'0' + extra;
        count
    }

    #[inline(always)]
    pub(in super::super) fn plain(digits: u64, extra: u8, at: usize, dest: &mut [u8]) -> usize {
        // SAFETY: the build has Neon, the feature of `text` and `store`.
        let count = unsafe {
            let (text, count) = text(digits, extra);
            store(dest, at, text);
            count
        };
        dest[at + 16] = b'0' + extra;
        count
    }

    #[inline(always)]
    /// # Safety
    /// The CPU must support Neon.
    #[target_feature(enable = "neon")]
    fn text(digits: u64, extra: u8) -> (uint8x16_t, usize) {
        let values = split(digits);
        let nonzero = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(vtstq_u8(
            values, values,
        )))));
        let count = 17 - ((nonzero >> 4 | u64::from(extra != 0) << 63).leading_zeros() / 4) as usize;
        (vorrq_u8(values, vdupq_n_u8(b'0')), count)
    }

    #[inline(always)]
    /// # Safety
    /// The CPU must support Neon.
    #[target_feature(enable = "neon")]
    fn store(dest: &mut [u8], at: usize, bytes: uint8x16_t) {
        if let Some(dest) = dest.get_mut(at..).and_then(<[u8]>::first_chunk_mut::<16>) {
            store16::<0, 16>(dest, bytes);
        }
    }

    /// Each step splits each lane into its quotient and its remainder by a power of 10, the
    /// remainder in the low half of the lane. A doubling multiply that keeps the high half gives
    /// each quotient: `x / 10^4` is `(2x × 109_951_163) >> 41` for `x < 10^8`, `x / 100` is
    /// `(2x × 21_474_837) >> 32` for `x < 10^4`, and `x / 10` is `(2x × 3_277) >> 16` for
    /// `x < 100`. Thus each half has its digits from the last, and a reverse of each half gives them
    /// from the first: the digit values of `value`, under 10^16, the first in lane 0.
    #[inline(always)]
    /// # Safety
    /// The CPU must support Neon.
    #[target_feature(enable = "neon")]
    fn split(value: u64) -> uint8x16_t {
        let (high, low) = (value / 100_000_000, value % 100_000_000);
        let halves = vcreate_u32(low << 32 | high);
        let fourths = vshr_n_u32::<9>(vreinterpret_u32_s32(vqdmulh_n_s32(
            vreinterpret_s32_u32(halves),
            109_951_163,
        )));
        let fourths = vmla_n_u32(halves, fourths, (1 << 16) - 10_000);
        let fourths = vshll_n_u16::<0>(vreinterpret_u16_u32(fourths));
        let pairs = vreinterpretq_u32_s32(vqdmulhq_n_s32(vreinterpretq_s32_u32(fourths), 21_474_837));
        let pairs = vreinterpretq_u16_u32(vmlaq_n_u32(fourths, pairs, (1 << 16) - 100));
        let tens = vreinterpretq_u16_s16(vqdmulhq_n_s16(vreinterpretq_s16_u16(pairs), 3_277));
        vrev64q_u8(vreinterpretq_u8_u16(vmlaq_n_u16(pairs, tens, (1 << 8) - 10)))
    }
}

/// The prefix XOR of `bits` by PMULL. LLVM moves the bits with the general FMOV, which is not on
/// the DIT list, so the secret class moves them with INS and UMOV.
#[inline]
/// # Safety
/// The CPU must support NEON, AES.
#[target_feature(enable = "neon,aes")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low 64 bits of the product are the result"
)]
fn pmull_prefix_xor<const SECRET: bool>(bits: u64) -> u64 {
    if SECRET {
        crate::vector::aarch64::prefix_xor_pmull(bits)
    } else {
        core::arch::aarch64::vmull_p64(bits, u64::MAX) as u64
    }
}

#[inline(always)]
fn shift_prefix_xor<const SECRET: bool>(bits: u64) -> u64 {
    super::block::prefix_xor(bits)
}

macro_rules! kernel {
    ($name:ident, $features:literal, $prefix_xor:ident) => {
        pub(super) mod $name {
            use core::arch::aarch64::*;

            use super::super::{
                block::{self, Block, Carry, Classes},
                simd,
            };
            use crate::vector::aarch64::{load16, low64, max_byte, table64};

            #[inline(never)]
            #[doc = concat!("# Safety\nThe CPU must support ", $features, ".")]
            #[target_feature(enable = $features)]
            pub(in super::super) fn block<const SECRET: bool>(input: &[u8], start: usize, carry: Carry) -> Block {
                let (bytes, before) = (&input[start..], block::before(input, start));
                block::scan(classify::<SECRET>(bytes, before), carry, |bits| {
                    super::$prefix_xor::<SECRET>(bits)
                })
            }

            #[inline]
            #[doc = concat!("# Safety\nThe CPU must support ", $features, ".")]
            #[target_feature(enable = $features)]
            fn classify<const SECRET: bool>(rest: &[u8], before: u32) -> Classes {
                let load = |bytes: &[u8; 64]| {
                    let uint8x16x4_t(a, b, c, d) = table64::<0, 64>(bytes);
                    [a, b, c, d]
                };
                let mut tail = None;
                let quarters = match rest.first_chunk() {
                    Some(bytes) => load(bytes),
                    // From general registers, LLVM moves the words with FMOV, which is not on the DIT list.
                    None if SECRET => load(block::copied(rest, &mut tail)),
                    None => {
                        let words = block::tail(rest);
                        core::array::from_fn(|index| {
                            let (low, high) = (vcreate_u64(words[2 * index]), vcreate_u64(words[2 * index + 1]));
                            vreinterpretq_u8_u64(vcombine_u64(low, high))
                        })
                    }
                };
                let (whitespace, structural) = (
                    load16::<0, 16>(&simd::WHITESPACE),
                    load16::<0, 16>(&simd::STRUCTURAL),
                );
                let nibble = vdupq_n_u8(0x0f);
                let control = bits::<SECRET>(quarters.map(|quarter| vcltq_u8(quarter, vdupq_n_u8(0x20))));
                let curly = bits::<SECRET>(quarters.map(|quarter| {
                    let entry = vqtbl1q_u8(structural, vandq_u8(quarter, nibble));
                    vceqq_u8(entry, vorrq_u8(quarter, vdupq_n_u8(0x20)))
                }));
                Classes {
                    structural: curly & !control,
                    whitespace: bits::<SECRET>(
                        quarters.map(|quarter| vceqq_u8(vqtbl1q_u8(whitespace, vandq_u8(quarter, nibble)), quarter)),
                    ),
                    quote: bits::<SECRET>(quarters.map(|quarter| vceqq_u8(quarter, vdupq_n_u8(b'"')))),
                    backslash: bits::<SECRET>(quarters.map(|quarter| vceqq_u8(quarter, vdupq_n_u8(b'\\')))),
                    control,
                    utf8_error: utf8_error::<SECRET>(quarters, before),
                }
            }

            #[inline]
            #[doc = concat!("# Safety\nThe CPU must support ", $features, ".")]
            #[target_feature(enable = $features)]
            pub(super) fn bits<const SECRET: bool>(lanes: [uint8x16_t; 4]) -> u64 {
                const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
                let weights = load16::<0, 16>(&WEIGHTS);
                let [a, b, c, d] = lanes.map(|lane| vandq_u8(lane, weights));
                let sums = vpaddq_u8(vpaddq_u8(a, b), vpaddq_u8(c, d));
                let sums = vpaddq_u8(sums, sums);
                // LLVM moves a lane with the general FMOV, which is not on the DIT list.
                if SECRET {
                    low64(sums)
                } else {
                    vgetq_lane_u64::<0>(vreinterpretq_u64_u8(sums))
                }
            }

            #[inline]
            #[doc = concat!("# Safety\nThe CPU must support ", $features, ".")]
            #[target_feature(enable = $features)]
            fn utf8_error<const SECRET: bool>(quarters: [uint8x16_t; 4], before: u32) -> bool {
                let max = |bytes| if SECRET { max_byte(bytes) } else { vmaxvq_u8(bytes) };
                let [a, b, c, d] = quarters;
                if max(vorrq_u8(vorrq_u8(a, b), vorrq_u8(c, d))) < 0x80 {
                    return block::ends_incomplete(before);
                }
                let tables =
                    [block::FIRST_HIGH, block::FIRST_LOW, block::SECOND_HIGH].map(|table| load16::<0, 16>(&table));
                let previous = vreinterpretq_u8_u32(vsetq_lane_u32::<3>(before, vdupq_n_u32(0)));
                let error = vorrq_u8(
                    vorrq_u8(
                        check::<SECRET>(a, previous, tables),
                        check::<SECRET>(b, a, tables),
                    ),
                    vorrq_u8(check::<SECRET>(c, b, tables), check::<SECRET>(d, c, tables)),
                );
                max(error) != 0
            }

            #[inline]
            #[doc = concat!("# Safety\nThe CPU must support ", $features, ".")]
            #[target_feature(enable = $features)]
            fn check<const SECRET: bool>(
                input: uint8x16_t,
                previous: uint8x16_t,
                [first_high, first_low, second_high]: [uint8x16_t; 3],
            ) -> uint8x16_t {
                let (first, second, third) = (
                    vextq_u8::<13>(previous, input),
                    vextq_u8::<14>(previous, input),
                    vextq_u8::<15>(previous, input),
                );
                let pair = vandq_u8(
                    vandq_u8(
                        vqtbl1q_u8(first_high, vshrq_n_u8::<4>(third)),
                        vqtbl1q_u8(first_low, vandq_u8(third, vdupq_n_u8(0x0f))),
                    ),
                    vqtbl1q_u8(second_high, vshrq_n_u8::<4>(input)),
                );
                // UQSUB is not on the DIT list, so the secret class compares to get the bit of each
                // third or fourth byte.
                let continues = if SECRET {
                    vorrq_u8(
                        vcgeq_u8(second, vdupq_n_u8(0xe0)),
                        vcgeq_u8(first, vdupq_n_u8(0xf0)),
                    )
                } else {
                    vorrq_u8(
                        vqsubq_u8(second, vdupq_n_u8(0x60)),
                        vqsubq_u8(first, vdupq_n_u8(0x70)),
                    )
                };
                veorq_u8(vandq_u8(continues, vdupq_n_u8(0x80)), pair)
            }
        }
    };
}

kernel!(pmull, "neon,aes", pmull_prefix_xor);

kernel!(shift, "neon", shift_prefix_xor);
