//! Canonical prefix-code tables. One lookup on the low bits of the bit buffer gives the meaning of the
//! next codeword and the number of bits to consume.
//!
//! An entry is a `u32`. Bits 0..6 hold the bits to consume: a whole codeword and its extra bits, or the
//! index bits of the main table. Bits 6..8 are zero. Bits 8..12 hold the length of the codeword, or the
//! index bits of a subtable. Bits 12..16 hold the kind, and bits 16..32 the value.

/// The value is a literal.
pub(super) const LITERAL: u32 = 1 << 12;
/// The value is the start of the subtable of the longer codewords with this prefix.
pub(super) const LINK: u32 = 1 << 14;
/// The end of the block with value 0, or a symbol that no stream can hold with value 1.
pub(super) const SPECIAL: u32 = 1 << 15;
const INVALID: u32 = SPECIAL | 1 << 16;
/// A distance symbol that no stream can hold. Its distance is 0, so the one distance check of the main loop
/// refuses it too.
const DIST_INVALID: u32 = SPECIAL;

/// The alphabets of RFC 1951 §3.2.5 and §3.2.7.
#[derive(Clone, Copy)]
pub(super) enum Alphabet {
    /// The code-length alphabet of a dynamic header.
    Codes,
    Litlen,
    Dist,
}

impl Alphabet {
    /// The entry of each symbol without its codeword: the kind, the value, and the extra bits in the
    /// consume field. A codeword of `len` bits adds `len << 8 | len`.
    const fn results(self) -> &'static [u32] {
        match self {
            Self::Codes => &CODES_RESULTS,
            Self::Litlen => &LITLEN_RESULTS,
            Self::Dist => &DIST_RESULTS,
        }
    }
}

const CODES_RESULTS: [u32; 19] = results(Alphabet::Codes);
const LITLEN_RESULTS: [u32; 288] = results(Alphabet::Litlen);
const DIST_RESULTS: [u32; 32] = results(Alphabet::Dist);

