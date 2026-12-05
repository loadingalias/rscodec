//! Prefix codes: their lengths from the counts of their symbols, and their form in the stream, RFC 7932 Section 3.

use super::bits::Bits;

/// A destination of bits: the writer, or a count of the bits that a choice costs.
pub(super) trait Sink {
    fn put(&mut self, n: u32, value: u64);
}

impl Sink for Bits<'_> {
    fn put(&mut self, n: u32, value: u64) {
        Bits::put(self, n, value);
    }
}

/// Counts the bits that a writer would write.
pub(super) struct Count(pub(super) u64);

impl Sink for Count {
    fn put(&mut self, n: u32, _: u64) {
        self.0 += u64::from(n);
    }
}

/// The largest alphabet: the insert-and-copy symbols.
pub(super) const ALPHABET_MAX: usize = 704;

/// The longest codeword of a symbol, and of a code length symbol.
const LENGTH_MAX: u32 = 15;
const CODE_LENGTH_MAX: u32 = 5;

/// The code length alphabet: lengths 0 to 15, a repeat of the last length, and a run of zeros.
const CODE_LENGTH_CODES: usize = 18;
const REPEAT_PREVIOUS: u8 = 16;
const REPEAT_ZERO: u8 = 17;
/// The length that a repeat repeats before the stream gives one, RFC 7932 Section 3.5.
const INITIAL_REPEATED_LENGTH: u8 = 8;

/// The order in which the stream gives the lengths of the code length codes.
const STORAGE_ORDER: [usize; CODE_LENGTH_CODES] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// The static code of the lengths of the code length codes, as codeword and length for each length 0 to 5.
const LENGTH_OF_LENGTH: [(u64, u32); 6] = [(0, 2), (7, 4), (3, 3), (2, 2), (1, 2), (15, 4)];

/// A node of a code tree.
#[derive(Clone, Copy)]
struct Node {
    count: u32,
    /// The left child, or -1 for a leaf.
    left: i16,
    /// The right child, or the symbol of a leaf.
    right: i16,
}

const SENTINEL: Node = Node {
    count: u32::MAX,
    left: -1,
    right: -1,
};

/// The nodes of the tree of one code, reused for each code.
pub(super) struct Tree {
    nodes: [Node; 2 * ALPHABET_MAX + 1],
}

impl Tree {
    pub(super) const NEW: Self = Self {
        nodes: [SENTINEL; 2 * ALPHABET_MAX + 1],
    };
}

/// Gives each symbol with a count its codeword length, at most `limit`. A tree that is too deep starts again with
/// each count raised to at least 2, then 4, and so on. The order of equal counts follows the symbol, so equal
/// counts give equal lengths.
pub(super) fn lengths(counts: &[u32], limit: u32, depth: &mut [u8], tree: &mut Tree) {
    let nodes = &mut tree.nodes;
    let mut floor = 1;
    loop {
        let mut n = 0;
        for (symbol, &count) in counts.iter().enumerate().rev() {
            if count != 0 {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "a symbol is below 704"
                )]
                let right = symbol as i16;
                nodes[n] = Node {
                    count: count.max(floor),
                    left: -1,
                    right,
                };
                n += 1;
            }
        }
        assert!(n > 0, "a code has a symbol");
        if n == 1 {
            depth[leaf(nodes[0])] = 1;
            return;
        }
        nodes[..n].sort_unstable_by(|a, b| a.count.cmp(&b.count).then(b.right.cmp(&a.right)));
        nodes[n] = SENTINEL;
        nodes[n + 1] = SENTINEL;
        // The leaves are in [0, n), sorted. The parents follow from n + 1, in the order of their counts.
        let (mut i, mut j) = (0, n + 1);
        for k in (1..n).rev() {
            let mut take = || {
                if nodes[i].count <= nodes[j].count {
                    i += 1;
                    i - 1
                } else {
                    j += 1;
                    j - 1
                }
            };
            let (left, right) = (take(), take());
            let end = 2 * n - k;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_possible_wrap,
                reason = "a node index is below 1,409"
            )]
            let node = Node {
                count: nodes[left].count + nodes[right].count,
                left: left as i16,
                right: right as i16,
            };
            nodes[end] = node;
            nodes[end + 1] = SENTINEL;
        }
        if set_depth(2 * n - 1, nodes, depth, limit) {
            return;
        }
        floor *= 2;
    }
}

