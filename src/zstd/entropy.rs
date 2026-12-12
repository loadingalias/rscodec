use super::{ErrorKind, Work, byte, padded, take};

type Result<T> = core::result::Result<T, ErrorKind>;

/// One state of a decoding table: the base value and extra bits of its code, then the next state.
/// A Huffman weight table stores the weight in `base`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Cell {
    pub(super) base: u32,
    next: u16,
    pub(super) extra: u8,
    bits: u8,
}

impl Cell {
    /// The next state from a sequence stream.
    #[inline(always)]
    pub(super) fn state(self, stream: &mut Reverse<'_>) -> usize {
        usize::from(self.next) + stream.read(self.bits) as usize
    }

    fn weight(self) -> u8 {
        self.base.to_le_bytes()[0]
    }
}

/// The base value and extra bits of each code. A weight is its own code.
pub(super) type Codes = [(u32, u8)];

const WEIGHTS: [(u32, u8); HUFF_BITS as usize + 1] = {
    let mut codes = [(0, 0); HUFF_BITS as usize + 1];
    let mut w = 0u32;
    while (w as usize) < codes.len() {
        codes[w as usize].0 = w;
        w += 1;
    }
    codes
};

/// A reverse bit stream in one 64-bit word. One reload serves every field of a sequence.
/// Reads past the first bit return unspecified values. Check [`Self::overflow`] before using them.
#[derive(Debug)]
pub(super) struct Reverse<'a> {
    src: &'a [u8],
    at: usize,
    word: u64,
    used: u32,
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
    pub(super) cells: [Cell; N],
}

impl<const N: usize> Fse<N> {
    pub(super) const EMPTY: Self = Self {
        log: u8::MAX,
        cells: [Cell {
            base: 0,
            next: 0,
            extra: 0,
            bits: 0,
        }; N],
    };

    /// Read normalized counts in forward bit order. The alphabet bounds zero runs.
    #[cfg_attr(target_arch = "x86_64", inline(always))]
    pub(super) fn load(&mut self, input: &mut &[u8], codes: &Codes, work: &mut Work) -> Result<()> {
        let max = codes.len() - 1;
        let data = *input;
        let log = (data.first().ok_or(ErrorKind::Data)? & 15) + 5;
        let size = 1usize << log;
        if size > N {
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
        let mut counts = [0i16; SYMBOLS];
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
        let counts = &counts[..symbol];
        if counts.iter().all(|&count| count >= 0) {
            self.fill(log, &spread_states::<N>(log, counts), counts, codes);
        } else {
            self.build(log, counts, codes);
        }
        Ok(())
    }

    /// The cell of a state. Each state is below the table size, so the mask keeps it and removes the bounds check.
    #[inline(always)]
    pub(super) fn cell(&self, state: usize) -> Cell {
        const { assert!(N.is_power_of_two()) }
        self.cells[state & (N - 1)]
    }

    /// The standard distributions fill each table at compile time.
    pub(super) const fn predefined(counts: &[i16], codes: &Codes) -> Self {
        let mut table = Self::EMPTY;
        table.build(log2(N), counts, codes);
        table
    }

    /// Spread the symbols with the step of RFC 8878, section 4.1.1, low-probability symbols at the end.
    const fn build(&mut self, log: u8, counts: &[i16], codes: &Codes) {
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
        self.fill(log, &symbols, counts, codes);
    }

    /// Give each state its code and its next state, from the symbol of each state.
    const fn fill(&mut self, log: u8, symbols: &[u8; N], counts: &[i16], codes: &Codes) {
        let mut next = [0u16; SYMBOLS];
        let mut symbol = 0;
        while symbol < counts.len() {
            next[symbol] = counts[symbol].unsigned_abs();
            symbol += 1;
        }
        let mut i = 0;
        while i < 1 << log {
            let symbol = symbols[i] as usize;
            let n = &mut next[symbol];
            let bits = log - log2(*n as usize);
            self.cells[i] = Cell {
                base: codes[symbol].0,
                extra: codes[symbol].1,
                next: (*n << bits) - (1u16 << log),
                bits,
            };
            *n += 1;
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
                self.cells[..D].copy_from_slice(&defaults.cells);
                self.log = defaults.log;
            }
            1 => {
                let &(base, extra) = codes.get(usize::from(byte(input)?)).ok_or(ErrorKind::Data)?;
                self.log = 0;
                self.cells[0] = Cell {
                    base,
                    extra,
                    ..Cell::default()
                };
            }
            2 => self.load(input, codes, work)?,
            _ if self.log == u8::MAX => return Err(ErrorKind::Data),
            _ => {}
        }
        Ok(())
    }
}

