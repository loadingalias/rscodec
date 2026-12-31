//! LZMA probability trees, range decoding, and dictionary copies, for LZMA2 chunks and for a `.lzma` file.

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
pub(super) const STATES: usize = 12;

/// The count of the states that follow a literal. The others follow a match.
pub(super) const LITERAL_STATES: usize = 7;

/// The state after a literal, for each state.
pub(super) const AFTER_LITERAL: [u8; STATES] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5];

/// A probability of one, in 11 bits. Each probability starts at half.
pub(super) const ONE: u16 = 1 << 11;

/// The range coder takes the next byte of input when its range falls below this.
pub(super) const TOP: u32 = 1 << 24;

/// The shortest match.
pub(super) const SHORTEST: usize = 2;

/// The distance of the end marker, less one.
const MARKER: usize = 0xffff_ffff;

/// Why the symbol loop stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The input ends inside the next symbol.
    Input,
    /// The output has no room for the next symbol.
    Output,
    /// The end marker ended the data.
    Marker,
}

/// What a symbol puts out.
enum Symbol {
    Byte(u8),
    /// This many bytes at the last distance, which the loop checks.
    Match(usize),
}

/// The values of the symbol loop between two symbols, which a kernel continues.
#[derive(Clone, Copy)]
struct Symbols {
    at: usize,
    end: usize,
    /// The dictionary has a byte at each of its positions, also past `at`.
    full: bool,
    state: usize,
    reps: [usize; 4],
    previous: u8,
    lc: u32,
    /// The masks of the low position bits of a literal context and of a position state.
    lp: usize,
    pb: usize,
    position_base: usize,
}

/// The probabilities of a length: two choices, then a tree of 3 bits for each position state, or a tree of 8 bits.
pub(super) struct Length {
    pub(super) choice: [u16; 2],
    pub(super) low: [[u16; 8]; 16],
    pub(super) middle: [[u16; 8]; 16],
    pub(super) high: [u16; 256],
}

/// Match, distance, and length probabilities shared by all literal contexts.
pub(super) struct Model {
    pub(super) is_match: [[u16; 16]; STATES],
    pub(super) is_rep: [u16; STATES],
    pub(super) is_rep0: [u16; STATES],
    pub(super) is_rep1: [u16; STATES],
    pub(super) is_rep2: [u16; STATES],
    pub(super) is_rep0_long: [[u16; 16]; STATES],
    pub(super) slot: [[u16; 64]; 4],
    /// The reverse trees of the distance slots from 4 to 13, indexed from the base of each distance less its slot.
    pub(super) special: [u16; 115],
    pub(super) align: [u16; 16],
    pub(super) length: Length,
    pub(super) rep_length: Length,
}

impl Model {
    /// The model with each probability at half. A constant, because a value of a function goes through the stack.
    pub(super) const INITIAL: Self = {
        const HALF: u16 = ONE / 2;
        const LENGTH: Length = Length {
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
            length: LENGTH,
            rep_length: LENGTH,
        }
    };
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

/// The range decoder. With `PEEK`, each probability stays the same, so a later read gives the same symbol.
#[derive(Clone, Copy)]
struct Range<'a, const PEEK: bool = false> {
    data: &'a [u8],
    at: usize,
    range: u32,
    code: u32,
}

impl<const PEEK: bool> Range<'_, PEEK> {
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
        let moved = select_unpredictable(is_zero, toward_zero, toward_one);
        (usize::from(!is_zero), if PEEK { zero } else { moved })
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

    /// The distance of a match, less one, after its `length` less [`SHORTEST`].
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

    /// The next symbol, with the state and the distances after it in `s`.
    #[inline(always)]
    fn symbol(
        &mut self,
        model: &mut Model,
        literals: &mut [[u16; LITERAL_CONTEXT_WORDS]],
        bytes: &[u8],
        s: &mut Symbols,
    ) -> Symbol {
        let offset = s.position_base.wrapping_add(s.at);
        let (position, state) = (offset & s.pb, s.state);
        let [rep0, rep1, rep2, rep3] = s.reps;
        if self.bit(&mut model.is_match[state][position]) == 0 {
            // The decoder admitted one table for each combination of position and previous-byte bits.
            let context = (offset & s.lp).wrapping_shl(s.lc) | usize::from(s.previous).wrapping_shr(8 - s.lc);
            let coder = &mut literals[context];
            s.state = usize::from(AFTER_LITERAL[state]);
            return Symbol::Byte(if state < LITERAL_STATES {
                self.literal(coder)
            } else {
                self.matched(coder, bytes[back(s.at, rep0 + 1, bytes.len())])
            });
        }
        // The state after each kind of match depends only on whether a literal came before it.
        let after = |literal, other| if state < LITERAL_STATES { literal } else { other };
        if self.bit(&mut model.is_rep[state]) == 0 {
            let length = self.length(&mut model.length, position);
            s.reps = [self.distance(model, length), rep0, rep1, rep2];
            s.state = after(7, 10);
            return Symbol::Match(length + SHORTEST);
        }
        if self.bit(&mut model.is_rep0[state]) == 0 {
            if self.bit(&mut model.is_rep0_long[state][position]) == 0 {
                s.state = after(9, 11);
                return if s.full || rep0 < s.at {
                    Symbol::Byte(bytes[back(s.at, rep0 + 1, bytes.len())])
                } else {
                    Symbol::Match(1)
                };
            }
        } else if self.bit(&mut model.is_rep1[state]) == 0 {
            s.reps = [rep1, rep0, rep2, rep3];
        } else if self.bit(&mut model.is_rep2[state]) == 0 {
            s.reps = [rep2, rep0, rep1, rep3];
        } else {
            s.reps = [rep3, rep0, rep1, rep2];
        }
        s.state = after(8, 11);
        Symbol::Match(self.length(&mut model.rep_length, position) + SHORTEST)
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
    /// The data is LZMA1, of a `.lzma` file: an end marker can end it, and each property has its full range.
    lzma1: bool,
    /// The end marker ended the data.
    marked: bool,
    lc: u32,
    lp: usize,
    pb: usize,
    range: u32,
    code: u32,
}

