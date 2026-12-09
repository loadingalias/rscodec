//! Brotli encoding into caller-owned buffers. See [`Encoder`].

mod bits;
mod code;
mod emit;
mod history;
mod literal;
mod meta;
mod parse;
mod split;
mod store;

use bits::Bits;
use code::Scratch;
use emit::{Data, STEP};
use history::{InputBytes, Wrapped};
use literal::{CHANGE_SAMPLE, Mode, SIGNAL_PREFIX, TEST_WORDS, changes_slowly, is_signal};
use meta::{Areas, Builder, Closed, META_MAX, MODEL_SAMPLE, ModelState, areas, prefers_contexts};
use parse::{Command, Commands, LOOKAHEAD, Lookups, Parse, Recent, Stop, Switch, Tagged, parse};
use store::put_uncompressed_header;

use crate::stream::{Progress, Status};

/// A quality of compression: a higher quality searches more and writes fewer bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Quality {
    /// Quality 4 hashes four or five bytes and can reuse the last distance for a two-byte copy.
    /// It can reuse an older distance when the entire copy matches there. After 128 KiB it tries a seven-byte key first.
    /// The short match finder checks both long and short dictionary words.
    Q4,
    /// Quality 5: the last 16 positions of each hash of 4 bytes, and a literal context map.
    Q5,
    /// Quality 6: the last 32 positions of each hash of 4 bytes.
    Q6,
}

/// Why [`Encoder::new`] refuses its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SetupError {
    /// The window has fewer than 10 or more than 24 bits.
    Window,
    /// The word buffer is shorter than [`Encoder::words`].
    Words,
    /// The byte buffer is shorter than [`Encoder::bytes`].
    Bytes,
}

impl core::fmt::Display for SetupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Window => "a Brotli window outside 10 to 24 bits",
            Self::Words => "a word buffer shorter than the encoder needs",
            Self::Bytes => "a byte buffer shorter than the encoder needs",
        })
    }
}

impl core::error::Error for SetupError {}

/// What the input of a call ends with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flush {
    /// More input follows. The encoder can keep the end of the input for later calls.
    None,
    /// The output ends on a byte boundary with all of the input so far, so a decoder gives all of it. The meta-block
    /// ends there, and an empty metadata block pads it to the byte boundary.
    Sync,
    /// The input ends the stream.
    Finish,
}

/// The bytes after the start of a meta-block that choose its kind, and the most bytes of a meta-block of literals.
/// Each meta-block of literals has its own codes, so it follows a change of the data within this length.
const LITERAL_WINDOW: usize = 1 << 16;
/// A session can hold one signal sample and the match lookahead ahead of the parser.
const READ_AHEAD_MAX: usize = SIGNAL_PREFIX + LOOKAHEAD;
/// The longest stream that a window of 16 bits holds: no copy reaches back more than the window less 16 bytes.
const SHORT_STREAM_MAX: usize = (1 << 16) - 16;
/// Local offsets move back by this many bytes before they can overflow on a 32-bit target.
const POSITION_RANGE: usize = 1 << 29;
/// Finder positions are the low 32 bits of a clock. Subtraction gives the age of a live entry.
#[expect(clippy::cast_possible_truncation, reason = "the finder clock is modulo 2^32")]
const fn clock(position: usize) -> u32 {
    position as u32
}

const Q4_SHORT_KEYS: usize = 1 << 15;
const Q4_LONG_KEYS: usize = 1 << 18;
const Q5_SHORT_KEYS: usize = 1 << 13;
const Q6_SHORT_KEYS: usize = 1 << 14;
const TAG_SHORT_SLOTS: usize = 32;
const TAG_LONG_KEYS: usize = 1 << 16;

type Q4Finder<'a> = Switch<Recent<'a, Q4_SHORT_KEYS, 5, true>, Recent<'a, Q4_LONG_KEYS, 7, false>>;
type TagFinder<'a, const SHORT_KEYS: usize, const LONG_SLOTS: usize> =
    Switch<Tagged<'a, SHORT_KEYS, TAG_SHORT_SLOTS, 4>, Tagged<'a, TAG_LONG_KEYS, LONG_SLOTS, 5>>;

impl Quality {
    /// The words of the match finder.
    const fn hash_words(self) -> usize {
        match self {
            Self::Q4 => (Q4_SHORT_KEYS + Q4_LONG_KEYS) * 4,
            Self::Q5 | Self::Q6 => self.tagged_shape().0 + TAG_LONG_KEYS + self.tag_bytes(),
        }
    }

    /// The number of short hash rows and the positions per long hash row.
    const fn tagged_shape(self) -> (usize, usize) {
        match self {
            Self::Q4 => (0, 0),
            Self::Q5 => (Q5_SHORT_KEYS, 16),
            Self::Q6 => (Q6_SHORT_KEYS, 32),
        }
    }

