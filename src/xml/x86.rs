use core::arch::x86_64::*;

use super::kernel::{ALLOWED, Masks, NAME_HIGH, NAME_LOW, TEXT, VALUE};
use crate::vector::x86::{load_masked, load16, load32, load64};

/// The 64 bytes of `text` from `start`, then spaces.
#[inline(always)]
fn block<'t>(text: &'t [u8], start: usize, tail: &'t mut [u8; 64]) -> &'t [u8; 64] {
    let rest = &text[start..];
    rest.first_chunk().unwrap_or_else(|| {
        tail[..rest.len()].copy_from_slice(rest);
        tail
    })
}

#[inline(never)]
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) fn masks_avx2(text: &[u8], start: usize, masks: &mut Masks) {
    let mut tail = [b' '; 64];
    let bytes = block(text, start, &mut tail);
    let halves = [load32::<0, 64>(bytes), load32::<32, 64>(bytes)];
    let table = |table: &[u8; 16]| _mm256_broadcastsi128_si256(load16::<0, 16>(table));
    let set = |byte: u8| _mm256_set1_epi8(byte.cast_signed());
    let (text, value, low, high) = (table(&TEXT), table(&VALUE), table(&NAME_LOW), table(&NAME_HIGH));
    // A shuffle gives zero for a byte outside ASCII, so no such byte is a member or a `NameChar`.
    let member = |table: __m256i, half: __m256i| _mm256_cmpeq_epi8(_mm256_shuffle_epi8(table, half), half);
    *masks = [
        bits(halves, |half| {
            _mm256_or_si256(member(text, half), _mm256_cmpeq_epi8(half, set(b'\r')))
        }),
        bits(halves, |half| member(value, half)),
        bits(halves, |half| {
            let nibbles = _mm256_and_si256(_mm256_srli_epi16::<4>(half), set(0x0f));
            let name = _mm256_and_si256(_mm256_shuffle_epi8(low, half), _mm256_shuffle_epi8(high, nibbles));
            _mm256_cmpeq_epi8(name, _mm256_setzero_si256())
        }),
    ];
}

#[inline]
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
fn bits(halves: [__m256i; 2], test: impl Fn(__m256i) -> __m256i) -> u64 {
    let [low, high] = halves.map(|half| _mm256_movemask_epi8(test(half)).cast_unsigned());
    u64::from(low) | u64::from(high) << 32
}

#[inline(never)]
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) fn suspect_avx2(bytes: &[u8]) -> usize {
    let allowed = _mm256_broadcastsi128_si256(load16::<0, 16>(&ALLOWED));
    let set = |byte: u8| _mm256_set1_epi8(byte.cast_signed());
    let suspect = |half: __m256i| {
        let control = _mm256_cmpeq_epi8(_mm256_min_epu8(half, set(0x1f)), half);
        let allowed = _mm256_cmpeq_epi8(_mm256_shuffle_epi8(allowed, half), half);
        _mm256_or_si256(
            _mm256_andnot_si256(allowed, control),
            _mm256_cmpeq_epi8(half, set(0xef)),
        )
    };
    let (blocks, _) = bytes.as_chunks::<64>();
    for (index, block) in blocks.iter().enumerate() {
        let any = _mm256_or_si256(suspect(load32::<0, 64>(block)), suspect(load32::<32, 64>(block)));
        if _mm256_testz_si256(any, any) == 0 {
            return 64 * index;
        }
    }
    64 * blocks.len()
}

#[inline(never)]
/// # Safety
/// The CPU must support AVX512BW.
#[target_feature(enable = "avx512bw")]
pub(super) fn masks_avx512(text: &[u8], start: usize, masks: &mut Masks) {
    let rest = &text[start..];
    let set = |byte: u8| _mm512_set1_epi8(byte.cast_signed());
    let input = match rest.first_chunk() {
        Some(bytes) => load64::<0, 64>(bytes),
        None => load_masked(rest, set(b' ')),
    };
    let table = |table: &[u8; 16]| _mm512_broadcast_i32x4(load16::<0, 16>(table));
    let member = |members: &[u8; 16]| _mm512_cmpeq_epi8_mask(_mm512_shuffle_epi8(table(members), input), input);
    let nibbles = _mm512_and_si512(_mm512_srli_epi16::<4>(input), set(0x0f));
    *masks = [
        member(&TEXT) | _mm512_cmpeq_epi8_mask(input, set(b'\r')),
        member(&VALUE),
        _mm512_testn_epi8_mask(
            _mm512_shuffle_epi8(table(&NAME_LOW), input),
            _mm512_shuffle_epi8(table(&NAME_HIGH), nibbles),
        ),
    ];
}

