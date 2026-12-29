//! One block: its tables, and the pass from its symbols to the last column of the transform.

use core::array;

use super::{
    ErrorKind, Reader, Stop,
    literals::{Fill, LITERALS_BYTES, Literals, ROWS},
    places::{self, List, Work},
    runs::Runs,
    symbols::{self, PIECE, PIECE_SLOTS, Piece, SYMBOLS_MAX, Symbols, TABLES_MAX, Tables},
    text::{self, Sorted},
    words::{Strip, strips_max},
};
use crate::{cache::LINE_BYTES, stream::word_bytes};

/// An entry of a row holds the number of earlier rows with the same byte, and from this bit on the byte.
pub(super) const BYTE: u32 = 20;

/// The codes that an entry can hold: each byte value, and then each word of the walk with words.
pub(super) const CODES: usize = 1 << (u32::BITS - BYTE);

/// A count of the bytes, or of the rows, of a block.
#[expect(clippy::cast_possible_truncation, reason = "a block has less than 2^20 bytes")]
#[inline(always)]
pub(super) const fn word(count: usize) -> u32 {
    count as u32
}

/// The slots of the rows: one before the first row, and the ones that the last run writes past its end.
const fn slots(limit: usize) -> usize {
    1 + limit + ROWS
}

/// The selectors that a block of up to `limit` bytes can use. A symbol gives at least one byte, and one ends the block.
const fn selectors_max(limit: usize) -> usize {
    limit / 50 + 1
}

/// The memory of the symbols of a piece.
const PIECE_BYTES: usize = PIECE_SLOTS + 2 * PIECE;

/// The memory of the literals of a piece and of the list, or of the build of a table.
const SCRATCH_BYTES: usize = {
    let literals = LITERALS_BYTES + places::WORK_BYTES;
    if literals > symbols::BUILD_BYTES {
        literals
    } else {
        symbols::BUILD_BYTES
    }
};

/// The words that a block of up to `limit` bytes needs: its rows, and then the larger of two parts. The symbols use the
/// first part. The walk uses the second one: the segments of the walk, and its bytes.
pub(super) const fn words(limit: usize) -> usize {
    let symbols = symbols::TABLES_BYTES + selectors_max(limit) + PIECE_BYTES + LINE_BYTES + SCRATCH_BYTES;
    let symbols = symbols.div_ceil(4);
    let symbols = symbols + 3 * strips_max(limit);
    let walk = 3 * text::segments_max(limit) + text::memory_words(limit);
    slots(limit) + if symbols > walk { symbols } else { walk }
}

/// The memory of the symbols.
struct Memory<'m> {
    tables: &'m mut [u8],
    selectors: &'m mut [u8],
    piece: &'m mut [u8],
    /// No call needs this part from the one before it.
    scratch: &'m mut [u8],
}

impl<'m> Memory<'m> {
    fn new(rest: &'m mut [u32], limit: usize) -> Self {
        let (tables, rest) = word_bytes(rest).split_at_mut(symbols::TABLES_BYTES);
        let (selectors, rest) = rest.split_at_mut(selectors_max(limit));
        let (piece, scratch) = rest.split_at_mut(PIECE_BYTES);
        // The scratch part starts at a cache line. A caller can move the memory between two calls, so only this part
        // can depend on its address.
        let gap = scratch.as_ptr().align_offset(LINE_BYTES);
        Self {
            tables,
            selectors,
            piece,
            scratch: &mut scratch[gap..],
        }
    }
}

/// The next `N` bytes of a part of the memory, and the rest.
pub(super) fn split_array<const N: usize>(memory: &mut [u8]) -> (&mut [u8; N], &mut [u8]) {
    let (array, rest) = memory.split_at_mut(N);
    (&mut array.as_chunks_mut().0[0], rest)
}

/// The part of a block that the next bits hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The checksum.
    Check,
    /// The randomized bit, the start of the text, and the map of the groups of 16 byte values.
    Start,
    /// The byte values that the block uses.
    Bytes,
    /// The counts of the tables and of the selectors.
    Counts,
    Selectors,
    /// The length of each code of each table.
    Lengths,
    Symbols,
}

