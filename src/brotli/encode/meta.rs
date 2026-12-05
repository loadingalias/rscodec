//! The meta-block that the parse fills. Each command goes to the block splitters when the parse makes it, so
//! closing a meta-block only chooses among the splits, builds the codes, and writes the header.

use super::super::tables::{COPY, INSERT};
use super::bits::Bits;
use super::code::{ALPHABET_MAX, Code, Lengths, Scratch, raw_code};
use super::literal::{CONTEXTS as CONTEXTS_LITERAL, Counts, Map, Mode, cluster};
use super::parse::{Command, Distances};
use super::split::{Area, Split, Splitter, UTF8_COMPLEX, UTF8_SIMPLE, bits, entropy, shannon, utf8_context};
use super::store::{Codes, DISTANCE_SYMBOLS, Header, Switches, distance_bits, put_header};

/// The longest input of a meta-block.
pub(super) const META_MAX: usize = 1 << 20;
/// The commands of a meta-block. A meta-block with more ends early.
pub(super) const COMMANDS_MAX: usize = 1 << 17;
const LITERAL_BLOCKS: usize = META_MAX / 512 + 1;
const COMMAND_BLOCKS: usize = COMMANDS_MAX / 1024 + 1;
const DISTANCE_BLOCKS: usize = COMMANDS_MAX / 512 + 1;
const COMMAND_HISTOGRAMS: usize = if COMMAND_BLOCKS < 257 { COMMAND_BLOCKS } else { 257 };
const DISTANCE_HISTOGRAMS: usize = if DISTANCE_BLOCKS < 257 { DISTANCE_BLOCKS } else { 257 };

/// Fewer distances than the shortest block of a distance splitter form one block with any parameters, so
/// closing such a meta-block can try each parameter of Google's walk on them.
const FEW: usize = 512;

/// The shortest meta-block that builds each prefix code two times, from its counts and from the smoothed counts, and
/// keeps the one of fewer bits. A shorter one takes the smoothed counts, as Google's encoder does: the second code
/// costs 8% of the instructions of a stream of 512 B and saves 0.06% of its bytes.
const BEST_FROM: usize = 1 << 16;

/// The fewest distances of a meta-block that Google's walk chooses parameters for. With fewer, the walk costs a
/// sixth of the instructions of a stream of 512 B, and saves 0.3% of its bytes.
const WALK_FROM: usize = 64;

/// The literal context maps of a meta-block: one context, the 2 contexts of a UTF-8 lead byte, and the 13 contexts
/// of long text. At qualities 5 and 6, each map runs its own splitter, and closing takes the one of Google's rule.
const MAPS: [Option<&[u8; 64]>; 3] = [None, Some(&UTF8_SIMPLE), Some(&UTF8_COMPLEX)];
const CONTEXTS: [usize; 3] = [1, 2, 13];

/// The contexts of the static map `map` of Google's rule, when it has more than one.
fn utf8_map(map: usize) -> Option<Map> {
    MAPS[map].map(|codes| Map {
        mode: Mode::Utf8,
        codes: *codes,
        count: CONTEXTS[map],
    })
}

/// Google's rule takes the map of 13 contexts only for a meta-block of the longest length, so its splitter starts
/// when the meta-block passes this offset, and first takes the literals before it.
const COMPLEX_FROM: usize = 1 << 16;

const fn literal_histograms(contexts: usize) -> usize {
    (256 / contexts + 1) * contexts
}

/// The distance parameters that the splitters of a meta-block of many distances try. Without four more sets, of 2 and
/// 4 direct codes and of 2 and 3 postfix bits, each C305 encode cell stays no larger than Google's. Those sets took a
/// fifth of the instructions at 64 KiB.
pub(super) const CANDIDATES: [Distances; 2] =
    [Distances { postfix: 0, direct: 0 }, Distances { postfix: 1, direct: 0 }];

