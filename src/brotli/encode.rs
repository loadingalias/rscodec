//! Brotli encoding into caller-owned buffers. See [`Encoder`].

mod bits;
mod code;
mod parse;
mod split;
mod store;

use bits::Bits;
use code::{ALPHABET_MAX, Scratch, raw_code};
use parse::{Command, Commands, Distances, Finder, INITIAL_DISTANCES, Lookups, Parse, Sweep, Switch, Tagged};
use split::{Split, Splitter, bits, entropy, literal_contexts, utf8_context};
use store::{Category, DISTANCE_SYMBOLS, MetaBlock, distance_bits, put_meta_block, put_uncompressed};

use crate::stream::{Progress, Status};

/// A quality of compression: a higher quality searches more and writes fewer bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Quality {
    /// Quality 4: one hash of 5 bytes with 4 slots.
    Q4,
    /// Quality 5: the last 16 positions of each hash of 4 bytes, and a literal context map.
    Q5,
    /// Quality 6: the last 32 positions of each hash of 4 bytes.
    Q6,
}

/// The longest input of a meta-block.
const META_MAX: usize = 1 << 20;
/// The commands of a meta-block. A meta-block with more ends early.
const COMMANDS_MAX: usize = 1 << 17;
const LITERAL_BLOCKS: usize = META_MAX / 512 + 1;
const COMMAND_BLOCKS: usize = COMMANDS_MAX / 1024 + 1;
const DISTANCE_BLOCKS: usize = COMMANDS_MAX / 512 + 1;
/// The literal histograms: 256 block types, and one for the open run of each of up to 13 contexts.
const LITERAL_HISTOGRAMS: usize = 256 + 13;
const COMMAND_HISTOGRAMS: usize = if COMMAND_BLOCKS < 257 { COMMAND_BLOCKS } else { 257 };
const DISTANCE_HISTOGRAMS: usize = if DISTANCE_BLOCKS < 257 { DISTANCE_BLOCKS } else { 257 };
const SPLIT_WORDS: usize = 4 * COMMANDS_MAX
    + LITERAL_BLOCKS
    + COMMAND_BLOCKS
    + DISTANCE_BLOCKS
    + 256 * LITERAL_HISTOGRAMS
    + ALPHABET_MAX * COMMAND_HISTOGRAMS
    + DISTANCE_SYMBOLS * DISTANCE_HISTOGRAMS;

/// The finders of each quality: a short hash for the first `SWITCH_FROM` bytes of a stream, and a long hash
/// after them.
const SWITCH_FROM: usize = 1 << 16;
const Q4_SHORT_BITS: u32 = 17;
const Q4_LONG_BITS: u32 = 20;
const TAG_SHORT_BITS: u32 = 14;
const TAG_LONG_BITS: u32 = 16;

type Q4Finder<'a> = Switch<Sweep<'a, Q4_SHORT_BITS, 5, true>, Sweep<'a, Q4_LONG_BITS, 7, false>>;
type TagFinder<'a> = Switch<Tagged<'a, TAG_SHORT_BITS, 4>, Tagged<'a, TAG_LONG_BITS, 5>>;

impl Quality {
    /// The words of the match finder.
    const fn hash_words(self) -> usize {
        match self {
            Self::Q4 => (1 << Q4_SHORT_BITS) + (1 << Q4_LONG_BITS),
            Self::Q5 | Self::Q6 => {
                (1 << TAG_SHORT_BITS)
                    + (1 << (TAG_SHORT_BITS + self.ring_bits()))
                    + (1 << TAG_LONG_BITS)
                    + (1 << (TAG_LONG_BITS + self.ring_bits()))
            }
        }
    }

    const fn ring_bits(self) -> u32 {
        match self {
            Self::Q4 | Self::Q5 => 4,
            Self::Q6 => 5,
        }
    }

