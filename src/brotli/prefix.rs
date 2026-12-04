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

/// A symbol or a subtable offset starts at bit 16. The prefix length occupies the low four bits.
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
    let len = root & 15;
    if len <= root_bits {
        return root;
    }
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps at most 7 bits")]
    let low = (bits >> root_bits & mask(len - root_bits)) as usize;
    table[(root >> 16) as usize + low]
}

/// The entry of the code at `offset` in `tables` that `bits` starts, from `root`, the first `N` entries of that
/// code. A root of a fixed size needs no bounds check.
#[inline(always)]
pub(super) fn lookup_root<const N: usize>(root: &[u32; N], tables: &[u32], offset: u32, bits: u64) -> u32 {
    let root_bits = N.trailing_zeros();
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps the bits of the root")]
    let entry = root[(bits as usize) & (N - 1)];
    let len = entry & 15;
    if len <= root_bits {
        return entry;
    }
    #[expect(clippy::cast_possible_truncation, reason = "the mask keeps at most 7 bits")]
    let low = (bits >> root_bits & mask(len - root_bits)) as usize;
    // The link stays inside the table of the code, and the access is checked.
    tables[(offset as usize).wrapping_add((entry >> 16) as usize).wrapping_add(low)]
}

/// The bits of `code`, `len` bits long, in the order in which the stream holds them.
fn reverse(code: u32, len: u32) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        const REVERSED: [u8; 256] = {
            let mut bytes = [0u8; 256];
            let mut i = 0u8;
            loop {
                bytes[i as usize] = i.reverse_bits();
                if i == u8::MAX {
                    break bytes;
                }
                i += 1;
            }
        };
        let low = u32::from(REVERSED[(code & 255) as usize]);
        if len <= 8 {
            (low >> (8 - len)) as usize
        } else {
            let high = u32::from(REVERSED[((code >> 8) & 255) as usize]);
            (((low << 8) | high) >> (16 - len)) as usize
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (code.reverse_bits() >> (32 - len)) as usize
    }
}

/// Writes `value` at `start` and each `step` after it.
fn replicate(table: &mut [u32], start: usize, step: usize, value: u32) {
    let quarter = table.len() / 4;
    if step <= quarter {
        // Each quarter has the same indices because the table size and the stride are powers of two.
        let (low, high) = table.split_at_mut(2 * quarter);
        let (a, b) = low.split_at_mut(quarter);
        let (c, d) = high.split_at_mut(quarter);
        let mut at = start;
        while at < quarter {
            a[at] = value;
            b[at] = value;
            c[at] = value;
            d[at] = value;
            at += step;
        }
    } else {
        // The stride is half the table or the whole table. The reversed code is below the stride.
        table[start] = value;
        if step < table.len() {
            table[start + step] = value;
        }
    }
}

/// One list of symbol runs per code length. Reading adds each run at its last symbol.
/// This gives descending symbol order within each length, also for a repeated length.
pub(super) struct Code {
    /// At the last symbol of a run, its first symbol and the end of the preceding run.
    runs: [(u16, u16); ALPHABET_MAX],
    /// The last symbol of each length. A link to `u16::MAX` ends a list of runs.
    last: [u16; 16],
    counts: [u16; 16],
    /// The longest code length after the reader completes this code.
    longest: u32,
}

impl Code {
    pub(super) const EMPTY: Self = Self {
        runs: [(0, 0); ALPHABET_MAX],
        last: [u16::MAX; 16],
        counts: [0; 16],
        longest: 0,
    };

