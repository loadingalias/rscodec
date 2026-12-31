//! The sequences of a block, which a match search fills. Each sequence has literals, and a match after them. The formats of
//! LZ77 share this module, so it knows none of them.

use crate::load;
use core::hint::cold_path;

/// A sequence in two words: the offset value of the format, and the lengths. The literal length is in the low 17
/// bits, because it is below the block maximum. The match length less 3 is in the high 15 bits.
pub(crate) type Sequence = [u32; 2];

pub(crate) const LITERAL_BITS: u32 = 17;

/// The longest match of one sequence.
pub(crate) const MATCH_MAX: usize = (1 << (32 - LITERAL_BITS)) - 1 + 3;

#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a block bounds both lengths")]
pub(crate) const fn sequence(literals: usize, value: u32, length: usize) -> Sequence {
    [value, literals as u32 | (length as u32).wrapping_sub(3) << LITERAL_BITS]
}

/// The bits of the literal length.
pub(crate) const LITERALS: u32 = (1 << LITERAL_BITS) - 1;

/// A last distance that is not known. It is longer than each window, so no match has it.
pub(crate) const UNKNOWN: usize = u32::MAX as usize;

/// The most bytes before a match that it takes from earlier ones. It bounds the bytes that each match compares again.
pub(crate) const REPLACED_MAX: usize = 1 << 10;

/// The sequences and the literals of one block, in the lent workspace.
pub(crate) struct Store<'a> {
    pub(crate) sequences: &'a mut [Sequence],
    pub(crate) literals: &'a mut [u8],
    pub(crate) count: usize,
    pub(crate) filled: usize,
    /// [`REPLACED_MAX`], or 0 to keep each match.
    pub(crate) replaced_max: usize,
}

impl<'a> Store<'a> {
    pub(crate) const fn new(sequences: &'a mut [Sequence], literals: &'a mut [u8]) -> Self {
        Self {
            sequences,
            literals,
            count: 0,
            filled: 0,
            replaced_max: REPLACED_MAX,
        }
    }

    /// The sequences and the literals of `block`. Without a sequence, the literals are the block, which the search does not copy.
    #[cfg(feature = "zstd")]
    pub(crate) fn parts<'s>(&'s self, block: &'s [u8]) -> (&'s [Sequence], &'s [u8]) {
        let literals = if self.count == 0 {
            block
        } else {
            &self.literals[..self.filled]
        };
        (&self.sequences[..self.count], literals)
    }

    pub(crate) const fn full(&self) -> bool {
        self.count == self.sequences.len()
    }

    /// Adds literals. A store without a buffer only counts them.
    pub(crate) fn literals(&mut self, literals: &[u8]) {
        let end = self.filled + literals.len();
        if !self.literals.is_empty() {
            self.literals[self.filled..end].copy_from_slice(literals);
        }
        self.filled = end;
    }

    /// Adds the sequence of the `literals` bytes of `data` at `from`, and of a match of `length` bytes after them.
    #[inline(always)]
    pub(crate) fn push(&mut self, data: &[u8], from: usize, literals: usize, value: u32, length: usize) {
        let to = self.literals.get_mut(self.filled..);
        match (
            data[from..].first_chunk::<64>(),
            to.and_then(|to| to.first_chunk_mut::<64>()),
        ) {
            (Some(from), Some(to)) if literals <= 64 => {
                *to = *from;
                self.filled += literals;
            }
            _ => self.literals(&data[from..from + literals]),
        }
        self.sequences[self.count] = sequence(literals, value, length);
        self.count += 1;
    }

    /// The bytes of the last match, or 0 without one.
    #[inline(always)]
    pub(crate) fn matched(&self) -> usize {
        self.sequences[..self.count]
            .last()
            .map_or(0, |[_, both]| (both >> LITERAL_BITS) as usize + 3)
    }

    /// Drops the last sequences whose matches lie in the match from `start` to `end`, whose source is `distance` before it:
    /// one sequence takes fewer bits than two. All bytes from the end of the last match, `anchor`, to `end` are equal to
    /// the source. Takes the last distances. Gives them, the new `anchor`, the start of the match, and its offset value.
    #[inline(never)]
    #[expect(unsafe_code, reason = "the caller gives a match")]
    pub(crate) fn absorb(
        &mut self,
        data: &[u8],
        mut last: [usize; 3],
        mut anchor: usize,
        mut start: usize,
        end: usize,
        distance: usize,
    ) -> ([usize; 3], usize, usize, u32) {
        let most = self
            .replaced_max
            .min(MATCH_MAX.saturating_sub(end - anchor))
            .min(anchor);
        // SAFETY: the source is before `anchor`, which is in the data and has `most` bytes before it.
        let first = anchor - unsafe { load::before(data, anchor.saturating_sub(distance), anchor, most) };
        while let Some(&[value, both]) = self.sequences[..self.count].last() {
            let (literals, prior) = ((both & LITERALS) as usize, anchor - self.matched());
            if first > prior {
                break;
            }
            self.count -= 1;
            self.filled -= literals;
            anchor = prior - literals;
            start = first.max(anchor);
            // The distances before the sequence. One that it dropped is not known.
            let [a, b, c] = last;
            last = match value + u32::from(literals == 0) {
                1 => [a, b, c],
                2 => [b, a, c],
                3 => [b, c, a],
                _ => [b, c, UNKNOWN],
            };
        }
        (last, anchor, start, value_of(&last, distance, start == anchor))
    }
}

