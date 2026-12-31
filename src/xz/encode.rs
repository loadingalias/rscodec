//! XZ encoding into caller-owned buffers. See [`Encoder`].

mod coder;
mod nearest;
mod optimal;

use core::{fmt, mem::replace, ops};

use rscrypto::checksum::{Checksum, Crc32Ieee};

use super::frame::{BlockCheck, Check, MAGIC, write_integer};
use crate::cache::{LINE_WORDS, Lines};
use crate::finder::Trees;
use crate::rows::{Rows, WIDE, lazy, least, past};
use crate::store::{LITERAL_BITS, LITERALS, Store, next};
use crate::stream::{Flush, Progress, Status, word_bytes};
use coder::{Chunks, PACKED_MAX};
use optimal::nearest;

/// A preset on the scale of `xz`. A higher one takes more time and memory, and gives a shorter file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Preset {
    number: u32,
    extreme: bool,
}

impl Preset {
    /// The preset with this number in `xz`: 0 to 9. `None` for each other number. The default of `xz` is 6.
    #[must_use]
    pub const fn new(number: u32) -> Option<Self> {
        if number > 9 {
            return None;
        }
        Some(Self { number, extreme: false })
    }

    /// The extreme form: it takes much more time for a slightly shorter file. A decoder needs no more memory for it.
    #[must_use]
    pub const fn extreme(self) -> Self {
        Self { extreme: true, ..self }
    }

    /// The binary logarithm of the dictionary of `xz`.
    const fn dictionary_bits(self) -> u32 {
        match self.number {
            0 => 18,
            1 => 20,
            2 => 21,
            3 | 4 => 22,
            5 | 6 => 23,
            number => 17 + number,
        }
    }

    /// The preset takes the first good match, and does not compare prices.
    const fn is_lazy(self) -> bool {
        self.number < 4 && !self.extreme
    }
}

/// What the files of an encoder have in common, and the sizes of the buffers that the caller lends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Settings {
    /// The preset of the search.
    pub preset: Preset,
    /// How far back a match can reach, in bytes: a power of two from 4 KiB to 64 MiB, and at most 8 MiB at presets 0 to 5. The
    /// encoder and the decoder keep so many bytes. An input of fewer bytes needs no more than its size.
    pub dictionary_bytes: u32,
    /// The check of the content.
    pub check: Check,
}

/// Why an encoder refuses its settings, its buffers, or its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EncodeError {
    /// The dictionary is no power of two, or it is outside the limits of the preset.
    Dictionary,
    /// The lent workspace is shorter than this many words.
    Workspace {
        /// The words that the call requires.
        required: usize,
    },
    /// The output cannot hold the stream.
    Output,
    /// The input is longer or shorter than the declared size.
    ContentSize,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Dictionary => f.write_str("dictionary is no power of two within the limits of its preset"),
            Self::Workspace { required } => write!(f, "workspace requires {required} words"),
            Self::Output => f.write_str("output is too short"),
            Self::ContentSize => f.write_str("input differs from the declared content size"),
        }
    }
}

impl core::error::Error for EncodeError {}

/// The input that one parse takes, and the bytes after it that a match can cover. A smaller dictionary has smaller segments,
/// because a segment shares it with the bytes before it.
const SEGMENT: usize = 1 << 16;
const AHEAD: usize = 1 << 9;
/// The most sequences of a parse with rows. A segment that needs more takes another parse.
const SEQUENCES: usize = 1 << 13;
/// The least and the largest dictionary. An entry of a row tells apart twice the positions of its dictionary.
const DICTIONARY_MIN: usize = 1 << 12;
const DICTIONARY_MAX: usize = 1 << 26;
const ROWS_MAX: usize = WIDE / 2;
/// The bytes of the output that the encoder keeps: an open chunk, the chunks of a segment, and the end of the stream.
const OUT: usize = 3 * PACKED_MAX + (1 << 10);
/// The most bytes of a stream other than its chunks: 24 for the headers, 1 for the end of the block, 3 for its padding, 32 for
/// the check, 24 for the index, and 12 for the footer.
const FRAME_MAX: usize = 96;
/// A full chunk has at least so many bytes of content, because a symbol takes at most ten bytes for each of its own.
const CHUNK_MIN: usize = 1 << 12;