    const fn tag_bytes(self) -> usize {
        match self {
            Self::Q4 => 0,
            Self::Q5 | Self::Q6 => {
                (1 << (TAG_SHORT_BITS + self.ring_bits())) + (1 << (TAG_LONG_BITS + self.ring_bits()))
            }
        }
    }
}

/// What the input of a call ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flush {
    /// More input follows.
    None,
    /// The input ends the stream.
    Finish,
}

/// A Brotli encoder for one stream at a time.
///
/// The caller lends two buffers: [`Encoder::words`] words and [`Encoder::bytes`] bytes for the quality.
/// Encoding allocates nothing.
pub struct Encoder<W, B> {
    words: W,
    bytes: B,
    quality: Quality,
    window_bits: u32,
    /// The value of the first position of the next stream in the match finders: above each value stored before,
    /// so no stream clears the tables.
    origin: u32,
}

impl<W, B> core::fmt::Debug for Encoder<W, B> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("quality", &self.quality)
            .field("window_bits", &self.window_bits)
            .finish_non_exhaustive()
    }
}

/// The parts of the word buffer that a meta-block uses.
struct Work<'a> {
    commands: &'a mut [[u32; 4]],
    literal_blocks: &'a mut [u32],
    command_blocks: &'a mut [u32],
    distance_blocks: &'a mut [u32],
    literal_histograms: &'a mut [[u32; 256]],
    command_histograms: &'a mut [[u32; ALPHABET_MAX]],
    distance_histograms: &'a mut [[u32; DISTANCE_SYMBOLS]],
    scratch: Scratch,
}

