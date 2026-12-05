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

fn log2_wide(v: u64) -> u64 {
    u32::try_from(v).map_or(32 << FRACTION, log2)
}

/// The cost of a prefix code of `counts`, at least a bit for each symbol, as Brotli's own estimate gives it.
pub(super) fn entropy(counts: &[u32]) -> i64 {
    let (cost, sum) = shannon(counts);
    #[expect(clippy::cast_possible_wrap, reason = "a count of at most 2^24 symbols")]
    cost.max(bits(sum as i64))
}

/// The cost of the sum of two histograms.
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
pub(super) struct Split<'a> {
    pub(super) blocks: &'a mut [u32],
    pub(super) len: usize,
    pub(super) types: usize,
}

impl Split<'_> {
    pub(super) fn block(&self, i: usize) -> (usize, u32) {
        let b = self.blocks[i];
        ((b >> 24) as usize, b & 0xFF_FFFF)
    }

    fn set(&mut self, i: usize, kind: usize, len: usize) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a type is below 256, and a length below 2^24"
        )]
        let block = ((kind as u32) << 24) | len as u32;
        self.blocks[i] = block;
    }
}

/// The greedy splitter of one category, with `contexts` histograms for each block type. Each run of `min` symbols
/// starts a new type when its histograms cost `threshold` more merged with each of the last two types, joins the
/// second last type when that saves more, and joins the last type otherwise.
pub(super) struct Splitter<'b, 'h, const N: usize> {
    pub(super) split: Split<'b>,
    pub(super) histograms: &'h mut [[u32; N]],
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
    last_cost: [[i64; 16]; 2],
    merged_last: usize,
}

impl<'b, 'h, const N: usize> Splitter<'b, 'h, N> {
    pub(super) fn new(
        split: Split<'b>,
        histograms: &'h mut [[u32; N]],
        contexts: usize,
        alphabet: usize,
        min: usize,
        threshold: i64,
    ) -> Self {
        let types_max = (TYPES_MAX / contexts).min(histograms.len() / contexts - 1);
        histograms[..contexts].iter_mut().for_each(|h| h.fill(0));
        Self {
            split,
            histograms,
            contexts,
            alphabet,
            min,
            threshold,
            types_max,
            target: min,
            size: 0,
            current: 0,
            last: [0, 0],
            last_cost: [[0; 16]; 2],
            merged_last: 0,
        }
    }

    pub(super) fn add(&mut self, symbol: usize, context: usize) {
        self.histograms[self.current + context][symbol] += 1;
        self.size += 1;
        if self.size == self.target {
            self.finish_block();
        }
    }

    fn clear_current(&mut self) {
        let n = self.contexts;
        if let Some(current) = self.histograms.get_mut(self.current..self.current + n) {
            current.iter_mut().for_each(|h| h.fill(0));
        }
    }