    const fn tag_bytes(self) -> usize {
        let (short_keys, long_slots) = self.tagged_shape();
        short_keys * TAG_SHORT_SLOTS + TAG_LONG_KEYS * long_slots
    }

    /// The literal context maps that a meta-block tries.
    const fn maps(self) -> usize {
        match self {
            Self::Q4 => 1,
            Self::Q5 | Self::Q6 => 3,
        }
    }
}

/// The most bytes of the header of a meta-block: the codes of at most 260 literal, 129 command, and 257 distance
/// histograms, the block switch codes, and the context maps.
const HEADER_MAX: usize = 260 * 270 + 129 * 720 + 257 * 560 + 3 * 320 + 24 * 1024;

/// The window of a session with `window_bits`: the history or the open meta-block, the bytes that the parse reads
/// ahead, and room for new input.
const fn window_bytes(window_bits: u32) -> usize {
    let history = 1 << window_bits;
    (if history > META_MAX { history } else { META_MAX }) + LOOKAHEAD + (1 << 16)
}

/// Where the stream is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Open,
    /// A call with this flush read all of its input. The flush ends before the stream takes more input.
    Ending(Flush),
    Done,
}

/// What the encoder does next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Parses the open meta-block.
    Parse,
    /// Copies the header of the closed meta-block, from this byte of the header buffer.
    Header(usize),
    /// Writes the commands of the closed meta-block.
    Data,
    /// Writes the closed meta-block as it is: its header, then its bytes from this offset.
    Raw(Option<usize>),
    /// Ends the closed meta-block: the padding of a flush, or the end of the stream.
    Tail,
    /// Writes an empty last meta-block.
    Empty,
    Done,
}

/// What a run needs to go on.
enum Need {
    Input,
    Output,
    Done,
}

/// The state that starts fresh for each stream.
struct State {
    stage: Stage,
    phase: Phase,
    started: bool,
    read: u64,
    written: u64,
    /// The finder clock at local position zero.
    origin: u32,
    /// The stream position of the first byte of the window, and the bytes of the window in use.
    base: usize,
    filled: usize,
    /// The physical slot of the first retained byte.
    head: usize,
    /// The stream position of local offset zero.
    epoch: u64,
    parse: Parse,
    /// The commands of the open meta-block.
    commands: usize,
    builder: Builder,
    /// The last distances before the open meta-block, which a meta-block stored as it is keeps.
    saved_ring: [usize; 4],
    /// The two bytes before the open meta-block.
    p1: u8,
    p2: u8,
    /// The bits that wait for a whole byte, and their count.
    acc: u64,
    n: u32,
    /// The window bits that the stream header gives, until the first meta-block writes it.
    window: Option<u32>,
    /// The end of the header in the header buffer, and the bits after its last whole byte.
    header: (usize, u64, u32),
    /// Bytes written for an output too short for a step, and those not yet copied to the output.
    stage_bytes: [u8; 64],
    staged: (usize, usize),
    /// The meta-block closed for a flush.
    flushed: bool,
    lookups: [Lookups; 2],
    /// The end of the input prefix that the long hash has indexed.
    long_indexed: usize,
    /// The literal mode chosen for the next meta-block.
    next_mode: Option<Mode>,
}

/// Closing a meta-block sets its description and the cursor that writes its compressed data.
struct BlockOutput {
    closed: Closed,
    cursor: Data,
    codes: Scratch,
}

/// A Brotli encoder for one stream at a time.
///
/// The caller lends two buffers: [`Encoder::words`] words and [`Encoder::bytes`] bytes for the quality and the
/// window. Encoding allocates nothing. Call [`encode`](Self::encode) until it gives [`Status::Done`]. One call with
/// the whole input, [`Flush::Finish`], and an output of [`bound`](Self::bound) bytes encodes the stream at once, and
/// copies no input. Each split of the input and of the output gives the bytes of one call.
pub struct Encoder<W, B> {
    words: W,
    bytes: B,
    quality: Quality,
    window_bits: u32,
    s: State,
    block: BlockOutput,
}

impl<W, B> core::fmt::Debug for Encoder<W, B> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("quality", &self.quality)
            .field("window_bits", &self.window_bits)
            .field("read", &self.s.read)
            .field("written", &self.s.written)
            .finish_non_exhaustive()
    }
}

