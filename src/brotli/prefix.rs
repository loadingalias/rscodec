//! Prefix codes, RFC 7932 Sections 3.4 and 3.5: their reading from the stream, one unit at a time, and their
//! decoding tables.

use super::{ErrorKind, Reader, Stop, mask};

/// The bits of the root of a table. A longer code continues in a second-level table.
pub(super) const ROOT_BITS: u32 = 8;
pub(super) const ROOT: usize = 1 << ROOT_BITS;
/// The bits of the wide root of the literal, command, and distance codes of a meta-block whose wide tables fit the
/// arena. Fewer codes then continue in a second-level table, whose test the CPU often mispredicts.
pub(super) const WIDE_BITS: u32 = 10;
pub(super) const WIDE: usize = 1 << WIDE_BITS;

/// The largest table of a complete code with lengths of at most 15 bits, by the method of zlib's
/// `examples/enough.c`, which gives the bounds of Google's decoder for an 8-bit root: block types (alphabet 258),
/// block counts (26), context maps (272), literals (256), commands (704), and distances (at most 520).
pub(super) const TABLE_TYPES: usize = 632;
pub(super) const TABLE_COUNTS: usize = 396;
pub(super) const TABLE_MAP: usize = 646;
pub(super) const TABLE_LITERAL: usize = 630;
pub(super) const TABLE_COMMAND: usize = 1080;
pub(super) const TABLE_DISTANCE: usize = 896;
/// The same bounds for a wide root.
pub(super) const WIDE_LITERAL: usize = 1302;
pub(super) const WIDE_COMMAND: usize = 1752;
pub(super) const WIDE_DISTANCE: usize = 1568;

/// The largest alphabet: insert-and-copy lengths.
pub(super) const ALPHABET_MAX: usize = 704;

/// The order of the code length code lengths, RFC 7932 Section 3.5.
const ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// The length and the value of the code length code length that the next 4 bits start, RFC 7932 Section 3.5.
const CL_LENGTH: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 4, 2, 2, 2, 3, 2, 2, 2, 4];
const CL_VALUE: [u8; 16] = [0, 4, 3, 2, 0, 4, 3, 1, 0, 4, 3, 2, 0, 4, 3, 5];

/// The code length that a repeat of code 16 repeats before any non-zero length.
const LENGTH_FIRST: u8 = 8;

/// The space of a complete code with lengths of at most 15 bits.
const SPACE: i32 = 1 << 15;

/// A table entry: the symbol, or the offset of a second-level table, above bit 16, and the code length below.
/// A link to a second-level table has the length of its root and its own bits.
pub(super) const fn entry(len: u32, value: u32) -> u32 {
    (value << 16) | len
}

/// The entry of the code that `bits` starts, in a table with a root of `root_bits`. `bits` holds the code in its
/// low bits.
#[inline(always)]
pub(super) fn lookup(table: &[u32], bits: u64, root_bits: u32) -> u32 {
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps the bits of the root")]
    let root = table[(bits as usize) & ((1 << root_bits) - 1)];
    let len = root & 0xff;
    if len <= root_bits {
        return root;
    }
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps at most 7 bits")]
    let low = (bits >> root_bits & mask(len - root_bits)) as usize;
    table[(root >> 16) as usize + low]
}

/// The entry of the code at `offset` in `tables` that `bits` starts, from `root`, the first `N` entries from that
/// offset, of which the root of the code takes `root_mask + 1`. A root of a fixed size needs no bounds check. A root
/// of fewer than `N` entries has no second level.
#[inline(always)]
pub(super) fn lookup_root<const N: usize>(
    root: &[u32; N],
    root_mask: usize,
    tables: &[u32],
    offset: u32,
    bits: u64,
) -> u32 {
    let root_bits = N.trailing_zeros();
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps the bits of the root")]
    let entry = root[(bits as usize) & root_mask & (N - 1)];
    let len = entry & 0xff;
    if len <= root_bits {
        return entry;
    }
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps at most 7 bits")]
    let low = (bits >> root_bits & mask(len - root_bits)) as usize;
    // The link stays inside the table of the code, and the access is checked.
    tables[(offset as usize).wrapping_add((entry >> 16) as usize).wrapping_add(low)]
}

