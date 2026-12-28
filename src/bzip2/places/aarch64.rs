//! The list of the last uses with Neon.

use core::{
    arch::aarch64::{
        uint8x8_t, uint8x16_t, uint8x16x2_t, uint8x16x4_t, vaddq_u8, vandq_u8, vcnt_u8, vcreate_u8, vdupq_n_u8,
        vdupq_n_u64, vget_high_u8, vget_lane_u64, vget_low_u8, vminq_u8, vpaddq_u8, vqsubq_u8, vqtbl2q_u8, vqtbl4q_u8,
        vqtbx4q_u8, vreinterpret_u64_u8, vreinterpretq_u8_u64, vrev64q_u8, vsetq_lane_u8, vsriq_n_u8, vsubq_u8,
        vtbl1_u8, vtstq_u8, vzip1q_u8, vzip2q_u8,
    },
    array,
};

use super::{
    BATCH, BATCHES, GROUP, List, ROUND, Values, Work,
    shared::{self, PACK, deep, mark, starts, transpose},
};
use crate::{
    bzip2::symbols::PIECE_SLOTS,
    vector::aarch64::{load16, store16, table64},
};

const _: () = assert!(ROUND == BATCHES);

/// Gives the byte of each of the first `len` places, and moves it to the front of the list. The last group is whole.
pub(super) fn take(
    list: &mut List,
    places: &[u8; PIECE_SLOTS],
    len: usize,
    bytes: &mut [u8; PIECE_SLOTS],
    work: &mut Work<'_>,
) {
    let batches = len.next_multiple_of(BATCH);
    #[expect(unsafe_code, reason = "the build has Neon, the feature of each step")]
    // SAFETY: the target has Neon.
    unsafe {
        if 16 * deep(&places[..batches], 32) <= len {
            front(&mut list.values, &places[..len], bytes);
            return;
        }
        for (places, bytes) in places.as_chunks().0.iter().zip(bytes[..batches].chunks_mut(GROUP)) {
            group(places, work);
            if list.used <= 128 {
                lists::<2>(&mut list.values, bytes, work);
            } else {
                lists::<4>(&mut list.values, bytes, work);
            }
        }
    }
}

/// [`shared::front`] with the first 32 bytes of the list in two registers.
///
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn front(values: &mut Values, places: &[u8], bytes: &mut [u8; PIECE_SLOTS]) {
    let array = |front: uint8x16x2_t| {
        let mut bytes = [0; 32];
        store16::<0, _>(&mut bytes, front.0);
        store16::<16, _>(&mut bytes, front.1);
        bytes
    };
    shared::front(
        values,
        places,
        bytes,
        |bytes| uint8x16x2_t(load16::<0, 32>(bytes), load16::<16, _>(bytes)),
        |from, at| uint8x16x2_t(vqtbl2q_u8(from, at.0), vqtbl2q_u8(from, at.1)),
        array,
        |front, byte| uint8x16x2_t(vsetq_lane_u8::<1>(byte, front.0), front.1),
    );
}

/// Pass 1.
///
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn group(places: &[u8; GROUP], work: &mut Work<'_>) {
    let exchange = |rows| transpose(rows, |a, b| vzip1q_u8(a, b), |a, b| vzip2q_u8(a, b));
    let halves = places.as_chunks::<16>().0;
    let rows = [0, 1].map(|half| exchange(array::from_fn(|batch| load16::<0, _>(&halves[2 * batch + half]))));
    let one = vdupq_n_u8(1);
    let undo = |place, moved| vaddq_u8(vminq_u8(vsubq_u8(place, one), moved), vqsubq_u8(place, moved));
    let (starts, later) = starts(rows.as_flattened(), vdupq_n_u8(0xff), undo, |a, b| vminq_u8(a, b));
    for (last, later) in work.last.iter_mut().zip(later.as_chunks::<8>().0) {
        let add = |set, &later: &uint8x16_t| vsriq_n_u8::<1>(vtstq_u8(later, later), set);
        store16::<0, _>(last, later.iter().rev().fold(vdupq_n_u8(0), add));
    }
    let halves = work.starts.as_chunks_mut::<16>().0;
    for (half, rows) in starts.as_chunks().0.iter().enumerate() {
        for (batch, row) in exchange(*rows).into_iter().enumerate() {
            store16::<0, _>(&mut halves[2 * batch + half], row);
        }
    }
}

