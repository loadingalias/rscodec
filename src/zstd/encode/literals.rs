//! The literals section of a block (RFC 8878, section 3.1.1.3.1).

use super::super::entropy::Huffman;
use super::super::{ErrorKind, Work};
use super::Effort;
use super::bits::{Bits, store};
use super::fse::{Table, describe, normalize};
use crate::huffman::Ranking;

/// The longest codeword.
const LEN_MAX: u32 = 11;

/// The kinds of a literals section.
const RAW: u64 = 0;
const RUN: u64 = 1;
const TREE: u64 = 2;
const REPEAT: u64 = 3;

/// The Huffman code of the last tree that the decoder has.
#[derive(Clone, Debug)]
pub(super) struct Tree {
    /// The codeword of each symbol at the top of a word, and its length in the low byte.
    cells: [u64; 256],
    lens: [u8; 256],
    /// A block of this frame, or the dictionary, gave the tree to the decoder.
    known: bool,
}

impl Tree {
    pub(super) const EMPTY: Self = Self {
        cells: [0; 256],
        lens: [0; 256],
        known: false,
    };

    /// Reads the tree of a dictionary.
    pub(super) fn read(&mut self, input: &mut &[u8], work: &mut Work) -> Result<(), ErrorKind> {
        let mut huffman = Huffman::EMPTY;
        huffman.load(input, work, true)?;
        let lens = huffman.lengths();
        let mut sizes = [0; 16];
        for &len in lens {
            sizes[usize::from(len) & 15] += 1;
        }
        self.set(lens, &sizes, (0..=255).filter(|&symbol| lens[symbol] > 0));
        Ok(())
    }

    /// Takes the code with these lengths of the `used` symbols. `sizes` counts the codewords of each length.
    fn set(&mut self, lens: &[u8; 256], sizes: &[u32; 16], used: impl Iterator<Item = usize>) {
        self.lens = *lens;
        self.known = true;
        // The longest codewords start at zero (RFC 8878, section 4.2.1.3).
        let mut next = [0u64; 16];
        let mut from = 0u64;
        for len in (1..=LEN_MAX as usize).rev() {
            next[len] = from;
            from = from.wrapping_add(u64::from(sizes[len]) << (64 - len));
        }
        for symbol in used {
            let len = lens[symbol] & 15;
            let next = &mut next[usize::from(len)];
            self.cells[symbol] = *next | u64::from(len);
            *next = next.wrapping_add(1 << 63 >> (len - 1));
        }
    }

    /// The bytes of literals with these counts. Gives `None` when the decoder has no codeword for one of them.
    fn bytes(&self, counts: &[u32; 256]) -> Option<usize> {
        if !self.known {
            return None;
        }
        let (mut bits, mut absent) = (0u32, false);
        for (&count, &len) in counts.iter().zip(&self.lens) {
            bits = bits.wrapping_add(count.wrapping_mul(u32::from(len)));
            absent |= (count > 0) & (len == 0);
        }
        (!absent).then_some(bits as usize / 8)
    }

    /// The share of each symbol, out of 2,048.
    pub(super) fn counts(&self) -> impl Iterator<Item = u32> {
        self.lens
            .iter()
            .map(|&len| if len > 0 { 1 << (LEN_MAX - u32::from(len)) } else { 0 })
    }
}

/// The last tree, and the work arrays of the next one.
#[derive(Debug)]
pub(super) struct Literals {
    pub(super) tree: Tree,
    /// The symbols with a codeword, in order.
    used: [u16; 256],
    weights: Table<32>,
    ranking: Ranking,
}

impl Literals {
    pub(super) const EMPTY: Self = Self {
        tree: Tree::EMPTY,
        used: [0; 256],
        weights: Table::new(&[0; 64]),
        ranking: Ranking::NEW,
    };

    /// Forgets the tree: a new frame starts, or the decoder did not get it.
    pub(super) const fn forget(&mut self) {
        self.tree.known = false;
    }