/// The state of a block. Each part can stop at the end of the input and go on in a later call.
pub(super) struct Block {
    /// The largest block of the stream.
    pub(super) limit: usize,
    /// The CRC-32 of the text with expanded runs.
    pub(super) check: u32,
    part: Part,
    is_random: bool,
    /// The row of the last byte of the text.
    start: usize,
    /// The groups of 16 byte values that the block uses, one bit each.
    groups: u32,
    /// The next group, selector, or table.
    index: usize,
    tables: usize,
    selectors: usize,
    /// The tables in the order of their last use, four bits each.
    order: u32,
    /// The next symbol of a table, the length of its code or zero, and the lengths before it.
    symbol: usize,
    length: u32,
    lengths: [u8; SYMBOLS_MAX],
    symbols: Symbols,
    /// The counts of the piece that the input ended in: its symbols, and its literals with the last place.
    piece_len: usize,
    lasts_len: usize,
    list: List,
    /// The count of the long runs in the last column.
    strips: usize,
    /// For each byte value, the next row with it. After the last symbol, the first row of the sorted column with it.
    next: [u32; 256],
    /// The slots of the rows so far, with the one before the first row. After the last symbol, the count of the rows.
    len: usize,
    pub(super) runs: Runs,
}

impl Block {
    pub(super) const fn new() -> Self {
        Self {
            limit: 0,
            check: 0,
            part: Part::Check,
            is_random: false,
            start: 0,
            groups: 0,
            index: 0,
            tables: 0,
            selectors: 0,
            order: 0,
            symbol: 0,
            length: 0,
            lengths: [0; SYMBOLS_MAX],
            symbols: Symbols::new(),
            piece_len: 0,
            lasts_len: 0,
            list: List::new(),
            strips: 0,
            next: [0; 256],
            len: 0,
            runs: Runs::new(),
        }
    }

    /// Starts a block after its magic.
    pub(super) const fn begin(&mut self) {
        self.part = Part::Check;
    }

    /// The bytes of the block, before its runs expand.
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// Starts a part.
    const fn part(&mut self, part: Part) {
        self.part = part;
        self.index = 0;
    }

    /// Reads the block up to its last symbol.
    pub(super) fn read(&mut self, r: &mut Reader<'_>, workspace: &mut [u32]) -> Result<(), Stop> {
        let (rows, rest) = workspace[..words(self.limit)].split_at_mut(slots(self.limit));
        let (rest, strips) = rest.split_at_mut(rest.len() - 3 * strips_max(self.limit));
        let memory = Memory::new(rest, self.limit);
        loop {
            match self.part {
                Part::Check => {
                    self.check = r.take(32)?;
                    self.part(Part::Start);
                }
                Part::Start => {
                    r.fill(1 + 24 + 16)?;
                    self.is_random = r.take(1)? != 0;
                    self.start = r.take(24)? as usize;
                    self.groups = r.take(16)?;
                    self.list.used = 0;
                    self.part(Part::Bytes);
                }
                Part::Bytes => {
                    while self.index < 16 {
                        if self.groups << self.index & 0x8000 != 0 {
                            let mut values = r.take(16)?;
                            while values != 0 {
                                let place = values.leading_zeros() - 16;
                                [self.list.values[self.list.used], ..] = (16 * word(self.index) + place).to_le_bytes();
                                self.list.used += 1;
                                values ^= 0x8000 >> place;
                            }
                        }
                        self.index += 1;
                    }
                    if self.list.used == 0 {
                        return Err(ErrorKind::Tables.into());
                    }
                    self.part(Part::Counts);
                }
                Part::Counts => {
                    r.fill(3 + 15)?;
                    self.tables = r.take(3)? as usize;
                    self.selectors = r.take(15)? as usize;
                    if !(2..=TABLES_MAX).contains(&self.tables) {
                        return Err(ErrorKind::Tables.into());
                    }
                    if self.selectors == 0 {
                        return Err(ErrorKind::Selector.into());
                    }
                    self.order = 0x0054_3210;
                    self.part(Part::Selectors);
                }
                Part::Selectors => {
                    self.selectors(r, memory.selectors);
                    while self.index < self.selectors {
                        let table = self.selector(r)?;
                        // A block cannot use the selectors past this memory.
                        if let Some(slot) = memory.selectors.get_mut(self.index) {
                            *slot = table;
                        }
                        self.index += 1;
                    }
                    self.symbol = 0;
                    self.length = 0;
                    self.part(Part::Lengths);
                }
                Part::Lengths => {
                    let mut tables = Tables::new(memory.tables, self.selectors);
                    while self.index < self.tables {
                        self.lengths(r)?;
                        let lengths = &self.lengths[..self.symbol];
                        self.symbols.code(self.index, lengths, &mut tables, memory.scratch);
                        self.symbol = 0;
                        self.length = 0;
                        self.index += 1;
                    }
                    self.symbols.begin(word(self.list.used) + 1, self.selectors);
                    for (next, byte) in self.next.iter_mut().zip(0..) {
                        *next = byte << BYTE;
                    }
                    // Before the first literal, the count of the rows is one too high. The slot before the first row
                    // takes it.
                    let next = &mut self.next[usize::from(self.list.values[0])];
                    *next = next.wrapping_sub(1);
                    self.len = 0;
                    self.strips = 0;
                    self.piece_len = 0;
                    self.lasts_len = 0;
                    self.part(Part::Symbols);
                }
                Part::Symbols => return self.symbols(r, rows, strips.as_chunks_mut().0, memory),
            }
        }
    }