/// The symbol of a leaf.
const fn leaf(node: Node) -> usize {
    index(node.right)
}

#[expect(clippy::cast_sign_loss, reason = "a child or a symbol is not negative")]
const fn index(i: i16) -> usize {
    i as usize
}

/// Gives each leaf below `root` its depth. Fails when a leaf is deeper than `limit`.
fn set_depth(root: usize, nodes: &[Node], depth: &mut [u8], limit: u32) -> bool {
    // The right child of each node on the path that is still to visit, or `usize::MAX`.
    let mut stack = [usize::MAX; 16];
    let mut level = 0;
    let mut p = root;
    loop {
        let node = nodes[p];
        if node.left >= 0 {
            level += 1;
            if level > limit as usize {
                return false;
            }
            stack[level] = index(node.right);
            p = index(node.left);
            continue;
        }
        #[expect(clippy::cast_possible_truncation, reason = "a level is at most 15")]
        let d = level as u8;
        depth[leaf(node)] = d;
        while stack[level] == usize::MAX {
            if level == 0 {
                return true;
            }
            level -= 1;
        }
        p = stack[level];
        stack[level] = usize::MAX;
    }
}

/// The canonical codeword of each symbol, bit-reversed for the writer, RFC 7932 Section 3.2.
pub(super) fn codewords(depth: &[u8], bits: &mut [u16]) {
    let mut per_length = [0_u32; 16];
    for &d in depth {
        per_length[usize::from(d)] += 1;
    }
    per_length[0] = 0;
    let mut next = [0_u32; 16];
    let mut code = 0;
    for len in 1..16 {
        code = (code + per_length[len - 1]) << 1;
        next[len] = code;
    }
    for (&d, b) in depth.iter().zip(bits) {
        if d != 0 {
            let d = usize::from(d);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a codeword of a complete code has its length in bits"
            )]
            let reversed = (next[d] as u16).reverse_bits() >> (16 - d);
            *b = reversed;
            next[d] += 1;
        }
    }
}

