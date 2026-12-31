//! The parse of the high presets. It compares the ways to write the data by their prices in the model, and takes the
//! cheapest.

#![expect(
    clippy::cast_possible_truncation,
    reason = "a source has fewer than 2^32 bytes, a match fewer than 2^16, and a comparison needs two bytes"
)]

use super::Segment;
use super::coder::{Chunks, Coder, LONGEST, price, slot};
use super::nearest::Nearest;
use crate::finder::{Matches, Trees};
use crate::load;
use crate::price::{BIT, array};
use crate::rows::Rows;
use crate::xz::lzma::{AFTER_LITERAL, LITERAL_STATES, Length, SHORTEST, STATES};
use core::hint::select_unpredictable;
use core::mem::replace;

/// The positions that a path can pass.
const PATH: usize = 1 << 10;
/// The nodes that one step of [`Path::relax`] compares.
const LANES: usize = 8;
/// The nodes that get their first price at once.
const FRESH: usize = 64;
/// The nodes of a path. The start of the path has the node [`LANES`].
const NODES: usize = LANES + PATH + 1 + LONGEST + FRESH;
/// The price of a node before a way reaches it.
const HIGH: u32 = i32::MAX.cast_unsigned();
/// The price of a length that no match has, and of a match of such a length. A literal gives a lower price to each node.
const NO_WAY: u32 = HIGH / 4;
/// The distance of a literal, less one.
const NONE: u32 = u32::MAX;
/// The distances, less one, that have a price of their own. A match of two bytes has one of them.
const NEAR: usize = 128;
/// The slots of the last position of each two bytes.
const PAIRS: usize = 1 << 10;
/// The lengths of a match, from [`LANES`] below zero on, with one step past the longest.
const LENGTHS: usize = LANES + (LONGEST + 1).next_multiple_of(LANES) + LANES;
/// A position of a path looks for a better way only when the next one costs more than this above it.
const MARGIN: u32 = BIT / 2;
/// The bytes between two updates of the prices. They are an eighth of the bytes so far within these limits, because a new
/// model changes fast.
const RENEWAL_MIN: usize = 1 << 8;
const RENEWAL_MAX: usize = 1 << 10;

/// The kinds of a symbol, as places in the prices. The four repeats start at [`REPEAT`].
const LITERAL: usize = 0;
const NEW: usize = 1;
const SHORT: usize = 2;
const REPEAT: usize = 3;
const KINDS: usize = 8;

/// The words that the parse keeps.
pub(super) const WORDS: usize = PAIRS + 16 * (STATES * KINDS + 2 * LENGTHS + 1) + 4 * (64 + NEAR) + 8 * NODES;

/// The prices of all that is not the byte of a literal.
struct Prices<'w> {
    /// The kinds in each state, for the low bits of a position.
    kinds: &'w mut [[[u32; KINDS]; STATES]],
    /// The lengths of a match and of a repeat, for the low bits of a position.
    lengths: [&'w mut [[u32; LENGTHS]]; 2],
    /// The slots and the near distances, after a match of 2, 3, 4, and more bytes.
    slots: &'w mut [[u32; 64]],
    near: &'w mut [[u32; NEAR]],
    align: &'w mut [u32; 16],
}

/// Fills `prices` with those of the symbols of a tree, each more than `base`.
fn tree<const N: usize>(prices: &mut [u32], tree: &[u16; N], base: u32) {
    let mut nodes = [0; N];
    nodes[1] = base;
    for node in 1..N / 2 {
        nodes[2 * node] = nodes[node] + price(tree[node], 0);
        nodes[2 * node + 1] = nodes[node] + price(tree[node], 1);
    }
    for (i, price_of) in prices.iter_mut().enumerate().take(N) {
        let node = (N + i) / 2;
        *price_of = nodes[node] + price(tree[node], i & 1);
    }
}

