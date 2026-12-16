use super::{reader, string};

/// Reader storage. Lend one slot per open container and per key of each open object.
/// An object with eight scalar members needs nine slots. Initialize each slot with [`Slot::EMPTY`].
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
    pub(super) fn new(at: u32, raw: &[u8], len: u32, decoded: u32) -> Self {
        let sample = if len == decoded {
            sample(raw)
        } else {
            sample_escaped(raw, decoded as usize)
        };
        Self(Slot {
            fingerprint: u64::from(decoded) << 32 | u64::from(sample),
            at,
            len,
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
    const fn plain(self) -> bool {
        self.0.fingerprint >> 32 == self.0.len as u64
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
        if self.plain() && other.plain() {
            self.raw(input) == other.raw(input)
        } else {
            string::bytes(self.raw(input)).eq(string::bytes(other.raw(input)))
        }
    }
}

#[inline(always)]
fn fold(bytes: &[u8]) -> u32 {
    match bytes {
        [] => 0,
        [first, ..] => {
            let len = bytes.len();
            u32::from(*first) << 16 | u32::from(bytes[len / 2]) << 8 | u32::from(bytes[len - 1])
        }
    }
}

#[inline(always)]
const fn mix([first, middle, last]: [[u8; 4]; 3]) -> u32 {
    u32::from_le_bytes(first) ^ u32::from_le_bytes(middle).rotate_left(11) ^ u32::from_le_bytes(last).rotate_left(22)
}

#[inline(always)]
fn sample(key: &[u8]) -> u32 {
    let len = key.len();
    let word = |start: usize| {
        key.get(start..)
            .and_then(<[u8]>::first_chunk)
            .copied()
            .unwrap_or_default()
    };
    match key.first_chunk() {
        Some(&first) => mix([first, word(len / 2 - 2), word(len - 4)]),
        None => fold(key),
    }
}

// Copy only the parts of each decoded run that intersect a sample window.
fn sample_escaped(mut raw: &[u8], decoded: usize) -> u32 {
    let mut words = [[0; 4]; 3];
    // When the samples cover the whole key, decode once into the same twelve bytes.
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
    while let Some(at) = raw.iter().position(|&byte| byte == b'\\') {
        take(&raw[..at]);
        let (ch, used) = string::unescape(&raw[at + 1..]);
        take(ch.encode_utf8(&mut [0; 4]).as_bytes());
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
                let digit = if run.iter().all(|&key| Key(key).plain()) {
                    Digit::Word
                } else {
                    Digit::Scalar
                };
                for key in &mut *run {
                    key.fingerprint = 0;
                }
                partition(run, input, digit, &mut first);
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

// After grouping, the high half holds a raw byte cursor and the low half holds the current digit.
// Plain keys advance by four bytes. Mixed spellings advance by one decoded scalar.
fn advance(slot: &mut Slot, input: &[u8], digit: Digit) {
    let raw = Key(*slot).raw(input);
    let pos = (slot.fingerprint >> 32) as usize;
    let (digit, used) = if let Digit::Word = digit {
        match raw[pos..].first_chunk() {
            Some(&word) => (u32::from_be_bytes(word), 4),
            None => (u32::from(raw[pos]), 1),
        }
    } else if raw[pos] == b'\\' {
        let (ch, len) = string::unescape(&raw[pos + 1..]);
        (u32::from(ch), len + 1)
    } else if raw[pos].is_ascii() {
        (u32::from(raw[pos]), 1)
    } else {
        let ch = reader::text(raw, 0, raw.len())
            .get(pos..)
            .and_then(|rest| rest.chars().next())
            .expect("a digit remains");
        (u32::from(ch), ch.len_utf8())
    };
    slot.fingerprint = ((pos + used) as u64) << 32 | u64::from(digit);
}

fn partition(mut keys: &mut [Slot], input: &[u8], digit: Digit, first: &mut u32) {
    let value = |slot: &Slot| slot.fingerprint & u64::from(u32::MAX);
    while keys.len() > 1 {
        // Equal decoded lengths and equal prefixes imply that all keys end together.
        if keys[0].fingerprint >> 32 == u64::from(keys[0].len) {
            let (_, second, _) = keys.select_nth_unstable_by_key(1, |key| key.at);
            *first = (*first).min(second.at);
            return;
        }
        for slot in &mut *keys {
            advance(slot, input, digit);
        }
        if keys[1..].iter().all(|key| value(key) == value(&keys[0])) {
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
                partition(group, input, digit, first);
            }
        }
        keys = rest;
    }
}