    /// Reads eight selectors at a time, while the input has their bits. A selector that is not valid stays for the next
    /// loop.
    fn selectors(&mut self, r: &mut Reader<'_>, selectors: &mut [u8]) {
        while self.index + 8 <= self.selectors {
            r.refill();
            if (r.have as usize) < 8 * TABLES_MAX {
                return;
            }
            let (mut bits, mut order, mut count, mut highest) = (r.bits, self.order, 0, 0);
            let tables: [u8; 8] = array::from_fn(|_| {
                let place = bits.leading_ones();
                highest = highest.max(place);
                bits = bits.wrapping_shl(place + 1);
                count += place + 1;
                let at = 4 * place;
                let table = order.wrapping_shr(at) & 15;
                let before = order & 1_u32.wrapping_shl(at).wrapping_sub(1);
                let after = order.wrapping_shr(at + 4).wrapping_shl(at + 4);
                order = after | before << 4 | table;
                table.to_le_bytes()[0]
            });
            if highest as usize >= self.tables {
                return;
            }
            for (slot, table) in selectors.iter_mut().skip(self.index).zip(tables) {
                *slot = table;
            }
            self.order = order;
            self.index += 8;
            r.skip(count);
        }
    }

    /// Reads one selector: the place of its table in the order of the last uses, as a count of ones.
    fn selector(&mut self, r: &mut Reader<'_>) -> Result<u8, Stop> {
        let place = loop {
            let place = r.bits.leading_ones();
            if place as usize >= self.tables {
                return Err(ErrorKind::Selector.into());
            }
            if place < r.have {
                break place;
            }
            r.fill(r.have + 1)?;
        };
        r.skip(place + 1);
        let at = 4 * place;
        let table = self.order >> at & 15;
        let before = self.order & ((1 << at) - 1);
        self.order = self.order >> (at + 4) << (at + 4) | before << 4 | table;
        Ok(table.to_le_bytes()[0])
    }

    /// Reads the lengths of the codes of one table.
    fn lengths(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        if self.length == 0 {
            self.length = r.take(5)?;
        }
        while self.symbol < self.list.used + 2 {
            // A step has the bits 10 for one bit more, and 11 for one bit less. The bit 0 ends the steps of a symbol.
            // A length needs less than `CODE_MAX` steps, if no step goes back.
            if r.have < 2 * symbols::CODE_MAX {
                r.refill();
            }
            let ends = !r.bits & u64::from_ne_bytes([0xaa; 8]);
            let taken = ends.leading_zeros();
            let less = r.bits & u64::from_ne_bytes([0x55; 8]) & !u64::MAX.checked_shr(taken).unwrap_or(0);
            let steps = taken / 2;
            if taken < r.have && steps < self.length && self.length + steps <= symbols::CODE_MAX {
                // No step can leave the range of the lengths.
                self.length = self.length + steps - 2 * less.count_ones();
                r.skip(taken + 1);
            } else if !(1..=symbols::CODE_MAX).contains(&self.length) {
                return Err(ErrorKind::CodeLength.into());
            } else {
                r.fill(1)?;
                if r.bits >> 63 != 0 {
                    r.fill(2)?;
                    self.length = if r.bits >> 62 == 2 {
                        self.length + 1
                    } else {
                        self.length - 1
                    };
                    r.skip(2);
                    continue;
                }
                r.skip(1);
            }
            self.lengths[self.symbol] = self.length.to_le_bytes()[0];
            self.symbol += 1;
        }
        Ok(())
    }