impl Settings {
    /// The settings of `preset`: its dictionary in `xz`, and a CRC-64.
    #[must_use]
    pub const fn new(preset: Preset) -> Self {
        Self {
            preset,
            dictionary_bytes: 1 << preset.dictionary_bits(),
            check: Check::Crc64,
        }
    }

    fn check(&self) -> Result<(), EncodeError> {
        let max = match Search::new(self.preset, DICTIONARY_MIN) {
            Search::Rows(..) => ROWS_MAX,
            Search::Trees(..) => DICTIONARY_MAX,
        };
        let bytes = self.dictionary_bytes as usize;
        (bytes.is_power_of_two() && (DICTIONARY_MIN..=max).contains(&bytes)).ok_or(EncodeError::Dictionary)
    }

    /// The bytes of the dictionary. [`Encoder::new`] refuses the values that this function replaces.
    const fn dictionary(&self) -> usize {
        let bytes = self.dictionary_bytes as usize;
        if bytes < DICTIONARY_MIN {
            DICTIONARY_MIN
        } else {
            least(bytes, DICTIONARY_MAX).next_power_of_two()
        }
    }

    /// The bytes of a segment, and those that it waits for.
    const fn segment(&self) -> [usize; 2] {
        let segment = least(SEGMENT, self.dictionary() / 8);
        [segment, segment + if self.preset.is_lazy() { 0 } else { AHEAD }]
    }

    /// The words that an encoder needs for [`Encoder::stream`].
    #[must_use]
    pub const fn stream_words(&self) -> usize {
        LINE_WORDS - 1 + self.ends()[2]
    }

    /// The words that an encoder needs for [`Encoder::encode`], which also keeps the dictionary.
    #[must_use]
    pub const fn session_words(&self) -> usize {
        LINE_WORDS - 1 + self.ends()[3]
    }

    /// The ends of the parts of a workspace, in words: the tables of the search, the words of the parse, the output, and the
    /// window of a session.
    const fn ends(&self) -> [usize; 4] {
        let tables = match Search::new(self.preset, self.dictionary()) {
            Search::Rows(rows, _) => rows.words(),
            Search::Trees(trees, _) => trees.words(),
        };
        let parse = tables
            + if self.preset.is_lazy() {
                2 * SEQUENCES
            } else {
                optimal::WORDS
            };
        let out = parse + OUT / 4;
        // A chunk that goes out as it is has its bytes there, also behind a small dictionary. A quarter more makes the moves of
        // the window rare.
        let history = self.dictionary() + PACKED_MAX;
        [
            tables,
            parse,
            out,
            out + (history + history / 4 + self.segment()[1]) / 4,
        ]
    }

    /// The output that holds the stream of each input of `len` bytes. Each [`Flush::Sync`] can add 6 bytes.
    #[must_use]
    pub const fn bound(&self, len: usize) -> usize {
        // Each chunk has at most six bytes more than its content.
        len.saturating_add(6 * (len / CHUNK_MIN + 1) + FRAME_MAX)
    }
}