    /// Writes the section at `at`, and gives the position after it. `counts` is the [`histogram`] of the literals. A section
    /// that does not fit ends past `out`.
    pub(super) fn write(
        &mut self,
        literals: &[u8],
        counts: &[u32; 256],
        effort: Effort,
        out: &mut [u8],
        at: usize,
    ) -> usize {
        let count = literals.len();
        if count > 1 && literals[1..] == literals[..count - 1] {
            let at = plain(RUN, count, out, at);
            store(out, at, u64::from(literals[0]));
            return at + 1;
        }
        // A tree does not pay for few literals. But the last one has no price.
        let known = self.tree.known && count < 64;
        let few = if known {
            8
        } else if effort >= Effort::Good {
            32
        } else {
            64
        };
        if count >= few
            && (known || effort == Effort::Best || pays(counts, count))
            && let Some(end) = self.code(literals, counts, effort, out, at)
        {
            return end;
        }
        raw(literals, out, at)
    }

    /// Writes the literals with a new tree or the last one, whichever takes fewer bytes. A few literals reuse a tree at
    /// once. Gives `None` when the literals as they are take about as many.
    fn code(
        &mut self,
        literals: &[u8],
        counts: &[u32; 256],
        effort: Effort,
        out: &mut [u8],
        at: usize,
    ) -> Option<usize> {
        let count = literals.len();
        // The form of the header, and the bits of each of its two sizes.
        let (form, width) = match count {
            0..0x100 => (0, 10),
            0x100..0x400 => (1, 10),
            0x400..0x4000 => (2, 14),
            _ => (3, 18),
        };
        let start = at + (4 + 2 * width) / 8;
        let gain = match effort {
            Effort::Best => 2 + (count >> 8),
            _ if count < 64 => 2,
            _ => 8 + (count >> 6),
        };
        let old = self.tree.bytes(counts);
        let (mut kind, mut end) = (REPEAT, start);
        if old.is_none() || count > 1024 || effort != Effort::Reuse && count >= 32 {
            let symbols = self.ranking.rank(counts, &mut self.used);
            let last = usize::from(self.used[symbols - 1]);
            // A longer codeword saves less than its symbol takes in the tree. A limit for an eighth more symbols than occur
            // leaves room for short codewords.
            let fit = (count - 1).ilog2().saturating_sub(1);
            let usual = fit.max((symbols + symbols / 8 - 1).ilog2() + 1).min(LEN_MAX);
            let len_max = match effort {
                Effort::Best => self.best_len_max(counts, symbols, usual + 1, out, start),
                _ => usual,
            };
            let mut lens = [0; 256];
            let sizes = self.ranking.lengths(len_max, &mut lens);
            let used = self.used[..symbols].iter().map(|&symbol| usize::from(symbol) & 0xff);
            let bits = used.clone().fold(0u32, |bits, symbol| {
                bits.wrapping_add(counts[symbol].wrapping_mul(u32::from(lens[symbol])))
            });
            let new = bits as usize / 8;
            if let Some(after) = describe_tree(&lens, &sizes, last, &mut self.weights, out, start)
                && old.is_none_or(|old| new + after - start < old)
            {
                if after - start + new + gain >= count {
                    return None;
                }
                (kind, end) = (TREE, after);
                self.tree.set(&lens, &sizes, used);
            }
        }
        if kind == REPEAT && old? + gain >= count {
            return None;
        }
        if form == 0 {
            end = stream(&self.tree.cells, literals, out, end);
        } else {
            let jumps = end;
            let mut sizes = 0;
            end += 6;
            for (k, part) in (0u32..).zip(literals.chunks(count.div_ceil(4))) {
                let from = end;
                end = stream(&self.tree.cells, part, out, from);
                sizes |= ((end - from) as u64) << (16 * k);
            }
            if let Some(out) = out.get_mut(jumps..jumps + 6) {
                out.copy_from_slice(&sizes.to_le_bytes()[..6]);
            }
        }
        let header = kind | form << 2 | (count as u64) << 4 | ((end - start) as u64) << (4 + width);
        if let Some(out) = out.get_mut(at..start) {
            out.copy_from_slice(&header.to_le_bytes()[..start - at]);
        }
        Some(end)
    }

