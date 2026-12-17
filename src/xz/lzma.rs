//! LZMA2 probability trees, range decoding, and dictionary copies.

use core::hint::select_unpredictable;

use super::{ErrorKind, LITERAL_CONTEXT_WORDS};

cfg_select! {
    all(target_arch = "aarch64", target_endian = "little") => {
        mod aarch64;
        use aarch64::symbols;
    }
    target_arch = "x86_64" => {
        mod x86_64;
        use x86_64::symbols;
    }
    _ => {}
}

#[cfg(all(
    test,
    any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64")
))]
mod tests;

/// A complete LZMA symbol can read at most 21 range-coder bytes.
pub(super) const LOOKAHEAD: usize = 21;

/// The states of the model: what the last symbols were. The first [`LITERAL_STATES`] follow a literal.
const STATES: usize = 12;

/// The count of the states that follow a literal. The others follow a match.
const LITERAL_STATES: usize = 7;

/// The state after a literal, for each state.
const AFTER_LITERAL: [u8; STATES] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5];

/// A probability of one, in 11 bits. Each probability starts at half.
const ONE: u16 = 1 << 11;

/// The range coder takes the next byte of input when its range falls below this.
const TOP: u32 = 1 << 24;

/// The shortest match.
const SHORTEST: usize = 2;

/// The values of the symbol loop between two symbols, which a kernel continues.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
struct Symbols {
    at: usize,
    end: usize,
    state: usize,
    reps: [usize; 4],
    previous: u8,
    lc: usize,
    /// The masks of the low position bits of a literal context and of a position state.
    lp: usize,
    pb: usize,
    position_base: usize,
}

/// The probabilities of a length: two choices, then a tree of 3 bits for each position state, or a tree of 8 bits.
#[derive(Clone)]
struct Length {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    middle: [[u16; 8]; 16],
    high: [u16; 256],
}

/// Match, distance, and length probabilities shared by all literal contexts.
struct Model {
    is_match: [[u16; 16]; STATES],
    is_rep: [u16; STATES],
    is_rep0: [u16; STATES],
    is_rep1: [u16; STATES],
    is_rep2: [u16; STATES],
    is_rep0_long: [[u16; 16]; STATES],
    slot: [[u16; 64]; 4],
    /// The reverse trees of the distance slots from 4 to 13, indexed from the base of each distance less its slot.
    special: [u16; 115],
    align: [u16; 16],
    length: Length,
    rep_length: Length,
}

impl Model {
    /// The model with each probability at half.
    fn new() -> Self {
        const HALF: u16 = ONE / 2;
        let length = Length {
            choice: [HALF; 2],
            low: [[HALF; 8]; 16],
            middle: [[HALF; 8]; 16],
            high: [HALF; 256],
        };
        Self {
            is_match: [[HALF; 16]; STATES],
            is_rep: [HALF; STATES],
            is_rep0: [HALF; STATES],
            is_rep1: [HALF; STATES],
            is_rep2: [HALF; STATES],
            is_rep0_long: [[HALF; 16]; STATES],
            slot: [[HALF; 64]; 4],
            special: [HALF; 115],
            align: [HALF; 16],
            length: length.clone(),
            rep_length: length,
        }
    }
}

/// The position of the byte `distance` bytes before `at` in a ring of `size` bytes.
fn back(at: usize, distance: usize, size: usize) -> usize {
    if distance <= at {
        at - distance
    } else {
        size - (distance - at)
    }
}

/// Copies `length` bytes from `distance` bytes back to `at`, in a ring of `size` bytes. A copy that overlaps its
/// source repeats it. A short copy moves one byte at a time, which costs less than a call.
#[inline]
fn copy(bytes: &mut [u8], size: usize, at: usize, distance: usize, length: usize) {
    let from = back(at, distance, size);
    if length <= size - from {
        if from < at && distance < length {
            // The bytes repeat with the period `distance`. Each step copies a whole number of periods, all written
            // already, to a target that they no longer overlap.
            if distance == 1 {
                let byte = bytes[from];
                bytes[at..at + length].fill(byte);
                return;
            }
            let mut done = 0;
            while done < length {
                let n = (distance + done).min(length - done);
                bytes.copy_within(from..from + n, at + done);
                done += n;
            }
            return;
        }
        if length > 32 {
            bytes.copy_within(from..from + length, at);
            return;
        }
        for offset in 0..length {
            bytes[at + offset] = bytes[from + offset];
        }
        return;
    }
    let mut from = from;
    for to in at..at + length {
        bytes[to] = bytes[from];
        from += 1;
        if from == size {
            from = 0;
        }
    }
}