/// The words of a meta-block with `maps` literal context maps: the commands, then the areas of the splitters.
pub(super) const fn words(maps: usize) -> usize {
    let mut words = 4 * COMMANDS_MAX + COMMAND_BLOCKS + COMMAND_HISTOGRAMS * ALPHABET_MAX + 1 + DISTANCE_SYMBOLS + FEW;
    let mut c = 0;
    while c < maps {
        words += LITERAL_BLOCKS + literal_histograms(CONTEXTS[c]) * 256;
        c += 1;
    }
    let mut k = 0;
    while k < CANDIDATES.len() {
        words += DISTANCE_BLOCKS + DISTANCE_HISTOGRAMS * CANDIDATES[k].alphabet();
        k += 1;
    }
    words + 1 + CONTEXTS_LITERAL * 256
}

/// The area of the literals of a meta-block of literals: the counts of each context, and then the codes.
const SIGNAL: usize = 3;

/// The parts of the word buffer that a meta-block uses.
pub(super) struct Areas<'a> {
    pub(super) commands: &'a mut [[u32; 4]],
    command: Area<'a>,
    /// The areas of the literal splitter of each map, and the area of a meta-block of literals.
    literal: [Area<'a>; 4],
    distance: [Area<'a>; CANDIDATES.len()],
    /// The one distance block of a meta-block of few distances.
    single: Area<'a>,
    few: &'a mut [u32],
}

/// Takes the first `n` words of `rest`.
fn take<'a>(rest: &mut &'a mut [u32], n: usize) -> &'a mut [u32] {
    let (head, tail) = core::mem::take(rest).split_at_mut(n);
    *rest = tail;
    head
}

fn area<'a>(rest: &mut &'a mut [u32], blocks: usize, histograms: usize, stride: usize) -> Area<'a> {
    Area {
        blocks: take(rest, blocks),
        histograms: take(rest, histograms * stride),
        stride,
    }
}

/// Splits the words of a meta-block with `maps` literal context maps, as `words` counts them.
pub(super) fn areas(words: &mut [u32], maps: usize) -> Areas<'_> {
    let mut rest = words;
    let commands = take(&mut rest, 4 * COMMANDS_MAX).as_chunks_mut().0;
    let command = area(&mut rest, COMMAND_BLOCKS, COMMAND_HISTOGRAMS, ALPHABET_MAX);
    let literal = core::array::from_fn(|c| match c {
        SIGNAL => area(&mut rest, 1, CONTEXTS_LITERAL, 256),
        _ if c < maps => area(&mut rest, LITERAL_BLOCKS, literal_histograms(CONTEXTS[c]), 256),
        _ => area(&mut rest, 0, 0, 256),
    });
    let distance = core::array::from_fn(|k| {
        area(
            &mut rest,
            DISTANCE_BLOCKS,
            DISTANCE_HISTOGRAMS,
            CANDIDATES[k].alphabet(),
        )
    });
    let single = area(&mut rest, 1, 1, DISTANCE_SYMBOLS);
    let few = take(&mut rest, FEW);
    Areas {
        commands,
        command,
        literal,
        distance,
        single,
        few,
    }
}

/// Where the distances of a closed meta-block come from: a candidate splitter, or the one block of few distances.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Candidate(usize),
    Single,
}

/// A closed meta-block, as its emission reads it.
#[derive(Clone, Copy)]
pub(super) struct Closed {
    pub(super) start: usize,
    pub(super) len: usize,
    pub(super) last: bool,
    /// The meta-block is compressed, or stored as it is.
    pub(super) compressed: bool,
    pub(super) commands: usize,
    /// The area of the literal codes, and the contexts that choose a code for each literal.
    pub(super) map: usize,
    pub(super) contexts: Option<Map>,
    pub(super) params: Distances,
    pub(super) source: Source,
    pub(super) switches: [Switches; 3],
    pub(super) literal: Shape,
    pub(super) command: Shape,
    pub(super) distance: Shape,
}

/// The blocks and the types of a split.
#[derive(Clone, Copy, Default)]
pub(super) struct Shape {
    pub(super) len: usize,
    pub(super) types: usize,
}