const HUFF_BITS: u8 = 11;

/// Each byte value in order: the symbols of a Huffman tree description.
const BYTES: [u8; 256] = {
    let mut bytes = [0; 256];
    let mut b = 0u8;
    while b < u8::MAX {
        b += 1;
        bytes[b as usize] = b;
    }
    bytes
};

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
    let step = size / 2 + size / 8 + 3;
    let mut symbols = [0u8; N];
    let mut position = 0;
    for &symbol in &ordered[..size] {
        symbols[position] = symbol;
        position = (position + step) & (size - 1);
    }
    symbols
}

/// Give each symbol `R` cells of its code.
#[inline(always)]
fn spread<const R: usize>(cells: &mut [u16], symbols: &[u8], bits: u8) {
    for (cells, &symbol) in cells.as_chunks_mut::<R>().0.iter_mut().zip(symbols) {
        *cells = [u16::from_be_bytes([symbol, bits]); R];
    }
}

/// Decode the Huffman weights of a tree description with two interleaved FSE states (RFC 8878, section 4.2.1.2).
/// Returns the count of weights. The last weight is implied.
#[cfg_attr(target_arch = "x86_64", inline(always))]
fn fse_weights(table: &Fse<64>, stream: &[u8], weights: &mut [u8; 256]) -> Result<usize> {
    let mut bits = Reverse::new(stream)?;
    let mut this = bits.read(table.log) as usize;
    let mut other = bits.read(table.log) as usize;
    bits.reload();
    if bits.overflow() {
        return Err(ErrorKind::Data);
    }
    // The states take turns. With eight bytes below the word, eight steps of at most six bits cannot run out.
    let mut start = 0;
    while bits.at >= 8 && start + 8 <= 254 {
        for pair in weights[start..start + 8].as_chunks_mut::<2>().0 {
            let cell = table.cell(this);
            pair[0] = cell.weight();
            this = cell.state(&mut bits);
            let cell = table.cell(other);
            pair[1] = cell.weight();
            other = cell.state(&mut bits);
        }
        bits.reload();
        start += 8;
    }
    // When the bits of the next state run out, the other state gives the last weight.
    for count in start..254 {
        let cell = table.cell(this);
        weights[count] = cell.weight();
        if u32::from(cell.bits) > bits.left() {
            weights[count + 1] = table.cell(other).weight();
            return Ok(count + 2);
        }
        (this, other) = (other, cell.state(&mut bits));
        bits.reload();
    }
    Err(ErrorKind::Data)
}

#[derive(Debug)]
pub(super) struct Huffman {
    log: u8,
    /// The symbol in the high byte and the code length in the low byte, so that runs of cells take wide stores.
    entries: [u16; 1 << HUFF_BITS],
}

impl Huffman {
    pub(super) const EMPTY: Self = Self {
        log: 0,
        entries: [0; 1 << HUFF_BITS],
    };

    pub(super) fn reset(&mut self) {
        self.log = 0;
    }

