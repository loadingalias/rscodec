//! Literal meta-blocks, for data where copies are rare, such as images and sampled signals. Such a meta-block holds
//! one command of literals, and codes each literal by a context of the two bytes before it, RFC 7932 Section 7: a
//! context mode, and a map of the 64 contexts of the mode to a few codes.

use super::super::tables::{LUT0, LUT1, LUT2};
use super::history::InputBytes;
use super::split::{bits, log2};

/// The literal context modes of RFC 7932 Section 7.1 that the encoder writes, by their codes in the stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Msb6 = 1,
    Utf8 = 2,
    Signed = 3,
}

/// The context of a literal after the bytes `p1` and `p2`.
#[inline]
pub(super) fn context(mode: Mode, p1: u8, p2: u8) -> usize {
    match mode {
        Mode::Msb6 => usize::from(p1 >> 2),
        Mode::Utf8 => usize::from(LUT0[usize::from(p1)] | LUT1[usize::from(p2)]),
        Mode::Signed => usize::from((LUT2[usize::from(p1)] << 3) | LUT2[usize::from(p2)]),
    }
}

/// The literal contexts of a meta-block: a mode, the code of each of its 64 contexts, and the count of codes.
#[derive(Clone, Copy)]
pub(super) struct Map {
    pub(super) mode: Mode,
    pub(super) codes: [u8; 64],
    pub(super) count: usize,
}

/// The contexts of a mode.
pub(super) const CONTEXTS: usize = 64;

/// The words of the counts of the signal test: a row for each context.
pub(super) const TEST_WORDS: usize = CONTEXTS * 256;

/// The symbols in use of a row of counts, a bit for each.
fn in_use(row: &[u32; 256]) -> [u64; 4] {
    let mut mask = [0_u64; 4];
    for (m, chunk) in mask.iter_mut().zip(row.as_chunks::<64>().0) {
        for (i, &c) in chunk.iter().enumerate() {
            *m |= u64::from(c != 0) << i;
        }
    }
    mask
}

/// The estimated bits of a code of the sum of the histograms `a` and `b`, whose symbols in use are `mask`: their
/// Shannon bits, and for the header 4 bits for each symbol in use and 16 for the code.
fn cost(a: &[u32; 256], b: Option<&[u32; 256]>, mask: [u64; 4]) -> i64 {
    let (mut sum, mut each, mut used) = (0_u64, 0_u64, 0_i64);
    for (k, &m) in mask.iter().enumerate() {
        let mut left = m;
        while left != 0 {
            let s = k * 64 + left.trailing_zeros() as usize;
            left &= left - 1;
            let c = a[s] + b.map_or(0, |b| b[s]);
            sum += u64::from(c);
            each += u64::from(c) * log2(c);
            used += 1;
        }
    }
    let shannon = if sum == 0 {
        0
    } else {
        (sum * u32::try_from(sum).map_or(32 << 16, log2)).saturating_sub(each)
    };
    #[expect(clippy::cast_possible_wrap, reason = "a cost of at most 2^24 symbols is below 2^50")]
    let shannon = shannon as i64;
    shannon + bits(16 + 4 * used)
}

/// The counts of the literals of each context, a row of 256 words for each of the 64 contexts, with the contexts in
/// use. A context takes its row only when its first literal comes, so a short meta-block clears only those.
pub(super) struct Counts<'a> {
    pub(super) words: &'a mut [u32],
    pub(super) touched: u64,
}

