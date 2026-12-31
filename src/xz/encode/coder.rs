//! The encode side of LZMA2: the range encoder, the symbols of the model, and the chunks that hold them.

use core::hint::{cold_path, select_unpredictable};

use crate::price::{BIT, log2};
use crate::xz::LITERAL_CONTEXT_WORDS;
use crate::xz::lzma::{AFTER_LITERAL, LITERAL_STATES, Length, Model, ONE, SHORTEST, TOP};

/// The longest match of one symbol.
pub(super) const LONGEST: usize = SHORTEST + 271;

/// The price of a zero, for each 1/128 of its probability.
static PRICES: [u32; 128] = {
    let mut prices = [0; 128];
    let mut i = 0;
    while i < 128 {
        prices[i as usize] = 11 * BIT - log2(16 * i + 8);
        i += 1;
    }
    prices
};

/// The price of a bit after the `probability` of a zero.
#[inline(always)]
pub(super) fn price(probability: u16, bit: usize) -> u32 {
    let probability = if bit == 0 { probability } else { ONE - probability };
    PRICES[usize::from(probability >> 4) % 128]
}

/// The range encoder. Its output are the bytes before `at`, and a carry can still change them.
#[derive(Clone, Copy)]
struct Range {
    /// The low end of the range in 32 bits, and a carry above them.
    low: u64,
    range: u32,
    at: usize,
}

impl Range {
    /// Starts at `at`, where the format has a byte of zero. No carry reaches that byte.
    fn new(out: &mut [u8], at: usize) -> Self {
        out[at] = 0;
        Self {
            low: 0,
            range: u32::MAX,
            at: at + 1,
        }
    }

    /// Puts out the top byte of the low end.
    #[inline(always)]
    #[expect(clippy::cast_possible_truncation, reason = "the shifts leave a carry and a byte")]
    fn shift(&mut self, out: &mut [u8]) {
        let (last, wraps) = out[self.at - 1].overflowing_add((self.low >> 32) as u8);
        out[self.at - 1] = last;
        if wraps {
            cold_path();
            let mut at = self.at - 2;
            while out[at] == u8::MAX {
                out[at] = 0;
                at -= 1;
            }
            out[at] += 1;
        }
        out[self.at] = (self.low >> 24) as u8;
        self.at += 1;
        self.low = (self.low << 8) & u64::from(u32::MAX);
    }

    #[inline(always)]
    fn normalize(&mut self, out: &mut [u8]) {
        if self.range < TOP {
            self.range <<= 8;
            self.shift(out);
        }
    }