/// Puts out a segment to the end of the last match, which it gives. It has the tables of the search, and words for the parse.
type Parse<T> = fn(T, &mut [u32], &mut [u32], &Segment<'_>, &mut Chunks, &mut [u8]) -> usize;

/// How a preset looks for matches: the tables, and the parse that uses them.
#[derive(Clone, Copy)]
enum Search {
    Rows(Rows, Parse<Rows>),
    Trees(Trees, Parse<Trees>),
}

impl Search {
    /// The search of `preset` for matches of at most `reach` bytes back, which is a power of two.
    const fn new(preset: Preset, reach: usize) -> Self {
        match preset {
            Preset { extreme: true, .. } => Self::trees::<true>(reach, 512, 273),
            Preset { number: 0, .. } => Self::lazy::<1, 2>(reach, 1),
            Preset { number: 1, .. } => Self::lazy::<2, 4>(reach, 2),
            Preset { number: 2, .. } => Self::lazy::<4, 8>(reach, 2),
            Preset { number: 3, .. } => Self::lazy::<4, 16>(reach, 2),
            Preset { number: 4, .. } => Self::nearest::<8, 8, 64>(reach),
            Preset { number: 5, .. } => Self::nearest::<16, 16, 128>(reach),
            _ => Self::trees::<false>(reach, 48, 128),
        }
    }

    const fn lazy<const SHORT: usize, const LONG: usize>(reach: usize, step: usize) -> Self {
        Self::Rows(Rows::new::<SHORT, LONG>(reach, step), sequences::<SHORT, LONG>)
    }

    const fn nearest<const SHORT: usize, const LONG: usize, const NICE: usize>(reach: usize) -> Self {
        let mut rows = Rows::new::<SHORT, LONG>(reach, 0);
        rows.thirds = least(reach, 1 << 16);
        Self::Rows(rows, nearest::<SHORT, LONG, NICE>)
    }

    const fn trees<const EVERY: bool>(positions: usize, depth: u32, nice: u32) -> Self {
        let short = least(positions, 1 << 16);
        let trees = Trees {
            positions,
            depth,
            nice,
            stride: 1,
            short,
        };
        Self::Trees(trees, optimal::trees::<EVERY>)
    }
}

/// The input in memory for one parse.
struct Segment<'a> {
    source: &'a [u8],
    /// The first byte that a match can reach.
    start: usize,
    /// The bytes to parse.
    from: usize,
    to: usize,
}

/// The lent memory without the window.
struct Workspace<'w> {
    tables: &'w mut [u32],
    parse: &'w mut [u32],
    out: &'w mut [u8],
}

impl<'w> Workspace<'w> {
    /// The workspace, and the window of a session. The parts have the ends of [`Settings::ends`].
    fn new(words: &'w mut [u32], ends: [usize; 4]) -> (Self, &'w mut [u8]) {
        let (words, window) = words.split_at_mut(ends[2]);
        let (words, out) = words.split_at_mut(ends[1]);
        let (tables, parse) = words.split_at_mut(ends[0]);
        let out = word_bytes(out);
        let workspace = Self { tables, parse, out };
        (workspace, word_bytes(window))
    }
}

/// An encoder of `.xz` files with one stream of one block.
///
/// The caller lends the workspace, and encoding allocates nothing. [`stream`](Self::stream) encodes a whole input in one call
/// and reads it in place. [`encode`](Self::encode) takes the input in pieces. A file depends only on its content, the
/// settings, the declared size, and the flushes: each split gives the same bytes.
pub struct Encoder<W> {
    words: Lines<W>,
    settings: Settings,
    stream: Stream,
}

impl<W> fmt::Debug for Encoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl<W: AsMut<[u32]>> Encoder<W> {
    /// An encoder that works in `words`: [`Settings::stream_words`], or [`Settings::session_words`] for
    /// [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// The preset does not allow the dictionary, or `words` is shorter than [`Settings::stream_words`].
    pub fn new(settings: Settings, mut words: W) -> Result<Self, EncodeError> {
        settings.check()?;
        let required = settings.stream_words();
        if words.as_mut().len() < required {
            return Err(EncodeError::Workspace { required });
        }
        Ok(Self {
            words: Lines::new(words),
            settings,
            stream: Stream::NEW,
        })
    }

    /// Encodes `input` as a whole file, and gives its length. The file is that of [`encode`](Self::encode) after a
    /// [`reset`](Self::reset) with the size of the input. An open file of `encode` ends without its last bytes.
    ///
    /// # Errors
    ///
    /// `output` is shorter than the file. [`Settings::bound`] gives a length that always holds it.
    pub fn stream(&mut self, input: &[u8], output: &mut [u8]) -> Result<usize, EncodeError> {
        self.reset(Some(input.len() as u64));
        let (mut workspace, _) = Workspace::new(self.words.as_mut(), self.settings.ends());
        let [_, need] = self.settings.segment();
        let (mut from, mut written) = (0, 0);
        loop {
            let source = &input[..input.len().min(from + need)];
            from = self
                .stream
                .segment(&self.settings, &mut workspace, source, from, Flush::Finish);
            written += self.stream.give(workspace.out, &mut output[written..]);
            if !self.stream.ready.is_empty() {
                return Err(EncodeError::Output);
            }
            if self.stream.step == Step::Done {
                return Ok(written);
            }
        }
    }