    #[cfg_attr(target_arch = "x86_64", inline(always))]
    pub(super) fn load(&mut self, input: &mut &[u8], work: &mut Work) -> Result<()> {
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
            let mut table = Fse::<64>::EMPTY;
            table.load(&mut desc, &WEIGHTS, work)?;
            fse_weights(&table, desc, &mut weights)?
        };
        // Symbols of each weight, one byte each in a register so that equal weights do not wait on memory, and the
        // cells that all weights take. A direct weight can reach 15. At most 255 weights, so no byte carries.
        let mut packed = 0u128;
        let mut total = 0usize;
        for &w in &weights[..count] {
            packed = packed.wrapping_add(1 << (8 * (w & 15)));
            total = total.wrapping_add((1 << (w & 15)) >> 1);
        }
        let mut counts = packed.to_le_bytes().map(usize::from);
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
        work.charge(1 << log)?;
        // Sort the symbols by weight, in symbol order within each weight. Weight zero goes last and takes no cells.
        let mut starts = [0usize; 16];
        let mut next = 0;
        for w in (1..16).chain([0]) {
            starts[w] = next;
            next += counts[w];
        }
        let mut sorted = [0u8; 256];
        for (&w, &symbol) in weights[..=count].iter().zip(&BYTES) {
            let at = &mut starts[usize::from(w & 15)];
            sorted[*at] = symbol;
            *at += 1;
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

    /// Decode a section of one stream.
    #[cfg_attr(target_arch = "x86_64", inline(always))]
    pub(super) fn decode1(&self, stream: &[u8], out: &mut [u8]) -> Result<()> {
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        self.finish(Reverse::new(stream)?, out)
    }

    /// Decode four streams into their outputs. When every stream has eight bytes, they start in the fast loop.
    #[cfg_attr(target_arch = "x86_64", inline(always))]
    pub(super) fn decode4(&self, streams: [&[u8]; 4], mut outs: [&mut [u8]; 4]) -> Result<()> {
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        let ends = if streams.iter().all(|stream| stream.len() >= 8) {
            Some(self.fast(streams, &mut outs)?)
        } else {
            None
        };
        for (k, out) in outs.into_iter().enumerate() {
            let bits = match ends {
                Some((at, used)) => Reverse::resume(streams[k], at[k], used[k]),
                None => Reverse::new(streams[k])?,
            };
            self.finish(bits, out)?;
        }
        Ok(())
    }

    /// libzstd's four-stream loop. Each stream reloads eight bytes, then decodes five symbols of at most 11 bits.
    /// A set bit below the loaded bytes counts the bits read. The loop runs only while every stream can move back
    /// seven bytes and write five. Returns the position of each stream's word and the bits read from it.
    #[cfg_attr(target_arch = "x86_64", inline(always))]
    fn fast(&self, streams: [&[u8]; 4], outs: &mut [&mut [u8]; 4]) -> Result<([usize; 4], [u32; 4])> {
        let load = |stream: &[u8], at: usize| u64::from_le_bytes(padded(&stream[at..at + 8]));
        let shift = 64 - u32::from(self.log);
        let mut ip = [0; 4];
        let mut bits = [0; 4];
        for k in 0..4 {
            let stream = streams[k];
            let mark = stream[stream.len() - 1].checked_ilog2().ok_or(ErrorKind::Data)?;
            ip[k] = stream.len() - 8;
            bits[k] = (load(stream, ip[k]) | 1) << (8 - mark);
        }
        loop {
            let rounds = (0..4).map(|k| (ip[k] / 7).min(outs[k].len() / 5)).min().unwrap_or(0);
            if rounds == 0 {
                break;
            }
            // The round count leaves five bytes per round in each output.
            let [a, b, c, d] = outs.each_mut().map(|out| {
                let (head, tail) = core::mem::take(out).split_at_mut(5 * rounds);
                *out = tail;
                head.as_chunks_mut::<5>().0
            });
            for (((a, b), c), d) in a.iter_mut().zip(b).zip(c).zip(d) {
                let mut chunks = [a, b, c, d];
                for j in 0..5 {
                    for (bits, chunk) in bits.iter_mut().zip(&mut chunks) {
                        // The cell holds the symbol above its code length, and a shift uses the low six bits of
                        // its count, so a shift by the whole cell shifts by the code length.
                        let index = usize::try_from(*bits >> shift).unwrap_or(0) & ((1 << HUFF_BITS) - 1);
                        let cell = self.entries[index];
                        *bits = bits.wrapping_shl(u32::from(cell));
                        chunk[j] = cell.to_be_bytes()[0];
                    }
                }
                for k in 0..4 {
                    let read = bits[k].trailing_zeros();
                    // The round count keeps seven bytes per round below each word.
                    ip[k] = ip[k].wrapping_sub((read >> 3) as usize);
                    bits[k] = (load(streams[k], ip[k]) | 1) << (read & 7);
                }
            }
        }
        Ok((ip, bits.map(u64::trailing_zeros)))
    }

    /// Decode the rest of a stream, five symbols after each reload. The stream must end at its last literal.
    /// A stream that ends early reads past its first bit, which `finished` refuses.
    #[cfg_attr(target_arch = "x86_64", inline(always))]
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
