//! The parse of levels 13 to 22. It compares the ways to write the data by their prices in bits, and takes the cheapest.
//! A price comes from the counts of the data before it.

use core::iter::repeat;

use super::parse::{Known, Search, Store};
use super::sequences::{LL_EXTRA, MATCH_MAX, ML_EXTRA, literal_code, match_code, offset_code};
use super::sparse::Sparse;
use super::split::Counts;
use crate::finder::{Finder, Match};
use crate::load;

/// The positions that a path can pass.
const PATH: usize = 1 << 12;
/// The nodes that one step of [`Path::relax`] compares.
const LANES: usize = 8;
/// The nodes that get their first price at once.
const FRESH: usize = 64;
/// The nodes of a path. The start of the path has the node [`LANES`].
const NODES: usize = LANES + PATH + 1 + FRESH;
/// The match lengths that a path prices. A longer match ends the path.
const LENGTHS: usize = 1 << 10;
/// The counts of the codes of the literal lengths, the match lengths, and the offsets, and of the literals.
const COUNTS: [usize; 4] = [36, 53, 32, 256];
/// The words of the counts, which come first. The tables of a formatted dictionary give them.
pub(super) const COUNT_WORDS: usize = COUNTS[0] + COUNTS[1] + COUNTS[2] + COUNTS[3];
/// The words that the parse keeps before the trees.
pub(super) const WORDS: usize = COUNT_WORDS + PRICES + 7 * NODES;
/// What the counts of the first block add to those of a quick parse, for the codes of the literal lengths and of the offsets:
/// the means of short texts, binaries, and images.
const RUN_MEANS: [u32; 11] = [8, 9, 3, 3, 3, 2, 2, 1, 1, 1, 1];
const OFFSET_MEANS: [u32; 11] = [6, 3, 1, 1, 3, 4, 5, 4, 3, 2, 1];
/// The bytes between two updates of the prices. The first one comes earlier.
const RENEWAL: usize = 512;
/// The unit of a price is a fraction of a bit.
pub(super) const BIT: u32 = 256;
/// The price of a node before a way reaches it.
const HIGH: u32 = i32::MAX.cast_unsigned();
/// What the price of a length has more in a step of [`Path::relax`]: before the end of the match nothing, and past it
/// [`HIGH`].
const PAST: [[u32; LANES]; 2] = [[0; LANES], [HIGH; LANES]];

/// The base-two logarithm of 1 to 2^24 in units of 1/[`BIT`]. The bits of a float hold it, up to a curve. Unlike a count
/// of leading zeros, the conversion is one vector instruction on each target, so a loop over counts is vector code.
#[inline(always)]
#[expect(
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "a float holds each number to 2^24"
)]
pub(super) const fn log2(x: u32) -> u32 {
    // The exponent, and the first eight bits of the fraction.
    let line = (x as i32 as f32).to_bits() >> 15;
    let part = line % BIT;
    // The curve is at most 0.086 above the line between two powers of two.
    let curve = (part.wrapping_mul(BIT - part) % (1 << 15)).wrapping_mul(88) >> 16;
    line.wrapping_sub(127 * BIT).wrapping_add(curve)
}

/// Prices each code by its count and its extra bits.
fn price(prices: &mut [u32], counts: &[u32], extras: impl IntoIterator<Item = u8>) {
    // An empty block counts no literal.
    let total = log2(counts.iter().sum::<u32>().max(1));
    for ((price, &count), extra) in prices.iter_mut().zip(counts).zip(extras) {
        let bits = u32::from(extra).wrapping_mul(BIT);
        *price = total.wrapping_sub(log2(count.max(1))).wrapping_add(bits);
    }
}

/// The prices in one array, which takes one register: first the literals, and then these parts.
struct Prices<'s>(&'s mut [u32; PRICES]);
/// The codes of the offsets.
const OFFSETS: usize = 256;
/// What one more literal after fewer than 63 others adds to the price of the literal length.
const STEPS: usize = OFFSETS + COUNTS[2];
/// The codes of the literal lengths.
const RUNS: usize = STEPS + 64;
/// The match lengths, from [`LANES`] below zero on. No match has fewer than three bytes.
const MATCHED: usize = RUNS + COUNTS[0];
const PRICES: usize = MATCHED + LANES + LENGTHS;