/// The price of a symbol of `bits` bits in a reverse tree.
fn reverse(tree: &[u16], symbol: usize, bits: usize) -> u32 {
    let (mut node, mut sum) = (1, 0);
    for shift in 0..bits {
        let bit = symbol >> shift & 1;
        sum += price(tree[node], bit);
        node = node << 1 | bit;
    }
    sum
}

fn lengths(prices: &mut [u32; LENGTHS], coder: &Length, position: usize) {
    let [first, second] = coder.choice;
    let (none, prices) = prices.split_at_mut(LANES + SHORTEST);
    none.fill(NO_WAY);
    tree(prices, &coder.low[position], price(first, 0));
    let base = price(first, 1);
    tree(&mut prices[8..], &coder.middle[position], base + price(second, 0));
    tree(&mut prices[16..], &coder.high, base + price(second, 1));
}

impl Prices<'_> {
    #[inline(never)]
    fn renew(&mut self, coder: &Coder) {
        let model = &coder.model;
        for (position, states) in self.kinds.iter_mut().enumerate().take(coder.phase + 1) {
            for (state, kinds) in states.iter_mut().enumerate() {
                let [literal, any] = [0, 1].map(|bit| price(model.is_match[state][position], bit));
                let [new, repeat] = [0, 1].map(|bit| any + price(model.is_rep[state], bit));
                let [first, other] = [0, 1].map(|bit| repeat + price(model.is_rep0[state], bit));
                let [short, long] = [0, 1].map(|bit| first + price(model.is_rep0_long[state][position], bit));
                let [second, other] = [0, 1].map(|bit| other + price(model.is_rep1[state], bit));
                let [third, fourth] = [0, 1].map(|bit| other + price(model.is_rep2[state], bit));
                *kinds = [literal, new, short, long, second, third, fourth, 0];
            }
        }
        for (prices, coder_of) in self.lengths.iter_mut().zip([&model.length, &model.rep_length]) {
            for (position, prices) in prices.iter_mut().enumerate().take(coder.phase + 1) {
                lengths(prices, coder_of, position);
            }
        }
        for (i, price) in self.align.iter_mut().enumerate() {
            *price = reverse(&model.align, i, 4);
        }
        let mut extras = [0; NEAR];
        for (distance, extra) in extras.iter_mut().enumerate().skip(4) {
            let slot = slot(distance as u32);
            let bits = (slot >> 1) - 1;
            let base = (2 | slot & 1) << bits;
            *extra = reverse(&model.special[base - slot..], distance - base, bits);
        }
        for ((slots, near), model) in self.slots.iter_mut().zip(self.near.iter_mut()).zip(&model.slot) {
            tree(slots, model, 0);
            for (distance, (price, extra)) in near.iter_mut().zip(extras).enumerate() {
                *price = slots[slot(distance as u32)] + extra;
            }
            for (slot, price) in slots.iter_mut().enumerate().skip(14) {
                *price += ((slot as u32 >> 1) - 5) * BIT;
            }
        }
    }

    /// The price of a distance, less one, after a match of `length` bytes.
    #[inline(always)]
    fn distance(&self, distance: u32, length: usize) -> u32 {
        let context = length.min(5) - SHORTEST;
        match self.near[context].get(distance as usize) {
            Some(near) => *near,
            None => self.slots[context][slot(distance) % 64] + self.align[distance as usize % 16],
        }
    }
}

/// What the last symbols of a way were: the last four distances, less one, and the state.
#[derive(Clone, Copy)]
struct Before {
    reps: [u32; 4],
    state: usize,
}

