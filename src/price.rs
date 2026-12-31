//! The prices of the ways to write data, in parts of a bit.

/// The unit of a price is a fraction of a bit.
pub(crate) const BIT: u32 = 256;

/// The base-two logarithm of 1 to 2^24 in units of 1/[`BIT`]. The bits of a float hold it, up to a curve. Unlike a count
/// of leading zeros, the conversion is one vector instruction on each target, so a loop over counts is vector code.
#[inline(always)]
#[expect(
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "a float holds each number to 2^24"
)]
pub(crate) const fn log2(x: u32) -> u32 {
    // The exponent, and the first eight bits of the fraction.
    let line = (x as i32 as f32).to_bits() >> 15;
    let part = line % BIT;
    // The curve is at most 0.086 above the line between two powers of two.
    let curve = (part.wrapping_mul(BIT - part) % (1 << 15)).wrapping_mul(88) >> 16;
    line.wrapping_sub(127 * BIT).wrapping_add(curve)
}

/// `N` words at the start of `words`.
pub(crate) fn array<'w, const N: usize>(words: &mut &'w mut [u32]) -> &'w mut [u32; N] {
    let part = words.split_off_mut(..N).and_then(|part| part.first_chunk_mut());
    part.expect("the workspace holds the words of the search")
}
