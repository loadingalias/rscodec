//! The constant tables of RFC 7932. The context tables, the dictionary, and the transforms come from the text
//! of the RFC, and each matched the CRC-32 that the RFC gives for it.

/// The static dictionary of RFC 7932 Appendix A: 122,784 bytes with CRC-32 `0x5136cb04`.
pub(super) static DICTIONARY: &[u8; 122_784] = include_bytes!("dictionary.bin");

/// The bits of the word index for each word length, RFC 7932 Appendix A. Lengths below 4 have no words.
pub(super) const NDBITS: [u8; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

/// The offset in the dictionary of the words of each length.
pub(super) const DOFFSET: [u32; 25] = {
    let mut offsets = [0; 25];
    let mut len = 4;
    while len < 24 {
        #[expect(clippy::cast_possible_truncation, reason = "a length is below 25")]
        let words = (len as u32) * (1 << NDBITS[len]);
        offsets[len + 1] = offsets[len] + words;
        len += 1;
    }
    offsets
};

/// The longest dictionary word after a transform: a word of 24 bytes, a prefix of 5, and a suffix of 8.
const WORD_MAX: usize = 24 + 5 + 8;

/// The buffer of a transformed word: room to write its parts in fixed sizes of 8, 24, and 8 bytes, and to read the
/// whole word in chunks of 16.
pub(super) const WORD_BUFFER: usize = WORD_MAX.next_multiple_of(16);

/// The base and the extra bits of each insert length code, RFC 7932 Section 5.
pub(super) const INSERT: [(u32, u32); 24] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 1),
    (8, 1),
    (10, 2),
    (14, 2),
    (18, 3),
    (26, 3),
    (34, 4),
    (50, 4),
    (66, 5),
    (98, 5),
    (130, 6),
    (194, 7),
    (322, 8),
    (578, 9),
    (1090, 10),
    (2114, 12),
    (6210, 14),
    (22594, 24),
];

/// The base and the extra bits of each copy length code, RFC 7932 Section 5.
pub(super) const COPY: [(u32, u32); 24] = [
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 1),
    (12, 1),
    (14, 2),
    (18, 2),
    (22, 3),
    (30, 3),
    (38, 4),
    (54, 4),
    (70, 5),
    (102, 5),
    (134, 6),
    (198, 7),
    (326, 8),
    (582, 9),
    (1094, 10),
    (2118, 24),
];

/// The base and the extra bits of each block count code, RFC 7932 Section 6.
pub(super) const BLOCK_COUNT: [(u32, u32); 26] = [
    (1, 2),
    (5, 2),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 3),
    (41, 3),
    (49, 4),
    (65, 4),
    (81, 4),
    (97, 4),
    (113, 5),
    (145, 5),
    (177, 5),
    (209, 5),
    (241, 6),
    (305, 6),
    (369, 7),
    (497, 8),
    (753, 9),
    (1265, 10),
    (2289, 11),
    (4337, 12),
    (8433, 13),
    (16625, 24),
];

/// The insert code and the copy code of each 64 insert-and-copy symbols, RFC 7932 Section 5. The low bits of a
/// symbol add to both codes.
const COMMAND_CELLS: [(u8, u8); 11] = [
    (0, 0),
    (0, 8),
    (0, 0),
    (0, 8),
    (8, 0),
    (8, 8),
    (0, 16),
    (16, 0),
    (8, 16),
    (16, 8),
    (16, 16),
];

/// The symbols below this use the last distance, with no distance symbol: the first two cells.
pub(super) const IMPLICIT_END: u32 = 128;

/// A command prefix leaf. The low four bits hold the prefix length. The other fields also fit the single-symbol code.
#[derive(Clone, Copy)]
pub(super) struct CommandEntry(pub(super) u32);

impl CommandEntry {
    pub(super) const fn code_bits(self) -> u32 {
        self.0 & 15
    }

    pub(super) const fn copy_base(self) -> u32 {
        self.0 >> 4 & 0xfff
    }

    pub(super) const fn symbol(self) -> u32 {
        self.0 >> 16 & 0x3ff
    }

    pub(super) const fn copy_bits(self) -> u32 {
        self.0 >> 26 & 31
    }

    pub(super) const fn has_direct_insert(self) -> bool {
        self.0 >> 31 != 0
    }
}

/// A command leaf and the insert length fields for the general case.
#[derive(Clone, Copy)]
pub(super) struct Command {
    pub(super) entry: CommandEntry,
    pub(super) insert_base: u16,
    pub(super) insert_bits: u8,
}

impl Command {
    pub(super) fn extra_bits(self) -> u32 {
        u32::from(self.insert_bits) + self.entry.copy_bits()
    }
}