    /// Puts out a bit after the `probability` of a zero, which moves toward the bit. The range is a chain through all bits,
    /// so each step of it is one multiplication and one addition. The rest does not wait for it.
    #[inline(always)]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a probability has 11 bits"
    )]
    fn bit(&mut self, out: &mut [u8], probability: &mut u16, bit: usize) {
        let (zero, one) = (i32::from(*probability), bit != 0);
        // A zero takes the bound, and a one what is above it.
        let factor = select_unpredictable(one, zero.wrapping_neg(), zero).cast_unsigned();
        let above = select_unpredictable(one, self.range, 0);
        let range = above.wrapping_add((self.range >> 11).wrapping_mul(factor));
        let bound = select_unpredictable(one, self.range.wrapping_sub(range), 0);
        self.low = self.low.wrapping_add(u64::from(bound));
        self.range = range;
        let goal = select_unpredictable(one, 31, i32::from(ONE.cast_signed()));
        *probability = zero.wrapping_add(goal.wrapping_sub(zero) >> 5) as u16;
        self.normalize(out);
    }

    /// Puts out the symbol of a complete tree, most significant bit first.
    #[inline(always)]
    fn tree<const N: usize>(&mut self, out: &mut [u8], probabilities: &mut [u16; N], symbol: usize) {
        let mut range = *self;
        let symbol = symbol | N;
        for shift in (0..N.ilog2()).rev() {
            range.bit(out, &mut probabilities[(symbol >> shift >> 1) % N], symbol >> shift & 1);
        }
        *self = range;
    }

    /// Puts out `bits` bits through a tree, least significant first.
    fn reverse(&mut self, out: &mut [u8], probabilities: &mut [u16], symbol: usize, bits: usize) {
        let mut node = 1;
        for shift in 0..bits {
            let bit = symbol >> shift & 1;
            self.bit(out, &mut probabilities[node], bit);
            node = node << 1 | bit;
        }
    }

    /// Puts out `bits` bits of probability half, most significant first.
    fn direct(&mut self, out: &mut [u8], value: usize, bits: usize) {
        for shift in (0..bits).rev() {
            self.range >>= 1;
            let one = value >> shift & 1 != 0;
            self.low += u64::from(select_unpredictable(one, self.range, 0));
            self.normalize(out);
        }
    }

    /// Puts out a length, less [`SHORTEST`].
    #[inline]
    fn length(&mut self, out: &mut [u8], coder: &mut Length, length: usize, position: usize) {
        self.bit(out, &mut coder.choice[0], usize::from(length >= 8));
        if length < 8 {
            return self.tree(out, &mut coder.low[position], length);
        }
        self.bit(out, &mut coder.choice[1], usize::from(length >= 16));
        if length < 16 {
            return self.tree(out, &mut coder.middle[position], length - 8);
        }
        self.tree(out, &mut coder.high, length - 16);
    }

    /// Puts out a distance, less one, after its `length`, less [`SHORTEST`].
    #[inline]
    fn distance(&mut self, out: &mut [u8], model: &mut Model, distance: u32, length: usize) {
        let slot = slot(distance);
        self.tree(out, &mut model.slot[length.min(3)], slot);
        if slot < 4 {
            return;
        }
        let direct = (slot >> 1) - 1;
        let base = (2 | slot & 1) << direct;
        let rest = distance as usize - base;
        if slot < 14 {
            return self.reverse(out, &mut model.special[base - slot..], rest, direct);
        }
        self.direct(out, rest >> 4, direct - 4);
        self.reverse(out, &mut model.align, rest & 15, 4);
    }

    /// Ends the output, and gives its end.
    fn finish(mut self, out: &mut [u8]) -> usize {
        for _ in 0..4 {
            self.shift(out);
        }
        self.at
    }
}

/// The slot of a distance, less one: the place of its highest bit, and the next bit.
#[inline(always)]
pub(super) const fn slot(distance: u32) -> usize {
    if distance < 4 {
        return distance as usize;
    }
    let bits = distance.ilog2();
    (bits << 1 | distance >> (bits - 1) & 1) as usize
}

/// The model, and what the last symbols were.
pub(super) struct Coder {
    pub(super) model: Model,
    pub(super) literals: [[u16; LITERAL_CONTEXT_WORDS]; 16],
    pub(super) state: usize,
    /// The last four distances, less one.
    pub(super) reps: [u32; 4],
    /// The contexts of a symbol: the low bits of its position that this mask keeps, and for a literal so many high bits of
    /// the byte before it.
    pub(super) phase: usize,
    lc: u32,
}

impl Coder {
    const NEW: Self = Self {
        model: Model::INITIAL,
        literals: [[ONE / 2; LITERAL_CONTEXT_WORDS]; 16],
        state: 0,
        reps: [0; 4],
        phase: 0,
        lc: 3,
    };

