use super::{reader, string};

/// Reader storage. Lend one slot per open container and per key of each open object.
/// An object with eight scalar members needs nine slots. Initialize each slot with [`Slot::EMPTY`].
/// [`Profile::RepeatedKeys`](super::Profile::RepeatedKeys) needs no slot for a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    fingerprint: u64,
    at: u32,
    len: u32,
}

impl Slot {
    /// A slot to fill an array of slots.
    pub const EMPTY: Self = Self {
        fingerprint: 0,
        at: 0,
        len: 0,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Container {
    Root,
    Object,
    Array,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) container: Container,
    pub(super) count: u32,
    pub(super) base: u32,
    pub(super) keys: u64,
}

impl Frame {
    pub(super) const ROOT: Self = Self {
        container: Container::Root,
        count: 0,
        base: 0,
        keys: 0,
    };

    #[inline(always)]
    pub(super) const fn save(self) -> Slot {
        Slot {
            fingerprint: self.keys | self.container as u64,
            at: self.base,
            len: self.count,
        }
    }

    #[inline(always)]
    pub(super) const fn load(slot: Slot) -> Self {
        let container = match slot.fingerprint & 3 {
            1 => Container::Object,
            2 => Container::Array,
            _ => Container::Root,
        };
        Self {
            container,
            count: slot.len,
            base: slot.at,
            keys: slot.fingerprint & !3,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Key(Slot);

impl Key {
    #[inline(always)]
    pub(super) fn new(at: u32, key: string::Str<'_>) -> Self {
        let raw = key.raw().as_bytes();
        let sample = if raw.len() == key.len() {
            sample(raw)
        } else {
            sample_escaped(raw, key.len())
        };
        Self(Slot {
            fingerprint: u64::from(reader::index(key.len())) << 32 | u64::from(sample),
            at,
            len: reader::index(raw.len()),
        })
    }

    #[inline(always)]
    pub(super) const fn save(self) -> Slot {
        self.0
    }

    #[inline(always)]
    fn raw(self, input: &[u8]) -> &[u8] {
        let start = self.0.at as usize + 1;
        &input[start..start + self.0.len as usize]
    }

    #[inline(always)]
    pub(super) const fn bit(self) -> u64 {
        let mixed = self.0.fingerprint.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        1 << (2 + ((mixed as u128 * 62) >> 64) as u64)
    }

    #[inline(always)]
    pub(super) fn in_keys(self, keys: &[Slot], input: &[u8]) -> bool {
        keys.iter()
            .any(|slot| slot.fingerprint == self.0.fingerprint && Self(*slot).same_bytes(self, input))
    }

    #[cold]
    fn same_bytes(self, other: Self, input: &[u8]) -> bool {
        string::equal(self.raw(input), other.raw(input), (self.0.fingerprint >> 32) as usize)
    }
}

#[inline(always)]
const fn mix([first, middle, last]: [[u8; 4]; 3]) -> u32 {
    u32::from_le_bytes(first) ^ u32::from_le_bytes(middle).rotate_left(11) ^ u32::from_le_bytes(last).rotate_left(22)
}

#[inline(always)]
fn sample(key: &[u8]) -> u32 {
    let len = key.len();
    if len <= 12 {
        return match key {
            [.., a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]),
            [a, b, c] => u32::from_le_bytes([*a, *b, *c, 0]),
            [a, b] => u32::from(u16::from_le_bytes([*a, *b])),
            [a] => u32::from(*a),
            [] => 0,
        };
    }
    let word = |at: usize| key[at..].first_chunk().copied().expect("four bytes in each sample");
    mix([word(0), word(len / 2 - 2), word(len - 4)])
}

// Copy only the parts of each decoded run that intersect a sample window.
fn sample_escaped(mut raw: &[u8], decoded: usize) -> u32 {
    let mut words = [[0; 4]; 3];
    // Decode short keys into the same twelve bytes before sampling the suffix.
    if let Some(key) = words.as_flattened_mut().get_mut(..decoded) {
        for (out, byte) in key.iter_mut().zip(string::bytes(raw)) {
            *out = byte;
        }
        return sample(key);
    }
    let starts = [0, decoded / 2 - 2, decoded - 4];
    let mut pos: usize = 0;
    let mut take = |bytes: &[u8]| {
        for (word, start) in words.iter_mut().zip(starts) {
            if let Some(src) = bytes.get(start.saturating_sub(pos)..)
                && let Some(dst) = word.get_mut(pos.saturating_sub(start)..)
            {
                let n = src.len().min(dst.len());
                dst[..n].copy_from_slice(&src[..n]);
            }
        }
        pos += bytes.len();
    };
    let mut excess = raw.len() - decoded;
    while excess != 0 {
        let at = raw
            .iter()
            .position(|&byte| byte == b'\\')
            .expect("each escape shortens the key");
        if at != 0 {
            take(&raw[..at]);
        }
        let (ch, used) = string::unescape(&raw[at + 1..]);
        take(ch.encode_utf8(&mut [0; 4]).as_bytes());
        excess -= 1 + used - ch.len_utf8();
        raw = &raw[at + 1 + used..];
    }
    take(raw);
    mix(words)
}

pub(super) fn first_duplicate(keys: &mut [Slot], input: &[u8]) -> Option<usize> {
    let mut seen = [0_u64; BUCKETS / 64];
    let mut collisions = 0;
    for (index, &slot) in keys.iter().enumerate() {
        let (word, bit) = bucket(slot.fingerprint);
        if seen[word] & bit != 0 {
            collisions += 1;
            if collisions > COLLISIONS_MAX {
                return sorted_first_duplicate(keys, input);
            }
            // Count early collisions against the budget, but never compare a pair twice here.
            if index >= reader::LINEAR_KEYS_MAX as usize && Key(slot).in_keys(&keys[..index], input) {
                return Some(slot.at as usize);
            }
        }
        seen[word] |= bit;
    }
    None
}

const BUCKETS: usize = 1024;

const COLLISIONS_MAX: usize = 8;

#[inline(always)]
fn bucket(fingerprint: u64) -> (usize, u64) {
    let mixed = fingerprint ^ fingerprint >> 32;
    let bucket =
        usize::try_from((mixed ^ mixed >> 10 ^ mixed >> 20) % BUCKETS as u64).expect("a bucket index fits usize");
    (bucket / 64, 1 << (bucket % 64))
}

fn sorted_first_duplicate(keys: &mut [Slot], input: &[u8]) -> Option<usize> {
    keys.sort_unstable_by_key(|slot| slot.fingerprint);
    let mut first = u32::MAX;
    for run in keys.chunk_by_mut(|a, b| a.fingerprint == b.fingerprint) {
        match run {
            [_] => {}
            [a, b] => {
                if Key(*a).same_bytes(Key(*b), input) {
                    first = first.min(a.at.max(b.at));
                }
            }
            _ => {
                let remaining = (run[0].fingerprint >> 32) as usize;
                for key in &mut *run {
                    key.fingerprint = 0;
                }
                partition(run, input, Digit::Scalar, remaining, &mut first);
            }
        }
    }
    (first != u32::MAX).then_some(first as usize)
}

#[derive(Clone, Copy)]
enum Digit {
    Word,
    Scalar,
}

// Each escape shortens the raw key. Once the lengths agree, the remaining bytes are literal.
// Take four bytes from each end so long common prefixes and suffixes do not hide the other end.
fn word(slot: &mut Slot, input: &[u8], remaining: usize) {
    let raw = Key(*slot).raw(input);
    let bytes = &raw[raw.len() - remaining..];
    let mut word = [0; 8];
    if remaining > 8 {
        word[..4].copy_from_slice(&bytes[..4]);
        word[4..].copy_from_slice(&bytes[remaining - 4..]);
        slot.len -= 4;
    } else {
        word[..remaining].copy_from_slice(bytes);
    }
    slot.fingerprint = u64::from_le_bytes(word);
}

// Until then, the high half holds the raw cursor and the low half holds the decoded scalar.
fn scalar(slot: &mut Slot, input: &[u8]) {
    let raw = Key(*slot).raw(input);
    let pos = (slot.fingerprint >> 32) as usize;
    let (ch, used) = string::scalar(&raw[pos..]);
    slot.fingerprint = ((pos + used) as u64) << 32 | u64::from(ch);
}

fn partition(mut keys: &mut [Slot], input: &[u8], mut digit: Digit, mut remaining: usize, first: &mut u32) {
    while keys.len() > 1 {
        if remaining == 0 {
            let (_, second, _) = keys.select_nth_unstable_by_key(1, |key| key.at);
            *first = (*first).min(second.at);
            return;
        }
        if matches!(digit, Digit::Scalar)
            && keys
                .iter()
                .all(|key| key.len as usize - (key.fingerprint >> 32) as usize == remaining)
        {
            digit = Digit::Word;
        }
        let mask = match digit {
            Digit::Word => {
                for slot in &mut *keys {
                    word(slot, input, remaining);
                }
                u64::MAX
            }
            Digit::Scalar => {
                for slot in &mut *keys {
                    scalar(slot, input);
                }
                u64::from(u32::MAX)
            }
        };
        let value = |slot: &Slot| slot.fingerprint & mask;
        let left = |slot: &Slot| match digit {
            Digit::Word => remaining.saturating_sub(8),
            Digit::Scalar => remaining - string::utf8_len(value(slot)),
        };
        if keys[1..].iter().all(|key| value(key) == value(&keys[0])) {
            remaining = left(&keys[0]);
            continue;
        }
        keys.sort_unstable_by_key(value);
        // Recurse only on groups of at most half the size. At most one group is larger.
        let half = keys.len() / 2;
        let mut rest = &mut [][..];
        for group in keys.chunk_by_mut(|a, b| value(a) == value(b)) {
            if group.len() > half {
                rest = group;
            } else if group.len() > 1 {
                partition(group, input, digit, left(&group[0]), first);
            }
        }
        if let Some(key) = rest.first() {
            remaining = left(key);
        }
        keys = rest;
    }
}