impl Counts<'_> {
    /// Counts the literals of `bytes` after `p1` and `p2`, and gives the last two bytes.
    #[inline]
    pub(super) fn add(&mut self, mode: Mode, bytes: &[u8], p1: u8, p2: u8) -> (u8, u8) {
        let rows = self.words.as_chunks_mut::<256>().0;
        let rows: &mut [[u32; 256]; CONTEXTS] = (&mut rows[..CONTEXTS]).try_into().expect("a row for each context");
        let touched = &mut self.touched;
        let mut count = |c: usize, b: u8| {
            if *touched & (1 << c) == 0 {
                *touched |= 1 << c;
                rows[c] = [0; 256];
            }
            rows[c][usize::from(b)] += 1;
        };
        // The mode is chosen once for the bytes, so the loop has no branch on it.
        let (mut p1, mut p2) = (p1, p2);
        match mode {
            Mode::Msb6 => {
                for &b in bytes {
                    count(context(Mode::Msb6, p1, p2), b);
                    (p2, p1) = (p1, b);
                }
            }
            Mode::Utf8 => {
                for &b in bytes {
                    count(context(Mode::Utf8, p1, p2), b);
                    (p2, p1) = (p1, b);
                }
            }
            Mode::Signed => {
                // The context of the next literal is the class of this one above the class of the one before.
                let mut c = context(Mode::Signed, p1, p2);
                for &b in bytes {
                    count(c, b);
                    c = (usize::from(LUT2[usize::from(b)]) << 3) | (c >> 3);
                }
                if let [.., x, y] = bytes {
                    (p2, p1) = (*x, *y);
                } else if let [y] = bytes {
                    (p2, p1) = (p1, *y);
                }
            }
        }
        (p1, p2)
    }
}

/// The runs of a window that the choice of its kind reads: all of it up to 2 KiB, else 8 runs of 256 bytes spread
/// over it, which follow a change of the data within the window better than its start does.
const RUNS: usize = 8;
const RUN: usize = 256;

/// The bytes at the start of a window that the test of its copies reads, and the bits of the hash of that test.
const REPEAT_SAMPLE: usize = 1 << 12;
const REPEAT_BITS: u32 = 10;

/// The bytes at the start of a window that the test of its changes reads.
pub(super) const CHANGE_SAMPLE: usize = 512;

/// One byte beyond the repeat sample distinguishes a longer window from a short stream.
pub(super) const SIGNAL_PREFIX: usize = REPEAT_SAMPLE + 1;

/// Whether the samples of `sample` change slowly: at one of the distances 1 to 4, the size of a sample in bytes, at
/// least 3 in 10 bytes differ by at most 1 from the byte before. In the first 512 bytes of the windows of the C305
/// inputs, at least 46 in 100 bytes of each signal do, and at most 20 in 100 of the other windows that have few
/// repeats. The test reads each byte 4 times with no table, so it comes first.
pub(super) fn changes_slowly(sample: &[u8]) -> bool {
    (1..=4).any(|distance| {
        let later = sample.get(distance..).unwrap_or_default();
        // A sum of at most 512 flags. Without a check of its overflow, the compiler turns it into vector code.
        let mut near = 0_u32;
        for (&x, &y) in later.iter().zip(sample) {
            near = near.wrapping_add(u32::from(x.abs_diff(y) <= 1));
        }
        !later.is_empty() && near as usize * 10 >= later.len() * 3
    })
}

/// Whether `window`, after `p1` and `p2`, is a sampled signal with few copies, such as an image: its bytes change
/// slowly, fewer than 1 in 100 positions of its first 4 KiB start a repeat of 6 bytes, and the signed contexts of
/// its runs, the sign and size classes of the two bytes before each literal, code them in less than 90% of the
/// estimated bits of the UTF-8 contexts of the parse. Such data gains little from copies, so a meta-block of
/// literals codes it in fewer bytes than a parse, in a small part of the time. Most data fails one of the first
/// two tests, which cost less.
///
/// A run of one value counts as a repeat only in a window of at most 4 KiB. On the C305 inputs, windows of 512 B in
/// tables of executables pass the second test, and their runs of padding fail the first. In a longer window, a run
/// is a border or a header of an image, and the contexts code it in almost no bits. `test` holds `TEST_WORDS` words,
/// all zero, which stay zero after the test.
pub(super) fn is_signal(window: &[u8], p1: u8, p2: u8, test: &mut [u32]) -> bool {
    let len = window.len();
    let probes = window[..len.min(REPEAT_SAMPLE)].array_windows::<6>().len();
    if has_repeats(window, probes.div_ceil(100)) {
        return false;
    }
    let runs = if len <= RUNS * RUN { (1, len) } else { (RUNS, RUN) };
    let [signed, utf8] = estimates(window, runs, (p1, p2), test);
    signed * 10 < utf8 * 9
}