    /// Chooses the contexts for data that starts with `first`. The place of a byte in 2 or 4 bytes counts when two bytes at the
    /// same place are equal more often than any two bytes, as in samples of 16 bits.
    fn fit(&mut self, first: &[u8]) {
        let mut counts = [[0u32; 4]; 256];
        for bytes in first.as_chunks::<4>().0 {
            for (place, byte) in bytes.iter().enumerate() {
                counts[usize::from(*byte)][place] += 1;
            }
        }
        let [mut one, mut two, mut four] = [0; 3];
        for count in &counts {
            let [a, b, c, d] = count.map(u64::from);
            let pairs = |count: u64| count * count.saturating_sub(1);
            one += pairs(a + b + c + d);
            two += pairs(a + c) + pairs(b + d);
            four += pairs(a) + pairs(b) + pairs(c) + pairs(d);
        }
        // Without an effect of the place, `one`, `2 * two`, and `4 * four` are about equal. Measured: each bit of the place needs
        // a sixteenth more to pay for its contexts.
        let [one, two, four] = [256 * one, 480 * two, 900 * four];
        (self.phase, self.lc) = match () {
            () if four > one.max(two) => (3, 2),
            () if two > one => (1, 2),
            () => (0, 3),
        };
    }

    /// Forgets all symbols.
    fn reset(&mut self) {
        self.model = Model::INITIAL;
        self.literals[..(self.phase + 1) << self.lc]
            .as_flattened_mut()
            .fill(ONE / 2);
        (self.state, self.reps) = (0, [0; 4]);
    }

    /// The property byte of the format: `(pb * 5 + lp) * 9 + lc`.
    fn property(&self) -> u8 {
        (self.phase.count_ones() * 54 + self.lc).to_le_bytes()[0]
    }

    /// The literal context of a position in `data`.
    #[inline(always)]
    fn context(&self, data: &[u8], at: usize) -> usize {
        let previous = usize::from(if at == 0 { 0 } else { data[at - 1] });
        ((at & self.phase) << self.lc | previous >> (8 - self.lc)) % 16
    }

    /// The price of the byte of `data` at `at` in a `state` after a match with a `distance`, less one, without the bit for its
    /// kind.
    #[inline(always)]
    pub(super) fn literal_price(&self, data: &[u8], at: usize, state: usize, distance: u32) -> u32 {
        let probabilities = &self.literals[self.context(data, at)];
        let byte = usize::from(data[at]) | 0x100;
        let mut sum = 0;
        if state < LITERAL_STATES {
            for shift in 0..8 {
                sum += price(probabilities[byte >> shift >> 1], byte >> shift & 1);
            }
            return sum;
        }
        // The bits are those of the byte at the last distance until the first difference.
        let matched = usize::from(data[at - distance as usize - 1]);
        let mut offset = 0x100;
        for shift in (0..8).rev() {
            let (bit, match_bit) = (byte >> shift & 1, (matched >> shift & 1) << 8 & offset);
            sum += price(probabilities[offset + match_bit + (byte >> shift >> 1)], bit);
            offset &= if bit == 1 { match_bit } else { !match_bit };
        }
        sum
    }

    /// The price of a match of one byte.
    fn short_price(&self, at: usize) -> u32 {
        let (model, state, position) = (&self.model, self.state, at & self.phase);
        price(model.is_match[state][position], 1)
            + price(model.is_rep[state], 1)
            + price(model.is_rep0[state], 0)
            + price(model.is_rep0_long[state][position], 0)
    }

    /// Puts out the byte of `data` at `at`.
    #[inline(always)]
    fn literal(&mut self, range: &mut Range, out: &mut [u8], data: &[u8], at: usize) {
        let state = self.state;
        range.bit(out, &mut self.model.is_match[state][at & self.phase], 0);
        let context = self.context(data, at);
        let probabilities = &mut self.literals[context];
        let byte = usize::from(data[at]);
        self.state = usize::from(AFTER_LITERAL[state]);
        if state < LITERAL_STATES {
            let tree = probabilities.first_chunk_mut::<256>().expect("a context has the tree");
            return range.tree(out, tree, byte);
        }
        let byte = byte | 0x100;
        let matched = usize::from(data[at - self.reps[0] as usize - 1]);
        let mut offset = 0x100;
        let mut local = *range;
        for shift in (0..8).rev() {
            let (bit, match_bit) = (byte >> shift & 1, (matched >> shift & 1) << 8 & offset);
            local.bit(out, &mut probabilities[offset + match_bit + (byte >> shift >> 1)], bit);
            offset &= select_unpredictable(bit != 0, match_bit, !match_bit);
        }
        *range = local;
    }