    /// Starts another file. With `content_bytes`, the size of its content, a short file gets smaller tables and declares a
    /// smaller dictionary. An open file ends without its last bytes.
    pub const fn reset(&mut self, content_bytes: Option<u64>) {
        let stream = &mut self.stream;
        stream.step = Step::Start;
        (stream.content, stream.read) = (content_bytes, 0);
        (stream.waiting, stream.ready) = (0..0, 0..0);
    }

    /// Encodes the next `input` of a file into `output`. `flush` tells what the input ends with.
    ///
    /// A call that gives [`Status::Input`] read all of its input. With [`Flush::Sync`], the output then holds all of the input
    /// so far. A call that gives [`Status::Output`] filled the output: call again with more output, the unread input, and the
    /// same flush. After [`Status::Done`], [`reset`](Self::reset) starts another file.
    ///
    /// # Errors
    ///
    /// The workspace is shorter than [`Settings::session_words`], or the input differs from the declared size. The call reads
    /// and writes nothing.
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Result<Progress, EncodeError> {
        let (required, gap) = (self.settings.session_words(), self.words.gap);
        let words = self.words.as_mut().get_mut(..required - gap);
        let words = words.ok_or(EncodeError::Workspace { required })?;
        let (mut workspace, window) = Workspace::new(words, self.settings.ends());
        let stream = &mut self.stream;
        let total = stream.read + (stream.waiting.len() + input.len()) as u64;
        if stream.step != Step::Done
            && stream
                .content
                .is_some_and(|content| total > content || flush == Flush::Finish && total < content)
        {
            return Err(EncodeError::ContentSize);
        }
        let [_, need] = self.settings.segment();
        let (mut read, mut written) = (0, 0);
        let status = loop {
            written += stream.give(workspace.out, &mut output[written..]);
            if !stream.ready.is_empty() {
                break Status::Output;
            }
            if stream.step == Step::Done {
                break Status::Done;
            }
            let count = (need - stream.waiting.len()).min(input.len() - read);
            if window.len() - stream.waiting.end < count {
                stream.slide(window);
            }
            window[stream.waiting.end..][..count].copy_from_slice(&input[read..read + count]);
            stream.waiting.end += count;
            read += count;
            let open = stream.step == Step::Block && stream.chunks.from != stream.waiting.start;
            if stream.waiting.len() < need
                && (flush == Flush::None || flush == Flush::Sync && stream.waiting.is_empty() && !open)
            {
                break Status::Input;
            }
            let source = &window[..stream.waiting.end];
            stream.waiting.start = stream.segment(&self.settings, &mut workspace, source, stream.waiting.start, flush);
        };
        Ok(Progress { read, written, status })
    }
}

/// The parts of a stream that are complete.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    /// The headers, and the content so far.
    Block,
    Done,
}

/// The open stream.
struct Stream {
    step: Step,
    /// The size of the content that the caller declares, and the bytes that the block has.
    content: Option<u64>,
    read: u64,
    check: BlockCheck,
    search: Search,
    chunks: Chunks,
    /// The bytes before the next segment that a match can reach.
    reach: usize,
    /// The input in the window that waits for a segment. The history is before it.
    waiting: ops::Range<usize>,
    /// The complete bytes of the output that the caller does not have, and the place of the output in the stream.
    ready: ops::Range<usize>,
    place: u64,
}

impl Stream {
    const NEW: Self = Self {
        step: Step::Start,
        content: None,
        read: 0,
        check: BlockCheck::None,
        search: Search::trees::<false>(0, 0, 0),
        chunks: Chunks::NEW,
        reach: 0,
        waiting: 0..0,
        ready: 0..0,
        place: 0,
    };