#[derive(Clone, Copy)]
struct Range<'a> {
    data: &'a [u8],
    at: usize,
    range: u32,
    code: u32,
}

impl Range<'_> {
    /// Takes the next byte of input while the range is below [`TOP`].
    #[inline]
    fn normalize(&mut self) {
        if self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | u32::from(self.data.get(self.at).copied().unwrap_or(0));
            // One pass reads at most a 64 KiB chunk plus one symbol before it checks the input count.
            self.at = self.at.wrapping_add(1);
        }
    }

    /// The next bit, with the probability `zero` of a zero, and that probability moved toward the bit.
    #[inline]
    fn decide(&mut self, zero: u16) -> (usize, u16) {
        self.normalize();
        let bound = (self.range >> 11).wrapping_mul(u32::from(zero));
        let (difference, is_zero) = self.code.overflowing_sub(bound);
        self.code = select_unpredictable(is_zero, self.code, difference);
        self.range = select_unpredictable(is_zero, bound, self.range.wrapping_sub(bound));
        let toward_zero = zero.wrapping_add(ONE.wrapping_sub(zero) >> 5);
        let toward_one = zero.wrapping_sub(zero >> 5);
        (
            usize::from(!is_zero),
            select_unpredictable(is_zero, toward_zero, toward_one),
        )
    }

    /// The next bit, with its `probability` of a zero, which moves toward the bit.
    #[inline]
    fn bit(&mut self, probability: &mut u16) -> usize {
        let bit;
        (bit, *probability) = self.decide(*probability);
        bit
    }

    /// Reads the symbol in a complete probability tree, most significant bit first.
    #[inline(always)]
    fn tree<const N: usize>(&mut self, probabilities: &mut [u16; N]) -> usize {
        // Keep the input cursor and range in registers until the whole symbol is known.
        let mut range = *self;
        let (mut symbol, mut zero) = (1, probabilities[1]);
        for _ in 1..N.ilog2() {
            // Both children load before the bit is known, so no load waits on the bit.
            let children = (probabilities[symbol << 1], probabilities[(symbol << 1) | 1]);
            let bit;
            (bit, probabilities[symbol]) = range.decide(zero);
            symbol = (symbol << 1) | bit;
            zero = select_unpredictable(bit == 1, children.1, children.0);
        }
        let bit;
        (bit, probabilities[symbol]) = range.decide(zero);
        *self = range;
        ((symbol << 1) | bit) - N
    }

    /// The next `bits` bits through a tree of probabilities, least significant first.
    fn reverse(&mut self, probabilities: &mut [u16], bits: usize) -> usize {
        let (mut index, mut symbol) = (1, 0);
        for bit in 0..bits {
            let value = self.bit(&mut probabilities[index]);
            index = (index << 1) | value;
            symbol |= value << bit;
        }
        symbol
    }

    /// The next `bits` bits, each of probability half, most significant first.
    fn direct(&mut self, bits: usize) -> usize {
        let mut value = 0;
        for _ in 0..bits {
            self.normalize();
            self.range >>= 1;
            let bit = self.code >= self.range;
            self.code = self.code.wrapping_sub(self.range & 0u32.wrapping_sub(u32::from(bit)));
            value = (value << 1) | usize::from(bit);
        }
        value
    }

    /// A literal byte.
    #[inline]
    fn literal(&mut self, probabilities: &mut [u16; LITERAL_CONTEXT_WORDS]) -> u8 {
        let tree = probabilities
            .first_chunk_mut::<256>()
            .expect("the literal model starts with a 256-entry tree");
        self.tree(tree).to_le_bytes()[0]
    }

    /// A literal byte after a match, whose bits take the probabilities of the bits of `matched` until they differ.
    #[inline]
    fn matched(&mut self, probabilities: &mut [u16; LITERAL_CONTEXT_WORDS], matched: u8) -> u8 {
        let (mut matched, mut offset, mut symbol) = (usize::from(matched), 0x100, 1);
        for _ in 0..8 {
            matched <<= 1;
            let match_bit = matched & offset;
            let bit = self.bit(&mut probabilities[offset + match_bit + symbol]);
            symbol = (symbol << 1) | bit;
            offset &= if bit == 1 { match_bit } else { !match_bit };
        }
        u8::try_from(symbol & 0xff).unwrap_or(0)
    }

    /// The length of a match, less [`SHORTEST`].
    #[inline]
    fn length(&mut self, length: &mut Length, position: usize) -> usize {
        if self.bit(&mut length.choice[0]) == 0 {
            return self.tree(&mut length.low[position]);
        }
        if self.bit(&mut length.choice[1]) == 0 {
            return 8 + self.tree(&mut length.middle[position]);
        }
        16 + self.tree(&mut length.high)
    }

    /// The distance of a match, less one, after its `length` less [`SHORTEST`]. The end marker is `u32::MAX`.
    fn distance(&mut self, model: &mut Model, length: usize) -> usize {
        let slot = self.tree(&mut model.slot[length.min(3)]);
        if slot < 4 {
            return slot;
        }
        let direct = (slot >> 1) - 1;
        let base = (2 | (slot & 1)) << direct;
        if slot < 14 {
            return base + self.reverse(&mut model.special[base - slot..], direct);
        }
        base + (self.direct(direct - 4) << 4) + self.reverse(&mut model.align, 4)
    }
}

