//! The sequences section of a block (RFC 8878, section 3.1.1.3.2).

use super::super::block::{LL_CODES, LL_COUNTS, ML_CODES, ML_COUNTS, OF_CODES, OF_COUNTS};
use super::super::entropy::{Codes, SYMBOLS};
use super::super::{ErrorKind, Work};
use super::Effort;
use super::bits::{Bits, store};
use super::fse::{Cell, Table, cost, describe, normalize};

#[cfg(target_arch = "x86_64")]
mod x86_64;

/// A sequence in two words: the offset value of the format, and the lengths. The literal length is in the low 17
/// bits, because it is below the block maximum. The match length less 3 is in the high 15 bits.
pub(super) type Sequence = [u32; 2];

pub(super) const LITERAL_BITS: u32 = 17;

/// The longest match of one sequence.
pub(super) const MATCH_MAX: usize = (1 << (32 - LITERAL_BITS)) - 1 + 3;

#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a block bounds both lengths")]
pub(super) const fn sequence(literals: usize, value: u32, length: usize) -> Sequence {
    [value, literals as u32 | (length as u32).wrapping_sub(3) << LITERAL_BITS]
}

/// The bits of the literal length.
pub(super) const LITERALS: u32 = (1 << LITERAL_BITS) - 1;

pub(super) static LL_EXTRA: [u8; 64] = widen(LL_CODES.extras::<36>());
pub(super) static ML_EXTRA: [u8; 64] = widen(ML_CODES.extras::<53>());
/// An offset code is the count of its extra bits.
static OF_EXTRA: [u8; 64] = [0; 64];
const LL_CODE: [u8; 64] = LL_CODES.of_values();
const ML_CODE: [u8; 128] = ML_CODES.of_values();

const fn widen<const N: usize>(from: [u8; N]) -> [u8; 64] {
    let mut to = [0; 64];
    let mut i = 0;
    while i < N {
        to[i] = from[i];
        i += 1;
    }
    to
}

/// The code of a literal length. From 64 on, each code covers a power of two.
#[inline(always)]
pub(super) fn literal_code(length: u32) -> usize {
    let short = LL_CODE[(length & 63) as usize];
    if length < 64 {
        usize::from(short)
    } else {
        50usize.wrapping_sub(length.leading_zeros() as usize)
    }
}

/// The code of a match length less 3. From 128 on, each code covers a power of two.
#[inline(always)]
pub(super) fn match_code(length: u32) -> usize {
    let short = ML_CODE[(length & 127) as usize];
    if length < 128 {
        usize::from(short)
    } else {
        67usize.wrapping_sub(length.leading_zeros() as usize)
    }
}

/// The code of an offset value: the count of its extra bits.
#[inline(always)]
pub(super) const fn offset_code(value: u32) -> usize {
    (value.leading_zeros() ^ 31) as usize
}

static LL: Table<64> = Table::predefined(6, &LL_COUNTS, &LL_EXTRA);
static OF: Table<32> = Table::predefined(5, &OF_COUNTS, &OF_EXTRA);
static ML: Table<64> = Table::predefined(6, &ML_COUNTS, &ML_EXTRA);

/// The table of one field, and what a block of the frame can repeat.
#[derive(Clone, Debug)]
struct Field<const N: usize> {
    table: Table<N>,
    /// The table holds the predefined distribution, so a block that selects it copies nothing.
    standard: bool,
    /// A block of this frame, or the dictionary, gave the table to the decoder.
    known: bool,
}

impl<const N: usize> Field<N> {
    const fn new(extras: &'static [u8; 64]) -> Self {
        Self {
            table: Table::new(extras),
            standard: false,
            known: false,
        }
    }

    /// Reads the table of a dictionary.
    fn read(&mut self, input: &mut &[u8], codes: &Codes, work: &mut Work) -> Result<(), ErrorKind> {
        let mut counts = [0; SYMBOLS];
        let (log, counts) = codes.counts(input, N, &mut counts, work)?;
        self.table.build(log, counts);
        self.known = true;
        Ok(())
    }