/// Tests the repeat limit once per 32 positions in the fixed prefix.
fn has_repeats(window: &[u8], limit: usize) -> bool {
    let len = window.len();
    let sample = &window[..len.min(REPEAT_SAMPLE)];
    let mut table = [u16::MAX; 1 << REPEAT_BITS];
    let mut windows = sample.array_windows::<6>().enumerate();
    let mut repeats = 0;
    while repeats < limit && windows.len() != 0 {
        for (i, six) in windows.by_ref().take(32) {
            let four = u32::from_le_bytes([six[0], six[1], six[2], six[3]]);
            let h = (four.wrapping_mul(0x1E35_A7BD) >> (32 - REPEAT_BITS)) as usize;
            let earlier = usize::from(table[h]);
            #[expect(clippy::cast_possible_truncation, reason = "a position of the sample is below 2^12")]
            let here = i as u16;
            table[h] = here;
            repeats += usize::from(
                earlier != usize::from(u16::MAX)
                    && sample[earlier..earlier + 6] == *six
                    && (len <= REPEAT_SAMPLE || six.iter().any(|&b| b != six[0])),
            );
        }
    }
    repeats >= limit
}

/// Tests the high nibbles of the next 512 bytes against two models trained on the last 2 KiB.
/// A conditional model must save at least one bit per eight bytes. Frequent copies keep the parse.
pub(super) fn predicts_high_bits(data: impl InputBytes, end: usize) -> bool {
    const TRAIN: usize = 2048;
    let mut scratch = [0; TRAIN];
    let train = data.sample(end - TRAIN, TRAIN, &mut scratch);
    if has_repeats(train, TRAIN / 16 + 1) {
        return false;
    }
    let high = |b: u8| usize::from(b >> 4);
    // One count per symbol also gives an unseen nibble a price on the held-out input.
    let mut pairs = [[1_u32; 16]; 16];
    let (mut before, mut after) = ([16_u32; 16], [1_u32; 16]);
    for &[a, b] in train.array_windows::<2>() {
        pairs[high(a)][high(b)] += 1;
        before[high(a)] += 1;
        after[high(b)] += 1;
    }
    let total = log2(2047 + 16);
    let (mut plain, mut conditional) = (0, 0);
    let mut previous = train[TRAIN - 1];
    for &b in data.parts(end, CHANGE_SAMPLE).into_iter().flatten() {
        plain += total - log2(after[high(b)]);
        conditional += log2(before[high(previous)]) - log2(pairs[high(previous)][high(b)]);
        previous = b;
    }
    conditional + CHANGE_SAMPLE as u64 * (1 << 13) < plain
}

/// Estimates bits per byte for literal codes in 16 groups of preceding bytes.
/// Eight runs of 512 bytes sample the parsed prefix. The counts return to zero.
pub(super) fn literal_rate(data: impl InputBytes, from: usize, len: usize, test: &mut [u32]) -> u64 {
    const GROUPS: usize = 16;
    const BYTES: usize = 512;
    let rows = &mut test[..GROUPS * 256];
    let mut totals = [0_u32; GROUPS];
    let stride = (len - BYTES - 1) / (RUNS - 1);
    let mut scratch = [0; BYTES + 1];
    for k in 0..RUNS {
        let sample = data.sample(from + k * stride, BYTES + 1, &mut scratch);
        for &[previous, byte] in sample.array_windows::<2>() {
            let group = usize::from(previous >> 4);
            rows[group * 256 + usize::from(byte)] += 1;
            totals[group] += 1;
        }
    }
    let mut cost = 0;
    for (bins, total) in rows.as_chunks_mut::<256>().0.iter_mut().zip(totals) {
        if total == 0 {
            continue;
        }
        let mut used = 0;
        cost += u64::from(total) * log2(total);
        for n in bins.iter_mut().filter(|n| **n != 0) {
            cost -= u64::from(*n) * log2(*n);
            used += 1;
            *n = 0;
        }
        // Miller's entropy correction adds (used - 1) / (2 ln 2) bits to a sample.
        cost += (used - 1) * 47_274;
    }
    cost / (RUNS * BYTES) as u64
}

