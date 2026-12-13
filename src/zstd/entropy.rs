use super::{ErrorKind, Work, byte, padded, take};

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[path = "entropy/aarch64.rs"]
mod kernel;
#[cfg(target_arch = "x86_64")]
#[path = "entropy/x86_64.rs"]
mod kernel;

type Result<T> = core::result::Result<T, ErrorKind>;

/// One state of a decoding table in eight bytes: the extra bits of its code in byte 0, the bits of its next state in
/// byte 1, the next state in bytes 2 and 3, and the base value of its code in bytes 4 to 7, each little-endian.
/// A build writes a cell with one store, and a reader loads only the fields that it uses, so a decode right after
/// the build forwards each load from that store. The AArch64 kernel loads a cell as one word: a shift by the whole
/// word shifts by the extra bits.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C, align(8))]
pub(super) struct Cell([u8; 8]);

impl Cell {
    /// The byte offsets of the fields, for the x86-64 sequence kernel.
    #[cfg(target_arch = "x86_64")]
    pub(super) const EXTRA: usize = 0;
    #[cfg(target_arch = "x86_64")]
    pub(super) const BITS: usize = 1;
    #[cfg(target_arch = "x86_64")]
    pub(super) const NEXT: usize = 2;
    #[cfg(target_arch = "x86_64")]
    pub(super) const BASE: usize = 4;

    const fn new(base: u32, extra: u8, next: u16, bits: u8) -> Self {
        let [n0, n1] = next.to_le_bytes();
        let [b0, b1, b2, b3] = base.to_le_bytes();
        Self([extra, bits, n0, n1, b0, b1, b2, b3])
    }

    #[inline(always)]
    pub(super) const fn extra(&self) -> u8 {
        self.0[0]
    }

    #[inline(always)]
    const fn bits(&self) -> u8 {
        self.0[1]
    }

    #[inline(always)]
    const fn next(&self) -> u16 {
        u16::from_le_bytes([self.0[2], self.0[3]])
    }

    #[inline(always)]
    pub(super) const fn base(&self) -> u32 {
        u32::from_le_bytes([self.0[4], self.0[5], self.0[6], self.0[7]])
    }

    /// The next state from a sequence stream.
    #[inline(always)]
    pub(super) fn state(&self, stream: &mut Reverse<'_>) -> usize {
        usize::from(self.next()) + stream.read(self.bits()) as usize
    }
}

/// The codes of one sequence field, each as a cell without a state: the base value and the extra bits. A table
/// build adds the state to the cell of each code, so it reads no code list.
pub(super) struct Codes {
    cells: [u64; 64],
    count: usize,
    /// One bit for each code with 2 to 4 extra bits: offset distances 1 to 28 in an offset table.
    short: u64,
}

impl Codes {
    /// The base value and the extra bits of each code, at most 64 codes.
    pub(super) const fn new(codes: &[(u32, u8)]) -> Self {
        let mut cells = [0; 64];
        let mut short = 0;
        let mut symbol = 0;
        while symbol < codes.len() {
            let (base, extra) = codes[symbol];
            cells[symbol] = u64::from_le_bytes(Cell::new(base, extra, 0, 0).0);
            if extra >= 2 && extra <= 4 {
                short |= 1 << symbol;
            }
            symbol += 1;
        }
        Self {
            cells,
            count: codes.len(),
            short,
        }
    }
}

/// A reverse bit stream in one 64-bit word. One reload serves every field of a sequence.
/// Reads past the first bit return unspecified values. Check [`Self::overflow`] before using them.
#[derive(Debug)]
pub(super) struct Reverse<'a> {
    pub(super) src: &'a [u8],
    pub(super) at: usize,
    pub(super) word: u64,
    pub(super) used: u32,
}

impl<'a> Reverse<'a> {
    pub(super) fn new(src: &'a [u8]) -> Result<Self> {
        let &last = src.last().ok_or(ErrorKind::Data)?;
        let mark = last.checked_ilog2().ok_or(ErrorKind::Data)?;
        let (at, word) = match src.len().checked_sub(8) {
            Some(at) => (at, u64::from_le_bytes(padded(&src[at..]))),
            None => (0, u64::from_le_bytes(padded(src))),
        };
        // A short stream counts its missing high bytes as read.
        let missing = 8 - u32::try_from(src.len().min(8)).expect("at most eight");
        Ok(Self {
            src,
            at,
            word,
            used: 8 - mark + missing * 8,
        })
    }

    /// Continue a stream whose word was loaded at `at` and has `used` bits read.
    fn resume(src: &'a [u8], at: usize, used: u32) -> Self {
        let reader = Self { src, at, word: 0, used };
        Self {
            word: reader.load(),
            ..reader
        }
    }

    /// The position for a kernel: the offset of a word from the stream start, below the start for a negative offset,
    /// and the bits read from that word, at most 7.
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    pub(super) fn spot(&self) -> (isize, u32) {
        (
            self.at.cast_signed() - (self.used >> 3).cast_signed() as isize,
            self.used & 7,
        )
    }

    /// Take the position of a kernel. A word below the stream start counts its missing bytes as read.
    /// Gives false for a position past the first bit of the stream.
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    pub(super) fn place(&mut self, at: isize, used: u32) -> bool {
        let below = u32::try_from(at.min(0).unsigned_abs()).unwrap_or(u32::MAX);
        self.at = usize::try_from(at).unwrap_or(0);
        self.used = below.saturating_mul(8).saturating_add(used);
        if self.at == 0 && self.used > 64 {
            return false;
        }
        self.word = match self.src.first_chunk::<8>() {
            Some(_) => self.load(),
            None => u64::from_le_bytes(padded(self.src)),
        };
        true
    }

    /// Read `n <= 31` bits.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a field of at most 31 bits fits a u32")]
    pub(super) fn read(&mut self, n: u8) -> u32 {
        // For n <= 63, !n & 63 is 63 - n. Splitting the shift also reads zero bits.
        let value = (self.word.wrapping_shl(self.used) >> 1) >> (!u32::from(n) & 63);
        // A sequence reads at most 57 bits between overflow checks.
        self.used = self.used.wrapping_add(u32::from(n));
        value as u32
    }

    /// Move back by the whole bytes read. Between reloads a sequence reads at most 57 bits, so with eight bytes
    /// below the word, `used <= 64` and the step back stays inside the stream.
    #[inline(always)]
    pub(super) fn reload(&mut self) {
        if self.at >= 8 {
            self.at = self.at.wrapping_sub((self.used >> 3) as usize);
            self.used &= 7;
            self.word = self.load();
        } else {
            self.reload_near();
        }
    }

    /// Near the first byte, move back at most to it. There the word stays and `used` keeps counting.
    /// A call here would keep the reader in memory for each caller of `reload`.
    #[inline(always)]
    fn reload_near(&mut self) {
        let back = ((self.used >> 3) as usize).min(self.at);
        if back != 0 {
            self.at -= back;
            self.used -= u32::try_from(back).expect("at most eight bytes") * 8;
            self.word = self.load();
        }
    }

