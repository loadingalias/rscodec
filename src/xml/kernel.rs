//! The byte classes of the reader, and the kernels that find them in blocks of 64 bytes.

use super::{NAME_PART, holds};
use crate::cpu::{Caps, Timing};

/// A class of bytes that ends a scan of the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    /// `<`, `&`, `]`, and carriage return: each byte that ends character data or that it decodes.
    Text,
    /// `<`, `&`, `"`, `'`, tab, line feed, and carriage return: each byte that ends an attribute value
    /// or that it decodes.
    Value,
    /// Each byte that is not an ASCII `NameChar`, and the colon, which ends a prefix.
    NameEnd,
}

impl Class {
    pub(super) const fn has(self, byte: u8) -> bool {
        match self {
            Self::Text => matches!(byte, b'<' | b'&' | b']' | b'\r'),
            Self::Value => matches!(byte, b'<' | b'&' | b'"' | b'\'' | b'\t' | b'\n' | b'\r'),
            Self::NameEnd => !holds(NAME_PART, byte),
        }
    }
}

/// The masks of the classes of 64 bytes from a block start, in the order of [`Class`]. Bit `i`
/// describes the byte at `start + i`. After the end of the text, a mask holds the bits of a space.
pub(super) type Masks = [u64; 3];

/// For each low nibble, the one byte with that nibble among `members`, or a byte with another nibble.
/// A byte is a member when its entry equals it.
const fn by_low_nibble(members: &[u8]) -> [u8; 16] {
    let mut table = [0; 16];
    let mut nibble: u8 = 0;
    while nibble < 16 {
        table[nibble as usize] = !nibble;
        nibble += 1;
    }
    let mut index = 0;
    while index < members.len() {
        let member = members[index];
        let entry = &mut table[(member & 15) as usize];
        assert!(*entry == !(member & 15), "one member for each low nibble");
        *entry = member;
        index += 1;
    }
    table
}

/// The bytes of [`Class::Text`] other than carriage return, which has the low nibble of `]`.
pub(super) const TEXT: [u8; 16] = by_low_nibble(b"<&]");
/// The bytes of [`Class::Value`].
pub(super) const VALUE: [u8; 16] = by_low_nibble(b"<&\"'\t\n\r");
/// The control bytes of the `Char` production.
pub(super) const ALLOWED: [u8; 16] = by_low_nibble(b"\t\n\r");
/// The bytes other than control bytes that the writer escapes or checks in text: the lead byte 0xef of
/// U+FFFE and U+FFFF, and carriage return, which a reader would change.
pub(super) const ESCAPE_TEXT: [u8; 16] = by_low_nibble(b"<&>\r\xef");
/// The bytes that the writer escapes or checks in an attribute value.
pub(super) const ESCAPE_VALUE: [u8; 16] = by_low_nibble(b"<&>\"\t\n\r\xef");

// An ASCII `NameChar` other than the colon is a byte whose two entries share a bit. Bit 0: `A` to `O` and `a` to
// `o`. Bit 1: `P` to `Z` and `p` to `z`. Bit 2: `-` and `.`. Bit 3: `_`. Bit 4: `0` to `9`.
/// The bits of the `NameChar` bytes other than the colon with each low nibble.
pub(super) const NAME_LOW: [u8; 16] = [18, 19, 19, 19, 19, 19, 19, 19, 19, 19, 3, 1, 1, 5, 5, 9];
/// The bits of the `NameChar` bytes other than the colon with each high nibble. No byte outside ASCII has one.
pub(super) const NAME_HIGH: [u8; 16] = [0, 0, 4, 16, 1, 10, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0];

