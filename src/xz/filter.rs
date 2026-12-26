//! The filters of a block before LZMA2: delta, and the BCJ filters, which give the branches of machine code absolute
//! targets. Each filter converts bytes in place and in order, and most need later bytes for that.

use core::{array, ops::Range};

/// The most filters of a block before LZMA2.
const FILTERS_MAX: usize = 3;

/// The bytes that a chain can hold. Each filter leaves at most 15 bytes for later, so there is always room for more.
const HELD_MAX: usize = 64;

/// The largest distance of the delta filter.
const DISTANCE_MAX: usize = 256;

/// Converts the start of the bytes, and gives the count of those that it does not change any more.
type Convert = fn(&mut Filter, &mut [u8]) -> usize;

/// One filter, and its state between two calls.
#[derive(Clone, Copy)]
pub(super) struct Filter {
    convert: Convert,
    /// The address of the next byte.
    address: u32,
    /// For x86, the opcodes in the last three bytes. Bit 0 is the last byte.
    opcodes: u32,
    /// For delta, the last bytes, the oldest first.
    last: [u8; DISTANCE_MAX],
    distance: usize,
    /// The converted bytes that wait for a later filter.
    ahead: usize,
}

impl Filter {
    const NONE: Self = Self {
        convert: delta,
        address: 0,
        opcodes: 0,
        last: [0; DISTANCE_MAX],
        distance: 0,
        ahead: 0,
    };

    /// The filter with this ID and these properties, or `None` if the format has none.
    pub(super) fn new(id: u64, properties: &[u8]) -> Option<Self> {
        let (convert, alignment): (Convert, u32) = match id {
            3 => (delta, 1),
            4 => (x86, 1),
            5 => (power_pc, 4),
            6 => (ia64, 16),
            7 => (arm, 4),
            8 => (arm_thumb, 2),
            9 => (sparc, 4),
            10 => (arm64, 4),
            11 => (risc_v, 2),
            _ => return None,
        };
        let (address, distance) = match *properties {
            [distance] if id == 3 => (0, usize::from(distance) + 1),
            [] if id != 3 => (0, 0),
            [a, b, c, d] if id != 3 => (u32::from_le_bytes([a, b, c, d]), 0),
            _ => return None,
        };
        address.is_multiple_of(alignment).then_some(Self {
            convert,
            address,
            distance,
            ..Self::NONE
        })
    }

    /// The address of the byte at `at`.
    #[expect(clippy::cast_possible_truncation, reason = "an address counts modulo 2^32")]
    fn at(&self, at: usize) -> u32 {
        self.address.wrapping_add(at as u32)
    }
}

/// The filters of a block, and the bytes that they hold until later bytes come or until the caller has room.
pub(super) struct Chain {
    filters: [Filter; FILTERS_MAX],
    count: usize,
    held: [u8; HELD_MAX],
    len: usize,
    /// The held bytes that no filter changes any more.
    ready: usize,
}

impl Chain {
    pub(super) const fn new() -> Self {
        Self {
            filters: [Filter::NONE; FILTERS_MAX],
            count: 0,
            held: [0; HELD_MAX],
            len: 0,
            ready: 0,
        }
    }

    /// Starts a block without filters.
    pub(super) fn clear(&mut self) {
        (self.count, self.len, self.ready) = (0, 0, 0);
    }

    /// Adds the next filter of the header, which has at most [`FILTERS_MAX`].
    pub(super) fn add(&mut self, filter: Filter) {
        self.filters[self.count] = filter;
        self.count += 1;
    }

    /// The bytes that [`Self::put`] can take for an output of `room` bytes.
    pub(super) fn room(&self, room: usize) -> usize {
        if self.count == 0 {
            return room;
        }
        room.max(HELD_MAX) - self.len
    }

    /// Whether bytes wait only for room.
    pub(super) const fn is_ready(&self) -> bool {
        self.ready > 0
    }

    /// Whether the caller has all bytes.
    pub(super) const fn is_drained(&self) -> bool {
        self.len == 0
    }

    /// Converts the held bytes as the last ones of the block, and moves them to `output`. Gives their count.
    pub(super) fn finish(&mut self, output: &mut [u8]) -> usize {
        if self.is_ready() || self.is_drained() {
            return 0;
        }
        self.put(&[], output)
    }

    /// Moves the ready bytes to `output`. Gives their count.
    pub(super) fn take(&mut self, output: &mut [u8]) -> usize {
        let count = self.ready.min(output.len());
        output[..count].copy_from_slice(&self.held[..count]);
        self.held.copy_within(count..self.len, 0);
        self.len -= count;
        self.ready -= count;
        count
    }