    /// The eight bytes at `at`. A stream of more than eight bytes moves `at` down from `len - 8`. A shorter one
    /// keeps `at` at zero, and `reload` loads only after it moves `at`.
    #[inline(always)]
    #[expect(unsafe_code, reason = "`at + 8 <= src.len()` holds whenever `reload` loads")]
    fn load(&self) -> u64 {
        assert!(self.at + 8 <= self.src.len());
        // SAFETY: `new` sets `at = src.len() - 8` for a stream of eight bytes or more, and zero otherwise. `reload`
        // only lowers `at`, and loads only after it moved `at` down from a position of at least one.
        u64::from_le(unsafe { self.src.as_ptr().add(self.at).cast::<u64>().read_unaligned() })
    }

    /// The bits not yet read. Before an overflow, `used <= 64`.
    fn left(&self) -> u32 {
        u32::try_from(self.at)
            .unwrap_or(u32::MAX)
            .saturating_mul(8)
            .saturating_add(64)
            .saturating_sub(self.used)
    }

    /// The fields read since the stream start exceed its bits.
    #[inline(always)]
    pub(super) fn overflow(&self) -> bool {
        self.used > 64
    }

    /// Every bit of the stream is read.
    pub(super) fn finished(&mut self) -> bool {
        self.reload();
        self.at == 0 && self.used == 64
    }
}

// Match lengths have the largest sequence alphabet. Huffman weights use at most twelve symbols.
const SYMBOLS: usize = 53;

#[expect(
    clippy::cast_possible_truncation,
    reason = "The base-two logarithm of a nonzero usize fits in six bits."
)]
const fn log2(n: usize) -> u8 {
    n.ilog2() as u8
}

#[derive(Debug)]
pub(super) struct Fse<const N: usize> {
    pub(super) log: u8,
    /// The cells whose codes have 2 to 4 extra bits: offset distances 1 to 28 in an offset table.
    short: usize,
    /// The cells hold the standard table from an earlier block or frame, so a block that selects it copies nothing.
    standard: bool,
    pub(super) cells: [Cell; N],
}

impl<const N: usize> Fse<N> {
    pub(super) const EMPTY: Self = Self {
        log: u8::MAX,
        short: 0,
        standard: false,
        cells: [Cell([0; 8]); N],
    };

    /// Read normalized counts and build the table from them.
    pub(super) fn load(&mut self, input: &mut &[u8], codes: &Codes, work: &mut Work) -> Result<()> {
        let mut counts = [0; SYMBOLS];
        let (log, counts) = read_counts(input, codes.count - 1, N, &mut counts, work)?;
        self.standard = false;
        self.fill(log, &state_symbols::<N>(log, counts), counts, codes);
        Ok(())
    }

    /// The cell of a state. Each state is below the table size, so the mask keeps it and removes the bounds check.
    #[inline(always)]
    pub(super) fn cell(&self, state: usize) -> &Cell {
        const { assert!(N.is_power_of_two()) }
        &self.cells[state & (N - 1)]
    }

    /// The offset cells with codes 2 to 4, distances 1 to 28, out of 256.
    pub(super) fn short_share(&self) -> usize {
        self.short << (8 - self.log)
    }

    /// The standard distributions fill each table at compile time.
    pub(super) const fn predefined(counts: &[i16], codes: &Codes) -> Self {
        let mut table = Self::EMPTY;
        let log = log2(N);
        table.fill(log, &spread_low::<N>(log, counts), counts, codes);
        table
    }

    /// Give each state its code and its next state, from the symbol of each state. The loop has no check: a mask
    /// keeps each index, and the states of a symbol count up from its count, below twice the table size.
    const fn fill(&mut self, log: u8, symbols: &[u8; N], counts: &[i16], codes: &Codes) {
        const { assert!(N.is_power_of_two()) }
        // The count of the states of each symbol so far.
        let mut next = [0u16; 64];
        let mut short = 0;
        let mut symbol = 0;
        while symbol < counts.len() && symbol < next.len() {
            next[symbol] = counts[symbol].unsigned_abs();
            if codes.short >> symbol & 1 != 0 {
                short += next[symbol] as usize;
            }
            symbol += 1;
        }
        self.short = short;
        let size = 1u16.wrapping_shl(log as u32);
        let mut i = 0;
        while i < size as usize {
            let symbol = (symbols[i & (N - 1)] & 63) as usize;
            let n = next[symbol];
            // The state bits are the table logarithm less the logarithm of the state count.
            let bits = (log as u32).wrapping_add((n | 1).leading_zeros()).wrapping_sub(15) & 15;
            let state = n.wrapping_shl(bits).wrapping_sub(size);
            let cell = codes.cells[symbol] | (bits as u64) << 8 | (state as u64) << 16;
            self.cells[i & (N - 1)] = Cell(cell.to_le_bytes());
            next[symbol] = n.wrapping_add(1);
            i += 1;
        }
        self.log = log;
    }

    pub(super) fn select<const D: usize>(
        &mut self,
        mode: u8,
        input: &mut &[u8],
        defaults: &Fse<D>,
        codes: &Codes,
        work: &mut Work,
    ) -> Result<()> {
        match mode {
            0 => {
                work.charge(D)?;
                if !self.standard {
                    self.cells[..D].copy_from_slice(&defaults.cells);
                    self.standard = true;
                }
                self.log = defaults.log;
                self.short = defaults.short;
            }
            1 => {
                let code = usize::from(byte(input)?);
                if code >= codes.count {
                    return Err(ErrorKind::Data);
                }
                self.log = 0;
                self.short = usize::from(codes.short >> code & 1 != 0);
                self.standard = false;
                self.cells[0] = Cell(codes.cells[code].to_le_bytes());
            }
            2 => self.load(input, codes, work)?,
            _ if self.log == u8::MAX => return Err(ErrorKind::Data),
            _ => {}
        }
        Ok(())
    }
}