pub(super) const LENGTH_BASE: [u32; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
pub(super) const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
pub(super) const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
pub(super) const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

#[inline(always)]
pub(super) const fn consume(entry: u32) -> u32 {
    entry & 0x3f
}

/// The length of the codeword of an entry that is no literal, or the index bits of a subtable. Bits 12 and 13
/// of such an entry are zero, so the count has 6 bits, and a shift by it needs no mask on x86_64.
#[inline(always)]
pub(super) const fn codeword(entry: u32) -> u32 {
    (entry >> 8) & 0x3f
}

#[inline(always)]
pub(super) const fn value(entry: u32) -> u32 {
    entry >> 16
}

#[inline(always)]
pub(super) const fn literal(entry: u32) -> u8 {
    entry.to_le_bytes()[2]
}

/// The entries of [`Alphabet::results`].
#[expect(clippy::cast_possible_truncation, reason = "a symbol is below 288")]
const fn results<const N: usize>(alphabet: Alphabet) -> [u32; N] {
    let mut results = [0; N];
    let mut symbol = 0;
    while symbol < N {
        results[symbol] = match alphabet {
            // A repeat holds its extra bits, so one unit reads them with its codeword.
            Alphabet::Codes if symbol < 16 => (symbol as u32) << 16,
            Alphabet::Codes => (symbol as u32) << 16 | [2, 3, 7][symbol - 16],
            Alphabet::Litlen if symbol < 256 => LITERAL | (symbol as u32) << 16,
            Alphabet::Litlen if symbol == 256 => SPECIAL,
            Alphabet::Litlen if symbol <= 285 => LENGTH_BASE[symbol - 257] << 16 | LENGTH_EXTRA[symbol - 257],
            Alphabet::Dist if symbol < 30 => DIST_BASE[symbol] << 16 | DIST_EXTRA[symbol],
            Alphabet::Litlen => INVALID,
            Alphabet::Dist => DIST_INVALID,
        };
        symbol += 1;
    }
    results
}

/// The index in a table of the bit-reversed `code` of `len` bits, as the bit buffer holds it.
const fn reversed(code: u32, len: u32) -> usize {
    (code.reverse_bits() >> (32 - len)) as usize
}

/// Fills `table` for the codeword lengths `lens` and returns the bits of its main table, at most
/// `bits_max`. A distance table always has `bits_max` bits, so the fast loop masks a distance with a
/// constant. Codewords longer than the main table go to subtables after it. `None` means that the
/// lengths are no prefix code: oversubscribed, or incomplete with a codeword longer than one bit.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a symbol is below 288, a codeword length below 16, and a table index below 2,342"
)]
pub(super) const fn build(table: &mut [u32], lens: &[u8], alphabet: Alphabet, bits_max: u32) -> Option<u32> {
    // Read backward so each list of equal-length codes gives its symbols in canonical order.
    let mut first = [u16::MAX; 16];
    let mut next_symbol = [0u16; 288];
    let mut count = [0u32; 16];
    let mut end = lens.len();
    while end >= 8 {
        let (prefix, _) = lens.split_at(end);
        let bytes = prefix.last_chunk::<8>().expect("the prefix has eight lengths");
        // After adding 127, each nonzero byte has its high bit set. Lengths up to 15 prevent carries between bytes.
        let word = u64::from_be_bytes(*bytes);
        let mut present = (word + 0x7f7f_7f7f_7f7f_7f7f) & 0x8080_8080_8080_8080;
        while present != 0 {
            let symbol = end - 1 - (present.trailing_zeros() >> 3) as usize;
            let len = lens[symbol] as usize;
            next_symbol[symbol] = first[len];
            first[len] = symbol as u16;
            count[len] += 1;
            present &= present - 1;
        }
        end -= 8;
    }
    while end > 0 {
        end -= 1;
        let len = lens[end] as usize;
        if len != 0 {
            next_symbol[end] = first[len];
            first[len] = end as u16;
            count[len] += 1;
        }
    }
    let mut left: i64 = 1;
    let mut max = 0;
    let mut len = 1;
    while len <= 15 {
        left = 2 * left - count[len] as i64;
        if left < 0 {
            return None;
        }
        if count[len] > 0 {
            max = len;
        }
        len += 1;
    }
    // RFC 1951 allows one codeword of one bit, as zlib does. Any other incomplete code refuses.
    if left > 0 && max > 1 {
        return None;
    }
    // The bits that decide each codeword of the main table.
    let used = if max == 0 {
        1
    } else if (max as u32) < bits_max {
        max as u32
    } else {
        bits_max
    };
    let bits = if matches!(alphabet, Alphabet::Dist) {
        bits_max
    } else {
        used
    };
    // The main table grows from 2 entries, by length: each codeword is written once at its length, and
    // each doubling copies the filled half, as in libdeflate. Entries that no codeword fills keep the
    // invalid marker of the first 2, which consumes the bits that decide it.
    let results = alphabet.results();
    let invalid = if matches!(alphabet, Alphabet::Dist) {
        DIST_INVALID
    } else {
        INVALID
    };
    table[0] = invalid | used << 8 | used;
    table[1] = table[0];
    let mut size = 2usize;
    let mut code = 0u32;
    let mut len = 1;
    while len <= bits {
        while size < 1 << len {
            size = double(table, size);
        }
        let mut symbol = first[len as usize] as usize;
        while symbol < next_symbol.len() {
            table[reversed(code, len)] = results[symbol] + (len << 8 | len);
            code += 1;
            symbol = next_symbol[symbol] as usize;
        }
        code <<= 1;
        len += 1;
    }
    // The longer codewords go to subtables after the main table.
    let mut next = 1usize << bits;
    let (mut prefix, mut start, mut sub_bits) = (usize::MAX, 0usize, 0u32);
    while len as usize <= max {
        let mut symbol = first[len as usize] as usize;
        while symbol < next_symbol.len() {
            let reversed = reversed(code, len);
            if reversed & ((1 << bits) - 1) != prefix {
                prefix = reversed & ((1 << bits) - 1);
                // The subtable grows until its codewords fill its space, as in zlib's inflate_table.
                sub_bits = len - bits;
                let mut room = 1i64 << sub_bits;
                while bits + sub_bits < max as u32 {
                    room -= count[(bits + sub_bits) as usize] as i64;
                    if room <= 0 {
                        break;
                    }
                    sub_bits += 1;
                    room <<= 1;
                }
                start = next;
                next += 1 << sub_bits;
                if next > table.len() {
                    return None;
                }
                table[prefix] = LINK | (start as u32) << 16 | sub_bits << 8 | bits;
            }
            let entry = results[symbol] + (len << 8 | len);
            let mut index = reversed >> bits;
            while index < 1 << sub_bits {
                table[start + index] = entry;
                index += 1 << (len - bits);
            }
            code += 1;
            symbol = next_symbol[symbol] as usize;
            count[len as usize] -= 1;
        }
        code <<= 1;
        len += 1;
    }
    Some(bits)
}