impl Before {
    /// After `length` bytes with a `distance`, less one, or with [`NONE`] after a literal.
    #[inline(always)]
    fn after(self, distance: u32, length: usize) -> Self {
        let ([a, b, c, d], literal) = (self.reps, distance == NONE);
        let state = usize::from(AFTER_LITERAL[self.state % STATES]);
        let first = if literal { a } else { distance };
        // No branch tells the cases apart, because the CPU cannot predict it.
        let (is_a, to_b) = (first == a, first == a || first == b);
        let to_c = to_b || first == c;
        let reps = [
            first,
            select_unpredictable(is_a, b, a),
            select_unpredictable(to_b, c, b),
            select_unpredictable(to_c, d, c),
        ];
        let kind = select_unpredictable(to_c || first == d, 1 + usize::from(length == 1), 0);
        let matched = select_unpredictable(self.state < LITERAL_STATES, 7 + kind, 10 + kind.min(1));
        Self {
            reps,
            state: select_unpredictable(literal, state, matched),
        }
    }
}

/// The symbols at one position: for each length, from [`LANES`] below zero on, the distance, less one, and the price of the way
/// to the end of the symbol. Only a literal has no distance.
struct Ways {
    distance: [u32; LENGTHS],
    price: [u32; LENGTHS],
}

impl Ways {
    fn set(&mut self, length: usize, distance: u32, price: u32) {
        (self.distance[LANES + length], self.price[LANES + length]) = (distance, price);
    }

    /// Gives the lengths from `length` to `end` one match, which costs `base` without the price of its length. A few more
    /// lengths get it too.
    #[inline(always)]
    fn put(&mut self, length: usize, end: usize, distance: u32, base: u32, prices: &[u32; LENGTHS]) {
        for at in (LANES + length..=LANES + end).step_by(LANES) {
            self.distance[at..][..LANES].fill(distance);
            for (price, length) in self.price[at..][..LANES].iter_mut().zip(&prices[at..][..LANES]) {
                *price = base.wrapping_add(*length);
            }
        }
    }
}

/// The cheapest way to each position after the start of a path.
struct Path<'w> {
    price: &'w mut [u32; NODES],
    /// The distance, less one, and the length of the last symbol on the way. Above 16 bits, the length has that of a repeat
    /// of the last distance, which follows after one literal.
    distance: &'w mut [u32; NODES],
    length: &'w mut [u32; NODES],
    before: &'w mut [[u32; 5]],
    /// The last node that a way reaches, and the first node without a price.
    end: usize,
    fresh: usize,
}