    /// Selects the table with the fewest bits for `total` codes with these counts, and writes its description at `at`.
    /// Gives the mode of RFC 8878, section 3.1.1.3.2.1, and the position after the description.
    fn select<const D: usize>(
        &mut self,
        counts: &[u32],
        total: u32,
        effort: Effort,
        standard: &Table<D>,
        out: &mut [u8],
        at: usize,
    ) -> (u8, usize) {
        let last = counts.iter().rposition(|&count| count > 0).unwrap_or(0);
        let counts = &counts[..=last];
        let repeat = if self.known && !self.standard {
            self.table.cost(counts)
        } else {
            u64::MAX
        };
        // One code that the table does not hold costs more than 16 bits for each code of a short block.
        if effort == Effort::Reuse && total < 1000 && repeat < u64::from(total) << 13 {
            return (3, at);
        }
        let one = counts[last] == total;
        // The work of a table pays late, and its description takes more bits than a few codes save.
        let few = match effort {
            Effort::Good | Effort::Best => 8,
            Effort::Fast if N > 256 => 128,
            _ => 32,
        };
        // Nothing competes with the predefined table for a few codes of a first block.
        let basic = if one || total > few || repeat < u64::MAX {
            standard.cost(counts)
        } else {
            0
        };
        let least = basic.min(repeat);
        if one && least > 8 * 512 {
            self.table.single(last);
            (self.standard, self.known) = (false, true);
            store(out, at, last as u64);
            return (1, at + 1);
        }
        if !one && total > few {
            // A table with more states than half the codes, or a quarter of the offsets, does not pay for its description. Each
            // code that occurs needs a state.
            let used = counts.iter().map(|&count| u32::from(count > 0)).sum::<u32>();
            let fit = (total - 1).ilog2().saturating_sub(if N == 256 { 2 } else { 1 });
            #[expect(clippy::cast_possible_truncation, reason = "a table logarithm is at most 9")]
            let log = fit.max((used - 1).ilog2() + 1).clamp(5, N.ilog2()) as u8;
            let norm = &normalize(counts, total, log)[..=last];
            let new = cost(counts, norm, log);
            if new < least {
                let end = describe(norm, log, out, at);
                if new + (end - at) as u64 * 8 * 512 < least {
                    self.table.build(log, norm);
                    (self.standard, self.known) = (false, true);
                    return (2, end);
                }
            }
        }
        if repeat < basic {
            return (3, at);
        }
        if !self.standard {
            self.table.copy(standard);
            self.standard = true;
        }
        self.known = true;
        (0, at)
    }
}

/// The tables that the next block of a frame can repeat.
#[derive(Clone, Debug)]
pub(super) struct Sequences {
    ll: Field<512>,
    of: Field<256>,
    ml: Field<512>,
}

impl Sequences {
    pub(super) const EMPTY: Self = Self {
        ll: Field::new(&LL_EXTRA),
        of: Field::new(&OF_EXTRA),
        ml: Field::new(&ML_EXTRA),
    };

    /// Forgets the tables: a new frame starts, or the decoder did not get them.
    pub(super) fn forget(&mut self) {
        self.ll.known = false;
        self.of.known = false;
        self.ml.known = false;
    }

    /// Reads the tables of a dictionary (RFC 8878, section 5).
    pub(super) fn read(&mut self, input: &mut &[u8], work: &mut Work) -> Result<(), ErrorKind> {
        self.of.read(input, &OF_CODES, work)?;
        self.ml.read(input, &ML_CODES, work)?;
        self.ll.read(input, &LL_CODES, work)
    }

    /// The states of each code of the literal lengths, the match lengths, and the offsets.
    pub(super) fn counts(&self) -> impl Iterator<Item = u32> {
        let (ll, ml, of) = (self.ll.table.counts(), self.ml.table.counts(), self.of.table.counts());
        ll.take(36).chain(ml.take(53)).chain(of.take(32))
    }

