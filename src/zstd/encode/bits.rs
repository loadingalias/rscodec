//! The bit writer of the entropy streams. The first field goes to the low end, and a decoder reads back from the last.

/// Writes fields into `out` from byte `at`. A stream that does not fit drops its last bytes and ends past `out`, so
/// the caller compares the end with the length once.
pub(super) struct Bits<'o> {
    pub(super) out: &'o mut [u8],
    pub(super) at: usize,
    pub(super) acc: u64,
    pub(super) n: u32,
}

impl<'o> Bits<'o> {
    pub(super) const fn new(out: &'o mut [u8], at: usize) -> Self {
        Self { out, at, acc: 0, n: 0 }
    }

    /// Adds the `n` low bits of `value`. The bits above them are zero. At most 57 bits fit between two stores.
    #[inline(always)]
    pub(super) const fn put(&mut self, value: u64, n: u32) {
        self.acc |= value.wrapping_shl(self.n);
        self.n = self.n.wrapping_add(n);
    }

    /// Stores the whole bytes and keeps at most 7 bits.
    #[inline(always)]
    pub(super) fn store(&mut self) {
        store(self.out, self.at, self.acc);
        self.at = self.at.wrapping_add((self.n >> 3) as usize);
        self.acc = self.acc.wrapping_shr(self.n & 0x38);
        self.n &= 7;
    }

    /// Ends the stream at a byte boundary, and gives the position after it.
    pub(super) fn end(mut self) -> usize {
        self.n += 7;
        self.store();
        self.at
    }
}

/// Stores a word at `at`, or its first bytes at the end of `out`. One comparison serves a store before the end.
#[inline(always)]
pub(super) fn store(out: &mut [u8], at: usize, word: u64) {
    match out.len().checked_sub(8) {
        Some(last) if at <= last => out[at..at + 8].copy_from_slice(&word.to_le_bytes()),
        _ => store_end(out, at, word),
    }
}

#[cold]
#[inline(never)]
fn store_end(out: &mut [u8], at: usize, word: u64) {
    for (out, byte) in out.iter_mut().skip(at).zip(word.to_le_bytes()) {
        *out = byte;
    }
}
