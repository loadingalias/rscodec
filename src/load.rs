//! Loads without a bounds check, for the match searches. A search proves a place once, and then loads there several times.
//! A debug build checks each load.

#![expect(
    unsafe_code,
    reason = "the caller proves the place, and a check for each load costs a fifth of a search"
)]

use core::hint::cold_path;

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

/// `index`, which LLVM no longer knows. On AArch64, a load shifts an index for free, but LLVM would give it the offset, from
/// a shift and a mask. A search waits for each of these steps.
#[cfg(feature = "zstd")]
#[inline(always)]
pub(crate) fn opaque(index: usize) -> usize {
    #[cfg(target_arch = "aarch64")]
    let index = {
        let mut index = index;
        // SAFETY: the assembly has no instruction.
        unsafe { core::arch::asm!("/* {0} */", inout(reg) index, options(pure, nomem, nostack, preserves_flags)) };
        index
    };
    index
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
    // With two words for each turn, a long match takes less time.
    while room.wrapping_sub(length) >= 16 {
        for _ in 0..2 {
            let (a, b) = (old.wrapping_add(length), new.wrapping_add(length));
            // SAFETY: at least eight bytes are left at `b`, and `a` is before it.
            let differ = unsafe { word(data, a) ^ word(data, b) };
            if differ != 0 {
                return length.wrapping_add((differ.trailing_zeros() / 8) as usize);
            }
            length = length.wrapping_add(8);
        }
    }
    // The last bytes of the data.
    cold_path();
    let rest = data[old + length..].iter().zip(&data[new + length..]);
    length + rest.take_while(|(a, b)| a == b).count()
}

/// The end of the match that starts at `old` and at `new`. Most matches end in the first 16 bytes, so no branch tells in
/// which word.
///
/// # Safety
///
/// `old` is before `new`, which is at most the length of `data`.
#[cfg(feature = "zstd")]
#[inline(always)]
pub(crate) unsafe fn match_end(data: &[u8], old: usize, new: usize) -> usize {
    use core::hint::select_unpredictable;
    debug_assert!(old < new && new <= data.len());
    let mut known = 0;
    if data.len().wrapping_sub(new) >= 16 {
        // SAFETY: 16 bytes are left at `new`, and `old` is before it.
        let [low, high] =
            [0, 8].map(|i: usize| unsafe { word(data, old.wrapping_add(i)) ^ word(data, new.wrapping_add(i)) });
        // The next search waits for the end, so it takes the fewest steps after the loads.
        let start = select_unpredictable(low != 0, new, new.wrapping_add(8));
        let differ = select_unpredictable(low != 0, low, high);
        if differ != 0 {
            return start.wrapping_add((differ.trailing_zeros() / 8) as usize);
        }
        known = 16;
    }
    cold_path();
    // SAFETY: the caller proves it, and the known bytes are in the data.
    new.wrapping_add(unsafe { equal(data, old, new, known) })
}

/// The equal bytes before `old` and before `new`, at most `most`.
///
/// # Safety
///
/// `old` is before `new`, `new` is at most the length of `data`, and `most` is at most `new`.
#[inline(always)]
pub(crate) unsafe fn before(data: &[u8], old: usize, new: usize, most: usize) -> usize {
    debug_assert!(old < new && new <= data.len() && most <= new);
    if old >= 8 {
        // SAFETY: both have eight bytes before them.
        let differ = unsafe { word(data, old.wrapping_sub(8)) ^ word(data, new.wrapping_sub(8)) };
        let length = most.min((differ.leading_zeros() / 8) as usize);
        if length < 8 {
            return length;
        }
    }
    let most = most.min(old);
    equal_ends(&data[old - most..old], &data[new - most..new])
}

/// The equal bytes at the ends of `a` and `b`, which have one length: for more than one word, and for the first bytes of
/// the data.
#[cold]
#[inline(never)]
fn equal_ends(a: &[u8], b: &[u8]) -> usize {
    let ((a_first, a), (b_first, b)) = (a.as_rchunks::<8>(), b.as_rchunks::<8>());
    for (i, (a, b)) in a.iter().zip(b).rev().enumerate() {
        let differ = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*b);
        if differ != 0 {
            return 8 * i + (differ.leading_zeros() / 8) as usize;
        }
    }
    let first = a_first.iter().zip(b_first).rev().take_while(|(a, b)| a == b);
    8 * a.len() + first.count()
}
