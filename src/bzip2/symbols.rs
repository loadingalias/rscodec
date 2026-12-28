//! The symbols of a block: from the bits of its codes to bytes.
//!
//! A symbol is a digit of a run, a literal, or the end of the block. A digit is 0 or 1. A literal is one more than its
//! place in the list of the last uses. The loop only stores the symbols, because each lookup waits for the one before
//! it. The other stages work on the symbols of a piece. One of them runs in the time that the lookups wait.

use core::{array, hint::cold_path};

use super::{
    ErrorKind, Reader, Stop,
    block::word,
    literals::{Fill, Literals},
};
#[cfg(target_arch = "x86_64")]
use crate::cpu::{
    self,
    x86::{AVX2, BMI2},
};

/// The symbols of one selector.
const GROUP: usize = 50;

/// The longest code, in bits.
pub(super) const CODE_MAX: u32 = 20;

/// The most code tables of a block.
pub(super) const TABLES_MAX: usize = 6;

/// The most symbols of a code: two digits of a run, 255 places of the list, and the end of the block.
pub(super) const SYMBOLS_MAX: usize = 258;

/// The most symbols of a piece. Each stage works on a piece, so its data stays in the first cache.
pub(super) const PIECE: usize = 2048;

/// The slots of a piece. A vector step reads and writes whole vectors past the last symbol.
pub(super) const PIECE_SLOTS: usize = PIECE + 128;

/// The first symbol of a literal.
pub(super) const LITERAL: u8 = 2;

/// The bytes that the loop over groups can load for one group: the bits that it holds, 50 codes, and one load.
const GROUP_BYTES: usize = (63 + GROUP * CODE_MAX as usize) / 8 + 8;

/// The least and the most bits of a lookup.
const LOOKUP_MIN: u32 = 8;
const LOOKUP_MAX: u32 = 11;

/// The entries that a build writes at one time. So a code can write past its last entry, and the next code writes over
/// them.
const STEP: usize = 8;

/// The memory of the tables, in bytes.
pub(super) const TABLES_BYTES: usize = TABLES_MAX * (9 << LOOKUP_MAX) + 8 * STEP;

/// The memory that a build needs, in bytes: the smaller tables of one symbol and of two.
pub(super) const BUILD_BYTES: usize = 2 * 4 * small(LOOKUP_MAX);

/// The place of the table of `bits` bits in the smaller tables. Each one has `STEP` entries more than it needs.
const fn small(bits: u32) -> usize {
    (1 << bits) + STEP * bits as usize
}

/// A canonical code, with a search for the length of each code.
#[derive(Clone, Copy)]
pub(super) struct Code {
    /// For each length, the end of its codes and of the shorter ones, as the first bits of a word of `CODE_MAX` bits.
    ends: [u32; CODE_MAX as usize],
    /// For each length, what gives the rank of a code when added to it.
    ranks: [u32; CODE_MAX as usize],
    /// The symbols, in the order of their codes.
    symbols: [u16; SYMBOLS_MAX],
}

impl Code {
    pub(super) const EMPTY: Self = Self {
        ends: [0; CODE_MAX as usize],
        ranks: [0; CODE_MAX as usize],
        symbols: [0; SYMBOLS_MAX],
    };

    /// Takes the length of the code of each symbol. A code with too few or too many codes is valid, as in bzip2 1.0.8.
    fn set(&mut self, lengths: &[u8]) {
        let mut counts = [0; CODE_MAX as usize + 1];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        let mut next = [0; CODE_MAX as usize + 1];
        let (mut word, mut rank) = (0_u32, 0_u32);
        for length in 1..=CODE_MAX as usize {
            next[length] = rank as usize;
            self.ranks[length - 1] = rank.wrapping_sub(word);
            rank += counts[length];
            word += counts[length];
            self.ends[length - 1] = word << (CODE_MAX as usize - length);
            word <<= 1;
        }
        for (symbol, &length) in (0..).zip(lengths) {
            let at = &mut next[usize::from(length)];
            self.symbols[*at] = symbol;
            *at += 1;
        }
    }