    /// Reads the symbols, and writes the rows that they give.
    fn symbols(
        &mut self,
        r: &mut Reader<'_>,
        rows: &mut [u32],
        strips: &mut [Strip],
        memory: Memory<'_>,
    ) -> Result<(), Stop> {
        let tables = Tables::new(memory.tables, self.selectors);
        let (symbols, lasts) = split_array(memory.piece);
        let (mut literals, scratch) = Literals::new(memory.scratch);
        let (mut work, _) = Work::new(scratch);
        let mut piece = Piece {
            symbols,
            len: self.piece_len,
            lasts: lasts.as_chunks_mut().0,
            lasts_len: self.lasts_len,
        };
        let mut fill = Fill::new(rows, &mut self.next, self.len, self.list.values[0], strips, self.strips);
        let end = loop {
            // The rows of a piece are written while the next piece is read.
            let end = self
                .symbols
                .read(r, &tables, memory.selectors, &mut piece, &literals, &mut fill);
            fill.step(&literals, PIECE);
            if matches!(end, Err(Stop::Input)) {
                // The piece goes on in the next call, so no result depends on the pieces of the input.
                (self.piece_len, self.lasts_len) = (piece.len, piece.lasts_len);
                break end;
            }
            if !literals.take(&mut piece) || fill.at + literals.rows() > 1 + self.limit {
                return Err(ErrorKind::BlockSize.into());
            }
            self.list.take(literals.places, literals.len, literals.bytes, &mut work);
            fill.begin();
            if !matches!(end, Ok(false)) {
                fill.step(&literals, PIECE);
                break end;
            }
        };
        (self.len, self.strips) = (fill.at, fill.strips_len);
        end?;
        self.len -= 1;
        if self.start < self.len {
            Ok(())
        } else {
            Err(ErrorKind::Start.into())
        }
    }

    /// Inverts the transform. The text then replaces the rows.
    pub(super) fn invert(&mut self, workspace: &mut [u32]) {
        let (rows, rest) = workspace[..words(self.limit)].split_at_mut(slots(self.limit));
        let (segments, memory) = rest.split_at_mut(3 * text::segments_max(self.limit));
        // An entry, plus the number of its byte, is the row before it in the text.
        let mut first = 0_u32;
        for (next, byte) in self.next.iter_mut().zip(0..) {
            let count = *next - (byte << BYTE);
            *next = first.wrapping_sub(byte << BYTE);
            first += count;
        }
        let rows = &mut rows[1..=self.len];
        let mut block = Sorted {
            rows,
            bases: &self.next,
            start: self.start,
        };
        text::invert(&mut block, self.strips, self.limit, segments.as_chunks_mut().0, memory);
        if self.is_random {
            text::restore(&mut word_bytes(rows)[..self.len]);
        }
        self.runs.begin();
    }

    /// Goes on with the last `len` bytes of the text of another block, after the copies of a byte.
    pub(super) const fn go_on(&mut self, len: usize, check: u32, copies: usize, byte: u8) {
        (self.len, self.check) = (len, check);
        self.runs.go_on(copies, byte);
    }

    /// Writes the text with expanded runs. Gives the count of the bytes, and whether the text ended.
    pub(super) fn write(&mut self, workspace: &mut [u32], output: &mut [u8]) -> Result<(usize, bool), ErrorKind> {
        self.runs.write(word_bytes(&mut workspace[1..]), self.len, output)
    }
}