/// Changes the counts so that their lengths form longer runs, which the code length symbols 16 and 17 store in
/// less. Long runs of equal or zero counts stay, and a stride of similar counts takes their mean.
fn smooth(counts: &mut [u32], good: &mut [bool; ALPHABET_MAX]) {
    const STREAK_LIMIT: usize = 1240;
    let nonzeros = counts.iter().filter(|&&c| c != 0).count();
    if nonzeros < 16 {
        return;
    }
    let Some(last) = counts.iter().rposition(|&c| c != 0) else {
        return;
    };
    let counts = &mut counts[..=last];
    let length = counts.len();
    let smallest = counts.iter().copied().filter(|&c| c != 0).min().unwrap_or(0);
    if smallest < 4 && length - nonzeros < 6 {
        for i in 1..length - 1 {
            if counts[i - 1] != 0 && counts[i] == 0 && counts[i + 1] != 0 {
                counts[i] = 1;
            }
        }
    }
    if nonzeros < 28 {
        return;
    }
    // Mark each run of at least 5 zeros, or of at least 7 equal counts.
    let good = &mut good[..length];
    good.fill(false);
    let mut symbol = counts[0];
    let mut step = 0;
    for i in 0..=length {
        if i == length || counts[i] != symbol {
            if (symbol == 0 && step >= 5) || (symbol != 0 && step >= 7) {
                good[i - step..i].fill(true);
            }
            step = 1;
            if i != length {
                symbol = counts[i];
            }
        } else {
            step += 1;
        }
    }
    // Replace each stride of similar counts with their mean, in 24.8 fixed point.
    let mut stride = 0;
    let mut limit = 256 * (counts[0] as usize + counts[1] as usize + counts[2] as usize) / 3 + 420;
    let mut sum = 0;
    for i in 0..=length {
        if i == length
            || good[i]
            || (i != 0 && good[i - 1])
            || (256 * counts[i] as usize)
                .wrapping_sub(limit)
                .wrapping_add(STREAK_LIMIT)
                >= 2 * STREAK_LIMIT
        {
            if stride >= 4 || (stride >= 3 && sum == 0) {
                let mean = if sum == 0 {
                    0
                } else {
                    ((sum + stride / 2) / stride).max(1)
                };
                #[expect(clippy::cast_possible_truncation, reason = "a mean is at most the largest count")]
                counts[i - stride..i].fill(mean as u32);
            }
            stride = 0;
            sum = 0;
            limit = if i + 2 < length {
                256 * (counts[i] as usize + counts[i + 1] as usize + counts[i + 2] as usize) / 3 + 420
            } else if i < length {
                256 * counts[i] as usize
            } else {
                0
            };
        }
        stride += 1;
        if i != length {
            sum += counts[i] as usize;
            if stride >= 4 {
                limit = (256 * sum + stride / 2) / stride;
            }
            if stride == 4 {
                limit += 120;
            }
        }
    }
}

/// The code length symbols of a code, and the extra bits of each repeat.
pub(super) struct LengthSymbols {
    symbols: [u8; ALPHABET_MAX],
    extra: [u8; ALPHABET_MAX],
    len: usize,
}

impl LengthSymbols {
    pub(super) const NEW: Self = Self {
        symbols: [0; ALPHABET_MAX],
        extra: [0; ALPHABET_MAX],
        len: 0,
    };

    fn push(&mut self, symbol: u8, extra: u8) {
        self.symbols[self.len] = symbol;
        self.extra[self.len] = extra;
        self.len += 1;
    }

    /// Pushes `reps` repeats of `value` after `previous`.
    fn repeat(&mut self, previous: u8, value: u8, mut reps: usize) {
        if previous != value {
            self.push(value, 0);
            reps -= 1;
        }
        if reps == 7 {
            self.push(value, 0);
            reps -= 1;
        }
        if reps < 3 {
            for _ in 0..reps {
                self.push(value, 0);
            }
        } else {
            self.run(REPEAT_PREVIOUS, 2, reps - 3);
        }
    }

    fn zeros(&mut self, mut reps: usize) {
        if reps == 11 {
            self.push(0, 0);
            reps -= 1;
        }
        if reps < 3 {
            for _ in 0..reps {
                self.push(0, 0);
            }
        } else {
            self.run(REPEAT_ZERO, 3, reps - 3);
        }
    }

    /// Pushes the repeat codes of a run, RFC 7932 Section 3.5: each code multiplies the run of the code before it.
    fn run(&mut self, symbol: u8, bits: u32, mut reps: usize) {
        let start = self.len;
        loop {
            #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 3")]
            let extra = (reps & ((1 << bits) - 1)) as u8;
            self.push(symbol, extra);
            reps >>= bits;
            if reps == 0 {
                break;
            }
            reps -= 1;
        }
        self.symbols[start..self.len].reverse();
        self.extra[start..self.len].reverse();
    }

