//! Length-limited prefix codes for the encoder, and their canonical codewords.
//!
//! A code starts as a minimum-redundancy code from the in-place method of Moffat and Katajainen. Then the
//! codewords that pass the limit move up the tree until the code is complete again, as in zlib.

/// The most symbols of an alphabet: the literal and length alphabet with its two symbols that no stream holds.
const SYMBOLS_MAX: usize = 288;

/// A symbol fits in the low bits of a sort key, below its frequency.
const SYMBOL_BITS: u32 = 9;

/// The frequencies that a counting sort orders exactly. Higher ones share the last bucket, which a comparison
/// sort orders.
const BUCKETS: usize = 64;

/// The work arrays of [`lengths`], which the encoder keeps, so no call clears them.
#[derive(Debug)]
pub(super) struct Scratch {
    keys: [u32; SYMBOLS_MAX],
    sorted: [u32; SYMBOLS_MAX],
    /// The weights, and the slot after the last that [`minimum_redundancy`] reads.
    depths: [u32; SYMBOLS_MAX + 1],
}

impl Scratch {
    pub(super) const NEW: Self = Self {
        keys: [0; SYMBOLS_MAX],
        sorted: [0; SYMBOLS_MAX],
        depths: [0; SYMBOLS_MAX + 1],
    };
}

/// The lengths of a complete prefix code for `freqs`, with no codeword longer than `len_max`, into `lens`.
/// A symbol of frequency 0 gets no codeword. If fewer than two symbols occur, two symbols get a codeword of
/// one bit, so the code is complete for each decoder. Gives the symbols with a codeword, in order, at the
/// start of `used`, and their count.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a symbol is below 288, and a codeword length at most 15"
)]
pub(super) fn lengths(freqs: &[u32], len_max: u32, lens: &mut [u8], used: &mut [u16], scratch: &mut Scratch) -> usize {
    assert!(
        freqs.len() <= SYMBOLS_MAX
            && lens.len() == freqs.len()
            && used.len() == freqs.len()
            && (1..=15).contains(&len_max),
        "an alphabet of DEFLATE"
    );
    lens.fill(0);
    // Each key holds a frequency above its symbol, so a sort orders by frequency, then by symbol. A small
    // block uses few symbols, so groups of 8 unused symbols take one test.
    let keys = &mut scratch.keys;
    let mut n = 0;
    let (groups, rest) = freqs.as_chunks::<8>();
    let groups = groups.iter().map(|group| &group[..]).chain([rest]);
    for (first, group) in (0..).step_by(8).zip(groups) {
        let any = group.iter().fold(0, |any, &freq| any | freq);
        if any == 0 {
            continue;
        }
        assert!(any < 1 << (32 - SYMBOL_BITS), "a frequency fits its key");
        for (symbol, &freq) in (first..).zip(group) {
            keys[n] = freq << SYMBOL_BITS | symbol;
            used[n] = symbol as u16;
            n += usize::from(freq > 0);
        }
    }
    if n < 2 {
        let symbol = if n == 1 { used[0] } else { 0 };
        let other = u16::from(symbol == 0);
        lens[usize::from(symbol)] = 1;
        lens[usize::from(other)] = 1;
        (used[0], used[1]) = (symbol.min(other), symbol.max(other));
        return 2;
    }
    let keys = sort(&keys[..n], &mut scratch.sorted[..n]);
    let depths = &mut scratch.depths[..=n];
    for (depth, key) in depths.iter_mut().zip(keys.iter()) {
        *depth = key >> SYMBOL_BITS;
    }
    minimum_redundancy(depths);
    let depths = &depths[..n];
    // The count of each length, with each codeword past the limit at the limit.
    let mut counts = [0u32; 16];
    for &depth in depths.iter() {
        counts[depth.min(len_max) as usize] += 1;
    }
    // Each codeword at the limit that passed it raised the Kraft sum. Each step moves a shorter leaf one
    // level down, with a leaf from the limit as its sibling, and lowers the sum by one unit of the limit.
    let full = 1u32 << len_max;
    let mut kraft: u32 = (1..=len_max).map(|len| counts[len as usize] << (len_max - len)).sum();
    while kraft > full {
        let mut len = len_max as usize - 1;
        while counts[len] == 0 {
            len -= 1;
        }
        counts[len] -= 1;
        counts[len + 1] += 2;
        counts[len_max as usize] -= 1;
        kraft -= 1;
    }
    // The least frequent symbols get the longest codewords.
    let mut keys = keys.iter();
    for len in (1..=len_max).rev() {
        for key in keys.by_ref().take(counts[len as usize] as usize) {
            lens[*key as usize & 0x1ff] = len as u8;
        }
    }
    n
}