/// The splits and the codes of a closed meta-block in its areas, as its emission reads them.
pub(super) struct View<'a> {
    pub(super) commands: &'a [[u32; 4]],
    pub(super) literal: Split<'a>,
    pub(super) literal_codes: &'a [u32],
    pub(super) command: Split<'a>,
    pub(super) command_codes: &'a [u32],
    pub(super) distance: Split<'a>,
    pub(super) distance_codes: &'a [u32],
    pub(super) distance_stride: usize,
    pub(super) map: Option<Map>,
}

impl Closed {
    pub(super) const EMPTY: Self = Self {
        start: 0,
        len: 0,
        last: false,
        compressed: false,
        commands: 0,
        map: 0,
        contexts: None,
        params: Distances { postfix: 0, direct: 0 },
        source: Source::Single,
        switches: [Switches::EMPTY; 3],
        literal: Shape { len: 0, types: 0 },
        command: Shape { len: 0, types: 0 },
        distance: Shape { len: 0, types: 0 },
    };

    pub(super) fn view<'a>(&self, areas: &'a Areas<'_>) -> View<'a> {
        let split = |area: &'a Area<'_>, shape: Shape| Split {
            blocks: area.blocks,
            len: shape.len,
            types: shape.types,
        };
        let literal = &areas.literal[self.map];
        let distance = match self.source {
            Source::Candidate(k) => &areas.distance[k],
            Source::Single => &areas.single,
        };
        View {
            commands: &areas.commands[..self.commands],
            literal: split(literal, self.literal),
            literal_codes: literal.histograms,
            command: split(&areas.command, self.command),
            command_codes: areas.command.histograms,
            distance: split(distance, self.distance),
            distance_codes: distance.histograms,
            distance_stride: distance.stride,
            map: self.contexts,
        }
    }
}

/// The meta-block that the parse fills, between calls.
#[derive(Clone, Copy)]
pub(super) struct Builder {
    /// The stream position of the first byte.
    pub(super) start: usize,
    /// The commands that went to the splitters.
    pub(super) commands: usize,
    literals: usize,
    /// The extra bits of the insert and copy lengths.
    extra: u64,
    maps: usize,
    /// The maps whose splitters run.
    active: usize,
    /// The two bytes before the meta-block.
    before: (u8, u8),
    command: Splitter,
    literal: [Splitter; 3],
    distance: [Splitter; CANDIDATES.len()],
    distance_extra: [u64; CANDIDATES.len()],
    distances: usize,
    /// The stream position after the commands that went to the splitters, and the two bytes before it.
    at: usize,
    p1: u8,
    p2: u8,
    /// Google's samples for its literal context rule: 64 bytes of each 4 KiB, from the offset `strides`.
    bigrams: [u32; 9],
    combined: [u32; 32],
    each: [[u32; 32]; 13],
    strides: usize,
    /// Google's sample for storing a meta-block as it is: one byte in 13, from the offset `samples`.
    sample: [u32; 256],
    samples: usize,
    /// The stream position from which the parse tests the next window for a signal, or none for literals.
    pub(super) next_check: usize,
    literal_mode: Option<Mode>,
    /// The contexts whose literals have counts.
    touched: u64,
}

impl Builder {
    pub(super) const EMPTY: Self = Self {
        start: 0,
        commands: 0,
        literals: 0,
        extra: 0,
        maps: 1,
        active: 1,
        before: (0, 0),
        command: Splitter::EMPTY,
        literal: [Splitter::EMPTY; 3],
        distance: [Splitter::EMPTY; CANDIDATES.len()],
        distance_extra: [0; CANDIDATES.len()],
        distances: 0,
        at: 0,
        p1: 0,
        p2: 0,
        bigrams: [0; 9],
        combined: [0; 32],
        each: [[0; 32]; 13],
        strides: 0,
        sample: [0; 256],
        samples: 0,
        next_check: 0,
        literal_mode: None,
        touched: 0,
    };