    /// Moves complete bytes to `output`, and gives their count.
    fn give(&mut self, out: &[u8], output: &mut [u8]) -> usize {
        let count = self.ready.len().min(output.len());
        output[..count].copy_from_slice(&out[self.ready.start..][..count]);
        self.ready.start += count;
        count
    }

    /// Moves the end of the window to its start: the history, the bytes of an open chunk that can go out as it is, and the input
    /// that waits. The positions keep their low bits, which the model reads.
    fn slide(&mut self, window: &mut [u8]) {
        let ops::Range { start, end } = self.waiting;
        let by = (start - self.reach.max(PACKED_MAX)) / 16 * 16;
        window.copy_within(by..end, 0);
        self.waiting = start - by..end - by;
        self.chunks.from = self.chunks.from.wrapping_sub(by);
    }

    /// Encodes the next segment: the bytes of `source` from `from` on, or, when they are fewer than it waits for, all of them
    /// and what `flush` asks for. Gives the first byte after it. The caller has all complete bytes of the output before.
    fn segment(
        &mut self,
        settings: &Settings,
        workspace: &mut Workspace<'_>,
        source: &[u8],
        from: usize,
        flush: Flush,
    ) -> usize {
        let Workspace {
            tables,
            parse: words,
            out,
        } = workspace;
        let ([segment, need], left) = (settings.segment(), source.len() - from);
        let last = left < need;
        if self.step == Step::Start {
            if last && flush == Flush::Finish {
                self.content = Some(left as u64);
            }
            self.start(settings, tables, source, out);
        } else {
            self.place += self.chunks.start as u64;
            self.chunks.slide(out);
        }
        let mut at = from;
        if left > 0 {
            let to = from + if last { left } else { segment };
            self.shorten(settings, tables, to - from);
            let segment = Segment {
                source,
                start: from - self.reach,
                from,
                to,
            };
            at = match self.search {
                Search::Rows(rows, parse) => parse(rows, tables, words, &segment, &mut self.chunks, out),
                Search::Trees(trees, parse) => parse(trees, tables, words, &segment, &mut self.chunks, out),
            };
            if at < to {
                self.chunks.literals(out, source, at, to);
                at = to;
            }
            self.check.update(&source[from..at]);
            self.reach += at - from;
            self.read += (at - from) as u64;
        }
        if last {
            self.chunks.close(out, source, at);
        }
        self.ready = 0..self.chunks.start;
        if last && flush == Flush::Finish {
            self.finish(settings, out);
        }
        at
    }

    /// Writes the headers of the stream and of its block, and starts the search. An empty stream has no block.
    fn start(&mut self, settings: &Settings, tables: &mut [u32], source: &[u8], out: &mut [u8]) {
        let content = self
            .content
            .map_or(usize::MAX, |content| usize::try_from(content).unwrap_or(usize::MAX));
        let dictionary = content.clamp(DICTIONARY_MIN, settings.dictionary()).next_power_of_two();
        let last = replace(&mut self.search, Search::new(settings.preset, dictionary));
        match &mut self.search {
            Search::Rows(rows, _) => {
                // In a file of 8 KiB, the other key saves less than its choice costs.
                if dictionary > 1 << 13 {
                    rows.key = Rows::key(dictionary as u64, source);
                }
                let last = if let Search::Rows(last, _) = last {
                    last
                } else {
                    Rows::NONE
                };
                rows.restart(&last, self.reach, tables);
            }
            Search::Trees(trees, _) => trees.clear(tables),
        }
        let mut at = 0;
        put(out, &mut at, &MAGIC);
        put(out, &mut at, &[0, settings.check as u8]);
        seal(out, &mut at, 6);
        if !source.is_empty() {
            // The block header has twelve bytes, no size, and one filter: LZMA2 with one byte of properties.
            let bits = dictionary.ilog2() - DICTIONARY_MIN.ilog2();
            put(out, &mut at, &[2, 0, 0x21, 1, 2 * bits.to_le_bytes()[0], 0, 0, 0]);
            seal(out, &mut at, 12);
        }
        self.chunks.reset(out, at, source);
        self.check = BlockCheck::new(settings.check);
        (self.step, self.reach, self.place) = (Step::Block, 0, 0);
    }