    fn finish_block(&mut self) {
        let n = self.contexts;
        let a = self.alphabet;
        self.size = self.size.max(self.min);
        if self.split.len == 0 {
            self.split.set(0, 0, self.size);
            for c in 0..n {
                let cost = entropy(&self.histograms[c][..a]);
                self.last_cost[0][c] = cost;
                self.last_cost[1][c] = cost;
            }
            self.split.len = 1;
            self.split.types = 1;
            self.current += n;
            self.clear_current();
            self.size = 0;
            return;
        }
        if self.size == 0 {
            return;
        }
        let mut cost = [0; 16];
        let mut merged = [[0; 16]; 2];
        let mut diff = [0; 2];
        for c in 0..n {
            let current = &self.histograms[self.current + c][..a];
            cost[c] = entropy(current);
            for j in 0..2 {
                merged[j][c] = entropy_sum(current, &self.histograms[self.last[j] + c][..a]);
                diff[j] += merged[j][c] - cost[c] - self.last_cost[j][c];
            }
        }
        let types = self.split.types;
        if types < self.types_max && diff[0] > self.threshold && diff[1] > self.threshold {
            self.split.set(self.split.len, types, self.size);
            self.last = [types * n, self.last[0]];
            self.last_cost = [cost, self.last_cost[0]];
            self.split.len += 1;
            self.split.types += 1;
            self.current += n;
            self.clear_current();
            self.merged_last = 0;
            self.target = self.min;
        } else if diff[1] < diff[0] - bits(20) {
            let (kind, _) = self.split.block(self.split.len - 2);
            self.split.set(self.split.len, kind, self.size);
            self.split.len += 1;
            self.last = [self.last[1], self.last[0]];
            self.merge_into(self.last[0]);
            self.last_cost = [merged[1], self.last_cost[0]];
            self.merged_last = 0;
            self.target = self.min;
        } else {
            let (kind, len) = self.split.block(self.split.len - 1);
            self.split.set(self.split.len - 1, kind, len as usize + self.size);
            self.merge_into(self.last[0]);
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
    fn merge_into(&mut self, to: usize) {
        for c in 0..self.contexts {
            let current = self.histograms[self.current + c];
            for (t, x) in self.histograms[to + c].iter_mut().zip(current) {
                *t += x;
            }
        }
        self.clear_current();
    }

    /// Ends the last block. Gives the split and the histograms in use.
    pub(super) fn finish(mut self) -> (Split<'b>, &'h mut [[u32; N]]) {
        self.finish_block();
        let used = self.split.types * self.contexts;
        (self.split, &mut self.histograms[..used])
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
pub(super) fn utf8_context(p1: u8, p2: u8) -> usize {
    use super::super::tables::{LUT0, LUT1};
    usize::from(LUT0[usize::from(p1)] | LUT1[usize::from(p2)])
}

/// The cost per symbol of `counts`, in units of 2^-16.
fn per_symbol(cost: i64, total: u64) -> i64 {
    #[expect(clippy::cast_possible_wrap, reason = "a count of at most 2^24 symbols")]
    let total = total as i64;
    if total == 0 { 0 } else { cost / total }
}

/// Chooses the literal context map of a meta-block of `data`: one context, or a static map where the last byte
/// predicts the next by at least 0.2 bits a literal. The test reads 62 bytes of each 4 KiB.
pub(super) fn literal_contexts(data: &[u8], complex: bool) -> Option<&'static [u8; 64]> {
    if data.len() < 64 {
        return None;
    }
    if complex && let Some(map) = complex_contexts(data) {
        return Some(map);
    }
    // The bigrams of the top two bits of each byte: 0 for ASCII, 1 for a continuation byte, 2 for a lead byte.
    const CLASS: [usize; 4] = [0, 0, 1, 2];
    let mut bigrams = [0_u32; 9];
    for stride in data.chunks(4096).filter(|s| s.len() >= 64) {
        let mut prev = CLASS[usize::from(stride[0] >> 6)] * 3;
        for &b in &stride[1..64] {
            let class = CLASS[usize::from(b >> 6)];
            bigrams[prev + class] += 1;
            prev = class * 3;
        }
    }
    let mut one = [0_u32; 3];
    let mut two = [0_u32; 6];
    for (i, &b) in bigrams.iter().enumerate() {
        one[i % 3] += b;
        two[i % 6] += b;
    }
    let (cost1, total) = shannon(&one);
    let cost2 = shannon(&two[..3]).0 + shannon(&two[3..]).0;
    let (e1, e2) = (per_symbol(cost1, total), per_symbol(cost2, total));
    // Three contexts decode slower, so quality 6 and below leave them out.
    const SAVING: i64 = 13_107;
    if e1 - e2 < SAVING { None } else { Some(&UTF8_SIMPLE) }
}

/// The 13 contexts of long text where they save at least 0.2 bits a literal, on the top 5 bits of the literals, and
/// the cost with them is at most 3 bits a literal.
fn complex_contexts(data: &[u8]) -> Option<&'static [u8; 64]> {
    let mut combined = [0_u32; 32];
    let mut each = [[0_u32; 32]; 13];
    for stride in data.chunks(4096).filter(|s| s.len() >= 64) {
        let (mut p2, mut p1) = (stride[0], stride[1]);
        for &b in &stride[2..64] {
            let context = usize::from(UTF8_COMPLEX[utf8_context(p1, p2)]);
            combined[usize::from(b >> 3)] += 1;
            each[context][usize::from(b >> 3)] += 1;
            p2 = p1;
            p1 = b;
        }
    }
    let (cost1, total) = shannon(&combined);
    let cost2: i64 = each.iter().map(|h| shannon(h).0).sum();
    let (e1, e2) = (per_symbol(cost1, total), per_symbol(cost2, total));
    if e2 > bits(3) || e1 - e2 < 13_107 {
        None
    } else {
        Some(&UTF8_COMPLEX)
    }
}
