//! The form of a compressed meta-block in the stream, RFC 7932 Section 9.2: the block switch codes, the context
//! maps, the prefix codes, then the commands.

use super::super::tables::BLOCK_COUNT;
use super::bits::Bits;
use super::code::{
    ALPHABET_MAX, Code, Count, Lengths, Scratch, Sink, best_code, build_and_store, smoothed_code, store,
};
use super::literal::{Map, Mode};
use super::parse::{Distances, floor_log2};
use super::split::Split;

/// The literal context mode UTF8, RFC 7932 Section 7.1.
const LITERAL_CONTEXT_BITS: u32 = 6;
const DISTANCE_CONTEXT_BITS: u32 = 2;
/// The most distance symbols: 3 postfix bits and 120 direct codes.
pub(super) const DISTANCE_SYMBOLS: usize = 544;

/// Writes the length of a meta-block, RFC 7932 Section 9.2: the count of nibbles, then the length less one.
fn put_length(w: &mut Bits<'_>, len: usize) {
    let bits = if len == 1 { 1 } else { (len - 1).ilog2() + 1 };
    let nibbles = if bits < 16 { 4 } else { bits.div_ceil(4) };
    w.put(2, u64::from(nibbles - 4));
    w.put_wide(4 * nibbles, (len - 1) as u64);
}

/// Writes the first fields of a compressed meta-block of `len` bytes.
fn put_length_header(w: &mut Bits<'_>, len: usize, last: bool) {
    w.put(1, u64::from(last));
    if last {
        w.put(1, 0);
    }
    put_length(w, len);
    if !last {
        w.put(1, 0);
    }
}

/// Writes the header of a meta-block of `len` bytes stored as they are, and the padding to a byte boundary. The last
/// meta-block of a stream cannot be uncompressed, so an empty last meta-block follows it.
pub(super) fn put_uncompressed_header(w: &mut Bits<'_>, len: usize) {
    w.put(1, 0);
    put_length(w, len);
    w.put(1, 1);
    w.align();
}

/// Writes a number from 0 to 255, RFC 7932 Section 9.2.
fn put_byte_count(w: &mut impl Sink, n: usize) {
    if n == 0 {
        w.put(1, 0);
    } else {
        let bits = n.ilog2();
        w.put(1, 1);
        w.put(3, u64::from(bits));
        w.put(bits, (n - (1 << bits)) as u64);
    }
}

/// The block count code of `len`, RFC 7932 Section 6.
#[inline]
fn block_count_code(len: u32) -> usize {
    let mut code = if len >= 177 {
        if len >= 753 { 20 } else { 14 }
    } else if len >= 41 {
        7
    } else {
        0
    };
    while code < BLOCK_COUNT.len() - 1 && len >= BLOCK_COUNT[code + 1].0 {
        code += 1;
    }
    code
}

/// The code of the next block type: 1 for the type after the last, 0 for the second last, else the type plus 2.
#[derive(Clone, Copy)]
struct TypeCodes {
    last: usize,
    second_last: usize,
}

impl TypeCodes {
    const NEW: Self = Self {
        last: 1,
        second_last: 0,
    };

    #[inline]
    fn next(&mut self, kind: usize) -> usize {
        let code = if kind == self.last + 1 {
            1
        } else if kind == self.second_last {
            0
        } else {
            kind + 2
        };
        self.second_last = self.last;
        self.last = kind;
        code
    }
}

/// The codes of the block switches of one category, and where its blocks are.
#[derive(Clone, Copy)]
pub(super) struct Switches {
    type_depth: [u8; 258],
    type_bits: [u16; 258],
    count_depth: [u8; 26],
    count_bits: [u16; 26],
    types: TypeCodes,
    block: usize,
    /// The symbols left in the current block.
    left: u32,
    kind: usize,
}

impl Switches {
    /// Builds and writes the block switch codes of `split`, and the count of its first block.
    pub(super) const EMPTY: Self = Self {
        type_depth: [0; 258],
        type_bits: [0; 258],
        count_depth: [0; 26],
        count_bits: [0; 26],
        types: TypeCodes::NEW,
        block: 0,
        left: 0,
        kind: 0,
    };