    /// Writes the table of the next `bits` bits. An entry has a symbol, and then the symbols that the table in `rests`
    /// gives for the bits after its code. The symbol `end` has no entry.
    #[inline(always)]
    fn table(&self, bits: u32, end: usize, rests: Option<&[Slot]>, to: &mut [Slot]) {
        let size = 1_usize << bits;
        let (mut at, mut rank, mut from) = (0, 0, 0);
        for (length, &to_end) in (1..=bits).zip(&self.ends) {
            let count = (to_end - from) as usize >> (CODE_MAX - length);
            from = to_end;
            let width = size >> length;
            let steps = width.next_multiple_of(STEP);
            let rests = rests.map(|rests| &rests[small(bits - length)..][..steps]);
            for &symbol in &self.symbols[rank..rank + count] {
                // A code with too many codes ends early.
                if at == size {
                    return;
                }
                let to = to[at..at + steps].as_chunks_mut::<STEP>().0;
                let first = match u8::try_from(symbol) {
                    Ok(byte) if usize::from(byte) != end => u32::from(byte) | length << LENGTH | 1 << COUNT,
                    _ => 0,
                };
                match rests {
                    Some(rests) if first != 0 => {
                        for (to, rests) in to.iter_mut().zip(rests.as_chunks::<STEP>().0) {
                            // The symbols after a code start at the second byte.
                            let rests = rests.map(u32::from_ne_bytes);
                            let rests = rests.map(|rest| (rest & 0xffff) << 8 | rest & 0xff << LENGTH);
                            *to = rests.map(|rest| first.wrapping_add(rest).to_ne_bytes());
                        }
                    }
                    _ => {
                        for to in to {
                            *to = [first.to_ne_bytes(); STEP];
                        }
                    }
                }
                at += width;
            }
            rank += count;
        }
        to[at..size].fill([0; 4]);
    }

    /// The symbol of the next bits and the length of its code, or `None` if no code starts with them.
    fn symbol(&self, bits: u64) -> Option<(u32, u32)> {
        let word = (bits >> (64 - CODE_MAX)) as u32;
        // The ends rise with the length.
        let shorter: u32 = self.ends.iter().map(|&end| u32::from(word >= end)).sum();
        let rank = (word >> (CODE_MAX - 1).checked_sub(shorter)?).wrapping_add(self.ranks[shorter as usize]);
        Some((u32::from(self.symbols[rank as usize]), shorter + 1))
    }
}

/// The symbols that start with the next bits: one to three of them in the low bytes, the first one lowest. Above them,
/// the length of their codes takes six bits, and their count takes two.
///
/// Zero is a special entry. The first code is too long for a lookup, ends the block, is not valid, or gives the last
/// place of the list, which does not fit in a byte.
type Entry = u32;
/// The bytes of an entry in the lent memory.
type Slot = [u8; 4];
const LENGTH: u32 = 24;
const COUNT: u32 = 30;

/// The bits of the codes of an entry.
#[inline(always)]
const fn length(entry: Entry) -> u32 {
    entry >> LENGTH & 63
}

/// The first `count` of the next bits, from 1 to `LOOKUP_MAX`.
#[inline(always)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the shift leaves at most `LOOKUP_MAX` bits"
)]
const fn first_bits(bits: u64, count: u32) -> usize {
    bits.wrapping_shr(u64::BITS.wrapping_sub(count)) as usize
}

/// The tables of a block. Each part has `1 << bits` entries for each table.
pub(super) struct Tables<'w> {
    bits: u32,
    /// The entries, and the bits of each one. The next lookup waits for those bits, so they are apart, in fewer cache
    /// lines.
    entries: &'w mut [Slot],
    lengths: &'w mut [u8],
    /// The entries of one symbol, for the end of a group.
    singles: &'w mut [Slot],
}