/// The lengths of each of the 704 insert-and-copy symbols, so one load decodes a symbol.
pub(super) static COMMANDS: [Command; 704] = {
    let mut commands = [Command {
        entry: CommandEntry(0),
        insert_base: 0,
        insert_bits: 0,
    }; 704];
    let mut sym = 0;
    while sym < 704 {
        let (insert_cell, copy_cell) = COMMAND_CELLS[sym >> 6];
        let (insert_base, insert_bits) = INSERT[insert_cell as usize + (sym >> 3 & 7)];
        let (copy_base, copy_bits) = COPY[copy_cell as usize + (sym & 7)];
        #[expect(
            clippy::cast_possible_truncation,
            reason = "RFC 7932 has 704 commands, insert bases up to 22,594, and at most 24 extra bits per length"
        )]
        let command = Command {
            entry: CommandEntry(
                ((insert_bits == 0) as u32) << 31 | copy_bits << 26 | (sym as u32) << 16 | copy_base << 4,
            ),
            insert_base: insert_base as u16,
            insert_bits: insert_bits as u8,
        };
        commands[sym] = command;
        sym += 1;
    }
    commands
};

/// The bit positions of the two literal context contributions, RFC 7932 Section 7.1.
/// In each mode, the low six bits select the recent byte's contribution.
#[derive(Clone, Copy)]
pub(super) struct LiteralContext {
    shift: u32,
    older_mask: u32,
}

impl LiteralContext {
    pub(super) fn new(mode: usize) -> Self {
        Self {
            shift: [16, 18, 24, 4][mode],
            older_mask: if mode < 2 { 0 } else { 7 },
        }
    }

    pub(super) const fn classes(self, entry: u32) -> u32 {
        entry >> self.shift
    }

    pub(super) const fn older(self, classes: u32) -> u32 {
        (classes >> 6) & self.older_mask
    }
}

/// Each leaf holds the literal in bits 16 through 23. Its unused fields hold the UTF-8 and signed context classes.
pub(super) static LITERAL_CLASSES: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let signed = LUT2[byte] as u32;
        let utf8 = (LUT0[byte] as u32) | ((LUT1[byte] as u32) << 6);
        #[expect(clippy::cast_possible_truncation, reason = "the literal is below 256")]
        let entry = (utf8 << 24) | ((byte as u32) << 16) | (signed << 10) | (signed << 7);
        table[byte] = entry;
        byte += 1;
    }
    table
};

pub(super) const LUT0: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 12, 16, 12, 12,
    20, 12, 16, 24, 28, 12, 12, 32, 12, 36, 12, 44, 44, 44, 44, 44, 44, 44, 44, 44, 44, 32, 32, 24, 40, 28, 12, 12, 48,
    52, 52, 52, 48, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 24, 12, 28, 12,
    12, 12, 56, 60, 60, 60, 56, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 24,
    12, 28, 12, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0,
    1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 2, 3, 2, 3, 2, 3, 2,
    3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2,
    3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3,
];

pub(super) const LUT1: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
];

pub(super) const LUT2: [u8; 256] = [
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 7,
];

/// The change that a transform makes to a dictionary word, RFC 7932 Section 8.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Identity,
    FermentFirst,
    FermentAll,
    OmitFirst(u8),
    OmitLast(u8),
}

/// A transform: a prefix, a change of the word, and a suffix. The prefix and the suffix are padded to 8 bytes, so
/// each moves as one fixed write.
pub(super) struct Transform {
    prefix: [u8; 8],
    prefix_len: u8,
    kind: Kind,
    suffix: [u8; 8],
    suffix_len: u8,
}

/// The bytes of `bytes`, at most 8, padded with zeros.
const fn pad(bytes: &[u8]) -> ([u8; 8], u8) {
    let mut padded = [0; 8];
    let mut at = 0;
    while at < bytes.len() {
        padded[at] = bytes[at];
        at += 1;
    }
    #[expect(clippy::cast_possible_truncation, reason = "the index of `padded` is below 8")]
    let len = at as u8;
    (padded, len)
}

impl Transform {
    const fn new(prefix: &'static [u8], kind: Kind, suffix: &'static [u8]) -> Self {
        let ((prefix, prefix_len), (suffix, suffix_len)) = (pad(prefix), pad(suffix));
        Self {
            prefix,
            prefix_len,
            kind,
            suffix,
            suffix_len,
        }
    }