/// Widens a literal and length table of `bits` main bits to [`LITLEN_BITS`], so the main loop masks each
/// index with a constant. A table of fewer bits has no subtables, so each doubling repeats it.
pub(super) const fn widen(table: &mut [u32], mut bits: u32) -> u32 {
    while bits < LITLEN_BITS {
        double(table, 1 << bits);
        bits += 1;
    }
    bits
}

/// Copies the first `size` entries after themselves and returns the new size.
const fn double(table: &mut [u32], size: usize) -> usize {
    let (filled, rest) = table.split_at_mut(size);
    rest.split_at_mut(size).0.copy_from_slice(filled);
    2 * size
}

/// The bits of the main tables, and the entries that the main table and the subtables of these bits
/// need, from zlib's `enough`.
pub(super) const LITLEN_BITS: u32 = 11;
pub(super) const DIST_BITS: u32 = 8;
pub(super) const LITLEN_ENOUGH: usize = 2342;
pub(super) const DIST_ENOUGH: usize = 402;

/// The literal and length table and the distance table of one block. One reference reaches both.
pub(super) struct Tables {
    pub(super) litlen: [u32; LITLEN_ENOUGH],
    pub(super) dist: [u32; DIST_ENOUGH],
}

/// The longest match. Each length entry decodes to at most this, which the unchecked copies of the main
/// loop need: a base and all of its extra bits.
pub(super) const MATCH_MAX: usize = 258;
const _: () = {
    let mut i = 0;
    while i < LENGTH_BASE.len() {
        assert!(LENGTH_BASE[i] as usize + (1 << LENGTH_EXTRA[i]) - 1 <= MATCH_MAX);
        i += 1;
    }
};

/// The tables of the fixed code of RFC 1951 §3.2.6, built at compile time. They have the size of the dynamic
/// tables and [`LITLEN_BITS`] main bits, so the loops read both with the same constant bounds and mask.
pub(super) static FIXED: Tables = {
    let mut lens = [8u8; 288];
    let mut symbol = 144;
    while symbol < 288 {
        lens[symbol] = match symbol {
            144..256 => 9,
            256..280 => 7,
            _ => 8,
        };
        symbol += 1;
    }
    let mut fixed = Tables {
        litlen: [0; LITLEN_ENOUGH],
        dist: [0; DIST_ENOUGH],
    };
    assert!(matches!(build(&mut fixed.litlen, &lens, Alphabet::Litlen, 9), Some(9)));
    assert!(widen(&mut fixed.litlen, 9) == LITLEN_BITS);
    assert!(matches!(
        build(&mut fixed.dist, &[5; 32], Alphabet::Dist, DIST_BITS),
        Some(DIST_BITS)
    ));
    fixed
};