/// Read normalized counts in forward bit order, for a table of at most `cells` states. The alphabet bounds zero runs.
/// Returns the table logarithm and the count of each symbol read.
fn read_counts<'c>(
    input: &mut &[u8],
    max: usize,
    cells: usize,
    counts: &'c mut [i16; SYMBOLS],
    work: &mut Work,
) -> Result<(u8, &'c [i16])> {
    let data = *input;
    let log = (data.first().ok_or(ErrorKind::Data)? & 15) + 5;
    let size = 1usize << log;
    if size > cells {
        return Err(ErrorKind::Data);
    }
    let mut pos = 4usize;
    let mut read = |bits: u32| -> Result<usize> {
        let end = pos + bits as usize;
        let rest = &data[pos / 8..];
        let word = if let Some(word) = rest.first_chunk::<4>() {
            *word
        } else {
            let field = rest.get(..end.div_ceil(8) - pos / 8).ok_or(ErrorKind::Data)?;
            padded(field)
        };
        let v = (u32::from_le_bytes(word) >> (pos & 7)) as usize & ((1 << bits) - 1);
        pos = end;
        Ok(v)
    };
    let mut symbol = 0;
    let mut remaining = size;
    let mut used = 0;
    while remaining != 0 {
        if symbol > max {
            return Err(ErrorKind::Data);
        }
        let width = (remaining + 1).ilog2();
        let split = (2 << width) - 2 - remaining;
        let low = read(width)?;
        let value = if low >= split && read(1)? != 0 {
            low + (1 << width) - split
        } else {
            low
        };
        let count = i16::try_from(value).map_err(|_| ErrorKind::Data)? - 1;
        counts[symbol] = count;
        symbol += 1;
        remaining = remaining
            .checked_sub(usize::from(count.unsigned_abs()))
            .ok_or(ErrorKind::Data)?;
        if count != 0 {
            used += 1;
        } else {
            loop {
                let skip = read(2)?;
                symbol += skip;
                if symbol > max || skip != 3 {
                    break;
                }
            }
        }
    }
    if used < 2 {
        return Err(ErrorKind::Data);
    }
    *input = &data[pos.div_ceil(8)..];
    work.charge(size)?;
    Ok((log, &counts[..symbol]))
}

const HUFF_BITS: u8 = 11;

/// The symbol of each state, with the step of RFC 8878, section 4.1.1.
fn state_symbols<const N: usize>(log: u8, counts: &[i16]) -> [u8; N] {
    if counts.iter().all(|&count| count >= 0) {
        spread_states(log, counts)
    } else {
        spread_low(log, counts)
    }
}

/// The symbol of each state for any counts: low-probability symbols take the last states.
const fn spread_low<const N: usize>(log: u8, counts: &[i16]) -> [u8; N] {
    let size = 1usize << log;
    let mut symbols = [0u8; N];
    let mut high = size;
    let mut symbol = 0u8;
    while (symbol as usize) < counts.len() {
        let count = counts[symbol as usize];
        if count < 0 {
            high -= 1;
            symbols[high] = symbol;
        }
        symbol += 1;
    }
    let step = size / 2 + size / 8 + 3;
    let mut pos = 0;
    symbol = 0;
    while (symbol as usize) < counts.len() {
        let mut count = counts[symbol as usize];
        while count > 0 {
            symbols[pos] = symbol;
            loop {
                pos = (pos + step) & (size - 1);
                if pos < high {
                    break;
                }
            }
            count -= 1;
        }
        symbol += 1;
    }
    symbols
}

/// The symbol of each state for counts without a low-probability symbol, as libzstd spreads them: first each
/// symbol in order, eight bytes per store, then each position in turn with the step, without a branch per symbol.
fn spread_states<const N: usize>(log: u8, counts: &[i16]) -> [u8; N] {
    let size = 1usize << log;
    // Room for the last eight-byte store of the ordered pass.
    let mut ordered = [0u8; 520];
    let mut pos = 0;
    for (symbol, &count) in (0u8..).zip(counts) {
        let count = count.unsigned_abs() as usize;
        let mut at = 0;
        loop {
            ordered[pos + at..pos + at + 8].fill(symbol);
            at += 8;
            if at >= count {
                break;
            }
        }
        pos += count;
    }
    // Two positions for each step of the position chain, as libzstd spreads them. A table has an even size.
    let step = size / 2 + size / 8 + 3;
    let mut symbols = [0u8; N];
    let mut position = 0;
    for &[first, second] in ordered[..size].as_chunks::<2>().0 {
        symbols[position & (N - 1)] = first;
        symbols[(position + step) & (size - 1) & (N - 1)] = second;
        position = (position + 2 * step) & (size - 1);
    }
    symbols
}

/// A two-symbol cell: the bits of both codes in byte 0, the symbols in bytes 1 and 2, and bit 31 set for two symbols.
/// A shift by the cell shifts by its bits, and a shift of the cell by 31 gives the symbols after the first.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the codes of a cell take at most 11 bits"
)]
const fn pair(first: u8, second: Option<u8>, bits: usize) -> u32 {
    let (two, second) = match second {
        Some(second) => (0x80, second),
        None => (0, 0),
    };
    u32::from_le_bytes([bits as u8, first, second, two])
}

/// The symbols of a two-symbol cell, and their count: 1 or 2 for any cell.
const fn symbols(cell: u32) -> ([u8; 2], usize) {
    let [_, first, second, _] = cell.to_le_bytes();
    ([first, second], 1 + (cell >> 31) as usize)
}

/// Give each symbol the `2^(11 - bits)` cells of its code, alone or as the second symbol after `first`. Most runs
/// have 1 to 8 cells, and each of these lengths has its own loop of fixed-width stores.
fn fill_pairs(cells: &mut [u32], symbols: &[u8], bits: usize, first: Option<u8>) {
    let cell = |symbol: u8| match first {
        Some(first) => pair(first, Some(symbol), bits),
        None => pair(symbol, None, bits),
    };
    match usize::from(HUFF_BITS) - bits {
        0 => runs::<1>(cells, symbols, cell),
        1 => runs::<2>(cells, symbols, cell),
        2 => runs::<4>(cells, symbols, cell),
        3 => runs::<8>(cells, symbols, cell),
        log => {
            for (cells, &symbol) in cells.chunks_exact_mut(1 << log).zip(symbols) {
                cells.fill(cell(symbol));
            }
        }
    }
}

/// Give each symbol `R` cells.
#[inline(always)]
fn runs<const R: usize>(cells: &mut [u32], symbols: &[u8], cell: impl Fn(u8) -> u32) {
    for (cells, &symbol) in cells.as_chunks_mut::<R>().0.iter_mut().zip(symbols) {
        *cells = [cell(symbol); R];
    }
}

/// Give each symbol `R` cells of its code.
#[inline(always)]
fn spread<const R: usize>(cells: &mut [u16], symbols: &[u8], bits: u8) {
    for (cells, &symbol) in cells.as_chunks_mut::<R>().0.iter_mut().zip(symbols) {
        *cells = [u16::from_be_bytes([symbol, bits]); R];
    }
}

/// The states of a Huffman weight table, each in 16 bits: 63 less the bits of its next state in bits 0 to 5, its
/// weight in bits 6 to 9, and its next state in bits 10 to 15. A shift by the whole cell shifts by its low six bits,
/// so a step of the weight decode waits on one load, one shift, and one addition.
fn weight_states(log: u8, counts: &[i16]) -> [u16; 64] {
    let symbols = state_symbols::<64>(log, counts);
    // The count of the states of each weight so far.
    let mut next = [0u16; 16];
    for (next, &count) in next.iter_mut().zip(counts) {
        *next = count.unsigned_abs();
    }
    let size = 1u16.wrapping_shl(u32::from(log));
    let mut cells = [0; 64];
    for (cell, &weight) in cells[..usize::from(size).min(64)].iter_mut().zip(&symbols) {
        let weight = weight & 15;
        let n = next[usize::from(weight)];
        // The state bits are the table logarithm less the logarithm of the state count, as in `Fse::fill`.
        let bits = u32::from(log).wrapping_add((n | 1).leading_zeros()).wrapping_sub(15) & 15;
        let state = n.wrapping_shl(bits).wrapping_sub(size) & 63;
        *cell = (63 - bits as u16) | u16::from(weight) << 6 | state << 10;
        next[usize::from(weight)] = n.wrapping_add(1);
    }
    cells
}