    /// The limit of the codewords, at most `from`, that makes the tree and the literals the shortest. A lower limit makes the
    /// tree shorter and the literals longer. `out` from `at` on is free.
    fn best_len_max(&mut self, counts: &[u32; 256], symbols: usize, from: u32, out: &mut [u8], at: usize) -> u32 {
        let (mut best, mut least) = (LEN_MAX, usize::MAX);
        let last = usize::from(self.used[symbols - 1]);
        for len_max in (symbols.next_power_of_two().ilog2()..=from.min(LEN_MAX)).rev() {
            let mut lens = [0; 256];
            let sizes = self.ranking.lengths(len_max, &mut lens);
            let bits = lens
                .iter()
                .zip(counts)
                .map(|(&len, &count)| count * u32::from(len))
                .sum::<u32>();
            let Some(end) = describe_tree(&lens, &sizes, last, &mut self.weights, out, at) else {
                continue;
            };
            let bytes = end - at + bits as usize / 8;
            if bytes > least {
                break;
            }
            (best, least) = (len_max, bytes);
        }
        best
    }
}

/// Whether enough of the `count` literals are equal to pay for a tree with their symbols. The constants are a fit to 24,000
/// sections of 15 files: of the trees that do not pay, it refuses 93%, and it loses 0.01% of what the others save.
#[expect(clippy::cast_possible_truncation, reason = "a block has at most 128 Ki literals")]
fn pays(counts: &[u32; 256], count: usize) -> bool {
    // The counts of a long block lose one bit or two, so that the sum of their squares fits.
    let shift = count >> 16;
    let (mut squares, mut kinds) = (0u32, 0u32);
    for &count in counts {
        let count = count >> shift;
        squares = squares.wrapping_add(count.wrapping_mul(count));
        kinds = kinds.wrapping_add(u32::from(count > 0));
    }
    let count = (count >> shift) as u32;
    squares >= count * (count / 5 + 120 + kinds) / 48
}

/// Writes the weights of the symbols before `last` (RFC 8878, section 4.2.1), and gives the position after them.
/// `sizes` counts the codewords of each length. The decoder computes the last weight. Gives `None` when no form holds
/// the weights.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a form holds at most 128 weights or bytes"
)]
pub(super) fn describe_tree(
    lens: &[u8; 256],
    sizes: &[u32; 16],
    last: usize,
    table: &mut Table<32>,
    out: &mut [u8],
    at: usize,
) -> Option<usize> {
    let longest = sizes.iter().rposition(|&size| size > 0)? as u8;
    let mut weights = [0; 256];
    for (weight, &len) in weights.iter_mut().zip(lens) {
        *weight = if len == 0 {
            0
        } else {
            longest.wrapping_add(1).wrapping_sub(len)
        };
    }
    let mut counts = [0; 12];
    for (count, &size) in counts[1..]
        .iter_mut()
        .zip(sizes[..=usize::from(longest)].iter().skip(1).rev())
    {
        *count = size;
    }
    counts[usize::from(weights[last])] -= 1;
    counts[0] = last as u32 - counts.iter().sum::<u32>();
    let weights = &weights[..last];
    let direct = at + 1 + last.div_ceil(2);
    let coded = coded_weights(weights, &counts, table, out, at + 1);
    if let Some(end) = coded.filter(|&end| end <= at + 128 && (last > 128 || end < direct)) {
        store_byte(out, at, (end - at - 1) as u8);
        return Some(end);
    }
    if last > 128 {
        return None;
    }
    store_byte(out, at, 127 + last as u8);
    for (at, pair) in (at + 1..).zip(weights.chunks(2)) {
        store_byte(out, at, pair[0] << 4 | pair.get(1).copied().unwrap_or(0));
    }
    Some(direct)
}

