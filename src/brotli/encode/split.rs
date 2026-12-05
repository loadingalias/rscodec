//! The block split of a meta-block, RFC 7932 Section 6: a greedy pass gives each run of symbols a block type
//! when its histogram differs enough from the last two types. Costs are in units of 2^-16 bit, so each target
//! gives the same stream.

use super::parse::floor_log2;

/// The fraction bits of a cost.
const FRACTION: u32 = 16;

/// A cost of `bits` bits.
pub(super) const fn bits(n: i64) -> i64 {
    n << FRACTION
}

/// log2 of each value below 513, rounded down, in units of 2^-16.
static LOG2: [u32; 513] = {
    let mut table = [0; 513];
    let mut v = 1;
    while v < 513 {
        table[v] = log2_exact(v as u64);
        v += 1;
    }
    table
};

/// log2(v) for v of at most 2^20, bit by bit: each squaring of the mantissa gives one bit of the fraction.
const fn log2_exact(v: u64) -> u32 {
    let int = 63 - v.leading_zeros();
    // The mantissa in [1, 2), with 62 bits of fraction.
    let mut m = (v as u128) << (62 - int);
    let mut result = int << FRACTION;
    let mut bit = 1 << (FRACTION - 1);
    while bit > 0 {
        m = (m * m) >> 62;
        if m >= 2 << 62 {
            m >>= 1;
            result |= bit;
        }
        bit >>= 1;
    }
    result
}

/// log2(v) in units of 2^-16: the table below 512, and a straight line between its values above.
#[inline]
pub(super) fn log2(v: u32) -> u64 {
    if v < 512 {
        return u64::from(LOG2[v as usize]);
    }
    let shift = floor_log2(v as usize) - 8;
    let top = (v >> shift) as usize;
    let (low, high) = (u64::from(LOG2[top]), u64::from(LOG2[top + 1]));
    let fraction = u64::from(v) & ((1 << shift) - 1);
    ((shift as u64) << FRACTION) + low + (((high - low) * fraction) >> shift)
}

/// The Shannon cost of the symbols of `counts`, and their count.
#[inline]
pub(super) fn shannon(counts: &[u32]) -> (i64, u64) {
    let (mut sum, mut each) = (0_u64, 0_u64);
    for &c in counts {
        sum += u64::from(c);
        each += u64::from(c) * log2(c);
    }
    let cost = if sum == 0 {
        0
    } else {
        (sum * log2_wide(sum)).saturating_sub(each)
    };
    #[expect(clippy::cast_possible_wrap, reason = "a cost of at most 2^24 symbols is below 2^50")]
    (cost as i64, sum)
}

#[inline]
fn log2_wide(v: u64) -> u64 {
    u32::try_from(v).map_or(32 << FRACTION, log2)
}

/// The cost of a prefix code of `counts`, at least a bit for each symbol, as Brotli's own estimate gives it.
#[inline]
pub(super) fn entropy(counts: &[u32]) -> i64 {
    let (cost, sum) = shannon(counts);
    #[expect(clippy::cast_possible_wrap, reason = "a count of at most 2^24 symbols")]
    cost.max(bits(sum as i64))
}

/// The cost of the sum of two histograms.
#[inline]
fn entropy_sum(a: &[u32], b: &[u32]) -> i64 {
    let (mut sum, mut each) = (0_u64, 0_u64);
    for (&x, &y) in a.iter().zip(b) {
        let c = x + y;
        sum += u64::from(c);
        each += u64::from(c) * log2(c);
    }
    let cost = if sum == 0 {
        0
    } else {
        (sum * log2_wide(sum)).saturating_sub(each)
    };
    #[expect(clippy::cast_possible_wrap, reason = "a cost of at most 2^24 symbols is below 2^50")]
    let (cost, sum) = (cost as i64, sum as i64);
    cost.max(bits(sum))
}

/// The most block types of a category, RFC 7932 Section 6.
pub(super) const TYPES_MAX: usize = 256;

/// The block split of one category: each block as its type above its length.
#[derive(Clone, Copy)]
pub(super) struct Split<'a> {
    pub(super) blocks: &'a [u32],
    pub(super) len: usize,
    pub(super) types: usize,
}