impl<'w> Tables<'w> {
    /// The tables of a block in the lent memory. A small block does not pay for large tables, so `selectors` gives
    /// their size.
    pub(super) fn new(memory: &'w mut [u8], selectors: usize) -> Self {
        let bits = (selectors.ilog2() + 3).clamp(LOOKUP_MIN, LOOKUP_MAX);
        let (entries, memory) = memory.split_at_mut(TABLES_MAX * (4 << bits) + 4 * STEP);
        let (singles, memory) = memory.split_at_mut(TABLES_MAX * (4 << bits) + 4 * STEP);
        Self {
            bits,
            entries: entries.as_chunks_mut().0,
            singles: singles.as_chunks_mut().0,
            lengths: &mut memory[..TABLES_MAX << bits],
        }
    }

    /// Builds table `index` for a code. The symbol `end` ends the block. A block builds its tables in order.
    fn build(&mut self, index: usize, code: &Code, end: usize, scratch: &mut [u8]) {
        let bits = self.bits;
        let size = 1_usize << bits;
        let at = index * size;
        let (entries, singles) = (&mut self.entries[at..], &mut self.singles[at..]);
        code.table(bits, end, None, singles);
        if bits == LOOKUP_MIN {
            // So few symbols do not pay for entries of more than one.
            entries[..size].copy_from_slice(&singles[..size]);
        } else {
            // The bits that the shortest code leaves. For each count of bits up to it, there is a table of one symbol
            // and one of two.
            let shortest = word(code.ends.iter().take_while(|&&end| end == 0).count()) + 1;
            let left = bits.saturating_sub(shortest);
            let (ones, twos) = scratch.as_chunks_mut().0.split_at_mut(small(LOOKUP_MAX));
            code.table(left, end, None, &mut ones[small(left)..]);
            halve(ones, left, None);
            code.table(left, end, Some(ones), &mut twos[small(left)..]);
            halve(twos, left, Some(ones));
            code.table(bits, end, Some(twos), entries);
        }
        let lengths = self.lengths[at..at + size].as_chunks_mut::<{ 2 * STEP }>().0;
        for (lengths, entries) in lengths.iter_mut().zip(entries.as_chunks().0) {
            *lengths = entries.map(|entry| length(u32::from_ne_bytes(entry)).to_le_bytes()[0]);
        }
    }
}

/// Writes the tables of less than `bits` bits from the one of `bits` bits. The entry of some bits is the one of the
/// next table for these bits and a zero. If its codes need that zero, it is the entry of `others`.
#[inline(always)]
fn halve(tables: &mut [Slot], bits: u32, others: Option<&[Slot]>) {
    for bits in (0..bits).rev() {
        let (to, from) = tables.split_at_mut(small(bits + 1));
        let to = to[small(bits)..].as_chunks_mut::<STEP>().0;
        let steps = (1_usize << bits).div_ceil(STEP);
        for (step, (to, from)) in to[..steps]
            .iter_mut()
            .zip(from.as_chunks::<{ 2 * STEP }>().0)
            .enumerate()
        {
            let others = others.map_or([0; STEP], |others| {
                others[small(bits) + step * STEP..]
                    .first_chunk()
                    .map_or([0; STEP], |others| others.map(u32::from_ne_bytes))
            });
            let entries: [u32; STEP] = array::from_fn(|at| u32::from_ne_bytes(from[2 * at]));
            // A mask for each entry in place of a branch.
            let fits = entries.map(|entry| u32::from(length(entry) <= bits).wrapping_neg());
            *to = array::from_fn(|at| (entries[at] & fits[at] | others[at] & !fits[at]).to_ne_bytes());
        }
    }
}

