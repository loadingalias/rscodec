//! The FSE tables of the encoder: normalized counts, their description, and the transform of each code.

use super::super::entropy::{SYMBOLS, spread_low, state_symbols};
use super::bits::Bits;

/// The codes of a table: at least the 53 match length codes, and a power of two.
const CODES: usize = 64;

/// The transform of a code. The sum of a state and the low half, shifted right by 16, gives the bits that leave the
/// state. The sum of the shifted state and the 16 bits above gives the slot of the next state. The top holds the count
/// of the extra bits of the code.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cell(u64);

impl Cell {
    /// A code that the table does not hold. One costs more bits than any table description saves.
    const ABSENT: Self = Self(0xffff_0000);

    /// The transform of a code with `count` of `1 << log` states, after the states of the codes `before` it.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a slot is below 512, and its difference wraps"
    )]
    const fn new(log: u32, count: u32, before: u32, extra: u8) -> Self {
        let bits = most_bits(log, count);
        let low = (bits << 16).wrapping_sub(count << bits);
        let slot = before.wrapping_sub(count) as u16;
        Self(low as u64 | (slot as u64) << 32 | (extra as u64) << 48)
    }

    /// The count of the extra bits of the code.
    #[inline(always)]
    pub(super) const fn extra(self) -> u32 {
        (self.0 >> 48) as u32
    }

    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the low half of a cell")]
    const fn low(self) -> u32 {
        self.0 as u32
    }
}

/// The most bits that leave a state for a code with `count` states. The states from `count << bits` on give this
/// many, and the states below give one bit less.
const fn most_bits(log: u32, count: u32) -> u32 {
    if count > 1 { log - (count - 1).ilog2() } else { log }
}

/// The encoding table of a sequence field or of the Huffman weights, with room for `N` states.
#[derive(Clone, Debug)]
pub(super) struct Table<const N: usize> {
    log: u32,
    /// The count of the extra bits of each code.
    extras: &'static [u8; CODES],
    pub(super) cells: [Cell; CODES],
    pub(super) states: [u16; N],
}

/// The state of one stream, which is written from its last code to its first.
#[derive(Clone, Copy, Debug)]
pub(super) struct State(pub(super) u32);

impl<const N: usize> Table<N> {
    /// A table that holds no code.
    pub(super) const fn new(extras: &'static [u8; CODES]) -> Self {
        Self {
            log: 0,
            extras,
            cells: [Cell::ABSENT; CODES],
            states: [1; N],
        }
    }

    /// The table of a predefined distribution, built at compile time.
    pub(super) const fn predefined(log: u8, counts: &[i16], extras: &'static [u8; CODES]) -> Self {
        let mut table = Self::new(extras);
        table.fill(log, &spread_low(log, counts), counts);
        table
    }

    /// Builds the table of normalized counts.
    pub(super) fn build(&mut self, log: u8, counts: &[i16]) {
        self.fill(log, &state_symbols(log, counts), counts);
    }

    /// Builds the table that holds only `code`, which takes no bits.
    pub(super) fn single(&mut self, code: usize) {
        self.log = 0;
        self.cells = [Cell::ABSENT; CODES];
        self.cells[code] = Cell::new(0, 1, 0, self.extras[code]);
        self.states[0] = 1;
    }

    /// Takes the content of a smaller table.
    pub(super) fn copy<const M: usize>(&mut self, table: &Table<M>) {
        self.log = table.log;
        self.cells = table.cells;
        self.states[..M].copy_from_slice(&table.states);
    }

    #[expect(clippy::cast_possible_truncation, reason = "a table has at most 512 states")]
    const fn fill(&mut self, log: u8, symbols: &[u8; N], counts: &[i16]) {
        const { assert!(N.is_power_of_two()) }
        self.log = log as u32;
        self.cells = [Cell::ABSENT; CODES];
        // The next slot of each code. Its states are in one run, in the order of the table.
        let mut slots = [0u16; CODES];
        let mut before = 0;
        let mut code = 0;
        while code < counts.len() {
            let count = counts[code].unsigned_abs() as u32;
            if count > 0 {
                self.cells[code] = Cell::new(self.log, count, before, self.extras[code]);
                slots[code] = before as u16;
                before += count;
            }
            code += 1;
        }
        let size = 1 << log;
        let mut state = 0;
        while state < size {
            let slot = &mut slots[symbols[state & (N - 1)] as usize & (CODES - 1)];
            self.states[*slot as usize & (N - 1)] = (size + state) as u16;
            *slot = slot.wrapping_add(1);
            state += 1;
        }
    }

    /// The mean bits that the table takes for codes with these counts, in units of 1/512 bits.
    pub(super) fn cost(&self, counts: &[u32]) -> u64 {
        let cost: u64 = counts
            .iter()
            .zip(&self.cells)
            .map(|(&count, cell)| {
                // Of the `1 << log` states, those from `count << bits` on take the most bits, and the others one less.
                let sum = cell.low().wrapping_add(2 << self.log);
                let mean = ((sum >> 16).wrapping_sub(1) << self.log).wrapping_add(sum & 0xffff);
                u64::from(count) * u64::from(mean)
            })
            .sum();
        cost << (9 - self.log)
    }