/// Writes the weights with two FSE states that take turns (RFC 8878, section 4.2.1.2). Gives `None` when only one
/// weight occurs.
fn coded_weights(
    weights: &[u8],
    counts: &[u32; 12],
    table: &mut Table<32>,
    out: &mut [u8],
    at: usize,
) -> Option<usize> {
    let (rest, &[a, b]) = weights.split_last_chunk::<2>()?;
    let total = u32::try_from(weights.len()).ok()?;
    let last = counts.iter().rposition(|&count| count > 0)?;
    if counts[last] == total {
        return None;
    }
    // More states do not pay for so few weights.
    let norm = &normalize(&counts[..=last], total, 5)[..=last];
    let at = describe(norm, 5, out, at);
    table.build(5, norm);
    // The first state holds the weights of the even symbols.
    let (pairs, odd) = rest.as_chunks::<2>();
    let [mut first, mut second] = [a, b].map(|weight| table.start(table.cell(usize::from(weight))));
    let mut bits = Bits::new(out, at);
    if let [weight] = odd {
        (first, second) = (second, first);
        bits.step(table, &mut first, table.cell(usize::from(*weight)));
    }
    for pairs in pairs.rchunks(4) {
        for &[a, b] in pairs.iter().rev() {
            bits.step(table, &mut second, table.cell(usize::from(b)));
            bits.step(table, &mut first, table.cell(usize::from(a)));
        }
        bits.store();
    }
    bits.last(table, second);
    bits.last(table, first);
    bits.put(1, 1);
    Some(bits.end())
}

fn store_byte(out: &mut [u8], at: usize, byte: u8) {
    if let Some(out) = out.get_mut(at) {
        *out = byte;
    }
}

/// Writes the section with the literals as they are. See [`Literals::write`].
pub(super) fn raw(literals: &[u8], out: &mut [u8], at: usize) -> usize {
    let at = plain(RAW, literals.len(), out, at);
    let end = at + literals.len();
    if let Some(out) = out.get_mut(at..end) {
        out.copy_from_slice(literals);
    }
    end
}

/// Writes the header of `count` literals that have no codewords, and gives the position after it.
fn plain(kind: u64, count: usize, out: &mut [u8], at: usize) -> usize {
    let (header, bytes) = match count as u64 {
        count @ 0..0x20 => (count << 3, 1),
        count @ 0x20..0x1000 => (1 << 2 | count << 4, 2),
        count => (3 << 2 | count << 4, 3),
    };
    store(out, at, kind | header);
    at + bytes
}

/// The count of each byte.
#[expect(clippy::cast_possible_truncation, reason = "a byte is the low part of its word")]
pub(super) fn histogram(literals: &[u8]) -> [u32; 256] {
    // Tables that take turns, so equal bytes in a row do not wait on one another. Measured, eight pay on x86-64, and
    // four on AArch64.
    const TABLES: usize = if cfg!(target_arch = "x86_64") { 8 } else { 4 };
    let mut counts = [0u32; 256];
    let mut rest = literals;
    // A short input does not pay for their sum.
    if literals.len() >= 1024 {
        let mut tables = [[0u32; 256]; TABLES];
        let words;
        (words, rest) = literals.as_chunks::<8>();
        for word in words {
            let word = u64::from_le_bytes(*word);
            for i in 0..8 {
                let count = &mut tables[i % TABLES][usize::from((word >> (8 * i)) as u8)];
                *count = count.wrapping_add(1);
            }
        }
        for table in &tables {
            for (count, more) in counts.iter_mut().zip(table) {
                *count = count.wrapping_add(*more);
            }
        }
    }
    for &byte in rest {
        let count = &mut counts[usize::from(byte)];
        *count = count.wrapping_add(1);
    }
    counts
}

/// Whether the data looks like numbers: in each word of a sample, at least six bytes are spaces, digits, or punctuation.
pub(super) fn numbers(data: &[u8]) -> bool {
    let words = data.as_chunks::<8>().0;
    // Less than 1 KiB does not pay for the sample.
    words.len() >= 128
        && words.chunks(words.len() / 8).all(|part| {
            let others = part[0].map(|byte| u8::from(byte & 0xe0 != 0x20));
            others.iter().fold(0u8, |sum, &other| sum.wrapping_add(other)) <= 2
        })
}