impl<W, B> Encoder<W, B>
where
    W: AsMut<[u32]>,
    B: AsMut<[u8]>,
{
    /// The words that an encoder at `quality` needs.
    #[must_use]
    pub const fn words(quality: Quality) -> usize {
        quality.hash_words() + SPLIT_WORDS
    }

    /// The bytes that an encoder at `quality` needs.
    #[must_use]
    pub const fn bytes(quality: Quality) -> usize {
        quality.tag_bytes()
    }

    /// The most bytes that one call with the whole input of `len` bytes writes.
    #[must_use]
    pub const fn bound(len: usize) -> usize {
        2 * len + 512 * (len / META_MAX + 1) + 16
    }

    /// An encoder at `quality` whose stream declares a window of `1 << window_bits` bytes, from 10 to 24 bits.
    /// Gives `None` for another window, or for buffers shorter than [`Encoder::words`] and [`Encoder::bytes`].
    pub fn new(quality: Quality, window_bits: u32, mut words: W, mut bytes: B) -> Option<Self> {
        if !(10..=24).contains(&window_bits)
            || words.as_mut().len() < Self::words(quality)
            || bytes.as_mut().len() < Self::bytes(quality)
        {
            return None;
        }
        // A table that held other data would give other copies, so two encodes of one input could differ.
        words.as_mut()[..quality.hash_words()].fill(0);
        bytes.as_mut()[..quality.tag_bytes()].fill(0);
        Some(Self {
            words,
            bytes,
            quality,
            window_bits,
            origin: 1,
        })
    }

    /// Encodes the whole stream of `input` into `output`, which holds [`Encoder::bound`] bytes.
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], _flush: Flush) -> Progress {
        let written = self.once(input, output);
        Progress {
            read: input.len(),
            written,
            status: Status::Done,
        }
    }

    fn once(&mut self, input: &[u8], output: &mut [u8]) -> usize {
        let quality = self.quality;
        let words = self.words.as_mut();
        let (hash, rest) = words.split_at_mut(quality.hash_words());
        let (commands, rest) = rest.split_at_mut(4 * COMMANDS_MAX);
        let (literal_blocks, rest) = rest.split_at_mut(LITERAL_BLOCKS);
        let (command_blocks, rest) = rest.split_at_mut(COMMAND_BLOCKS);
        let (distance_blocks, rest) = rest.split_at_mut(DISTANCE_BLOCKS);
        let (literal_histograms, rest) = rest.split_at_mut(256 * LITERAL_HISTOGRAMS);
        let (command_histograms, rest) = rest.split_at_mut(ALPHABET_MAX * COMMAND_HISTOGRAMS);
        let distance_histograms = &mut rest[..DISTANCE_SYMBOLS * DISTANCE_HISTOGRAMS];
        let mut work = Work {
            commands: commands.as_chunks_mut().0,
            literal_blocks,
            command_blocks,
            distance_blocks,
            literal_histograms: literal_histograms.as_chunks_mut().0,
            command_histograms: command_histograms.as_chunks_mut().0,
            distance_histograms: distance_histograms.as_chunks_mut().0,
            scratch: Scratch::NEW,
        };
        let mut w = Bits::new(output, 0, 0, 0);
        put_window(&mut w, self.window_bits);
        if input.is_empty() {
            w.put(2, 0b11);
            w.align();
            return w.parts().0;
        }
        // The values of a stream are the origin plus its positions. Near 2^32 the tables start again.
        let len = u32::try_from(input.len()).unwrap_or(u32::MAX);
        if self.origin.checked_add(len).is_none_or(|end| end == u32::MAX) {
            hash.fill(0);
            self.bytes.as_mut()[..quality.tag_bytes()].fill(0);
            self.origin = 1;
        }
        let origin = self.origin;
        self.origin += len;
        let window = (1 << self.window_bits) - 16;
        match quality {
            Quality::Q4 => {
                let (short, long) = hash.split_at_mut(1 << Q4_SHORT_BITS);
                let mut finder: Q4Finder<'_> = Switch {
                    short: Sweep {
                        slots: short,
                        origin,
                        lookups: Lookups::default(),
                    },
                    long: Sweep {
                        slots: long,
                        origin,
                        lookups: Lookups::default(),
                    },
                    from: SWITCH_FROM,
                };
                run(&mut finder, input, &mut w, quality, window, &mut work);
            }
            Quality::Q5 | Quality::Q6 => {
                let ring_bits = quality.ring_bits();
                let (short_counts, rest) = hash.split_at_mut(1 << TAG_SHORT_BITS);
                let (short_positions, rest) = rest.split_at_mut(1 << (TAG_SHORT_BITS + ring_bits));
                let (long_counts, long_positions) = rest.split_at_mut(1 << TAG_LONG_BITS);
                let tags = &mut self.bytes.as_mut()[..quality.tag_bytes()];
                let (short_tags, long_tags) = tags.split_at_mut(1 << (TAG_SHORT_BITS + ring_bits));
                let mut finder: TagFinder<'_> = Switch {
                    short: Tagged {
                        counts: short_counts,
                        positions: short_positions,
                        tags: short_tags,
                        ring_bits,
                        origin,
                        lookups: Lookups::default(),
                    },
                    long: Tagged {
                        counts: long_counts,
                        positions: long_positions,
                        tags: long_tags,
                        ring_bits,
                        origin,
                        lookups: Lookups::default(),
                    },
                    from: SWITCH_FROM,
                };
                run(&mut finder, input, &mut w, quality, window, &mut work);
            }
        }
        w.parts().0
    }
}

/// Writes the window size of the stream header, RFC 7932 Section 9.1.
fn put_window(w: &mut Bits<'_>, window_bits: u32) {
    let window_bits = u64::from(window_bits);
    match window_bits {
        16 => w.put(1, 0),
        17 => w.put(7, 1),
        18.. => w.put(4, ((window_bits - 17) << 1) | 1),
        _ => w.put(7, ((window_bits - 8) << 4) | 1),
    }
}

