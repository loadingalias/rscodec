//! The bit writer of the encoder: bits go out least significant first, as RFC 7932 orders them.

/// Writes bits into a byte buffer. A writer that passes the end of its buffer is a defect of its caller,
/// which sizes the buffer for each meta-block.
pub(super) struct Bits<'o> {
    out: &'o mut [u8],
    /// The bytes written in full.
    pos: usize,
    /// The bits that wait for a whole byte, at the bottom.
    acc: u64,
    /// The count of bits in `acc`, below 32 between calls.
    n: u32,
}

/// A position of the writer, to write again from it.
#[derive(Clone, Copy)]
pub(super) struct Mark {
    pos: usize,
    acc: u64,
    n: u32,
}

impl<'o> Bits<'o> {
    /// A writer that continues after `n` bits of `acc`, at byte `pos` of `out`.
    pub(super) const fn new(out: &'o mut [u8], pos: usize, acc: u64, n: u32) -> Self {
        Self { out, pos, acc, n }
    }

    /// Writes the low `n` bits of `value`, at most 32. Each bit above them is zero.
    #[inline]
    pub(super) fn put(&mut self, n: u32, value: u64) {
        debug_assert!(n <= 32 && value >> n == 0, "{n} bits hold {value}");
        // `self.n` stays below 32 between puts and `self.pos` below the length of the buffer, so the steps wrap
        // without a check. A write past the buffer still fails its bounds check.
        self.acc |= value.wrapping_shl(self.n);
        self.n = self.n.wrapping_add(n);
        if self.n >= 32 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the low 32 bits of the buffer are written"
            )]
            let word = self.acc as u32;
            let end = self.pos.wrapping_add(4);
            self.out[self.pos..end].copy_from_slice(&word.to_le_bytes());
            self.pos = end;
            self.acc >>= 32;
            self.n = self.n.wrapping_sub(32);
        }
    }

    /// Writes `count` codes that `next` gives, each its length above 16 bits and at most 15 bits below them. Three
    /// codes and at most 7 bits that wait fill at most 52 bits, so after each three the writer stores 8 bytes and
    /// moves on by the whole bytes, with no branch on the count. The caller leaves room for 8 bytes after the codes.
    #[inline]
    pub(super) fn put_codes(&mut self, count: usize, mut next: impl FnMut() -> u32) {
        let (mut acc, mut n, mut pos) = (self.acc, self.n, self.pos);
        // First the whole bytes of the bits that wait, so that at most 7 remain.
        let end = pos.wrapping_add(8);
        self.out[pos..end].copy_from_slice(&acc.to_le_bytes());
        pos = pos.wrapping_add((n >> 3) as usize);
        acc = acc.wrapping_shr(n & !7);
        n &= 7;
        let mut add = |acc: &mut u64, n: &mut u32| {
            let code = next();
            *acc |= u64::from(code & 0xFFFF).wrapping_shl(*n);
            *n = n.wrapping_add(code >> 16);
        };
        let mut left = count;
        while left > 0 {
            let k = left.min(3);
            for _ in 0..k {
                add(&mut acc, &mut n);
            }
            left -= k;
            let end = pos.wrapping_add(8);
            self.out[pos..end].copy_from_slice(&acc.to_le_bytes());
            let bytes = n >> 3;
            pos = pos.wrapping_add(bytes as usize);
            acc = acc.wrapping_shr(bytes * 8);
            n &= 7;
        }
        // Between calls of `put`, the bits that wait are below 32.
        (self.acc, self.n, self.pos) = (acc, n, pos);
    }

    /// Writes up to 48 bits.
    #[inline]
    pub(super) fn put_wide(&mut self, n: u32, value: u64) {
        if n > 32 {
            self.put(32, value & 0xFFFF_FFFF);
            self.put(n - 32, value >> 32);
        } else {
            self.put(n, value);
        }
    }

    /// The bytes after the bytes written.
    pub(super) const fn room(&self) -> usize {
        self.out.len() - self.pos
    }

    /// The count of bits written.
    pub(super) const fn count(&self) -> u64 {
        (self.pos as u64) * 8 + self.n as u64
    }

    pub(super) const fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            acc: self.acc,
            n: self.n,
        }
    }

    /// Returns to `mark`. The bytes after it are written again.
    pub(super) const fn reset(&mut self, mark: Mark) {
        self.pos = mark.pos;
        self.acc = mark.acc;
        self.n = mark.n;
    }

    /// Writes zero bits up to the next byte boundary, and the bytes that wait.
    pub(super) fn align(&mut self) {
        let bytes = self.n.div_ceil(8) as usize;
        self.out[self.pos..self.pos + bytes].copy_from_slice(&self.acc.to_le_bytes()[..bytes]);
        self.pos += bytes;
        self.acc = 0;
        self.n = 0;
    }

    /// The bytes written in full, the bits that wait, and their count.
    pub(super) const fn parts(&self) -> (usize, u64, u32) {
        (self.pos, self.acc, self.n)
    }
}