    /// A meta-block from the stream position `start`, after the bytes `p1` and `p2`.
    pub(super) fn new(areas: &mut Areas<'_>, maps: usize, start: usize, p1: u8, p2: u8) -> Self {
        let active = maps.min(2);
        let mut b = Self {
            start,
            next_check: start,
            maps,
            active,
            before: (p1, p2),
            at: start,
            p1,
            p2,
            ..Self::EMPTY
        };
        b.command = Splitter::new(&mut areas.command, 1, ALPHABET_MAX, 1024, bits(500));
        for c in 0..active {
            b.literal[c] = Splitter::new(&mut areas.literal[c], CONTEXTS[c], 256, 512, bits(400));
        }
        for (k, params) in CANDIDATES.iter().enumerate() {
            b.distance[k] = Splitter::new(&mut areas.distance[k], 1, params.alphabet(), 512, bits(100));
        }
        b
    }

    /// A meta-block of literals from the stream position `start`, after the bytes `p1` and `p2`, coded by the
    /// contexts of `mode`.
    pub(super) fn literal(start: usize, p1: u8, p2: u8, mode: Mode) -> Self {
        Self {
            start,
            at: start,
            p1,
            p2,
            next_check: usize::MAX,
            literal_mode: Some(mode),
            ..Self::EMPTY
        }
    }

    /// Whether the meta-block holds literals only.
    pub(super) const fn is_literal(&self) -> bool {
        self.literal_mode.is_some()
    }

    /// Gives the commands from `self.commands` to `to` to the splitters. `data` holds the stream from `base`, and
    /// the parse has passed the stream position `parsed`.
    pub(super) fn feed(&mut self, areas: &mut Areas<'_>, data: &[u8], base: usize, to: usize, parsed: usize) {
        if let Some(mode) = self.literal_mode {
            // The command of the literals comes at the close, and its literals are counted as they come.
            let mut counts = Counts {
                words: areas.literal[SIGNAL].histograms,
                touched: self.touched,
            };
            (self.p1, self.p2) = counts.add(mode, &data[self.at - base..parsed - base], self.p1, self.p2);
            self.touched = counts.touched;
            self.literals += parsed - self.at;
            self.at = parsed;
            self.commands = to;
            return;
        }
        for i in self.commands..to {
            let cmd = Command::unpack(areas.commands[i]);
            self.command.add(&mut areas.command, usize::from(cmd.symbol), 0);
            let (insert_code, copy_code) = cmd.codes();
            self.extra += u64::from(INSERT[insert_code].1 + COPY[copy_code].1);
            let insert = cmd.insert as usize;
            let (mut p1, mut p2) = (self.p1, self.p2);
            for &b in &data[self.at - base..self.at - base + insert] {
                let context = utf8_context(p1, p2);
                for c in 0..self.active {
                    let map = MAPS[c].map_or(0, |m| usize::from(m[context]));
                    self.literal[c].add(&mut areas.literal[c], usize::from(b), map);
                }
                p2 = p1;
                p1 = b;
            }
            self.literals += insert;
            self.at += insert + cmd.copy as usize;
            if cmd.copy != 0 {
                p2 = data[self.at - 2 - base];
                p1 = data[self.at - 1 - base];
                if cmd.symbol >= 128 {
                    if self.distances < FEW {
                        areas.few[self.distances] = cmd.code;
                    }
                    self.distances += 1;
                    for (k, params) in CANDIDATES.iter().enumerate() {
                        let (symbol, bits, _) = params.symbol(cmd.code);
                        self.distance[k].add(&mut areas.distance[k], usize::from(symbol), 0);
                        self.distance_extra[k] += u64::from(bits);
                    }
                }
            }
            (self.p1, self.p2) = (p1, p2);
            if self.active < self.maps && self.at - self.start > COMPLEX_FROM {
                self.start_complex(areas, data, base, i + 1);
            }
        }
        self.commands = to;
        self.sample_to(data, base, parsed);
    }