    /// Puts out a match at `at` of `length` bytes with a `distance`, less one. A match of one byte has the last distance.
    #[inline(always)]
    fn matched(&mut self, range: &mut Range, out: &mut [u8], at: usize, distance: u32, length: usize) {
        let (state, position) = (self.state, at & self.phase);
        let model = &mut self.model;
        let after = |literal, other| if state < LITERAL_STATES { literal } else { other };
        range.bit(out, &mut model.is_match[state][position], 1);
        let [a, b, c, d] = self.reps;
        let repeat = self.reps.iter().position(|&rep| rep == distance);
        range.bit(out, &mut model.is_rep[state], usize::from(repeat.is_some()));
        let Some(repeat) = repeat else {
            range.length(out, &mut model.length, length - SHORTEST, position);
            range.distance(out, model, distance, length - SHORTEST);
            self.reps = [distance, a, b, c];
            self.state = after(7, 10);
            return;
        };
        range.bit(out, &mut model.is_rep0[state], usize::from(repeat > 0));
        if repeat == 0 {
            range.bit(out, &mut model.is_rep0_long[state][position], usize::from(length > 1));
            if length == 1 {
                self.state = after(9, 11);
                return;
            }
        } else {
            range.bit(out, &mut model.is_rep1[state], usize::from(repeat > 1));
            if repeat > 1 {
                range.bit(out, &mut model.is_rep2[state], usize::from(repeat > 2));
            }
            self.reps = match repeat {
                1 => [b, a, c, d],
                2 => [c, a, b, d],
                _ => [d, a, b, c],
            };
        }
        range.length(out, &mut model.rep_length, length - SHORTEST, position);
        self.state = after(8, 11);
    }
}

/// The most bytes of a chunk in the file, without its header, and after decoding.
pub(super) const PACKED_MAX: usize = 1 << 16;
const EXPANDED_MAX: usize = 1 << 21;
/// The most bytes of one symbol and of the end of the range encoder: 22 bits of the least probability, and 26 others.
const SYMBOL_MAX: usize = 32;
/// The control bytes of a chunk that resets the dictionary, one that sets the properties, one that resets the model, and one
/// that goes on.
const DICTIONARY: u8 = 0xe0;
const PROPERTIES: u8 = 0xc0;
const STATE: u8 = 0xa0;
const NOTHING: u8 = 0x80;

/// The chunks of a block. The last one is open.
pub(super) struct Chunks {
    pub(super) coder: Coder,
    range: Range,
    /// The control byte of the open chunk, unless it goes out as it is.
    control: u8,
    /// The place of the open chunk in the output, and of its first byte in the source. The source can start after that byte.
    pub(super) start: usize,
    pub(super) from: usize,
}

impl Chunks {
    /// No chunk.
    pub(super) const NEW: Self = Self {
        coder: Coder::NEW,
        range: Range {
            low: 0,
            range: 0,
            at: 0,
        },
        control: DICTIONARY,
        start: 0,
        from: 0,
    };

    /// Starts a block at `start` in the output for content that starts with `first`.
    pub(super) fn reset(&mut self, out: &mut [u8], start: usize, first: &[u8]) {
        self.coder.fit(first);
        self.coder.reset();
        self.control = DICTIONARY;
        self.open(out, start, 0);
    }

    const fn header(&self) -> usize {
        if self.control < PROPERTIES { 5 } else { 6 }
    }

    fn open(&mut self, out: &mut [u8], start: usize, from: usize) {
        (self.start, self.from) = (start, from);
        self.range = Range::new(out, start + self.header());
    }

    /// Moves the open chunk to the start of the output.
    pub(super) fn slide(&mut self, out: &mut [u8]) {
        out.copy_within(self.start..self.range.at, 0);
        self.range.at -= self.start;
        self.start = 0;
    }