    /// The states of each code.
    pub(super) fn counts(&self) -> impl Iterator<Item = u32> {
        self.cells.iter().map(|cell| {
            let bits = cell.low().wrapping_add(1 << 15) >> 16;
            (bits << 16).wrapping_sub(cell.low()).wrapping_shr(bits)
        })
    }

    #[inline(always)]
    pub(super) fn cell(&self, code: usize) -> Cell {
        self.cells[code & (CODES - 1)]
    }

    /// The first state, which holds the code of `cell` and takes no bits.
    #[inline(always)]
    pub(super) fn start(&self, cell: Cell) -> State {
        let bits = cell.low().wrapping_add(1 << 15) >> 16;
        self.next(cell, (bits << 16).wrapping_sub(cell.low()).wrapping_shr(bits))
    }

    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps the slot in the table")]
    fn next(&self, cell: Cell, shifted: u32) -> State {
        let slot = u64::from(shifted).wrapping_add(cell.0 >> 32) as usize;
        State(u32::from(self.states[slot & (N - 1)]))
    }
}

/// The logarithm of the table for `total` codes up to `last`. A larger table than `total >> less` states does not pay
/// for its description, and each code that occurs needs a state.
#[expect(clippy::cast_possible_truncation, reason = "a table logarithm is at most 11")]
pub(super) fn table_log(total: u32, last: usize, log_max: u32, less: u32) -> u8 {
    let least = total.ilog2().min(last.max(1).ilog2() + 1) + 1;
    let fit = (total - 1).ilog2().saturating_sub(less);
    fit.max(least).clamp(5, log_max) as u8
}

/// Scales counts of `total` codes to a table of `1 << log` states, with a state for each code that occurs. At least
/// two codes occur, and the table has a state for each of them. There are at most [`SYMBOLS`] counts.
#[expect(clippy::cast_possible_truncation, reason = "a table has at most 512 states")]
pub(super) fn normalize(counts: &[u32], total: u32, log: u8) -> [i16; SYMBOLS] {
    let mut norm = [0; SYMBOLS];
    // The states of one code in a fraction of 53 bits.
    let scale = (1u64 << 62) / u64::from(total);
    let shift = 62 - u32::from(log);
    let mut left = 1i32 << log;
    let mut largest = 0;
    for (code, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let share = u64::from(count) * scale + (1 << (shift - 1));
        norm[code] = ((share >> shift) as i16).max(1);
        left -= i32::from(norm[code]);
        if norm[code] > norm[largest] {
            largest = code;
        }
    }
    // The code with the most states takes the difference. When it would lose more than half of its states, the code
    // with the most states at each turn loses one.
    while -left > i32::from(norm[largest]) / 2 {
        norm[largest] -= 1;
        left += 1;
        for code in 0..counts.len() {
            if norm[code] > norm[largest] {
                largest = code;
            }
        }
    }
    norm[largest] += left as i16;
    norm
}

/// The mean bits that the table of `norm` takes for codes with these counts, in units of 1/512 bits.
pub(super) fn cost(counts: &[u32], norm: &[i16], log: u8) -> u64 {
    let log = u32::from(log);
    let cost: u64 = counts
        .iter()
        .zip(norm)
        .map(|(&count, norm)| {
            let states = u32::from(norm.unsigned_abs());
            let bits = most_bits(log, states);
            u64::from(count) * u64::from(((bits + 1) << log) - (states << bits))
        })
        .sum();
    cost << (9 - log)
}

/// Writes the description of a table (RFC 8878, section 4.1.1) at `at`, and gives the position after it.
pub(super) fn describe(norm: &[i16], log: u8, out: &mut [u8], at: usize) -> usize {
    let mut bits = Bits::new(out, at);
    bits.put(u64::from(log) - 5, 4);
    let mut left = 1u32 << log;
    let mut code = 0;
    while left > 0 {
        let count = norm[code];
        code += 1;
        // The values below `short` take `width` bits, and the others one bit more.
        let width = (left + 1).ilog2();
        let short = (2 << width) - 2 - left;
        let value = u32::from((count + 1).unsigned_abs());
        let field = if value >> width == 0 { value } else { value + short };
        bits.put(u64::from(field), width + u32::from(value >= short));
        bits.store();
        left -= u32::from(count.unsigned_abs());
        if count == 0 {
            let mut run = norm[code..].iter().take_while(|&&count| count == 0).count();
            code += run;
            loop {
                bits.put(run.min(3) as u64, 2);
                bits.store();
                if run < 3 {
                    break;
                }
                run -= 3;
            }
        }
    }
    bits.end()
}

impl Bits<'_> {
    /// Moves `state` to the code of `cell`, and adds the bits that leave the state.
    #[inline(always)]
    pub(super) fn step<const N: usize>(&mut self, table: &Table<N>, state: &mut State, cell: Cell) {
        let n = state.0.wrapping_add(cell.low()) >> 16;
        self.put(u64::from(state.0 & !u32::MAX.wrapping_shl(n)), n);
        *state = table.next(cell, state.0.wrapping_shr(n));
    }

    /// Adds the bits that give the decoder the last state written.
    #[inline(always)]
    pub(super) const fn last<const N: usize>(&mut self, table: &Table<N>, state: State) {
        self.put(state.0 as u64 & ((1 << table.log) - 1), table.log);
    }
}