impl Prices<'_> {
    fn renew(&mut self, [runs, lengths, offsets, literals]: &[&mut [u32]; 4]) {
        let prices = &mut *self.0;
        price(&mut prices[..OFFSETS], literals, repeat(0));
        for price in &mut prices[..OFFSETS] {
            // A codeword has at least one bit.
            *price = (*price).max(BIT);
        }
        price(&mut prices[OFFSETS..STEPS], offsets, 0..);
        price(&mut prices[RUNS..MATCHED], runs, LL_EXTRA);
        for (i, literals) in (STEPS..).zip(0..63) {
            prices[i] = prices[RUNS + literal_code(literals + 1)].wrapping_sub(prices[RUNS + literal_code(literals)]);
        }
        // A longer run seldom changes its code. But a match that ends such a run saves more than its price tells.
        prices[STEPS + 63] = BIT;
        let mut codes = [0; COUNTS[1]];
        price(&mut codes, lengths, ML_EXTRA);
        let (none, mut rest) = prices[MATCHED..].split_at_mut(LANES + 3);
        none.fill(HIGH / 2);
        for (code, extra) in codes.into_iter().zip(ML_EXTRA) {
            // A code covers a power of two of lengths. A fifth of a bit more for each match gives a decoder fewer
            // sequences, and costs almost no size.
            let lengths = rest.len().min(1 << extra);
            rest.split_off_mut(..lengths).unwrap_or_default().fill(code + BIT / 5);
        }
        // Matches of three bytes spread the offsets, which costs the other matches more than their price tells.
        prices[MATCHED + LANES + 3] += BIT / 4;
    }
}

/// The last three distances after a match with the offset `value`, which is `bare` without a literal before it.
#[inline(always)]
pub(super) const fn next([a, b, c]: [u32; 3], value: u32, bare: bool) -> [u32; 3] {
    match value + bare as u32 {
        _ if value > 3 => [value - 3, a, b],
        1 => [a, b, c],
        2 => [b, a, c],
        3 => [c, a, b],
        _ => [a.wrapping_sub(1), a, b],
    }
}

/// The distances of the values 1 to 3 (RFC 8878, section 3.1.1.5).
#[inline(always)]
const fn repeats([a, b, c, run]: [u32; 4]) -> [u32; 3] {
    if run == 0 { [b, c, a.wrapping_sub(1)] } else { [a, b, c] }
}

/// Whether the first three bytes of `word`, the data at `at`, are also `distance` bytes before it.
///
/// # Safety
///
/// `data` has the word.
#[inline(always)]
#[expect(unsafe_code, reason = "the caller proves the place")]
unsafe fn again(data: &[u8], at: usize, word: u64, distance: u32) -> bool {
    let old = at.wrapping_sub(distance as usize);
    // SAFETY: the caller proves the word at `at`, and `old` is before it.
    old < at && (unsafe { load::word(data, old) } ^ word) << 40 == 0
}

/// The cheapest way to each position after the start of a path.
struct Path<'s> {
    price: &'s mut [u32; NODES],
    /// The offset value and the length of the last match on the way. Without a match, the length is 0.
    value: &'s mut [u32; NODES],
    length: &'s mut [u32; NODES],
    /// The last three distances, and the literals after the last match.
    state: &'s mut [[u32; 4]; NODES],
}