/// The probabilities persist across chunks. The caller lends the dictionary itself for every run.
pub(super) struct Lzma {
    model: Model,
    state: usize,
    reps: [usize; 4],
    pending: usize,
    at: usize,
    full: bool,
    /// Low position bits at the start of the ring. The largest XZ dictionary has an odd size.
    position_base: usize,
    needs_dictionary: bool,
    needs_properties: bool,
    lc: u32,
    lp: usize,
    pb: usize,
    range: u32,
    code: u32,
}

impl Lzma {
    pub(super) fn new() -> Self {
        Self {
            model: Model::new(),
            state: 0,
            reps: [0; 4],
            pending: 0,
            at: 0,
            full: false,
            position_base: 0,
            needs_dictionary: true,
            needs_properties: true,
            lc: 0,
            lp: 0,
            pb: 0,
            range: u32::MAX,
            code: 0,
        }
    }

    pub(super) const fn begin_block(&mut self) {
        self.needs_dictionary = true;
        self.needs_properties = true;
    }

    pub(super) fn chunk(
        &mut self,
        control: u8,
        property: u8,
        literals: &mut [u16],
        work: &mut usize,
    ) -> Result<(), ErrorKind> {
        if control == 1 || control >= 0xe0 {
            self.at = 0;
            self.full = false;
            self.position_base = 0;
            self.needs_dictionary = false;
            self.needs_properties = true;
        } else if self.needs_dictionary {
            return Err(ErrorKind::Data);
        }
        if control >= 0xc0 {
            let (lc, lp, pb) = (property % 9, property / 9 % 5, property / 45);
            if pb > 4 || lc + lp > 4 {
                return Err(ErrorKind::Data);
            }
            (self.lc, self.lp, self.pb) = (u32::from(lc), (1 << lp) - 1, (1 << pb) - 1);
            self.needs_properties = false;
        } else if control >= 0x80 && self.needs_properties {
            return Err(ErrorKind::Data);
        }
        if control >= 0xa0 {
            let required_words = ((self.lp + 1) << self.lc) * LITERAL_CONTEXT_WORDS;
            let active = literals
                .get_mut(..required_words)
                .ok_or(ErrorKind::LiteralWorkspace { required_words })?;
            let reset_work = size_of::<Model>() / size_of::<u16>() + required_words;
            *work = work.checked_sub(reset_work).ok_or(ErrorKind::Work)?;
            active.fill(ONE / 2);
            self.model = Model::new();
            self.state = 0;
            self.reps = [0; 4];
        }
        self.pending = 0;
        Ok(())
    }