/// The bits of `code`, `len` bits long, in the order in which the stream holds them.
const fn reverse(code: u32, len: u32) -> usize {
    (code.reverse_bits() >> (32 - len)) as usize
}

/// Writes `value` at `start` and each `step` after it.
fn replicate(table: &mut [u32], start: usize, step: usize, value: u32) {
    let mut at = start;
    while at < table.len() {
        table[at] = value;
        at += step;
    }
}

/// The symbols of one code with their lengths, in increasing symbol order, the count of each length, and the
/// symbols longer than the root in the order of their canonical codes.
pub(super) struct Code {
    syms: [(u16, u8); ALPHABET_MAX],
    len: usize,
    counts: [u16; 16],
    /// The symbols longer than the root, by length and then by symbol, as [`Code::prepare`] sorts them.
    long: [u16; ALPHABET_MAX],
}

impl Code {
    pub(super) const EMPTY: Self = Self {
        syms: [(0, 0); ALPHABET_MAX],
        len: 0,
        counts: [0; 16],
        long: [0; ALPHABET_MAX],
    };

    fn clear(&mut self) {
        self.len = 0;
        self.counts = [0; 16];
    }

    fn push(&mut self, sym: u32, len: u8) {
        self.push_run(sym, 1, len);
    }

    /// Adds `count` symbols from `first`, each with the code length `len`, with one update of the counts.
    fn push_run(&mut self, first: u32, count: u32, len: u8) {
        let end = self.len + count as usize;
        for (slot, sym) in self.syms[self.len..end].iter_mut().zip(first..) {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a symbol is below the largest alphabet, 704"
            )]
            let sym = sym as u16;
            *slot = (sym, len);
        }
        self.len = end;
        #[expect(clippy::cast_possible_truncation, reason = "a code has at most 704 symbols")]
        let count = count as u16;
        self.counts[usize::from(len)] += count;
    }

    /// Lays out the table of the code with a root of `root_bits`, and gives its entries: the root and each
    /// second-level table. The layout follows from the counts alone, as each code is canonical.
    pub(super) fn prepare(&mut self, root_bits: u32) -> usize {
        let root = 1usize << root_bits;
        let first = root_bits as usize + 1;
        // A counting sort of the long symbols puts them in the order of their codes.
        let mut at = [0; 16];
        let mut total = 0;
        for (len, count) in self.counts.iter().enumerate().skip(first) {
            at[len] = total;
            total += usize::from(*count);
        }
        for &(sym, len) in &self.syms[..self.len] {
            let len = usize::from(len);
            if len >= first {
                self.long[at[len]] = sym;
                at[len] += 1;
            }
        }
        let mut size = root;
        self.sub_tables(root_bits, |_, _, _, bits, start| {
            if start {
                size += 1 << bits;
            }
        });
        size
    }

    /// Calls `each` for each code longer than the root, in the order of the codes, with its index in the long
    /// symbols, its code, its length, the bits of its second-level table, and whether that table starts here.
    /// A table holds the codes that share its root slot, and its bits follow from the counts of the codes left,
    /// as in zlib.
    fn sub_tables(&self, root_bits: u32, mut each: impl FnMut(usize, u32, u32, u32, bool)) {
        let longest = self.counts.iter().rposition(|&count| count != 0).unwrap_or_default();
        let mut left = self.counts;
        let mut next = self.first_codes();
        let (mut index, mut slot, mut bits) = (0, u32::MAX, 0);
        for len in root_bits as usize + 1..=longest {
            for _ in 0..self.counts[len] {
                let code = next[len];
                next[len] += 1;
                #[expect(clippy::cast_possible_truncation, reason = "a length is at most 15")]
                let len32 = len as u32;
                let prefix = code >> (len32 - root_bits);
                let start = prefix != slot;
                if start {
                    slot = prefix;
                    bits = len32 - root_bits;
                    let mut free = 1i32 << bits;
                    while ((bits + root_bits) as usize) < longest {
                        free -= i32::from(left[(bits + root_bits) as usize]);
                        if free <= 0 {
                            break;
                        }
                        bits += 1;
                        free <<= 1;
                    }
                }
                each(index, code, len32, bits, start);
                left[len] -= 1;
                index += 1;
            }
        }
    }

    /// The length of the longest code.
    pub(super) fn longest(&self) -> u32 {
        #[expect(clippy::cast_possible_truncation, reason = "a length is at most 15")]
        let longest = self.counts.iter().rposition(|&count| count != 0).unwrap_or_default() as u32;
        longest
    }

    /// The first canonical code of each length.
    fn first_codes(&self) -> [u32; 16] {
        let mut next = [0; 16];
        let mut code = 0;
        for len in 1..16 {
            code = (code + u32::from(self.counts[len - 1])) << 1;
            next[len] = code;
        }
        next
    }

    /// Writes the table of the code to the start of `table`, which holds the entries of [`Code::prepare`] with
    /// the same `root_bits`.
    pub(super) fn build(&self, table: &mut [u32], root_bits: u32) {
        let root = 1 << root_bits;
        let syms = &self.syms[..self.len];
        if let [(sym, 0)] = syms {
            table[..root].fill(entry(0, u32::from(*sym)));
            return;
        }
        let mut next = self.first_codes();
        // The root repeats with the period of its longest code: write one period, then double it.
        let longest = self.counts.iter().rposition(|&count| count != 0).unwrap_or_default();
        let period = 1 << longest.min(root_bits as usize);
        for &(sym, len) in syms {
            if u32::from(len) <= root_bits {
                let code = next[usize::from(len)];
                next[usize::from(len)] += 1;
                let value = entry(u32::from(len), u32::from(sym));
                replicate(&mut table[..period], reverse(code, u32::from(len)), 1 << len, value);
            }
        }
        let mut filled = period;
        while filled < root {
            table.copy_within(..filled, filled);
            filled *= 2;
        }
        // Each long code links its root slot to a second-level table after the root.
        let (mut end, mut start) = (root, root);
        self.sub_tables(root_bits, |index, code, len, bits, new| {
            let rev = reverse(code, len);
            if new {
                start = end;
                #[expect(clippy::cast_possible_truncation, reason = "a table has at most 1,752 entries")]
                let link = entry(root_bits + bits, start as u32);
                table[rev & (root - 1)] = link;
                end += 1 << bits;
            }
            let value = entry(len, u32::from(self.long[index]));
            replicate(
                &mut table[start..start + (1 << bits)],
                rev >> root_bits,
                1 << (len - root_bits),
                value,
            );
        });
    }
}