impl Path<'_> {
    /// Gives the nodes to the one after `to` their first price.
    #[inline(always)]
    fn open(&mut self, to: usize) {
        self.end = self.end.max(to);
        while to + 1 >= self.fresh {
            self.price[self.fresh..][..FRESH].fill(HIGH);
            self.fresh += FRESH;
        }
    }

    fn keep(
        &mut self,
        node: usize,
        Before {
            reps: [a, b, c, d],
            state,
        }: Before,
    ) {
        self.before[node] = [a, b, c, d, state as u32];
    }

    /// What the last symbols on the way to `node` were. The node where the last of them starts has its own.
    #[inline(always)]
    fn reach(&mut self, node: usize) -> Before {
        let (distance, length) = (self.distance[node], self.length[node]);
        let (length, tail) = (length as u16 as usize, length as usize >> 16);
        let [a, b, c, d, state] = self.before[node - length - tail - usize::from(tail > 0)];
        let before = Before {
            reps: [a, b, c, d],
            state: state as usize,
        };
        let mut before = before.after(distance, length);
        // A repeat after a literal.
        before.state = select_unpredictable(tail > 0, 8, before.state);
        self.keep(node, before);
        before
    }

    /// Takes the `ways` of up to `length` bytes at the node `from` where they are the cheapest to their end.
    #[inline(always)]
    fn relax(&mut self, from: usize, length: usize, ways: &Ways) {
        self.open(from + length);
        // The steps of all positions have the same places, so that a load never waits for two stores.
        for to in ((from + 1) / LANES * LANES..=from + length).step_by(LANES) {
            // The first lengths can be below zero.
            let first = (LANES + to).wrapping_sub(from).min(LENGTHS);
            let to = to.min(NODES);
            let (Some(new), Some(distances), Some(price), Some(distance), Some(length)) = (
                ways.price[first..].first_chunk::<LANES>(),
                ways.distance[first..].first_chunk::<LANES>(),
                self.price[to..].first_chunk_mut::<LANES>(),
                self.distance[to..].first_chunk_mut::<LANES>(),
                self.length[to..].first_chunk_mut::<LANES>(),
            ) else {
                return;
            };
            // One loop for each array, signed comparisons, and masks are vector code on each target.
            let old = *price;
            let (mut ends, mut takes) = ([0; LANES], [0; LANES]);
            for i in 0..LANES {
                takes[i] = u32::from(new[i].cast_signed() < old[i].cast_signed()).wrapping_neg();
            }
            for (i, end) in (0..).zip(&mut ends) {
                *end = (first as u32).wrapping_add(i).wrapping_sub(LANES as u32);
            }
            for i in 0..LANES {
                price[i] = new[i] & takes[i] | old[i] & !takes[i];
            }
            for i in 0..LANES {
                distance[i] = distances[i] & takes[i] | distance[i] & !takes[i];
            }
            for i in 0..LANES {
                length[i] = ends[i] & takes[i] | length[i] & !takes[i];
            }
        }
    }

    /// After a match of `length` bytes from the node `from` on, which costs `cost` and leaves the state `after`, takes one
    /// literal and then the same distance again.
    #[inline(always)]
    fn again(
        &mut self,
        (coder, prices, data): (&Coder, &Prices<'_>, &[u8]),
        (from, at, length): (usize, usize, usize),
        distance: u32,
        cost: u32,
        after: usize,
    ) {
        let next = at + length + 1;
        if next + 8 > data.len() {
            return;
        }
        let old = next - distance as usize - 1;
        // SAFETY: both have eight bytes.
        #[expect(unsafe_code, reason = "one comparison proves the loads")]
        let differ = unsafe { load::word(data, old) ^ load::word(data, next) };
        if differ as u16 != 0 {
            return;
        }
        // SAFETY: as above.
        #[expect(unsafe_code, reason = "one comparison proves the loads")]
        let tail = unsafe { load::equal(data, old, next, 2) }.min(LONGEST);
        let to = from + length + 1 + tail;
        if to > LANES + PATH {
            return;
        }
        let (low, state) = (next & coder.phase, usize::from(AFTER_LITERAL[after]));
        let price = cost
            + prices.kinds[(next - 1) & coder.phase][after][LITERAL]
            + coder.literal_price(data, next - 1, after, distance)
            + prices.kinds[low][state][REPEAT]
            + prices.lengths[1][low][LANES + tail];
        self.open(to);
        if price < self.price[to] {
            (self.price[to], self.distance[to], self.length[to]) = (price, distance, (length | tail << 16) as u32);
        }
    }
}

/// The slot of the last position of the first two bytes of `word`.
#[inline(always)]
fn pair(word: u64) -> usize {
    (word as u16 as usize).wrapping_mul(0x9e5) >> 3 & (PAIRS - 1)
}

/// Parses a segment with the matches of trees. With `EVERY`, each position of a path looks for a better way.
pub(super) fn trees<const EVERY: bool>(
    trees: Trees,
    tables: &mut [u32],
    words: &mut [u32],
    segment: &Segment<'_>,
    chunks: &mut Chunks,
    out: &mut [u8],
) -> usize {
    let data = &segment.source[segment.start..];
    let stop = (segment.to - segment.start).min(data.len().saturating_sub(8));
    let mut finder = trees.finder(tables, None, stop);
    optimal::<_, EVERY>(&mut finder, trees.nice as usize, words, segment, chunks, out)
}

