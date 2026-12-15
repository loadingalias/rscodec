//! The meta-block that the parse fills. Each command goes to the block splitters when the parse makes it, so
//! closing a meta-block only chooses among the splits, builds the codes, and writes the header.

use super::super::tables::COMMANDS;
use super::bits::Bits;
use super::code::{ALPHABET_MAX, Lengths, Scratch};
use super::history::InputBytes;
use super::literal::{CONTEXTS as CONTEXTS_LITERAL, Counts, Map, Mode, cluster};
use super::parse::{Command, Distances, PackedCommand};
use super::split::{
    Area, Split, Splitter, UTF8_COMPLEX, UTF8_SIMPLE, bits, entropy, histogram_bits, log2, utf8_context,
};
use super::store::{Codes, DISTANCE_SYMBOLS, Header, Switches, distance_bits, put_header};

/// The longest input of a meta-block.
pub(super) const META_MAX: usize = 1 << 20;
/// The commands of a meta-block. A meta-block with more ends early.
pub(super) const COMMANDS_MAX: usize = 1 << 17;
const COMMAND_WORDS: usize = COMMANDS_MAX * (size_of::<PackedCommand>() / size_of::<u32>());
const LITERAL_BLOCKS: usize = META_MAX / 512 + 1;
const COMMAND_BLOCKS: usize = COMMANDS_MAX / 1024 + 1;
const DISTANCE_BLOCKS: usize = COMMANDS_MAX / DISTANCE_BLOCK_MIN + 1;
const COMMAND_HISTOGRAMS: usize = if COMMAND_BLOCKS < 257 { COMMAND_BLOCKS } else { 257 };
const DISTANCE_HISTOGRAMS: usize = if DISTANCE_BLOCKS < 257 { DISTANCE_BLOCKS } else { 257 };

/// Fewer distances than the shortest block of a distance splitter form one block with any parameters, so
/// closing such a meta-block can try each parameter of Google's walk on them.
const DISTANCE_BLOCK_MIN: usize = 512;

/// The shortest meta-block that builds each prefix code two times, from its counts and from the smoothed counts, and
/// keeps the one of fewer bits. A shorter one takes the smoothed counts, as Google's encoder does: the second code
/// costs 8% of the instructions of a stream of 512 B and saves 0.06% of its bytes.
const BEST_FROM: usize = 1 << 16;

/// The fewest distances of a meta-block that Google's walk chooses parameters for. With fewer, the walk costs a
/// sixth of the instructions of a stream of 512 B, and saves 0.3% of its bytes.
const WALK_FROM: usize = 64;

/// The literal context maps of a meta-block: one context, the 2 contexts of a UTF-8 lead byte, and the 13 contexts
/// of long text. At qualities 5 and 6, each map runs its own splitter at the start of a meta-block, and the
/// meta-block keeps the map whose splitter codes the literals in the fewest estimated bits. Google's encoder chooses
/// from samples of the bytes: on text of 64 KiB that gave 1% to 2% more bytes.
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

/// The prefix that determines whether to start the splitter with 13 contexts.
pub(super) const MODEL_SAMPLE: usize = 1 << 12;

/// The estimated bits of the context map of each literal map, for each block type.
const MAP_BITS: [i64; 3] = [0, 24, 80];

const fn literal_histograms(contexts: usize) -> usize {
    (256 / contexts + 1) * contexts
}

/// The distance parameters that the splitters of a meta-block of many distances try. Without four more sets, of 2 and
/// 4 direct codes and of 2 and 3 postfix bits, each C305 encode cell stays no larger than Google's. Those sets took a
/// fifth of the instructions at 64 KiB.
pub(super) const CANDIDATES: [Distances; 2] =
    [Distances { postfix: 0, direct: 0 }, Distances { postfix: 1, direct: 0 }];