/// The bytes of `count` words from all parts of the literals.
fn sample(words: &[[u8; 8]], count: usize) -> impl Iterator<Item = usize> {
    let words = words.iter().step_by(words.len() / count).take(count);
    words.flatten().map(|&byte| usize::from(byte))
}

/// Whether a sample of the literals has as few different bytes as text or numbers, so that a code saves about a third of
/// them. On 15 files, the samples of text had at most 76, and those of programs, photos, and binary tables at least 78.
/// The tree takes time for each of these bytes, so more of them need more literals.
pub(super) fn text(literals: &[u8]) -> bool {
    let words = literals.as_chunks::<8>().0;
    // Less than 1 KiB does not pay for the sample.
    words.len() >= 128 && {
        let mut seen = [0u8; 256];
        for byte in sample(words, 32) {
            seen[byte] = 1;
        }
        let kinds = seen
            .iter()
            .fold(0u16, |kinds, &seen| kinds.wrapping_add(u16::from(seen)));
        usize::from(kinds) <= 76.min(words.len() / 3)
    }
}

/// Whether a short and a long sample of the literals look random, so that no code makes them shorter.
pub(super) fn random(literals: &[u8]) -> bool {
    let words = literals.as_chunks::<8>().0;
    words.len() >= 256
        && [32, 128].into_iter().all(|count| {
            let mut counts = [0u32; 256];
            for byte in sample(words, count) {
                counts[byte] += 1;
            }
            let squares = counts
                .iter()
                .fold(0u32, |sum, &count| sum.wrapping_add(count.wrapping_mul(count)));
            // For n random bytes, the sum is near n²/256 + n, with a standard deviation of n/11. In the long sample, a code
            // that saves 1% gives this limit.
            let n = 8 * count;
            (squares as usize) < n * n / 256 + n + n / 2
        })
}

bmi2_copy!(fn stream = write_stream(cells: &[u64; 256], literals: &[u8], out: &mut [u8], at: usize) -> usize);

/// Writes one stream, from the last literal to the first, and gives the position after it.
/// The word holds the bits that wait at its top. A new codeword goes above them, so each older bit moves down. The
/// length in the low byte of a cell is both the shift and the count, and it moves out before a store reads it.
#[inline(always)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a shift and a count read the low bits of a cell"
)]
fn write_stream(cells: &[u64; 256], literals: &[u8], out: &mut [u8], mut at: usize) -> usize {
    let (rest, groups) = literals.as_rchunks::<5>();
    let (mut word, mut count) = (0u64, 0u32);
    for group in groups.iter().rev() {
        let [a, b, c, d, e] = group.map(|literal| cells[usize::from(literal)]);
        // The codewords join before the word moves, so only one shift waits on it.
        let (ed, cb) = (e.wrapping_shr(d as u32) | d, c.wrapping_shr(b as u32) | b);
        let low = a.wrapping_add(b).wrapping_add(c);
        let sum = low.wrapping_add(d).wrapping_add(e);
        // Five codewords and the bits of the last byte leave no room for the length in the last cell.
        word = word.wrapping_shr(sum as u32) | ed.wrapping_shr(low as u32) | (cb.wrapping_shr(a as u32) | a & !0xff);
        count = count.wrapping_add(sum as u32);
        store(out, at, word.wrapping_shr(count.wrapping_neg()));
        at = at.wrapping_add((count >> 3) as usize);
        count &= 7;
    }
    for &literal in rest.iter().rev() {
        let cell = cells[usize::from(literal)];
        word = word.wrapping_shr(cell as u32) | cell;
        count = count.wrapping_add(cell as u32);
    }
    // A 1 bit ends the stream.
    word = word >> 1 | 1 << 63;
    count += 1;
    store(out, at, word.wrapping_shr(count.wrapping_neg()));
    at + count.div_ceil(8) as usize
}
