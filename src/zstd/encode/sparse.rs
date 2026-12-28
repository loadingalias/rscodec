//! Long-distance matching. A sparse table of the whole window finds the long repeats that the tables of a level have lost.

use super::lazy::{Entries, Table};
use super::parse::{HASH, equal};
use crate::cache::prefetch;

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
    table: Table<&'s mut [[u32; WAYS]], WAYS, TAG>,
    /// The position of the first byte of the data in the frame.
    base: usize,
    /// The next position to look at, and the marks from there on: a byte for each position.
    at: usize,
    marks: u128,
    /// The next positions that go in the table, and the hash of each key.
    batch: [(usize, u64); BATCH],
    next: usize,
    count: usize,
    /// The last match that [`Self::at`] looked for.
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
            table: Table::new(words.as_chunks_mut().0, 8),
            base,
            at: from.saturating_sub(STEP + KEY - 2),
            marks: 0,
            batch: [(0, 0); BATCH],
            next: 0,
            count: 0,
            found: Some((0, 0, 0)),
        }
    }

    /// The positions before `at` that have the tag of the key there.
    #[expect(clippy::cast_possible_truncation, reason = "an entry has the low bits of a position")]
    fn same(&self, at: usize, (entries, tag): Entries<WAYS>) -> impl Iterator<Item = usize> + use<> {
        let number = self.base.wrapping_add(at) as u32;
        let same = entries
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
                self.marks = marks(bytes);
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
            self.table.prefetch(key);
            self.batch[self.count] = (at, key);
            self.count += 1;
        }
        for &(at, key) in &self.batch[..self.count] {
            for old in self.same(at, self.table.peek(key)) {
                prefetch(&data[old]);
            }
        }
    }

    /// The length and the distance of the match at `at`, which grows from call to call.
    pub(super) fn at(&mut self, data: &[u8], at: usize) -> Option<(usize, usize)> {
        while let Some((start, length, distance)) = self.found {
            if start + length > at {
                return (start <= at).then(|| (start + length - at, distance));
            }
            self.found = self.next(data, at);
        }
        None
    }

    /// The next match that starts at `from` or later.
    #[expect(clippy::cast_possible_truncation, reason = "an entry has the low bits of a position")]
    pub(super) fn next(&mut self, data: &[u8], from: usize) -> Option<Far> {
        loop {
            if self.next == self.count {
                self.fill(data);
            }
            let &(at, key) = self.batch[..self.count].get(self.next)?;
            self.next += 1;
            let number = self.base.wrapping_add(at) as u32;
            let entries = self.table.enter(key, number << TAG >> TAG);
            if at < from {
                continue;
            }
            let mut best = (0, 0, 0);
            for old in self.same(at, entries) {
                let length = equal::<0>(data, old, at);
                if length >= KEY {
                    let before = data[from..at].iter().rev().zip(data[..old].iter().rev());
                    let back = before.take_while(|(a, b)| a == b).count();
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

/// The marks of the first positions of `bytes`, whose keys are all in it. LLVM makes vector code of the loop.
fn marks(bytes: &[u8; STEP + KEY - 1]) -> u128 {
    let mut marks = [0; STEP];
    for (i, mark) in marks.iter_mut().enumerate() {
        let pair = |at: usize| u16::from_le_bytes([bytes[i + at], bytes[i + at + 1]]);
        let hash = pair(0)
            .wrapping_mul(0x9e37)
            .wrapping_add(pair(2).wrapping_mul(0x79b1))
            .wrapping_add(pair(4).wrapping_mul(0x85eb));
        // A run of one byte has no mark.
        *mark = u8::from(hash >> (16 - RATE) == 0) & u8::from(bytes[i] != bytes[i + 1]);
    }
    u128::from_le_bytes(marks)
}
