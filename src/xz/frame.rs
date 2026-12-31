//! Headers, block checks, and the index of one XZ stream.

use rscrypto::{
    Sha256,
    checksum::{Checksum, Crc32Ieee, Crc64Xz},
};

use super::{
    BlockChecks, ErrorKind,
    filter::{Chain, Filter},
};

/// The first bytes of a stream.
pub(super) const MAGIC: [u8; 6] = *b"\xfd7zXZ\0";
/// XZ represents sizes with at most 63 bits.
pub(super) const SIZE_MAX: u64 = (1 << 63) - 1;
/// The footer stores the index size in 32 bits, in units of four bytes less one.
pub(super) const INDEX_MAX: u64 = 1 << 34;
/// One size byte counts words of four bytes after the first word.
pub(super) const HEADER_MAX: usize = 1 << 10;

/// The check of a block, which a decoder verifies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Check {
    /// No check, for a file that you verify in another way. The decoder of rscodec refuses such a file by default.
    None = 0,
    /// CRC-32, which small decoders have.
    Crc32 = 1,
    /// CRC-64/XZ, the default of `xz`.
    #[default]
    Crc64 = 4,
    /// SHA-256.
    Sha256 = 10,
}

impl Check {
    pub(super) const fn size(self) -> usize {
        match self {
            Self::None => 0,
            Self::Crc32 => 4,
            Self::Crc64 => 8,
            Self::Sha256 => 32,
        }
    }
}

pub(super) enum BlockCheck {
    None,
    Crc32(Crc32Ieee),
    Crc64(Crc64Xz),
    Sha256(Sha256),
}

impl BlockCheck {
    pub(super) fn new(check: Check) -> Self {
        match check {
            Check::None => Self::None,
            Check::Crc32 => Self::Crc32(Crc32Ieee::new()),
            Check::Crc64 => Self::Crc64(Crc64Xz::new()),
            Check::Sha256 => Self::Sha256(Sha256::new()),
        }
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(sum) => sum.update(bytes),
            Self::Crc64(sum) => sum.update(bytes),
            Self::Sha256(sum) => sum.update(bytes),
        }
    }

    /// Writes the check to the start of `out`, and gives its bytes.
    pub(super) fn write<'o>(&self, out: &'o mut [u8; 32]) -> &'o [u8] {
        let (bytes, len) = match self {
            Self::None => (0, 0),
            Self::Crc32(sum) => (u64::from(sum.finalize()), 4),
            Self::Crc64(sum) => (sum.finalize(), 8),
            Self::Sha256(sum) => {
                *out = sum.finalize();
                return out;
            }
        };
        out[..8].copy_from_slice(&bytes.to_le_bytes());
        &out[..len]
    }
}

pub(super) fn stream_header(bytes: &[u8], checks: BlockChecks) -> Result<Check, ErrorKind> {
    if bytes[..6] != MAGIC || bytes[8..] != Crc32Ieee::checksum(&bytes[6..8]).to_le_bytes() {
        return Err(ErrorKind::Header);
    }
    if bytes[6] != 0 {
        return Err(ErrorKind::Header);
    }
    match bytes[7] {
        0 if checks == BlockChecks::AllowNone => Ok(Check::None),
        1 => Ok(Check::Crc32),
        4 => Ok(Check::Crc64),
        10 => Ok(Check::Sha256),
        _ => Err(ErrorKind::UnsupportedCheck),
    }
}

/// Reads one canonical unsigned integer of one to nine bytes.
fn integer(bytes: &mut &[u8]) -> Result<u64, ErrorKind> {
    let mut value = 0;
    for shift in (0..63).step_by(7) {
        let (&byte, tail) = bytes.split_first().ok_or(ErrorKind::Header)?;
        *bytes = tail;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return if byte != 0 || shift == 0 {
                Ok(value)
            } else {
                Err(ErrorKind::Header)
            };
        }
    }
    Err(ErrorKind::Header)
}

#[derive(Default)]
pub(super) struct Block {
    pub(super) dictionary: u32,
    pub(super) packed: Option<u64>,
    pub(super) expanded: Option<u64>,
}

/// Reads the header of a block, and starts the filters that it has before LZMA2.
pub(super) fn block_header(bytes: &[u8], filters: &mut Chain) -> Result<Block, ErrorKind> {
    let (body, crc) = bytes.split_at(bytes.len() - 4);
    let flags = body[1];
    if crc != Crc32Ieee::checksum(body).to_le_bytes() || flags & 0x3c != 0 {
        return Err(ErrorKind::Header);
    }
    let mut fields = &body[2..];
    let packed = (flags & 0x40 != 0).then(|| integer(&mut fields)).transpose()?;
    let expanded = (flags & 0x80 != 0).then(|| integer(&mut fields)).transpose()?;
    if packed == Some(0) {
        return Err(ErrorKind::BlockSize);
    }
    filters.clear();
    for _ in 0..flags & 3 {
        let (id, size) = (integer(&mut fields)?, integer(&mut fields)?);
        let size = usize::try_from(size).map_err(|_| ErrorKind::Header)?;
        let properties = fields.split_off(..size).ok_or(ErrorKind::Header)?;
        filters.add(Filter::new(id, properties).ok_or(ErrorKind::Filter)?);
    }
    if integer(&mut fields)? != 0x21 {
        return Err(ErrorKind::Filter);
    }
    if integer(&mut fields)? != 1 {
        return Err(ErrorKind::Header);
    }
    let (&property, padding) = fields.split_first().ok_or(ErrorKind::Header)?;
    if padding.iter().any(|&b| b != 0) {
        return Err(ErrorKind::Header);
    }
    let dictionary = match property {
        0..=39 => u32::from(2 | (property & 1)) << (property / 2 + 11),
        40 => u32::MAX,
        _ => return Err(ErrorKind::Header),
    };
    Ok(Block {
        dictionary,
        packed,
        expanded,
    })
}

pub(super) fn footer(bytes: &[u8], flags: u8, index_bytes: u64) -> Result<(), ErrorKind> {
    let size = u32::from_le_bytes(bytes[4..8].try_into().expect("four backward-size bytes"));
    if bytes[10..] != *b"YZ"
        || bytes[8..10] != [0, flags]
        || bytes[..4] != Crc32Ieee::checksum(&bytes[4..10]).to_le_bytes()
        || (u64::from(size) + 1) * 4 != index_bytes
    {
        return Err(ErrorKind::Footer);
    }
    Ok(())
}

/// Encodes an observed block size or count in the canonical form of the index.
pub(super) fn write_integer(mut value: u64, buf: &mut [u8; 9]) -> &[u8] {
    assert!(value <= SIZE_MAX);
    let mut i = 0;
    while value >= 0x80 {
        buf[i] = value.to_le_bytes()[0] | 0x80;
        value >>= 7;
        i += 1;
    }
    buf[i] = value.to_le_bytes()[0];
    &buf[..=i]
}