/// Decode the Huffman weights of a tree description with two interleaved FSE states (RFC 8878, section 4.2.1.2).
/// Returns the count of weights. The last weight is implied.
fn fse_weights(log: u8, cells: &[u16; 64], stream: &[u8], weights: &mut [u8; 256]) -> Result<usize> {
    let mut bits = Reverse::new(stream)?;
    let mut this = bits.read(log) as usize;
    let mut other = bits.read(log) as usize;
    bits.reload();
    if bits.overflow() {
        return Err(ErrorKind::Data);
    }
    // The states take turns, and a step reads at most 6 bits. While the stream holds the bits of a batch of steps, the
    // batch cannot run out, and after a reload the word holds them. The word stays shifted by the bits read, so each
    // step waits one shift on it.
    let weight = |cell: u16| (cell >> 6).to_le_bytes()[0] & 15;
    let mut count = 0;
    let mut left = bits.left();
    macro_rules! batch {
        ($steps:literal) => {
            while left >= 6 * $steps && count + $steps <= 254 {
                let mut unread = bits.word.wrapping_shl(bits.used);
                let mut used = bits.used;
                // The weight of a state, which then moves to its next state. A macro keeps the word in a register.
                macro_rules! step {
                    ($state:ident) => {{
                        let cell = cells[$state & 63];
                        // A shift uses the low six bits of its count: 63 less the bits of the next state. Splitting
                        // the shift also reads zero bits.
                        let value = (unread >> 1).wrapping_shr(u32::from(cell));
                        $state = usize::from(cell >> 10) + usize::try_from(value).unwrap_or(0);
                        let n = !u32::from(cell) & 63;
                        unread = unread.wrapping_shl(n);
                        used = used.wrapping_add(n);
                        weight(cell)
                    }};
                }
                for pair in weights[count..count + $steps].as_chunks_mut::<2>().0 {
                    pair[0] = step!(this);
                    pair[1] = step!(other);
                }
                left -= used - bits.used;
                bits.used = used;
                bits.reload();
                count += $steps;
            }
        };
    }
    batch!(8);
    batch!(2);
    // When the bits of the next state run out, the other state gives the last weight.
    while count < 254 {
        let cell = cells[this & 63];
        weights[count] = weight(cell);
        let n = (!cell).to_le_bytes()[0] & 63;
        if u32::from(n) > left {
            weights[count + 1] = weight(cells[other & 63]);
            return Ok(count + 2);
        }
        left -= u32::from(n);
        (this, other) = (other, usize::from(cell >> 10) + bits.read(n) as usize);
        bits.reload();
        count += 1;
    }
    Err(ErrorKind::Data)
}

/// The symbol sort of a Huffman tree has a form for x86-64 and a form for the other targets. A symbol of the sort
/// loads the position that the symbol of the same weight before it in its lane stored. On Xeon that wait made two
/// lanes take 5.5 cycles for a symbol, and four lanes took 2.3% off the 512 B frames. On Graviton4 two lanes took 2.7
/// cycles for a symbol, and each change of the tree build cost 1.7% or more, also with the same sort.
#[cfg(not(target_arch = "x86_64"))]
/// One symbol of weight `w` in two words of counts: a byte for each weight, with weights 0 to 7 in the first word.
const LANES: [[u64; 2]; 16] = {
    let mut lanes = [[0; 2]; 16];
    let mut w = 0;
    while w < 16 {
        lanes[w][w / 8] = 1 << (8 * (w % 8));
        w += 1;
    }
    lanes
};

#[cfg(target_arch = "x86_64")]
/// One symbol of weight `w` in 16 counts of one byte each. A sum of rows is one vector addition.
const LANES: [[u8; 16]; 16] = {
    let mut lanes = [[0; 16]; 16];
    let mut w = 0;
    while w < 16 {
        lanes[w][w] = 1;
        w += 1;
    }
    lanes
};

#[derive(Debug)]
pub(super) struct Huffman {
    log: u8,
    /// The table decodes up to two symbols for each lookup, from `pairs` (libzstd's X2).
    double: bool,
    /// The symbol in the high byte and the code length in the low byte, so that runs of cells take wide stores.
    entries: [u16; 1 << HUFF_BITS],
    /// The cells of `pair`.
    pairs: [u32; 1 << HUFF_BITS],
    /// The code length of each symbol: the last literal of a stream reads only its own bits from a pair.
    lengths: [u8; 256],
}

/// libzstd's `algoTime`: the table build time and the decode time per 256 bytes of the one-symbol and two-symbol
/// tables, by the compressed share of the literals in sixteenths.
const ALGO_TIME: [[(usize, usize); 2]; 16] = [
    [(0, 0), (1, 1)],
    [(0, 0), (1, 1)],
    [(150, 216), (381, 119)],
    [(170, 205), (514, 112)],
    [(177, 199), (539, 110)],
    [(197, 194), (644, 107)],
    [(221, 192), (735, 107)],
    [(256, 189), (881, 106)],
    [(359, 188), (1167, 109)],
    [(582, 187), (1570, 114)],
    [(688, 187), (1712, 122)],
    [(825, 186), (1965, 136)],
    [(976, 185), (2131, 150)],
    [(1180, 186), (2070, 175)],
    [(1377, 185), (1731, 202)],
    [(1412, 185), (1695, 202)],
];

/// libzstd's `HUF_selectDecoder`: the two-symbol table pays for its build when the literals compress well enough.
pub(super) fn choose_pairs(regenerated: usize, compressed: usize) -> bool {
    let share = if compressed >= regenerated {
        15
    } else {
        compressed * 16 / regenerated
    };
    let blocks = regenerated >> 8;
    let time = |(build, decode): (usize, usize)| build + decode * blocks;
    let single = time(ALGO_TIME[share][0]);
    let double = time(ALGO_TIME[share][1]);
    // A small advantage to the smaller table.
    double + (double >> 5) < single
}

/// The eight stream bytes at `at`, the word of a four-stream loop.
#[inline(always)]
fn load(stream: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(padded(&stream[at..at + 8]))
}

/// Four Huffman streams in the section that holds them, one after another: the start of each stream, and the end of
/// the last. The word of a stream can start below its stream, in the bytes of the section before it, so the
/// four-stream loops run to the first bit of each stream. A round moves a word back at most 7 bytes, so the rounds of
/// a pass keep 7 bytes each between a word and the start of the section, not the start of its stream: a stream that
/// stays above its first bit then limits a pass only by its output.
pub(super) struct Streams<'a> {
    pub(super) section: &'a [u8],
    pub(super) bounds: [usize; 5],
}

