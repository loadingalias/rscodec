//! Prefix codes: their lengths from the counts of their symbols, and their form in the stream, RFC 7932 Section 3.

use super::bits::Bits;

/// A destination of bits: the writer, or a count of the bits that a choice costs.
pub(super) trait Sink {
    /// The bits go to the stream, not to a count.
    const STREAM: bool;

    fn put(&mut self, n: u32, value: u64);
}

impl Sink for Bits<'_> {
    const STREAM: bool = true;

    fn put(&mut self, n: u32, value: u64) {
        Bits::put(self, n, value);
    }
}

/// Counts the bits that a writer would write.
pub(super) struct Count(pub(super) u64);

impl Sink for Count {
    const STREAM: bool = false;

    fn put(&mut self, n: u32, _: u64) {
        self.0 += u64::from(n);
    }
}

/// The largest alphabet: the insert-and-copy symbols.
pub(super) const ALPHABET_MAX: usize = 704;

/// The low bits of a sort key order tied leaves by descending symbol number.
const SYMBOL_BITS: u32 = ALPHABET_MAX.next_power_of_two().trailing_zeros();
const SYMBOL_MASK: u32 = (1 << SYMBOL_BITS) - 1;
const _: () = assert!(super::meta::META_MAX <= (i32::MAX as usize >> SYMBOL_BITS));
const _: () = assert!(ALPHABET_MAX * super::meta::META_MAX < u32::MAX as usize);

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

/// The work arrays of the tree of one code, reused for each code.
pub(super) struct Tree {
    /// Each leaf as its count above the complement of its symbol, so ascending keys put equal counts in descending
    /// symbol order, and an end that no count reaches.
    keys: [u32; ALPHABET_MAX + 1],
    /// The count of each inner node, in the order the merge makes them.
    weights: [u32; ALPHABET_MAX],
    /// The parent of each leaf, then of each inner node.
    parents: [u16; 2 * ALPHABET_MAX],
    /// The depth of each inner node.
    inner_depth: [u8; ALPHABET_MAX],
}

impl Tree {
    pub(super) const NEW: Self = Self {
        keys: [0; ALPHABET_MAX + 1],
        weights: [0; ALPHABET_MAX],
        parents: [0; 2 * ALPHABET_MAX],
        inner_depth: [0; ALPHABET_MAX],
    };

    /// The symbol of the leaf `i`.
    fn symbol(&self, i: usize) -> usize {
        (SYMBOL_MASK - (self.keys[i] & SYMBOL_MASK)) as usize
    }

    /// Makes the leaf `i` of `symbol` with `count`.
    #[expect(clippy::cast_possible_truncation, reason = "a symbol is below 704")]
    fn leaf(&mut self, i: usize, symbol: usize, count: u32) {
        self.keys[i] = (count << SYMBOL_BITS) | (SYMBOL_MASK - symbol as u32);
    }
}

/// Calls `f` with each symbol of `counts` that has a count, in order, and its count. Sixteen counts give one mask of
/// those above zero, so the cost follows the symbols in use more than the alphabet.
#[inline]
pub(super) fn each_counted(counts: &[u32], mut f: impl FnMut(usize, u32)) {
    let (chunks, rest) = counts.as_chunks::<16>();
    for (c, chunk) in chunks.iter().enumerate() {
        let mut used = 0_u32;
        for (k, &count) in chunk.iter().enumerate() {
            used |= u32::from(count != 0) << k;
        }
        while used != 0 {
            let k = used.trailing_zeros() as usize;
            used &= used - 1;
            f(16 * c + k, chunk[k]);
        }
    }
    for (k, &count) in rest.iter().enumerate() {
        if count != 0 {
            f(16 * chunks.len() + k, count);
        }
    }
}