const _: () = {
    let mut byte = 0;
    loop {
        let (low, high) = ((byte & 15) as usize, (byte >> 4) as usize);
        assert!((NAME_LOW[low] & NAME_HIGH[high] == 0) == Class::NameEnd.has(byte));
        assert!((TEXT[low] == byte || byte == b'\r') == Class::Text.has(byte));
        assert!((VALUE[low] == byte) == Class::Value.has(byte));
        assert!((byte < 0x20 && ALLOWED[low] != byte) == (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r')));
        let control = byte < 0x20;
        let text = ESCAPE_TEXT[low] == byte || control && ALLOWED[low] != byte;
        assert!(text == super::write::special::<false>(byte));
        assert!((ESCAPE_VALUE[low] == byte || control) == super::write::special::<true>(byte));
        if byte == u8::MAX {
            break;
        }
        byte += 1;
    }
};

/// A kernel of the reader, chosen once for each document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kernel {
    /// Scalar loops: the reference.
    Portable,
    /// AVX-512 BW. VBMI2 marks the CPUs that keep their clock with AVX-512.
    #[cfg(target_arch = "x86_64")]
    Avx512,
    #[cfg(target_arch = "x86_64")]
    Avx2,
    #[cfg(target_arch = "aarch64")]
    Neon,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    Simd128,
}

impl Kernel {
    pub(super) const ALL: &[Self] = &[
        #[cfg(target_arch = "x86_64")]
        Self::Avx512,
        #[cfg(target_arch = "x86_64")]
        Self::Avx2,
        #[cfg(target_arch = "aarch64")]
        Self::Neon,
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        Self::Simd128,
        Self::Portable,
    ];

    pub(super) const fn needs(self) -> (Caps, Timing) {
        #[cfg(target_arch = "aarch64")]
        use crate::cpu::aarch64::NEON;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        use crate::cpu::wasm32::SIMD128;
        #[cfg(target_arch = "x86_64")]
        use crate::cpu::x86::{AVX2, AVX512BW, AVX512VBMI2};
        let features = match self {
            Self::Portable => Caps::NONE,
            #[cfg(target_arch = "x86_64")]
            Self::Avx512 => AVX512BW.union(AVX512VBMI2),
            #[cfg(target_arch = "x86_64")]
            Self::Avx2 => AVX2,
            #[cfg(target_arch = "aarch64")]
            Self::Neon => NEON,
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            Self::Simd128 => SIMD128,
        };
        (features, Timing::Public)
    }

    crate::cpu::choice!(Portable);

    /// The fastest kernel of this CPU.
    #[inline(always)]
    pub(super) fn of_cpu() -> Self {
        Self::chosen(Timing::Public)
    }

    /// The classifier of the kernel. The portable kernel has none: its scans test each byte.
    pub(super) fn masks(self) -> Option<Classify> {
        match self {
            Self::Portable => None,
            #[cfg(target_arch = "x86_64")]
            Self::Avx512 => Some(super::x86::masks_avx512),
            #[cfg(target_arch = "x86_64")]
            Self::Avx2 => Some(super::x86::masks_avx2),
            #[cfg(target_arch = "aarch64")]
            Self::Neon => Some(super::aarch64::masks),
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            Self::Simd128 => Some(super::wasm32::masks),
        }
    }

    /// The offset of the first character of `text` outside the `Char` production. In UTF-8 these
    /// are the control bytes other than tab, line feed, and carriage return, and U+FFFE and U+FFFF.
    #[expect(
        unsafe_code,
        reason = "a `Kernel` other than the portable one is chosen only on a CPU that has its features"
    )]
    pub(super) fn non_char(self, text: &str) -> Option<usize> {
        let suspect: Option<Suspect> = match self {
            Self::Portable => None,
            #[cfg(target_arch = "x86_64")]
            Self::Avx512 => Some(super::x86::suspect_avx512),
            #[cfg(target_arch = "x86_64")]
            Self::Avx2 => Some(super::x86::suspect_avx2),
            #[cfg(target_arch = "aarch64")]
            Self::Neon => Some(super::aarch64::suspect),
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            Self::Simd128 => Some(super::wasm32::suspect),
        };
        let bytes = text.as_bytes();
        let mut from = 0;
        loop {
            // SAFETY: as above.
            let start = from + suspect.map_or(0, |suspect| unsafe { suspect(&bytes[from..]) });
            let end = bytes.len().min(start + 64);
            let found = (start..end).find(|&at| match bytes[at] {
                byte @ ..0x20 => !matches!(byte, b'\t' | b'\n' | b'\r'),
                0xef => matches!(bytes.get(at + 1..at + 3), Some([0xbf, 0xbe | 0xbf])),
                _ => false,
            });
            if found.is_some() || end == bytes.len() {
                return found;
            }
            from = end;
        }
    }
}

/// Writes the masks of the block of a text that starts at an offset, which is less than the length of
/// the text. A store of each mask lets the scan load it with no wait on a wider load.
pub(super) type Classify = unsafe fn(&[u8], usize, &mut Masks);

/// The offset of the first block of 64 bytes that holds a control byte other than tab, line feed, and
/// carriage return, or the byte 0xef. Else the offset of the last short block.
type Suspect = unsafe fn(&[u8]) -> usize;
