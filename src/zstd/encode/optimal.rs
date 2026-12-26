//! The parse of levels 13 to 22. It compares the ways to write the data by their prices in bits, and takes the cheapest.
//! A price comes from the counts of the data before it.

use core::iter::repeat;

use super::parse::{Known, Search, Store, equal};
use super::sequences::{LL_EXTRA, MATCH_MAX, ML_EXTRA, literal_code, match_code, offset_code};
use super::sparse::Sparse;
use crate::finder::{Finder, MATCHES, Match, Trees};

/// The positions that a path can pass.
const PATH: usize = 1 << 12;
/// The match lengths that a path prices. A longer match ends the path.
const LENGTHS: usize = 1 << 10;
/// The counts of the codes of the literal lengths, the match lengths, and the offsets, and of the literals.
const COUNTS: [usize; 4] = [36, 53, 32, 256];
/// The words of the counts, which come first. The tables of a formatted dictionary give them.
pub(super) const COUNT_WORDS: usize = sum(&COUNTS);
/// The prices of the literal length codes, the match lengths, the offset codes, and the literals.
const PRICES: [usize; 4] = [36, LENGTHS, 32, 256];
/// The nodes of a path: the price, the offset value, the length, and the state.
const NODES: [usize; 4] = [PATH + 1, PATH + 1, PATH + 1, 4 * (PATH + 1)];
/// The words that the parse keeps before the trees.
pub(super) const WORDS: usize = COUNT_WORDS + sum(&PRICES) + sum(&NODES);
/// The bytes between two updates of the prices. The first one comes earlier.
const RENEWAL: usize = 512;
/// The unit of a price is a fraction of a bit.
pub(super) const BIT: u32 = 256;

const fn sum(parts: &[usize; 4]) -> usize {
    parts[0] + parts[1] + parts[2] + parts[3]
}

/// The base-two logarithm in units of 1/[`BIT`].
pub(super) const fn log2(x: u32) -> u32 {
    let whole = x.ilog2();
    let part = (x << (31 - whole) >> 23) % BIT;
    // The curve is at most 0.086 above the line between two powers of two.
    whole * BIT + part + ((part * (BIT - part) * 88) >> 16)
}

/// Prices each code by its count and its extra bits.
fn price(prices: &mut [u32], counts: &[u32], extras: impl IntoIterator<Item = u8>) {
    // An empty block counts no literal.
    let total = log2(counts.iter().sum::<u32>().max(1));
    for ((price, &count), extra) in prices.iter_mut().zip(counts).zip(extras) {
        *price = total - log2(count.max(1)) + u32::from(extra) * BIT;
    }
}

struct Prices<'s> {
    runs: &'s mut [u32],
    /// The price of each match length from three bytes on.
    lengths: &'s mut [u32],
    offsets: &'s mut [u32],
    literals: &'s mut [u32],
}

impl Prices<'_> {
    fn renew(&mut self, [runs, lengths, offsets, literals]: &[&mut [u32]; 4]) {
        price(self.runs, runs, LL_EXTRA);
        price(self.offsets, offsets, 0..);
        price(self.literals, literals, repeat(0));
        for price in &mut *self.literals {
            // A codeword has at least one bit.
            *price = (*price).max(BIT);
        }
        let mut codes = [0; COUNTS[1]];
        price(&mut codes, lengths, ML_EXTRA);
        let mut rest = &mut *self.lengths;
        for (code, extra) in codes.into_iter().zip(ML_EXTRA) {
            // A code covers a power of two of lengths. A fifth of a bit more for each match gives a decoder fewer
            // sequences, and costs almost no size.
            let lengths = rest.len().min(1 << extra);
            rest.split_off_mut(..lengths).unwrap_or_default().fill(code + BIT / 5);
        }
    }

    #[inline(always)]
    fn run(&self, literals: u32) -> u32 {
        self.runs[literal_code(literals)]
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
    price: &'s mut [u32],
    /// The offset value and the length of the last match on the way. Without a match, the length is 0.
    value: &'s mut [u32],
    length: &'s mut [u32],
    /// The last three distances, and the literals after the last match.
    state: &'s mut [[u32; 4]],
}

