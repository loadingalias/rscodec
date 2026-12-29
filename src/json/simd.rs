use super::escape::{CHUNK, ROOM};

pub(super) const WHITESPACE: [u8; 16] = [
    b' ', 100, 100, 100, 17, 100, 113, 2, 100, b'\t', b'\n', 112, 100, b'\r', 100, 100,
];

pub(super) const STRUCTURAL: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b':', b'{', b',', b'}', 0, 0];

/// The change of each byte below 16 that has a short escape to the letter of its escape.
#[cfg(not(target_arch = "aarch64"))]
pub(super) static CHANGES: [u8; 16] = [
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    0,
    8 ^ b'b',
    9 ^ b't',
    10 ^ b'n',
    0,
    12 ^ b'f',
    13 ^ b'r',
    0,
    0,
];

/// The places that move a block by up to 63 bytes. A lookup of a place with the high bit gives no byte of the block.
static SHIFTS: [u8; 80] = {
    let (mut places, mut byte) = ([0x80; 80], 0);
    while byte < 16 {
        places[byte as usize] = byte;
        byte += 1;
    }
    places
};

/// The four blocks at the start of a text that ends with `last`. Each load stays in the text, and the places move its
/// bytes to their lanes.
#[inline(always)]
pub(super) fn blocks<'t>(text: &'t [u8], last: &'t [u8; 16]) -> [(&'t [u8; 16], &'static [u8; 16]); 4] {
    [16, 32, 48, 64].map(|end| {
        let block = text.get(end - 16..end).and_then(<[u8]>::first_chunk).unwrap_or(last);
        let past = end.saturating_sub(text.len());
        (block, SHIFTS[past % 64..].first_chunk().unwrap_or(&[0x80; 16]))
    })
}

/// The place of the backslash. A lookup of place 16 keeps the byte that is there.
const BACKSLASH: u8 = if cfg!(target_arch = "aarch64") { 16 } else { 8 };

/// For each set of eight bytes that need an escape: the places of the bytes of their form, and its length.
static PLACES: ([[u8; 16]; 256], [u8; 256]) = {
    let (mut places, mut lens) = ([[0; 16]; 256], [0_u8; 256]);
    let mut set = 0;
    while set < 256 {
        let (mut byte, mut at) = (0, 0);
        while byte < 8 {
            if set >> byte & 1 != 0 {
                places[set][at] = BACKSLASH;
                (at, lens[set]) = (at + 1, lens[set] + 1);
            }
            places[set][at] = byte;
            (byte, at, lens[set]) = (byte + 1, at + 1, lens[set] + 1);
        }
        set += 1;
    }
    (places, lens)
};

/// Writes the form of a chunk with no `\u` escape, and gives the length of the form of its first `count` bytes. `escaped`
/// has a bit for each of these bytes that needs an escape. `store` writes eight bytes of the chunk to their places, and
/// the backslashes.
#[inline(always)]
pub(super) fn place(
    escaped: u64,
    count: usize,
    out: &mut [u8; ROOM],
    store: impl Fn(usize, &[u8; 16], &mut [u8; 16]),
) -> usize {
    let (places, lens) = &PLACES;
    let mut at = 0;
    for (eight, set) in escaped.to_le_bytes().map(usize::from).into_iter().enumerate() {
        if let Some(dest) = out[at % (2 * CHUNK)..].first_chunk_mut() {
            store(eight, &places[set], dest);
        }
        at += usize::from(lens[set]);
    }
    at - (CHUNK - count)
}