/// The symbols of one context in an estimate: the sum of count times log2 of count, the count of the symbols, and
/// the symbols in use.
#[derive(Clone, Copy)]
struct Sum {
    each: u64,
    total: u32,
    used: u32,
}

/// The estimated bits of `runs` of `window`, after the bytes `before`, with a code for each context of the signed
/// mode, and of the UTF-8 mode: the Shannon bits of each context, and for its header 4 bits for each symbol in use
/// and 16 for the code. `test` holds 64 rows of counts, all zero, and they are zero again after the estimates.
///
/// One pass counts each byte in a row of each mode: the signed count in the low half of a word, and the UTF-8 count
/// in the high half. A run holds at most 2,048 bytes, so each half holds its count. A second pass takes each count
/// when it first meets it, and clears it, so the work follows the bytes of the runs, not the 64 contexts.
fn estimates(window: &[u8], runs: (usize, usize), before: (u8, u8), test: &mut [u32]) -> [i64; 2] {
    const HALF: u32 = 0xFFFF;
    let rows = test.as_chunks_mut::<256>().0;
    let rows: &mut [[u32; 256]; CONTEXTS] = (&mut rows[..CONTEXTS]).try_into().expect("a row for each context");
    let (count, size) = runs;
    let step = window.len() / count;
    let start = |k: usize| {
        let at = k * step;
        let (p1, p2) = match at {
            0 => before,
            1 => (window[0], before.0),
            _ => (window[at - 1], window[at - 2]),
        };
        (&window[at..at + size], p1, p2)
    };
    for k in 0..count {
        let (bytes, mut p1, mut p2) = start(k);
        for &b in bytes {
            let b_at = usize::from(b);
            rows[context(Mode::Signed, p1, p2)][b_at] += 1;
            rows[context(Mode::Utf8, p1, p2)][b_at] += 1 << 16;
            (p2, p1) = (p1, b);
        }
    }
    let mut sums = [[Sum {
        each: 0,
        total: 0,
        used: 0,
    }; CONTEXTS]; 2];
    let take = |sum: &mut Sum, n: u32| {
        sum.each += u64::from(n) * log2(n);
        sum.total += n;
        sum.used += 1;
    };
    for k in 0..count {
        let (bytes, mut p1, mut p2) = start(k);
        for &b in bytes {
            let b_at = usize::from(b);
            let signed = context(Mode::Signed, p1, p2);
            let word = rows[signed][b_at];
            if word & HALF != 0 {
                take(&mut sums[0][signed], word & HALF);
                rows[signed][b_at] = word & !HALF;
            }
            let utf8 = context(Mode::Utf8, p1, p2);
            let word = rows[utf8][b_at];
            if word >> 16 != 0 {
                take(&mut sums[1][utf8], word >> 16);
                rows[utf8][b_at] = word & HALF;
            }
            (p2, p1) = (p1, b);
        }
    }
    sums.map(|mode| {
        mode.iter()
            .filter(|sum| sum.total != 0)
            .map(|sum| {
                let shannon = (u64::from(sum.total) * log2(sum.total)).saturating_sub(sum.each);
                #[expect(clippy::cast_possible_wrap, reason = "a cost of at most 2^11 symbols is below 2^32")]
                let shannon = shannon as i64;
                shannon + bits(16 + 4 * i64::from(sum.used))
            })
            .sum()
    })
}