    pub(super) fn begin_range(&mut self, bytes: &[u8]) -> Result<(), ErrorKind> {
        let [0, a, b, c, d] = *bytes else {
            return Err(ErrorKind::Data);
        };
        self.code = u32::from_be_bytes([a, b, c, d]);
        self.range = u32::MAX;
        Ok(())
    }

    pub(super) fn final_bytes(&self) -> usize {
        usize::from(self.range < TOP)
    }

    pub(super) fn end_range(&self, bytes: &[u8]) -> Result<(), ErrorKind> {
        let code = match bytes {
            [] if self.range >= TOP => self.code,
            [b] if self.range < TOP => (self.code << 8) | u32::from(*b),
            _ => return Err(ErrorKind::Data),
        };
        if self.pending != 0 || code != 0 {
            return Err(ErrorKind::Data);
        }
        Ok(())
    }

    /// The next contiguous part of the dictionary that can receive output.
    pub(super) fn room(&mut self, size: usize) -> usize {
        if self.at == size {
            self.at = 0;
            self.full = true;
            self.position_base = self.position_base.wrapping_add(size) & 15;
        }
        size - self.at
    }

    pub(super) const fn position(&self) -> usize {
        self.at
    }

    pub(super) fn store(&mut self, window: &mut [u8], bytes: &[u8]) {
        let end = self.at + bytes.len();
        window[self.at..end].copy_from_slice(bytes);
        self.at = end;
    }