/// The next unit of a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    /// `HSKIP`, and a whole simple code.
    Start,
    /// The code length code lengths that the stream gave so far.
    CodeLengths,
    /// The code lengths that the stream gave so far.
    Lengths,
}

/// The reading of one code, which can stop at the end of the input of a call between any two units.
pub(super) struct CodeReader {
    unit: Unit,
    alphabet: u32,
    pub(super) code: Code,
    /// The code length code: its lengths and its table, all codes of at most 5 bits.
    cl: [u8; 18],
    cl_table: [u32; 32],
    /// The next index of [`ORDER`], or the next symbol.
    at: u32,
    space: i32,
    nonzero: u32,
    prev: u8,
    repeat: u32,
    repeat_len: u8,
}

impl CodeReader {
    pub(super) const EMPTY: Self = Self {
        unit: Unit::Start,
        alphabet: 0,
        code: Code::EMPTY,
        cl: [0; 18],
        cl_table: [0; 32],
        at: 0,
        space: 0,
        nonzero: 0,
        prev: 0,
        repeat: 0,
        repeat_len: 0,
    };

    /// Starts a code over `alphabet` symbols.
    pub(super) fn start(&mut self, alphabet: u32) {
        self.unit = Unit::Start;
        self.alphabet = alphabet;
        self.code.clear();
    }