    /// Converts the next `bytes` of LZMA2 into `output`, after the caller took the ready bytes. No bytes are the end of
    /// the block. Gives the count of the bytes in `output`.
    pub(super) fn put(&mut self, bytes: &[u8], output: &mut [u8]) -> usize {
        if self.count == 0 {
            output[..bytes.len()].copy_from_slice(bytes);
            return bytes.len();
        }
        let mut own = [0; HELD_MAX];
        let len = self.len + bytes.len();
        let short = output.len() < HELD_MAX;
        let target = if short { &mut own[..len] } else { &mut output[..len] };
        let (held, fresh) = target.split_at_mut(self.len);
        held.copy_from_slice(&self.held[..self.len]);
        fresh.copy_from_slice(bytes);
        // The first filter of the header converted the block first, so it comes last here.
        let mut end = len;
        for filter in self.filters[..self.count].iter_mut().rev() {
            let from = filter.ahead;
            let count = (filter.convert)(filter, &mut target[from..end]);
            filter.address = filter.at(count);
            filter.ahead = from + count;
            if !bytes.is_empty() {
                end = filter.ahead;
            }
        }
        for filter in &mut self.filters[..self.count] {
            filter.ahead = filter.ahead.saturating_sub(end);
        }
        let given = if short { 0 } else { end };
        self.len = len - given;
        self.held[..self.len].copy_from_slice(&target[given..]);
        self.ready = end - given;
        given + self.take(&mut output[given..])
    }
}

/// Adds to each byte the byte at the distance before it.
fn delta(filter: &mut Filter, data: &mut [u8]) -> usize {
    let last = &mut filter.last[..filter.distance];
    let rest = match filter.distance {
        1 => groups::<1>(last, data),
        2 => groups::<2>(last, data),
        3 => groups::<3>(last, data),
        4 => groups::<4>(last, data),
        6 => groups::<6>(last, data),
        8 => groups::<8>(last, data),
        _ => &mut *data,
    };
    for group in rest.chunks_mut(last.len()) {
        for (byte, last) in group.iter_mut().zip(&mut *last) {
            *last = last.wrapping_add(*byte);
            *byte = *last;
        }
    }
    last.rotate_left(data.len() % filter.distance);
    data.len()
}

/// [`delta`] over the whole groups of a short distance, with the last bytes in registers. Gives the rest.
fn groups<'d, const DISTANCE: usize>(last: &mut [u8], data: &'d mut [u8]) -> &'d mut [u8] {
    let (groups, rest) = data.as_chunks_mut::<DISTANCE>();
    if let Some(last) = last.first_chunk_mut() {
        for group in groups {
            *last = array::from_fn(|i| last[i].wrapping_add(group[i]));
            *group = *last;
        }
    }
    rest
}

/// A search for the places where a branch can start. It marks 64 bytes at a time, so that few predictions fail.
#[derive(Default)]
struct Search {
    /// The end of the bytes that have marks.
    end: usize,
    /// The marks that remain in the last 64 bytes.
    marks: u64,
}

impl Search {
    /// The next marked byte in the range. `mark` gives bit 7 of each marked byte in a word, and marks no zero byte.
    #[inline(always)]
    fn next(&mut self, data: &[u8], range: Range<usize>, mark: impl Fn(u64) -> u64) -> Option<usize> {
        loop {
            while self.marks != 0 {
                let place = self.end - 64 + self.marks.trailing_zeros() as usize;
                self.marks &= self.marks - 1;
                if place >= range.start {
                    return Some(place);
                }
            }
            let rest = data.get(self.end..range.end).filter(|rest| !rest.is_empty())?;
            let mut last = [0; 64];
            let block = rest.first_chunk().unwrap_or_else(|| {
                last[..rest.len()].copy_from_slice(rest);
                &last
            });
            for word in block.as_chunks::<8>().0.iter().rev() {
                // The product moves each mark to its place in the top byte.
                let marks = mark(u64::from_le_bytes(*word)) >> 7;
                self.marks = self.marks << 8 | marks.wrapping_mul(0x0102_0408_1020_4080) >> 56;
            }
            self.end += 64;
        }
    }
}

/// Marks the first of each two bytes that have the value `fixed` in the bits of `mask`, which has no top bit.
const fn pairs(word: u64, mask: u64, fixed: u64) -> u64 {
    const ONES: u64 = u64::MAX / 0xffff;
    let others = (word ^ (ONES * fixed)) & (ONES * mask);
    !(others + ONES * 0x7fff) >> 8 & (ONES * 0x80)
}