impl<W, B> Encoder<W, B>
where
    W: AsMut<[u32]>,
    B: AsMut<[u8]>,
{
    /// The words that an encoder at `quality` needs.
    #[must_use]
    pub const fn words(quality: Quality) -> usize {
        quality.hash_words() + TEST_WORDS + meta::words(quality.maps())
    }

    /// The bytes that an encoder at `quality` with `window_bits` needs. A window of more than 24 bits counts as 24.
    #[must_use]
    pub const fn bytes(quality: Quality, window_bits: u32) -> usize {
        quality.tag_bytes() + HEADER_MAX + window_bytes(if window_bits < 24 { window_bits } else { 24 })
    }

    /// The output bound for one finished input. Each full signal window can add a meta-block header.
    /// A bound too large for this target gives `usize::MAX`.
    #[must_use]
    pub const fn bound(len: usize) -> usize {
        len.saturating_add(6 * (len / LITERAL_WINDOW + 1) + 8)
    }

    /// An encoder at `quality` whose stream declares a window of at most `1 << window_bits` bytes. A stream of one
    /// meta-block of at most 65,520 bytes declares a window of at most 16 bits.
    ///
    /// # Errors
    ///
    /// The window has fewer than 10 or more than 24 bits, or a buffer is shorter than [`Encoder::words`] or
    /// [`Encoder::bytes`].
    pub fn new(quality: Quality, window_bits: u32, mut words: W, mut bytes: B) -> Result<Self, SetupError> {
        if !(10..=24).contains(&window_bits) {
            return Err(SetupError::Window);
        }
        if words.as_mut().len() < Self::words(quality) {
            return Err(SetupError::Words);
        }
        if bytes.as_mut().len() < Self::bytes(quality, window_bits) {
            return Err(SetupError::Bytes);
        }
        // A table that held other data would give other copies, so two encodes of one input could differ.
        words.as_mut()[..quality.hash_words() + TEST_WORDS].fill(0);
        bytes.as_mut()[..quality.tag_bytes()].fill(0);
        let s = State::start(words.as_mut(), quality, window_bits, 1);
        Ok(Self {
            words,
            bytes,
            quality,
            window_bits,
            s,
            block: BlockOutput {
                closed: Closed::EMPTY,
                cursor: Data::EMPTY,
                codes: Scratch::NEW,
            },
        })
    }

    /// Starts another stream with the same workspace, quality, and window.
    pub fn reset(&mut self) {
        // The values of the next stream start above the last position of this one.
        let origin = u32::try_from(self.s.read)
            .ok()
            .and_then(|end| self.s.origin.checked_add(end))
            .filter(|&o| self.s.epoch == 0 && o < u32::MAX / 2);
        let origin = if let Some(origin) = origin {
            // Clear stale short rows when the previous input covered at least as many bytes as their counts.
            let (short_keys, _) = self.quality.tagged_shape();
            if short_keys != 0 && self.s.read >= (short_keys * size_of::<u32>()) as u64 {
                self.words.as_mut()[..short_keys].fill(0);
            }
            origin
        } else {
            let quality = self.quality;
            self.words.as_mut()[..quality.hash_words() + TEST_WORDS].fill(0);
            self.bytes.as_mut()[..quality.tag_bytes()].fill(0);
            1
        };
        self.s = State::start(self.words.as_mut(), self.quality, self.window_bits, origin);
    }

    /// Encodes `input` into `output`. `flush` tells what the input ends with.
    ///
    /// A call that gives [`Status::Input`] read all of its input. With [`Flush::Sync`], the output then holds all
    /// of the input so far. A call that gives [`Status::Output`] filled the output: call again with more output, the
    /// unread input, and the same flush. A flush takes effect when a call reads all of its input. After that, a call
    /// with [`Flush::Finish`] reads no more input until [`Status::Done`].
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        let progress = if self.s.stage == Stage::Done {
            Progress {
                read: 0,
                written: 0,
                status: Status::Done,
            }
        } else if flush == Flush::Finish && !self.s.started && output.len() >= Self::bound(input.len()) {
            self.once(input, output)
        } else {
            self.session(input, output, flush)
        };
        self.s.started = true;
        self.s.read += progress.read as u64;
        self.s.written += progress.written as u64;
        progress
    }

    /// Encodes a whole stream from the caller's input, which the parse reads in place.
    fn once(&mut self, input: &[u8], output: &mut [u8]) -> Progress {
        self.s.stage = Stage::Ending(Flush::Finish);
        let mut written = 0;
        if input.len() <= POSITION_RANGE {
            self.s.filled = input.len();
            let need = self.run(Some(input), Some(input.len()), false, output, &mut written);
            assert!(matches!(need, Need::Done), "an output of the bound holds the stream");
        } else {
            let mut seen = 0;
            while seen < input.len() {
                self.s.discard(self.window_bits);
                let start = usize::try_from(self.s.epoch).expect("the input fits usize") + self.s.base;
                let n = META_MAX.min(input.len() - seen);
                seen += n;
                self.s.filled = seen - start;
                self.age_positions(n);
                let end = (seen == input.len()).then_some(self.s.base + self.s.filled);
                let need = self.run(Some(&input[start..seen]), end, false, output, &mut written);
                assert!(matches!((end, need), (None, Need::Input) | (Some(_), Need::Done)));
            }
        }
        self.s.stage = Stage::Done;
        Progress {
            read: input.len(),
            written,
            status: Status::Done,
        }
    }

    fn session(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Progress {
        let mut read = 0;
        let mut written = 0;
        loop {
            if self.drain(output, &mut written) {
                return Progress {
                    read,
                    written,
                    status: Status::Output,
                };
            }
            if self.s.stage == Stage::Open && self.s.phase == Phase::Parse {
                read += self.take(&input[read..]);
                if read == input.len() && flush != Flush::None {
                    self.s.stage = Stage::Ending(flush);
                }
            }
            let (end, sync) = match self.s.stage {
                Stage::Ending(Flush::Finish) => (Some(self.s.base + self.s.filled), false),
                Stage::Ending(Flush::Sync) => (None, true),
                _ => (None, false),
            };
            let need = self.run(None, end, sync, output, &mut written);
            let status = match need {
                Need::Output => Status::Output,
                Need::Done => {
                    self.s.stage = Stage::Done;
                    Status::Done
                }
                Need::Input => {
                    // A flush is complete, so the stream takes input again.
                    if self.s.stage == Stage::Ending(Flush::Sync) {
                        self.s.stage = Stage::Open;
                    }
                    if read < input.len() {
                        continue;
                    }
                    Status::Input
                }
            };
            return Progress { read, written, status };
        }
    }

    /// Admits the input that the parser can use before its next decision.
    fn take(&mut self, input: &[u8]) -> usize {
        let window = window_bytes(self.window_bits);
        let from = self.quality.tag_bytes() + HEADER_MAX;
        let bytes = &mut self.bytes.as_mut()[from..from + window];
        let s = &mut self.s;
        let ahead = s.base + s.filled - s.parse.pos;
        let incoming = input.len().min(READ_AHEAD_MAX - ahead);
        if incoming > window - s.filled {
            s.discard(self.window_bits);
        }
        let n = incoming.min(window - s.filled);
        let tail = s.head + s.filled;
        let tail = if tail >= window { tail - window } else { tail };
        let left = n.min(window - tail);
        bytes[tail..tail + left].copy_from_slice(&input[..left]);
        bytes[..n - left].copy_from_slice(&input[left..n]);
        s.filled += n;
        self.age_positions(n);
        n
    }

    /// Refreshes old clock values before they can look recent after 4 GiB. One position per 256
    /// admitted bytes covers the largest long table in 512 MiB. Live entries keep their positions.
    fn age_positions(&mut self, n: usize) {
        const BEGIN: u64 = 1 << 30;
        // Even a full input buffer cannot put the write clock this far ahead of a live match.
        const EXPIRED: u32 = 1 << 26;
        let s = &self.s;
        let local = s.base + s.filled;
        let end = s.epoch + local as u64;
        if end <= BEGIN {
            return;
        }
        let first = (end - n as u64).max(BEGIN) >> 8;
        let last = end >> 8;
        let hash = &mut self.words.as_mut()[..self.quality.hash_words()];
        let positions = match self.quality {
            Quality::Q4 => hash,
            q => {
                let (short_keys, _) = q.tagged_shape();
                &mut hash[short_keys * (1 + TAG_SHORT_SLOTS) + TAG_LONG_KEYS..]
            }
        };
        let now = s.origin.wrapping_add(clock(local));
        let count = positions.len() as u64;
        for tick in first..last {
            let index = usize::try_from(tick % count).expect("an index in the position table");
            let entry = &mut positions[index];
            if now.wrapping_sub(*entry) > EXPIRED {
                *entry = now.wrapping_sub(EXPIRED);
            }
        }
    }

    /// Copies the staged bytes to the output. Gives whether the output is full with bytes still staged.
    fn drain(&mut self, output: &mut [u8], written: &mut usize) -> bool {
        let s = &mut self.s;
        let (from, to) = s.staged;
        let n = (to - from).min(output.len() - *written);
        output[*written..*written + n].copy_from_slice(&s.stage_bytes[from..from + n]);
        *written += n;
        s.staged = (from + n, to);
        from + n < to
    }

    /// Parses, closes, and writes meta-blocks of `input`, or of the window, until it needs more input or more
    /// output, or the stream ends at `end`. `sync` ends the open meta-block at the end of the data.
    fn run(
        &mut self,
        input: Option<&[u8]>,
        end: Option<usize>,
        sync: bool,
        output: &mut [u8],
        written: &mut usize,
    ) -> Need {
        let quality = self.quality;
        let maps = quality.maps();
        let (hash, rest) = self.words.as_mut().split_at_mut(quality.hash_words());
        let (test, rest) = rest.split_at_mut(TEST_WORDS);
        let mut areas = areas(rest, maps);
        let bytes = self.bytes.as_mut();
        let (tags, rest) = bytes.split_at_mut(quality.tag_bytes());
        let (header, window) = rest.split_at_mut(HEADER_MAX);
        let s = &mut self.s;
        let (first, second) = match input {
            Some(input) => (input, &[][..]),
            None => {
                let capacity = window_bytes(self.window_bits);
                let left = s.filled.min(capacity - s.head);
                (&window[s.head..s.head + left], &window[..s.filled - left])
            }
        };
        let base = s.base;
        let origin = s.origin.wrapping_add(clock(base));
        // Qualities 4 and 5 can finish a 64 KiB session before they start filling the larger table.
        let switch_from: usize = match quality {
            Quality::Q4 | Quality::Q5 => 1 << 17,
            Quality::Q6 => 1 << 16,
        };
        let from = switch_from.saturating_sub(base);
        let window = (1 << self.window_bits) - 16;
        let block = &mut self.block;
        // Each arm runs the parse with the finder of its quality.
        macro_rules! run {
            ($finder:expr) => {{
                let mut finder = $finder;
                if input.is_none() && base == 0 && finder.indexed < finder.from {
                    // From half the prefix onward, two stores per new byte finish the table at the switch.
                    let half = switch_from / 2;
                    let to = first.len().saturating_sub(half).min(half) * 2;
                    finder.index_to(first, to.min(first.len().saturating_sub(7)));
                }
                let need = if second.is_empty() {
                    s.run(
                        &mut finder,
                        &mut areas,
                        first,
                        header,
                        test,
                        end,
                        sync,
                        window,
                        maps,
                        block,
                        output,
                        written,
                    )
                } else {
                    s.run(
                        &mut finder,
                        &mut areas,
                        Wrapped(first, second),
                        header,
                        test,
                        end,
                        sync,
                        window,
                        maps,
                        block,
                        output,
                        written,
                    )
                };
                s.lookups = [finder.short.lookups, finder.long.lookups];
                s.long_indexed = (base + finder.indexed).min(switch_from);
                need
            }};
        }
        match quality {
            Quality::Q4 => {
                let (short, long) = hash.split_at_mut(Q4_SHORT_KEYS * 4);
                let finder: Q4Finder<'_> = Switch {
                    short: Recent {
                        slots: rows(short),
                        origin,
                        lookups: s.lookups[0],
                    },
                    long: Recent {
                        slots: rows(long),
                        origin,
                        lookups: s.lookups[1],
                    },
                    from,
                    history: window,
                    short_copies: false,
                    indexed: s.long_indexed.saturating_sub(s.base),
                };
                run!(finder)
            }
            Quality::Q5 => run!(tag_finder::<Q5_SHORT_KEYS, 16>(hash, tags, origin, from, window, s)),
            Quality::Q6 => run!(tag_finder::<Q6_SHORT_KEYS, 32>(hash, tags, origin, from, window, s)),
        }
    }
}