    pub(super) fn store(split: &Split<'_>, w: &mut impl Sink, scratch: &mut Scratch) -> Self {
        let mut s = Self {
            type_depth: [0; 258],
            type_bits: [0; 258],
            count_depth: [0; 26],
            count_bits: [0; 26],
            types: TypeCodes::NEW,
            block: 0,
            left: if split.len == 0 { 0 } else { split.block(0).1 },
            kind: 0,
        };
        let mut type_histogram = [0_u32; 258];
        let mut count_histogram = [0_u32; 26];
        let mut types = TypeCodes::NEW;
        for i in 0..split.len {
            let (kind, len) = split.block(i);
            let code = types.next(kind);
            if i != 0 {
                type_histogram[code] += 1;
            }
            count_histogram[block_count_code(len)] += 1;
        }
        put_byte_count(w, split.types - 1);
        if split.types > 1 {
            let alphabet = split.types + 2;
            build_and_store(
                &type_histogram[..alphabet],
                alphabet,
                &mut s.type_depth,
                &mut s.type_bits,
                w,
                scratch,
            );
            build_and_store(&count_histogram, 26, &mut s.count_depth, &mut s.count_bits, w, scratch);
            let (kind, len) = split.block(0);
            s.put_switch(w, kind, len, true);
        }
        s
    }

    fn put_switch(&mut self, w: &mut impl Sink, kind: usize, len: u32, first: bool) {
        let code = self.types.next(kind);
        if !first {
            w.put(u32::from(self.type_depth[code]), u64::from(self.type_bits[code]));
        }
        let count = block_count_code(len);
        w.put(u32::from(self.count_depth[count]), u64::from(self.count_bits[count]));
        let (base, extra) = BLOCK_COUNT[count];
        w.put(extra, u64::from(len - base));
    }

    /// The bits of the switches in the data, after the first block.
    pub(super) fn data_bits(&self, split: &Split<'_>) -> u64 {
        let mut copy = *self;
        let mut count = Count(0);
        for i in 1..split.len {
            let (kind, len) = split.block(i);
            copy.put_switch(&mut count, kind, len, false);
        }
        count.0
    }

    /// The type of the block of the next symbol, after the switch to it if the last block ended.
    #[inline]
    pub(super) fn next(&mut self, split: &Split<'_>, w: &mut Bits<'_>) -> usize {
        if self.left == 0 {
            self.block += 1;
            let (kind, len) = split.block(self.block);
            self.put_switch(w, kind, len, false);
            self.left = len;
            self.kind = kind;
        }
        self.left -= 1;
        self.kind
    }

    /// The type of the block of the next symbols, after the switch to it if the last block ended, and how many of
    /// `want` symbols the block holds.
    #[inline]
    pub(super) fn span(&mut self, split: &Split<'_>, w: &mut Bits<'_>, want: u32) -> (usize, u32) {
        let kind = self.next(split, w);
        let more = self.left.min(want - 1);
        self.left -= more;
        (kind, more + 1)
    }
}

/// Writes a context map where each block type uses one histogram for each context, RFC 7932 Section 7.3.
pub(super) fn put_trivial_map(w: &mut impl Sink, types: usize, context_bits: u32, scratch: &mut Scratch) {
    put_byte_count(w, types - 1);
    if types <= 1 {
        return;
    }
    // Each type is its index, then a run of the 2^bits - 1 zeros that move-to-front makes of the repeats.
    let repeat = context_bits - 1;
    let alphabet = types + repeat as usize;
    let mut histogram = [0_u32; 256 + 6];
    #[expect(clippy::cast_possible_truncation, reason = "at most 256 types")]
    let count = types as u32;
    histogram[repeat as usize] = count;
    histogram[0] = 1;
    histogram[context_bits as usize..alphabet].fill(1);
    w.put(1, 1);
    w.put(4, u64::from(repeat - 1));
    let mut depth = [0_u8; 256 + 6];
    let mut bits = [0_u16; 256 + 6];
    build_and_store(&histogram[..alphabet], alphabet, &mut depth, &mut bits, w, scratch);
    for i in 0..types {
        let code = if i == 0 { 0 } else { i + context_bits as usize - 1 };
        w.put(u32::from(depth[code]), u64::from(bits[code]));
        w.put(u32::from(depth[repeat as usize]), u64::from(bits[repeat as usize]));
        w.put(repeat, (1 << repeat) - 1);
    }
    w.put(1, 1);
}

