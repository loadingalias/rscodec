//! The search with rows for the parser that compares prices.

use core::mem::replace;

use crate::finder::{Match, Matches};
use crate::load;
use crate::rows::{AHEAD, Hash, Look, Rows, Tables, hits, places};

/// The most matches of [`Nearest`] at a position: one for each length from three to eight, and those of the long key.
const MATCHES: usize = 6 + 16;

/// The search for a parser that compares prices. It gives the nearest match of each length.
pub(super) struct Nearest<'s, const SHORT: usize, const LONG: usize> {
    tables: Tables<'s, SHORT, LONG>,
    /// The last position of each three bytes, and the hash that finds it.
    thirds: &'s mut [u32],
    third: Hash,
    /// The first position that is not in the tables.
    next: usize,
    found: [Match; MATCHES],
}

impl<'s, const SHORT: usize, const LONG: usize> Nearest<'s, SHORT, LONG> {
    /// The search in `data`, whose positions from `next` on are not in the tables. `None` when no position has eight bytes.
    pub(super) fn new(rows: &Rows, slots: &'s mut [u32], data: &[u8], next: usize) -> Option<Self> {
        let (thirds, slots) = slots.split_at_mut(rows.thirds);
        Some(Self {
            tables: Tables::new::<false>(rows, slots, None, data)?,
            third: Hash::new(thirds.len(), 2, 3, rows.first()),
            thirds,
            next,
            found: [Match::default(); MATCHES],
        })
    }

    /// Puts the positions before `at` in the tables, as far as they have eight bytes.
    #[inline(always)]
    pub(super) fn pass(&mut self, data: &[u8], at: usize) {
        while self.next < at.min(self.tables.last + 1) {
            // SAFETY: the position is at most `last`.
            #[expect(unsafe_code, reason = "one comparison proves the position")]
            let look = unsafe { self.tables.look::<true>(data, self.next, self.next + AHEAD) };
            self.enter(look, self.tables.here(self.next));
        }
    }

    /// Puts the next position in the tables. Gives the last place of its first three bytes.
    #[inline(always)]
    fn enter(&mut self, look: Look, here: u32) -> u32 {
        self.tables.enter::<true>(look, here);
        self.next += 1;
        let third = self.third.look(look.word);
        replace(&mut self.thirds[third.short], third.base.wrapping_add(here)).wrapping_sub(third.base)
    }
}

impl<const SHORT: usize, const LONG: usize> Matches for Nearest<'_, SHORT, LONG> {
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the data has at most 2^24 bytes")]
    #[expect(
        unsafe_code,
        reason = "each position is at most `last`, and each place is before its position"
    )]
    fn matches(&mut self, data: &[u8], at: usize) -> &[Match] {
        self.pass(data, at);
        if at > self.tables.last {
            return &[];
        }
        // SAFETY: the position is at most `last`.
        let look = unsafe { self.tables.look::<true>(data, at, at + AHEAD) };
        let (start, here) = (self.tables.start, self.tables.here(at));
        let (shorts, longs) = self.tables.places::<true>(look, here);
        let third = self.enter(look, here);
        let old = hits(&longs, here);
        // A place of the short key that is not after the last one of the long key gives nothing more.
        let floor = longs.get(old.trailing_zeros() as usize).map_or(0, |place| place + 1);
        let (mut longest, mut count) = (2, 0);
        let mut take = |place: u32, length: u32| {
            // A branch would cost more, because the CPU cannot predict it.
            self.found[count % MATCHES] = Match {
                length,
                distance: here.wrapping_sub(place),
            };
            count += usize::from(length > longest);
            longest = longest.max(length);
        };
        // SAFETY: each caller gives a place before `here`.
        let differ = |place: u32| unsafe { load::word(data, start.wrapping_add(place as usize)) } ^ look.word;
        if third < here && third >= floor {
            take(third, differ(third).trailing_zeros() / 8);
        }
        let mut places = hits(&places(&shorts, floor), here.wrapping_sub(floor));
        while let Some(&place) = shorts.get(places.trailing_zeros() as usize) {
            places &= places.wrapping_sub(1);
            take(place, differ(place).trailing_zeros() / 8);
        }
        let mut places = old;
        while let Some(&place) = longs.get(places.trailing_zeros() as usize) {
            places &= places.wrapping_sub(1);
            if differ(place) == 0 {
                // SAFETY: the place is before `here`, and eight bytes are equal.
                take(
                    place,
                    unsafe { load::equal(data, start.wrapping_add(place as usize), at, 8) } as u32,
                );
            }
        }
        &self.found[..count]
    }
}
