//! Loads without a bounds check, for the match searches. A search proves a place once, and then loads there several times.
//! A debug build checks each load.

#![expect(
    unsafe_code,
    reason = "the caller proves the place, and a check for each load costs a fifth of a search"
)]

use core::hint::{cold_path, select_unpredictable};

/// The eight bytes at `at`.
///
/// # Safety
///
/// `data` has them.
#[inline(always)]
pub(crate) unsafe fn word(data: &[u8], at: usize) -> u64 {
    debug_assert!(data.len().checked_sub(8).is_some_and(|last| at <= last));
    // SAFETY: the caller gives the bytes, and an array of bytes has the alignment 1.
    u64::from_le_bytes(unsafe { *data.as_ptr().add(at).cast() })
}

/// The eight bytes `distance` before `at`. A difference of two pointers keeps LLVM from a subtraction before a branch.
///
/// # Safety
///
/// `distance` is at most `at`, and `data` has the eight bytes.
#[inline(always)]
pub(crate) unsafe fn word_back(data: &[u8], at: usize, distance: usize) -> u64 {
    debug_assert!(distance <= at && data.len() >= 8 && at - distance <= data.len() - 8);
    // SAFETY: the caller gives the bytes, and an array of bytes has the alignment 1.
    u64::from_le_bytes(unsafe { *data.as_ptr().add(at).sub(distance).cast() })
}

/// The equal bytes at `old` and at `new`, of which `length` are known.
///
/// # Safety
///
/// `old` is before `new`, and `new + length` is at most the length of `data`.
#[inline(always)]
pub(crate) unsafe fn equal(data: &[u8], old: usize, new: usize, mut length: usize) -> usize {
    debug_assert!(old < new && new + length <= data.len());
    let room = data.len().wrapping_sub(new);
    while room.wrapping_sub(length) >= 8 {
        let (a, b) = (old.wrapping_add(length), new.wrapping_add(length));
        // SAFETY: at least eight bytes are left at `b`, and `a` is before it.
        let differ = unsafe { word(data, a) ^ word(data, b) };
        if differ != 0 {
            return length.wrapping_add((differ.trailing_zeros() / 8) as usize);
        }
        length = length.wrapping_add(8);
    }
    // The last bytes of the data.
    cold_path();
    let rest = data[old + length..].iter().zip(&data[new + length..]);
    length + rest.take_while(|(a, b)| a == b).count()
}

/// The equal bytes at `old` and at `new`. Most matches end in the first 16, so no branch tells in which word.
///
/// # Safety
///
/// `old` is before `new`, which is at most the length of `data`.
#[inline(always)]
pub(crate) unsafe fn matched(data: &[u8], old: usize, new: usize) -> usize {
    debug_assert!(old < new && new <= data.len());
    if data.len().wrapping_sub(new) < 16 {
        cold_path();
        // SAFETY: the caller proves it.
        return unsafe { equal(data, old, new, 0) };
    }
    // SAFETY: 16 bytes are left at `new`, and `old` is before it.
    let [low, high] =
        [0, 8].map(|i: usize| unsafe { word(data, old.wrapping_add(i)) ^ word(data, new.wrapping_add(i)) });
    let (early, bytes) = (low != 0, select_unpredictable(low != 0, 0, 8usize));
    let differ = select_unpredictable(early, low, high);
    if differ != 0 {
        return bytes.wrapping_add((differ.trailing_zeros() / 8) as usize);
    }
    cold_path();
    // SAFETY: as above.
    unsafe { equal(data, old, new, 16) }
}

/// The equal bytes before `old` and before `new`, at most `most`.
///
/// # Safety
///
/// `old` is before `new`, `new` is at most the length of `data`, and `most` is at most `new`.
#[inline(always)]
pub(crate) unsafe fn before(data: &[u8], old: usize, new: usize, most: usize) -> usize {
    debug_assert!(old < new && new <= data.len() && most <= new);
    let mut length = 0usize;
    while old >= length.wrapping_add(8) {
        let [a, b] = [old, new].map(|end| end.wrapping_sub(length).wrapping_sub(8));
        // SAFETY: `a` is at least eight bytes before `old`, and `b` is after it.
        let differ = unsafe { word(data, a) ^ word(data, b) };
        if differ != 0 || length >= most {
            return most.min(length.wrapping_add((differ.leading_zeros() / 8) as usize));
        }
        cold_path();
        length = length.wrapping_add(8);
    }
    // The first bytes of the data.
    cold_path();
    let rest = data[..old - length].iter().rev().zip(data[..new - length].iter().rev());
    most.min(length + rest.take_while(|(a, b)| a == b).count())
}
