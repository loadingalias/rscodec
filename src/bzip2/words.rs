//! The walk through a block that has long runs in its last column.
//!
//! In a text that repeats, a few runs of equal bytes hold most rows of the last column. The rows of such a run lead to
//! rows that also come one after the other. So the rows that enter a run at the same time stay together from run to
//! run, until the end of a run divides them. All of them collect the same bytes on their way.
//!
//! The plan follows these rows through the long runs. The bytes of a way become a word. Each row that enters gets the
//! number of its word in place of its byte, and the row where the way ends. One step of the walk then gives up to 15
//! bytes, and it never reads the other rows of the long runs.

use core::{array, hint::cold_path};

use super::{
    block::{BYTE, CODES, word},
    text::{LANES, Segment, Sorted},
};
use crate::{cache::prefetch_at, stream::word_bytes};

/// A long run of the last column: its first row, the row after it, and the entry of the first row.
pub(super) type Strip = [u32; 3];

/// A strip has more rows. Shorter runs give more words than their steps are worth.
pub(super) const STRIP_MIN: usize = 64;

/// The most strips of a block of up to `limit` bytes.
pub(super) const fn strips_max(limit: usize) -> usize {
    1 + limit / STRIP_MIN
}

/// The bytes of a word: the count of its letters, and at the end the letters.
const WORD: usize = 16;

/// The entry of a mark in a strip. A chain meets the mark only if the plan writes another entry.
const DEAD: u32 = u32::MAX;

/// A lane of the walk is one number: the row of its chain, and from this bit on its place in the output.
const PLACE: u32 = 32;

/// The rows for each place of [`Plan::near`].
const NEAR: usize = 256;

/// The rounds between two checks of the room of a lane, and the bytes that a lane can write in them.
const TURNS: usize = 16;
const ROOM: usize = TURNS * (WORD - 1) + WORD;

/// The bytes that a lane takes at one time. With a power of two, all lanes would use the same sets of the cache.
const CHUNK: usize = 4096 + 128;

/// The least part of a block that is in the cycle of the start row. A text that repeats more often takes the plain
/// walk.
const START_MAX: usize = 16;

/// The chunks of a walk. A lane leaves less than `ROOM` bytes of each one, and no lane shares its last one. The chain
/// from the start row gives at most `limit / START_MAX` bytes more than the text has.
pub(super) const fn chunks_max(limit: usize) -> usize {
    LANES + (limit + limit / START_MAX) / (CHUNK - ROOM)
}

/// The bytes of the memory before the bytes of the walk.
pub(super) const WALKED: usize = CODES * (8 + WORD);

/// The words of the memory.
pub(super) const fn memory_words(limit: usize) -> usize {
    (WALKED + ROOM + chunks_max(limit) * CHUNK) / 4
}

/// The strips of a block of up to `limit` bytes, at the end of the memory.
pub(super) fn strips(memory: &[u32], limit: usize, count: usize) -> &[Strip] {
    &memory[memory.len() - 3 * strips_max(limit)..].as_chunks().0[..count]
}

/// Writes the entries of the rows of each strip.
pub(super) fn write(rows: &mut [u32], strips: &[Strip]) {
    for &[first, end, entry] in strips {
        for (row, entry) in rows[first as usize..end as usize]
            .iter_mut()
            .zip(entry..entry + (end - first))
        {
            *row = entry;
        }
    }
}

/// Rows that stay together, and their way so far.
#[derive(Clone, Copy)]
struct Part {
    /// The first of the rows.
    from: u32,
    /// The place of this row now.
    at: u32,
    len: u32,
    /// The letters so far. The first one is the highest.
    letters: u32,
    word: u128,
}

impl Part {
    const fn new(from: u32, len: u32) -> Self {
        Self {
            from,
            at: from,
            len,
            letters: 0,
            word: 0,
        }
    }
}

struct Plan<'w> {
    rows: &'w mut [u32],
    strips: &'w [Strip],
    /// For each `NEAR` rows, the first strip that ends after the first of them.
    near: &'w mut [u32],
    words: &'w mut [[u8; WORD]; CODES],
    steps: &'w mut [Step; CODES],
    /// The count of the words.
    len: usize,
}

