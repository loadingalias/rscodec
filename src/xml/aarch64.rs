use core::arch::aarch64::*;

use super::kernel::{ALLOWED, ESCAPE_TEXT, ESCAPE_VALUE, Masks, NAME_HIGH, NAME_LOW, TEXT, VALUE};
use crate::vector::aarch64::{load16, table64};

#[inline(never)]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
pub(super) fn masks(text: &[u8], start: usize, masks: &mut Masks) {
    let rest = &text[start..];
    let mut tail = [b' '; 64];
    let bytes = rest.first_chunk().unwrap_or_else(|| {
        tail[..rest.len()].copy_from_slice(rest);
        &tail
    });
    let uint8x16x4_t(a, b, c, d) = table64::<0, 64>(bytes);
    let quarters = [a, b, c, d];
    let (text, value, low, high) = (
        load16::<0, 16>(&TEXT),
        load16::<0, 16>(&VALUE),
        load16::<0, 16>(&NAME_LOW),
        load16::<0, 16>(&NAME_HIGH),
    );
    // A table lookup gives zero for an index past 15, so each lookup by the low nibble masks it.
    let nibbles = quarters.map(|quarter| vandq_u8(quarter, vdupq_n_u8(0x0f)));
    let member = |table: uint8x16_t, index: usize| vceqq_u8(vqtbl1q_u8(table, nibbles[index]), quarters[index]);
    *masks = [
        bits(core::array::from_fn(|index| {
            vorrq_u8(member(text, index), vceqq_u8(quarters[index], vdupq_n_u8(b'\r')))
        })),
        bits(core::array::from_fn(|index| member(value, index))),
        bits(core::array::from_fn(|index| {
            let high = vqtbl1q_u8(high, vshrq_n_u8::<4>(quarters[index]));
            vceqzq_u8(vandq_u8(vqtbl1q_u8(low, nibbles[index]), high))
        })),
    ];
}

/// The bit of each byte of `lanes` that is all ones.
#[inline]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn bits(lanes: [uint8x16_t; 4]) -> u64 {
    const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    let weights = load16::<0, 16>(&WEIGHTS);
    let [a, b, c, d] = lanes.map(|lane| vandq_u8(lane, weights));
    let sums = vpaddq_u8(vpaddq_u8(a, b), vpaddq_u8(c, d));
    vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(sums, sums)))
}

#[inline(never)]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
pub(super) fn suspect(bytes: &[u8]) -> usize {
    let allowed = load16::<0, 16>(&ALLOWED);
    // A control byte past 15 has no entry, so no such byte is allowed.
    let suspect = |quarter: uint8x16_t| {
        let control = vcltq_u8(quarter, vdupq_n_u8(0x20));
        let allowed = vceqq_u8(vqtbl1q_u8(allowed, quarter), quarter);
        vorrq_u8(vbicq_u8(control, allowed), vceqq_u8(quarter, vdupq_n_u8(0xef)))
    };
    let (blocks, _) = bytes.as_chunks::<64>();
    for (index, block) in blocks.iter().enumerate() {
        let uint8x16x4_t(a, b, c, d) = table64::<0, 64>(block);
        let any = vorrq_u8(vorrq_u8(suspect(a), suspect(b)), vorrq_u8(suspect(c), suspect(d)));
        if vmaxvq_u8(any) != 0 {
            return 64 * index;
        }
    }
    64 * blocks.len()
}

/// The bytes of a block of 16 that the writer escapes, refuses, or checks, four bits each. Text has `<`, `&`, `>`,
/// the byte 0xef, and each control byte other than tab and line feed. A value also has `"`, tab, and line feed.
#[cfg(target_feature = "neon")]
#[inline(always)]
#[expect(unsafe_code, reason = "the build has Neon, the feature of `scan`")]
pub(super) fn specials<const VALUE: bool>(block: &[u8; 16]) -> u64 {
    // SAFETY: as above.
    unsafe { scan::<VALUE>(block) }
}

#[cfg(target_feature = "neon")]
#[inline(always)]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn scan<const VALUE: bool>(block: &[u8; 16]) -> u64 {
    let bytes = load16::<0, 16>(block);
    let nibbles = vandq_u8(bytes, vdupq_n_u8(0x0f));
    let control = vcltq_u8(bytes, vdupq_n_u8(0x20));
    let found = if VALUE {
        vorrq_u8(
            vceqq_u8(vqtbl1q_u8(load16::<0, 16>(&ESCAPE_VALUE), nibbles), bytes),
            control,
        )
    } else {
        let allowed = vceqq_u8(vqtbl1q_u8(load16::<0, 16>(&ALLOWED), nibbles), bytes);
        vorrq_u8(
            vceqq_u8(vqtbl1q_u8(load16::<0, 16>(&ESCAPE_TEXT), nibbles), bytes),
            vbicq_u8(control, allowed),
        )
    };
    // Four bits for each byte: the narrowing shift keeps the middle byte of each 16-bit lane.
    vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(found))))
}

/// Whether each byte of the words `low` and `high` is an ASCII `NameChar` other than the colon.
#[cfg(target_feature = "neon")]
#[inline(always)]
#[expect(unsafe_code, reason = "the build has Neon, the feature of `name_scan`")]
pub(super) fn name_chars(low: u64, high: u64) -> bool {
    // SAFETY: as above.
    unsafe { name_scan(vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(low), vcreate_u64(high)))) }
}

#[cfg(target_feature = "neon")]
#[inline(always)]
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn name_scan(bytes: uint8x16_t) -> bool {
    let low = vqtbl1q_u8(load16::<0, 16>(&NAME_LOW), vandq_u8(bytes, vdupq_n_u8(0x0f)));
    let high = vqtbl1q_u8(load16::<0, 16>(&NAME_HIGH), vshrq_n_u8::<4>(bytes));
    vminvq_u8(vtstq_u8(low, high)) == 0xff
}
