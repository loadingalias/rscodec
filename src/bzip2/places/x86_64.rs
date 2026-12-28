//! The list of the last uses with AVX-512, and with AVX2.

use core::{
    arch::x86_64::{
        __m128i, __m256i, _mm_cvtsi64_si128, _mm_insert_epi8, _mm_shuffle_epi8, _mm256_add_epi8, _mm256_cmpeq_epi8,
        _mm256_min_epu8, _mm256_movemask_epi8, _mm256_permute2x128_si256, _mm256_set1_epi8, _mm256_setzero_si256,
        _mm256_sub_epi8, _mm256_subs_epu8, _mm256_unpackhi_epi8, _mm256_unpacklo_epi8, _mm256_xor_si256,
        _mm512_castsi256_si512, _mm512_castsi512_si256, _mm512_mask_blend_epi8, _mm512_mask_set1_epi8,
        _mm512_maskz_compress_epi8, _mm512_movepi8_mask, _mm512_permutex2var_epi8, _mm512_permutexvar_epi8,
    },
    array,
};

use super::{
    BATCH, GROUP, List, ROUND, Values, Work,
    shared::{self, PACK, deep, mark, starts, transpose},
};
use crate::{
    bzip2::{block::split_array, symbols::PIECE_SLOTS},
    cpu::{
        self, Caps,
        x86::{AVX2, AVX512BW, AVX512VBMI, AVX512VBMI2, POPCNT},
    },
    vector::x86::{load16, load32, load64, store_low, store16, store32, store64},
};

/// The features of [`front64`] and [`lists64`].
const AVX512: Caps = AVX512BW.union(AVX512VBMI).union(AVX512VBMI2).union(POPCNT);

/// # Safety
/// The CPU must support SSE2.
#[inline]
#[target_feature(enable = "sse2")]
pub(in crate::bzip2) fn load8(bytes: &[u8; 8]) -> __m128i {
    _mm_cvtsi64_si128(i64::from_le_bytes(*bytes))
}

/// The number of each byte of a register.
#[expect(clippy::cast_possible_truncation, reason = "a register has 64 bytes")]
pub(in crate::bzip2) static LANES: [u8; 64] = {
    let mut lanes = [0; 64];
    let mut lane = 0;
    while lane < 64 {
        lanes[lane] = lane as u8;
        lane += 1;
    }
    lanes
};

/// Gives the byte of each of the first `len` places, and moves it to the front of the list. The last group is whole.
pub(super) fn take(
    list: &mut List,
    places: &[u8; PIECE_SLOTS],
    len: usize,
    bytes: &mut [u8; PIECE_SLOTS],
    work: &mut Work<'_>,
) {
    let caps = cpu::caps();
    if caps.has(AVX2) {
        #[expect(unsafe_code, reason = "the CPU has the feature of `take_avx2`")]
        // SAFETY: the condition checked the feature.
        unsafe {
            take_avx2(list, places, len, bytes, work, caps);
        }
    } else {
        list.take_each(&places[..len], bytes);
    }
}

/// [`take`] on a CPU that has AVX2 and the features of `caps`.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) fn take_avx2(
    list: &mut List,
    places: &[u8; PIECE_SLOTS],
    len: usize,
    bytes: &mut [u8; PIECE_SLOTS],
    work: &mut Work<'_>,
    caps: Caps,
) {
    let batches = len.next_multiple_of(BATCH);
    // The front of the list in a register, and the literals for each place after it that take as much time as the
    // passes.
    let (front, literals) = if caps.has(AVX512) { (64, 32) } else { (16, 16) };
    if literals * deep(&places[..batches], front) <= len {
        if caps.has(AVX512) {
            #[expect(unsafe_code, reason = "the CPU has the features of `front64`")]
            // SAFETY: the condition checked the features.
            unsafe {
                front64(&mut list.values, &places[..len], bytes);
            }
        } else {
            front16(&mut list.values, &places[..len], bytes);
        }
        return;
    }
    for (places, bytes) in places.as_chunks().0.iter().zip(bytes[..batches].chunks_mut(GROUP)) {
        group(places, work);
        for (first, bytes) in (0..).step_by(ROUND).zip(bytes.chunks_mut(ROUND * BATCH)) {
            if caps.has(AVX512) {
                #[expect(unsafe_code, reason = "the CPU has the features of `lists64`")]
                // SAFETY: the condition checked the features.
                unsafe {
                    lists64(&mut list.values, bytes, work, first);
                }
            } else {
                lists32(list, bytes, work, first);
            }
        }
    }
}