/// Gives the `n` leaves of `tree` their codeword lengths, at most `limit`. A tree that is too deep starts again with
/// each count raised to at least 2, then 4, and so on. Two queues merge the leaves, sorted, and the inner nodes, in
/// the order they are made; a leaf goes first on a tie of counts, as in Google's encoder.
fn lengths(n: usize, limit: u32, depth: &mut [u8], tree: &mut Tree) {
    assert!(n > 0, "a code has a symbol");
    if n == 1 {
        depth[tree.symbol(0)] = 1;
        return;
    }
    let mut floor: u32 = 1;
    loop {
        if floor > 1 {
            for key in &mut tree.keys[..n] {
                *key = (*key).max(floor << SYMBOL_BITS | (*key & SYMBOL_MASK));
            }
        }
        tree.keys[..n].sort_unstable();
        // The floor stops by META_MAX, where all leaves have equal weight. Even then the sum fits u32.
        // The sentinel exceeds every node weight, and each node index is below 1,408.
        tree.keys[n] = u32::MAX;
        let (mut i, mut j) = (0, 0);
        for k in 0..n - 1 {
            tree.weights[k] = u32::MAX;
            let mut take = |tree: &Tree| {
                // A real leaf has a clear sign bit. The signed shift keeps the sentinel at u32::MAX.
                let leaf = (tree.keys[i].cast_signed() >> SYMBOL_BITS).cast_unsigned();
                let inner = tree.weights[j];
                if leaf <= inner {
                    i = i.wrapping_add(1);
                    (i.wrapping_sub(1), leaf)
                } else {
                    j = j.wrapping_add(1);
                    (n.wrapping_add(j).wrapping_sub(1), inner)
                }
            };
            let (a, wa) = take(tree);
            let (b, wb) = take(tree);
            tree.weights[k] = wa.wrapping_add(wb);
            #[expect(clippy::cast_possible_truncation, reason = "a node index is below 1,408")]
            let parent = n.wrapping_add(k) as u16;
            tree.parents[a] = parent;
            tree.parents[b] = parent;
        }
        // The root is the last inner node. Each other inner node is one below its parent, which comes later.
        tree.inner_depth[n - 2] = 0;
        for k in (0..n - 2).rev() {
            tree.inner_depth[k] = tree.inner_depth[usize::from(tree.parents[n.wrapping_add(k)]).wrapping_sub(n)] + 1;
        }
        let mut deepest = 0;
        for leaf in 0..n {
            let d = tree.inner_depth[usize::from(tree.parents[leaf]).wrapping_sub(n)] + 1;
            depth[tree.symbol(leaf)] = d;
            deepest = deepest.max(d);
        }
        if u32::from(deepest) <= limit {
            return;
        }
        floor *= 2;
    }
}

/// Gives `put` the canonical codeword of each of `symbols` with its length in `depth`, bit-reversed for the writer,
/// RFC 7932 Section 3.2. `symbols` is in order and holds each symbol with a length. A symbol of length 0 gets 0.
fn codewords(depth: &[u8], symbols: impl Iterator<Item = usize> + Clone, mut put: impl FnMut(usize, u16)) {
    let mut per_length = [0_u32; 16];
    for s in symbols.clone() {
        per_length[usize::from(depth[s])] += 1;
    }
    per_length[0] = 0;
    let mut next = [0_u32; 16];
    let mut code = 0;
    for len in 1..16 {
        code = (code + per_length[len - 1]) << 1;
        next[len] = code;
    }
    for s in symbols {
        let d = usize::from(depth[s]);
        if d == 0 {
            put(s, 0);
            continue;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a codeword of a complete code has its length in bits"
        )]
        let reversed = (next[d] as u16).reverse_bits() >> (16 - d);
        put(s, reversed);
        next[d] += 1;
    }
}

/// The codeword lengths of a code, and its symbols with a count. Only the lengths of those symbols are valid.
pub(super) struct Code {
    depth: [u8; ALPHABET_MAX],
    /// The symbols with a count, in order. With no such symbol, the first is 0.
    symbols: [u16; ALPHABET_MAX],
    count: usize,
}

impl Code {
    pub(super) const NEW: Self = Self {
        depth: [0; ALPHABET_MAX],
        symbols: [0; ALPHABET_MAX],
        count: 0,
    };

    fn symbols(&self) -> impl Iterator<Item = usize> + Clone {
        self.symbols[..self.count].iter().map(|&s| usize::from(s))
    }

