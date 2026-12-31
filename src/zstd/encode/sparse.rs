//! Long-distance matching. A sparse table of the whole window finds the long repeats that the tables of a level have lost.

use crate::cache::prefetch;
use crate::finder::HASH;
use crate::load;
use crate::rows::push;

/// The bytes of a key, and the fewest bytes of a match.
const KEY: usize = 32;
/// The positions that the search for marks looks at in one step.
const STEP: usize = 16;
/// One of `1 << RATE` positions goes in the table.
const RATE: u32 = 6;
/// The entries of a row.
const WAYS: usize = 4;
/// The bits of a tag. The 27 bits below it hold a position in the frame, modulo the largest window. So a move of the
/// window visits no entry.
const TAG: u32 = 5;
/// The positions that load their rows, and then the data of their entries, at the same time.
const BATCH: usize = 32;

/// The start, the length, and the distance of a match.
type Far = (usize, usize, usize);

/// The search of one block.
pub(super) struct Sparse<'s> {
    /// The last positions of the keys of each row, the newest first. An entry has the position below the tag of its key.
    rows: &'s mut [[u32; WAYS]],
    /// The position of the first byte of the data in the frame.
    base: usize,
    /// The next position to look at, and the marks from there on: a byte for each position.
    at: usize,
    marks: u128,
    /// The next positions that go in the table, and the hash of each key.
    batch: [(usize, u64); BATCH],
    next: usize,
    count: usize,
    /// The last match that [`Self::next`] looked for.
    found: Option<Far>,
}

impl<'s> Sparse<'s> {
    /// The words of the table for a reach of `bits` bits: an entry for each position that goes in.
    pub(super) const fn words(bits: u32) -> usize {
        1 << (bits - RATE)
    }

    /// The search of the block that starts at `from`. The last positions before it had no whole step until now.
    pub(super) fn new(words: &'s mut [u32], base: usize, from: usize) -> Self {
        Self {
            rows: words.as_chunks_mut().0,
            base,
            at: from.saturating_sub(STEP + KEY - 2),
            marks: 0,
            batch: [(0, 0); BATCH],
            next: 0,
            count: 0,
            found: Some((0, 0, 0)),
        }
    }

    /// The row and the tag of a key.
    #[expect(clippy::cast_possible_truncation, reason = "the tag is in the low bits of the hash")]
    fn place(&self, key: u64) -> (usize, u32) {
        let hash = key >> (u64::BITS - TAG - self.rows.len().ilog2());
        ((hash >> TAG) as usize, (hash as u32) << (u32::BITS - TAG))
    }

    /// The positions before `at` that have the tag of the key there.
    #[expect(clippy::cast_possible_truncation, reason = "an entry has the low bits of a position")]
    fn same(&self, at: usize, key: u64) -> impl Iterator<Item = usize> + use<> {
        let number = self.base.wrapping_add(at) as u32;
        let (row, tag) = self.place(key);
        let same = self.rows[row]
            .into_iter()
            .filter(move |entry| (entry ^ tag) >> (32 - TAG) == 0);
        let distances = same.map(move |entry| (number.wrapping_sub(entry) << TAG >> TAG) as usize);
        distances.filter_map(move |distance| at.checked_sub(distance).filter(|&old| old < at))
    }

    /// Finds the next positions that go in the table.
    fn fill(&mut self, data: &[u8]) {
        (self.next, self.count) = (0, 0);
        while self.count < BATCH {
            if self.marks == 0 {
                let Some(bytes) = data[self.at..].first_chunk() else {
                    break;
                };
                let mut marks = [0; STEP];
                mark(bytes, &mut marks);
                self.marks = u128::from_le_bytes(marks);
                self.at += STEP;
                continue;
            }
            let at = self.at - STEP + self.marks.trailing_zeros() as usize / 8;
            self.marks &= self.marks - 1;
            let words = data[at..at + KEY].as_chunks().0.iter();
            let key = words.fold(0, |key: u64, word| {
                let sum = (key ^ u64::from_le_bytes(*word)).wrapping_mul(HASH);
                sum ^ sum >> 32
            });
            let key = key.wrapping_mul(HASH);
            prefetch(&self.rows[self.place(key).0]);
            self.batch[self.count] = (at, key);
            self.count += 1;
        }
        for &(at, key) in &self.batch[..self.count] {
            for old in self.same(at, key) {
                prefetch(&data[old]);
            }
        }
    }

    /// The next match with [`KEY`] bytes or more from `from` on, without the bytes before it. `from` grows from call to call.
    pub(super) fn next(&mut self, data: &[u8], from: usize) -> Option<Far> {
        while let Some((start, length, distance)) = self.found {
            let (start, end) = (start.max(from), start + length);
            if end >= start + KEY {
                return Some((start, end - start, distance));
            }
            self.found = self.find(data, from);
        }
        None
    }

    /// The next match that starts at `from` or later.
    #[expect(clippy::cast_possible_truncation, reason = "an entry has the low bits of a position")]
    #[expect(unsafe_code, reason = "each position is in the data, and its entries are before it")]
    fn find(&mut self, data: &[u8], from: usize) -> Option<Far> {
        loop {
            if self.next == self.count {
                self.fill(data);
            }
            let &(at, key) = self.batch[..self.count].get(self.next)?;
            self.next += 1;
            let number = self.base.wrapping_add(at) as u32;
            let same = self.same(at, key);
            let (row, tag) = self.place(key);
            push(&mut self.rows[row], tag | number << TAG >> TAG);
            if at < from {
                continue;
            }
            assert!(at <= data.len(), "each call gives the same data");
            let mut best = (0, 0, 0);
            for old in same {
                // SAFETY: `old` is before `at`, which is in the data.
                let length = unsafe { load::equal(data, old, at, 0) };
                if length >= KEY {
                    // SAFETY: as above.
                    let back = unsafe { load::before(data, old, at, at - from) };
                    if back + length > best.1 {
                        best = (at - back, back + length, at - old);
                    }
                }
            }
            if best.1 > 0 {
                return Some(best);
            }
        }
    }
}

/// Puts a mark, a byte of one, at each of the first positions of `bytes` that goes in the table. All their keys are in it.
/// The even and the odd positions are apart, so LLVM makes vector code of whole words. Inlined, it takes the vector apart.
#[inline(never)]
fn mark(bytes: &[u8; STEP + KEY - 1], marks: &mut [u8; STEP]) {
    let mut words = [[0u16; STEP / 2]; 8];
    for (from, words) in words.iter_mut().enumerate() {
        for (word, pair) in words.iter_mut().zip(bytes[from..from + STEP].as_chunks().0) {
            *word = u16::from_le_bytes(*pair);
        }
    }
    for (i, marks) in marks.as_chunks_mut().0.iter_mut().enumerate() {
        let few = |from: usize| {
            // With fewer than eight bytes, long parts of data that has few different strings get no mark.
            let add = |hash: u16, at: usize| (hash ^ words[at][i]).wrapping_mul(0xe995);
            let hash = add(add(add(add(0, from), from + 2), from + 4), from + 6);
            u16::from(hash >> (16 - RATE) == 0)
        };
        // A run of one byte has no mark.
        let differ = words[0][i] ^ words[1][i];
        let (low, high) = (u16::from(differ & 0xff != 0), u16::from(differ >> 8 != 0));
        *marks = (few(0) & low | (few(1) & high) << 8).to_le_bytes();
    }
}