impl Lzma {
    pub(super) fn new() -> Self {
        Self {
            model: Model::INITIAL,
            state: 0,
            reps: [0; 4],
            pending: 0,
            at: 0,
            full: false,
            position_base: 0,
            needs_dictionary: true,
            needs_properties: true,
            lzma1: false,
            marked: false,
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
        self.lzma1 = false;
        self.marked = false;
    }

    /// Starts the data of a `.lzma` file, with the `property` byte of its header.
    pub(super) fn begin_lzma1(
        &mut self,
        property: u8,
        literals: &mut [u16],
        work: &mut usize,
    ) -> Result<(), ErrorKind> {
        self.begin_block();
        self.lzma1 = true;
        self.chunk(0xe0, property, literals, work)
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
            if pb > 4 || (lc + lp > 4 && !self.lzma1) {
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
            self.model = Model::INITIAL;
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

    /// Whether the range coder takes one more byte before its end.
    pub(super) const fn needs_byte(&self) -> bool {
        self.range < TOP
    }

    pub(super) fn take_byte(&mut self, byte: u8) {
        self.range <<= 8;
        self.code = (self.code << 8) | u32::from(byte);
    }

    /// Whether the data can end here: an encoder leaves a code of zero.
    pub(super) const fn is_finished(&self) -> bool {
        self.pending == 0 && self.code == 0
    }

    pub(super) const fn is_marked(&self) -> bool {
        self.marked
    }

    /// The next contiguous part of the dictionary that can receive output.
    pub(super) fn room(&mut self, size: usize) -> usize {
        if self.at == size && size != 0 {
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

    /// Decodes up to `end`, or only an end marker if that is the position. Gives the count of the input bytes read. If
    /// the chunk ends with `data`, every byte of a symbol must exist. Otherwise a symbol that the input splits waits.
    pub(super) fn run(
        &mut self,
        data: &[u8],
        at_chunk_end: bool,
        bytes: &mut [u8],
        end: usize,
        literals: &mut [u16],
    ) -> Result<(usize, Stop), ErrorKind> {
        if self.at == end {
            return Ok(self.end_marker(data, bytes, literals));
        }
        cfg_select! {
            any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64") => {
                let read = self.kernel(data, bytes, end, literals)?;
                if self.marked {
                    return Ok((read, Stop::Marker));
                }
                let (rest, stop) = self.portable(&data[read..], at_chunk_end, bytes, end, literals)?;
                Ok((read + rest, stop))
            }
            _ => self.portable(data, at_chunk_end, bytes, end, literals),
        }
    }

    /// Copies the bytes of a match that the last output could not hold. Then gives the values of the loop.
    fn resume<'a>(&mut self, data: &'a [u8], bytes: &mut [u8], end: usize) -> (Range<'a>, Symbols) {
        let size = bytes.len();
        if self.pending > 0 {
            let take = self.pending.min(end - self.at);
            copy(bytes, size, self.at, self.reps[0] + 1, take);
            self.at += take;
            self.pending -= take;
        }
        let range = Range {
            data,
            at: 0,
            range: self.range,
            code: self.code,
        };
        let symbols = Symbols {
            at: self.at,
            end,
            full: self.full,
            state: self.state,
            reps: self.reps,
            // The first byte of a dictionary has the context of a zero.
            previous: match (self.at, self.full) {
                (0, false) => 0,
                _ => bytes[back(self.at, 1, size)],
            },
            lc: self.lc,
            lp: self.lp,
            pb: self.pb,
            position_base: self.position_base,
        };
        (range, symbols)
    }

    fn save(&mut self, range: Range<'_>, s: Symbols) -> usize {
        (self.range, self.code) = (range.range, range.code);
        (self.at, self.state, self.reps) = (s.at, s.state, s.reps);
        range.at
    }

    /// Copies a match of `length` bytes at the last distance, as far as there is room. Gives whether it is the end
    /// marker instead.
    #[inline(always)]
    fn put(&mut self, bytes: &mut [u8], s: &mut Symbols, length: usize) -> Result<bool, ErrorKind> {
        let size = bytes.len();
        if s.reps[0] >= if s.full { size } else { s.at } {
            self.marked = self.lzma1 && s.reps[0] == MARKER;
            return if self.marked { Ok(true) } else { Err(ErrorKind::Data) };
        }
        let take = length.min(s.end - s.at);
        copy(bytes, size, s.at, s.reps[0] + 1, take);
        s.at += take;
        s.previous = bytes[s.at - 1];
        self.pending = length - take;
        Ok(false)
    }

    /// Decodes with the kernel while each symbol has its input and room for a byte, and saves the state for the
    /// portable loop. The kernel returns the length of a copy whose distance needs the check and the ring copy of that
    /// loop, or which passes the room. Gives the count of the input bytes read.
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    fn kernel(&mut self, data: &[u8], bytes: &mut [u8], end: usize, literals: &mut [u16]) -> Result<usize, ErrorKind> {
        let (mut range, mut s) = self.resume(data, bytes, end);
        let size = bytes.len();
        let (literals, _) = literals.as_chunks_mut::<LITERAL_CONTEXT_WORDS>();
        // Only a `.lzma` file has more than four bits of literal context, which no kernel takes.
        if s.lc > 4 || s.state >= STATES || s.reps.iter().any(|&rep| rep >= size) || literals.len() < (s.lp + 1) << s.lc
        {
            return Ok(0);
        }
        while data.len() - range.at >= LOOKAHEAD && s.at < end {
            let length = symbols(&mut range, &mut self.model, literals, bytes, &mut s);
            if length == 0 || self.put(bytes, &mut s, length)? {
                break;
            }
        }
        Ok(self.save(range, s))
    }

    /// Reads the next symbol and changes nothing. Gives the range decoder after it, and whether it is the end marker.
    #[cold]
    fn peek<'a>(
        &mut self,
        range: Range<'a>,
        bytes: &[u8],
        mut s: Symbols,
        literals: &mut [[u16; LITERAL_CONTEXT_WORDS]],
    ) -> (Range<'a, true>, bool) {
        let Range { data, at, range, code } = range;
        let mut peek = Range { data, at, range, code };
        let symbol = peek.symbol(&mut self.model, literals, bytes, &mut s);
        (peek, matches!(symbol, Symbol::Match(_)) && s.reps[0] == MARKER)
    }

    /// Reads the end marker, if it is the next symbol.
    fn end_marker(&mut self, data: &[u8], bytes: &mut [u8], literals: &mut [u16]) -> (usize, Stop) {
        if self.pending != 0 {
            return (0, Stop::Output);
        }
        let (range, s) = self.resume(data, bytes, self.at);
        let (after, is_marker) = self.peek(range, bytes, s, literals.as_chunks_mut().0);
        if after.at > data.len() {
            return (0, Stop::Input);
        }
        if !is_marker {
            return (0, Stop::Output);
        }
        self.marked = true;
        (self.range, self.code) = (after.range, after.code);
        (after.at, Stop::Marker)
    }

    /// The portable symbol loop: the reference of each kernel.
    fn portable(
        &mut self,
        data: &[u8],
        at_chunk_end: bool,
        bytes: &mut [u8],
        end: usize,
        literals: &mut [u16],
    ) -> Result<(usize, Stop), ErrorKind> {
        let (mut range, mut s) = self.resume(data, bytes, end);
        let (literals, _) = literals.as_chunks_mut::<LITERAL_CONTEXT_WORDS>();
        let mut stop = Stop::Output;
        while s.at < end {
            if range.at > data.len() {
                return Err(ErrorKind::Data);
            }
            if !at_chunk_end
                && data.len() - range.at < LOOKAHEAD
                && self.peek(range, bytes, s, literals).0.at > data.len()
            {
                stop = Stop::Input;
                break;
            }
            match range.symbol(&mut self.model, literals, bytes, &mut s) {
                Symbol::Byte(byte) => {
                    bytes[s.at] = byte;
                    s.at += 1;
                    s.previous = byte;
                }
                Symbol::Match(length) => {
                    if self.put(bytes, &mut s, length)? {
                        stop = Stop::Marker;
                        break;
                    }
                }
            }
        }
        if range.at > data.len() {
            return Err(ErrorKind::Data);
        }
        Ok((self.save(range, s), stop))
    }
}