impl Plan<'_> {
    /// Replaces the entries of the rows that enter the strips. Gives `None` if they need too many words.
    fn make(&mut self, start: u32, gap: usize) -> Option<()> {
        let mut strip = 0;
        for (row, near) in (0..=word(self.rows.len())).step_by(NEAR).zip(&mut *self.near) {
            while self.strips.get(strip).is_some_and(|&[_, end, _]| end <= row) {
                strip += 1;
            }
            *near = word(strip);
        }
        let mut parts = [Part::new(0, 0); 64];
        self.follow(start, start + 1, &mut parts)?;
        // After the way of the start row: all other ways can jump over a mark in it, and the walk then never comes back to it.
        for &[first, end, _] in self.strips {
            for mark in ((first as usize).next_multiple_of(gap)..end as usize).step_by(gap) {
                self.rows[mark] = DEAD;
            }
        }
        // The rows between the images of two strips come from outside.
        let firsts: [u32; 256] = array::from_fn(|byte| self.steps[byte][0].wrapping_add(word(byte) << BYTE));
        let mut ends = firsts;
        for &[first, end, entry] in self.strips {
            let byte = (entry >> BYTE) as usize;
            let to = entry.wrapping_add(self.steps[byte][0]);
            self.follow(ends[byte], to, &mut parts)?;
            ends[byte] = to + (end - first);
        }
        for (&end, &next) in ends.iter().zip(firsts[1..].iter().chain([&word(self.rows.len())])) {
            self.follow(end, next, &mut parts)?;
        }
        // A text that repeats has several cycles. The one from the start row must meet a mark with an entry.
        let (mut entry, mut left) = (self.rows[start as usize], self.rows.len() / START_MAX);
        while entry != DEAD {
            let code = (entry >> BYTE) as usize;
            left = left.checked_sub(usize::from(self.words[code][0]))?;
            let row = entry.wrapping_add(self.steps[code][0]) as usize;
            entry = self.rows[row];
            if entry != DEAD && row.is_multiple_of(gap) {
                return Some(());
            }
        }
        None
    }

    /// Follows the rows from `from` to `end` as long as they are in strips.
    fn follow(&mut self, from: u32, end: u32, parts: &mut [Part; 64]) -> Option<()> {
        parts[0] = Part::new(from, end - from);
        let mut open = usize::from(from < end);
        while open > 0 {
            open -= 1;
            let mut part = parts[open];
            loop {
                let near = self.near[part.at as usize / NEAR] as usize;
                let strip = self.strips[near..].iter().find(|&&[_, end, _]| part.at < end);
                let (edge, strip) = match strip {
                    Some(&[first, ..]) if part.at < first => (first, None),
                    Some(strip) => (strip[1], Some(strip)),
                    None => (u32::MAX, None),
                };
                if strip.is_some() && part.letters as usize == WORD - 1 {
                    self.add(&part)?;
                    part = Part::new(part.at, part.len);
                }
                let len = edge - part.at;
                if part.len > len {
                    *parts.get_mut(open)? = Part {
                        from: part.from + len,
                        at: edge,
                        len: part.len - len,
                        ..part
                    };
                    open += 1;
                    part.len = len;
                }
                let Some(&[first, _, entry]) = strip else {
                    break;
                };
                let [byte, ..] = (entry >> BYTE).to_le_bytes();
                part.letters += 1;
                part.word = part.word << 8 | u128::from(byte);
                part.at = entry.wrapping_add(self.steps[usize::from(byte)][0]) + (part.at - first);
            }
            if part.letters != 0 {
                self.add(&part)?;
            }
        }
        Some(())
    }

    /// Adds a word, and writes the entries of its rows.
    fn add(&mut self, part: &Part) -> Option<()> {
        if self.len > 256 + self.rows.len() / 256 {
            return None;
        }
        let entry = (word(self.len) << BYTE) + part.at;
        let entries = entry..entry + part.len;
        self.words[self.len] = (part.word << (128 - 8 * part.letters) | u128::from(part.letters)).to_le_bytes();
        self.steps[self.len] = step(word(self.len), 0, part.letters);
        self.len += 1;
        for (row, entry) in self.rows[part.from as usize..][..part.len as usize]
            .iter_mut()
            .zip(entries)
        {
            *row = entry;
        }
        Some(())
    }
}

/// Walks through a block with its strips. The segments then hold the text. Gives `false` if the strips have too few
/// rows, or if the plan refuses them.
pub(super) fn walk(
    block: &mut Sorted<'_>,
    gap: usize,
    strips: usize,
    limit: usize,
    segments: &mut [Segment],
    memory: &mut [u32],
) -> bool {
    let (steps, memory) = memory.split_at_mut(2 * CODES);
    let (words, walked) = memory.split_at_mut(CODES * WORD / 4);
    let strips = self::strips(walked, limit, strips);
    let held: usize = strips.iter().map(|&[first, end, _]| (end - first) as usize).sum();
    if 5 * held < 2 * block.rows.len() {
        return false;
    }
    let words = &mut word_bytes(words).as_chunks_mut().0.as_chunks_mut().0[0];
    let steps = &mut steps.as_chunks_mut().0.as_chunks_mut().0[0];
    for (byte, word) in (0..=u8::MAX).zip(&mut *words) {
        *word = [0; WORD];
        word[0] = 1;
        word[WORD - 1] = byte;
    }
    for ((step, &base), code) in steps.iter_mut().zip(block.bases).zip(0..) {
        *step = self::step(code, base.wrapping_add(code << BYTE), 1);
    }
    let mut plan = Plan {
        rows: &mut *block.rows,
        strips,
        near: segments.as_flattened_mut(),
        words: &mut *words,
        steps: &mut *steps,
        len: 256,
    };
    if plan.make(word(block.start), gap).is_none() {
        return false;
    }
    walk_lanes(block.rows, words, steps, block.start, gap, segments, word_bytes(walked));
    true
}

