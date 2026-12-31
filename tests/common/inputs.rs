//! Inputs that the tests of several codecs share.

/// Bytes with no structure, from a fixed seed.
pub(crate) fn random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Random bytes that repeat every `period` bytes.
pub(crate) fn far(len: usize, period: usize) -> Vec<u8> {
    random(period, 7).into_iter().cycle().take(len).collect()
}