/// The tagged finders with 32 positions per short row and `LONG_SLOTS` per long row.
fn tag_finder<'a, const SHORT_KEYS: usize, const LONG_SLOTS: usize>(
    hash: &'a mut [u32],
    tags: &'a mut [u8],
    origin: u32,
    from: usize,
    history: usize,
    s: &State,
) -> TagFinder<'a, SHORT_KEYS, LONG_SLOTS> {
    let (short_counts, rest) = hash.split_at_mut(SHORT_KEYS);
    let (short_positions, rest) = rest.split_at_mut(SHORT_KEYS * TAG_SHORT_SLOTS);
    let (long_counts, long_positions) = rest.split_at_mut(TAG_LONG_KEYS);
    let (short_tags, long_tags) = tags.split_at_mut(SHORT_KEYS * TAG_SHORT_SLOTS);
    Switch {
        short: Tagged {
            counts: table(short_counts),
            positions: rows(short_positions),
            tags: rows(short_tags),
            origin,
            lookups: s.lookups[0],
        },
        long: Tagged {
            counts: table(long_counts),
            positions: rows(long_positions),
            tags: rows(long_tags),
            origin,
            lookups: s.lookups[1],
        },
        from,
        history,
        short_copies: false,
        indexed: s.long_indexed.saturating_sub(s.base),
    }
}

