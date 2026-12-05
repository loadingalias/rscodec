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
        self.acc |= value << self.n;
        self.n += n;
        if self.n >= 32 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the low 32 bits of the buffer are written"
            )]
            let word = self.acc as u32;
            self.out[self.pos..self.pos + 4].copy_from_slice(&word.to_le_bytes());
            self.pos += 4;
            self.acc >>= 32;
            self.n -= 32;
        }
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

    /// Copies `bytes` after a byte boundary.
    pub(super) fn copy(&mut self, bytes: &[u8]) {
        debug_assert_eq!(self.n, 0, "a copy starts on a byte boundary");
        self.out[self.pos..self.pos + bytes.len()].copy_from_slice(bytes);
        self.pos += bytes.len();
    }

    /// The bytes written in full, the bits that wait, and their count.
    pub(super) const fn parts(&self) -> (usize, u64, u32) {
        (self.pos, self.acc, self.n)
    }
}
