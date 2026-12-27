//! The counts of the symbols of a block, and where they change, so that tables of their own pay for the sequences from there
//! on.

use super::literals::histogram;
use super::optimal::{BIT, log2};
use super::sequences::{LITERAL_BITS, LITERALS, Sequence, literal_code, match_code, offset_code};

/// The counts of the literals, and of the codes of the literal lengths, the match lengths, and the offsets.
#[derive(Clone)]
pub(super) struct Counts {
    pub(super) literals: [u32; 256],
    pub(super) codes: [[u32; 64]; 3],
}

impl Counts {
    pub(super) fn of(sequences: &[Sequence], literals: &[u8]) -> Self {
        let [mut runs, mut lengths, mut offsets] = [[0u32; 64]; 3];
        for &[value, both] in sequences {
            for (counts, code) in [
                (&mut runs, literal_code(both & LITERALS)),
                (&mut lengths, match_code(both >> LITERAL_BITS)),
                (&mut offsets, offset_code(value)),
            ] {
                let count = &mut counts[code & 63];
                *count = count.wrapping_add(1);
            }
        }
        Self {
            literals: histogram(literals),
            codes: [runs, lengths, offsets],
        }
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

/// The first sequences that share their tables, their literals, and the counts of both. The split compares `step` sequences
/// at a time with the ones before them.
pub(super) fn first_part(sequences: &[Sequence], literals: &[u8], step: usize) -> (usize, usize, Counts) {
    let next = |count: usize, filled: usize| {
        // The last sequence has all literals that are left.
        if sequences.len() - count <= step {
            return (sequences.len(), literals.len());
        }
        let runs = sequences[count..count + step].iter().map(|[_, both]| both & LITERALS);
        (count + step, filled + runs.fold(0, u32::wrapping_add) as usize)
    };
    let (mut count, mut filled) = next(0, 0);
    let mut part = Counts::of(&sequences[..count], &literals[..filled]);
    let mut price = if count < sequences.len() { part.price() } else { 0 };
    while count < sequences.len() {
        let (to, end) = next(count, filled);
        let more = Counts::of(&sequences[count..to], &literals[filled..end]);
        let mut both = part.clone();
        both.add(&more);
        let joint = both.price();
        if price + more.price() < joint {
            break;
        }
        (count, filled, part, price) = (to, end, both, joint);
    }
    (count, filled, part)
}