    /// Writes the transform of the word of `len` bytes at the start of `source` to the start of `out`, and gives its
    /// length. The bytes of `source` past the word let the word move as one fixed write of 24 bytes.
    pub(super) fn apply(&self, source: &[u8], len: usize, out: &mut [u8; WORD_BUFFER]) -> usize {
        let (skip, len) = match self.kind {
            Kind::OmitFirst(n) => (usize::from(n).min(len), len.saturating_sub(usize::from(n))),
            Kind::OmitLast(n) => (0, len.saturating_sub(usize::from(n))),
            Kind::Identity | Kind::FermentFirst | Kind::FermentAll => (0, len),
        };
        let source = &source[skip..];
        let prefix = usize::from(self.prefix_len);
        // Each part overwrites the padding of the part before it.
        out[..8].copy_from_slice(&self.prefix);
        if let Some(chunk) = source.first_chunk::<24>() {
            out[prefix..prefix + 24].copy_from_slice(chunk);
        } else {
            out[prefix..prefix + len].copy_from_slice(&source[..len]);
        }
        out[prefix + len..prefix + len + 8].copy_from_slice(&self.suffix);
        let body = &mut out[prefix..prefix + len];
        match self.kind {
            Kind::FermentFirst => {
                ferment(body, 0);
            }
            Kind::FermentAll => {
                let mut at = 0;
                while at < body.len() {
                    at += ferment(body, at);
                }
            }
            Kind::Identity | Kind::OmitFirst(_) | Kind::OmitLast(_) => {}
        }
        prefix + len + usize::from(self.suffix_len)
    }
}

/// The upper case of the character at `at`, RFC 7932 Section 8. Gives the length of the character.
fn ferment(word: &mut [u8], at: usize) -> usize {
    match word[at] {
        0..192 => {
            if word[at].is_ascii_lowercase() {
                word[at] ^= 32;
            }
            1
        }
        192..224 => {
            if let Some(next) = word.get_mut(at + 1) {
                *next ^= 32;
            }
            2
        }
        224.. => {
            if let Some(next) = word.get_mut(at + 2) {
                *next ^= 5;
            }
            3
        }
    }
}