/// [`shared::front`] with the first 64 bytes of the list in a register.
///
/// # Safety
/// The CPU must support AVX512BW and AVX512VBMI.
#[target_feature(enable = "avx512bw,avx512vbmi")]
fn front64(values: &mut Values, places: &[u8], bytes: &mut [u8; PIECE_SLOTS]) {
    let array = |front| {
        let mut bytes = [0; 64];
        store64::<0, _>(&mut bytes, front);
        bytes
    };
    shared::front(
        values,
        places,
        bytes,
        |bytes| load64::<0, 64>(bytes),
        |from, at| _mm512_permutexvar_epi8(at, from),
        array,
        |front, byte| _mm512_mask_set1_epi8(front, 2, byte.cast_signed()),
    );
}

/// [`shared::front`] with the first 16 bytes of the list in a register.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
fn front16(values: &mut Values, places: &[u8], bytes: &mut [u8; PIECE_SLOTS]) {
    let array = |front| {
        let mut bytes = [0; 16];
        store16::<0, _>(&mut bytes, front);
        bytes
    };
    shared::front(
        values,
        places,
        bytes,
        load16::<0, 16>,
        |from, at| _mm_shuffle_epi8(from, at),
        array,
        |front, byte| _mm_insert_epi8::<1>(front, i32::from(byte)),
    );
}

/// Pass 1. A register has 16 bytes for each half of the batches.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
fn group(places: &[u8; GROUP], work: &mut Work<'_>) {
    let exchange = |rows| {
        transpose(
            rows,
            |a, b| _mm256_unpacklo_epi8(a, b),
            |a, b| _mm256_unpackhi_epi8(a, b),
        )
    };
    // Two rows have the two halves of the batches. After it, one has a half of the literals, and the other one the
    // other half.
    let lanes = |[a, b]: [[__m256i; 16]; 2]| {
        [
            array::from_fn(|row| _mm256_permute2x128_si256::<0x20>(a[row], b[row])),
            array::from_fn(|row| _mm256_permute2x128_si256::<0x31>(a[row], b[row])),
        ]
    };
    let batches = places.as_chunks::<BATCH>().0;
    let rows = lanes([0, 16].map(|first| exchange(array::from_fn(|batch| load32::<0, _>(&batches[first + batch])))));
    let (ones, none) = (_mm256_set1_epi8(-1), _mm256_setzero_si256());
    let undo = |place, moved| {
        let before = _mm256_min_epu8(_mm256_add_epi8(place, ones), moved);
        _mm256_add_epi8(before, _mm256_subs_epu8(place, moved))
    };
    let (starts, later) = starts(rows.as_flattened(), ones, undo, |a, b| _mm256_min_epu8(a, b));
    for (last, later) in work.last.iter_mut().zip(later.as_chunks::<8>().0) {
        let add = |set, &later: &__m256i| _mm256_sub_epi8(_mm256_add_epi8(set, set), _mm256_cmpeq_epi8(later, none));
        store32::<0, _>(last, _mm256_xor_si256(later.iter().fold(none, add), ones));
    }
    let [first, second] = starts.as_chunks::<16>().0 else {
        return;
    };
    let batches = lanes([*first, *second]).map(exchange);
    for (starts, batch) in work
        .starts
        .as_chunks_mut::<BATCH>()
        .0
        .iter_mut()
        .zip(batches.as_flattened())
    {
        store32::<0, _>(starts, *batch);
    }
}

/// The numbers of the literals of a batch, the last one first.
static LITERALS: [u8; 64] = {
    let mut literals = [0; 64];
    let mut at = 0;
    while at < BATCH {
        literals[at] = LANES[BATCH - 1 - at];
        at += 1;
    }
    literals
};

/// Each place in order, with bit 6 exchanged. So it selects the right one of the two registers that a register of the
/// next list takes its bytes from.
#[expect(clippy::cast_possible_truncation, reason = "a list has 256 places")]
static PLACES: [[u8; 64]; 4] = {
    let mut places = [[0; 64]; 4];
    let mut place = 0;
    while place < 256 {
        places[place / 64][place % 64] = place as u8 ^ 64;
        place += 1;
    }
    places
};

