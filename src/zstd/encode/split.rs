//! Where the data of a block changes, so that tables of their own pay for the sequences from there on.

use super::optimal::{BIT, log2};
use super::sequences::{LITERAL_BITS, LITERALS, Sequence, literal_code, match_code, offset_code};

/// The input bytes of one step. The split looks at no smaller part.
const STEP: u32 = 1 << 13;

/// The counts of the literals, in four groups, and of the codes of the literal lengths, the match lengths, and the
/// offsets.
type Counts = [[u32; 64]; 7];

/// The bits of the codes and of their tables, in units of 1/[`BIT`].
fn price(counts: &Counts) -> u32 {
    let (literals, codes) = counts.split_at(4);
    let of = |counts: &[u32]| {
        let total: u32 = counts.iter().sum();
        let used = counts.iter().filter(|&&count| count > 0);
        // Each symbol takes about three bits in the description of its table.
        used.fold(total * log2(total.max(1)), |sum, &count| {
            (sum + 3 * BIT).wrapping_sub(count * log2(count))
        })
    };
    // The headers of a block and of its sections take about 32 bytes.
    of(literals.as_flattened()) + codes.iter().map(|counts| of(counts)).sum::<u32>() + 32 * 8 * BIT
}

/// The first sequences that share their tables, and the count of their literals.
pub(super) fn first_part(sequences: &[Sequence], literals: &[u8]) -> (usize, usize) {
    let mut part: Counts = [[0; 64]; 7];
    let (mut count, mut filled) = (0, 0);
    loop {
        let mut step: Counts = [[0; 64]; 7];
        let (mut to, mut end, mut bytes) = (count, filled, 0);
        while bytes < STEP
            && let Some(&[value, lengths]) = sequences.get(to)
        {
            let (run, length) = (lengths & LITERALS, lengths >> LITERAL_BITS);
            step[4][literal_code(run)] += 1;
            step[5][match_code(length)] += 1;
            step[6][offset_code(value)] += 1;
            bytes += run + length + 3;
            end += run as usize;
            to += 1;
        }
        if to == sequences.len() {
            end = literals.len();
        }
        for &literal in &literals[filled..end] {
            step.as_flattened_mut()[usize::from(literal)] += 1;
        }
        let mut both = part;
        for (sum, count) in both.as_flattened_mut().iter_mut().zip(step.as_flattened()) {
            *sum += count;
        }
        if count > 0 && price(&part) + price(&step) < price(&both) {
            return (count, filled);
        }
        (part, count, filled) = (both, to, end);
        if count == sequences.len() {
            return (count, filled);
        }
    }
}