impl Split<'_> {
    pub(super) fn block(&self, i: usize) -> (usize, u32) {
        let b = self.blocks[i];
        ((b >> 24) as usize, b & 0xFF_FFFF)
    }
}

/// The words of one splitter: its blocks, and its histograms of `stride` words each.
pub(super) struct Area<'a> {
    pub(super) blocks: &'a mut [u32],
    pub(super) histograms: &'a mut [u32],
    pub(super) stride: usize,
}

impl Area<'_> {
    fn histogram(&mut self, i: usize) -> &mut [u32] {
        &mut self.histograms[i * self.stride..(i + 1) * self.stride]
    }

    pub(super) fn set(&mut self, i: usize, kind: usize, len: usize) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a type is below 256, and a length below 2^24"
        )]
        let block = ((kind as u32) << 24) | len as u32;
        self.blocks[i] = block;
    }

    fn block(&self, i: usize) -> (usize, u32) {
        let b = self.blocks[i];
        ((b >> 24) as usize, b & 0xFF_FFFF)
    }
}

/// The greedy splitter of one category, with `contexts` histograms for each block type. Each run of `min` symbols
/// starts a new type when its histograms cost `threshold` more merged with each of the last two types, joins the
/// second last type when that saves more, and joins the last type otherwise. The state holds no reference, so it
/// stays in the encoder between calls, and the blocks and histograms stay in the word buffer.
#[derive(Clone, Copy)]
pub(super) struct Splitter {
    /// The blocks written and the types in use.
    pub(super) len: usize,
    pub(super) types: usize,
    contexts: usize,
    alphabet: usize,
    min: usize,
    threshold: i64,
    types_max: usize,
    target: usize,
    size: usize,
    current: usize,
    last: [usize; 2],
    /// The cost of the histograms of the last two types, for each context.
    last_cost: [[i64; 13]; 2],
    merged_last: usize,
}

impl Splitter {
    pub(super) const EMPTY: Self = Self {
        len: 0,
        types: 0,
        contexts: 1,
        alphabet: 0,
        min: 1,
        threshold: 0,
        types_max: 0,
        target: 1,
        size: 0,
        current: 0,
        last: [0, 0],
        last_cost: [[0; 13]; 2],
        merged_last: 0,
    };

    pub(super) fn new(area: &mut Area<'_>, contexts: usize, alphabet: usize, min: usize, threshold: i64) -> Self {
        let histograms = area.histograms.len() / area.stride;
        let types_max = (TYPES_MAX / contexts).min(histograms / contexts - 1);
        area.histograms[..contexts * area.stride].fill(0);
        Self {
            contexts,
            alphabet,
            min,
            threshold,
            types_max,
            target: min,
            ..Self::EMPTY
        }
    }

    /// The split so far, and its histograms in use: valid after `finish`.
    pub(super) fn split<'a>(&self, area: &'a Area<'_>) -> Split<'a> {
        Split {
            blocks: area.blocks,
            len: self.len,
            types: self.types,
        }
    }

    #[inline]
    pub(super) fn add(&mut self, area: &mut Area<'_>, symbol: usize, context: usize) {
        // An index past the histograms fails its bounds check, and a count stays below the 2^24 bytes of a
        // meta-block, so the steps wrap without a check.
        let slot = &mut area.histograms[self
            .current
            .wrapping_add(context)
            .wrapping_mul(area.stride)
            .wrapping_add(symbol)];
        *slot = slot.wrapping_add(1);
        self.size = self.size.wrapping_add(1);
        if self.size == self.target {
            self.finish_block(area);
        }
    }

    fn clear_current(&mut self, area: &mut Area<'_>) {
        let (from, to) = (self.current * area.stride, (self.current + self.contexts) * area.stride);
        if let Some(current) = area.histograms.get_mut(from..to) {
            current.fill(0);
        }
    }

