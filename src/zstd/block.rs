use super::entropy::{Bits, Fse, Huffman};
use super::{ErrorKind, Work, byte, padded, take};

type Result<T> = core::result::Result<T, ErrorKind>;

const LL: Fse<64> = Fse::predefined(&[
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1,
]);
const ML: Fse<64> = Fse::predefined(&[
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
]);
const OF: Fse<32> = Fse::predefined(&[
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
]);
const OFFSET_CODE_MAX: usize = 31;

#[derive(Debug)]
pub(super) struct Tables {
    huff: Huffman,
    ll: Fse<512>,
    ml: Fse<512>,
    of: Fse<256>,
    repeats: [usize; 3],
}

impl Tables {
    pub(super) const EMPTY: Self = Self {
        huff: Huffman::EMPTY,
        ll: Fse::EMPTY,
        ml: Fse::EMPTY,
        of: Fse::EMPTY,
        repeats: [1, 4, 8],
    };

    pub(super) fn reset(&mut self) {
        self.huff.reset();
        self.ll.log = u8::MAX;
        self.ml.log = u8::MAX;
        self.of.log = u8::MAX;
        self.repeats = [1, 4, 8];
    }

    pub(super) fn dictionary<'a>(&mut self, mut input: &'a [u8], work: &mut Work) -> Result<&'a [u8]> {
        self.huff.load(&mut input, work)?;
        self.of.load(&mut input, OFFSET_CODE_MAX, work)?;
        self.ml.load(&mut input, ML_LENGTHS.len() - 1, work)?;
        self.ll.load(&mut input, LL_LENGTHS.len() - 1, work)?;
        let offsets = take(&mut input, 12)?;
        for (repeat, field) in self.repeats.iter_mut().zip(offsets.as_chunks::<4>().0) {
            *repeat = u32::from_le_bytes(*field) as usize;
            if *repeat == 0 || *repeat > input.len() {
                return Err(ErrorKind::Data);
            }
        }
        Ok(input)
    }

    fn distance(&mut self, value: usize, literals: usize) -> Result<usize> {
        let [a, b, c] = self.repeats;
        let (distance, older) = if value > 3 {
            (value - 3, b)
        } else {
            match value - 1 + usize::from(literals == 0) {
                0 => return Ok(a),
                1 => (b, c),
                2 => (c, b),
                _ if a > 1 => (a - 1, b),
                _ => return Err(ErrorKind::Data),
            }
        };
        self.repeats = [distance, a, older];
        Ok(distance)
    }

    pub(super) fn decode<'a>(
        &mut self,
        mut input: &'a [u8],
        scratch: &'a mut [u8],
        out: &mut Output<'_>,
        work: &mut Work,
    ) -> Result<()> {
        let mut literals = self.literals(&mut input, scratch, out.maximum, work)?;
        let count = match byte(&mut input)? {
            0 => 0,
            v @ 1..128 => usize::from(v),
            255 => usize::from(u16::from_le_bytes(padded(take(&mut input, 2)?))) + 0x7f00,
            v => (usize::from(v - 128) << 8) + usize::from(byte(&mut input)?),
        };
        if count == 0 {
            if !input.is_empty() {
                return Err(ErrorKind::Data);
            }
        } else {
            if count > out.maximum / 3 {
                return Err(ErrorKind::Data);
            }
            let mode = byte(&mut input)?;
            if mode & 3 != 0 {
                return Err(ErrorKind::Data);
            }
            self.ll.select(mode >> 6, &mut input, &LL, LL_LENGTHS.len() - 1, work)?;
            self.of
                .select((mode >> 4) & 3, &mut input, &OF, OFFSET_CODE_MAX, work)?;
            self.ml
                .select((mode >> 2) & 3, &mut input, &ML, ML_LENGTHS.len() - 1, work)?;
            let mut bits = Bits::new(input)?;
            let mut ls = bits.read(self.ll.log)?;
            let mut os = bits.read(self.of.log)?;
            let mut ms = bits.read(self.ml.log)?;
            for i in 1..=count {
                let ll = self.ll.cells[ls];
                let of = self.of.cells[os];
                let ml = self.ml.cells[ms];
                let offset = (1usize << of.symbol) + bits.read(of.symbol)?;
                let (base, extra) = ML_LENGTHS[usize::from(ml.symbol)];
                let length = base + bits.read(extra)?;
                let (base, extra) = LL_LENGTHS[usize::from(ll.symbol)];
                let n = base + bits.read(extra)?;
                let distance = self.distance(offset, n)?;
                let end = out.end(n + length, work)?;
                let after_literals = end - length;
                literals.copy(&mut out.buf[out.pos..after_literals])?;
                out.pos = after_literals;
                out.copy(distance, end)?;
                if i != count {
                    ls = ll.next(&mut bits)?;
                    ms = ml.next(&mut bits)?;
                    os = of.next(&mut bits)?;
                }
            }
            if bits.left() != 0 {
                return Err(ErrorKind::Data);
            }
        }
        let end = out.end(literals.len(), work)?;
        literals.copy(&mut out.buf[out.pos..end])?;
        out.pos = end;
        Ok(())
    }

    fn literals<'a>(
        &mut self,
        input: &mut &'a [u8],
        scratch: &'a mut [u8],
        maximum: usize,
        work: &mut Work,
    ) -> Result<Literals<'a>> {
        let first = *input.first().ok_or(ErrorKind::Data)?;
        let kind = first & 3;
        let format = (first >> 2) & 3;
        let compressed = kind >= 2;
        let (bytes, shift, width) = if compressed {
            let n = usize::from(format.saturating_sub(1));
            (3 + n, 4, 10 + 4 * n)
        } else if format & 1 == 0 {
            (1, 3, 5)
        } else {
            let bytes = 2 + usize::from(format == 3);
            (bytes, 4, bytes * 8 - 4)
        };
        let fields = u64::from_le_bytes(padded(take(input, bytes)?)) >> shift;
        let n = usize::try_from(fields & ((1 << width) - 1)).map_err(|_| ErrorKind::Data)?;
        if n > maximum {
            return Err(ErrorKind::Data);
        }
        match kind {
            0 => return Ok(Literals::Bytes(take(input, n)?)),
            1 => {
                return Ok(Literals::Run {
                    value: byte(input)?,
                    left: n,
                });
            }
            _ => {}
        }
        let dst = scratch.get_mut(..n).ok_or(ErrorKind::Workspace { required: n })?;
        work.charge(n)?;
        let mut streams = take(input, usize::try_from(fields >> width).map_err(|_| ErrorKind::Data)?)?;
        if kind == 2 {
            self.huff.load(&mut streams, work)?;
        }
        if format == 0 {
            self.huff.decode([(Bits::new(streams)?, &mut *dst)])?;
        } else {
            let jumps = take(&mut streams, 6)?.as_chunks::<2>().0;
            let width = n.div_ceil(4);
            let mut tail = &mut *dst;
            let mut lane = |field: [u8; 2]| -> Result<_> {
                let bits = Bits::new(take(&mut streams, usize::from(u16::from_le_bytes(field)))?)?;
                let output = tail.split_off_mut(..width).ok_or(ErrorKind::Data)?;
                Ok((bits, output))
            };
            self.huff.decode([
                lane(jumps[0])?,
                lane(jumps[1])?,
                lane(jumps[2])?,
                (Bits::new(streams)?, tail),
            ])?;
        }
        Ok(Literals::Bytes(dst))
    }
}