impl Path<'_> {
    /// Gives the nodes from `fresh` to the one after `to` their first price.
    #[inline(always)]
    fn open(&mut self, fresh: &mut usize, to: usize) {
        while to + 1 >= *fresh {
            self.price[*fresh..][..FRESH].fill(HIGH);
            *fresh += FRESH;
        }
    }

    /// Takes the match of `least` to `length` bytes at the node `from` where it makes the way to one of its ends cheaper. It
    /// starts with the longest ends, and stops when it saves nothing.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "a path has fewer than 2^32 nodes")]
    fn relax(&mut self, from: usize, [least, length]: [usize; 2], value: u32, base: u32, prices: &Prices<'_>) {
        // The steps of all matches have the same places, so that a load never waits for two stores.
        let mut to = (from + length) / LANES * LANES;
        loop {
            // The lengths of the last step are also below `least`, and some are below zero.
            let first = to.wrapping_sub(from);
            let (Some(prices), Some(price), Some(values), Some(lengths)) = (
                prices.0[(MATCHED + LANES).wrapping_add(first).min(PRICES)..].first_chunk::<LANES>(),
                self.price[to.min(NODES)..].first_chunk_mut::<LANES>(),
                self.value[to.min(NODES)..].first_chunk_mut::<LANES>(),
                self.length[to.min(NODES)..].first_chunk_mut::<LANES>(),
            ) else {
                return;
            };
            // One loop for each array, signed comparisons, and masks are vector code on each target.
            let old = *price;
            let (mut new, mut ends, mut takes, mut any) = ([0; LANES], [0; LANES], [0; LANES], 0);
            let fits = length.wrapping_sub(first).wrapping_add(1).min(LANES);
            let Some(past) = PAST.as_flattened()[LANES - fits..].first_chunk::<LANES>() else {
                return;
            };
            for i in 0..LANES {
                new[i] = base.wrapping_add(prices[i]) | past[i];
            }
            for i in 0..LANES {
                takes[i] = u32::from(new[i].cast_signed() < old[i].cast_signed()).wrapping_neg();
                any |= takes[i];
            }
            for (i, end) in (0..).zip(&mut ends) {
                *end = (first as u32).wrapping_add(i);
            }
            for i in 0..LANES {
                price[i] = new[i] & takes[i] | old[i] & !takes[i];
            }
            for i in 0..LANES {
                values[i] = value & takes[i] | values[i] & !takes[i];
            }
            for i in 0..LANES {
                lengths[i] = ends[i] & takes[i] | lengths[i] & !takes[i];
            }
            // The first step can have few of the lengths, and tells nothing about the next one.
            if to <= from + least || any == 0 && fits == LANES {
                return;
            }
            to -= LANES;
        }
    }
}

/// Gives the first counts of a frame. The first data soon outweighs them.
fn guess(words: &mut [u32], block: &[u8], mut offsets: [usize; 3], store: &mut Store<'_>) {
    let (mut counts, words) = words.split_at_mut(COUNT_WORDS);
    // A lazy parse of the block, with its tables in the words of the path, gives the literal lengths and the offsets.
    let search = Search::quick(block.len());
    let slots = &mut words[..search.words()];
    slots.fill(0);
    search.parse[0](search, slots, None, block, 0, &mut offsets, store);
    let codes = Counts::of(&store.sequences[..store.count], &[]).codes;
    (store.count, store.filled) = (0, 0);
    let [runs, lengths, distances, literals] = COUNTS.map(|len| counts.split_off_mut(..len).unwrap_or_default());
    for (counts, codes, means) in [(runs, codes[0], RUN_MEANS), (distances, codes[2], OFFSET_MEANS)] {
        for (i, (count, code)) in counts.iter_mut().zip(codes).enumerate() {
            *count = code + means.get(i).unwrap_or(&1);
        }
    }
    // The lengths of a lazy parse are not those of this parse.
    lengths.fill(1);
    literals.fill(0);
    for &byte in block {
        literals[usize::from(byte)] += 1;
    }
    // Together, they weigh as much as 16 to 32 literals, and each one counts at least 1.
    let shift = (block.len() / 16).max(1).ilog2();
    let up = (1 << shift) - 1;
    for count in literals {
        *count = count.wrapping_add(up) >> shift;
    }
}

/// Parses as [`Parse`](super::parse::Parse) states.
pub(super) fn optimal(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    if slots[0] == 0
        && let Some(known) = known
    {
        slots[..COUNT_WORDS].copy_from_slice(&known.slots[..COUNT_WORDS]);
    }
    if slots[0] == 0 {
        guess(&mut slots[..WORDS], &data[from..], *offsets, store);
    }
    parse(search, slots, known, data, from, offsets, store)
}

