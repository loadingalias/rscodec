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

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Cell {
    pub(super) symbol: u8,
    bits: u8,
    base: u16,
}

impl Cell {
    #[inline]
    pub(super) fn next(self, stream: &mut Bits<'_>) -> Result<usize> {
        Ok(usize::from(self.base) + stream.read(self.bits)?)
    }
}

// Match lengths have the largest sequence alphabet. Huffman weights use at most twelve symbols.
const SYMBOLS: usize = 53;

#[expect(
    clippy::cast_possible_truncation,
    reason = "The base-two logarithm of a nonzero usize fits in six bits."
)]
fn log2(n: usize) -> u8 {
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
            symbol: 0,
            bits: 0,
            base: 0,
        }; N],
    };

    /// Read normalized counts in forward bit order. The alphabet bounds zero runs.
    pub(super) fn load(&mut self, input: &mut &[u8], max: usize, work: &mut Work) -> Result<()> {
        let data = *input;
        let log = (data.first().ok_or(ErrorKind::Data)? & 15) + 5;
        let size = 1usize << log;
        if size > N {
            return Err(ErrorKind::Data);
        }
        let mut pos = 4usize;
        let mut read = |bits: u32| -> Result<usize> {
            let end = pos + bits as usize;
            let field = data.get(pos / 8..end.div_ceil(8)).ok_or(ErrorKind::Data)?;
            let v = (u32::from_le_bytes(padded(field)) >> (pos & 7)) as usize & ((1 << bits) - 1);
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
        self.build(log, &counts[..symbol]);
        Ok(())
    }

    fn build(&mut self, log: u8, counts: &[i16]) {
        let size = 1usize << log;
        let mut next = [0u16; SYMBOLS];
        let mut high = size;
        for (&count, symbol) in counts.iter().zip(0..=u8::MAX) {
            next[usize::from(symbol)] = count.unsigned_abs();
            if count < 0 {
                high -= 1;
                self.cells[high].symbol = symbol;
            }
        }
        let step = size / 2 + size / 8 + 3;
        let mut pos = 0;
        for (&count, symbol) in counts.iter().zip(0..=u8::MAX) {
            for _ in 0..count {
                self.cells[pos].symbol = symbol;
                loop {
                    pos = (pos + step) & (size - 1);
                    if pos < high {
                        break;
                    }
                }
            }
        }
        for cell in &mut self.cells[..size] {
            let n = &mut next[usize::from(cell.symbol)];
            cell.bits = log - log2(usize::from(*n));
            cell.base = (*n << cell.bits) - (1u16 << log);
            *n += 1;
        }
        self.log = log;
    }

    pub(super) fn select(
        &mut self,
        mode: u8,
        input: &mut &[u8],
        defaults: (&[i16], u8),
        max: usize,
        work: &mut Work,
    ) -> Result<()> {
        match mode {
            0 => {
                let (counts, log) = defaults;
                work.charge(1 << log)?;
                self.build(log, counts);
            }
            1 => {
                let symbol = byte(input)?;
                if usize::from(symbol) > max {
                    return Err(ErrorKind::Data);
                }
                self.log = 0;
                self.cells[0] = Cell {
                    symbol,
                    ..Cell::default()
                };
            }
            2 => self.load(input, max, work)?,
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
            table.load(&mut desc, usize::from(HUFF_BITS), work)?;
            let mut bits = Bits::new(desc)?;
            let mut states = [bits.read(table.log)?, bits.read(table.log)?];
            let mut count = 0;
            loop {
                let cell = table.cells[states[count & 1]];
                *weights[..255].get_mut(count).ok_or(ErrorKind::Data)? = cell.symbol;
                count += 1;
                if usize::from(cell.bits) > bits.left() {
                    *weights[..255].get_mut(count).ok_or(ErrorKind::Data)? = table.cells[states[count & 1]].symbol;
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

    pub(super) fn decode<const N: usize>(&self, mut lanes: [(Bits<'_>, &mut [u8]); N]) -> Result<()> {
        const { assert!(N == 1 || N == 4) }
        if self.log == 0 {
            return Err(ErrorKind::Data);
        }
        let symbol = |bits: &mut Bits<'_>| -> Result<u8> {
            if bits.available < u32::from(self.log) {
                bits.refill();
            }
            let (value, n) = self.entries[usize::from(((bits.word >> 48) as u16) >> (16 - self.log))];
            bits.consume(n)?;
            Ok(value)
        };
        // The last stream has at most as many literals as each preceding stream.
        let common = lanes[N - 1].1.len();
        for pos in 0..common {
            for (bits, out) in &mut lanes {
                out[pos] = symbol(bits)?;
            }
        }
        for (mut bits, out) in lanes {
            for byte in &mut out[common..] {
                *byte = symbol(&mut bits)?;
            }
            if bits.left() != 0 {
                return Err(ErrorKind::Data);
            }
        }
        Ok(())
    }
}