    /// Writes the section at `at`, and gives the position after it. The counts are those of the codes, as in
    /// [`Counts`](super::split::Counts). A section that does not fit ends past `out`.
    pub(super) fn write(
        &mut self,
        sequences: &[Sequence],
        [lls, mls, ofs]: &[[u32; 64]; 3],
        effort: Effort,
        out: &mut [u8],
        mut at: usize,
    ) -> usize {
        let count = sequences.len();
        // A block has fewer than 0x7f00 sequences, so two bytes hold each count.
        let (header, bytes) = if count < 0x80 {
            (count, 1)
        } else {
            (count >> 8 | 0x80 | (count & 0xff) << 8, 2)
        };
        store(out, at, header as u64);
        at += bytes;
        if count == 0 {
            return at;
        }
        let modes = at;
        let total = u32::try_from(count).unwrap_or(u32::MAX);
        let (ll, end) = self.ll.select(lls, total, effort, &LL, out, at + 1);
        let (of, end) = self.of.select(ofs, total, effort, &OF, out, end);
        let (ml, end) = self.ml.select(mls, total, effort, &ML, out, end);
        if let Some(out) = out.get_mut(modes) {
            *out = ll << 6 | of << 4 | ml << 2;
        }
        stream(self, sequences, out, end)
    }
}

/// Writes the stream, from the last sequence to the first, and gives the position after it.
fn stream(tables: &Sequences, sequences: &[Sequence], out: &mut [u8], at: usize) -> usize {
    let (lls, ofs, mls) = (&tables.ll.table, &tables.of.table, &tables.ml.table);
    let mut bits = Bits::new(out, at);
    let Some((&last, rest)) = sequences.split_last() else {
        return bits.end();
    };
    let ll_cell = |[_, lengths]: Sequence| lls.cell(literal_code(lengths & LITERALS));
    let of_cell = |[value, _]: Sequence| ofs.cell(offset_code(value));
    let ml_cell = |[_, lengths]: Sequence| mls.cell(match_code(lengths >> LITERAL_BITS));
    extra(&mut bits, last, ll_cell(last), ml_cell(last));
    let mut ll = lls.start(ll_cell(last));
    let mut of = ofs.start(of_cell(last));
    let mut ml = mls.start(ml_cell(last));
    #[cfg(target_arch = "x86_64")]
    let rest = if crate::zstd::bmi2() {
        #[expect(unsafe_code, reason = "the kernel runs only on a CPU that has its features")]
        // SAFETY: the CPU has BMI2 and LZCNT.
        unsafe {
            x86_64::sequences(tables, rest, &mut bits, [&mut ll, &mut ml, &mut of])
        }
    } else {
        rest
    };
    for &sequence in rest.iter().rev() {
        bits.step(ofs, &mut of, of_cell(sequence));
        let ml_cell = ml_cell(sequence);
        bits.step(mls, &mut ml, ml_cell);
        let ll_cell = ll_cell(sequence);
        bits.step(lls, &mut ll, ll_cell);
        extra(&mut bits, sequence, ll_cell, ml_cell);
    }
    bits.last(mls, ml);
    bits.last(ofs, of);
    bits.last(lls, ll);
    bits.put(1, 1);
    bits.end()
}

/// Writes the extra bits, which are the low bits of each field. The states of a sequence and the bits that wait take
/// at most 33 bits, so one store serves up to 30 extra bits.
#[inline(always)]
fn extra(bits: &mut Bits<'_>, [value, lengths]: Sequence, ll: Cell, ml: Cell) {
    let low = |value: u32, n: u32| u64::from(value & !u32::MAX.wrapping_shl(n));
    let (ll, ml, of) = (ll.extra(), ml.extra(), value.leading_zeros() ^ 31);
    bits.put(low(lengths & LITERALS, ll), ll);
    if ll.wrapping_add(ml).wrapping_add(of) > 30 {
        bits.store();
    }
    bits.put(low(lengths >> LITERAL_BITS, ml), ml);
    bits.put(low(value, of), of);
    bits.store();
}