/// Parses and writes the meta-blocks of `input`.
fn run<F: Finder>(
    finder: &mut F,
    input: &[u8],
    w: &mut Bits<'_>,
    quality: Quality,
    window: usize,
    work: &mut Work<'_>,
) {
    let mut state = Parse {
        ring: INITIAL_DISTANCES,
        insert: 0,
    };
    let mut start = 0;
    while start < input.len() {
        let end = input.len().min(start + META_MAX);
        let saved = state.ring;
        let mut commands = Commands {
            list: work.commands,
            len: 0,
            literals: 0,
        };
        let stop = parse::parse(finder, input, start, end, window, &mut state, &mut commands);
        if state.insert > 0 {
            commands.push(Command::insert_only(state.insert));
            commands.literals += state.insert;
            state.insert = 0;
        }
        let (count, literals) = (commands.len, commands.literals);
        let last = stop == input.len();
        if !meta_block(w, input, start, stop, last, count, literals, quality, work) {
            // The decoder keeps its last distances over an uncompressed meta-block.
            state.ring = saved;
        }
        start = stop;
    }
}

/// Whether to compress a meta-block: not one of 2 bytes or less, nor one of nearly only literals whose sampled
/// cost is near 8 bits each.
fn should_compress(data: &[u8], literals: usize, commands: usize) -> bool {
    let bytes = data.len();
    if bytes <= 2 {
        return false;
    }
    if commands < (bytes >> 8) + 2 && literals * 100 > bytes * 99 {
        let mut histogram = [0_u32; 256];
        for &b in data.iter().step_by(13) {
            histogram[usize::from(b)] += 1;
        }
        // 7.92 bits a byte over a sample of one byte in 13.
        #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
        let limit = (bits(bytes as i64) * 792) / 1300;
        if entropy(&histogram) > limit {
            return false;
        }
    }
    true
}

/// Builds and writes the meta-block of `data[start..stop]` from the first `count` commands of `work`. Gives
/// whether it is compressed: a meta-block that compresses to more than 4 bytes over its length is stored as it is.
#[expect(clippy::too_many_arguments, reason = "the parts of one meta-block")]
fn meta_block(
    w: &mut Bits<'_>,
    data: &[u8],
    start: usize,
    stop: usize,
    last: bool,
    count: usize,
    literals: usize,
    quality: Quality,
    work: &mut Work<'_>,
) -> bool {
    let len = stop - start;
    let commands = &work.commands[..count];
    if !should_compress(&data[start..stop], literals, count) {
        put_uncompressed(w, &data[start..stop], last);
        return false;
    }
    let (mark, before) = (w.mark(), w.count());
    let map = if quality >= Quality::Q5 {
        literal_contexts(&data[start..stop], len >= 1 << 20)
    } else {
        None
    };
    let contexts = map.map_or(1, |m| usize::from(m.iter().copied().max().unwrap_or(0)) + 1);
    let new_split = |blocks| Split {
        blocks,
        len: 0,
        types: 0,
    };
    let mut literal = Splitter::new(
        new_split(&mut *work.literal_blocks),
        &mut *work.literal_histograms,
        contexts,
        256,
        512,
        bits(400),
    );
    let mut command = Splitter::new(
        new_split(&mut *work.command_blocks),
        &mut *work.command_histograms,
        1,
        ALPHABET_MAX,
        1024,
        bits(500),
    );
    let params = distance_params(
        commands,
        work.distance_blocks,
        work.distance_histograms,
        &mut work.scratch,
    );
    let mut pos = start;
    let (mut p1, mut p2) = (
        if pos >= 1 { data[pos - 1] } else { 0 },
        if pos >= 2 { data[pos - 2] } else { 0 },
    );
    for &packed in commands {
        let cmd = Command::unpack(packed);
        command.add(usize::from(cmd.symbol), 0);
        for &b in &data[pos..pos + cmd.insert as usize] {
            let context = map.map_or(0, |m| usize::from(m[utf8_context(p1, p2)]));
            literal.add(usize::from(b), context);
            p2 = p1;
            p1 = b;
        }
        pos += cmd.insert as usize + cmd.copy as usize;
        if cmd.copy != 0 {
            p2 = data[pos - 2];
            p1 = data[pos - 1];
        }
    }
    let (literal_split, literal_codes) = literal.finish();
    let (command_split, command_codes) = command.finish();
    let (distance_split, distance_codes, _) = split_distances(
        commands,
        params,
        &mut *work.distance_blocks,
        &mut *work.distance_histograms,
    );
    put_meta_block(
        w,
        MetaBlock {
            data,
            start,
            len,
            last,
            commands,
            literals: Category {
                split: literal_split,
                codes: literal_codes,
            },
            literal_map: map.map(|m| (m, contexts)),
            commands_split: Category {
                split: command_split,
                codes: command_codes,
            },
            distances: Category {
                split: distance_split,
                codes: distance_codes,
            },
            distance_params: params,
        },
        &mut work.scratch,
    );
    let bytes = ((before % 8) + (w.count() - before)) / 8;
    if len as u64 + 4 < bytes {
        w.reset(mark);
        put_uncompressed(w, &data[start..stop], last);
        return false;
    }
    true
}

