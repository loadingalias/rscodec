//! The copy of a short text, and the search for a byte that needs an escape, in one step.

use super::{CHUNK, form};

cfg_select! {
    target_arch = "x86_64" => {
        use crate::json::x86::clean;
    }
    all(target_arch = "aarch64", target_feature = "neon") => {
        use crate::json::aarch64::clean;
    }
    all(target_arch = "wasm32", target_feature = "simd128") => {
        use crate::json::wasm32::clean;
    }
    _ => {
        #[inline(always)]
        fn clean(blocks: &[[u8; 16]]) -> bool {
            const ONES: u64 = u64::from_ne_bytes([1; 8]);
            let (words, _) = blocks.as_flattened().as_chunks();
            let found = words.iter().fold(0, |found, &word| {
                let word = u64::from_ne_bytes(word);
                // The high bit of the first byte below the limit, if one is.
                let below = |word: u64, limit: u64| word.wrapping_sub(ONES * limit) & !word;
                // The change of a bit puts the quote after the control characters.
                found | below(word ^ (ONES * 2), 0x21) | below(word ^ (ONES * u64::from(b'\\')), 1)
            });
            found & ONES << 7 == 0
        }
    }
}

/// Copies a text of `N` to `2 * N` bytes to an output of its length, and tells whether no byte needs an escape. The two
/// parts can overlap.
#[inline(always)]
fn copy_ends<const N: usize>(text: &[u8], out: &mut [u8]) -> Option<bool> {
    let parts = [*text.first_chunk::<N>()?, *text.last_chunk::<N>()?];
    *out.first_chunk_mut()? = parts[0];
    *out.last_chunk_mut()? = parts[1];
    // Twice, so that parts of four bytes fill a block.
    let parts = [parts; 2];
    let (blocks, _) = parts.as_flattened().as_flattened().as_chunks();
    Some(clean(blocks))
}

/// Copies a text of at most a chunk to an output of its length. Tells whether it did, and no byte needs an escape.
#[inline(always)]
pub(super) fn copy(text: &[u8], out: &mut [u8]) -> bool {
    match text.len() {
        0 => true,
        1..4 => {
            let (middle, last) = (text.len() / 2, text.len() - 1);
            let bytes = (text[0], text[middle], text[last]);
            (out[0], out[middle], out[last]) = bytes;
            form(bytes.0).1 | form(bytes.1).1 | form(bytes.2).1 == 1
        }
        4..8 => copy_ends::<4>(text, out) == Some(true),
        8..16 => copy_ends::<8>(text, out) == Some(true),
        16..=32 => copy_ends::<16>(text, out) == Some(true),
        33..=CHUNK => copy_ends::<32>(text, out) == Some(true),
        _ => false,
    }
}