impl<'a> Streams<'a> {
    fn stream(&self, k: usize) -> &'a [u8] {
        &self.section[self.bounds[k]..self.bounds[k + 1]]
    }

    /// The reader of each stream from the position of its word in the section and the bits read from that word.
    /// A word below its stream counts its missing bytes as read. A position past the first bit of a stream is an
    /// error, as it is when a reader finishes.
    fn readers(&self, ip: [usize; 4], used: [u32; 4]) -> Result<[Reverse<'a>; 4]> {
        let mut readers = [const { None }; 4];
        for k in 0..4 {
            readers[k] = Some(reader(self.stream(k), self.bounds[k], ip[k], used[k])?);
        }
        Ok(readers.map(|reader| reader.expect("each stream has a reader")))
    }
}

/// The reader of a stream that starts at `start` in its section, from the position of its word in the section and
/// the bits read from that word.
fn reader(stream: &[u8], start: usize, ip: usize, used: u32) -> Result<Reverse<'_>> {
    let below = u32::try_from(start.saturating_sub(ip)).unwrap_or(u32::MAX);
    let used = below.saturating_mul(8).saturating_add(used);
    if used > 64 {
        return Err(ErrorKind::Data);
    }
    Ok(Reverse::resume(stream, ip.saturating_sub(start), used))
}

/// The four streams of a kernel run: the bytes that hold each stream, the position of each word in them, and each
/// word with the counting bit.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
struct Lanes<'a, 'b> {
    sections: [&'a [u8]; 4],
    ip: &'b mut [usize; 4],
    bits: &'b mut [u64; 4],
}

#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
impl Lanes<'_, '_> {
    /// Checks that each section holds its word, with 7 bytes for each round below it, and gives the address of each
    /// word.
    fn words(&self, rounds: usize) -> [*const u8; 4] {
        core::array::from_fn(|k| {
            let (section, ip) = (self.sections[k], self.ip[k]);
            assert!(ip >= 7 * rounds && ip + 8 <= section.len());
            section.as_ptr().wrapping_add(ip)
        })
    }

    /// Writes back the position and the value of each word.
    fn set(&mut self, words: [*const u8; 4], bits: [u64; 4]) {
        for ((ip, word), section) in self.ip.iter_mut().zip(words).zip(self.sections) {
            *ip = word.addr() - section.as_ptr().addr();
        }
        *self.bits = bits;
    }
}

/// The rounds that a parked stream runs in one pass of the two-symbol loop, and the zero bytes that it reads: 7 for
/// each round below a word.
const PARK: usize = 64;
static PARKED: [u8; 7 * PARK + 8] = [0; 7 * PARK + 8];

impl Huffman {
    pub(super) const EMPTY: Self = Self {
        log: 0,
        double: false,
        entries: [0; 1 << HUFF_BITS],
        pairs: [0; 1 << HUFF_BITS],
        lengths: [0; 256],
    };

    pub(super) fn reset(&mut self) {
        self.log = 0;
    }