#[inline(never)]
/// # Safety
/// The CPU must support AVX512BW.
#[target_feature(enable = "avx512bw")]
pub(super) fn suspect_avx512(bytes: &[u8]) -> usize {
    let allowed = _mm512_broadcast_i32x4(load16::<0, 16>(&ALLOWED));
    let set = |byte: u8| _mm512_set1_epi8(byte.cast_signed());
    let (blocks, _) = bytes.as_chunks::<64>();
    for (index, block) in blocks.iter().enumerate() {
        let input = load64::<0, 64>(block);
        let control = _mm512_cmplt_epu8_mask(input, set(0x20));
        let allowed = _mm512_cmpeq_epi8_mask(_mm512_shuffle_epi8(allowed, input), input);
        if control & !allowed | _mm512_cmpeq_epi8_mask(input, set(0xef)) != 0 {
            return 64 * index;
        }
    }
    64 * blocks.len()
}

/// The bytes of a block of 16 that the writer escapes, refuses, or checks, one bit each. Text has `<`, `&`, `>`,
/// the byte 0xef, and each control byte other than tab and line feed. A value also has `"`, tab, and line feed.
#[inline(always)]
#[expect(unsafe_code, reason = "each x86_64 CPU has SSE2, the feature of `scan`")]
pub(super) fn specials<const VALUE: bool>(block: &[u8; 16]) -> u64 {
    // SAFETY: as above.
    unsafe { scan::<VALUE>(block) }
}

#[inline(always)]
/// # Safety
/// The CPU must support SSE2.
#[target_feature(enable = "sse2")]
fn scan<const VALUE: bool>(block: &[u8; 16]) -> u64 {
    let bytes = load16::<0, 16>(block);
    let equal = |byte: u8| _mm_cmpeq_epi8(bytes, _mm_set1_epi8(byte.cast_signed()));
    let control = _mm_cmpeq_epi8(_mm_min_epu8(bytes, _mm_set1_epi8(0x1f)), bytes);
    let marks = _mm_or_si128(
        _mm_or_si128(equal(b'<'), equal(b'&')),
        _mm_or_si128(equal(b'>'), equal(0xef)),
    );
    let found = if VALUE {
        _mm_or_si128(_mm_or_si128(marks, equal(b'"')), control)
    } else {
        _mm_or_si128(
            marks,
            _mm_andnot_si128(_mm_or_si128(equal(b'\t'), equal(b'\n')), control),
        )
    };
    u64::from(_mm_movemask_epi8(found).cast_unsigned())
}

/// Whether each byte of the words `low` and `high` is an ASCII `NameChar` other than the colon.
#[inline(always)]
#[expect(unsafe_code, reason = "each x86_64 CPU has SSE2, the feature of `name_scan`")]
pub(super) fn name_chars(low: u64, high: u64) -> bool {
    // SAFETY: as above.
    unsafe { name_scan(_mm_set_epi64x(high.cast_signed(), low.cast_signed())) }
}

#[inline(always)]
/// # Safety
/// The CPU must support SSE2.
#[target_feature(enable = "sse2")]
fn name_scan(bytes: __m128i) -> bool {
    // SSE2 has no byte shuffle, so each range of `NameChar` is two unsigned comparisons.
    let set = |byte: u8| _mm_set1_epi8(byte.cast_signed());
    let within = |bytes: __m128i, first: u8, last: u8| {
        _mm_and_si128(
            _mm_cmpeq_epi8(_mm_max_epu8(bytes, set(first)), bytes),
            _mm_cmpeq_epi8(_mm_min_epu8(bytes, set(last)), bytes),
        )
    };
    let letters = within(_mm_or_si128(bytes, set(0x20)), b'a', b'z');
    let marks = _mm_or_si128(within(bytes, b'-', b'.'), _mm_cmpeq_epi8(bytes, set(b'_')));
    let names = _mm_or_si128(_mm_or_si128(letters, within(bytes, b'0', b'9')), marks);
    _mm_movemask_epi8(names) == 0xffff
}