    /// Starts the splitter of the map of 13 contexts, and gives it the literals of the first `commands` commands.
    fn start_complex(&mut self, areas: &mut Areas<'_>, data: &[u8], base: usize, commands: usize) {
        let c = 2;
        let mut splitter = Splitter::new(&mut areas.literal[c], CONTEXTS[c], 256, 512, bits(400));
        let (mut p1, mut p2) = self.before;
        let mut at = self.start;
        for &packed in &areas.commands[..commands] {
            let cmd = Command::unpack(packed);
            for &b in &data[at - base..at - base + cmd.insert as usize] {
                splitter.add(
                    &mut areas.literal[c],
                    usize::from(b),
                    usize::from(UTF8_COMPLEX[utf8_context(p1, p2)]),
                );
                p2 = p1;
                p1 = b;
            }
            at += cmd.insert as usize + cmd.copy as usize;
            if cmd.copy != 0 {
                p2 = data[at - 2 - base];
                p1 = data[at - 1 - base];
            }
        }
        self.literal[c] = splitter;
        self.active = self.maps;
    }

    /// Takes the samples of the bytes of the meta-block before the stream position `parsed`.
    fn sample_to(&mut self, data: &[u8], base: usize, parsed: usize) {
        let len = parsed - self.start;
        let at = |offset: usize| data[self.start + offset - base];
        if self.maps > 1 {
            // The class of the top two bits of a byte: 0 for ASCII, 1 for a continuation byte, 2 for a lead byte.
            const CLASS: [usize; 4] = [0, 0, 1, 2];
            while self.strides + 64 <= len {
                let s = self.strides;
                let mut prev = CLASS[usize::from(at(s) >> 6)] * 3;
                for offset in s + 1..s + 64 {
                    let class = CLASS[usize::from(at(offset) >> 6)];
                    self.bigrams[prev + class] += 1;
                    prev = class * 3;
                }
                let (mut p2, mut p1) = (at(s), at(s + 1));
                for offset in s + 2..s + 64 {
                    let b = at(offset);
                    let context = usize::from(UTF8_COMPLEX[utf8_context(p1, p2)]);
                    self.combined[usize::from(b >> 3)] += 1;
                    self.each[context][usize::from(b >> 3)] += 1;
                    p2 = p1;
                    p1 = b;
                }
                self.strides += 4096;
            }
        }
        while self.samples < len {
            self.sample[usize::from(at(self.samples))] += 1;
            self.samples += 13;
        }
    }

    /// Google's rule for the literal context map of a meta-block of `len` bytes: 13 contexts for 1 MiB of text that
    /// they code in at most 3 bits a literal and save at least 0.2 bits, else 2 contexts where they save at least 0.2
    /// bits, else one.
    fn map(&self, len: usize) -> usize {
        if self.maps == 1 || len < 64 {
            return 0;
        }
        // The cost per symbol in units of 2^-16, and 0.2 bits.
        let per = |(cost, total): (i64, u64)| {
            #[expect(clippy::cast_possible_wrap, reason = "a count of at most 2^24 symbols")]
            let total = total as i64;
            if total == 0 { 0 } else { cost / total }
        };
        const SAVING: i64 = 13_107;
        if len >= META_MAX {
            let (cost1, total) = shannon(&self.combined);
            let cost2: i64 = self.each.iter().map(|h| shannon(h).0).sum();
            let (e1, e2) = (per((cost1, total)), per((cost2, total)));
            if e2 <= bits(3) && e1 - e2 >= SAVING {
                return 2;
            }
        }
        let mut one = [0_u32; 3];
        let mut two = [0_u32; 6];
        for (i, &b) in self.bigrams.iter().enumerate() {
            one[i % 3] += b;
            two[i % 6] += b;
        }
        let (cost1, total) = shannon(&one);
        let cost2 = shannon(&two[..3]).0 + shannon(&two[3..]).0;
        // Three contexts decode slower, so quality 6 and below leave them out.
        usize::from(per((cost1, total)) - per((cost2, total)) >= SAVING)
    }

    /// Whether to compress a meta-block of `len` bytes: not one of 2 bytes or less, nor one of nearly only literals
    /// whose sampled cost is near 8 bits each.
    fn should_compress(&self, len: usize, commands: usize) -> bool {
        if len <= 2 {
            return false;
        }
        if commands < (len >> 8) + 2 && self.literals * 100 > len * 99 {
            // 7.92 bits a byte over a sample of one byte in 13.
            #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
            let limit = (bits(len as i64) * 792) / 1300;
            if entropy(&self.sample) > limit {
                return false;
            }
        }
        true
    }