impl Path<'_> {
    /// Takes each match at `from` that makes the way to its end cheaper, with each of its lengths. The matches are in the
    /// order of their lengths.
    #[inline(always)]
    fn relax(&mut self, from: usize, matches: &[Match], prices: &Prices<'_>) {
        let base = self.price[from].wrapping_add(prices.runs[0]);
        let mut first = 3;
        for &Match { length, distance } in matches {
            let base = base.wrapping_add(prices.offsets[offset_code(distance)]);
            let more = &prices.lengths[first as usize - 3..=length as usize - 3];
            let to = from + first as usize;
            let nodes = self.price[to..]
                .iter_mut()
                .zip(&mut self.value[to..])
                .zip(&mut self.length[to..]);
            for (length, (((price, value), best), &more)) in (first..).zip(nodes.zip(more)) {
                let new = base.wrapping_add(more);
                let cheaper = new < *price;
                *price = if cheaper { new } else { *price };
                *value = if cheaper { distance } else { *value };
                *best = if cheaper { length } else { *best };
            }
            first = length + 1;
        }
    }
}

/// Where the parse finds its matches.
struct Finders<'s> {
    own: Finder<'s>,
    /// The trees of a dictionary, and room for their matches.
    known: Option<(Known<'s>, [Match; MATCHES])>,
    /// The far matches of a frame with long-distance matching.
    sparse: Option<Sparse<'s>>,
}

/// Writes the matches at `at`, each longer than the one before it, with their offset values as distances: the last
/// distances, the matches of the trees and of a dictionary, and a far match. Gives their count.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn find(
    Finders { own, known, sparse }: &mut Finders<'_>,
    data: &[u8],
    at: usize,
    [a, b, c, run]: [u32; 4],
    matches: &mut [Match; 2 * MATCHES + 4],
) -> usize {
    let word = |at: usize| data[at..].first_chunk().map_or(0, |bytes| u32::from_le_bytes(*bytes));
    let new = word(at);
    let (mut count, mut longest) = (0, 2);
    // Without a literal, the values 1 to 3 give the next distances (RFC 8878, section 3.1.1.5).
    let repeats = if run == 0 { [b, c, a.wrapping_sub(1)] } else { [a, b, c] };
    for (value, distance) in (1..).zip(repeats) {
        let from = at.wrapping_sub(distance as usize);
        if from < at && (word(from) ^ new) << 8 == 0 {
            let length = equal::<3>(data, from, at);
            if length > longest {
                let length = length as u32;
                matches[count] = Match {
                    length,
                    distance: value,
                };
                (count, longest) = (count + 1, length as usize);
            }
        }
    }
    let repeats = count;
    let nice = data.len().wrapping_sub(at + 8).min(own.trees.nice as usize);
    let known = known.as_mut().map_or(&[][..], |(Known { search, slots }, found)| {
        let positions = search.trees.positions;
        Trees { positions, ..own.trees }.look(&slots[WORDS..], data, at, found)
    });
    for &Match { length, distance } in own.matches(data, at).iter().chain(known) {
        if length as usize > longest {
            longest = length as usize;
            matches[count] = Match {
                length,
                distance: distance + 3,
            };
            count += 1;
        }
    }
    // The finder does not compare the rest of a long match.
    if let Some(last) = matches[repeats..count].last_mut()
        && last.length as usize >= nice
    {
        last.length = equal::<3>(data, at + 3 - last.distance as usize, at) as u32;
    }
    if let Some((length, distance)) = sparse.as_mut().and_then(|sparse| sparse.at(data, at))
        && length > matches[..count].last().map_or(2, |last| last.length as usize)
    {
        matches[count] = Match {
            length: length as u32,
            distance: distance as u32 + 3,
        };
        count += 1;
    }
    count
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
    let (words, rest) = slots.split_at_mut(WORDS);
    let (trees, sparse) = rest.split_at_mut(search.trees.words());
    if words[0] == 0
        && let Some(known) = known
    {
        words[..COUNT_WORDS].copy_from_slice(&known.slots[..COUNT_WORDS]);
    }
    let known = known.map(|known| (known, [Match::default(); MATCHES]));
    // The first counts are a guess. A quick parse of the first block gives better ones.
    if search.passes > 1 && words[0] == 0 {
        let quick = Trees {
            depth: 4,
            nice: 32,
            ..search.trees
        };
        let finders = Finders {
            own: quick.finder(trees),
            known,
            sparse: None,
        };
        parse(finders, words, data, from, &mut offsets.clone(), store);
        (store.count, store.filled) = (0, 0);
        Trees::forget(trees);
    }
    let finders = Finders {
        own: search.trees.finder(trees),
        known,
        sparse: (search.sparse > 0).then(|| Sparse::new(&mut sparse[..search.sparse], search.base, from)),
    };
    parse(finders, words, data, from, offsets, store)
}