/// The bytes at 16 places of a list of `64 * TABLES` bytes.
///
/// # Safety
/// The CPU must support Neon.
#[inline]
#[target_feature(enable = "neon")]
fn pick<const TABLES: usize>(list: &[uint8x16x4_t; TABLES], places: uint8x16_t) -> uint8x16_t {
    let mut picked = vqtbl4q_u8(list[0], places);
    let mut places = places;
    for table in &list[1..] {
        places = vsubq_u8(places, vdupq_n_u8(64));
        picked = vqtbx4q_u8(picked, *table, places);
    }
    picked
}

/// A bit for each of 64 bytes that are 0 or 255.
///
/// # Safety
/// The CPU must support Neon.
#[inline]
#[target_feature(enable = "neon")]
fn bits(bytes: &[u8; 64]) -> uint8x8_t {
    let place = vreinterpretq_u8_u64(vdupq_n_u64(0x8040_2010_0804_0201));
    let bytes = table64::<0, 64>(bytes);
    let low = vpaddq_u8(vandq_u8(bytes.0, place), vandq_u8(bytes.1, place));
    let high = vpaddq_u8(vandq_u8(bytes.2, place), vandq_u8(bytes.3, place));
    let all = vpaddq_u8(low, high);
    vget_low_u8(vpaddq_u8(all, all))
}

/// # Safety
/// The CPU must support Neon.
#[inline]
#[target_feature(enable = "neon")]
pub(in crate::bzip2) fn load8(bytes: &[u8; 8]) -> uint8x8_t {
    vcreate_u8(u64::from_le_bytes(*bytes))
}

/// Passes 2 and 3 for a list of at most `64 * TABLES` values.
///
/// # Safety
/// The CPU must support Neon.
#[target_feature(enable = "neon")]
fn lists<const TABLES: usize>(values: &mut Values, bytes: &mut [u8], work: &mut Work<'_>) {
    let bytes = bytes.as_chunks_mut::<BATCH>().0;
    let starts = &work.starts.as_chunks::<BATCH>().0[..bytes.len()];
    mark(work.unused, starts);
    let word = |bytes| vget_lane_u64::<0>(vreinterpret_u64_u8(bytes));
    // For each table of 64 places, the sets of the places that stay, and the counts of the places up to the end of each
    // set.
    let mut kept = [[[0; 2]; TABLES]; ROUND];
    for (kept, unused) in kept.iter_mut().zip(work.unused.iter_mut()).take(bytes.len()) {
        for (kept, unused) in kept.iter_mut().zip(unused.as_chunks_mut().0) {
            let sets = bits(unused);
            *kept = [word(sets), word(vcnt_u8(sets)).wrapping_mul(u64::from_ne_bytes([1; 8]))];
            *unused = [0xff; 64];
        }
    }
    let pack = |bytes, set: u8| word(vtbl1_u8(bytes, load8(&PACK.0[usize::from(set)]))).to_le_bytes();
    let mut other = [0; size_of::<Values>()];
    let (mut from, mut to) = (values, &mut other);
    for (batch, ((bytes, starts), kept)) in bytes.iter_mut().zip(starts).zip(&kept).enumerate() {
        let list: [uint8x16x4_t; TABLES] = array::from_fn(|table| table64::<0, 64>(&from.as_chunks().0[table]));
        let picked = [
            pick(&list, load16::<0, _>(starts)),
            pick(&list, load16::<16, _>(starts)),
        ];
        store16::<0, _>(bytes, picked[0]);
        store16::<16, _>(bytes, picked[1]);
        let [first, second] = picked.map(|bytes| vrev64q_u8(bytes));
        let parts = [
            vget_high_u8(second),
            vget_low_u8(second),
            vget_high_u8(first),
            vget_low_u8(first),
        ];
        let mut at = 0;
        for (part, last) in parts.into_iter().zip(work.last.iter().rev()) {
            let set = last[batch];
            if let Some(slots) = to[at..].first_chunk_mut() {
                *slots = pack(part, set);
            }
            at += usize::from(PACK.1[usize::from(set)]);
        }
        for (&[sets, ends], values) in kept.iter().zip(from.as_chunks::<64>().0) {
            // The last use of a byte and the places that stay give at most 256 bytes.
            let Some(slots) = to[at..].first_chunk_mut::<264>() else {
                return;
            };
            let befores = (ends << 8).to_le_bytes();
            for ((values, set), before) in values.as_chunks().0.iter().zip(sets.to_le_bytes()).zip(befores) {
                if let Some(slots) = slots[usize::from(before)..].first_chunk_mut() {
                    *slots = pack(load8(values), set);
                }
            }
            at += (ends >> 56) as usize;
        }
        core::mem::swap(&mut from, &mut to);
    }
    if !bytes.len().is_multiple_of(2) {
        *to = *from;
    }
}