/// The words of a meta-block: the commands, then the areas of the splitters.
pub(super) const fn words() -> usize {
    let mut words =
        COMMAND_WORDS + COMMAND_BLOCKS + COMMAND_HISTOGRAMS * ALPHABET_MAX + 1 + DISTANCE_SYMBOLS + DISTANCE_BLOCK_MIN;
    let mut c = 0;
    while c < CONTEXTS.len() {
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
    pub(super) commands: &'a mut [PackedCommand],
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

/// Splits the words of a meta-block, as `words` counts them.
pub(super) fn areas(words: &mut [u32]) -> Areas<'_> {
    let mut rest = words;
    let commands = take(&mut rest, COMMAND_WORDS).as_chunks_mut().0;
    let command = area(&mut rest, COMMAND_BLOCKS, COMMAND_HISTOGRAMS, ALPHABET_MAX);
    let literal = core::array::from_fn(|c| match c {
        SIGNAL => area(&mut rest, 1, CONTEXTS_LITERAL, 256),
        _ => area(&mut rest, LITERAL_BLOCKS, literal_histograms(CONTEXTS[c]), 256),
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
    let few = take(&mut rest, DISTANCE_BLOCK_MIN);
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
    pub(super) commands: &'a [PackedCommand],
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelState {
    Comparing,
    Selected,
    Plain,
    Deferred,
    Replaying(LiteralCursor),
}

/// A position in the retained commands. The byte offset is relative to the start of the block.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LiteralCursor {
    command: usize,
    inserted: usize,
    offset: usize,
    before: (u8, u8),
}

impl LiteralCursor {
    fn new(before: (u8, u8)) -> Self {
        Self {
            command: 0,
            inserted: 0,
            offset: 0,
            before,
        }
    }

    /// Visits one literal or crosses one completed command per unit of budget.
    /// Returns true when the cursor reaches the end of the open insert.
    fn visit(
        &mut self,
        data: impl InputBytes,
        start: usize,
        commands: &[PackedCommand],
        pending: usize,
        mut budget: usize,
        mut visit: impl FnMut(&[u8], usize, (u8, u8)) -> (u8, u8),
    ) -> bool {
        while budget != 0 {
            let cmd = commands.get(self.command).copied().map(Command::unpack);
            let insert = cmd.map_or(pending, |cmd| cmd.insert as usize);
            let n = (insert - self.inserted).min(budget);
            if n != 0 {
                for bytes in data.parts(start + self.offset, n) {
                    self.before = visit(bytes, self.offset, self.before);
                    self.offset += bytes.len();
                }
                self.inserted += n;
                budget -= n;
            }
            let Some(cmd) = cmd else { break };
            if budget == 0 {
                break;
            }
            if cmd.copy != 0 {
                self.offset += cmd.copy as usize;
                let end = start + self.offset;
                self.before = (data.byte(end - 1), data.byte(end - 2));
            }
            self.command += 1;
            self.inserted = 0;
            budget -= 1;
        }
        self.command == commands.len() && self.inserted == pending
    }
}

/// One plain histogram and the 13 histograms for the UTF-8 contexts.
const SAMPLE_ROWS: usize = 1 + CONTEXTS[2];

/// The first half of the sample predicts the cost of literals in the second half.
struct ContextSample<'a> {
    counts: &'a mut [[u32; 256]],
    trained: [u32; SAMPLE_ROWS],
    tested: [u32; SAMPLE_ROWS],
    /// The sums of log2(count + 1) for the plain and contextual predictions.
    weights: [u64; 2],
}

impl<'a> ContextSample<'a> {
    fn new(area: &'a mut Area<'_>) -> Self {
        let counts = &mut area.histograms.as_chunks_mut::<256>().0[..SAMPLE_ROWS];
        counts.fill([0; 256]);
        Self {
            counts,
            trained: [0; SAMPLE_ROWS],
            tested: [0; SAMPLE_ROWS],
            weights: [0; 2],
        }
    }

    fn observe(&mut self, bytes: &[u8], offset: usize, (mut p1, mut p2): (u8, u8)) -> (u8, u8) {
        let (train, test) = bytes.split_at((MODEL_SAMPLE / 2).saturating_sub(offset).min(bytes.len()));
        for &b in train {
            let row = 1 + usize::from(UTF8_COMPLEX[utf8_context(p1, p2)]);
            self.counts[0][usize::from(b)] += 1;
            self.counts[row][usize::from(b)] += 1;
            self.trained[0] += 1;
            self.trained[row] += 1;
            (p1, p2) = (b, p1);
        }
        for &b in test {
            let row = 1 + usize::from(UTF8_COMPLEX[utf8_context(p1, p2)]);
            self.weights[0] += log2(self.counts[0][usize::from(b)] + 1);
            self.weights[1] += log2(self.counts[row][usize::from(b)] + 1);
            self.tested[0] += 1;
            self.tested[row] += 1;
            (p1, p2) = (b, p1);
        }
        (p1, p2)
    }

    /// Each symbol starts with a count of one. Its estimated cost is log2((total + 256) / (count + 1)).
    fn costs(&self) -> (u64, u64, u64) {
        let total = |row: usize| u64::from(self.tested[row]) * log2(self.trained[row] + 256);
        let plain = total(0) - self.weights[0];
        let contextual = (1..SAMPLE_ROWS).map(total).sum::<u64>() - self.weights[1];
        (plain, contextual, u64::from(self.tested[0]) * bits(8).cast_unsigned())
    }
}

/// A later window can start a new block when its predicted savings pay for the context map.
pub(super) fn prefers_contexts(areas: &mut Areas<'_>, data: impl InputBytes, at: usize, mut before: (u8, u8)) -> bool {
    let mut sample = ContextSample::new(&mut areas.literal[SIGNAL]);
    let mut offset = 0;
    for bytes in data.parts(at, MODEL_SAMPLE) {
        before = sample.observe(bytes, offset, before);
        offset += bytes.len();
    }
    let (plain, contextual, fixed) = sample.costs();
    contextual + bits(MAP_BITS[2]).cast_unsigned() < plain.min(fixed)
}

/// The meta-block that the parse fills, between calls.
#[derive(Clone, Copy)]
pub(super) struct Builder {
    /// The stream position of the first byte.
    pub(super) start: usize,
    /// The commands that went to the splitters.
    pub(super) commands: usize,
    literals: usize,
    /// Literals already counted in the open insert.
    pending: usize,
    /// The extra bits of the insert and copy lengths.
    extra: u64,
    maps: usize,
    /// The maps whose splitters run, a bit for each.
    running: u8,
    pub(super) model_state: ModelState,
    /// The two bytes before the meta-block.
    before: (u8, u8),
    command: Splitter,
    literal: [Splitter; 3],
    distance: [Splitter; CANDIDATES.len()],
    distance_extra: [u64; CANDIDATES.len()],
    /// The distance candidates whose splitters run, a bit for each.
    distance_running: u8,
    /// The offset of the last window where both distance candidates ran, and their estimated bits there.
    distance_raced: Option<(usize, [i64; 2])>,
    distances: usize,
    /// The stream position after the last counted literal or copy, and the two bytes before it.
    at: usize,
    p1: u8,
    p2: u8,
    /// The bytes that Google's sample for storing a meta-block as it is covers: one in 13 of the bytes that the parse
    /// passed. Only a meta-block of nearly only literals reads the sample, so the close takes it.
    sampled: usize,
    /// The stream position from which the parse tests the next window for a signal, or none for literals.
    pub(super) next_check: usize,
    /// The first sample passed the test for slowly changing bytes.
    pub(super) slow: bool,
    literal_mode: Option<Mode>,
    /// The contexts whose literals have counts.
    touched: u64,
    /// The offset of the last window where two literal maps ran, and their estimated bits there: the other map,
    /// then the map of 13 contexts.
    raced: Option<(usize, [i64; 2])>,
    /// The map of 2 contexts has no splitter yet: each byte before a literal so far selects its first context.
    waiting: bool,
    /// The first sample chose its map.
    promoted: bool,
}

impl Builder {
    const EMPTY: Self = Self {
        start: 0,
        commands: 0,
        literals: 0,
        pending: 0,
        extra: 0,
        maps: 1,
        running: 1,
        model_state: ModelState::Comparing,
        before: (0, 0),
        command: Splitter::EMPTY,
        literal: [Splitter::EMPTY; 3],
        distance: [Splitter::EMPTY; CANDIDATES.len()],
        distance_extra: [0; CANDIDATES.len()],
        distance_running: 0b11,
        distance_raced: None,
        distances: 0,
        at: 0,
        p1: 0,
        p2: 0,
        sampled: 0,
        next_check: 0,
        slow: false,
        literal_mode: None,
        touched: 0,
        raced: None,
        waiting: false,
        promoted: false,
    };

    /// Moves live positions to the next range of local offsets.
    pub(super) fn rebase(&mut self, by: usize) {
        self.start -= by;
        self.at -= by;
        if self.next_check != usize::MAX {
            self.next_check -= by;
        }
    }

    /// A meta-block from the stream position `start`, after the bytes `p1` and `p2`.
    pub(super) fn new(areas: &mut Areas<'_>, start: usize, p1: u8, p2: u8) -> Self {
        let mut b = Self {
            start,
            next_check: start,
            maps: MAPS.len(),
            running: 1,
            waiting: true,
            model_state: ModelState::Comparing,
            before: (p1, p2),
            at: start,
            p1,
            p2,
            ..Self::EMPTY
        };
        b.command = Splitter::new(&mut areas.command, 1, ALPHABET_MAX, 1024, bits(500));
        b.literal[0] = Splitter::new(&mut areas.literal[0], CONTEXTS[0], 256, 512, bits(400));
        for (k, params) in CANDIDATES.iter().enumerate() {
            b.distance[k] = Splitter::new(
                &mut areas.distance[k],
                1,
                params.alphabet(),
                DISTANCE_BLOCK_MIN,
                bits(100),
            );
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

    /// The context mode of a literal-only meta-block.
    pub(super) const fn mode(&self) -> Option<Mode> {
        self.literal_mode
    }

    /// Gives the commands from `self.commands` to `to` to the splitters. `data` holds the stream from `base`, and
    /// the parse has passed the stream position `parsed`.
    pub(super) fn feed(
        &mut self,
        areas: &mut Areas<'_>,
        data: impl InputBytes,
        base: usize,
        to: usize,
        parsed: usize,
        pending: usize,
    ) {
        if let Some(mode) = self.literal_mode {
            // The command of the literals comes at the close, and its literals are counted as they come.
            let mut counts = Counts {
                words: areas.literal[SIGNAL].histograms,
                touched: self.touched,
            };
            for bytes in data.parts(self.at - base, parsed - self.at) {
                (self.p1, self.p2) = counts.add(mode, bytes, self.p1, self.p2);
            }
            self.touched = counts.touched;
            self.literals += parsed - self.at;
            self.at = parsed;
            self.commands = to;
            return;
        }
        let previous_literals = self.literals;
        for i in self.commands..=to {
            let command = (i < to).then(|| Command::unpack(areas.commands[i]));
            let insert = command.map_or(pending, |cmd| cmd.insert as usize);
            let end = self.at + (insert - self.pending);
            let promote = self.start + MODEL_SAMPLE + 1;
            if !self.promoted && self.maps > 2 && end >= promote {
                let prefix = promote.saturating_sub(self.at);
                if self.waiting {
                    self.watch(areas, data, base, i, prefix);
                }
                for bytes in data.parts(self.at - base, prefix) {
                    self.add_literals(areas, bytes);
                }
                self.at += prefix;
                self.pending += prefix;
                self.running = 1 << self.best_map(areas);
                self.promoted = true;
                self.waiting = false;
                if self.running == 1 && self.literals >= MODEL_SAMPLE / 2 && self.plain_literals(areas, data, base, i) {
                    self.model_state = ModelState::Plain;
                } else if self.running == 1
                    && data
                        .parts(self.start - base, MODEL_SAMPLE)
                        .iter()
                        .any(|part| part.iter().any(|byte| matches!(byte, 0xc0 | 0xc1 | 0xf5..=0xff)))
                {
                    // These bytes cannot occur in UTF-8. A longer binary block can still benefit from its contexts.
                    self.model_state = ModelState::Deferred;
                } else {
                    self.start_complex(areas, data, base, i);
                }
            }
            if end > self.at {
                if self.waiting {
                    self.watch(areas, data, base, i, end - self.at);
                }
                // A command with no literals makes no call: each call stores and reloads the state of the builder.
                let [first, second] = data.parts(self.at - base, end - self.at);
                self.add_literals(areas, first);
                if !second.is_empty() {
                    self.add_literals(areas, second);
                }
                self.at = end;
            }
            let Some(cmd) = command else {
                self.pending = insert;
                break;
            };
            self.pending = 0;
            self.command.add(&mut areas.command, usize::from(cmd.symbol));
            self.extra += u64::from(COMMANDS[usize::from(cmd.symbol)].extra_bits());
            self.at += cmd.copy as usize;
            if cmd.copy != 0 {
                self.p2 = data.byte(self.at - 2 - base);
                self.p1 = data.byte(self.at - 1 - base);
                if cmd.symbol >= 128 {
                    if self.distances < DISTANCE_BLOCK_MIN {
                        areas.few[self.distances] = cmd.code;
                    }
                    self.distances += 1;
                    for (k, params) in CANDIDATES.iter().enumerate() {
                        if self.distance_running & (1 << k) == 0 {
                            continue;
                        }
                        let (symbol, bits, _) = params.symbol(cmd.code);
                        self.distance[k].add(&mut areas.distance[k], usize::from(symbol));
                        self.distance_extra[k] += u64::from(bits);
                    }
                }
            }
        }
        if let ModelState::Replaying(cursor) = &mut self.model_state {
            let budget = 2 * ((self.literals - previous_literals) + (to - self.commands));
            let area = &mut areas.literal[2];
            let ready = cursor.visit(
                data,
                self.start - base,
                &areas.commands[..to],
                self.pending,
                budget,
                |bytes, _, before| self.literal[2].add_mapped(area, bytes, &UTF8_COMPLEX, before),
            );
            if ready {
                self.running |= 1 << 2;
                self.model_state = ModelState::Selected;
            }
        }
        self.commands = to;
        self.sampled = self.sampled.max(parsed - self.start);
    }

    /// Counts these literals once, including literals whose command will end in a later call.
    fn add_literals(&mut self, areas: &mut Areas<'_>, bytes: &[u8]) {
        let Some((&last, prefix)) = bytes.split_last() else {
            return;
        };
        for (c, map) in MAPS.iter().enumerate() {
            if self.running & (1 << c) == 0 {
                continue;
            }
            let splitter = &mut self.literal[c];
            let area = &mut areas.literal[c];
            if let Some(map) = map {
                splitter.add_mapped(area, bytes, map, (self.p1, self.p2));
            } else {
                splitter.add_literals(area, bytes, |_| 0);
            }
        }
        self.p2 = prefix.last().copied().unwrap_or(self.p1);
        self.p1 = last;
        self.literals += bytes.len();
    }

    /// Visits the parsed literals at the first model decision.
    fn visit_prefix(
        &self,
        data: impl InputBytes,
        base: usize,
        commands: &[PackedCommand],
        visit: impl FnMut(&[u8], usize, (u8, u8)) -> (u8, u8),
    ) {
        LiteralCursor::new(self.before).visit(
            data,
            self.start - base,
            commands,
            self.pending,
            self.literals + commands.len(),
            visit,
        );
    }

    /// Keeps the plain model when both predictions cost at least eight bits per tested literal.
    fn plain_literals(&self, areas: &mut Areas<'_>, data: impl InputBytes, base: usize, commands: usize) -> bool {
        let mut sample = ContextSample::new(&mut areas.literal[SIGNAL]);
        self.visit_prefix(data, base, &areas.commands[..commands], |bytes, offset, before| {
            let n = bytes.len().min(MODEL_SAMPLE.saturating_sub(offset));
            sample.observe(&bytes[..n], offset, before)
        });
        let (plain, contextual, fixed) = sample.costs();
        sample.trained[0] as usize >= MODEL_SAMPLE / 4
            && sample.tested[0] as usize >= MODEL_SAMPLE / 4
            && plain.min(contextual) >= fixed
    }

    /// Decides on the map of 2 contexts before the next `len` literals. Until a literal selects its second context,
    /// its splitter would repeat the one context, and the close would take that context for its shorter map. So the
    /// splitter starts at the first such literal, with the literals so far. The second context follows a byte of a
    /// UTF-8 sequence or a control byte. A control byte or a byte that UTF-8 never holds rules the map out.
    fn watch(&mut self, areas: &mut Areas<'_>, data: impl InputBytes, base: usize, commands: usize, len: usize) {
        let (mut p1, mut p2) = (self.p1, self.p2);
        for bytes in data.parts(self.at - base, len) {
            for &byte in bytes {
                if UTF8_SIMPLE[utf8_context(p1, p2)] != 0 {
                    self.waiting = false;
                    if matches!(p1, 0x80..=0xbf | 0xc2..=0xf4) {
                        self.start_simple(areas, data, base, commands);
                    }
                    return;
                }
                (p1, p2) = (byte, p1);
            }
        }
    }

    /// Starts the splitter with 2 contexts and gives it the parsed literals so far.
    fn start_simple(&mut self, areas: &mut Areas<'_>, data: impl InputBytes, base: usize, commands: usize) {
        let c = 1;
        let area = &mut areas.literal[c];
        let mut splitter = Splitter::new(area, CONTEXTS[c], 256, 512, bits(400));
        self.visit_prefix(data, base, &areas.commands[..commands], |bytes, _, before| {
            splitter.add_mapped(area, bytes, &UTF8_SIMPLE, before)
        });
        self.literal[c] = splitter;
        self.running |= 1 << c;
    }

    /// Starts the splitter with 13 contexts and gives it the parsed literals so far.
    fn start_complex(&mut self, areas: &mut Areas<'_>, data: impl InputBytes, base: usize, commands: usize) {
        let c = 2;
        let area = &mut areas.literal[c];
        let mut splitter = Splitter::new(area, CONTEXTS[c], 256, 512, bits(400));
        self.visit_prefix(data, base, &areas.commands[..commands], |bytes, _, before| {
            splitter.add_mapped(area, bytes, &UTF8_COMPLEX, before)
        });
        self.literal[c] = splitter;
        self.running |= 1 << c;
    }

    /// Chooses the maps after the first window or starts counting the deferred model.
    pub(super) fn decide(&mut self, areas: &mut Areas<'_>, later: usize) {
        // After the first window, require a larger saving to pay for another distance tree.
        for splitter in &mut self.distance {
            splitter.threshold = bits(160);
        }
        self.race_distances(areas, later);
        if self.model_state == ModelState::Deferred {
            self.literal[2] = Splitter::new(&mut areas.literal[2], CONTEXTS[2], 256, 512, bits(400));
            self.model_state = ModelState::Replaying(LiteralCursor::new(self.before));
            return;
        }
        if self.model_state == ModelState::Selected && self.running & 0b100 != 0 && self.running != 0b100 {
            self.race(areas, later);
            return;
        }
        if self.maps < 3 || self.model_state != ModelState::Comparing {
            return;
        }
        self.model_state = ModelState::Selected;
        let now = self.map_bits(areas);
        #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
        let (later, offset) = (later as i64, (self.at - self.start).max(1) as i64);
        let total = |c: usize| {
            let (symbols, codes) = now[c];
            if symbols == i64::MAX {
                i64::MAX
            } else {
                symbols + codes + symbols / offset * later
            }
        };
        // The Shannon bits flatter the many short codes of 13 contexts by 1% to 4%, so that map runs on only where it
        // is 1 part in 16 ahead.
        let first = self.least(|c| if c == 2 { i64::MAX } else { total(c) });
        if total(2) > total(first) - total(first) / 16 {
            self.running &= 0b011;
        }
    }

    /// Stops the splitter that is behind, of 13 contexts or of the other running map, when it cannot win the
    /// meta-block at its current rate. The rate is the estimated bits since the last window, and the rest of the
    /// longest meta-block continues at that rate. The close takes the map of fewer bits.
    fn race(&mut self, areas: &Areas<'_>, later: usize) {
        let costs = self.map_bits(areas);
        let other = (self.running & 0b011).trailing_zeros() as usize;
        let now = [other, 2].map(|c| costs[c].0 + costs[c].1);
        let at = self.at - self.start;
        if let Some((before_at, before)) = self.raced
            && at > before_at
        {
            #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
            let (span, later) = ((at - before_at) as i64, later as i64);
            let end = |k: usize| now[k] + (now[k] - before[k]) / span * later;
            if now[1] > now[0] && end(1) >= end(0) {
                self.running &= 0b011;
            } else if now[1] <= now[0] && end(0) >= end(1) {
                self.running = 0b100;
            }
        }
        self.raced = Some((at, now));
    }

    /// Stops the distance candidate that is behind when it cannot win the meta-block at its rate since the last
    /// window, as the race of the literal maps does. A meta-block of fewer than 512 distances walks the parameters
    /// at its close, so the race waits for more.
    fn race_distances(&mut self, areas: &Areas<'_>, later: usize) {
        if self.distance_running != 0b11 || self.distances < DISTANCE_BLOCK_MIN {
            return;
        }
        let now: [i64; 2] = core::array::from_fn(|k| {
            let (symbols, codes) = self.distance[k].estimate(&areas.distance[k], false);
            symbols + codes + bits(self.distance_extra[k].cast_signed())
        });
        let at = self.at - self.start;
        if let Some((before_at, before)) = self.distance_raced
            && at > before_at
        {
            #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
            let (span, later) = ((at - before_at) as i64, later as i64);
            let end = |k: usize| now[k] + (now[k] - before[k]) / span * later;
            if now[1] > now[0] && end(1) >= end(0) {
                self.distance_running = 0b01;
            } else if now[1] <= now[0] && end(0) >= end(1) {
                self.distance_running = 0b10;
            }
        }
        self.distance_raced = Some((at, now));
    }

    /// The running map with the lowest estimated cost for its symbols and codes.
    fn best_map(&self, areas: &Areas<'_>) -> usize {
        let costs = self.map_bits(areas);
        self.least(|c| costs[c].0 + costs[c].1)
    }

    /// The estimated bits of the literals so far with each map whose splitter runs: the symbols, their codes, and
    /// the context map of each block type.
    fn map_bits(&self, areas: &Areas<'_>) -> [(i64, i64); 3] {
        core::array::from_fn(|c| {
            if self.running & (1 << c) == 0 {
                return (i64::MAX, 0);
            }
            #[expect(clippy::cast_possible_wrap, reason = "at most 256 block types")]
            let types = self.literal[c].types.max(1) as i64;
            // A meta-block too short for 13 contexts takes the coarse estimate of its codes.
            let coarse = self.at - self.start <= MODEL_SAMPLE;
            let (symbols, codes) = self.literal[c].estimate(&areas.literal[c], coarse);
            (symbols, codes + bits(MAP_BITS[c]) * types)
        })
    }

    /// The running map of the fewest bits. An equal count takes the map of fewer contexts.
    fn least(&self, bits: impl Fn(usize) -> i64) -> usize {
        (0..CONTEXTS.len())
            .filter(|&c| self.running & (1 << c) != 0)
            .min_by_key(|&c| bits(c))
            .expect("the block has a running literal model")
    }

    /// Whether to compress a meta-block of `len` bytes: not one of 2 bytes or less, nor one of nearly only literals
    /// whose sampled cost is near 8 bits each. `data` holds the stream from the position `base`.
    fn should_compress(&self, data: impl InputBytes, base: usize, len: usize, commands: usize) -> bool {
        if len <= 2 {
            return false;
        }
        if commands < (len >> 8) + 2 && self.literals * 100 > len * 99 {
            let mut sample = [0_u32; 256];
            for offset in (0..self.sampled).step_by(13) {
                sample[usize::from(data.byte(self.start + offset - base))] += 1;
            }
            // 7.92 bits a byte over a sample of one byte in 13.
            #[expect(clippy::cast_possible_wrap, reason = "a meta-block holds at most 2^24 bytes")]
            let limit = (bits(len as i64) * 792) / 1300;
            if entropy(&sample) > limit {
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
        data: impl InputBytes,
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
        self.sampled = self.sampled.max(len);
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
        if !self.should_compress(data, base, len, self.commands) {
            return closed;
        }
        let command_count = self.command.finish(&mut areas.command);
        for c in 0..3 {
            if self.running & (1 << c) != 0 {
                self.literal[c].finish(&mut areas.literal[c]);
            }
        }
        let map = if self.running.is_power_of_two() {
            self.running.trailing_zeros() as usize
        } else {
            self.best_map(areas)
        };
        let literal_count = self.literal[map].types * CONTEXTS[map];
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
        let extra = u64::from(COMMANDS[usize::from(command.symbol)].extra_bits());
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
        if self.distances < DISTANCE_BLOCK_MIN {
            // A code below 16 takes its own symbol for each parameter set. So a walk counts those codes once, moves
            // the longer codes to the front, and maps only them for each of its up to 20 sets.
            let codes = &mut areas.few[..self.distances];
            let walks = codes.len() >= WALK_FROM;
            let mut short_counts = [0_u32; 16];
            let mut longer = 0;
            if walks {
                for i in 0..codes.len() {
                    let code = codes[i];
                    if code < 16 {
                        short_counts[code as usize] += 1;
                    } else {
                        codes[longer] = code;
                        longer += 1;
                    }
                }
            }
            let long = &codes[..longer];
            let histogram = |params: Distances, h: &mut [u32]| {
                let alphabet = params.alphabet();
                let h = &mut h[..alphabet];
                // Before the first split, each candidate has one histogram for the whole block.
                if let Some(k) = CANDIDATES.iter().position(|&p| p == params) {
                    h.copy_from_slice(&areas.distance[k].histograms[..alphabet]);
                    return self.distance_extra[k];
                }
                h.fill(0);
                h[..16].copy_from_slice(&short_counts);
                let mut extra = 0;
                for &code in long {
                    let (symbol, bits, _) = params.symbol(code);
                    h[usize::from(symbol)] += 1;
                    extra += u64::from(bits);
                }
                extra
            };
            let params = if !walks {
                Distances::default()
            } else {
                let mut h = [0_u32; DISTANCE_SYMBOLS];
                walk(|params| {
                    let extra = histogram(params, &mut h);
                    (histogram_bits(&h[..params.alphabet()]) + bits(extra.cast_signed())).cast_unsigned()
                })
            };
            let single = &mut areas.single;
            #[expect(clippy::cast_possible_truncation, reason = "a block of fewer than 512 distances")]
            let len = self.distances.max(DISTANCE_BLOCK_MIN) as u32;
            single.blocks[0] = len;
            let extra = histogram(params, single.histograms);
            return (params, Source::Single, extra);
        }
        let mut best = (u64::MAX, 0);
        for (k, params) in CANDIDATES.iter().enumerate() {
            if self.distance_running & (1 << k) == 0 {
                continue;
            }
            let area = &mut areas.distance[k];
            let count = self.distance[k].finish(area);
            if self.distance_running == 1 << k {
                return (*params, Source::Candidate(k), self.distance_extra[k]);
            }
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