/// Sorts `keys`, which are in order of their symbols, into `sorted`. A counting sort by frequency keeps the
/// order of the symbols, so it gives the order of the keys. A small block has small frequencies, so most keys
/// need no comparison. Many keys share a frequency, so the two halves of the keys count and move with separate
/// counters, which do not wait for each other. The keys of the first half go first in each bucket.
fn sort<'s>(keys: &[u32], sorted: &'s mut [u32]) -> &'s [u32] {
    let bucket = |key: u32| ((key >> SYMBOL_BITS) as usize).min(BUCKETS - 1);
    let (first, second) = keys.split_at(keys.len() / 2);
    let mut starts = [[0u16; BUCKETS]; 2];
    for (&a, &b) in first.iter().zip(second) {
        starts[0][bucket(a)] += 1;
        starts[1][bucket(b)] += 1;
    }
    if let Some(&b) = second.get(first.len()) {
        starts[1][bucket(b)] += 1;
    }
    let mut start = 0;
    for bucket in 0..BUCKETS {
        let (a, b) = (starts[0][bucket], starts[1][bucket]);
        (starts[0][bucket], starts[1][bucket]) = (start, start + a);
        start += a + b;
    }
    let mut place = |half: usize, key: u32| {
        let at = &mut starts[half][bucket(key)];
        sorted[usize::from(*at)] = key;
        *at += 1;
    };
    for (&a, &b) in first.iter().zip(second) {
        place(0, a);
        place(1, b);
    }
    if let Some(&b) = second.get(first.len()) {
        place(1, b);
    }
    // The last bucket starts where the one before it ends.
    let last = usize::from(starts[1][BUCKETS - 2]);
    sorted[last..].sort_unstable();
    sorted
}

/// Turns the weights of `a`, sorted from the smallest, into the depths of their leaves in a minimum-redundancy
/// code: Moffat and Katajainen, "In-Place Calculation of Minimum-Redundancy Codes" (1995). `a` holds at
/// least two weights and one slot after them, and the deepest leaf is at `a[0]`.
#[expect(clippy::cast_possible_truncation, reason = "a node index is below 288")]
fn minimum_redundancy(a: &mut [u32]) {
    let n = a.len() - 1;
    // Phase 1: each internal node takes the two smallest of the leaves left and the internal nodes made.
    // A consumed internal node keeps the index of its parent. Each choice is a select, not a branch, because
    // the weights of the leaves and the nodes interleave as the data does. The slot after the leaves and each
    // node not made yet weigh the most, so a choice never takes them.
    a[n] = u32::MAX;
    let (mut leaf, mut root) = (0, 0);
    for next in 0..n - 1 {
        let mut sum = 0u32;
        for _ in 0..2 {
            let leaf_weight = a[leaf];
            let root_weight = if root < next { a[root] } else { u32::MAX };
            let take_root = root_weight < leaf_weight;
            sum = sum.wrapping_add(if take_root { root_weight } else { leaf_weight });
            a[root] = if take_root { next as u32 } else { a[root] };
            root += usize::from(take_root);
            leaf += usize::from(!take_root);
        }
        a[next] = sum;
    }
    // Phase 2: the depth of each internal node from the depth of its parent.
    a[n - 2] = 0;
    for next in (0..n - 2).rev() {
        a[next] = a[a[next] as usize] + 1;
    }
    // Phase 3: the depth of each leaf, from the count of internal nodes at each depth.
    let (mut avail, mut depth) = (1usize, 0u32);
    let (mut root, mut next) = (n - 1, n);
    while avail > 0 {
        let mut used = 0;
        while root > 0 && a[root - 1] == depth {
            used += 1;
            root -= 1;
        }
        while avail > used {
            next -= 1;
            a[next] = depth;
            avail -= 1;
        }
        avail = 2 * used;
        depth += 1;
    }
}

/// The canonical codewords of `lens` (RFC 1951 §3.2.2), bit-reversed, because the stream holds the first bit
/// of a codeword in the low bit.
#[expect(clippy::cast_possible_truncation, reason = "a codeword has at most 15 bits")]
pub(super) const fn codewords(lens: &[u8], codes: &mut [u16]) {
    let mut counts = [0u32; 16];
    let mut i = 0;
    while i < lens.len() {
        counts[lens[i] as usize] += 1;
        i += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; 16];
    let mut len = 1;
    while len < 16 {
        next[len] = (next[len - 1] + counts[len - 1]) << 1;
        len += 1;
    }
    let mut i = 0;
    while i < lens.len() {
        let len = lens[i] as usize;
        if len > 0 {
            codes[i] = (next[len].reverse_bits() >> (32 - len)) as u16;
            next[len] += 1;
        }
        i += 1;
    }
}

/// The canonical codewords of the symbols `used`, in order, with their lengths in `lens`, as [`codewords`]
/// gives them. Only the codewords of `used` change.
#[expect(clippy::cast_possible_truncation, reason = "a codeword has at most 15 bits")]
pub(super) fn used_codewords(used: &[u16], lens: &[u8], codes: &mut [u16]) {
    let mut counts = [0u32; 16];
    for &symbol in used {
        counts[usize::from(lens[usize::from(symbol)])] += 1;
    }
    let mut next = [0u32; 16];
    for len in 2..16 {
        next[len] = (next[len - 1] + counts[len - 1]) << 1;
    }
    for &symbol in used {
        let len = usize::from(lens[usize::from(symbol)]);
        codes[usize::from(symbol)] = (next[len].reverse_bits() >> (32 - len)) as u16;
        next[len] += 1;
    }
}