/// Passes 2 and 3 with AVX-512 for the batches from `first` on.
///
/// # Safety
/// The CPU must support the features of `AVX512`.
#[target_feature(enable = "avx512bw,avx512vbmi,avx512vbmi2,popcnt")]
fn lists64(values: &mut Values, bytes: &mut [u8], work: &mut Work<'_>, first: usize) {
    let bytes = bytes.as_chunks_mut::<BATCH>().0;
    let starts = &work.starts.as_chunks::<BATCH>().0[first..][..bytes.len()];
    mark(work.unused, starts);
    let batches = work.unused.iter_mut().zip(work.order.iter_mut());
    for (batch, (unused, order)) in (first..).zip(batches).take(bytes.len()) {
        let mut at = 0;
        let mut add = |set: u64, sources| {
            if let Some(slots) = order[at..].first_chunk_mut::<64>() {
                store64::<0, _>(slots, _mm512_maskz_compress_epi8(set, load64::<0, 64>(sources)));
            }
            at += set.count_ones() as usize;
        };
        let last = u32::from_be_bytes(array::from_fn(|row| work.last[row][batch]));
        add(u64::from(last), &LITERALS);
        for (unused, places) in unused.as_chunks_mut().0.iter_mut().zip(&PLACES) {
            add(_mm512_movepi8_mask(load64::<0, _>(unused)), places);
            *unused = [0xff; 64];
        }
    }
    let mut list = [
        load64::<0, _>(values),
        load64::<64, _>(values),
        load64::<128, _>(values),
        load64::<192, _>(values),
    ];
    for ((bytes, starts), order) in bytes.iter_mut().zip(starts).zip(work.order.iter()) {
        let places = _mm512_castsi256_si512(load32::<0, _>(starts));
        let low = _mm512_permutex2var_epi8(list[0], places, list[1]);
        let high = _mm512_permutex2var_epi8(list[2], places, list[3]);
        let picked = _mm512_mask_blend_epi8(_mm512_movepi8_mask(places), low, high);
        store32::<0, _>(bytes, _mm512_castsi512_si256(picked));
        // A byte that stays moves by at most the 32 bytes of a batch. So it comes from the same register or from the
        // one before.
        list = [
            _mm512_permutex2var_epi8(picked, load64::<0, _>(order), list[0]),
            _mm512_permutex2var_epi8(list[1], load64::<64, _>(order), list[0]),
            _mm512_permutex2var_epi8(list[1], load64::<128, _>(order), list[2]),
            _mm512_permutex2var_epi8(list[3], load64::<192, _>(order), list[2]),
        ];
    }
    store64::<0, _>(values, list[0]);
    store64::<64, _>(values, list[1]);
    store64::<128, _>(values, list[2]);
    store64::<192, _>(values, list[3]);
}

/// Passes 2 and 3 with AVX2 for the batches from `first` on. AVX2 has no instruction that picks a byte from more than
/// 16, so the bytes of the literals take a load each.
///
/// # Safety
/// The CPU must support AVX2.
#[target_feature(enable = "avx2")]
fn lists32(list: &mut List, bytes: &mut [u8], work: &mut Work<'_>, first: usize) {
    let bytes = bytes.as_chunks_mut::<BATCH>().0;
    let starts = &work.starts.as_chunks::<BATCH>().0[first..][..bytes.len()];
    mark(work.unused, starts);
    let mut other = [0; size_of::<Values>()];
    let (mut from, mut to) = (&mut list.values, &mut other);
    for (batch, ((bytes, starts), unused)) in (first..).zip(bytes.iter_mut().zip(starts).zip(work.unused.iter_mut())) {
        // The next list has at most 256 bytes so far. The mask shows the compiler that each store is in its array.
        let mut at = 0;
        macro_rules! add {
            ($bytes:expr, $set:expr) => {
                let set = usize::from($set);
                let slots = split_array(&mut to[at & 511..]).0;
                store_low(slots, _mm_shuffle_epi8(load8($bytes), load8(&PACK.0[set])));
                at += usize::from(PACK.1[set]);
            };
        }
        let rows = bytes.as_chunks_mut::<8>().0.iter_mut().zip(starts.as_chunks::<8>().0);
        for ((bytes, starts), last) in rows.zip(&work.last).rev() {
            let picked = starts
                .iter()
                .fold(0, |picked, &start| picked << 8 | u64::from(from[usize::from(start)]));
            *bytes = picked.to_be_bytes();
            add!(&picked.to_le_bytes(), last[batch]);
        }
        let parts = unused.as_chunks_mut::<32>().0.iter_mut().zip(from.as_chunks::<32>().0);
        for (unused, values) in parts.take(list.used.div_ceil(32)) {
            let kept = _mm256_movemask_epi8(load32::<0, _>(unused)).to_le_bytes();
            *unused = [0xff; 32];
            for (values, set) in values.as_chunks().0.iter().zip(kept) {
                add!(values, set);
            }
        }
        core::mem::swap(&mut from, &mut to);
    }
    if !bytes.len().is_multiple_of(2) {
        *to = *from;
    }
}