/// The move-to-front index of each value of a context map, RFC 7932 Section 7.3.
fn move_to_front(map: impl Iterator<Item = u8>) -> impl Iterator<Item = usize> {
    let mut order: [u8; 256] = core::array::from_fn(|i| {
        #[expect(clippy::cast_possible_truncation, reason = "an index of 256 values")]
        let v = i as u8;
        v
    });
    map.map(move |value| {
        let index = order.iter().position(|&v| v == value).unwrap_or(0);
        order.copy_within(..index, 1);
        order[0] = value;
        index
    })
}

/// Gives each symbol of a context map after move-to-front, and its extra bits: a run of zeros takes the prefix
/// symbols 1 to `max_prefix`, and each other value moves up by `max_prefix`.
fn context_symbols(map: impl Iterator<Item = u8>, max_prefix: u32, mut each: impl FnMut(usize, u32)) {
    let mut zeros = 0_u32;
    let flush = |zeros: &mut u32, each: &mut dyn FnMut(usize, u32)| {
        while *zeros != 0 {
            if *zeros < (2 << max_prefix) {
                let prefix = floor_log2(*zeros as usize);
                each(prefix, *zeros - (1 << prefix));
                *zeros = 0;
            } else {
                each(max_prefix as usize, (1 << max_prefix) - 1);
                *zeros -= (2 << max_prefix) - 1;
            }
        }
    };
    for index in move_to_front(map) {
        if index == 0 {
            zeros += 1;
        } else {
            flush(&mut zeros, &mut each);
            each(index + max_prefix as usize, 0);
        }
    }
    flush(&mut zeros, &mut each);
}

/// Writes the context map `map` of `clusters` histograms, with move-to-front and runs of zeros.
fn put_map<I: Iterator<Item = u8> + Clone>(w: &mut impl Sink, map: I, clusters: usize, scratch: &mut Scratch) {
    put_byte_count(w, clusters - 1);
    if clusters == 1 {
        return;
    }
    let (mut run, mut longest) = (0_usize, 0);
    for index in move_to_front(map.clone()) {
        run = if index == 0 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    #[expect(clippy::cast_possible_truncation, reason = "the prefix is at most 6")]
    let max_prefix = if longest > 0 {
        floor_log2(longest).min(6) as u32
    } else {
        0
    };
    let mut histogram = [0_u32; 256 + 6];
    context_symbols(map.clone(), max_prefix, |symbol, _| histogram[symbol] += 1);
    w.put(1, u64::from(max_prefix > 0));
    if max_prefix > 0 {
        w.put(4, u64::from(max_prefix - 1));
    }
    let alphabet = clusters + max_prefix as usize;
    let mut depth = [0_u8; 256 + 6];
    let mut bits = [0_u16; 256 + 6];
    build_and_store(&histogram[..alphabet], alphabet, &mut depth, &mut bits, w, scratch);
    context_symbols(map, max_prefix, |symbol, extra| {
        w.put(u32::from(depth[symbol]), u64::from(bits[symbol]));
        if symbol > 0 && symbol <= max_prefix as usize {
            // A prefix symbol of a run takes as many extra bits as its value.
            #[expect(clippy::cast_possible_truncation, reason = "a prefix symbol is at most 6")]
            let bits = symbol as u32;
            w.put(bits, u64::from(extra));
        }
    });
    w.put(1, 1);
}

/// Builds the code of each of the `count` histograms of `histograms`, `stride` words apart, and writes it. Each
/// histogram is replaced with its code: the bit-reversed codeword of each symbol above its length in bits 16 and
/// up. Gives the bits of the symbols that the codes write.
pub(super) fn put_codes(
    w: &mut Bits<'_>,
    histograms: &mut [u32],
    stride: usize,
    count: usize,
    alphabet: usize,
    lengths: Lengths,
    scratch: &mut Scratch,
) -> u64 {
    let mut code = Code::NEW;
    let mut data = 0;
    for h in histograms.chunks_exact_mut(stride).take(count) {
        // A code of smoothed counts needs no count of its header bits.
        let symbols = match lengths {
            Lengths::Best => best_code(&h[..alphabet], alphabet, &mut code, scratch).1,
            Lengths::Smoothed => smoothed_code(&h[..alphabet], &mut code, scratch),
        };
        data += symbols;
        store(&code, alphabet, w, scratch);
        // Each symbol without a count keeps its count of 0, which is the code of no bits.
        code.each(|s, bits, depth| h[s] = u32::from(bits) | (u32::from(depth) << 16));
    }
    data
}

/// The bits of the distance category of a meta-block with the split `split` and its `count` histograms, `stride`
/// words apart: the block switches, the context map, the codes, the symbols, and their `extra` bits.
pub(super) fn distance_bits(
    split: &Split<'_>,
    histograms: &[u32],
    stride: usize,
    count: usize,
    alphabet: usize,
    extra: u64,
    scratch: &mut Scratch,
) -> u64 {
    let mut bits = Count(extra);
    let switches = Switches::store(split, &mut bits, scratch);
    bits.0 += switches.data_bits(split);
    put_trivial_map(&mut bits, count, DISTANCE_CONTEXT_BITS, scratch);
    let mut code = Code::NEW;
    for h in histograms.chunks_exact(stride).take(count) {
        bits.0 += best_code(&h[..alphabet], alphabet, &mut code, scratch).0;
    }
    bits.0
}

#[inline]
pub(super) fn put_code(w: &mut Bits<'_>, code: u32) {
    w.put(code >> 16, u64::from(code & 0xFFFF));
}

/// The histograms of one category of a meta-block: `count` of them, `stride` words apart.
pub(super) struct Codes<'a> {
    pub(super) split: Split<'a>,
    pub(super) histograms: &'a mut [u32],
    pub(super) stride: usize,
    pub(super) count: usize,
}