/// The number that moves a lane by an entry with a code, in two halves, the low one first. Its sum with the entry takes
/// the code out and gives the next row, and the place in the output goes down by the letters of the code.
type Step = [u32; 2];

/// The step for a code whose entries have the rows from `first` on.
const fn step(code: u32, first: u32, letters: u32) -> Step {
    let step = (first as u64)
        .wrapping_sub((code as u64) << BYTE)
        .wrapping_sub((letters as u64) << PLACE);
    [low(step), low(step >> PLACE)]
}

/// The low half of a step or of a lane. In a lane, it is a row.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "the high half is apart")]
const fn low(number: u64) -> u32 {
    number as u32
}

/// The place in the output of a lane.
#[inline(always)]
const fn place(lane: u64) -> usize {
    low(lane >> PLACE) as usize
}

/// Follows a chain from the start row and from each mark with an entry, up to the next one. A round gives one word of
/// each chain.
#[inline(never)]
fn walk_lanes(
    rows: &[u32],
    words: &[[u8; WORD]; CODES],
    steps: &[Step; CODES],
    start: usize,
    gap: usize,
    segments: &mut [Segment],
    walked: &mut [u8],
) {
    const NONE: usize = usize::MAX;
    let mut marks = (0..rows.len()).step_by(gap).filter(|&row| rows[row] != DEAD);
    let mut extra = 1 + rows.len().div_ceil(gap);
    let mut lanes = [start as u64; LANES];
    let mut held = [NONE; LANES];
    held[0] = 0;
    let mut open = 1;
    for (lane, held) in lanes.iter_mut().zip(&mut held).skip(1) {
        if let Some(mark) = marks.next() {
            *lane = mark as u64;
            *held = 1 + mark / gap;
            open += 1;
        }
    }
    let inside = gap as u64 - 1;
    // For each lane, the least place that has room, and the end of its segment.
    let (mut lows, mut tops) = ([1; LANES], [0; LANES]);
    let mut free = ROOM;
    let last = walked.len() - WORD;
    while open > 0 {
        for (lane, state) in lanes.iter_mut().enumerate() {
            let at = place(*state);
            if at >= lows[lane] {
                continue;
            }
            let at = if held[lane] == NONE {
                // The lanes without a chain share the first bytes.
                lows[lane] = ROOM;
                ROOM
            } else {
                segments[held[lane]] = [tops[lane], tops[lane] - at, extra].map(word);
                held[lane] = extra;
                extra += 1;
                lows[lane] = free + ROOM;
                free += CHUNK;
                tops[lane] = free;
                free
            };
            *state = *state & u64::from(u32::MAX) | (at as u64) << PLACE;
        }
        for _ in 0..TURNS {
            macro_rules! steps {
                ($($lane:literal)*) => {$(
                    let state = lanes[$lane];
                    let entry = rows[low(state) as usize];
                    let code = (entry >> BYTE) as usize;
                    let at = place(state).wrapping_sub(WORD);
                    assert!(at <= last);
                    walked[at..at + WORD].copy_from_slice(&words[code]);
                    let [row, letters] = steps[code].map(u64::from);
                    let state = state >> PLACE << PLACE | u64::from(entry);
                    let mut state = state.wrapping_add(row | letters << PLACE);
                    if state & inside == 0 {
                        cold_path();
                        if held[$lane] != NONE {
                            let (mark, at) = (low(state) as usize, place(state));
                            segments[held[$lane]] = [tops[$lane], tops[$lane] - at, 1 + mark / gap].map(word);
                            tops[$lane] = at;
                            if let Some(mark) = marks.next() {
                                state = mark as u64 | (at as u64) << PLACE;
                                held[$lane] = 1 + mark / gap;
                            } else {
                                held[$lane] = NONE;
                                lows[$lane] = usize::MAX;
                                open -= 1;
                            }
                        }
                    }
                    lanes[$lane] = state;
                    prefetch_at(rows, low(state) as usize);
                )*};
            }
            steps!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);
        }
    }
}
