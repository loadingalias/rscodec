//! The parts of the passes and of the front of the list that each vector form uses.

use core::{array, hint::cold_path};

use super::{BATCH, ROUND, Values};
use crate::bzip2::{
    block::split_array,
    symbols::{PIECE, PIECE_SLOTS},
};

/// The count of the places from `front` on.
#[inline(always)]
pub(super) fn deep(places: &[u8], front: u8) -> usize {
    let mut deep = 0;
    for batch in places.as_chunks::<BATCH>().0 {
        // A batch has less than 256 places, so a vector counts in bytes.
        let mut count = 0_u8;
        for &place in batch {
            count = count.wrapping_add(u8::from(place >= front));
        }
        deep += usize::from(count);
    }
    deep
}

/// For each place below `N`, the moves of the first `N` bytes: the byte there goes first, and the bytes before it by
/// one. The registers hold the first two bytes in the other order. So the first table has the numbers 0 and 1
/// exchanged, and the second one the first two slots. The first table at the numbers of the second one gives the moves
/// of two literals. After them, the bytes of the two literals are the first ones of the registers, because the place of
/// a literal is not 0.
#[repr(align(64))]
struct Moves<const N: usize>([[u8; N]; N], [[u8; N]; N]);

impl<const N: usize> Moves<N> {
    #[expect(clippy::cast_possible_truncation, reason = "a register has at most 64 bytes")]
    const fn new() -> Self {
        let mut moves = Self([[0; N]; N], [[0; N]; N]);
        let mut place = 0;
        while place < N {
            let mut at = 0;
            while at < N {
                let from = if at == 0 {
                    place
                } else if at <= place {
                    at - 1
                } else {
                    at
                };
                moves.0[place][at] = if from < 2 { 1 - from } else { from } as u8;
                moves.1[place][if at < 2 { 1 - at } else { at }] = from as u8;
                at += 1;
            }
            place += 1;
        }
        moves
    }
}

/// Takes two literals at a time, with the first `FRONT` bytes of the list in registers. A place after them takes a
/// branch.
///
/// `load` and `array` move bytes to the registers and back. `pick` gives the bytes of the first registers at the
/// numbers in the second ones, and `put` writes the byte at place 1.
#[inline(always)]
pub(super) fn front<V: Copy, const FRONT: usize>(
    values: &mut Values,
    places: &[u8],
    bytes: &mut [u8; PIECE_SLOTS],
    load: impl Fn(&[u8; FRONT]) -> V,
    pick: impl Fn(V, V) -> V,
    array: impl Fn(V) -> [u8; FRONT],
    put: impl Fn(V, u8) -> V,
) {
    let moves: &Moves<FRONT> = const { &Moves::new() };
    let both = |first: &[u8; FRONT], second: &[u8; FRONT]| pick(load(first), load(second));
    let exchange = &moves.1[0];
    let mut front = pick(load(split_array(values).0), load(exchange));
    // With this bound, the compiler proves that each access is in its array.
    assert!(places.len() <= PIECE);
    let mut at = 0;
    while at < places.len() {
        if at + 1 < places.len()
            && let Some(first) = moves.0.get(usize::from(places[at]))
            && let Some(second) = moves.1.get(usize::from(places[at + 1]))
        {
            front = pick(front, both(first, second));
            bytes[at..at + 4].copy_from_slice(&array(front)[..4]);
        } else {
            cold_path();
            for (&place, byte) in places[at..].iter().zip(&mut bytes[at..]).take(2) {
                let place = usize::from(place);
                front = pick(front, both(&moves.0[place.min(FRONT - 1)], exchange));
                *byte = array(front)[1];
                if place >= FRONT {
                    *byte = take_deep::<FRONT>(values, place, *byte);
                    front = put(front, *byte);
                }
            }
        }
        at += 2;
    }
    *split_array(values).0 = array(pick(front, load(exchange)));
}

/// Takes the byte at `place`, which is from `FRONT` on. The bytes from `FRONT` up to it move by one, and `moved` goes
/// to `FRONT`. The bytes before `FRONT` are in registers, so their slots are free.
#[inline(always)]
fn take_deep<const FRONT: usize>(values: &mut Values, place: usize, moved: u8) -> u8 {
    let byte = values[place];
    let mut at = place;
    while at > FRONT {
        at -= FRONT;
        let bytes: [u8; FRONT] = *split_array(&mut values[at..]).0;
        *split_array(&mut values[at + 1..]).0 = bytes;
    }
    values[FRONT] = moved;
    byte
}

/// Exchanges the rows and the columns of 16 rows of 16 bytes. `low` and `high` interleave the halves of two rows. A
/// step moves the highest bit of the eight bits that number a byte to the lowest place, so four steps exchange its row
/// and its column.
#[inline(always)]
pub(super) fn transpose<V: Copy>(mut rows: [V; 16], low: impl Fn(V, V) -> V, high: impl Fn(V, V) -> V) -> [V; 16] {
    for _ in 0..4 {
        let from = rows;
        for at in 0..8 {
            rows[2 * at] = low(from[at], from[at + 8]);
            rows[2 * at + 1] = high(from[at], from[at + 8]);
        }
    }
    rows
}

/// Gives the place of each literal at the start of its batch, and a value for each literal that is 0 if a later literal
/// of the batch uses the same byte. Row `n` of each has literal `n` of all batches.
///
/// `undo` gives the place of a byte before a literal, from its place after it. Just after a literal, its byte has place
/// 0. So a later literal that comes to 0 there uses the same byte.
#[inline(always)]
pub(super) fn starts<V: Copy>(
    places: &[V],
    most: V,
    undo: impl Fn(V, V) -> V,
    least: impl Fn(V, V) -> V,
) -> ([V; BATCH], [V; BATCH]) {
    /// The rows that stay in registers.
    const ROWS: usize = 8;
    let (mut starts, mut later) = ([most; BATCH], [most; BATCH]);
    for (first, starts) in (0..).step_by(ROWS).zip(starts.as_chunks_mut::<ROWS>().0) {
        let mut rows: [V; ROWS] = array::from_fn(|row| places[first + row]);
        for before in (0..ROWS - 1).rev() {
            let (moved, later) = (places[first + before], &mut later[first + before]);
            for row in &mut rows[before + 1..] {
                *later = least(*later, *row);
                *row = undo(*row, moved);
            }
        }
        for (&moved, later) in places[..first].iter().zip(&mut later).rev() {
            for row in &mut rows {
                *later = least(*later, *row);
                *row = undo(*row, moved);
            }
        }
        *starts = rows;
    }
    (starts, later)
}

/// Marks the places that each batch uses.
#[inline(always)]
pub(super) fn mark(unused: &mut [[u8; 256]; ROUND], starts: &[[u8; BATCH]]) {
    for (unused, starts) in unused.iter_mut().zip(starts) {
        for &place in starts {
            unused[usize::from(place)] = 0;
        }
    }
}

/// For each set of eight places, the numbers of its places in order, and their count.
pub(in crate::bzip2) static PACK: ([[u8; 8]; 256], [u8; 256]) = {
    let mut pack = ([[0xff; 8]; 256], [0; 256]);
    let mut set = 0;
    while set < 256 {
        let mut place = 0;
        while place < 8 {
            if set >> place & 1 == 1 {
                pack.0[set][pack.1[set] as usize] = place;
                pack.1[set] += 1;
            }
            place += 1;
        }
        set += 1;
    }
    pack
};