/// The parts of a compressed meta-block that its header gives.
pub(super) struct Header<'a> {
    pub(super) len: usize,
    pub(super) last: bool,
    pub(super) literals: Codes<'a>,
    /// The contexts of the literals, when they have more than one code for each block type.
    pub(super) literal_map: Option<Map>,
    /// The counts that the literal codes take their lengths from.
    pub(super) literal_lengths: Lengths,
    pub(super) commands: Codes<'a>,
    pub(super) distances: Codes<'a>,
    pub(super) distance_params: Distances,
}

/// Writes the header of a compressed meta-block and the codes of its histograms, which replace them. Gives the
/// block switch codes of the literals, the commands, and the distances, and the bits of their switches and symbols
/// in the data.
pub(super) fn put_header(w: &mut Bits<'_>, h: Header<'_>, scratch: &mut Scratch) -> ([Switches; 3], u64) {
    put_length_header(w, h.len, h.last);
    let switches = [
        Switches::store(&h.literals.split, w, scratch),
        Switches::store(&h.commands.split, w, scratch),
        Switches::store(&h.distances.split, w, scratch),
    ];
    let mut data = switches[0].data_bits(&h.literals.split)
        + switches[1].data_bits(&h.commands.split)
        + switches[2].data_bits(&h.distances.split);
    let params = h.distance_params;
    w.put(2, u64::from(params.postfix));
    w.put(4, u64::from(params.direct >> params.postfix));
    let mode = h.literal_map.map_or(Mode::Utf8, |map| map.mode);
    for _ in 0..h.literals.split.types {
        w.put(2, mode as u64);
    }
    match h.literal_map {
        None => put_trivial_map(w, h.literals.count, LITERAL_CONTEXT_BITS, scratch),
        Some(map) => {
            let types = h.literals.split.types;
            let entries = (0..types).flat_map(|t| {
                map.codes.iter().map(move |&c| {
                    #[expect(clippy::cast_possible_truncation, reason = "at most 256 histograms")]
                    let h = (t * map.count + usize::from(c)) as u8;
                    h
                })
            });
            put_map(w, entries, h.literals.count, scratch);
        }
    }
    put_trivial_map(w, h.distances.count, DISTANCE_CONTEXT_BITS, scratch);
    for (codes, alphabet, lengths) in [
        (h.literals, 256, h.literal_lengths),
        (h.commands, ALPHABET_MAX, Lengths::Best),
        (h.distances, params.alphabet(), Lengths::Best),
    ] {
        data += put_codes(
            w,
            codes.histograms,
            codes.stride,
            codes.count,
            alphabet,
            lengths,
            scratch,
        );
    }
    (switches, data)
}