/// The distance parameters that code the distances of `commands` in the fewest bits, with the block split of each:
/// Google's walk over the postfix bits, and for each over the direct codes while they save.
fn distance_params(
    commands: &[[u32; 4]],
    blocks: &mut [u32],
    histograms: &mut [[u32; DISTANCE_SYMBOLS]],
    scratch: &mut Scratch,
) -> Distances {
    // Fewer distances than the shortest block of the splitter form one block with each candidate, so a candidate
    // costs its one histogram: the switch codes and the context map are the same.
    const FEW: usize = 512;
    let mut few = [0_u32; FEW];
    let mut count = 0;
    for &packed in commands {
        let cmd = Command::unpack(packed);
        if cmd.copy != 0 && cmd.symbol >= 128 {
            if count < FEW {
                few[count] = cmd.code;
            }
            count += 1;
        }
    }
    if count == 0 {
        return Distances::default();
    }
    let few = (count < FEW).then(|| &few[..count]);
    let mut cost = |params: Distances| {
        let alphabet = params.alphabet();
        if let Some(codes) = few {
            let mut histogram = [0_u32; DISTANCE_SYMBOLS];
            let mut extra = 0;
            for &code in codes {
                let (symbol, bits, _) = params.symbol(code);
                histogram[usize::from(symbol)] += 1;
                extra += u64::from(bits);
            }
            let mut depth = [0_u8; ALPHABET_MAX];
            return raw_code(&histogram[..alphabet], alphabet, &mut depth, scratch) + extra;
        }
        let (split, used, extra) = split_distances(commands, params, blocks, histograms);
        distance_bits(&split, used, alphabet, extra, scratch)
    };
    let mut best = (u64::MAX, Distances::default());
    let mut direct = 0;
    for postfix in 0..=3 {
        while direct < 16 {
            let params = Distances {
                postfix,
                direct: direct << postfix,
            };
            let c = cost(params);
            if c > best.0 {
                break;
            }
            best = (c, params);
            direct += 1;
        }
        direct = direct.saturating_sub(1) / 2;
    }
    best.1
}

/// The block split of the distance symbols of `commands` with `params`, its histograms, and the extra bits.
fn split_distances<'b, 'h>(
    commands: &[[u32; 4]],
    params: Distances,
    blocks: &'b mut [u32],
    histograms: &'h mut [[u32; DISTANCE_SYMBOLS]],
) -> (Split<'b>, &'h mut [[u32; DISTANCE_SYMBOLS]], u64) {
    let split = Split {
        blocks,
        len: 0,
        types: 0,
    };
    let mut distance = Splitter::new(split, histograms, 1, params.alphabet(), 512, bits(100));
    let mut extra = 0;
    for &packed in commands {
        let cmd = Command::unpack(packed);
        if cmd.copy != 0 && cmd.symbol >= 128 {
            let (symbol, bits, _) = params.symbol(cmd.code);
            distance.add(usize::from(symbol), 0);
            extra += u64::from(bits);
        }
    }
    let (split, used) = distance.finish();
    (split, used, extra)
}
