//! The list of the last uses: from the places of literals to their bytes.
//!
//! Each literal moves its byte to the front of the list, so it waits for the literal before it. The vector steps cut
//! this chain. They take batches of 32 literals:
//!
//! 1. The place of each literal in the list at the start of its batch, and the literals whose byte has no later use in
//!    the batch. A vector has one literal of each batch, so no batch waits for another.
//! 2. The places that no literal of the batch uses.
//! 3. The bytes of the literals, and the list after the batch: the bytes of the batch, with the last use first, and
//!    then the bytes at the places of pass 2 in their order. Only this pass waits for the batch before.
//!
//! The literals of text have low places. Then one vector instruction moves the front of the list for two literals, and
//! that takes less time than the passes.
//!
//! Without AVX2 or Neon, each literal moves the bytes before its place in words of eight.

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod shared;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "aarch64")]
pub(super) use aarch64::load8;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) use shared::PACK;
#[cfg(target_arch = "x86_64")]
pub(super) use x86_64::{LANES, load8};

use super::{
    block::split_array,
    symbols::{PIECE, PIECE_SLOTS},
};

/// The literals of a batch.
const BATCH: usize = 32;

/// The batches of a group. A vector has a byte for each.
const BATCHES: usize = if cfg!(target_arch = "aarch64") { 16 } else { 32 };

/// The literals of a group. Whole groups fill a piece.
const GROUP: usize = BATCHES * BATCH;
const _: () = assert!(PIECE.is_multiple_of(GROUP));

/// The batches of a round of passes 2 and 3. The memory of a round stays in the first cache.
const ROUND: usize = 16;

/// The list, with the bytes that a vector writes past the 256 values. A window at any count of bytes after the first
/// ones has the slots for each `u8` index.
type Values = [u8; 2 * 256 + 8];

/// The sources of the bytes of a list, with the bytes that a vector writes past them.
type Order = [u8; 256 + 64];

/// The memory of [`Work`].
pub(super) const WORK_BYTES: usize = GROUP + ROUND * (256 + size_of::<Order>());

/// What the passes keep for the batches of a group.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    expect(dead_code, reason = "the plain loop needs no memory")
)]
pub(super) struct Work<'m> {
    /// The place of each literal at the start of its batch.
    starts: &'m mut [u8; GROUP],
    /// Which literals are the last use of their byte in the batch. Row `n` has a set for each batch, with literal `8 *
    /// n` in the highest bit and literal `8 * n + 7` in the lowest one.
    last: [[u8; BATCHES]; BATCH / 8],
    /// For each place, less than 128 if the batch uses it. Before and after the passes, 255.
    unused: &'m mut [[u8; 256]; ROUND],
    /// The sources of the list after each batch.
    #[cfg_attr(target_arch = "aarch64", expect(dead_code, reason = "only AVX-512 needs them"))]
    order: &'m mut [Order; ROUND],
}

impl<'m> Work<'m> {
    /// Takes the memory of the passes from the start of `memory`, whose contents do not matter. Gives the rest too.
    pub(super) fn new(memory: &'m mut [u8]) -> (Self, &'m mut [u8]) {
        let (starts, memory) = split_array(memory);
        let (order, memory) = memory.split_at_mut(ROUND * size_of::<Order>());
        let (unused, memory) = memory.split_at_mut(ROUND * 256);
        unused.fill(0xff);
        let work = Self {
            starts,
            last: [[0; BATCHES]; BATCH / 8],
            unused: &mut unused.as_chunks_mut().0.as_chunks_mut().0[0],
            order: &mut order.as_chunks_mut().0.as_chunks_mut().0[0],
        };
        (work, memory)
    }
}

/// The byte values that a block uses, in the order of their last use.
pub(super) struct List {
    pub(super) values: Values,
    /// The count of the byte values.
    pub(super) used: usize,
}

impl List {
    pub(super) const fn new() -> Self {
        Self {
            values: [0; size_of::<Values>()],
            used: 0,
        }
    }