    fn clear(&mut self) {
        self.last = [u16::MAX; 16];
        self.counts = [0; 16];
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "a run stays within its alphabet of at most 704 symbols"
    )]
    fn push_run(&mut self, first: u32, count: u32, len: u8) {
        let len = usize::from(len);
        let last = (first + count - 1) as u16;
        self.runs[usize::from(last)] = (first as u16, self.last[len]);
        self.last[len] = last;
        self.counts[len] += count as u16;
    }

    fn symbol_runs(&self, len: u32) -> impl Iterator<Item = core::ops::Range<u16>> + '_ {
        let mut last = self.last[len as usize];
        core::iter::from_fn(move || {
            let &(first, previous) = self.runs.get(usize::from(last))?;
            let end = last + 1;
            last = previous;
            Some(first..end)
        })
    }

    /// Returns true when all 256 literals have eight-bit codes.
    pub(super) const fn is_byte_code(&self) -> bool {
        self.counts[8] == 256
    }

    /// Selects the root of a single command code when the arena permits either width.
    pub(super) fn command_root_bits(&self, output_bytes: u32) -> u32 {
        // A nine-bit code occupies two slots in a ten-bit root. A ten-bit code occupies one.
        // Their share of the root estimates how often a wider table saves a second lookup.
        let slots = 2 * u64::from(self.counts[9]) + u64::from(self.counts[10]);
        if u64::from(output_bytes) * slots >= ((WIDE - ROOT) * WIDE) as u64 {
            WIDE_BITS
        } else {
            ROOT_BITS
        }
    }

    const fn longest(&self) -> u32 {
        assert!(self.longest <= 15);
        self.longest
    }

    /// The longer codes occupy a suffix of canonical code space. The first visit to a root prefix,
    /// from longest length to shortest, gives the width of its second-level table.
    pub(super) fn size(&self, root_bits: u32) -> usize {
        let mut size = 1 << root_bits;
        let mut suffix = 0usize;
        let mut prefixes = 0;
        for len in (root_bits + 1..=self.longest()).rev() {
            let width = 1 << (len - root_bits);
            suffix += usize::from(self.counts[len as usize]);
            let covered = suffix.div_ceil(width);
            size += (covered - prefixes) * width;
            prefixes = covered;
            // A complete code fills both children of each remaining parent.
            suffix >>= 1;
        }
        size
    }

    /// Writes the admitted table in descending canonical order. Each second-level table starts
    /// at the first symbol of its longest length, so the builder needs no separate layout pass.
    pub(super) fn build(&self, table: &mut [u32], root_bits: u32) {
        self.build_with(table, root_bits, entry);
    }

    /// Builds the table with the representation of a leaf for this alphabet. Links use the same layout for each alphabet.
    pub(super) fn build_with(&self, table: &mut [u32], root_bits: u32, leaf: impl Fn(u32, u32) -> u32) {
        self.build_table::<false>(table, root_bits, leaf);
    }

    /// Writes complete command subtables directly when all their symbols belong to one run.
    pub(super) fn build_commands(&self, table: &mut [u32], root_bits: u32) {
        self.build_table::<true>(table, root_bits, |len, sym| {
            super::tables::COMMANDS[sym as usize].entry.0 | len
        });
    }

    fn build_table<const GROUP_RUNS: bool>(&self, table: &mut [u32], root_bits: u32, leaf: impl Fn(u32, u32) -> u32) {
        let root = 1 << root_bits;
        let longest = self.longest();
        if longest == 0 {
            table[..root].fill(leaf(0, u32::from(self.last[0])));
            return;
        }
        let mut code = 1u32 << longest;
        let (mut prefix, mut start, mut end) = (u32::MAX, root, root);
        for len in (root_bits + 1..=longest).rev() {
            let extra = len - root_bits;
            let width = 1u32 << extra;
            for run in self.symbol_runs(len) {
                let first = u32::from(run.start);
                let mut symbol = u32::from(run.end);
                while symbol > first {
                    let key = (code - 1) >> extra;
                    if key != prefix {
                        prefix = key;
                        start = end;
                        end += width as usize;
                        #[expect(clippy::cast_possible_truncation, reason = "a code table has at most 1,752 entries")]
                        let link = entry(len, start as u32);
                        table[reverse(key, root_bits)] = link;
                    }
                    let sub = &mut table[start..end];
                    if GROUP_RUNS && code.is_multiple_of(width) && symbol - first >= width {
                        // The run fills this prefix. Its entries need no replication.
                        code -= width;
                        symbol -= width;
                        if let [a, b] = sub {
                            *a = leaf(len, symbol);
                            *b = leaf(len, symbol + 1);
                        } else {
                            for offset in 0..width {
                                sub[reverse(offset, extra)] = leaf(len, symbol + offset);
                            }
                        }
                    } else {
                        code -= 1;
                        symbol -= 1;
                        replicate(sub, reverse(code, extra), width as usize, leaf(len, symbol));
                    }
                }
            }
            code >>= 1;
        }
        let short = longest.min(root_bits);
        let period = 1 << short;
        for len in (1..=short).rev() {
            for sym in self.symbol_runs(len).flat_map(Iterator::rev) {
                code -= 1;
                replicate(
                    &mut table[..period],
                    reverse(code, len),
                    1 << len,
                    leaf(len, u32::from(sym)),
                );
            }
            code >>= 1;
        }
        let mut filled = period;
        while filled < root {
            table.copy_within(..filled, filled);
            filled *= 2;
        }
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
    /// The first bit of the prefix code. A table can span input calls.
    start_bit: u64,
    unit: Unit,
    alphabet: u32,
    pub(super) code: Code,
    /// Each bit identifies a code length symbol. The five masks hold symbols with lengths 1 through 5.
    cl_symbols: [u32; 5],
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
        start_bit: 0,
        unit: Unit::Start,
        alphabet: 0,
        code: Code::EMPTY,
        cl_symbols: [0; 5],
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

    /// Reads one code and returns its first bit. [`Stop::Input`] preserves each complete unit.
    pub(super) fn read(&mut self, r: &mut Reader<'_>) -> Result<u64, Stop> {
        if self.unit == Unit::Start {
            self.start_bit = r.position();
            self.read_start(r)?;
            if self.unit == Unit::Start {
                return Ok(self.start_bit);
            }
        }
        if self.unit == Unit::CodeLengths {
            self.read_code_lengths(r)?;
        }
        self.read_lengths(r)?;
        Ok(self.start_bit)
    }

    fn read_start(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        r.refill();
        #[expect(clippy::cast_possible_truncation, reason = "the field has 2 bits")]
        let hskip = r.peek(2)? as u32;
        if hskip != 1 {
            r.consume(2);
            self.cl_symbols = [0; 5];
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
                return Err(Stop::At(ErrorKind::CodeLengths, self.start_bit));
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
            self.code.push_run(sym, 1, len);
        }
        self.code.longest = u32::from(lens[nsym as usize]);
        self.unit = Unit::Start;
        Ok(())
    }

    fn read_code_lengths(&mut self, r: &mut Reader<'_>) -> Result<(), Stop> {
        let mut len = 0;
        while self.at < 18 {
            if r.n < 4 {
                r.refill();
            }
            #[expect(clippy::cast_possible_truncation, reason = "the value has 4 bits")]
            let peek = r.peek_some(4) as usize;
            len = u32::from(CL_LENGTH[peek]);
            r.peek(len)?;
            r.consume(len);
            let value = CL_VALUE[peek];
            let symbol = ORDER[self.at as usize];
            self.at += 1;
            if value != 0 {
                self.cl_symbols[usize::from(value - 1)] |= 1 << symbol;
                self.space -= 32 >> value;
                self.nonzero += 1;
                if self.space <= 0 {
                    break;
                }
            }
        }
        if !(self.nonzero == 1 || self.space == 0) {
            return Err(Stop::At(
                ErrorKind::CodeLengths,
                r.position().wrapping_sub(u64::from(len)),
            ));
        }
        build_short(&self.cl_symbols, self.nonzero, &mut self.cl_table);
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
        let mut unit_bits = 0;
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
                unit_bits = len;
                r.consume(len);
                if sym != 0 {
                    self.code.push_run(at, 1, sym);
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
                break Err(Stop::At(ErrorKind::CodeLengths, r.position()));
            }
            unit_bits = len + extra_bits;
            r.consume(unit_bits);
            if repeat_len != 0 {
                self.code.push_run(at, delta, repeat_len);
                #[expect(clippy::cast_possible_wrap, reason = "a repeat is below the largest alphabet, 704")]
                let used = (delta as i32) << (15 - repeat_len);
                space -= used;
            }
            at += delta;
        };
        (self.at, self.space, self.prev) = (at, space, prev);
        (self.repeat, self.repeat_len) = (repeat, repeat_len);
        result?;
        if space != 0 {
            return Err(Stop::At(
                ErrorKind::CodeLengths,
                r.position().wrapping_sub(u64::from(unit_bits)),
            ));
        }
        self.code.longest = (1..=15)
            .rfind(|&len| self.code.counts[len as usize] != 0)
            .unwrap_or_default();
        self.unit = Unit::Start;
        Ok(())
    }
}

/// The table of the code length code: 32 entries, as each code has at most 5 bits.
fn build_short(symbols: &[u32; 5], nonzero: u32, table: &mut [u32; 32]) {
    if nonzero == 1 {
        let mask = symbols.iter().fold(0, |all, mask| all | mask);
        table.fill(entry(0, mask.trailing_zeros()));
        return;
    }
    let mut code = 0;
    for (len, &mask) in (1..=5).zip(symbols) {
        code <<= 1;
        let mut remaining = mask;
        while remaining != 0 {
            let sym = remaining.trailing_zeros();
            remaining &= remaining - 1;
            replicate(table, reverse(code, len), 1 << len, entry(len, sym));
            code += 1;
        }
    }
}