/// The symbols of a piece.
pub(super) struct Piece<'w> {
    pub(super) symbols: &'w mut [u8; PIECE_SLOTS],
    pub(super) len: usize,
    /// The literals with the last place of a list of 256 values. That symbol does not fit in a byte, so the piece has
    /// the symbol before it.
    pub(super) lasts: &'w mut [[u8; 2]],
    pub(super) lasts_len: usize,
}

impl Piece<'_> {
    fn add(&mut self, symbol: u32) {
        if symbol > 0xff {
            self.lasts[self.lasts_len] = [self.len.to_le_bytes()[0], self.len.to_le_bytes()[1]];
            self.lasts_len += 1;
        }
        self.symbols[self.len] = symbol.min(0xff).to_le_bytes()[0];
        self.len += 1;
    }
}

/// The place in the symbols of a block.
pub(super) struct Symbols {
    codes: [Code; TABLES_MAX],
    /// The symbol that ends the block.
    end: u32,
    /// The count of the selectors, and the number of the next one.
    selectors: usize,
    next: usize,
    /// The table of the group, and the symbols that are left in it.
    table: usize,
    left: usize,
}

impl Symbols {
    pub(super) const fn new() -> Self {
        Self {
            codes: [Code::EMPTY; TABLES_MAX],
            end: 0,
            selectors: 0,
            next: 0,
            table: 0,
            left: 0,
        }
    }

    /// Takes the codes of table `index`, from the length of the code of each symbol.
    pub(super) fn code(&mut self, index: usize, lengths: &[u8], tables: &mut Tables<'_>, scratch: &mut [u8]) {
        let code = &mut self.codes[index];
        code.set(lengths);
        tables.build(index, code, lengths.len() - 1, scratch);
    }

    /// Starts at the first symbol of a block.
    pub(super) const fn begin(&mut self, end: u32, selectors: usize) {
        self.end = end;
        self.selectors = selectors;
        self.next = 0;
        self.left = 0;
    }

    /// Adds symbols to a piece. Gives `true` at the end of the block, and `false` when the piece is full. A literal
    /// takes the place of the symbol that ends the block, so each run is before a literal.
    ///
    /// `selectors` has the table of each group, up to the end of the largest block. `fill` writes rows of the piece
    /// before, whose literals are in `literals`, in the time that the lookups wait.
    pub(super) fn read(
        &mut self,
        r: &mut Reader<'_>,
        tables: &Tables<'_>,
        selectors: &[u8],
        piece: &mut Piece<'_>,
        literals: &Literals<'_>,
        fill: &mut Fill<'_>,
    ) -> Result<bool, Stop> {
        // A block cannot use the selectors past the memory for them.
        let selectors = &selectors[..self.selectors.min(selectors.len())];
        loop {
            if self.left == 0 {
                if self.groups(r, tables, selectors, piece, literals, fill)?
                    || self.last_groups(r, tables, selectors, piece, literals, fill)
                {
                    return Ok(true);
                }
                if piece.len > PIECE - GROUP {
                    return Ok(false);
                }
                self.table = usize::from(*selectors.get(self.next).ok_or(ErrorKind::Code)?);
                self.next += 1;
                self.left = GROUP;
            }
            // The input can end in the group, so each symbol checks for it. The bits that are not there read as zero.
            // So no other bits give a lower code.
            if r.have < CODE_MAX {
                r.refill();
            }
            let index = first_bits(r.bits, tables.bits);
            let entry = u32::from_ne_bytes(tables.singles[self.table << tables.bits | index]);
            let (symbol, length) = if entry == 0 {
                self.codes[self.table].symbol(r.bits).ok_or(ErrorKind::Code)?
            } else {
                (entry & 0xff, length(entry))
            };
            if length > r.have {
                return Err(Stop::Input);
            }
            r.skip(length);
            self.left -= 1;
            if symbol == self.end {
                piece.add(u32::from(LITERAL));
                return Ok(true);
            }
            piece.add(symbol);
        }
    }