/// x86: the operand of a CALL or a JMP whose top byte is 00 or FF. An opcode in the three bytes before it, which has
/// no such operand, puts the top byte of its own operand in this one.
fn x86(filter: &mut Filter, data: &mut [u8]) -> usize {
    let Some(end) = data.len().checked_sub(4) else {
        return 0;
    };
    let is_top = |byte: u32| matches!(byte & 0xff, 0 | 0xff);
    // The opcodes of a CALL and a JMP with an operand of four bytes: E8 and E9.
    let mark = |word: u64| {
        const ONES: u64 = u64::MAX / 0xff;
        let others = (word ^ (ONES * 0xe8)) & (ONES * 0xfe);
        !(((others & (ONES * 0x7f)) + ONES * 0x7f) | others) & (ONES * 0x80)
    };
    let (mut search, mut at, mut opcodes) = (Search::default(), 0, filter.opcodes);
    while let Some(start) = search.next(data, at..end, mark) {
        opcodes = opcodes << (start - at).min(3) & 7;
        at = start + 1;
        let next = filter.at(at + 4);
        let Some(operand) = data[at..].first_chunk_mut::<4>() else {
            break;
        };
        let target = u32::from_le_bytes(*operand);
        // The place of the top byte of the operand before.
        let place = 16u32.wrapping_sub(8 * opcodes.trailing_zeros());
        if !is_top(target >> 24) || opcodes != 0 && (!opcodes.is_power_of_two() || is_top(target >> place)) {
            opcodes = (opcodes << 1 | 1) & 7;
            continue;
        }
        let mut offset = target.wrapping_sub(next);
        if opcodes != 0 && is_top(offset >> place) {
            offset = (offset ^ ((0x100 << place) - 1)).wrapping_sub(next);
        }
        // Bit 24 is the sign.
        *operand = ((offset << 7).cast_signed() >> 7).to_le_bytes();
        at += 4;
        opcodes = 0;
    }
    let done = at.max(end);
    filter.opcodes = opcodes << (done - at).min(3) & 7;
    done
}

/// Converts each instruction of four bytes with its address.
#[inline(always)]
fn words(filter: &Filter, data: &mut [u8], convert: impl Fn([u8; 4], u32) -> [u8; 4]) -> usize {
    let (words, _) = data.as_chunks_mut();
    let mut address = filter.address;
    for word in &mut *words {
        *word = convert(*word, address);
        address = address.wrapping_add(4);
    }
    4 * words.len()
}

/// ARM: BL without a condition.
fn arm(filter: &mut Filter, data: &mut [u8]) -> usize {
    words(filter, data, |word, address| {
        let code = u32::from_le_bytes(word);
        if code >> 24 != 0xeb {
            return word;
        }
        let offset = code.wrapping_sub(address.wrapping_add(8) >> 2);
        (0xeb00_0000 | offset & 0xff_ffff).to_le_bytes()
    })
}

/// ARM64: BL, and ADRP with a target within 512 MiB. It has no branch, so that LLVM uses vectors.
fn arm64(filter: &mut Filter, data: &mut [u8]) -> usize {
    words(filter, data, |word, address| {
        let code = u32::from_le_bytes(word);
        let call = 0x9400_0000 | code.wrapping_sub(address >> 2) & 0x3ff_ffff;
        let page = code >> 29 & 3 | code >> 3 & 0x1f_fffc;
        let is_near = code & 0x9f00_0000 == 0x9000_0000 && page.wrapping_add(0x2_0000) & 0x1c_0000 == 0;
        let page = page.wrapping_sub(address >> 12);
        let sign = 0u32.wrapping_sub(page & 0x2_0000) & 0xe0_0000;
        let near = code & 0x9000_001f | (page & 3) << 29 | (page & 0x3_fffc) << 3 | sign;
        let other = if is_near { near } else { code };
        (if code >> 26 == 0x25 { call } else { other }).to_le_bytes()
    })
}

/// PowerPC, big-endian: BL with a relative target.
fn power_pc(filter: &mut Filter, data: &mut [u8]) -> usize {
    words(filter, data, |word, address| {
        let code = u32::from_be_bytes(word);
        if code & 0xfc00_0003 != 0x4800_0001 {
            return word;
        }
        (0x4800_0001 | code.wrapping_sub(address) & 0x3ff_fffc).to_be_bytes()
    })
}

/// SPARC: CALL with a target within 16 MiB.
fn sparc(filter: &mut Filter, data: &mut [u8]) -> usize {
    words(filter, data, |word, address| {
        let code = u32::from_be_bytes(word);
        if !matches!(code >> 22, 0x100 | 0x1ff) {
            return word;
        }
        // Bit 22 is the sign.
        let offset = (code.wrapping_sub(address >> 2) << 9).cast_signed() >> 9;
        (0x4000_0000 | offset.cast_unsigned() & 0x3fff_ffff).to_be_bytes()
    })
}