/// Parses a segment with the matches of rows. A match of `NICE` bytes ends a path.
pub(super) fn nearest<const SHORT: usize, const LONG: usize, const NICE: usize>(
    rows: Rows,
    tables: &mut [u32],
    words: &mut [u32],
    segment: &Segment<'_>,
    chunks: &mut Chunks,
    out: &mut [u8],
) -> usize {
    let data = &segment.source[segment.start..];
    let Some(mut finder) = Nearest::<SHORT, LONG>::new(&rows, tables, data, segment.from - segment.start) else {
        return segment.from;
    };
    let at = optimal::<_, false>(&mut finder, NICE, words, segment, chunks, out);
    finder.pass(data, at - segment.start);
    at
}

/// Parses the bytes of a segment, and puts them out. Gives the position after the last one, which can be past the segment.
/// The caller gets the last eight bytes of the source.
#[inline(never)]
#[expect(unsafe_code, reason = "one comparison proves the loads at a position")]
fn optimal<F: Matches, const EVERY: bool>(
    finder: &mut F,
    nice: usize,
    mut words: &mut [u32],
    &Segment {
        source,
        start,
        from,
        to,
    }: &Segment<'_>,
    chunks: &mut Chunks,
    out: &mut [u8],
) -> usize {
    let words = &mut words;
    let pairs = array::<PAIRS>(words);
    let mut prices = Prices {
        kinds: array::<{ 16 * STATES * KINDS }>(words)
            .as_chunks_mut()
            .0
            .as_chunks_mut()
            .0,
        lengths: [(); 2].map(|()| array::<{ 16 * LENGTHS }>(words).as_chunks_mut().0),
        slots: array::<256>(words).as_chunks_mut().0,
        near: array::<{ 4 * NEAR }>(words).as_chunks_mut().0,
        align: array(words),
    };
    let mut path = Path {
        price: array(words),
        distance: array(words),
        length: array(words),
        before: array::<{ 5 * NODES }>(words).as_chunks_mut().0,
        end: 0,
        fresh: 0,
    };
    let mut ways = Ways {
        distance: [0; LENGTHS],
        price: [NO_WAY; LENGTHS],
    };
    let data = &source[start..];
    let stop = (to - start).min(data.len().saturating_sub(8));
    let mut at = from - start;
    if at == 0 && stop > 0 {
        chunks.literal(out, source, from);
        at = 1;
    }
    pairs.fill(0);
    for at in at.saturating_sub(NEAR)..at.min(stop) {
        // SAFETY: more than eight bytes are left at each position before `stop`.
        pairs[pair(unsafe { load::word(data, at) })] = at as u32;
    }
    let mut renewal = 0;
    while at < stop {
        if at >= renewal {
            prices.renew(&chunks.coder);
            renewal = at + (at / 8).clamp(RENEWAL_MIN, RENEWAL_MAX);
        }
        let coder = &chunks.coder;
        let mut here = LANES;
        (path.end, path.fresh) = (LANES, LANES + 1);
        let long = 'path: loop {
            let position = at + here - LANES;
            // All ways meet at the end, so the next path can start there with new prices.
            if here > LANES && here >= path.end.min(LANES + PATH) || position >= stop {
                break None;
            }
            // SAFETY: as above.
            let word = unsafe { load::word(data, position) };
            let near = replace(&mut pairs[pair(word)], position as u32) as usize;
            let (cost, before) = if here == LANES {
                let before = Before {
                    // The history of a repeat can be gone. Another distance is as good here, because the coder knows its own.
                    reps: coder.reps.map(|rep| rep.min(at as u32 - 1)),
                    state: coder.state,
                };
                path.keep(here, before);
                (0, before)
            } else {
                let cost = path.price[here];
                // A symbol from here seldom gives a better way when the next position costs about the same.
                if !EVERY && cost + MARGIN >= path.price[here + 1] {
                    here += 1;
                    continue;
                }
                (cost, path.reach(here))
            };
            let Before { reps, state } = before;
            let (low, rep, tools) = (position & coder.phase, reps[0], (coder, &prices, data));
            let kinds = &prices.kinds[low][state];
            let after = |literal, other| if state < LITERAL_STATES { literal } else { other };
            let literal = cost + kinds[LITERAL] + coder.literal_price(data, position, state, rep);
            ways.set(1, NONE, literal);
            if data[position - rep as usize - 1] != data[position] {
                path.again(tools, (here, position, 0), rep, cost, state);
            } else if cost + kinds[SHORT] < literal {
                ways.set(1, rep, cost + kinds[SHORT]);
            }
            let (mut longest, mut same) = (1, 0u32);
            for (i, rep) in reps.into_iter().enumerate() {
                // SAFETY: a repeat is at most the position less one.
                let old = unsafe { load::word(data, position - rep as usize - 1) };
                same |= u32::from((old ^ word) as u16 == 0) << i;
            }
            while same != 0 {
                let i = same.trailing_zeros() as usize;
                same &= same - 1;
                let rep = reps[i];
                // SAFETY: as above.
                let length = unsafe { load::equal(data, position - rep as usize - 1, position, 2) };
                if length > longest {
                    if length >= nice {
                        break 'path Some((rep, length));
                    }
                    ways.put(
                        longest + 1,
                        length,
                        rep,
                        cost + kinds[REPEAT + i],
                        &prices.lengths[1][low],
                    );
                    path.again(
                        tools,
                        (here, position, length),
                        rep,
                        ways.price[LANES + length],
                        after(8, 11),
                    );
                    longest = length;
                }
            }
            let (base, lengths) = (cost + kinds[NEW], &prices.lengths[0][low]);
            let price = |distance, length| base + prices.distance(distance, length) + lengths[LANES + length];
            let is_near = longest < 2 && near > 0 && position - near <= NEAR;
            if is_near && data[near..][..2] == data[position..][..2] {
                let distance = (position - near - 1) as u32;
                ways.set(2, distance, price(distance, 2));
                longest = 2;
            }
            for found in finder.matches(data, position) {
                let mut length = found.length as usize;
                if length > longest {
                    let distance = found.distance - 1;
                    if length >= nice {
                        let old = position - found.distance as usize;
                        // SAFETY: as above.
                        length = unsafe { load::equal(data, old, position, 3) };
                        break 'path Some((distance, length));
                    }
                    ways.put(
                        longest + 1,
                        length,
                        distance,
                        base + prices.distance(distance, LONGEST),
                        lengths,
                    );
                    for short in longest + 1..5.min(length + 1) {
                        ways.price[LANES + short] = price(distance, short);
                    }
                    path.again(
                        tools,
                        (here, position, length),
                        distance,
                        ways.price[LANES + length],
                        after(7, 10),
                    );
                    longest = length;
                }
            }
            if longest == 1 && here == LANES && path.end == LANES {
                break Some((ways.distance[LANES + 1], 1));
            }
            ways.put(longest + 1, longest + 1, NONE, NO_WAY, &[0; LENGTHS]);
            path.relax(here, longest, &ways);
            here += 1;
        };
        // Put the symbols of the way in the last nodes, in order.
        let (mut first, mut back) = (here + 1, here);
        while back > LANES {
            let (distance, length) = (path.distance[back], path.length[back]);
            let (length, tail) = (length as u16 as usize, length as usize >> 16);
            if tail > 0 {
                first -= 2;
                (path.distance[first + 1], path.length[first + 1]) = (distance, tail as u32);
                (path.distance[first], path.length[first]) = (NONE, 1);
                back -= 1 + tail;
            }
            if length > 0 {
                first -= 1;
                (path.distance[first], path.length[first]) = (distance, length as u32);
                back -= length;
            }
        }
        let symbols = (first..=here).map(|i| (path.distance[i], path.length[i] as usize));
        for (distance, length) in symbols.chain(long) {
            if distance == NONE {
                chunks.literal(out, source, start + at);
            } else {
                chunks.matched(out, source, start + at, distance, length);
            }
            at += length;
        }
    }
    start + at
}