    /// Read a tree description and build the one-symbol table, or the two-symbol table when `double`.
    pub(super) fn load(&mut self, input: &mut &[u8], work: &mut Work, double: bool) -> Result<()> {
        let header = byte(input)?;
        let mut weights = [0; 256];
        let count = if header >= 128 {
            let count = usize::from(header) - 127;
            for (i, &b) in take(input, count.div_ceil(2))?.iter().enumerate() {
                weights[2 * i] = b >> 4;
                weights[2 * i + 1] = b & 15;
            }
            count
        } else {
            let mut desc = take(input, usize::from(header))?;
            let mut counts = [0; SYMBOLS];
            let (log, counts) = read_counts(&mut desc, usize::from(HUFF_BITS), 64, &mut counts, work)?;
            fse_weights(log, &weight_states(log, counts), desc, &mut weights)?
        };
        #[cfg(not(target_arch = "x86_64"))]
        let mut counts = {
            // Symbols of each weight, one byte each in two registers so that equal weights do not wait on memory. A direct
            // weight can reach 15. At most 255 weights, so no byte carries.
            let (mut low, mut high) = (0u64, 0u64);
            for &w in &weights[..count] {
                let [one_low, one_high] = LANES[usize::from(w & 15)];
                low = low.wrapping_add(one_low);
                high = high.wrapping_add(one_high);
            }
            (u128::from(low) | u128::from(high) << 64)
                .to_le_bytes()
                .map(usize::from)
        };
        #[cfg(target_arch = "x86_64")]
        let (mut counts, quarter, parts) = {
            // The symbols of each weight in each quarter of the weights, one byte each in a vector register so that
            // equal weights do not wait on memory. The last quarter also takes the remainder. A direct weight can reach
            // 15. At most 255 weights, so no count passes a byte.
            let quarter = count / 4;
            let add = |part: &mut [u8; 16], weight: u8| {
                for (n, one) in part.iter_mut().zip(LANES[usize::from(weight & 15)]) {
                    *n = n.wrapping_add(one);
                }
            };
            let mut parts = [[0u8; 16]; 4];
            for i in 0..quarter {
                for (q, part) in parts.iter_mut().enumerate() {
                    add(part, weights[(q * quarter + i) & 255]);
                }
            }
            for &weight in &weights[4 * quarter..count] {
                add(&mut parts[3], weight);
            }
            let mut total = parts[0];
            for part in &parts[1..] {
                for (n, more) in total.iter_mut().zip(part) {
                    *n = n.wrapping_add(*more);
                }
            }
            (total.map(usize::from), quarter, parts)
        };
        // The cells that all weights take: a symbol of weight `w` takes `2^(w - 1)`.
        let total: usize = (1..=usize::from(HUFF_BITS)).map(|w| counts[w] << (w - 1)).sum();
        if total == 0 || counts[usize::from(HUFF_BITS) + 1..].iter().any(|&n| n != 0) {
            return Err(ErrorKind::Data);
        }
        let log = log2(total) + 1;
        if log > HUFF_BITS {
            return Err(ErrorKind::Data);
        }
        let missing = (1 << log) - total;
        if !missing.is_power_of_two() {
            return Err(ErrorKind::Data);
        }
        let last = log2(missing) + 1;
        weights[count] = last;
        counts[usize::from(last)] += 1;
        if counts[1] < 2 || !counts[1].is_multiple_of(2) {
            return Err(ErrorKind::Data);
        }
        work.charge(1 << if double { HUFF_BITS } else { log })?;
        let mut begins = [0usize; 16];
        let mut sorted = [0u8; 256];
        #[cfg(not(target_arch = "x86_64"))]
        {
            // Sort the symbols by weight, in symbol order within each weight. Weight zero goes last and takes no cells.
            // A position is one byte. At most 256 symbols, so its wrapping arithmetic is exact, and it indexes `sorted`
            // without a check.
            let (mut starts, mut ends) = ([0u8; 32], [0u8; 32]);
            let mut next = 0usize;
            for w in (1..16).chain([0]) {
                begins[w] = next;
                starts[w] = next.to_le_bytes()[0];
                next += counts[w];
                ends[w] = next.to_le_bytes()[0];
            }
            // Two lanes, so that equal weights in a row wait on two counters: the low symbols fill each weight from its
            // start upward, the high symbols from its end downward. They meet in the middle. The loop holds one index:
            // with a pointer for each lane, the x86-64 build kept values on the stack. A symbol loads the position that
            // the symbol of the same weight before it stored. The symbols of weight zero come in long runs, and no one
            // reads their positions, so they store to slot 16 and their loads wait on no store.
            let slot = |weight: u8| {
                let w = usize::from(weight & 15);
                (w, if w == 0 { 16 } else { w })
            };
            let symbols = count + 1;
            for low in 0..symbols / 2 {
                let high = symbols - 1 - low;
                let (load, store) = slot(weights[low & 255]);
                let at = starts[load];
                sorted[usize::from(at)] = low.to_le_bytes()[0];
                starts[store] = at.wrapping_add(1);
                let (load, store) = slot(weights[high & 255]);
                let end = ends[load].wrapping_sub(1);
                ends[store] = end;
                sorted[usize::from(end)] = high.to_le_bytes()[0];
            }
            if !symbols.is_multiple_of(2) {
                let middle = symbols / 2;
                sorted[usize::from(starts[slot(weights[middle & 255]).0])] = middle.to_le_bytes()[0];
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            // Sort the symbols by weight, in symbol order within each weight. Weight zero goes last and takes no cells.
            // A position is one byte. At most 256 symbols, so its wrapping arithmetic is exact, and it indexes `sorted`
            // without a check.
            let mut next = 0usize;
            for w in (1..16).chain([0]) {
                begins[w] = next;
                next += counts[w];
            }
            // Four lanes, one for each quarter of the symbols. A symbol loads the position that the symbol of the same
            // weight before it in its lane stored, so equal weights in a row wait on four counters and not on one. A
            // lane starts each weight after the symbols of that weight in the quarters before it. The symbols of weight
            // zero come in long runs, and no one reads their positions, so they store to slot 16 and their loads wait
            // on no store.
            let mut lanes = [[0u8; 32]; 4];
            let mut start: [u8; 16] = begins.map(|begin| begin.to_le_bytes()[0]);
            for (lane, part) in lanes.iter_mut().zip(&parts) {
                lane[..16].copy_from_slice(&start);
                for (at, &n) in start.iter_mut().zip(part) {
                    *at = at.wrapping_add(n);
                }
            }
            let mut place = |lane: &mut [u8; 32], symbol: usize| {
                let w = usize::from(weights[symbol & 255] & 15);
                let at = lane[w];
                sorted[usize::from(at)] = symbol.to_le_bytes()[0];
                lane[if w == 0 { 16 } else { w }] = at.wrapping_add(1);
            };
            for i in 0..quarter {
                for (q, lane) in lanes.iter_mut().enumerate() {
                    place(lane, q * quarter + i);
                }
            }
            for symbol in 4 * quarter..=count {
                place(&mut lanes[3], symbol);
            }
        }
        self.double = double;
        if double {
            for (length, &w) in self.lengths.iter_mut().zip(&weights[..=count]) {
                *length = if w == 0 { 0 } else { log + 1 - w };
            }
            self.pairs(log, &counts, &begins, &sorted);
            self.log = HUFF_BITS;
            return Ok(());
        }
        // Each weight fills its cells in runs of one length.
        let (mut cell, mut first) = (0, 0);
        for w in 1..=log {
            let n = counts[usize::from(w)];
            let run = 1 << (w - 1);
            let cells = &mut self.entries[cell..cell + n * run];
            let symbols = &sorted[first..first + n];
            let bits = log + 1 - w;
            match run {
                1 => spread::<1>(cells, symbols, bits),
                2 => spread::<2>(cells, symbols, bits),
                4 => spread::<4>(cells, symbols, bits),
                8 => spread::<8>(cells, symbols, bits),
                _ => {
                    for (cells, &symbol) in cells.chunks_exact_mut(run).zip(symbols) {
                        cells.fill(u16::from_be_bytes([symbol, bits]));
                    }
                }
            }
            cell += n * run;
            first += n;
        }
        self.log = log;
        Ok(())
    }

    /// libzstd's `HUF_readDTableX2`: 2^11 cells. Each code of length `n` takes `2^(11 - n)` cells, as one symbol or
    /// followed by each second symbol whose code fits in the bits left. Symbols of one weight lie in symbol order.
    fn pairs(&mut self, tree_log: u8, counts: &[usize; 16], begins: &[usize; 16], sorted: &[u8; 256]) {
        const LOG: usize = HUFF_BITS as usize;
        let tree_log = usize::from(tree_log);
        let max_weight = (1..=tree_log).rev().find(|&w| counts[w] != 0).unwrap_or(1);
        // The code length of weight `w` is `baseline - w`.
        let baseline = tree_log + 1;
        // `ranks[consumed][w]`: the first cell of weight `w` in the cells of a code of length `consumed`.
        let mut ranks = [[0usize; LOG + 1]; LOG + 1];
        let mut next = 0;
        for w in 1..=max_weight {
            ranks[0][w] = next;
            next += counts[w] << (w + LOG - tree_log - 1);
        }
        let shortest = baseline - max_weight;
        for consumed in shortest..=LOG {
            for w in 1..=max_weight {
                ranks[consumed][w] = ranks[0][w] >> consumed;
            }
        }
        let symbols = |w: usize| &sorted[begins[w]..begins[w] + counts[w]];
        for w in 1..=max_weight {
            let bits = baseline - w;
            if LOG - bits < shortest {
                fill_pairs(&mut self.pairs[ranks[0][w]..], symbols(w), bits, None);
                continue;
            }
            // The lightest second weight whose code fits after this one.
            let lightest = (bits + baseline).saturating_sub(LOG).max(1);
            let rank = &ranks[bits];
            for (cells, &first) in self.pairs[ranks[0][w]..].chunks_mut(1 << (LOG - bits)).zip(symbols(w)) {
                if lightest > 1 {
                    cells[..rank[lightest]].fill(pair(first, None, bits));
                }
                for second in lightest..=max_weight {
                    fill_pairs(
                        &mut cells[rank[second]..],
                        symbols(second),
                        baseline - second + bits,
                        Some(first),
                    );
                }
            }
        }
    }

    /// Decode one stream, which starts at `start` in the bytes of its literals section. A stream of eight bytes or
    /// more with the one-symbol table starts in the fast loop.
    pub(super) fn decode1(&self, section: &[u8], start: usize, out: &mut [u8]) -> Result<()> {
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        let stream = &section[start..];
        if self.double {
            return self.finish_pairs(Reverse::new(stream)?, out);
        }
        if stream.len() < 8 {
            return self.finish(Reverse::new(stream)?, out);
        }
        // One lane of the four-stream loop: five symbols of at most 11 bits, then eight bytes from the position
        // that the bits read give. A set bit below the loaded bytes counts them. The word can start below the
        // stream, in the bytes of the section before it, and a round moves it back at most 7 bytes.
        let mark = stream[stream.len() - 1].checked_ilog2().ok_or(ErrorKind::Data)?;
        let mut ip = section.len() - 8;
        let mut bits = (load(section, ip) | 1) << (8 - mark);
        let shift = 64 - u32::from(self.log);
        let (rounds, _) = out.as_chunks_mut::<5>();
        let mut done = 0;
        for round in rounds {
            if ip < 7 {
                break;
            }
            for symbol in round {
                let index = usize::try_from(bits >> shift).unwrap_or(0) & ((1 << HUFF_BITS) - 1);
                let cell = self.entries[index];
                // The cell holds the symbol above its code length, and a shift uses the low six bits of its count.
                bits = bits.wrapping_shl(u32::from(cell));
                *symbol = cell.to_be_bytes()[0];
            }
            let read = bits.trailing_zeros();
            ip = ip.wrapping_sub((read >> 3) as usize);
            bits = (load(section, ip) | 1) << (read & 7);
            done += 5;
        }
        self.finish(reader(stream, start, ip, bits.trailing_zeros())?, &mut out[done..])
    }

    /// Decode four streams into their outputs. When every stream has eight bytes, they start in the fast loop.
    pub(super) fn decode4(&self, streams: &Streams<'_>, mut outs: [&mut [u8]; 4]) -> Result<()> {
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        let mut readers = if (0..4).all(|k| streams.stream(k).len() >= 8) {
            if self.double {
                self.fast_pairs(streams, &mut outs)?
            } else {
                self.fast(streams, &mut outs)?
            }
        } else {
            [
                Reverse::new(streams.stream(0))?,
                Reverse::new(streams.stream(1))?,
                Reverse::new(streams.stream(2))?,
                Reverse::new(streams.stream(3))?,
            ]
        };
        if !self.double {
            self.interleave(&mut readers, &mut outs);
        }
        for (bits, out) in readers.into_iter().zip(outs) {
            if self.double {
                self.finish_pairs(bits, out)?;
            } else {
                self.finish(bits, out)?;
            }
        }
        Ok(())
    }

    /// The four streams in turn, five symbols after each reload, while each has five literals left. A short stream
    /// spends most of its symbols here, and the turns overlap the lookups of the four streams.
    fn interleave(&self, readers: &mut [Reverse<'_>; 4], outs: &mut [&mut [u8]; 4]) {
        let shift = 64 - u32::from(self.log);
        let rounds = outs.iter().map(|out| out.len() / 5).min().unwrap_or(0);
        let [a, b, c, d] = outs.each_mut().map(|out| {
            let (head, tail) = core::mem::take(out).split_at_mut(5 * rounds);
            *out = tail;
            head.as_chunks_mut::<5>().0
        });
        for (((a, b), c), d) in a.iter_mut().zip(b).zip(c).zip(d) {
            let mut chunks = [a, b, c, d];
            for bits in readers.iter_mut() {
                bits.reload();
            }
            for j in 0..5 {
                for (bits, chunk) in readers.iter_mut().zip(&mut chunks) {
                    let index = usize::try_from(bits.word.wrapping_shl(bits.used) >> shift).unwrap_or(0);
                    let [value, n] = self.entries[index & ((1 << HUFF_BITS) - 1)].to_be_bytes();
                    bits.used = bits.used.wrapping_add(u32::from(n));
                    chunk[j] = value;
                }
            }
        }
    }

    /// libzstd's four-stream loop. Each stream reloads eight bytes, then decodes five symbols of at most 11 bits.
    /// A set bit below the loaded bytes counts the bits read. The loop runs only while every stream can move back
    /// seven bytes and write five. Returns the reader of each stream after the loop.
    fn fast<'a>(&self, streams: &Streams<'a>, outs: &mut [&mut [u8]; 4]) -> Result<[Reverse<'a>; 4]> {
        let section = streams.section;
        let mut ip = [0; 4];
        let mut bits = [0; 4];
        for k in 0..4 {
            let end = streams.bounds[k + 1];
            let mark = section[end - 1].checked_ilog2().ok_or(ErrorKind::Data)?;
            ip[k] = end - 8;
            bits[k] = (load(section, ip[k]) | 1) << (8 - mark);
        }
        // A kernel counts its own rounds from the words, so a short stream enters it once.
        #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
        if kernel::available() {
            let rounds = outs.iter().map(|out| out.len() / 5).min().unwrap_or(0);
            if rounds != 0 {
                let lanes = Lanes {
                    sections: [section; 4],
                    ip: &mut ip,
                    bits: &mut bits,
                };
                let heads = outs.each_mut().map(|out| &mut out[..5 * rounds]);
                let done = kernel::singles(&self.entries, self.log, lanes, heads, rounds);
                for out in outs.iter_mut() {
                    *out = &mut core::mem::take(out)[5 * done..];
                }
            }
            return streams.readers(ip, bits.map(u64::trailing_zeros));
        }
        loop {
            let mut rounds = usize::MAX;
            for k in 0..4 {
                rounds = rounds.min(ip[k] / 7).min(outs[k].len() / 5);
            }
            if rounds == 0 {
                break;
            }
            // The round count leaves five bytes per round in each output.
            let [a, b, c, d] = &mut *outs;
            let room = "the round count leaves five bytes per round";
            let heads = [
                a.split_off_mut(..5 * rounds).expect(room),
                b.split_off_mut(..5 * rounds).expect(room),
                c.split_off_mut(..5 * rounds).expect(room),
                d.split_off_mut(..5 * rounds).expect(room),
            ];
            let shift = 64 - u32::from(self.log);
            let [a, b, c, d] = heads.map(|head| head.as_chunks_mut::<5>().0);
            for (((a, b), c), d) in a.iter_mut().zip(b).zip(c).zip(d) {
                let mut chunks = [a, b, c, d];
                // The outer loop over symbols interleaves the four independent streams.
                for j in 0..5 {
                    for (bits, chunk) in bits.iter_mut().zip(&mut chunks) {
                        // The cell holds the symbol above its code length, and a shift uses the low six bits
                        // of its count, so a shift by the whole cell shifts by the code length.
                        let index = usize::try_from(*bits >> shift).unwrap_or(0) & ((1 << HUFF_BITS) - 1);
                        let cell = self.entries[index];
                        *bits = bits.wrapping_shl(u32::from(cell));
                        chunk[j] = cell.to_be_bytes()[0];
                    }
                }
                for k in 0..4 {
                    let read = bits[k].trailing_zeros();
                    // The round count keeps seven bytes per round below each word in its section.
                    ip[k] = ip[k].wrapping_sub((read >> 3) as usize);
                    bits[k] = (load(section, ip[k]) | 1) << (read & 7);
                }
            }
        }
        streams.readers(ip, bits.map(u64::trailing_zeros))
    }

    /// The four-stream loop with the two-symbol table: each lookup writes two bytes and keeps one or two, so each
    /// round needs ten bytes of room. The streams move their outputs at different rates. A stream that has no round
    /// left parks: it reads zero bytes into a scratch output, so that the other streams keep their rounds.
    /// Returns as `fast` does, with each output starting at its next literal.
    fn fast_pairs<'a>(&self, streams: &Streams<'a>, outs: &mut [&mut [u8]; 4]) -> Result<[Reverse<'a>; 4]> {
        let mut sections = [streams.section; 4];
        let mut ip = [0; 4];
        let mut bits = [0; 4];
        for k in 0..4 {
            let end = streams.bounds[k + 1];
            let mark = streams.section[end - 1].checked_ilog2().ok_or(ErrorKind::Data)?;
            ip[k] = end - 8;
            bits[k] = (load(streams.section, ip[k]) | 1) << (8 - mark);
        }
        let mut op = [0; 4];
        // The position and the word of each stream that left the loop. Its output position stays.
        let mut parked = [None; 4];
        let mut scratch = [[0u8; 10 * PARK]; 4];
        loop {
            let mut rounds = usize::MAX;
            for k in 0..4 {
                if parked[k].is_none() {
                    let own = (ip[k] / 7).min((outs[k].len() - op[k]) / 10);
                    if own == 0 {
                        parked[k] = Some((ip[k], bits[k]));
                        sections[k] = &PARKED;
                    } else {
                        rounds = rounds.min(own);
                    }
                }
            }
            if rounds == usize::MAX {
                break;
            }
            let [a, b, c, d] = &mut *outs;
            let mut rest = [&mut a[op[0]..], &mut b[op[1]..], &mut c[op[2]..], &mut d[op[3]..]];
            for ((k, rest), scratch) in rest.iter_mut().enumerate().zip(&mut scratch) {
                if parked[k].is_some() {
                    // A parked stream starts each pass at the end of its zero bytes, with no bit read.
                    rounds = rounds.min(PARK);
                    ip[k] = PARKED.len() - 8;
                    bits[k] = 1;
                    *rest = scratch;
                }
            }
            // The position in each output of this pass. The round count leaves ten bytes per round in each.
            let mut pos = [0; 4];
            #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
            if kernel::available() {
                let lanes = Lanes {
                    sections,
                    ip: &mut ip,
                    bits: &mut bits,
                };
                kernel::pairs(&self.pairs, lanes, rest, &mut pos, rounds);
                for k in 0..4 {
                    op[k] += if parked[k].is_none() { pos[k] } else { 0 };
                }
                continue;
            }
            let shift = 64 - u32::from(HUFF_BITS);
            for _ in 0..rounds {
                let [a, b, c, d] = &mut rest;
                let room = "the round count leaves ten bytes";
                let mut chunks = [
                    a[pos[0]..].first_chunk_mut::<10>().expect(room),
                    b[pos[1]..].first_chunk_mut::<10>().expect(room),
                    c[pos[2]..].first_chunk_mut::<10>().expect(room),
                    d[pos[3]..].first_chunk_mut::<10>().expect(room),
                ];
                let mut at = [0usize; 4];
                for _ in 0..5 {
                    for ((bits, chunk), at) in bits.iter_mut().zip(&mut chunks).zip(&mut at) {
                        let index = usize::try_from(*bits >> shift).unwrap_or(0) & ((1 << HUFF_BITS) - 1);
                        let cell = self.pairs[index];
                        // The low six bits of the cell are the bits of its codes.
                        *bits = bits.wrapping_shl(cell);
                        let (pair, count) = symbols(cell);
                        // Four lookups write at most eight bytes, so the clamp keeps the value.
                        let here = (*at).min(8);
                        chunk[here..here + 2].copy_from_slice(&pair);
                        *at = here + count;
                    }
                }
                for k in 0..4 {
                    // A round writes at most ten bytes of the room that the round count left.
                    pos[k] = pos[k].wrapping_add(at[k]);
                    let read = bits[k].trailing_zeros();
                    // The round count keeps seven bytes per round below each word in its section.
                    ip[k] = ip[k].wrapping_sub((read >> 3) as usize);
                    bits[k] = (load(sections[k], ip[k]) | 1) << (read & 7);
                }
            }
            for k in 0..4 {
                op[k] += if parked[k].is_none() { pos[k] } else { 0 };
            }
        }
        for (k, state) in parked.into_iter().enumerate() {
            if let Some(state) = state {
                (ip[k], bits[k]) = state;
            }
        }
        for (out, op) in outs.iter_mut().zip(op) {
            *out = &mut core::mem::take(out)[op..];
        }
        streams.readers(ip, bits.map(u64::trailing_zeros))
    }