    /// Gives `put` each symbol with a count, its codeword, and its length.
    pub(super) fn each(&self, mut put: impl FnMut(usize, u16, u8)) {
        codewords(&self.depth, self.symbols(), |s, bits| put(s, bits, self.depth[s]));
    }
}

/// Changes `counts`, the counts of the code `raw` up to its last symbol, so that their lengths form longer runs, which
/// the code length symbols 16 and 17 store in less. Long runs of equal or zero counts stay, and a stride of similar
/// counts takes their mean. Gives whether a count changed.
fn smooth(counts: &mut [u32], raw: &Code, good: &mut [bool; ALPHABET_MAX]) -> bool {
    const STREAK_LIMIT: usize = 1240;
    let nonzeros = raw.count;
    if nonzeros < 16 {
        return false;
    }
    let length = counts.len();
    let mut changed = false;
    let smallest = raw.symbols().map(|s| counts[s]).min().unwrap_or(0);
    if smallest < 4 && length - nonzeros < 6 {
        for i in 1..length - 1 {
            if counts[i - 1] != 0 && counts[i] == 0 && counts[i + 1] != 0 {
                counts[i] = 1;
                changed = true;
            }
        }
    }
    if nonzeros < 28 {
        return changed;
    }
    // Mark each run of at least 5 zeros, or of at least 7 equal counts.
    let good = &mut good[..length];
    good.fill(false);
    let mut start = 0;
    for run in counts.chunk_by(|a, b| a == b) {
        let end = start + run.len();
        if run.len() >= if run[0] == 0 { 5 } else { 7 } {
            good[start..end].fill(true);
        }
        start = end;
    }
    // Replace each stride of similar counts with their mean, in 24.8 fixed point.
    let mut stride = 0;
    let mut limit = 256 * (counts[0] as usize + counts[1] as usize + counts[2] as usize) / 3 + 420;
    let mut sum = 0;
    let mut i = 0;
    while i <= length {
        if i < length && i > 0 && good[i] && good[i - 1] {
            // Each count of a marked run after its first ends a stride of one, which changes nothing, and so does the
            // count after the run.
            i = good[i..].iter().position(|&g| !g).map_or(length, |k| i + k);
            stride = 1;
            continue;
        }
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
                let mean = mean as u32;
                let strided = &mut counts[i - stride..i];
                if strided.iter().any(|&c| c != mean) {
                    strided.fill(mean);
                    changed = true;
                }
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
        i += 1;
    }
    changed
}

/// Where the code length symbols of a code go: a list to write, or a count for a cost.
trait LengthOut {
    fn push(&mut self, symbol: u8, extra: u8);

    /// Puts the last `n` symbols in the opposite order.
    fn reverse(&mut self, n: usize);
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
}

impl LengthOut for LengthSymbols {
    #[inline]
    fn push(&mut self, symbol: u8, extra: u8) {
        self.symbols[self.len] = symbol;
        self.extra[self.len] = extra;
        self.len += 1;
    }

    #[inline]
    fn reverse(&mut self, n: usize) {
        self.symbols[self.len - n..self.len].reverse();
        self.extra[self.len - n..self.len].reverse();
    }
}

/// The count of each code length symbol of a code.
struct LengthCounts([u32; CODE_LENGTH_CODES]);

impl LengthOut for LengthCounts {
    #[inline]
    fn push(&mut self, symbol: u8, _: u8) {
        self.0[usize::from(symbol)] += 1;
    }

    #[inline]
    fn reverse(&mut self, _: usize) {}
}

/// Pushes `reps` repeats of `value` after `previous`.
#[inline]
fn repeat(out: &mut impl LengthOut, previous: u8, value: u8, mut reps: usize) {
    if previous != value {
        out.push(value, 0);
        reps -= 1;
    }
    if reps == 7 {
        out.push(value, 0);
        reps -= 1;
    }
    if reps < 3 {
        for _ in 0..reps {
            out.push(value, 0);
        }
    } else {
        run(out, REPEAT_PREVIOUS, 2, reps - 3);
    }
}

#[inline]
fn zeros(out: &mut impl LengthOut, mut reps: usize) {
    if reps == 11 {
        out.push(0, 0);
        reps -= 1;
    }
    if reps < 3 {
        for _ in 0..reps {
            out.push(0, 0);
        }
    } else {
        run(out, REPEAT_ZERO, 3, reps - 3);
    }
}