/// `slice` as a table of `N` entries. The sizes of the encoder give each table its length.
fn table<T, const N: usize>(slice: &mut [T]) -> &mut [T; N] {
    slice.try_into().expect("the encoder sizes each table")
}

/// `slice` as `N` rows of `SLOTS` entries.
fn rows<T, const SLOTS: usize, const N: usize>(slice: &mut [T]) -> &mut [[T; SLOTS]; N] {
    table(slice.as_chunks_mut::<SLOTS>().0)
}

/// The window size of the stream header, RFC 7932 Section 9.1, as bits and their count.
fn window_header(window_bits: u32) -> (u64, u32) {
    let window_bits = u64::from(window_bits);
    match window_bits {
        16 => (0, 1),
        17 => (1, 7),
        18.. => (((window_bits - 17) << 1) | 1, 4),
        _ => (((window_bits - 8) << 4) | 1, 7),
    }
}

impl State {
    fn start(words: &mut [u32], quality: Quality, window_bits: u32, origin: u32) -> Self {
        let maps = quality.maps();
        let words = &mut words[quality.hash_words() + TEST_WORDS..];
        Self {
            stage: Stage::Open,
            phase: Phase::Parse,
            started: false,
            read: 0,
            written: 0,
            origin,
            base: 0,
            filled: 0,
            head: 0,
            epoch: 0,
            parse: Parse::START,
            commands: 0,
            builder: Builder::new(&mut areas(words, maps), maps, 0, 0, 0),
            saved_ring: Parse::START.ring,
            p1: 0,
            p2: 0,
            acc: 0,
            n: 0,
            window: Some(window_bits),
            header: (0, 0, 0),
            stage_bytes: [0; 64],
            staged: (0, 0),
            flushed: false,
            lookups: [Lookups::EMPTY; 2],
            long_indexed: 0,
            next_mode: None,
        }
    }