    /// Reads units until the code is complete. [`Stop::Input`] keeps the reading at its last whole unit.
    pub(super) fn read(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        if self.unit == Unit::Start {
            self.read_start(r)?;
            if self.code.len != 0 {
                return Ok(());
            }
        }
        if self.unit == Unit::CodeLengths {
            self.read_code_lengths(r)?;
        }
        self.read_lengths(r)
    }

    fn read_start(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        r.refill();
        #[expect(clippy::cast_possible_truncation, reason = "the field has 2 bits")]
        let hskip = r.peek(2)? as u32;
        if hskip != 1 {
            r.consume(2);
            self.cl = [0; 18];
            self.at = hskip;
            self.space = 32;
            self.nonzero = 0;
            self.unit = Unit::CodeLengths;
            return Ok(());
        }
        // A simple code is one unit of at most 2 + 2 + 4 * 10 + 1 bits.
        #[expect(clippy::cast_possible_truncation, reason = "the field has 2 bits")]
        let nsym = (r.peek(4)? >> 2) as u32;
        let width = 32 - (self.alphabet - 1).leading_zeros();
        let bits = 4 + (nsym + 1) * width + u32::from(nsym == 3);
        let all = r.peek(bits)?;
        let mut syms = [0u32; 4];
        for i in 0..=nsym as usize {
            #[expect(clippy::cast_possible_truncation, reason = "the index is below 4")]
            let shift = 4 + i as u32 * width;
            #[expect(clippy::cast_possible_truncation, reason = "a symbol has at most 10 bits")]
            let sym = ((all >> shift) & mask(width)) as u32;
            if sym >= self.alphabet || syms[..i].contains(&sym) {
                return Err(Stop::Refuse(ErrorKind::CodeLengths));
            }
            syms[i] = sym;
        }
        r.consume(bits);
        let lens: &[u8] = match nsym {
            0 => &[0],
            1 => &[1, 1],
            2 => &[1, 2, 2],
            _ if (all >> (bits - 1)) & 1 == 0 => &[2, 2, 2, 2],
            _ => &[1, 2, 3, 3],
        };
        let mut pairs = [(0, 0); 4];
        for (pair, (&sym, &len)) in pairs.iter_mut().zip(syms.iter().zip(lens)) {
            *pair = (sym, len);
        }
        let pairs = &mut pairs[..lens.len()];
        pairs.sort_unstable();
        for &(sym, len) in pairs.iter() {
            self.code.push(sym, len);
        }
        self.unit = Unit::Start;
        Ok(())
    }

    fn read_code_lengths(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        while self.at < 18 {
            r.refill();
            #[expect(clippy::cast_possible_truncation, reason = "the value has 4 bits")]
            let peek = r.peek_some(4) as usize;
            let len = u32::from(CL_LENGTH[peek]);
            r.peek(len)?;
            r.consume(len);
            let value = CL_VALUE[peek];
            self.cl[ORDER[self.at as usize]] = value;
            self.at += 1;
            if value != 0 {
                self.space -= 32 >> value;
                self.nonzero += 1;
                if self.space <= 0 {
                    break;
                }
            }
        }
        if !(self.nonzero == 1 || self.space == 0) {
            return Err(Stop::Refuse(ErrorKind::CodeLengths));
        }
        build_short(&self.cl, &mut self.cl_table);
        self.at = 0;
        self.space = SPACE;
        self.prev = LENGTH_FIRST;
        self.repeat = 0;
        self.repeat_len = 0;
        self.unit = Unit::Lengths;
        Ok(())
    }