enum Literals<'a> {
    Bytes(&'a [u8]),
    Run { value: u8, left: usize },
}

impl Literals<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Bytes(s) => s.len(),
            Self::Run { left, .. } => *left,
        }
    }

    fn copy(&mut self, dst: &mut [u8]) -> Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        match self {
            Self::Bytes(s) => copy_bytes(take(s, dst.len())?, dst),
            Self::Run { value, left } => {
                *left = left.checked_sub(dst.len()).ok_or(ErrorKind::Data)?;
                dst.fill(*value);
            }
        }
        Ok(())
    }
}

// Each code follows the preceding range in RFC 8878, Tables 16 and 17.
const LL_LENGTHS: [(usize, u8); 36] = lengths(0, &[1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
const ML_LENGTHS: [(usize, u8); 53] = lengths(
    3,
    &[1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
);

const fn lengths<const N: usize>(mut base: usize, extra: &[u8]) -> [(usize, u8); N] {
    let mut table = [(0, 0); N];
    let first = N - extra.len();
    let mut i = 0;
    while i < N {
        let n = if i < first { 0 } else { extra[i - first] };
        table[i] = (base, n);
        base += 1 << n;
        i += 1;
    }
    table
}

pub(super) struct Output<'a> {
    pub(super) buf: &'a mut [u8],
    pub(super) limit: usize,
    // Frame output before buffer index zero. A one-call destination always starts at zero.
    pub(super) prior: u64,
    pub(super) ring: usize,
    pub(super) pos: usize,
    pub(super) start: usize,
    pub(super) maximum: usize,
    pub(super) declared: u64,
    pub(super) window: u64,
    pub(super) dictionary: &'a [u8],
}

impl Output<'_> {
    fn end(&self, n: usize, work: &mut Work) -> Result<usize> {
        let end = self.pos.checked_add(n).ok_or(ErrorKind::Output)?;
        if end - self.start > self.maximum {
            return Err(ErrorKind::Data);
        }
        if end as u64 > self.declared {
            return Err(ErrorKind::ContentSize);
        }
        if end > self.limit {
            return Err(ErrorKind::Output);
        }
        work.charge(n)?;
        Ok(end)
    }

    pub(super) fn put(&mut self, bytes: &[u8], work: &mut Work) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let end = self.end(bytes.len(), work)?;
        copy_bytes(bytes, &mut self.buf[self.pos..end]);
        self.pos = end;
        Ok(())
    }

    pub(super) fn fill(&mut self, value: u8, n: usize, work: &mut Work) -> Result<()> {
        let end = self.end(n, work)?;
        self.buf[self.pos..end].fill(value);
        self.pos = end;
        Ok(())
    }

    fn copy(&mut self, distance: usize, end: usize) -> Result<()> {
        if distance > self.pos {
            let absolute = self.prior + self.pos as u64;
            if distance as u64 > absolute {
                let back = distance - usize::try_from(absolute).map_err(|_| ErrorKind::Data)?;
                if absolute > self.window || back > self.dictionary.len() {
                    return Err(ErrorKind::Data);
                }
                let from = self.dictionary.len() - back;
                let count = (end - self.pos).min(back);
                self.buf[self.pos..self.pos + count].copy_from_slice(&self.dictionary[from..from + count]);
                self.pos += count;
            } else if distance as u64 > self.window {
                return Err(ErrorKind::Data);
            }
            if self.pos < end && distance > self.pos {
                let back = distance - self.pos;
                let from = self.ring.checked_sub(back).ok_or(ErrorKind::Data)?;
                let count = (end - self.pos).min(back);
                self.buf.copy_within(from..from + count, self.pos);
                self.pos += count;
            }
            if self.pos == end {
                return Ok(());
            }
        } else if distance as u64 > self.window {
            return Err(ErrorKind::Data);
        }
        let from = self.pos - distance;
        if distance == 1 {
            let byte = self.buf[from];
            self.buf[self.pos..end].fill(byte);
            self.pos = end;
            return Ok(());
        }
        while self.pos < end {
            let count = (self.pos - from).min(end - self.pos);
            let (history, rest) = self.buf.split_at_mut(self.pos);
            copy_bytes(&history[from..from + count], &mut rest[..count]);
            self.pos += count;
        }
        Ok(())
    }
}

// A pair of fixed-width copies covers both ends without changing bytes after the match.
#[inline(always)]
fn copy_bytes(src: &[u8], dst: &mut [u8]) {
    #[inline(always)]
    fn ends<const N: usize>(src: &[u8], dst: &mut [u8]) {
        let tail = src.len() - N;
        dst[..N].copy_from_slice(&src[..N]);
        dst[tail..tail + N].copy_from_slice(&src[tail..tail + N]);
    }
    match src.len() {
        0 => {}
        1 => dst[0] = src[0],
        2..4 => ends::<2>(src, dst),
        4..8 => ends::<4>(src, dst),
        8..16 => ends::<8>(src, dst),
        16..32 => ends::<16>(src, dst),
        _ => dst.copy_from_slice(src),
    }
}
