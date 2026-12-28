//! Length-limited prefix codes for the DEFLATE and Zstandard encoders.
//!
//! A code starts as a minimum-redundancy code from the method of Moffat and Katajainen. Then the
//! codewords that pass the limit move up the tree until the code is complete again, as in zlib.

/// The most symbols of an alphabet: the literal and length alphabet with its two symbols that no stream holds.
const SYMBOLS_MAX: usize = 288;

/// A symbol fits in the low bits of a sort key, below its frequency.
const SYMBOL_BITS: u32 = 9;

/// The frequencies that a counting sort orders exactly. Higher ones share the last bucket, which a comparison
/// sort orders.
const BUCKETS: usize = 64;

/// The symbols of an alphabet in the order of their frequencies, and the tree of their prefix code. The encoder keeps it,
/// so no call clears the arrays.
#[derive(Debug)]
pub(crate) struct Ranking {
    /// The sort keys, and after the sort the internal nodes of the tree.
    keys: [u32; SYMBOLS_MAX],
    sorted: [u32; SYMBOLS_MAX],
    /// The weights in order, and two more that no choice takes.
    weights: [u32; SYMBOLS_MAX + 2],
    /// The first node that no node before each node took.
    firsts: [u16; SYMBOLS_MAX],
    /// The symbols with a codeword.
    count: usize,
    /// The internal nodes at each depth of the tree.
    depths: [u32; 16],
}

impl Ranking {
    pub(crate) const NEW: Self = Self {
        keys: [0; SYMBOLS_MAX],
        sorted: [0; SYMBOLS_MAX],
        weights: [0; SYMBOLS_MAX + 2],
        firsts: [0; SYMBOLS_MAX],
        count: 0,
        depths: [0; 16],
    };

    /// Ranks the symbols of `freqs`. A symbol of frequency 0 gets no codeword. If fewer than two symbols occur, two symbols
    /// get one, so the code is complete for each decoder. Gives the symbols with a codeword, in order, at the start of
    /// `used`, and their count.
    #[expect(clippy::cast_possible_truncation, reason = "a symbol is below 288")]
    pub(crate) fn rank(&mut self, freqs: &[u32], used: &mut [u16]) -> usize {
        assert!(
            freqs.len() <= SYMBOLS_MAX && used.len() == freqs.len(),
            "an alphabet of at most 288 symbols"
        );
        // Each key holds a frequency above its symbol, so a sort orders by frequency, then by symbol. A small
        // block uses few symbols, so groups of 8 unused symbols take one test.
        let keys = &mut self.keys;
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
        while n < 2 {
            let symbol = u16::from(n == 1 && used[0] == 0);
            (keys[n], used[n]) = (u32::from(symbol), symbol);
            n += 1;
            used[..n].sort_unstable();
        }
        let sorted = sort(&keys[..n], &mut self.sorted[..n]);
        let weights = &mut self.weights[..n + 2];
        weights[n..].fill(u32::MAX);
        for (weight, key) in weights.iter_mut().zip(sorted) {
            *weight = key >> SYMBOL_BITS;
        }
        self.count = n;
        self.depths = node_depths(weights, &mut keys[..n], &mut self.firsts[..n]);
        n
    }

    /// Puts the lengths of a complete prefix code for the ranked symbols into `lens`, with no codeword longer than
    /// `len_max`. Gives the count of the codewords of each length.
    #[expect(clippy::cast_possible_truncation, reason = "a codeword length is at most 15")]
    pub(crate) fn lengths(&self, len_max: u32, lens: &mut [u8]) -> [u32; 16] {
        assert!((1..=15).contains(&len_max), "a limit of at most 15 bits");
        lens.fill(0);
        // The children of the nodes above each length that are not nodes. The codewords past the limit are at the limit.
        let mut counts = [0u32; 16];
        counts[len_max as usize] = self.count as u32;
        for len in 1..len_max as usize {
            counts[len] = 2 * self.depths[len - 1] - self.depths[len];
            counts[len_max as usize] -= counts[len];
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
        let mut keys = self.sorted[..self.count].iter();
        for len in (1..=len_max).rev() {
            for key in keys.by_ref().take(counts[len as usize] as usize) {
                lens[*key as usize & 0x1ff] = len as u8;
            }
        }
        counts
    }
}

/// Sorts `keys`, which are in order of their symbols, into `sorted`. A counting sort by frequency keeps the
/// order of the symbols, so it gives the order of the keys. A small block has small frequencies, so most keys
/// need no comparison.
fn sort<'s>(keys: &[u32], sorted: &'s mut [u32]) -> &'s [u32] {
    let bucket = |key: u32| ((key >> SYMBOL_BITS) as usize).min(BUCKETS - 1);
    let mut starts = [0u16; BUCKETS];
    for &key in keys {
        starts[bucket(key)] += 1;
    }
    let mut start = 0;
    for count in &mut starts {
        (start, *count) = (start + *count, start);
    }
    for &key in keys {
        let at = &mut starts[bucket(key)];
        sorted[usize::from(*at)] = key;
        *at += 1;
    }
    // The last bucket starts where the one before it ends.
    let last = usize::from(starts[BUCKETS - 2]);
    sorted[last..].sort_unstable();
    sorted
}

/// Counts the internal nodes at each depth of a minimum-redundancy code, up to depth 15. `weights` holds at least two
/// weights in order, and then two of `u32::MAX`. The leaves and the nodes are two queues, as in the method of Moffat
/// and Katajainen, "In-Place Calculation of Minimum-Redundancy Codes" (1995).
#[expect(clippy::cast_possible_truncation, reason = "a node index is below 288")]
fn node_depths(weights: &[u32], nodes: &mut [u32], firsts: &mut [u16]) -> [u32; 16] {
    let top = nodes.len() - 2;
    // Each new node takes the two smallest of the leaves and the nodes that are left. A node not made yet weighs the
    // most. The three choices are selects, not branches, because the weights interleave as the data does.
    nodes.fill(u32::MAX);
    let (mut leaf, mut node) = (0, 0);
    for new in 0..=top {
        let (b, a) = (weights[leaf + 1], weights[leaf]);
        let (d, c) = (nodes[node + 1], nodes[node]);
        let (leaves, both) = (b <= c, d < a);
        let sum = if both { c.wrapping_add(d) } else { a.wrapping_add(c) };
        nodes[new] = if leaves { a.wrapping_add(b) } else { sum };
        firsts[new] = node as u16;
        leaf += 1 + usize::from(leaves) - usize::from(both);
        node += 1 + usize::from(both) - usize::from(leaves);
    }
    // A queue keeps its order. So the nodes at one depth are next to one another, and before them are the nodes one
    // level deeper, from the first that the first of them takes.
    let (mut first, mut end) = (top, top + 1);
    core::array::from_fn(|_| {
        let count = end - first;
        (first, end) = (usize::from(firsts[first]), first);
        count as u32
    })
}