    /// Drops the history that no match in the next `len` bytes can reach. The positions keep their low bits, which the model
    /// reads.
    #[expect(clippy::cast_possible_truncation, reason = "a dictionary has at most 2^26 bytes")]
    fn shorten(&mut self, settings: &Settings, tables: &mut [u32], len: usize) {
        let end = self.reach + len;
        let dropped = end.saturating_sub(settings.dictionary()).next_multiple_of(16);
        match &mut self.search {
            Search::Rows(rows, _) => rows.advance(tables, past(WIDE, end.wrapping_sub(rows.origin)), dropped),
            Search::Trees(trees, _) => trees.advance(tables, dropped as u32),
        }
        self.reach -= dropped;
    }

    /// Writes what comes after the chunks: the end of the block, its check, the index, and the footer.
    fn finish(&mut self, settings: &Settings, out: &mut [u8]) {
        let (mut at, block) = (self.chunks.start, self.read > 0);
        // The stream header has twelve bytes.
        let mut size = self.place + at as u64 + 1 - 12;
        if block {
            put(out, &mut at, &[0; 4][..1 + (size.wrapping_neg() % 4) as usize]);
            let sum = &mut [0; 32];
            let sum = self.check.write(sum);
            put(out, &mut at, sum);
            size += sum.len() as u64;
        }
        let index = at;
        put(out, &mut at, &[0, u8::from(block)]);
        if block {
            put(out, &mut at, write_integer(size, &mut [0; 9]));
            put(out, &mut at, write_integer(self.read, &mut [0; 9]));
        }
        let padding = index.wrapping_sub(at) % 4;
        put(out, &mut at, &[0; 3][..padding]);
        seal(out, &mut at, index);
        // The words of the index less one. It has at most one record.
        let [words, ..] = ((at - index) / 4 - 1).to_le_bytes();
        let fields = [words, 0, 0, 0, 0, settings.check as u8];
        put(out, &mut at, &Crc32Ieee::checksum(&fields).to_le_bytes());
        put(out, &mut at, &fields);
        put(out, &mut at, b"YZ");
        (self.ready.end, self.step) = (at, Step::Done);
    }
}

/// Writes `bytes` at `at`, which moves past them.
fn put(out: &mut [u8], at: &mut usize, bytes: &[u8]) {
    out[*at..][..bytes.len()].copy_from_slice(bytes);
    *at += bytes.len();
}

/// Writes the CRC-32 of the bytes from `from` on.
fn seal(out: &mut [u8], at: &mut usize, from: usize) {
    let sum = Crc32Ieee::checksum(&out[from..*at]);
    put(out, at, &sum.to_le_bytes());
}

/// Parses a segment without prices.
fn sequences<const SHORT: usize, const LONG: usize>(
    rows: Rows,
    tables: &mut [u32],
    words: &mut [u32],
    &Segment {
        source,
        start,
        from,
        to,
    }: &Segment<'_>,
    chunks: &mut Chunks,
    out: &mut [u8],
) -> usize {
    let mut at = from;
    loop {
        let [a, b, c, _] = chunks.coder.reps;
        let mut last = [a + 1, b + 1, c + 1];
        let mut store = Store::new(words.as_chunks_mut().0, &mut []);
        let offsets = &mut last.map(|last| last as usize);
        let data = &source[start..to];
        lazy::<SHORT, LONG, false>(rows, tables, None, data, at - start, offsets, &mut store);
        for &[value, both] in &store.sequences[..store.count] {
            let (literals, length) = ((both & LITERALS) as usize, (both >> LITERAL_BITS) as usize + 3);
            last = next(last, value, literals == 0);
            chunks.literals(out, source, at, at + literals);
            chunks.matched(out, source, at + literals, last[0] - 1, length);
            at += literals + length;
        }
        if !store.full() {
            return at;
        }
    }
}