    /// Gives the byte of each of the first `len` places, and moves it to the front of the list.
    pub(super) fn take(
        &mut self,
        places: &mut [u8; PIECE_SLOTS],
        len: usize,
        bytes: &mut [u8; PIECE_SLOTS],
        #[cfg_attr(
            not(any(target_arch = "aarch64", target_arch = "x86_64")),
            expect(unused_variables, reason = "the plain loop needs no memory")
        )]
        work: &mut Work<'_>,
    ) {
        // Place 0 changes nothing, so it fills the last group.
        places[len..len.next_multiple_of(GROUP)].fill(0);
        cfg_select! {
            target_arch = "aarch64" => aarch64::take(self, places, len, bytes, work),
            target_arch = "x86_64" => x86_64::take(self, places, len, bytes, work),
            _ => self.take_each(&places[..len], bytes),
        }
    }

    /// The plain form, one literal at a time. The bytes before its place move by one, in words of eight.
    #[cfg_attr(
        all(target_arch = "aarch64", not(test)),
        expect(dead_code, reason = "each AArch64 CPU has Neon")
    )]
    fn take_each(&mut self, places: &[u8], bytes: &mut [u8]) {
        let words = self.values.as_chunks_mut().0;
        for (&place, byte) in places.iter().zip(bytes) {
            let (last, bit) = (usize::from(place / 8), 8 * u32::from(place % 8));
            // The byte that moves into the next word.
            let mut moved = u64::from_le_bytes(words[last]) >> bit & 0xff;
            [*byte, ..] = moved.to_le_bytes();
            for word in &mut words[..last] {
                let values = u64::from_le_bytes(*word);
                *word = (values << 8 | moved).to_le_bytes();
                moved = values >> 56;
            }
            let values = u64::from_le_bytes(words[last]);
            let after = u64::MAX << bit << 8;
            words[last] = (values & after | (values << 8 | moved) & !after).to_le_bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{vec, vec::Vec};

    use super::{List, PIECE, PIECE_SLOTS, WORK_BYTES, Work};

    /// Each form of the list gives the bytes and the order of plain moves. The decoder runs only one form on a CPU.
    #[test]
    fn each_form_moves_the_byte_at_each_place_to_the_front() {
        check(List::take);
        check(|list, places, len, bytes, _| list.take_each(&places[..len], bytes));
        #[cfg(target_arch = "x86_64")]
        if crate::cpu::caps().has(crate::cpu::x86::AVX2) {
            check(|list, places, len, bytes, work| {
                places[len..len.next_multiple_of(super::GROUP)].fill(0);
                #[expect(unsafe_code, reason = "the CPU has the feature of the form")]
                // SAFETY: the condition checked the feature.
                unsafe {
                    super::x86_64::take_avx2(list, places, len, bytes, work, crate::cpu::x86::AVX2);
                }
            });
        }
    }

    fn check(take: impl Fn(&mut List, &mut [u8; PIECE_SLOTS], usize, &mut [u8; PIECE_SLOTS], &mut Work<'_>)) {
        let mut state = 1_u64;
        let mut random = |limit: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            usize::try_from(state >> 33).expect("31 bits") % limit
        };
        let mut memory = vec![0x5a; WORK_BYTES];
        let (mut work, _) = Work::new(&mut memory);
        // A full list has an end of its own: its count does not fit a byte.
        for used in (2..=256).chain([256; 20]) {
            let mut list = List::new();
            list.used = used;
            for (value, byte) in list.values[..used].iter_mut().zip((0..=u8::MAX).rev()) {
                *value = byte;
            }
            let mut model = list.values[..used].to_vec();
            for _ in 0..12 {
                // Most places are near the front, as in text, or near the end. A place is at least one.
                let len = random(PIECE + 1);
                let (near, rare, is_end) = (1 + random(used - 1), 1 + random(100), random(3) == 0);
                let near = 1 + random(near);
                let mut places = [0; PIECE_SLOTS];
                for place in &mut places[..len] {
                    let limit = if random(rare) == 0 { used - 1 } else { near };
                    let near = 1 + random(limit);
                    [*place, ..] = if is_end { used - near } else { near }.to_le_bytes();
                }
                let expected: Vec<u8> = places[..len]
                    .iter()
                    .map(|&place| {
                        let byte = model.remove(usize::from(place));
                        model.insert(0, byte);
                        byte
                    })
                    .collect();
                let mut bytes = [0; PIECE_SLOTS];
                take(&mut list, &mut places, len, &mut bytes, &mut work);
                assert!(
                    bytes[..len] == expected,
                    "the bytes of {len} places in {near} of {used}"
                );
                assert!(
                    list.values[..used] == model,
                    "the list after {len} places in {near} of {used}"
                );
            }
        }
    }
}