/// The offset value of a match of `distance` after the `last` distances. The match is `bare` without a literal before it.
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
pub(crate) fn value_of(last: &[usize; 3], distance: usize, bare: bool) -> u32 {
    match last.iter().position(|&last| last == distance) {
        Some(i) if !bare => i as u32 + 1,
        Some(i @ 1..) => i as u32,
        _ => distance as u32 + 3,
    }
}

/// The start of the match at `new` with the equal bytes before it, of which `least` stay literals, and whether to
/// [absorb](Store::absorb) the last match, from `prior` to `anchor`. The new match has all of it almost always when it has
/// its last byte and its first word. One comparison tells both, because a branch for each is often wrong.
///
/// # Safety
///
/// `prior` is at most `anchor`, which is at most `new`. `distance` is at most `new`, and `data` has a word at `new`.
#[inline(always)]
#[expect(unsafe_code, reason = "a check for each load costs a fifth of a search")]
pub(crate) unsafe fn extend(
    data: &[u8],
    new: usize,
    distance: usize,
    [prior, anchor]: [usize; 2],
    least: usize,
) -> (usize, bool) {
    let bare = new.wrapping_sub(anchor);
    // SAFETY: the caller proves the places, and a byte is before `anchor` when `prior` is.
    let (back, differ) = unsafe {
        (
            load::before(
                data,
                new.wrapping_sub(distance),
                new,
                bare.wrapping_add(usize::from(prior < anchor)),
            ),
            load::word(data, prior) ^ load::word(data, prior.saturating_sub(distance)),
        )
    };
    let start = new.wrapping_sub(back.min(bare.wrapping_sub(least)));
    (start, differ ^ back.wrapping_sub(bare) as u64 == 1)
}

/// The last three distances after a match with the offset `value`, which is `bare` without a literal before it.
#[inline(always)]
pub(crate) const fn next([a, b, c]: [u32; 3], value: u32, bare: bool) -> [u32; 3] {
    match value + bare as u32 {
        _ if value > 3 => [value - 3, a, b],
        1 => [a, b, c],
        2 => [b, a, c],
        3 => [c, a, b],
        _ => [a.wrapping_sub(1), a, b],
    }
}

/// The start and the end of the bytes of a match that one sequence holds. The tables can have each position before `past`. A
/// search there would find its own position, so the sequence ends at `past` or later.
#[inline(always)]
pub(crate) fn fit(start: usize, end: usize, past: impl FnOnce() -> usize) -> (usize, usize) {
    if end.wrapping_sub(start) <= MATCH_MAX {
        return (start, end);
    }
    cold_path();
    let start = start.max(past().saturating_sub(MATCH_MAX));
    (start, start + MATCH_MAX)
}