    /// The code length symbols of `depth`. A code of more than 50 symbols uses runs where they save.
    fn build(&mut self, depth: &[u8]) {
        self.len = 0;
        let alphabet = depth.len();
        let length = depth.iter().rposition(|&d| d != 0).map_or(0, |last| last + 1);
        let depth = &depth[..length];
        let (mut rle_nonzero, mut rle_zero) = (false, false);
        if alphabet > 50 {
            let (mut reps_zero, mut reps_nonzero, mut count_zero, mut count_nonzero) = (0, 0, 1, 1);
            for run in depth.chunk_by(|a, b| a == b) {
                if run.len() >= 3 && run[0] == 0 {
                    reps_zero += run.len();
                    count_zero += 1;
                }
                if run.len() >= 4 && run[0] != 0 {
                    reps_nonzero += run.len();
                    count_nonzero += 1;
                }
            }
            rle_nonzero = reps_nonzero > count_nonzero * 2;
            rle_zero = reps_zero > count_zero * 2;
        }
        let mut previous = INITIAL_REPEATED_LENGTH;
        let mut i = 0;
        while i < length {
            let value = depth[i];
            let reps = if (value != 0 && rle_nonzero) || (value == 0 && rle_zero) {
                depth[i..].iter().take_while(|&&d| d == value).count()
            } else {
                1
            };
            if value == 0 {
                self.zeros(reps);
            } else {
                self.repeat(previous, value, reps);
                previous = value;
            }
            i += reps;
        }
    }
}

/// The scratch of the codes of one meta-block.
pub(super) struct Scratch {
    pub(super) tree: Tree,
    lengths: LengthSymbols,
    good: [bool; ALPHABET_MAX],
}

impl Scratch {
    pub(super) const NEW: Self = Self {
        tree: Tree::NEW,
        lengths: LengthSymbols::NEW,
        good: [false; ALPHABET_MAX],
    };
}

/// Writes a complex prefix code with the lengths `depth`, RFC 7932 Section 3.5.
fn store_complex(depth: &[u8], w: &mut impl Sink, scratch: &mut Scratch) {
    let symbols = &mut scratch.lengths;
    symbols.build(depth);
    let mut histogram = [0; CODE_LENGTH_CODES];
    for &s in &symbols.symbols[..symbols.len] {
        histogram[usize::from(s)] += 1;
    }
    let used = histogram.iter().filter(|&&c| c != 0).count();
    let mut lengths = [0_u8; CODE_LENGTH_CODES];
    self::lengths(&histogram, CODE_LENGTH_MAX, &mut lengths, &mut scratch.tree);
    let mut codes = [0_u16; CODE_LENGTH_CODES];
    codewords(&lengths, &mut codes);
    // The lengths of the code length codes: trailing zeros are left out, and the first two or three when zero.
    let mut stored = CODE_LENGTH_CODES;
    if used > 1 {
        while stored > 0 && lengths[STORAGE_ORDER[stored - 1]] == 0 {
            stored -= 1;
        }
    }
    let skip = if lengths[STORAGE_ORDER[0]] == 0 && lengths[STORAGE_ORDER[1]] == 0 {
        if lengths[STORAGE_ORDER[2]] == 0 { 3 } else { 2 }
    } else {
        0
    };
    w.put(2, skip as u64);
    for &i in &STORAGE_ORDER[skip..stored] {
        let (code, len) = LENGTH_OF_LENGTH[usize::from(lengths[i])];
        w.put(len, code);
    }
    if used == 1 {
        // A code of one code length symbol takes no bits for it.
        lengths.fill(0);
    }
    for (&s, &extra) in symbols.symbols[..symbols.len].iter().zip(&symbols.extra) {
        w.put(u32::from(lengths[usize::from(s)]), u64::from(codes[usize::from(s)]));
        match s {
            REPEAT_PREVIOUS => w.put(2, u64::from(extra)),
            REPEAT_ZERO => w.put(3, u64::from(extra)),
            _ => {}
        }
    }
}

/// The symbols of a code that a simple code lists, and the count of symbols with a count.
#[derive(Clone, Copy)]
pub(super) struct Built {
    used: [usize; 4],
    count: usize,
}