    /// Closes the meta-block at the stream position `end`, after its last command, which the caller gave to `feed`.
    /// Writes the header of a compressed meta-block to `w`, which starts with `carried` bits of the meta-block
    /// before. Gives the closed meta-block, which is stored as it is when its compressed form takes more than 4 bytes
    /// over its length.
    #[expect(clippy::too_many_arguments, reason = "the parts of one meta-block")]
    pub(super) fn close(
        &mut self,
        areas: &mut Areas<'_>,
        data: &[u8],
        base: usize,
        end: usize,
        last: bool,
        w: &mut Bits<'_>,
        carried: u32,
        scratch: &mut Scratch,
    ) -> Closed {
        if self.literal_mode.is_some() {
            return self.close_literal(areas, end, last, w, carried, scratch);
        }
        let len = end - self.start;
        self.sample_to(data, base, end);
        let mut closed = Closed {
            start: self.start,
            len,
            last,
            compressed: false,
            commands: self.commands,
            map: 0,
            contexts: None,
            params: Distances::default(),
            source: Source::Single,
            switches: [Switches::EMPTY; 3],
            literal: Shape::default(),
            command: Shape::default(),
            distance: Shape::default(),
        };
        if !self.should_compress(len, self.commands) {
            return closed;
        }
        let command_count = self.command.finish(&mut areas.command);
        let map = self.map(len);
        assert!(map < self.active, "the splitter of the chosen map runs");
        let literal_count = self.literal[map].finish(&mut areas.literal[map]);
        let (params, source, extra) = self.distances(areas, scratch);
        let shape = |s: &Splitter| Shape {
            len: s.len,
            types: s.types,
        };
        let (distance_shape, distance_count) = match source {
            Source::Candidate(k) => (shape(&self.distance[k]), self.distance[k].types),
            Source::Single => (Shape { len: 1, types: 1 }, 1),
        };
        closed.map = map;
        closed.contexts = utf8_map(map);
        closed.params = params;
        closed.source = source;
        closed.literal = shape(&self.literal[map]);
        closed.command = shape(&self.command);
        closed.distance = distance_shape;
        let Areas {
            literal,
            command,
            distance,
            single,
            ..
        } = areas;
        let distance = match source {
            Source::Candidate(k) => &mut distance[k],
            Source::Single => single,
        };
        let literal = &mut literal[map];
        let before = w.count();
        let (switches, data_bits) = put_header(
            w,
            Header {
                len,
                last,
                literals: codes(literal, closed.literal, literal_count),
                literal_map: closed.contexts,
                lengths: if len < BEST_FROM {
                    Lengths::Smoothed
                } else {
                    Lengths::Best
                },
                commands: codes(command, closed.command, command_count),
                distances: codes(distance, closed.distance, distance_count),
                distance_params: params,
            },
            scratch,
        );
        closed.switches = switches;
        let mut total = u64::from(carried) + (w.count() - before) + data_bits + self.extra + extra;
        if last {
            // The last meta-block ends on a byte boundary.
            total = total.next_multiple_of(8);
        }
        closed.compressed = (len as u64) + 4 >= total / 8;
        closed
    }

