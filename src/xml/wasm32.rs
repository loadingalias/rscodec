use core::arch::wasm32::*;

use super::kernel::{ALLOWED, ESCAPE_TEXT, ESCAPE_VALUE, Masks, NAME_HIGH, NAME_LOW, TEXT, VALUE};
use crate::vector::wasm32::load16;

#[inline(never)]
pub(super) fn masks(text: &[u8], start: usize, masks: &mut Masks) {
    let rest = &text[start..];
    let mut tail = [b' '; 64];
    let bytes = rest.first_chunk().unwrap_or_else(|| {
        tail[..rest.len()].copy_from_slice(rest);
        &tail
    });
    let quarters = [
        load16::<0, 64>(bytes),
        load16::<16, 64>(bytes),
        load16::<32, 64>(bytes),
        load16::<48, 64>(bytes),
    ];
    let (text, value, low, high) = (
        load16::<0, 16>(&TEXT),
        load16::<0, 16>(&VALUE),
        load16::<0, 16>(&NAME_LOW),
        load16::<0, 16>(&NAME_HIGH),
    );
    // A swizzle gives zero for an index past 15, so each lookup by the low nibble masks it.
    let nibbles = quarters.map(|quarter| v128_and(quarter, u8x16_splat(0x0f)));
    let member = |table: v128, index: usize| u8x16_eq(u8x16_swizzle(table, nibbles[index]), quarters[index]);
    *masks = [
        bits(core::array::from_fn(|index| {
            v128_or(member(text, index), u8x16_eq(quarters[index], u8x16_splat(b'\r')))
        })),
        bits(core::array::from_fn(|index| member(value, index))),
        bits(core::array::from_fn(|index| {
            let high = u8x16_swizzle(high, u8x16_shr(quarters[index], 4));
            u8x16_eq(v128_and(u8x16_swizzle(low, nibbles[index]), high), u8x16_splat(0))
        })),
    ];
}

#[inline]
fn bits(lanes: [v128; 4]) -> u64 {
    let [a, b, c, d] = lanes.map(|lane| u64::from(u8x16_bitmask(lane)));
    a | b << 16 | c << 32 | d << 48
}

#[inline(never)]
pub(super) fn suspect(bytes: &[u8]) -> usize {
    let allowed = load16::<0, 16>(&ALLOWED);
    // A control byte past 15 has no entry, so no such byte is allowed.
    let suspect = |quarter: v128| {
        let control = u8x16_lt(quarter, u8x16_splat(0x20));
        let allowed = u8x16_eq(u8x16_swizzle(allowed, quarter), quarter);
        v128_or(v128_andnot(control, allowed), u8x16_eq(quarter, u8x16_splat(0xef)))
    };
    let (blocks, _) = bytes.as_chunks::<64>();
    for (index, block) in blocks.iter().enumerate() {
        let any = v128_or(
            v128_or(suspect(load16::<0, 64>(block)), suspect(load16::<16, 64>(block))),
            v128_or(suspect(load16::<32, 64>(block)), suspect(load16::<48, 64>(block))),
        );
        if v128_any_true(any) {
            return 64 * index;
        }
    }
    64 * blocks.len()
}

/// The bytes of a block of 16 that the writer escapes, refuses, or checks, one bit each. Text has `<`, `&`, `>`,
/// the byte 0xef, and each control byte other than tab and line feed. A value also has `"`, tab, and line feed.
#[inline(always)]
pub(super) fn specials<const VALUE: bool>(block: &[u8; 16]) -> u64 {
    let bytes = load16::<0, 16>(block);
    let nibbles = v128_and(bytes, u8x16_splat(0x0f));
    let control = u8x16_lt(bytes, u8x16_splat(0x20));
    let found = if VALUE {
        v128_or(
            u8x16_eq(u8x16_swizzle(load16::<0, 16>(&ESCAPE_VALUE), nibbles), bytes),
            control,
        )
    } else {
        let allowed = u8x16_eq(u8x16_swizzle(load16::<0, 16>(&ALLOWED), nibbles), bytes);
        v128_or(
            u8x16_eq(u8x16_swizzle(load16::<0, 16>(&ESCAPE_TEXT), nibbles), bytes),
            v128_andnot(control, allowed),
        )
    };
    u64::from(u8x16_bitmask(found))
}

/// Whether each byte of the words `low` and `high` is an ASCII `NameChar` other than the colon.
#[inline(always)]
pub(super) fn name_chars(low: u64, high: u64) -> bool {
    let bytes = u64x2(low, high);
    let low = u8x16_swizzle(load16::<0, 16>(&NAME_LOW), v128_and(bytes, u8x16_splat(0x0f)));
    let high = u8x16_swizzle(load16::<0, 16>(&NAME_HIGH), u8x16_shr(bytes, 4));
    u8x16_all_true(v128_and(low, high))
}