/// `N` words at the start of `words`.
fn array<'w, const N: usize>(words: &mut &'w mut [u32]) -> &'w mut [u32; N] {
    let part = words.split_off_mut(..N).and_then(|part| part.first_chunk_mut());
    part.expect("the workspace holds the words of the parse")
}

/// The first position from `at` on that has a match, or the last ones of the data. A position without a match starts no path.
#[inline(never)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
#[expect(unsafe_code, reason = "one comparison proves four loads")]
fn skip(data: &[u8], mut at: usize, anchor: usize, [a, b, c]: [u32; 3], finder: &mut Finder<'_>) -> usize {
    while at < data.len().saturating_sub(8) {
        // SAFETY: more than eight bytes are left.
        let word = unsafe { load::word(data, at) };
        let mut repeats = repeats([a, b, c, (at - anchor) as u32]).into_iter();
        // SAFETY: as above.
        if repeats.any(|distance| unsafe { again(data, at, word, distance) })
            || finder.matches(data, at).iter().any(|found| found.length > 0)
        {
            break;
        }
        at += 1;
    }
    at
}

/// Parses from the counts in `slots` on. It is not part of [`optimal`], because the loop needs each register.
#[inline(never)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
#[expect(unsafe_code, reason = "one comparison proves the loads at a position")]
fn parse(
    search: Search,
    slots: &mut [u32],
    known: Option<Known<'_>>,
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let (mut words, rest) = slots.split_at_mut(WORDS);
    let (trees, sparse) = rest.split_at_mut(search.trees.words());
    let mut counts = COUNTS.map(|len| words.split_off_mut(..len).unwrap_or_default());
    // The counts of the blocks before weigh as much as a few thousand bytes.
    for (counts, sum_max) in counts.iter_mut().zip([1 << 11, 1 << 11, 1 << 11, 1 << 12]) {
        let shift = (counts.iter().sum::<u32>() / sum_max).max(1).ilog2();
        for count in &mut **counts {
            *count = (*count >> shift) + u32::from(shift > 0);
        }
    }
    let mut prices = Prices(array(&mut words));
    prices.renew(&counts);
    let mut renewal = from + RENEWAL / 2;
    let mut path = Path {
        price: array(&mut words),
        value: array(&mut words),
        length: array(&mut words),
        state: words
            .as_chunks_mut()
            .0
            .first_chunk_mut()
            .expect("the last words are the states"),
    };
    let nice = search.trees.nice as usize;
    let known = known.map(|known| (known.search.trees.positions, &known.slots[WORDS..]));
    let mut finder = search.trees.finder(trees, known);
    let mut sparse = (search.sparse > 0).then(|| Sparse::new(&mut sparse[..search.sparse], search.base, from));
    let mut last = offsets.map(|distance| distance as u32);
    let (mut anchor, mut at) = (from, from);
    // The finder has no match for the last eight positions.
    let stop = data.len().saturating_sub(8);
    'paths: while at < stop {
        // Only the path looks for a far match.
        if sparse.is_none() {
            at = skip(data, at, anchor, last, &mut finder);
        }
        if anchor >= renewal {
            prices.renew(&counts);
            renewal = anchor + RENEWAL;
        }
        let run = at - anchor;
        let mut state = [last[0], last[1], last[2], run as u32];
        let mut price = prices.0[RUNS + literal_code(run as u32)];
        path.state[LANES] = state;
        // A path ends where no match goes past, or with a long match. The nodes below `fresh` have a price.
        let (mut here, mut end, mut fresh) = (LANES, LANES, LANES + 1);
        let long = 'path: loop {
            let position = at + here - LANES;
            // A match from here saves nothing when the next position is as cheap.
            if (here == LANES || price < path.price[here + 1]) && position < stop {
                let base = price.wrapping_add(prices.0[RUNS]);
                let mut longest = 2;
                let repeats = repeats(state);
                // SAFETY: more than eight bytes are left at each position before `stop`.
                let word = unsafe { load::word(data, position) };
                // SAFETY: as above.
                let again = |distance| unsafe { again(data, position, word, distance) };
                if again(repeats[0]) | again(repeats[1]) | again(repeats[2]) {
                    for (value, distance) in (1..).zip(repeats) {
                        if !again(distance) {
                            continue;
                        }
                        // SAFETY: as above, and `again` proves that the old position is before this one.
                        let length = unsafe { load::equal(data, position - distance as usize, position, 3) };
                        if length > longest {
                            let to = here + length;
                            if length >= nice || to > LANES + PATH {
                                break 'path Some((value, length));
                            }
                            end = end.max(to);
                            path.open(&mut fresh, to);
                            let base = base.wrapping_add(prices.0[OFFSETS + offset_code(value) % 32]);
                            path.relax(here, [longest + 1, length], value, base, &prices);
                            longest = length;
                        }
                    }
                }
                let far = sparse.as_mut().and_then(|sparse| sparse.next(data, position));
                let far = far.filter(|far| far.0 == position).map(|(_, length, distance)| Match {
                    length: length as u32,
                    distance: distance as u32,
                });
                for &Match { length, distance } in finder.matches(data, position).iter().chain(&far) {
                    let (length, value) = (length as usize, distance.wrapping_add(3));
                    if length > longest {
                        let to = here + length;
                        if length >= nice || to > LANES + PATH {
                            // The finder does not compare the rest of a long match.
                            let old = position.wrapping_sub(distance as usize);
                            assert!(old < position);
                            // SAFETY: as above.
                            let length = unsafe { load::equal(data, old, position, 3) };
                            break 'path Some((value, length));
                        }
                        end = end.max(to);
                        path.open(&mut fresh, to);
                        let base = base.wrapping_add(prices.0[OFFSETS + offset_code(value) % 32]);
                        path.relax(here, [longest + 1, length], value, base, &prices);
                        longest = length;
                    }
                }
            }
            if here >= end {
                break None;
            }
            here += 1;
            // The cheapest way here ends with a literal or with a match.
            let run = state[3];
            let literal = price
                .wrapping_add(prices.0[usize::from(data[position])])
                .wrapping_add(prices.0[STEPS + (run as usize).min(63)]);
            price = path.price[here];
            if literal <= price {
                price = literal;
                state[3] = run.wrapping_add(1);
            } else {
                let [a, b, c, run] = path.state[here.wrapping_sub(path.length[here] as usize).min(NODES - 1)];
                let [a, b, c] = next([a, b, c], path.value[here], run == 0);
                state = [a, b, c, 0];
            }
            path.state[here] = state;
        };
        if long.is_none() && here == LANES {
            at += 1;
            continue;
        }
        // Put the matches of the way at the end of the path, in order, each with the literals after it.
        let (mut first, mut back) = (here + 1, here);
        let mut run = loop {
            let run = path.state[back][3] as usize;
            // The literals before the path are also in the first run.
            let Some(end) = back.checked_sub(run).filter(|&end| end > LANES) else {
                break run;
            };
            let (value, length) = (path.value[end], path.length[end]);
            first -= 1;
            (path.value[first], path.length[first], path.price[first]) = (value, length, run as u32);
            back = end - length as usize;
        };
        let way = (first..=here).map(|i| (path.value[i], path.length[i] as usize, path.price[i] as usize));
        let long = long.map(|(value, length)| (value, MATCH_MAX.min(length), 0));
        for (value, length, literals) in way.chain(long) {
            if store.full() {
                break 'paths;
            }
            store.push(data, anchor, run, value, length);
            counts[0][literal_code(run as u32)] += 1;
            counts[1][match_code(length as u32 - 3)] += 1;
            counts[2][offset_code(value)] += 1;
            for &literal in &data[anchor..anchor + run] {
                counts[3][usize::from(literal)] += 2;
            }
            last = next(last, value, run == 0);
            anchor += run + length;
            run = literals;
        }
        at = anchor + run;
    }
    *offsets = last.map(|distance| distance as usize);
    anchor
}
