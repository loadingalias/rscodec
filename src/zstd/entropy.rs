use super::{ErrorKind, Work, byte, padded, take};

type Result<T> = core::result::Result<T, ErrorKind>;

/// The last set bit terminates a reverse stream. The next bits occupy the top of the word.
pub(super) struct Bits<'a> {
    unread: &'a [u8],
    word: u64,
    available: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(input: &'a [u8]) -> Result<Self> {
        let (&last, unread) = input.split_last().ok_or(ErrorKind::Data)?;
        let available = last.checked_ilog2().ok_or(ErrorKind::Data)?;
        let payload = u64::from(last) ^ (1 << available);
        Ok(Self {
            unread,
            word: payload.wrapping_shl(64 - available),
            available,
        })
    }

    /// Continue a stream from its first `top` bytes, of which the last has `used` bits read.
    fn resume(stream: &'a [u8], (top, used): (usize, u32)) -> Self {
        let (&last, unread) = stream[..top]
            .split_last()
            .expect("the fast loop leaves a byte with unread bits");
        Self {
            unread,
            word: (u64::from(last) << 56) << used,
            available: 8 - used,
        }
    }

    #[inline]
    pub(super) fn left(&self) -> usize {
        self.unread.len() * 8 + self.available as usize
    }

    /// Append at most 32 bits when the requested field exceeds the buffered bits.
    #[inline]
    fn refill(&mut self) {
        if let Some((rest, word)) = self.unread.split_last_chunk::<4>() {
            self.word |= u64::from(u32::from_le_bytes(*word)) << (32 - self.available);
            self.available += 32;
            self.unread = rest;
        } else if !self.unread.is_empty() {
            let count = u32::try_from(self.unread.len()).expect("the tail has fewer than four bytes") * 8;
            self.available += count;
            self.word |= u64::from(u32::from_le_bytes(padded(self.unread))) << (64 - self.available);
            self.unread = &[];
        }
    }

    #[inline]
    fn consume(&mut self, n: u8) -> Result<()> {
        self.available = self.available.checked_sub(u32::from(n)).ok_or(ErrorKind::Data)?;
        self.word <<= n;
        Ok(())
    }

    #[inline(always)]
    pub(super) fn read(&mut self, n: u8) -> Result<usize> {
        if self.available < u32::from(n) {
            self.refill();
        }
        // Splitting the shift also handles a zero-bit code.
        let value = ((self.word >> 1) >> (63 - n)) as usize;
        self.consume(n)?;
        Ok(value)
    }
}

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
    #[inline]
    fn next(self, stream: &mut Bits<'_>) -> Result<usize> {
        Ok(usize::from(self.next) + stream.read(self.bits)?)
    }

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
            self.at -= (self.used >> 3) as usize;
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
        self.build(log, &counts[..symbol], codes);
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

    const fn build(&mut self, log: u8, counts: &[i16], codes: &Codes) {
        let size = 1usize << log;
        let mut symbols = [0u8; N];
        let mut next = [0u16; SYMBOLS];
        let mut high = size;
        let mut symbol = 0u8;
        while (symbol as usize) < counts.len() {
            let count = counts[symbol as usize];
            next[symbol as usize] = count.unsigned_abs();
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
        let mut i = 0;
        while i < size {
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

#[derive(Debug)]
pub(super) struct Huffman {
    log: u8,
    entries: [(u8, u8); 1 << HUFF_BITS],
}

impl Huffman {
    pub(super) const EMPTY: Self = Self {
        log: 0,
        entries: [(0, 0); 1 << HUFF_BITS],
    };

    pub(super) fn reset(&mut self) {
        self.log = 0;
    }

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
            let mut bits = Bits::new(desc)?;
            let mut states = [bits.read(table.log)?, bits.read(table.log)?];
            let mut count = 0;
            loop {
                let cell = table.cells[states[count & 1]];
                *weights[..255].get_mut(count).ok_or(ErrorKind::Data)? = cell.weight();
                count += 1;
                if usize::from(cell.bits) > bits.left() {
                    *weights[..255].get_mut(count).ok_or(ErrorKind::Data)? = table.cells[states[count & 1]].weight();
                    break count + 1;
                }
                states[(count - 1) & 1] = cell.next(&mut bits)?;
            }
        };
        let mut limits = [0usize; HUFF_BITS as usize + 1];
        let mut total = 0usize;
        for &w in &weights[..count] {
            if w != 0 {
                if w > HUFF_BITS {
                    return Err(ErrorKind::Data);
                }
                limits[usize::from(w)] += 1;
                total += 1 << (w - 1);
            }
        }
        if total == 0 {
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
        limits[usize::from(last)] += 1;
        if limits[1] < 2 || !limits[1].is_multiple_of(2) {
            return Err(ErrorKind::Data);
        }
        work.charge(1 << log)?;
        let mut start = 0;
        for (shift, n) in limits[1..].iter_mut().enumerate() {
            let size = *n << shift;
            *n = start;
            start += size;
        }
        for (&w, symbol) in weights[..=count].iter().zip(0..=u8::MAX) {
            if w != 0 {
                let pos = &mut limits[usize::from(w)];
                let end = *pos + (1 << (w - 1));
                self.entries[*pos..end].fill((symbol, log + 1 - w));
                *pos = end;
            }
        }
        self.log = log;
        Ok(())
    }

    /// Decode a section of one stream.
    pub(super) fn decode1(&self, stream: &[u8], out: &mut [u8]) -> Result<()> {
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        self.finish(Bits::new(stream)?, out)
    }

    /// Decode four streams into their outputs. When every stream has eight bytes, they start in the fast loop.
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
                Some(ends) => Bits::resume(streams[k], ends[k]),
                None => Bits::new(streams[k])?,
            };
            self.finish(bits, out)?;
        }
        Ok(())
    }

    /// libzstd's four-stream loop. Each stream reloads eight bytes, then decodes five symbols of at most 11 bits.
    /// A set bit below the loaded bytes counts the bits read. The loop runs only while every stream can move back
    /// seven bytes and write five. Returns the bytes of each stream that hold unread bits, and the bits read from
    /// the last of them.
    fn fast(&self, streams: [&[u8]; 4], outs: &mut [&mut [u8]; 4]) -> Result<[(usize, u32); 4]> {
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
            for _ in 0..rounds {
                let chunks: [&mut [u8; 5]; 4] = core::array::from_fn(|k| {
                    let (chunk, rest) = core::mem::take(&mut outs[k])
                        .split_first_chunk_mut()
                        .expect("the round count leaves five bytes");
                    outs[k] = rest;
                    chunk
                });
                #[expect(
                    clippy::needless_range_loop,
                    reason = "the outer loop over symbols interleaves the four independent streams"
                )]
                for j in 0..5 {
                    for k in 0..4 {
                        let index = usize::try_from(bits[k] >> shift).unwrap_or(0) & ((1 << HUFF_BITS) - 1);
                        let (symbol, n) = self.entries[index];
                        bits[k] = bits[k].wrapping_shl(u32::from(n));
                        chunks[k][j] = symbol;
                    }
                }
                for k in 0..4 {
                    let read = bits[k].trailing_zeros();
                    ip[k] -= (read >> 3) as usize;
                    bits[k] = (load(streams[k], ip[k]) | 1) << (read & 7);
                }
            }
        }
        Ok(core::array::from_fn(|k| {
            let read = bits[k].trailing_zeros();
            (ip[k] + 8 - (read >> 3) as usize, read & 7)
        }))
    }

    /// Decode each symbol with a check of its bits. The stream must end at its last literal.
    fn finish(&self, mut bits: Bits<'_>, out: &mut [u8]) -> Result<()> {
        let log = u32::from(self.log);
        let (pairs, last) = out.as_chunks_mut::<2>();
        for pair in pairs {
            // Two codes use at most 22 bits. A refill supplies 32 bits or the rest of the stream.
            if bits.available < 2 * log {
                bits.refill();
            }
            pair[0] = self.symbol(&mut bits)?;
            pair[1] = self.symbol(&mut bits)?;
        }
        for byte in last {
            if bits.available < log {
                bits.refill();
            }
            *byte = self.symbol(&mut bits)?;
        }
        if bits.left() == 0 { Ok(()) } else { Err(ErrorKind::Data) }
    }

    #[inline(always)]
    fn symbol(&self, bits: &mut Bits<'_>) -> Result<u8> {
        let (value, n) = self.entries[usize::from(((bits.word >> 48) as u16) >> (16 - self.log))];
        bits.consume(n)?;
        Ok(value)
    }
}