/// Pushes the repeat codes of a run, RFC 7932 Section 3.5: each code multiplies the run of the code before it, so
/// the code of the highest digits goes first.
#[inline]
fn run(out: &mut impl LengthOut, symbol: u8, bits: u32, mut reps: usize) {
    let mut n = 0;
    loop {
        #[expect(clippy::cast_possible_truncation, reason = "the extra bits are at most 3")]
        let digit = (reps & ((1 << bits) - 1)) as u8;
        out.push(symbol, digit);
        n += 1;
        reps >>= bits;
        if reps == 0 {
            break;
        }
        reps -= 1;
    }
    out.reverse(n);
}

/// The runs of the lengths of a code, in order: the zeros before each run, then a run of one length over adjacent
/// symbols. The zeros after the last symbol make no run.
pub(super) struct Runs {
    zeros: [u16; ALPHABET_MAX],
    lens: [u16; ALPHABET_MAX],
    values: [u8; ALPHABET_MAX],
    count: usize,
}

impl Runs {
    pub(super) const NEW: Self = Self {
        zeros: [0; ALPHABET_MAX],
        lens: [0; ALPHABET_MAX],
        values: [0; ALPHABET_MAX],
        count: 0,
    };
}

/// The code length symbols of `code`, a code of at least two symbols over `alphabet`. A code over more than 50
/// symbols uses repeats where they save.
fn length_symbols(code: &Code, alphabet: usize, runs: &mut Runs, out: &mut impl LengthOut) {
    // One pass lists the runs and counts those that a repeat can write.
    let symbols = &code.symbols[..code.count];
    let (mut reps_zero, mut reps_nonzero, mut count_zero, mut count_nonzero) = (0, 0, 1, 1);
    let (mut n, mut next, mut i) = (0, 0, 0);
    while i < symbols.len() {
        let first = usize::from(symbols[i]);
        let value = code.depth[first];
        let mut len = 1;
        while i + len < symbols.len()
            && usize::from(symbols[i + len]) == first + len
            && code.depth[first + len] == value
        {
            len += 1;
        }
        let zeros = first - next;
        if zeros >= 3 {
            reps_zero += zeros;
            count_zero += 1;
        }
        if len >= 4 {
            reps_nonzero += len;
            count_nonzero += 1;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a run is within the alphabet of 704 symbols"
        )]
        {
            runs.zeros[n] = zeros as u16;
            runs.lens[n] = len as u16;
        }
        runs.values[n] = value;
        n += 1;
        i += len;
        next = first + len;
    }
    runs.count = n;
    let rle_nonzero = alphabet > 50 && reps_nonzero > count_nonzero * 2;
    let rle_zero = alphabet > 50 && reps_zero > count_zero * 2;
    let mut previous = INITIAL_REPEATED_LENGTH;
    for k in 0..n {
        let (zero_run, value, len) = (usize::from(runs.zeros[k]), runs.values[k], usize::from(runs.lens[k]));
        if rle_zero {
            if zero_run > 0 {
                zeros(out, zero_run);
            }
        } else {
            for _ in 0..zero_run {
                out.push(0, 0);
            }
        }
        if rle_nonzero {
            repeat(out, previous, value, len);
        } else {
            for _ in 0..len {
                out.push(value, 0);
            }
        }
        previous = value;
    }
}

/// The scratch of the codes of one meta-block.
pub(super) struct Scratch {
    pub(super) tree: Tree,
    lengths: LengthSymbols,
    runs: Runs,
    smoothed: [u32; ALPHABET_MAX],
    good: [bool; ALPHABET_MAX],
}

impl Scratch {
    pub(super) const NEW: Self = Self {
        tree: Tree::NEW,
        lengths: LengthSymbols::NEW,
        runs: Runs::NEW,
        smoothed: [0; ALPHABET_MAX],
        good: [false; ALPHABET_MAX],
    };
}

