//! The counts of the symbols of a block, and where they change, so that tables of their own pay for the sequences from there
//! on.

use core::array::from_fn;

use super::literals::{histogram, random};
use super::sequences::{literal_code, match_code, offset_code};
use crate::price::{BIT, log2};
use crate::store::{LITERAL_BITS, LITERALS, Sequence};

/// The counts of the literals, and of the codes of the literal lengths, the match lengths, and the offsets.
#[derive(Clone)]
pub(super) struct Counts {
    pub(super) literals: [u32; 256],
    pub(super) codes: [[u32; 64]; 3],
}

impl Counts {
    #[expect(clippy::cast_possible_truncation, reason = "a block has fewer than 2^32 bytes")]
    pub(super) fn of(sequences: &[Sequence], literals: &[u8]) -> Self {
        let count = literals.len();
        // Literals with few matches between them can be data that does not compress. Equal counts stand for it.
        let equal = count >= sequences.len().saturating_mul(32) && random(literals);
        let mut all = Self {
            literals: if equal {
                from_fn(|i| ((count + i) / 256) as u32)
            } else {
                histogram(literals)
            },
            codes: [[0; 64]; 3],
        };
        for &[value, both] in sequences {
            let codes = [
                literal_code(both & LITERALS),
                match_code(both >> LITERAL_BITS),
                offset_code(value),
            ];
            for (counts, code) in all.codes.iter_mut().zip(codes) {
                counts[code & 63] = counts[code & 63].wrapping_add(1);
            }
        }
        all
    }

    fn add(&mut self, more: &Self) {
        let literals = self.literals.iter_mut().zip(&more.literals);
        let codes = self.codes.as_flattened_mut().iter_mut().zip(more.codes.as_flattened());
        // In a `for` loop, the chain is not vector code.
        literals
            .chain(codes)
            .for_each(|(count, more)| *count = count.wrapping_add(*more));
    }

    /// The bits of the symbols and of their tables, in units of 1/[`BIT`].
    fn price(&self) -> u32 {
        let of = |counts: &[u32]| {
            let (mut total, mut saved) = (0u32, 0u32);
            for &count in counts {
                total = total.wrapping_add(count);
                // Each symbol takes about three bits in the description of its table.
                let table = if count > 0 { 3 * BIT } else { 0 };
                saved = saved.wrapping_add(count.wrapping_mul(log2(count.max(1))).wrapping_sub(table));
            }
            (total * log2(total.max(1))).wrapping_sub(saved)
        };
        // The headers of a block and of its sections take about 32 bytes.
        of(&self.literals) + self.codes.iter().map(|counts| of(counts)).sum::<u32>() + 32 * 8 * BIT
    }
}

/// A part of a block: the counts of its sequences and of its literals, and those of the symbols of both.
pub(super) type Part = (usize, usize, Counts);

/// The first sequences that share their tables, with their literals. The split compares `step` sequences at a time with the
/// ones before them. The first step after the part goes to `ahead`, so the next call does not count it again.
pub(super) fn first_part(sequences: &[Sequence], literals: &[u8], step: usize, ahead: &mut Option<Part>) -> Part {
    let read = |count: usize, filled: usize| {
        // The last sequence has all literals that are left.
        let (more, bytes) = if sequences.len() - count <= step {
            (sequences.len() - count, literals.len() - filled)
        } else {
            let runs = sequences[count..count + step].iter().map(|[_, both]| both & LITERALS);
            (step, runs.fold(0, u32::wrapping_add) as usize)
        };
        let counts = Counts::of(&sequences[count..count + more], &literals[filled..filled + bytes]);
        (more, bytes, counts)
    };
    let (mut count, mut filled, mut part) = ahead.take().unwrap_or_else(|| read(0, 0));
    let mut price = if count < sequences.len() { part.price() } else { 0 };
    while count < sequences.len() {
        let next = read(count, filled);
        let mut both = part.clone();
        both.add(&next.2);
        let joint = both.price();
        if price + next.2.price() < joint {
            *ahead = Some(next);
            break;
        }
        (count, filled, part, price) = (count + next.0, filled + next.1, both, joint);
    }
    (count, filled, part)
}