/// Merges the counts of the contexts in use into codes: while merging two neighbors in context order saves bits,
/// merges the pair that saves most. Neighbors share a part of their context, so their literals are alike. Moves
/// the counts of each code to the front of the words, and gives the code of each context and the count of codes.
pub(super) fn cluster(counts: &mut Counts<'_>, mode: Mode) -> Map {
    let touched = counts.touched;
    let rows = counts.words.as_chunks_mut::<256>().0;
    // The contexts that hold the counts of a code, in order, and the code that holds each context.
    let mut heads = [0_u8; CONTEXTS];
    let mut owner = [0_u8; CONTEXTS];
    let mut n = 0;
    for (c, o) in owner.iter_mut().enumerate() {
        if touched & (1 << c) != 0 {
            #[expect(clippy::cast_possible_truncation, reason = "a context is below 64")]
            let head = c as u8;
            heads[n] = head;
            *o = head;
            n += 1;
        }
    }
    let at = |c: u8| usize::from(c);
    // The symbols in use of each code, by its head, so that a cost reads only those.
    let mut masks = [[0_u64; 4]; CONTEXTS];
    let mut costs = [0_i64; CONTEXTS];
    for i in 0..n {
        let row = &rows[at(heads[i])];
        masks[at(heads[i])] = in_use(row);
        costs[i] = cost(row, None, masks[at(heads[i])]);
    }
    // The bits that merging the code `i` with the next one adds.
    let delta = |rows: &[[u32; 256]], masks: &[[u64; 4]], heads: &[u8], costs: &[i64], i: usize| {
        let (a, b) = (at(heads[i]), at(heads[i + 1]));
        let mask = [0, 1, 2, 3].map(|k| masks[a][k] | masks[b][k]);
        cost(&rows[a], Some(&rows[b]), mask) - costs[i] - costs[i + 1]
    };
    let mut deltas = [i64::MAX; CONTEXTS];
    for (i, d) in deltas.iter_mut().enumerate().take(n.saturating_sub(1)) {
        *d = delta(rows, &masks, &heads, &costs, i);
    }
    while n > 1 {
        let (i, &d) = deltas[..n - 1]
            .iter()
            .enumerate()
            .min_by_key(|&(_, d)| *d)
            .expect("two codes have a pair");
        if d >= 0 {
            break;
        }
        let (a, b) = (heads[i], heads[i + 1]);
        // The heads go up, so the row of `b` comes after the row of `a`.
        let (low, high) = rows.split_at_mut(at(b));
        for (x, y) in low[at(a)].iter_mut().zip(&high[0]) {
            *x += y;
        }
        masks[at(a)] = [0, 1, 2, 3].map(|k| masks[at(a)][k] | masks[at(b)][k]);
        for o in &mut owner {
            if *o == b {
                *o = a;
            }
        }
        heads.copy_within(i + 2..n, i + 1);
        costs.copy_within(i + 2..n, i + 1);
        deltas.copy_within(i + 2..n, i + 1);
        n -= 1;
        costs[i] = cost(&rows[at(a)], None, masks[at(a)]);
        if i + 1 < n {
            deltas[i] = delta(rows, &masks, &heads, &costs, i);
        }
        deltas[n - 1] = i64::MAX;
        if i > 0 {
            deltas[i - 1] = delta(rows, &masks, &heads, &costs, i - 1);
        }
    }
    // The heads go up, so the counts of code k move down to row k, past no head that comes later.
    let mut codes = [0_u8; CONTEXTS];
    for (k, &head) in heads[..n].iter().enumerate() {
        rows[k] = rows[at(head)];
        for (c, &o) in owner.iter().enumerate() {
            if touched & (1 << c) != 0 && o == head {
                #[expect(clippy::cast_possible_truncation, reason = "a code is below 64")]
                let code = k as u8;
                codes[c] = code;
            }
        }
    }
    Map {
        mode,
        codes,
        count: n.max(1),
    }
}