    /// Closes a meta-block of literals: the counts of its contexts merge into codes, and its one command and no
    /// distance each take a code of one symbol.
    fn close_literal(
        &mut self,
        areas: &mut Areas<'_>,
        end: usize,
        last: bool,
        w: &mut Bits<'_>,
        carried: u32,
        scratch: &mut Scratch,
    ) -> Closed {
        let len = end - self.start;
        let mode = self.literal_mode.expect("a meta-block of literals has a mode");
        let one = Shape { len: 1, types: 1 };
        let mut closed = Closed {
            start: self.start,
            len,
            last,
            compressed: false,
            commands: self.commands,
            map: SIGNAL,
            contexts: None,
            params: Distances::default(),
            source: Source::Single,
            switches: [Switches::EMPTY; 3],
            literal: one,
            command: one,
            distance: one,
        };
        assert!(self.commands == 1, "a meta-block of literals has one command");
        let mut counts = Counts {
            words: areas.literal[SIGNAL].histograms,
            touched: self.touched,
        };
        let map = cluster(&mut counts, mode);
        closed.contexts = Some(map);
        let command = Command::unpack(areas.commands[0]);
        let Areas {
            literal,
            command: commands,
            single,
            ..
        } = areas;
        let literal = &mut literal[SIGNAL];
        literal.set(0, 0, len);
        commands.histograms[..ALPHABET_MAX].fill(0);
        commands.histograms[usize::from(command.symbol)] = 1;
        commands.set(0, 0, 1);
        single.histograms[..DISTANCE_SYMBOLS].fill(0);
        single.set(0, 0, 1);
        let (insert_code, copy_code) = command.codes();
        let extra = u64::from(INSERT[insert_code].1 + COPY[copy_code].1);
        let before = w.count();
        let (switches, data_bits) = put_header(
            w,
            Header {
                len,
                last,
                literals: codes(literal, one, map.count),
                literal_map: Some(map),
                // A choice between the counts and the smoothed counts would double the time of each code.
                lengths: Lengths::Smoothed,
                commands: codes(commands, one, 1),
                distances: codes(single, one, 1),
                distance_params: Distances::default(),
            },
            scratch,
        );
        closed.switches = switches;
        let mut total = u64::from(carried) + (w.count() - before) + data_bits + extra;
        if last {
            total = total.next_multiple_of(8);
        }
        closed.compressed = (len as u64) + 4 >= total / 8;
        closed
    }

    /// The distance parameters of the meta-block, where its distances come from, and their extra bits. Few
    /// distances take Google's walk over each parameter with one block. Many take the candidate whose split codes
    /// them in the fewest bits.
    fn distances(&mut self, areas: &mut Areas<'_>, scratch: &mut Scratch) -> (Distances, Source, u64) {
        if self.distances < FEW {
            let codes = &areas.few[..self.distances];
            let histogram = |params: Distances, h: &mut [u32]| {
                h.fill(0);
                let mut extra = 0;
                for &code in codes {
                    let (symbol, bits, _) = params.symbol(code);
                    h[usize::from(symbol)] += 1;
                    extra += u64::from(bits);
                }
                extra
            };
            let params = if codes.len() < WALK_FROM {
                Distances::default()
            } else {
                let (mut h, mut code) = ([0_u32; DISTANCE_SYMBOLS], Code::NEW);
                walk(|params| {
                    let extra = histogram(params, &mut h);
                    let alphabet = params.alphabet();
                    raw_code(&h[..alphabet], alphabet, &mut code, scratch) + extra
                })
            };
            let single = &mut areas.single;
            #[expect(clippy::cast_possible_truncation, reason = "a block of fewer than 512 distances")]
            let len = self.distances.max(FEW) as u32;
            single.blocks[0] = len;
            let extra = histogram(params, single.histograms);
            return (params, Source::Single, extra);
        }
        let mut best = (u64::MAX, 0);
        for (k, params) in CANDIDATES.iter().enumerate() {
            let area = &mut areas.distance[k];
            let count = self.distance[k].finish(area);
            let split = self.distance[k].split(area);
            let bits = distance_bits(
                &split,
                area.histograms,
                area.stride,
                count,
                params.alphabet(),
                self.distance_extra[k],
                scratch,
            );
            if bits < best.0 {
                best = (bits, k);
            }
        }
        let k = best.1;
        (CANDIDATES[k], Source::Candidate(k), self.distance_extra[k])
    }
}

/// The codes of one category, from its area.
fn codes<'a>(area: &'a mut Area<'_>, shape: Shape, count: usize) -> Codes<'a> {
    Codes {
        split: Split {
            blocks: area.blocks,
            len: shape.len,
            types: shape.types,
        },
        stride: area.stride,
        histograms: area.histograms,
        count,
    }
}

/// Google's walk over the distance parameters: for each count of postfix bits, the direct codes while they cost no
/// more.
fn walk(mut cost: impl FnMut(Distances) -> u64) -> Distances {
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