    /// Reads the last whole groups of the input, from a copy with zeros after it. A group that takes those bits, or
    /// that gives a refusal, does not count. Gives `true` at the end of the block.
    fn last_groups(
        &mut self,
        r: &mut Reader<'_>,
        tables: &Tables<'_>,
        selectors: &[u8],
        piece: &mut Piece<'_>,
        literals: &Literals<'_>,
        fill: &mut Fill<'_>,
    ) -> bool {
        while piece.len <= PIECE - GROUP {
            let input = &r.input[r.read..];
            let mut copy = [0; GROUP_BYTES];
            copy[..input.len()].copy_from_slice(input);
            let mut group = Reader {
                input: &copy,
                read: 0,
                bits: r.bits,
                have: r.have,
            };
            let before = (self.next, piece.len, piece.lasts_len);
            let result = self.groups(&mut group, tables, selectors, piece, literals, fill);
            // The zeros that the group loaded. If it used none, it still has them.
            let zeros = word(8 * group.read.saturating_sub(input.len()));
            match result {
                Ok(is_end) if zeros <= group.have => {
                    r.read += group.read.min(input.len());
                    r.have = group.have - zeros;
                    r.bits = group.bits;
                    if is_end {
                        return true;
                    }
                }
                _ => {
                    (self.next, piece.len, piece.lasts_len) = before;
                    break;
                }
            }
        }
        false
    }

    /// Reads whole groups while the input and the piece have the room for one. Gives `true` at the end of the block.
    #[inline(never)]
    fn groups(
        &mut self,
        r: &mut Reader<'_>,
        tables: &Tables<'_>,
        selectors: &[u8],
        piece: &mut Piece<'_>,
        literals: &Literals<'_>,
        fill: &mut Fill<'_>,
    ) -> Result<bool, ErrorKind> {
        #[cfg(target_arch = "x86_64")]
        if cpu::caps().has(AVX2.union(BMI2)) {
            #[expect(unsafe_code, reason = "the copy runs only on a CPU that has its features")]
            // SAFETY: the condition checked the features.
            return unsafe { self.groups_avx2(r, tables, selectors, piece, literals, fill) };
        }
        self.groups_with(r, tables, selectors, piece, literals, fill)
    }

    /// [`Self::groups_with`] compiled for BMI2 and AVX2. A shift by a bit count from the input is then one instruction.
    ///
    /// # Safety
    /// The CPU must support AVX2 and BMI2.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi2")]
    fn groups_avx2(
        &mut self,
        r: &mut Reader<'_>,
        tables: &Tables<'_>,
        selectors: &[u8],
        piece: &mut Piece<'_>,
        literals: &Literals<'_>,
        fill: &mut Fill<'_>,
    ) -> Result<bool, ErrorKind> {
        self.groups_with(r, tables, selectors, piece, literals, fill)
    }