    /// Stops before a split symbol or at the output limit. At the end of a chunk every range byte must exist.
    pub(super) fn run(
        &mut self,
        data: &[u8],
        at_chunk_end: bool,
        bytes: &mut [u8],
        end: usize,
        literals: &mut [u16],
    ) -> Result<usize, ErrorKind> {
        cfg_select! {
            any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64") => {
                let read = self.kernel(data, bytes, end, literals)?;
                Ok(read + self.portable(&data[read..], at_chunk_end, bytes, end, literals)?)
            }
            _ => self.portable(data, at_chunk_end, bytes, end, literals),
        }
    }

    /// Copies the bytes of a match that the last output could not hold. Gives the byte before the position, which is
    /// the literal context. A dictionary of no bytes gives zero.
    fn resume(&mut self, bytes: &mut [u8], end: usize) -> u8 {
        let size = bytes.len();
        if self.pending > 0 {
            let take = self.pending.min(end - self.at);
            copy(bytes, size, self.at, self.reps[0] + 1, take);
            self.at += take;
            self.pending -= take;
        }
        match (self.at, self.full) {
            (0, false) => 0,
            _ => bytes[back(self.at, 1, size)],
        }
    }

    /// Decodes with the kernel while each symbol has its input and room for a byte, and saves the state for the
    /// portable loop. The kernel returns the length of a copy whose distance needs the check and the ring copy of that
    /// loop, or which passes the room. Gives the count of the input bytes read.
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    fn kernel(&mut self, data: &[u8], bytes: &mut [u8], end: usize, literals: &mut [u16]) -> Result<usize, ErrorKind> {
        let previous = self.resume(bytes, end);
        let (size, full) = (bytes.len(), self.full);
        let (literals, _) = literals.as_chunks_mut::<LITERAL_CONTEXT_WORDS>();
        if self.state >= STATES || self.reps.iter().any(|&rep| rep >= size) || literals.len() < (self.lp + 1) << self.lc
        {
            return Ok(0);
        }
        let mut range = Range {
            data,
            at: 0,
            range: self.range,
            code: self.code,
        };
        let mut s = Symbols {
            at: self.at,
            end,
            state: self.state,
            reps: self.reps,
            previous,
            lc: self.lc as usize,
            lp: self.lp,
            pb: self.pb,
            position_base: self.position_base,
        };
        while data.len() - range.at >= LOOKAHEAD && s.at < end {
            let length = symbols(&mut range, &mut self.model, literals, bytes, &mut s);
            if length == 0 {
                break;
            }
            if s.reps[0] >= if full { size } else { s.at } {
                return Err(ErrorKind::Data);
            }
            let take = length.min(end - s.at);
            copy(bytes, size, s.at, s.reps[0] + 1, take);
            s.at += take;
            self.pending = length - take;
            s.previous = bytes[s.at - 1];
        }
        (self.at, self.state, self.reps) = (s.at, s.state, s.reps);
        (self.range, self.code) = (range.range, range.code);
        Ok(range.at)
    }

    /// The portable symbol loop: the reference of each kernel. Gives the count of the input bytes read.
    fn portable(
        &mut self,
        data: &[u8],
        at_chunk_end: bool,
        bytes: &mut [u8],
        end: usize,
        literals: &mut [u16],
    ) -> Result<usize, ErrorKind> {
        let mut previous = self.resume(bytes, end);
        let mut range = Range {
            data,
            at: 0,
            range: self.range,
            code: self.code,
        };
        let (lc, lp, pb, size, full) = (self.lc, self.lp, self.pb, bytes.len(), self.full);
        let model = &mut self.model;
        let (literals, _) = literals.as_chunks_mut::<LITERAL_CONTEXT_WORDS>();
        let mut at = self.at;
        let mut state = self.state;
        let [mut rep0, mut rep1, mut rep2, mut rep3] = self.reps;
        while at < end {
            if range.at > data.len() {
                return Err(ErrorKind::Data);
            }
            if !at_chunk_end && data.len() - range.at < LOOKAHEAD {
                break;
            }
            let offset = self.position_base.wrapping_add(at);
            let position = offset & pb;
            if range.bit(&mut model.is_match[state][position]) == 0 {
                // The chunk admitted one table for each combination of position and previous-byte bits.
                let context = (offset & lp).wrapping_shl(lc) | usize::from(previous).wrapping_shr(8 - lc);
                let coder = &mut literals[context];
                previous = if state < LITERAL_STATES {
                    range.literal(coder)
                } else {
                    range.matched(coder, bytes[back(at, rep0 + 1, size)])
                };
                bytes[at] = previous;
                at += 1;
                state = usize::from(AFTER_LITERAL[state]);
                continue;
            }
            let length = if range.bit(&mut model.is_rep[state]) == 0 {
                // A match at a new distance.
                let length = range.length(&mut model.length, position);
                (rep3, rep2, rep1) = (rep2, rep1, rep0);
                rep0 = range.distance(model, length);
                state = if state < LITERAL_STATES { 7 } else { 10 };
                length
            } else {
                // A match at one of the last four distances.
                if range.bit(&mut model.is_rep0[state]) == 0 {
                    if range.bit(&mut model.is_rep0_long[state][position]) == 0 {
                        // One byte at the last distance.
                        if !full && rep0 >= at {
                            return Err(ErrorKind::Data);
                        }
                        state = if state < LITERAL_STATES { 9 } else { 11 };
                        previous = bytes[back(at, rep0 + 1, size)];
                        bytes[at] = previous;
                        at += 1;
                        continue;
                    }
                } else {
                    let distance = if range.bit(&mut model.is_rep1[state]) == 0 {
                        rep1
                    } else {
                        let distance = if range.bit(&mut model.is_rep2[state]) == 0 {
                            rep2
                        } else {
                            let distance = rep3;
                            rep3 = rep2;
                            distance
                        };
                        rep2 = rep1;
                        distance
                    };
                    rep1 = rep0;
                    rep0 = distance;
                }
                state = if state < LITERAL_STATES { 8 } else { 11 };
                range.length(&mut model.rep_length, position)
            };
            if rep0 >= if full { size } else { at } {
                return Err(ErrorKind::Data);
            }
            let length = length + SHORTEST;
            let take = length.min(end - at);
            copy(bytes, size, at, rep0 + 1, take);
            at += take;
            previous = bytes[at - 1];
            self.pending = length - take;
        }
        if range.at > data.len() {
            return Err(ErrorKind::Data);
        }
        self.at = at;
        (self.range, self.code) = (range.range, range.code);
        self.state = state;
        self.reps = [rep0, rep1, rep2, rep3];
        Ok(range.at)
    }
}
