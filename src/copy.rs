/// Copies `src` to `dest` of the same length. Most values of a message are short, and a call of `memcpy` for each one
/// took more time than its copy. Two moves of a fixed size, which can overlap, copy each length to 64.
#[inline(always)]
pub(crate) fn copy(dest: &mut [u8], src: &[u8]) {
    match src.len() {
        // The nested `match` makes at most four comparisons for each length.
        len @ ..16 => match len {
            8.. => copy_ends::<8>(dest, src),
            4.. => copy_ends::<4>(dest, src),
            0 => {}
            _ => {
                for at in [0, len / 2, len - 1] {
                    dest[at] = src[at];
                }
            }
        },
        16..=32 => copy_ends::<16>(dest, src),
        33..=64 => copy_ends::<32>(dest, src),
        _ => dest.copy_from_slice(src),
    }
}

/// Copies the first and the last `N` bytes of `src`, which has `N` to `2 * N` bytes, to `dest`.
#[inline(always)]
fn copy_ends<const N: usize>(dest: &mut [u8], src: &[u8]) {
    for at in [0, src.len() - N] {
        dest[at..at + N].copy_from_slice(&src[at..at + N]);
    }
}