/// ARM Thumb: BL, a pair of instructions of two bytes.
fn arm_thumb(filter: &mut Filter, data: &mut [u8]) -> usize {
    let end = (data.len() & !1).saturating_sub(2);
    let mark = |word| pairs(word, 0x7800, 0x7000) & word >> 8;
    let (mut search, mut at) = (Search::default(), 0);
    while let Some(start) = search.next(data, at..end, mark) {
        let Some(pair) = data[start..].first_chunk_mut::<4>() else {
            break;
        };
        let code = u32::from_le_bytes(*pair);
        at = start + 2;
        if code >> 27 == 0x1f {
            at += 2;
            let target = (code & 0x7ff) << 11 | code >> 16 & 0x7ff;
            let offset = target.wrapping_sub(filter.at(at) >> 1);
            *pair = (0xf800_f000 | offset >> 11 & 0x7ff | (offset & 0x7ff) << 16).to_le_bytes();
        }
    }
    at.max(end)
}

/// IA-64: the branches in the slots of each bundle of 16 bytes.
fn ia64(filter: &mut Filter, data: &mut [u8]) -> usize {
    /// For each pair of templates, the slots that can hold a branch.
    const BRANCHES: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 4, 6, 0, 7, 4, 0, 4, 0];
    let field = |target: u64| (target & 0xf_ffff) << 13 | (target & 0x10_0000) << 16;
    let (bundles, _) = data.as_chunks_mut::<16>();
    let mut address = filter.address;
    for bundle in &mut *bundles {
        let slots = BRANCHES[usize::from(bundle[0] >> 1 & 15)];
        // The first byte of a word that holds each slot of 41 bits, and the place of the slot in it.
        for (slot, (from, place)) in [(0, 5), (5, 6), (8, 23)].into_iter().enumerate() {
            if slots >> slot & 1 == 1
                && let Some(word) = bundle[from..].first_chunk_mut()
            {
                let bits = u64::from_le_bytes(*word);
                let code = bits >> place;
                if code >> 37 & 15 == 5 && code >> 9 & 7 == 0 {
                    let target = code >> 13 & 0xf_ffff | code >> 16 & 0x10_0000;
                    let offset = target.wrapping_sub(u64::from(address >> 4));
                    *word = (bits ^ (field(target) ^ field(offset)) << place).to_le_bytes();
                }
            }
        }
        address = address.wrapping_add(16);
    }
    16 * bundles.len()
}

/// RISC-V: JAL to the link registers, and AUIPC with the instruction that takes its result. The encoder writes such a
/// pair as an AUIPC to x2, with the other instruction in its immediate and the target after it. It writes a pair that
/// already has this form as the pair that it stands for.
fn risc_v(filter: &mut Filter, data: &mut [u8]) -> usize {
    let end = (data.len() & !1).saturating_sub(6);
    let mark = |word| pairs(word, 0xdff, 0xef) | pairs(word, 0x7f, 0x17);
    let (mut search, mut at) = (Search::default(), 0);
    while let Some(start) = search.next(data, at..end, mark) {
        at = start;
        let ([first, second, ..], _) = data[at..].as_chunks_mut::<4>() else {
            break;
        };
        let (code, next, address) = (u32::from_le_bytes(*first), u32::from_le_bytes(*second), filter.at(at));
        if code & 0x7f == 0x6f {
            at += 4;
            let target = (code >> 12 & 15) << 17 | (code >> 16 & 0xff) << 9 | code >> 24 << 1;
            let offset = target.wrapping_sub(address);
            let immediate =
                offset & 0xf_f000 | (offset & 0x800) << 9 | (offset & 0x7fe) << 20 | (offset & 0x10_0000) << 11;
            *first = (code & 0xfff | immediate).to_le_bytes();
        } else {
            let (auipc, other) = if code & 0xe80 != 0 {
                if (code << 8 ^ next.wrapping_sub(3)) & 0xf_8003 != 0 {
                    at += 6;
                    continue;
                }
                (0x117 | next << 12, (code & 0xffff_f000).wrapping_add(next >> 20))
            } else {
                let register = code >> 27;
                if code.wrapping_sub(0x3117) << 18 >= register & 0x1d {
                    at += 4;
                    continue;
                }
                let offset = next.swap_bytes().wrapping_sub(address);
                (
                    0x17 | register << 7 | offset.wrapping_add(0x800) & 0xffff_f000,
                    code >> 12 | offset << 20,
                )
            };
            (*first, *second) = (auipc.to_le_bytes(), other.to_le_bytes());
            at += 8;
        }
    }
    at.max(end)
}