    /// The rest of a stream with the two-symbol table. A pair writes two bytes while two remain. The last literal
    /// reads only the bits of its own code, so the stream must still end at it.
    fn finish_pairs(&self, mut bits: Reverse<'_>, out: &mut [u8]) -> Result<()> {
        let shift = 64 - u32::from(HUFF_BITS);
        let mut at = 0;
        let lookup = |bits: &Reverse<'_>| {
            let index = usize::try_from(bits.word.wrapping_shl(bits.used) >> shift).unwrap_or(0);
            self.pairs[index & ((1 << HUFF_BITS) - 1)]
        };
        while out.len() - at >= 2 {
            bits.reload();
            for _ in 0..5 {
                if out.len() - at < 2 {
                    break;
                }
                let cell = lookup(&bits);
                bits.used = bits.used.wrapping_add(cell & 0xff);
                let (pair, count) = symbols(cell);
                out[at..at + 2].copy_from_slice(&pair);
                at += count;
            }
        }
        if at < out.len() {
            bits.reload();
            let ([first, _], _) = symbols(lookup(&bits));
            bits.used = bits.used.wrapping_add(u32::from(self.lengths[usize::from(first)]));
            out[at] = first;
        }
        if bits.finished() { Ok(()) } else { Err(ErrorKind::Data) }
    }

    /// Decode the rest of a stream, five symbols after each reload. The stream must end at its last literal.
    /// A stream that ends early reads past its first bit, which `finished` refuses.
    fn finish(&self, mut bits: Reverse<'_>, out: &mut [u8]) -> Result<()> {
        let shift = 64 - u32::from(self.log);
        for symbols in out.chunks_mut(5) {
            bits.reload();
            for symbol in symbols {
                let index = usize::try_from(bits.word.wrapping_shl(bits.used) >> shift).unwrap_or(0);
                let [value, n] = self.entries[index & ((1 << HUFF_BITS) - 1)].to_be_bytes();
                bits.used = bits.used.wrapping_add(u32::from(n));
                *symbol = value;
            }
        }
        if bits.finished() { Ok(()) } else { Err(ErrorKind::Data) }
    }
}