/// Builds the code of `histogram` into `depth` and `bits`. A code of one symbol takes no bits for it.
pub(super) fn build(histogram: &[u32], depth: &mut [u8], bits: &mut [u16], scratch: &mut Scratch) -> Built {
    let mut used = [0_usize; 4];
    let mut count = 0;
    for (symbol, &c) in histogram.iter().enumerate() {
        if c != 0 {
            if count < 4 {
                used[count] = symbol;
            } else if count > 4 {
                break;
            }
            count += 1;
        }
    }
    if count <= 1 {
        depth[used[0]] = 0;
        bits[used[0]] = 0;
    } else {
        depth[..histogram.len()].fill(0);
        lengths(histogram, LENGTH_MAX, depth, &mut scratch.tree);
        codewords(&depth[..histogram.len()], bits);
    }
    Built { used, count }
}

/// Writes the code that `build` gave for an alphabet of `alphabet` symbols, of which the first `len` have a depth.
pub(super) fn store(built: Built, alphabet: usize, depth: &[u8], len: usize, w: &mut impl Sink, scratch: &mut Scratch) {
    let symbol_bits = usize::BITS - (alphabet - 1).leading_zeros();
    let Built { mut used, count } = built;
    if count <= 1 {
        w.put(4, 1);
        w.put(symbol_bits, used[0] as u64);
        return;
    }
    if count > 4 {
        store_complex(&depth[..len], w, scratch);
        return;
    }
    // A simple code lists its symbols by length, RFC 7932 Section 3.4.
    let used = &mut used[..count];
    for i in 0..count {
        for j in i + 1..count {
            if depth[used[j]] < depth[used[i]] {
                used.swap(i, j);
            }
        }
    }
    w.put(2, 1);
    w.put(2, (count - 1) as u64);
    for &s in used.iter() {
        w.put(symbol_bits, s as u64);
    }
    if count == 4 {
        w.put(1, u64::from(depth[used[0]] == 1));
    }
}

/// Builds the code of `histogram` into `depth` and `bits`, and writes it.
pub(super) fn build_and_store(
    histogram: &[u32],
    alphabet: usize,
    depth: &mut [u8],
    bits: &mut [u16],
    w: &mut impl Sink,
    scratch: &mut Scratch,
) {
    let built = build(histogram, depth, bits, scratch);
    store(built, alphabet, depth, histogram.len(), w, scratch);
}

/// Builds the code of `counts` into `depth` and `bits`: from the counts, or from the counts that `smooth` evens out
/// for longer runs of code lengths, whichever costs fewer bits with the symbols that it codes. Gives that cost.
pub(super) fn best_code(
    counts: &[u32],
    alphabet: usize,
    depth: &mut [u8; ALPHABET_MAX],
    bits: &mut [u16; ALPHABET_MAX],
    scratch: &mut Scratch,
) -> (u64, Built) {
    let len = counts.len();
    let mut smoothed = [0_u32; ALPHABET_MAX];
    let smoothed = &mut smoothed[..len];
    smoothed.copy_from_slice(counts);
    smooth(smoothed, &mut scratch.good);
    let cost = |built: Built, depth: &[u8], scratch: &mut Scratch| {
        let mut cost = Count(0);
        store(built, alphabet, depth, len, &mut cost, scratch);
        cost.0
            + counts
                .iter()
                .zip(depth)
                .map(|(&c, &d)| u64::from(c) * u64::from(d))
                .sum::<u64>()
    };
    let raw = build(counts, &mut depth[..len], &mut bits[..len], scratch);
    let raw_cost = cost(raw, &depth[..], scratch);
    if *smoothed == *counts {
        return (raw_cost, raw);
    }
    let mut other_depth = [0_u8; ALPHABET_MAX];
    let mut other_bits = [0_u16; ALPHABET_MAX];
    let other = build(smoothed, &mut other_depth[..len], &mut other_bits[..len], scratch);
    let other_cost = cost(other, &other_depth[..], scratch);
    if other_cost < raw_cost {
        *depth = other_depth;
        *bits = other_bits;
        return (other_cost, other);
    }
    (raw_cost, raw)
}