/// Writes the complex prefix code `code` over `alphabet` symbols, RFC 7932 Section 3.5. A cost counts the code
/// length symbols without listing them.
fn store_complex<W: Sink>(code: &Code, alphabet: usize, w: &mut W, scratch: &mut Scratch) {
    let mut histogram = LengthCounts([0; CODE_LENGTH_CODES]);
    let symbols = &mut scratch.lengths;
    if W::STREAM {
        symbols.len = 0;
        length_symbols(code, alphabet, &mut scratch.runs, symbols);
        for &s in &symbols.symbols[..symbols.len] {
            histogram.0[usize::from(s)] += 1;
        }
    } else {
        length_symbols(code, alphabet, &mut scratch.runs, &mut histogram);
    }
    let histogram = histogram.0;
    let mut used = 0;
    for (symbol, &count) in histogram.iter().enumerate() {
        if count != 0 {
            scratch.tree.leaf(used, symbol, count);
            used += 1;
        }
    }
    let mut lengths = [0_u8; CODE_LENGTH_CODES];
    self::lengths(used, CODE_LENGTH_MAX, &mut lengths, &mut scratch.tree);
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
    if !W::STREAM {
        let symbols: u64 = histogram
            .iter()
            .zip(&lengths)
            .map(|(&c, &l)| u64::from(c) * u64::from(l))
            .sum();
        let extra =
            2 * u64::from(histogram[usize::from(REPEAT_PREVIOUS)]) + 3 * u64::from(histogram[usize::from(REPEAT_ZERO)]);
        put_count(w, symbols + extra);
        return;
    }
    let mut codes = [0_u16; CODE_LENGTH_CODES];
    codewords(&lengths, 0..CODE_LENGTH_CODES, |s, bits| codes[s] = bits);
    let symbols = &scratch.lengths;
    for (&s, &extra) in symbols.symbols[..symbols.len].iter().zip(&symbols.extra) {
        w.put(u32::from(lengths[usize::from(s)]), u64::from(codes[usize::from(s)]));
        match s {
            REPEAT_PREVIOUS => w.put(2, u64::from(extra)),
            REPEAT_ZERO => w.put(3, u64::from(extra)),
            _ => {}
        }
    }
}

/// Adds `bits` to a count of bits, in puts of at most 32.
fn put_count(w: &mut impl Sink, mut bits: u64) {
    while bits > 0 {
        let n = u32::try_from(bits).unwrap_or(32).min(32);
        w.put(n, 0);
        bits -= u64::from(n);
    }
}

/// Lists in `code` the symbols of `counts` with a count, without their lengths.
fn symbols_of(counts: &[u32], code: &mut Code) {
    let mut n = 0;
    each_counted(counts, |symbol, _| {
        #[expect(clippy::cast_possible_truncation, reason = "a symbol is below 704")]
        let s = symbol as u16;
        code.symbols[n] = s;
        n += 1;
    });
    code.count = n;
}

/// Gives the symbols that `code` lists their lengths from their counts in `histogram`, and gives the bits of the
/// symbols of `costs` with them. A code of one symbol takes no bits for it.
fn build(histogram: &[u32], costs: &[u32], code: &mut Code, tree: &mut Tree) -> u64 {
    let n = code.count;
    if n == 0 {
        code.symbols[0] = 0;
    }
    if n <= 1 {
        code.depth[usize::from(code.symbols[0])] = 0;
        return 0;
    }
    for (i, &s) in code.symbols[..n].iter().enumerate() {
        tree.leaf(i, usize::from(s), histogram[usize::from(s)]);
    }
    lengths(n, LENGTH_MAX, &mut code.depth, tree);
    code.symbols[..n]
        .iter()
        .map(|&s| u64::from(costs[usize::from(s)]) * u64::from(code.depth[usize::from(s)]))
        .sum()
}