    /// Ends the open chunk before the byte of `source` at `at`, and opens the next one. A chunk that saves nothing goes out as
    /// it is, and the next one starts with a new model.
    #[cold]
    #[inline(never)]
    #[expect(clippy::cast_possible_truncation, reason = "a chunk bounds both sizes")]
    pub(super) fn close(&mut self, out: &mut [u8], source: &[u8], at: usize) {
        let (expanded, header) = (at.wrapping_sub(self.from), self.header());
        if expanded == 0 {
            return;
        }
        let end = self.range.finish(out);
        let packed = end - self.start - header;
        let chunk = &mut out[self.start..];
        let [_, high, a, b] = (expanded as u32 - 1).to_be_bytes();
        let end = if expanded <= PACKED_MAX && expanded + 3 <= packed + header {
            chunk[..3].copy_from_slice(&[if self.control == DICTIONARY { 1 } else { 2 }, a, b]);
            chunk[3..3 + expanded].copy_from_slice(&source[self.from..at]);
            self.coder.reset();
            self.control = (self.control & PROPERTIES).max(STATE);
            self.start + 3 + expanded
        } else {
            let [c, d] = (packed as u16).wrapping_sub(1).to_be_bytes();
            let bytes = [self.control | high, a, b, c, d, self.coder.property()];
            chunk[..header].copy_from_slice(&bytes[..header]);
            self.control = NOTHING;
            end
        };
        self.open(out, end, at);
    }

    /// Closes the chunk when it has no room for a symbol of `length` bytes.
    #[inline(always)]
    fn room(&mut self, out: &mut [u8], source: &[u8], at: usize, length: usize) {
        if self.range.at + SYMBOL_MAX > self.start + self.header() + PACKED_MAX
            || at.wrapping_sub(self.from) + length > EXPANDED_MAX
        {
            self.close(out, source, at);
        }
    }

    /// Puts out the byte of `source` at `at`.
    #[inline(always)]
    pub(super) fn literal(&mut self, out: &mut [u8], source: &[u8], at: usize) {
        self.room(out, source, at, 1);
        self.coder.literal(&mut self.range, out, source, at);
    }

    /// Puts out the bytes of `source` from `at` to `end` as literals, and as repeats of the last distance where that takes
    /// fewer bits.
    #[inline(always)]
    pub(super) fn literals(&mut self, out: &mut [u8], source: &[u8], mut at: usize, end: usize) {
        while at < end {
            let last = self.coder.reps[0];
            let distance = last as usize + 1;
            let same = |at: usize| distance <= at && source[at] == source[at - distance];
            let mut length = 0;
            if same(at) {
                length = 1 + (at + 1..end).take_while(|&at| same(at)).count();
                if length == 1
                    && self.coder.short_price(at)
                        > price(self.coder.model.is_match[self.coder.state][at & self.coder.phase], 0)
                            + self.coder.literal_price(source, at, self.coder.state, last)
                {
                    length = 0;
                }
            }
            if length > 0 {
                self.matched(out, source, at, last, length);
            } else {
                self.literal(out, source, at);
            }
            at += length.max(1);
        }
    }

    /// Puts out a match at `at` of `length` bytes with a `distance`, less one.
    #[inline(always)]
    pub(super) fn matched(&mut self, out: &mut [u8], source: &[u8], mut at: usize, distance: u32, mut length: usize) {
        while length > 0 {
            // The last part has at least two bytes.
            let part = if length == LONGEST + 1 {
                LONGEST - 1
            } else {
                length.min(LONGEST)
            };
            self.room(out, source, at, part);
            if part == 1 && self.coder.reps[0] != distance {
                // The chunk before this byte went out as it is, so the model has no last distance.
                cold_path();
                return self.coder.literal(&mut self.range, out, source, at);
            }
            self.coder.matched(&mut self.range, out, at, distance, part);
            at += part;
            length -= part;
        }
    }
}