    fn finish_block(&mut self, area: &mut Area<'_>) {
        let n = self.contexts;
        let a = self.alphabet;
        self.size = self.size.max(self.min);
        if self.len == 0 {
            area.set(0, 0, self.size);
            for c in 0..n {
                let cost = entropy(&area.histogram(c)[..a]);
                self.last_cost[0][c] = cost;
                self.last_cost[1][c] = cost;
            }
            self.len = 1;
            self.types = 1;
            self.current += n;
            self.clear_current(area);
            self.size = 0;
            return;
        }
        if self.size == 0 {
            return;
        }
        let mut cost = [0; 13];
        let mut merged = [[0; 13]; 2];
        let mut diff = [0; 2];
        let stride = area.stride;
        for c in 0..n {
            let current = &area.histograms[(self.current + c) * stride..][..a];
            cost[c] = entropy(current);
            for j in 0..2 {
                merged[j][c] = entropy_sum(current, &area.histograms[(self.last[j] + c) * stride..][..a]);
                diff[j] += merged[j][c] - cost[c] - self.last_cost[j][c];
            }
        }
        let types = self.types;
        if types < self.types_max && diff[0] > self.threshold && diff[1] > self.threshold {
            area.set(self.len, types, self.size);
            self.last = [types * n, self.last[0]];
            self.last_cost = [cost, self.last_cost[0]];
            self.len += 1;
            self.types += 1;
            self.current += n;
            self.clear_current(area);
            self.merged_last = 0;
            self.target = self.min;
        } else if diff[1] < diff[0] - bits(20) {
            let (kind, _) = area.block(self.len - 2);
            area.set(self.len, kind, self.size);
            self.len += 1;
            self.last = [self.last[1], self.last[0]];
            self.merge_into(area, self.last[0]);
            self.last_cost = [merged[1], self.last_cost[0]];
            self.merged_last = 0;
            self.target = self.min;
        } else {
            let (kind, len) = area.block(self.len - 1);
            area.set(self.len - 1, kind, len as usize + self.size);
            self.merge_into(area, self.last[0]);
            self.last_cost[0] = merged[0];
            if types == 1 {
                self.last_cost[1] = self.last_cost[0];
            }
            self.merged_last += 1;
            if self.merged_last > 1 {
                self.target += self.min;
            }
        }
        self.size = 0;
    }

    /// Adds the histograms of the current run to those of the type at `to`, and clears them.
    fn merge_into(&mut self, area: &mut Area<'_>, to: usize) {
        let stride = area.stride;
        for c in 0..self.contexts {
            let (low, high) = area.histograms.split_at_mut((self.current + c) * stride);
            for (t, &x) in low[(to + c) * stride..][..stride].iter_mut().zip(&high[..stride]) {
                *t += x;
            }
        }
        self.clear_current(area);
    }

    /// Ends the last block. Gives the count of histograms in use.
    pub(super) fn finish(&mut self, area: &mut Area<'_>) -> usize {
        if self.len == 0 {
            // The one block of the meta-block: no later block compares its cost.
            area.set(0, 0, self.size.max(self.min));
            self.len = 1;
            self.types = 1;
        } else {
            self.finish_block(area);
        }
        self.types * self.contexts
    }
}

/// The literal context map of 2 contexts from the top two bits of the last byte: a lead byte of a UTF-8 sequence,
/// and each other byte.
pub(super) const UTF8_SIMPLE: [u8; 64] = {
    let mut map = [0; 64];
    map[2] = 1;
    map[3] = 1;
    map
};

/// The literal context map of 13 contexts for long text: the class of the last byte, and for some classes the
/// byte before it.
pub(super) const UTF8_COMPLEX: [u8; 64] = [
    11, 11, 12, 12, 0, 0, 0, 0, 1, 1, 9, 9, 2, 2, 2, 2, 1, 1, 1, 1, 8, 3, 3, 3, 1, 1, 1, 1, 2, 2, 2, 2, 8, 4, 4, 4, 8,
    7, 4, 4, 8, 0, 0, 0, 3, 3, 3, 3, 5, 5, 10, 5, 5, 5, 10, 5, 6, 6, 6, 6, 6, 6, 6, 6,
];

/// The UTF-8 literal context of the last two bytes, RFC 7932 Section 7.1.
#[inline]
pub(super) fn utf8_context(p1: u8, p2: u8) -> usize {
    use super::super::tables::{LUT0, LUT1};
    usize::from(LUT0[usize::from(p1)] | LUT1[usize::from(p2)])
}