    fn read_lengths(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        // The state stays in locals while the loop runs, because a store into the symbols could change it in
        // memory. Each exit is at a unit boundary.
        let alphabet = self.alphabet;
        let (mut at, mut space, mut prev) = (self.at, self.space, self.prev);
        let (mut repeat, mut repeat_len) = (self.repeat, self.repeat_len);
        let mut pushed = self.code.len;
        let result = loop {
            if at >= alphabet || space <= 0 {
                break Ok(());
            }
            // A unit has at most 8 bits: a code of 5 and 3 extra bits.
            if r.n < 8 {
                r.refill();
            }
            let found = self.cl_table[(r.peek_some(5) & 31) as usize];
            let len = found & 0xff;
            #[expect(clippy::cast_possible_truncation, reason = "a code length symbol is below 18")]
            let sym = (found >> 16) as u8;
            if sym < 16 {
                if len > r.n {
                    break Err(Stop::Input);
                }
                r.consume(len);
                if sym != 0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "a symbol is below the largest alphabet, 704"
                    )]
                    let symbol = at as u16;
                    self.code.syms[pushed] = (symbol, sym);
                    pushed += 1;
                    self.code.counts[usize::from(sym)] += 1;
                    prev = sym;
                    space -= SPACE >> sym;
                }
                repeat = 0;
                at += 1;
                continue;
            }
            let (extra_bits, new_len) = if sym == 16 { (2, prev) } else { (3, 0) };
            let Ok(bits) = r.peek(len + extra_bits) else {
                break Err(Stop::Input);
            };
            #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 3")]
            let extra = (bits >> len) as u32;
            r.consume(len + extra_bits);
            if repeat_len != new_len {
                repeat = 0;
                repeat_len = new_len;
            }
            let old = repeat;
            if repeat > 0 {
                repeat = (repeat - 2) << extra_bits;
            }
            repeat += extra + 3;
            let delta = repeat - old;
            if at + delta > alphabet {
                break Err(Stop::Refuse(ErrorKind::CodeLengths));
            }
            if repeat_len != 0 {
                self.code.len = pushed;
                self.code.push_run(at, delta, repeat_len);
                pushed = self.code.len;
                #[expect(clippy::cast_possible_wrap, reason = "a repeat is below the largest alphabet, 704")]
                let used = (delta as i32) << (15 - repeat_len);
                space -= used;
            }
            at += delta;
        };
        (self.at, self.space, self.prev) = (at, space, prev);
        (self.repeat, self.repeat_len) = (repeat, repeat_len);
        self.code.len = pushed;
        result?;
        if space != 0 {
            return Err(Stop::Refuse(ErrorKind::CodeLengths));
        }
        self.unit = Unit::Start;
        Ok(())
    }
}

/// The table of the code length code: 32 entries, as each code has at most 5 bits.
fn build_short(lengths: &[u8; 18], table: &mut [u32; 32]) {
    let mut counts = [0u32; 6];
    for &len in lengths {
        counts[usize::from(len)] += 1;
    }
    counts[0] = 0;
    if counts.iter().sum::<u32>() == 1 {
        let sym = lengths.iter().position(|&len| len != 0).unwrap_or_default();
        #[expect(clippy::cast_possible_truncation, reason = "a code length symbol is below 18")]
        table.fill(entry(0, sym as u32));
        return;
    }
    let mut next = [0u32; 6];
    let mut code = 0;
    for len in 1..6 {
        code = (code + counts[len - 1]) << 1;
        next[len] = code;
    }
    for (sym, &len) in lengths.iter().enumerate() {
        if len != 0 {
            let code = next[usize::from(len)];
            next[usize::from(len)] += 1;
            #[expect(clippy::cast_possible_truncation, reason = "a code length symbol is below 18")]
            let value = entry(u32::from(len), sym as u32);
            replicate(table, reverse(code, u32::from(len)), 1 << len, value);
        }
    }
}