    #[inline(always)]
    #[expect(
        unsafe_code,
        reason = "each group checks its room in the input and in the piece, and a lookup has no index past its table"
    )]
    fn groups_with(
        &mut self,
        r: &mut Reader<'_>,
        tables: &Tables<'_>,
        selectors: &[u8],
        piece: &mut Piece<'_>,
        literals: &Literals<'_>,
        fill: &mut Fill<'_>,
    ) -> Result<bool, ErrorKind> {
        /// The lookups for one load of the input. They take at most 55 bits.
        const LOOKUPS: usize = 5;
        const { assert!(LOOKUPS * LOOKUP_MAX as usize <= 56) };
        /// The literals whose rows are written after each load of the input.
        const STEP: usize = 8;
        let input = r.input;
        let (mut bits, mut have, mut at) = (r.bits, r.have, r.read);
        let mut result = Ok(false);
        let size = 1_usize << tables.bits;
        'groups: while piece.len <= PIECE - GROUP && input.len() - at >= GROUP_BYTES {
            let Some(&table) = selectors.get(self.next) else {
                result = Err(ErrorKind::Code);
                break;
            };
            self.next += 1;
            let table = usize::from(table);
            let part = table * size..(table + 1) * size;
            let entries = &tables.entries[part.clone()];
            let lengths = &tables.lengths[part.clone()];
            let singles = &tables.singles[part];
            let mut len = piece.len;
            let end = len + GROUP;
            // Fills the word up to at least 56 bits.
            macro_rules! refill {
                () => {
                    // SAFETY: the group started with `GROUP_BYTES` bytes from `at` on. Since then, `at` moved over at
                    // most the bits of the group and the bits that the word holds. So eight bytes are left.
                    let word = unsafe { input.as_ptr().add(at).cast::<[u8; 8]>().read() };
                    bits |= u64::from_be_bytes(word).wrapping_shr(have);
                    at = at.wrapping_add((63_u32.wrapping_sub(have) >> 3) as usize);
                    have |= 56;
                };
            }
            // The entry of the next bits in a table.
            macro_rules! lookup {
                ($table:expr) => {{
                    // SAFETY: the index has `tables.bits` bits, so it is below `size`, the length of each part.
                    unsafe { *$table.get_unchecked(first_bits(bits, tables.bits)) }
                }};
            }
            // Adds the symbols of an entry, and takes the bits of their codes. Gives the count of the symbols.
            macro_rules! add {
                ($entry:expr, $length:expr) => {{
                    let (entry, length): (u32, u32) = ($entry, $length);
                    let symbols = piece.symbols.as_mut_ptr();
                    // SAFETY: the group started with at most `PIECE - GROUP` symbols, and it adds at most `GROUP`. So
                    // `len` is at most `PIECE`, and the array has the slots of this write.
                    unsafe { symbols.add(len).cast::<[u8; 4]>().write(entry.to_le_bytes()) };
                    bits = bits.wrapping_shl(length);
                    let count = entry >> COUNT;
                    len = len.wrapping_add(count as usize);
                    count
                }};
            }
            // Adds the symbol of a special entry.
            macro_rules! special {
                () => {{
                    cold_path();
                    refill!();
                    piece.len = len;
                    let Some((symbol, length)) = self.codes[table].symbol(bits) else {
                        result = Err(ErrorKind::Code);
                        break 'groups;
                    };
                    bits = bits.wrapping_shl(length);
                    have = have.wrapping_sub(length);
                    if symbol == self.end {
                        piece.add(u32::from(LITERAL));
                        result = Ok(true);
                        break 'groups;
                    }
                    piece.add(symbol);
                    len = piece.len;
                }};
            }
            while len <= end - 3 * LOOKUPS {
                refill!();
                let mut taken = 0_u32;
                let is_special = 'lookups: {
                    macro_rules! add_next {
                        () => {
                            let (entry, length) = (lookup!(entries), u32::from(lookup!(lengths)));
                            taken = taken.wrapping_add(length);
                            if add!(u32::from_ne_bytes(entry), length) == 0 {
                                break 'lookups true;
                            }
                        };
                    }
                    add_next!();
                    add_next!();
                    add_next!();
                    add_next!();
                    add_next!();
                    false
                };
                have = have.wrapping_sub(taken);
                if is_special {
                    special!();
                }
                fill.step(literals, STEP);
            }
            // The group ends, so the last lookups take one symbol each.
            while len < end {
                refill!();
                let entry = if len <= end - 3 {
                    lookup!(entries)
                } else {
                    lookup!(singles)
                };
                let entry = u32::from_ne_bytes(entry);
                have = have.wrapping_sub(length(entry));
                if add!(entry, length(entry)) == 0 {
                    special!();
                }
            }
            piece.len = len;
        }
        fill.step(literals, PIECE);
        (r.bits, r.have, r.read) = (bits, have, at);
        result
    }
}