/// Writes `code`, a code over `alphabet` symbols.
pub(super) fn store(code: &Code, alphabet: usize, w: &mut impl Sink, scratch: &mut Scratch) {
    let symbol_bits = usize::BITS - (alphabet - 1).leading_zeros();
    let count = code.count;
    if count <= 1 {
        w.put(4, 1);
        w.put(symbol_bits, u64::from(code.symbols[0]));
        return;
    }
    if count > 4 {
        store_complex(code, alphabet, w, scratch);
        return;
    }
    // A simple code lists its symbols by length, RFC 7932 Section 3.4.
    let mut used = [0_usize; 4];
    for (u, s) in used.iter_mut().zip(code.symbols()) {
        *u = s;
    }
    let used = &mut used[..count];
    let depth = &code.depth;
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

/// Builds the code of `histogram` into `depth` and `bits`, and writes it. The other entries of `depth` and `bits`
/// stay as they are.
pub(super) fn build_and_store(
    histogram: &[u32],
    alphabet: usize,
    depth: &mut [u8],
    bits: &mut [u16],
    w: &mut impl Sink,
    scratch: &mut Scratch,
) {
    let mut code = Code::NEW;
    symbols_of(histogram, &mut code);
    build(histogram, histogram, &mut code, &mut scratch.tree);
    code.each(|s, b, d| {
        depth[s] = d;
        bits[s] = b;
    });
    store(&code, alphabet, w, scratch);
}

/// The counts that a code takes its lengths from.
#[derive(Clone, Copy)]
pub(super) enum Lengths {
    /// The counts, or the counts that `smooth` evens out, whichever cost fewer bits.
    Best,
    /// The counts that `smooth` evens out, as in Google's encoder: one tree in place of two, and no count of the
    /// header bits.
    Smoothed,
}

/// Builds `code` from `counts`, or from the counts that `smooth` evens out for longer runs of code lengths,
/// whichever costs fewer bits with the symbols that it codes. Gives that cost, and the bits of the symbols alone.
pub(super) fn best_code(counts: &[u32], alphabet: usize, code: &mut Code, scratch: &mut Scratch) -> (u64, u64) {
    symbols_of(counts, code);
    let data = build(counts, counts, code, &mut scratch.tree);
    let raw_cost = header_bits(code, alphabet, scratch) + data;
    // `smooth` changes no histogram of fewer than 16 symbols, nor a count after the last symbol.
    if code.count < 16 {
        return (raw_cost, data);
    }
    let length = usize::from(code.symbols[code.count - 1]) + 1;
    let smoothed = &mut scratch.smoothed[..length];
    smoothed.copy_from_slice(&counts[..length]);
    if !smooth(smoothed, code, &mut scratch.good) {
        return (raw_cost, data);
    }
    let mut other = Code::NEW;
    symbols_of(&scratch.smoothed[..length], &mut other);
    let other_data = build(&scratch.smoothed[..length], counts, &mut other, &mut scratch.tree);
    let other_cost = header_bits(&other, alphabet, scratch) + other_data;
    if other_cost < raw_cost {
        *code = other;
        return (other_cost, other_data);
    }
    (raw_cost, data)
}

/// Builds `code` from the counts that `smooth` evens out, as Google's encoder does, and gives the bits of the
/// symbols of `counts` with it.
pub(super) fn smoothed_code(counts: &[u32], code: &mut Code, scratch: &mut Scratch) -> u64 {
    symbols_of(counts, code);
    if code.count >= 16 {
        let length = usize::from(code.symbols[code.count - 1]) + 1;
        let smoothed = &mut scratch.smoothed[..length];
        smoothed.copy_from_slice(&counts[..length]);
        if smooth(smoothed, code, &mut scratch.good) {
            symbols_of(&scratch.smoothed[..length], code);
            return build(&scratch.smoothed[..length], counts, code, &mut scratch.tree);
        }
    }
    build(counts, counts, code, &mut scratch.tree)
}

/// The bits of the code of `counts` without smoothing, with the symbols that it codes.
pub(super) fn raw_code(counts: &[u32], alphabet: usize, code: &mut Code, scratch: &mut Scratch) -> u64 {
    symbols_of(counts, code);
    let data = build(counts, counts, code, &mut scratch.tree);
    header_bits(code, alphabet, scratch) + data
}

/// The bits of the header of a code.
fn header_bits(code: &Code, alphabet: usize, scratch: &mut Scratch) -> u64 {
    let mut cost = Count(0);
    store(code, alphabet, &mut cost, scratch);
    cost.0
}