/// `N` parts of `words`.
fn split<'w, const N: usize>(words: &mut &'w mut [u32], lens: [usize; N]) -> [&'w mut [u32]; N] {
    lens.map(|len| words.split_off_mut(..len).unwrap_or_default())
}

/// The counts at the start of a frame: the mean codes of short texts, binaries, and images, and each byte of the block.
/// The first data of the block soon outweighs them.
fn guess([runs, lengths, offsets, literals]: &mut [&mut [u32]; 4], block: &[u8]) {
    runs.fill(1);
    runs[..7].copy_from_slice(&[8, 9, 3, 3, 3, 2, 2]);
    lengths.fill(1);
    offsets.fill(1);
    offsets[..11].copy_from_slice(&[6, 3, 1, 1, 3, 4, 5, 4, 3, 2, 1]);
    for &byte in block {
        literals[usize::from(byte)] += 1;
    }
    for count in &mut **literals {
        *count = count.div_ceil(256);
    }
}

#[expect(clippy::cast_possible_truncation, reason = "a window has fewer than 2^32 bytes")]
fn parse(
    mut finders: Finders<'_>,
    mut words: &mut [u32],
    data: &[u8],
    from: usize,
    offsets: &mut [usize; 3],
    store: &mut Store<'_>,
) -> usize {
    let mut counts = split(&mut words, COUNTS);
    let [runs, lengths, costs, literals] = split(&mut words, PRICES);
    let [price, value, length, state] = split(&mut words, NODES);
    let nice = finders.own.trees.nice as usize;
    let mut prices = Prices {
        runs,
        lengths: &mut lengths[..nice],
        offsets: costs,
        literals,
    };
    let mut path = Path {
        price,
        value,
        length,
        state: state.as_chunks_mut().0,
    };
    if counts[0][0] == 0 {
        guess(&mut counts, &data[from..]);
    } else {
        // The counts of the blocks before weigh as much as a few thousand bytes.
        for (counts, sum_max) in counts.iter_mut().zip([1 << 11, 1 << 11, 1 << 11, 1 << 12]) {
            let shift = (counts.iter().sum::<u32>() / sum_max).max(1).ilog2();
            for count in &mut **counts {
                *count = (*count >> shift) + u32::from(shift > 0);
            }
        }
    }
    prices.renew(&counts);
    let mut renewal = from + RENEWAL / 2;
    let mut last = offsets.map(|distance| distance as u32);
    let mut matches = [Match::default(); 2 * MATCHES + 4];
    let (mut anchor, mut at) = (from, from);
    // The finder has no match for the last eight positions.
    let stop = data.len().saturating_sub(8);
    'paths: while at < stop {
        if anchor >= renewal {
            prices.renew(&counts);
            renewal = anchor + RENEWAL;
        }
        let run = (at - anchor) as u32;
        let state = [last[0], last[1], last[2], run];
        let mut count = find(&mut finders, data, at, state, &mut matches);
        if count == 0 {
            at += 1;
            continue;
        }
        (path.price[0], path.length[0], path.state[0]) = (prices.run(run), 0, state);
        // A path ends where no match goes past, or with a long match.
        let (mut here, mut end) = (0, 0);
        let long = loop {
            if let Some(&longest) = matches[..count].last() {
                let to = here + longest.length as usize;
                if longest.length as usize >= nice || to > PATH {
                    break Some(longest);
                }
                if to > end {
                    path.price[end + 1..=to].fill(u32::MAX);
                    end = to;
                }
                path.relax(here, &matches[..count], &prices);
            }
            here += 1;
            // The cheapest way here ends with a literal or with a match.
            let [a, b, c, run] = path.state[here - 1];
            let price = path.price[here - 1]
                .wrapping_add(prices.literals[usize::from(data[at + here - 1])])
                .wrapping_add(prices.run(run + 1))
                .wrapping_sub(prices.run(run));
            path.state[here] = if price <= path.price[here] {
                path.price[here] = price;
                path.value[here] = path.value[here - 1];
                path.length[here] = path.length[here - 1];
                [a, b, c, run + 1]
            } else {
                let [a, b, c, run] = path.state[here - path.length[here] as usize];
                let [a, b, c] = next([a, b, c], path.value[here], run == 0);
                [a, b, c, 0]
            };
            if here == end {
                break None;
            }
            // A match from here saves nothing when the next position is as cheap.
            count = if path.price[here] < path.price[here + 1] && at + here < stop {
                find(&mut finders, data, at + here, path.state[here], &mut matches)
            } else {
                0
            };
        };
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
        let long = long.map(|long| (long.distance, MATCH_MAX.min(long.length as usize), 0));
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