pub(super) static TRANSFORMS: [Transform; 121] = [
    Transform::new(b"", Kind::Identity, b""),
    Transform::new(b"", Kind::Identity, b" "),
    Transform::new(b" ", Kind::Identity, b" "),
    Transform::new(b"", Kind::OmitFirst(1), b""),
    Transform::new(b"", Kind::FermentFirst, b" "),
    Transform::new(b"", Kind::Identity, b" the "),
    Transform::new(b" ", Kind::Identity, b""),
    Transform::new(b"s ", Kind::Identity, b" "),
    Transform::new(b"", Kind::Identity, b" of "),
    Transform::new(b"", Kind::FermentFirst, b""),
    Transform::new(b"", Kind::Identity, b" and "),
    Transform::new(b"", Kind::OmitFirst(2), b""),
    Transform::new(b"", Kind::OmitLast(1), b""),
    Transform::new(b", ", Kind::Identity, b" "),
    Transform::new(b"", Kind::Identity, b", "),
    Transform::new(b" ", Kind::FermentFirst, b" "),
    Transform::new(b"", Kind::Identity, b" in "),
    Transform::new(b"", Kind::Identity, b" to "),
    Transform::new(b"e ", Kind::Identity, b" "),
    Transform::new(b"", Kind::Identity, b"\x22"),
    Transform::new(b"", Kind::Identity, b"."),
    Transform::new(b"", Kind::Identity, b"\x22>"),
    Transform::new(b"", Kind::Identity, b"\x0a"),
    Transform::new(b"", Kind::OmitLast(3), b""),
    Transform::new(b"", Kind::Identity, b"]"),
    Transform::new(b"", Kind::Identity, b" for "),
    Transform::new(b"", Kind::OmitFirst(3), b""),
    Transform::new(b"", Kind::OmitLast(2), b""),
    Transform::new(b"", Kind::Identity, b" a "),
    Transform::new(b"", Kind::Identity, b" that "),
    Transform::new(b" ", Kind::FermentFirst, b""),
    Transform::new(b"", Kind::Identity, b". "),
    Transform::new(b".", Kind::Identity, b""),
    Transform::new(b" ", Kind::Identity, b", "),
    Transform::new(b"", Kind::OmitFirst(4), b""),
    Transform::new(b"", Kind::Identity, b" with "),
    Transform::new(b"", Kind::Identity, b"'"),
    Transform::new(b"", Kind::Identity, b" from "),
    Transform::new(b"", Kind::Identity, b" by "),
    Transform::new(b"", Kind::OmitFirst(5), b""),
    Transform::new(b"", Kind::OmitFirst(6), b""),
    Transform::new(b" the ", Kind::Identity, b""),
    Transform::new(b"", Kind::OmitLast(4), b""),
    Transform::new(b"", Kind::Identity, b". The "),
    Transform::new(b"", Kind::FermentAll, b""),
    Transform::new(b"", Kind::Identity, b" on "),
    Transform::new(b"", Kind::Identity, b" as "),
    Transform::new(b"", Kind::Identity, b" is "),
    Transform::new(b"", Kind::OmitLast(7), b""),
    Transform::new(b"", Kind::OmitLast(1), b"ing "),
    Transform::new(b"", Kind::Identity, b"\x0a\x09"),
    Transform::new(b"", Kind::Identity, b":"),
    Transform::new(b" ", Kind::Identity, b". "),
    Transform::new(b"", Kind::Identity, b"ed "),
    Transform::new(b"", Kind::OmitFirst(9), b""),
    Transform::new(b"", Kind::OmitFirst(7), b""),
    Transform::new(b"", Kind::OmitLast(6), b""),
    Transform::new(b"", Kind::Identity, b"("),
    Transform::new(b"", Kind::FermentFirst, b", "),
    Transform::new(b"", Kind::OmitLast(8), b""),
    Transform::new(b"", Kind::Identity, b" at "),
    Transform::new(b"", Kind::Identity, b"ly "),
    Transform::new(b" the ", Kind::Identity, b" of "),
    Transform::new(b"", Kind::OmitLast(5), b""),
    Transform::new(b"", Kind::OmitLast(9), b""),
    Transform::new(b" ", Kind::FermentFirst, b", "),
    Transform::new(b"", Kind::FermentFirst, b"\x22"),
    Transform::new(b".", Kind::Identity, b"("),
    Transform::new(b"", Kind::FermentAll, b" "),
    Transform::new(b"", Kind::FermentFirst, b"\x22>"),
    Transform::new(b"", Kind::Identity, b"=\x22"),
    Transform::new(b" ", Kind::Identity, b"."),
    Transform::new(b".com/", Kind::Identity, b""),
    Transform::new(b" the ", Kind::Identity, b" of the "),
    Transform::new(b"", Kind::FermentFirst, b"'"),
    Transform::new(b"", Kind::Identity, b". This "),
    Transform::new(b"", Kind::Identity, b","),
    Transform::new(b".", Kind::Identity, b" "),
    Transform::new(b"", Kind::FermentFirst, b"("),
    Transform::new(b"", Kind::FermentFirst, b"."),
    Transform::new(b"", Kind::Identity, b" not "),
    Transform::new(b" ", Kind::Identity, b"=\x22"),
    Transform::new(b"", Kind::Identity, b"er "),
    Transform::new(b" ", Kind::FermentAll, b" "),
    Transform::new(b"", Kind::Identity, b"al "),
    Transform::new(b" ", Kind::FermentAll, b""),
    Transform::new(b"", Kind::Identity, b"='"),
    Transform::new(b"", Kind::FermentAll, b"\x22"),
    Transform::new(b"", Kind::FermentFirst, b". "),
    Transform::new(b" ", Kind::Identity, b"("),
    Transform::new(b"", Kind::Identity, b"ful "),
    Transform::new(b" ", Kind::FermentFirst, b". "),
    Transform::new(b"", Kind::Identity, b"ive "),
    Transform::new(b"", Kind::Identity, b"less "),
    Transform::new(b"", Kind::FermentAll, b"'"),
    Transform::new(b"", Kind::Identity, b"est "),
    Transform::new(b" ", Kind::FermentFirst, b"."),
    Transform::new(b"", Kind::FermentAll, b"\x22>"),
    Transform::new(b" ", Kind::Identity, b"='"),
    Transform::new(b"", Kind::FermentFirst, b","),
    Transform::new(b"", Kind::Identity, b"ize "),
    Transform::new(b"", Kind::FermentAll, b"."),
    Transform::new(b"\xc2\xa0", Kind::Identity, b""),
    Transform::new(b" ", Kind::Identity, b","),
    Transform::new(b"", Kind::FermentFirst, b"=\x22"),
    Transform::new(b"", Kind::FermentAll, b"=\x22"),
    Transform::new(b"", Kind::Identity, b"ous "),
    Transform::new(b"", Kind::FermentAll, b", "),
    Transform::new(b"", Kind::FermentFirst, b"='"),
    Transform::new(b" ", Kind::FermentFirst, b","),
    Transform::new(b" ", Kind::FermentAll, b"=\x22"),
    Transform::new(b" ", Kind::FermentAll, b", "),
    Transform::new(b"", Kind::FermentAll, b","),
    Transform::new(b"", Kind::FermentAll, b"("),
    Transform::new(b"", Kind::FermentAll, b". "),
    Transform::new(b" ", Kind::FermentAll, b"."),
    Transform::new(b"", Kind::FermentAll, b"='"),
    Transform::new(b" ", Kind::FermentAll, b". "),
    Transform::new(b" ", Kind::FermentFirst, b"=\x22"),
    Transform::new(b" ", Kind::FermentAll, b"='"),
    Transform::new(b" ", Kind::FermentFirst, b"='"),
];
