//! The parse of levels 13 to 22. It compares the ways to write the data by their prices in bits, and takes the cheapest.
//! A price comes from the counts of the data before it.

use core::iter::repeat;

use super::parse::{Known, Search, Store, equal, pair};
use super::sequences::{LL_EXTRA, MATCH_MAX, ML_EXTRA, literal_code, match_code, offset_code};
use super::sparse::Sparse;
use super::split::Counts;
use crate::finder::{MATCHES, Match, Trees};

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
        let mut top = length;
        loop {
            // This step has the last lengths up to `top`. For a short match, some are below zero.
            let first = top.wrapping_sub(LANES - 1);
            let (own, to) = (MATCHED + 1 + top, from.wrapping_add(first));
            if own > PRICES - LANES || to > NODES - LANES {
                return;
            }
            let (Some(prices), Some(price), Some(values), Some(lengths)) = (
                prices.0[own..].first_chunk::<LANES>(),
                self.price[to..].first_chunk_mut::<LANES>(),
                self.value[to..].first_chunk_mut::<LANES>(),
                self.length[to..].first_chunk_mut::<LANES>(),
            ) else {
                return;
            };
            // One loop for each array, and signed comparisons, are vector code on each target.
            let old = *price;
            let (mut new, mut takes, mut any) = ([0; LANES], [0; LANES], 0);
            for i in 0..LANES {
                new[i] = base.wrapping_add(prices[i]);
            }
            for i in 0..LANES {
                takes[i] = u32::from(new[i].cast_signed() < old[i].cast_signed()).wrapping_neg();
                any |= takes[i];
            }
            for i in 0..LANES {
                price[i] = new[i].cast_signed().min(old[i].cast_signed()).cast_unsigned();
            }
            for i in 0..LANES {
                values[i] = value & takes[i] | values[i] & !takes[i];
            }
            for i in 0..LANES {
                lengths[i] = (first as u32).wrapping_add(i as u32) & takes[i] | lengths[i] & !takes[i];
            }
            if top < least + LANES || any == 0 {
                return;
            }
            top = top.wrapping_sub(LANES);
        }
    }
}

/// The other places where a frame finds matches.
struct More<'s> {
    /// The trees of a dictionary, and their words.
    known: Option<(Trees, &'s [u32])>,
    /// The far matches of a frame with long-distance matching.
    sparse: Option<Sparse<'s>>,
    list: [Match; 2 * MATCHES + 1],
}

impl More<'_> {
    /// Adds the matches at `at` that are longer than those of the own trees.
    #[inline(never)]
    #[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
    fn add(&mut self, own: &[Match], data: &[u8], at: usize) -> &[Match] {
        let mut found = [Match::default(); MATCHES];
        let known = self
            .known
            .map_or(&[][..], |(trees, words)| trees.look(words, data, at, &mut found));
        let far = self.sparse.as_mut().and_then(|sparse| sparse.at(data, at));
        let far = far.map(|(length, distance)| Match {
            length: length as u32,
            distance: distance as u32,
        });
        let (mut count, mut longest) = (0, 0);
        for &one in own.iter().chain(known).chain(&far) {
            if one.length > longest {
                longest = one.length;
                self.list[count] = one;
                count += 1;
            }
        }
        &self.list[..count]
    }
}

/// Gives the first counts of a frame. The first data soon outweighs them.
#[expect(clippy::cast_possible_truncation, reason = "a block has fewer than 2^32 bytes")]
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
    for &byte in block {
        literals[usize::from(byte)] += 1;
    }
    // Together, the bytes weigh as much as eight literals more than one of each.
    let share = (block.len() as u32 / 8).max(1);
    for count in literals {
        *count = count.div_ceil(share);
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

/// Parses from the counts in `slots` on. It is not part of [`optimal`], because the loop needs each register.
#[inline(never)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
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
    let mut finder = search.trees.finder(trees);
    let mut more = More {
        known: known.map(|Known { search: known, slots }| {
            let positions = known.trees.positions;
            (
                Trees {
                    positions,
                    ..search.trees
                },
                &slots[WORDS..],
            )
        }),
        sparse: (search.sparse > 0).then(|| Sparse::new(&mut sparse[..search.sparse], search.base, from)),
        list: [Match::default(); 2 * MATCHES + 1],
    };
    let others = more.known.is_some() || more.sparse.is_some();
    let mut last = offsets.map(|distance| distance as u32);
    let (mut anchor, mut at) = (from, from);
    // The finder has no match for the last eight positions.
    let stop = data.len().saturating_sub(8);
    'paths: while at < stop {
        if anchor >= renewal {
            prices.renew(&counts);
            renewal = anchor + RENEWAL;
        }
        let run = at - anchor;
        let mut state = [last[0], last[1], last[2], run as u32];
        let mut price = prices.0[RUNS + literal_code(run as u32)];
        (path.price[LANES], path.length[LANES], path.state[LANES]) = (price, 0, state);
        // A path ends where no match goes past, or with a long match. The nodes below `fresh` have a price.
        let (mut here, mut end, mut fresh) = (LANES, LANES, LANES + 1);
        let long = 'path: loop {
            let position = at + here - LANES;
            // A match from here saves nothing when the next position is as cheap.
            if (here == LANES || price < path.price[here + 1])
                && position < stop
                && let Some((word, _)) = pair(data, position)
            {
                let base = price.wrapping_add(prices.0[RUNS]);
                let mut longest = 2;
                // Without a literal, the values 1 to 3 give the next distances (RFC 8878, section 3.1.1.5).
                let [a, b, c, run] = state;
                let repeats = if run == 0 { [b, c, a.wrapping_sub(1)] } else { [a, b, c] };
                let again = |distance: u32| {
                    let old = position.wrapping_sub(distance as usize);
                    let old = data.get(old..old.wrapping_add(4)).filter(|_| old < position);
                    let old = old
                        .and_then(|old| old.first_chunk())
                        .map(|old| u32::from_le_bytes(*old));
                    old.is_some_and(|old| (old ^ word as u32) << 8 == 0)
                };
                if again(repeats[0]) | again(repeats[1]) | again(repeats[2]) {
                    for (value, distance) in (1..).zip(repeats) {
                        if !again(distance) {
                            continue;
                        }
                        let length = equal::<3>(data, position - distance as usize, position);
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
                let mut list = finder.matches(data, position);
                if others {
                    list = more.add(list, data, position);
                }
                for &Match { length, distance } in list {
                    let (length, value) = (length as usize, distance.wrapping_add(3));
                    if length > longest {
                        let to = here + length;
                        if length >= nice || to > LANES + PATH {
                            // The finder does not compare the rest of a long match.
                            let length = equal::<3>(data, position - distance as usize, position);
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
                path.price[here] = price;
                path.value[here] = path.value[here - 1];
                path.length[here] = path.length[here - 1];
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
            let (value, length, run) = (path.value[back], path.length[back], path.state[back][3]);
            if length == 0 {
                break run as usize;
            }
            first -= 1;
            (path.value[first], path.length[first], path.price[first]) = (value, length, run);
            back -= (length + run) as usize;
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