    /// Releases consumed slots and keeps the copy window and the two bytes before the open block.
    fn discard(&mut self, window_bits: u32) {
        let history = self.parse.pos.saturating_sub((1 << window_bits) - 16);
        let keep = history.min(self.builder.start.saturating_sub(2)).max(self.base);
        let shift = keep - self.base;
        self.base = keep;
        self.filled -= shift;
        self.head = (self.head + shift) % window_bytes(window_bits);
        if self.base >= 2 * POSITION_RANGE {
            self.base -= POSITION_RANGE;
            self.epoch += POSITION_RANGE as u64;
            self.origin = self.origin.wrapping_add(clock(POSITION_RANGE));
            self.parse.rebase(POSITION_RANGE);
            self.builder.rebase(POSITION_RANGE);
            // Only the long finder runs after this point. The previous block has finished writing.
            self.long_indexed = 0;
        }
    }

    /// A writer at the output, or at the stage when the output has no room for a step.
    fn writer<'o>(&'o mut self, output: &'o mut [u8], written: usize) -> Bits<'o> {
        if output.len() - written >= STEP {
            Bits::new(output, written, self.acc, self.n)
        } else {
            Bits::new(&mut self.stage_bytes, 0, self.acc, self.n)
        }
    }

    /// Keeps the bits of `w` that wait for a whole byte, and counts its bytes as written or staged.
    fn keep(&mut self, w: (usize, u64, u32), staged: bool, written: &mut usize) {
        let (pos, acc, n) = w;
        self.acc = acc;
        self.n = n;
        if staged {
            self.staged = (0, pos);
        } else {
            *written = pos;
        }
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of one call")]
    fn run<S: parse::Finder, L: parse::Finder>(
        &mut self,
        finder: &mut Switch<S, L>,
        areas: &mut Areas<'_>,
        data: impl InputBytes,
        header: &mut [u8],
        test: &mut [u32],
        end: Option<usize>,
        sync: bool,
        window: usize,
        maps: usize,
        block: &mut BlockOutput,
        output: &mut [u8],
        written: &mut usize,
    ) -> Need {
        let base = self.base;
        let buffered = base + data.len();
        loop {
            if self.staged.0 < self.staged.1 {
                let (from, to) = self.staged;
                let n = (to - from).min(output.len() - *written);
                output[*written..*written + n].copy_from_slice(&self.stage_bytes[from..from + n]);
                *written += n;
                self.staged = (from + n, to);
                if from + n < to {
                    return Need::Output;
                }
            }
            match self.phase {
                Phase::Parse => {
                    let start = self.builder.start;
                    let mut meta_end = start + META_MAX;
                    if let Some(end) = end {
                        meta_end = meta_end.min(end);
                    }
                    if sync {
                        meta_end = meta_end.min(buffered);
                    }
                    // A meta-block of literals holds one window. A parse stops at each window to test the bytes
                    // after it, and ends where they are a signal. A window ends at a fixed offset from the position
                    // that the parse stops at, or at the end of the stream, so each split of the input gives the
                    // same choices.
                    let pos = self.parse.pos;
                    let window_end = (pos + LITERAL_WINDOW).min(meta_end);
                    if let Some(mode) = self.builder.mode() {
                        if mode == Mode::Signed {
                            meta_end = (start + LITERAL_WINDOW).min(meta_end);
                        }
                    } else if !self.parse.extending() && pos >= self.builder.next_check && pos < meta_end {
                        let check_model =
                            self.builder.model_state == ModelState::Plain && window_end - pos >= MODEL_SAMPLE;
                        if check_model && pos + MODEL_SAMPLE > buffered {
                            return Need::Input;
                        }
                        if !self.builder.slow {
                            let change_end = (pos + CHANGE_SAMPLE).min(window_end);
                            if change_end > buffered {
                                return Need::Input;
                            }
                            self.builder.slow =
                                changes_slowly(data.sample(pos - base, change_end - pos, &mut [0; CHANGE_SAMPLE]));
                        }
                        let signal = if self.builder.slow {
                            let sample_end = (pos + SIGNAL_PREFIX).min(window_end);
                            if sample_end > buffered {
                                return Need::Input;
                            }
                            let before = |n: usize| if pos >= n { data.byte(pos - n - base) } else { 0 };
                            is_signal(
                                data.sample(pos - base, sample_end - pos, &mut [0; SIGNAL_PREFIX]),
                                before(1),
                                before(2),
                                test,
                            )
                        } else {
                            false
                        };
                        self.builder.slow = false;
                        if signal {
                            if pos == start {
                                self.builder = Builder::literal(start, self.p1, self.p2, Mode::Signed);
                                meta_end = window_end;
                            } else {
                                meta_end = pos;
                            }
                        } else if check_model
                            && prefers_contexts(
                                areas,
                                data,
                                pos - base,
                                (data.byte(pos - base - 1), data.byte(pos - base - 2)),
                            )
                        {
                            meta_end = pos;
                        } else if pos > start
                            && window_end - pos >= CHANGE_SAMPLE
                            && self.builder.prefer_msb(areas, data, start - base, pos - base, test)
                        {
                            self.next_mode = Some(Mode::Msb6);
                            meta_end = pos;
                        } else {
                            self.builder.next_check = pos + LITERAL_WINDOW;
                            if pos > start {
                                if S::PROBE_MISSES {
                                    self.builder
                                        .price_short_copies(areas, self.builder.next_check.min(window));
                                }
                                self.builder.decide(areas, META_MAX.saturating_sub(pos - start));
                            }
                        }
                    }
                    let known = meta_end <= buffered;
                    if known && meta_end == start {
                        // No input since the last meta-block.
                        if end.is_some() {
                            self.phase = Phase::Empty;
                            continue;
                        }
                        if sync && self.n != 0 && !self.flushed {
                            self.flushed = true;
                            self.phase = Phase::Tail;
                            continue;
                        }
                        return Need::Input;
                    }
                    let frontier = if known {
                        meta_end
                    } else {
                        buffered.saturating_sub(LOOKAHEAD)
                    };
                    let frontier = frontier.min(self.builder.next_check.max(self.parse.pos));
                    let mut commands = Commands {
                        list: areas.commands,
                        len: self.commands,
                    };
                    let stop = if self.builder.mode().is_some() {
                        // A meta-block of literals takes the bytes up to the frontier as literals, with no search.
                        let to = buffered.min(meta_end);
                        self.parse.insert += to - self.parse.pos;
                        self.parse.pos = to;
                        if known { Stop::End } else { Stop::Frontier }
                    } else if self.parse.extending() || self.parse.pos < frontier || known {
                        finder.short_copies = self.builder.short_copies;
                        parse(
                            finder,
                            data,
                            base,
                            frontier.max(self.parse.pos),
                            meta_end,
                            window,
                            &mut self.parse,
                            &mut commands,
                        )
                    } else {
                        Stop::Frontier
                    };
                    let close = match stop {
                        Stop::End if known => {
                            let last = end == Some(meta_end);
                            if !last && meta_end == buffered && !sync {
                                // A meta-block of the longest length is the last one only if the stream ends there.
                                None
                            } else {
                                self.parse.insert += meta_end - self.parse.pos;
                                self.parse.pos = meta_end;
                                Some((meta_end, last))
                            }
                        }
                        Stop::Full => Some((self.parse.pos, false)),
                        _ => None,
                    };
                    if let Some(insert) = close.and(Some(self.parse.insert)).filter(|&i| i > 0) {
                        commands.push(Command::insert_only(insert));
                        self.parse.insert = 0;
                    }
                    self.commands = commands.len;
                    self.builder.feed(
                        areas,
                        data,
                        base,
                        self.commands,
                        self.parse.pos.min(meta_end),
                        self.parse.insert,
                    );
                    let Some((close_at, last)) = close else {
                        if !self.parse.extending()
                            && self.parse.pos >= self.builder.next_check
                            && self.parse.pos < meta_end
                        {
                            // The parse stopped to test the next window.
                            continue;
                        }
                        return Need::Input;
                    };
                    self.put_window(last && close_at <= SHORT_STREAM_MAX);
                    let mut w = Bits::new(header, 0, self.acc, self.n);
                    let mark = w.mark();
                    block.closed =
                        self.builder
                            .close(areas, data, base, close_at, last, &mut w, self.n, &mut block.codes);
                    if block.closed.compressed {
                        let (pos, acc, n) = w.parts();
                        self.header = (pos, acc, n);
                        block.cursor = Data::new(&block.closed, self.p1, self.p2);
                        self.phase = Phase::Header(0);
                    } else {
                        w.reset(mark);
                        // The decoder keeps its last distances over a meta-block stored as it is.
                        self.parse.ring = self.saved_ring;
                        self.phase = Phase::Raw(None);
                    }
                    self.flushed = sync && close_at == buffered;
                }
                Phase::Header(from) => {
                    let to = self.header.0;
                    let n = (to - from).min(output.len() - *written);
                    output[*written..*written + n].copy_from_slice(&header[from..from + n]);
                    *written += n;
                    if from + n < to {
                        self.phase = Phase::Header(from + n);
                        return Need::Output;
                    }
                    (_, self.acc, self.n) = self.header;
                    self.phase = Phase::Data;
                }
                Phase::Data => {
                    let staged = output.len() - *written < STEP;
                    let view = block.closed.view(areas);
                    let mut w = self.writer(output, *written);
                    let done = block.cursor.emit(&view, data, base, &block.closed, &mut w);
                    let parts = w.parts();
                    self.keep(parts, staged, written);
                    if done {
                        self.phase = Phase::Tail;
                    } else if !staged {
                        // The output has room for less than a step: the next steps go to the stage.
                        continue;
                    }
                }
                Phase::Raw(at) => {
                    let closed = &block.closed;
                    match at {
                        None => {
                            let staged = output.len() - *written < STEP;
                            let mut w = self.writer(output, *written);
                            put_uncompressed_header(&mut w, closed.len);
                            let parts = w.parts();
                            self.keep(parts, staged, written);
                            self.phase = Phase::Raw(Some(0));
                        }
                        Some(offset) => {
                            let from = closed.start + offset - base;
                            let n = (closed.len - offset).min(output.len() - *written);
                            data.copy_to(from, &mut output[*written..*written + n]);
                            *written += n;
                            if offset + n < closed.len {
                                self.phase = Phase::Raw(Some(offset + n));
                                return Need::Output;
                            }
                            self.phase = Phase::Tail;
                        }
                    }
                }
                Phase::Tail | Phase::Empty => {
                    let empty = self.phase == Phase::Empty;
                    // Only an empty stream comes here before its first meta-block.
                    self.put_window(true);
                    let last = empty || block.closed.last;
                    let staged = output.len() - *written < STEP;
                    let raw = !empty && !block.closed.compressed;
                    let pad = self.flushed && !last && self.n != 0;
                    let mut w = self.writer(output, *written);
                    if last && (raw || empty) {
                        // ISLAST and ISEMPTY.
                        w.put(2, 0b11);
                    } else if pad {
                        // An empty metadata block: ISLAST 0, MNIBBLES 0, a reserved bit, and MSKIPBYTES 0.
                        w.put(6, 0b0110);
                    }
                    if last || pad {
                        w.align();
                    }
                    let parts = w.parts();
                    self.keep(parts, staged, written);
                    if last {
                        self.phase = Phase::Done;
                        continue;
                    }
                    self.next_meta_block(areas, data, maps);
                    self.phase = Phase::Parse;
                }
                Phase::Done => {
                    return if self.staged.0 < self.staged.1 {
                        Need::Output
                    } else {
                        Need::Done
                    };
                }
            }
        }
    }

    /// Gives the stream header to the first bits of the stream. A stream of one meta-block that fits a window of 16
    /// bits declares that window where the caller allows more: the header takes 1 bit, not 4 or 7, and a decoder
    /// needs less memory. The encoder knows this before it writes the header, in one call and in a session.
    fn put_window(&mut self, short: bool) {
        if let Some(bits) = self.window.take() {
            (self.acc, self.n) = window_header(if short { bits.min(16) } else { bits });
        }
    }

    /// Starts the meta-block after the closed one.
    fn next_meta_block(&mut self, areas: &mut Areas<'_>, data: impl InputBytes, maps: usize) {
        let start = self.parse.pos;
        let at = |pos: usize| {
            if pos >= self.base {
                data.byte(pos - self.base)
            } else {
                0
            }
        };
        self.p1 = if start >= 1 { at(start - 1) } else { 0 };
        self.p2 = if start >= 2 { at(start - 2) } else { 0 };
        self.commands = 0;
        self.saved_ring = self.parse.ring;
        self.parse.meta_block();
        self.builder = match self.next_mode.take() {
            Some(mode) => Builder::literal(start, self.p1, self.p2, mode),
            None => Builder::new(areas, maps, start, self.p1, self.p2),
        };
    }
}
