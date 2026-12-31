//! Zstandard encoding into caller-owned buffers. See [`Encoder`], [`EncoderDictionary`], and [`train`].

/// Defines `$name`, which calls `$body`, an `#[inline(always)]` function. An x86-64 CPU with BMI2 runs a copy compiled
/// for it, in which each shift by a variable is one instruction.
macro_rules! bmi2_copy {
    (fn $name:ident = $body:ident($($arg:ident: $type:ty),*) -> $out:ty) => {
        #[cfg_attr(
            target_arch = "x86_64",
            expect(unsafe_code, reason = "the copy runs only on a CPU that has BMI2")
        )]
        fn $name($($arg: $type),*) -> $out {
            #[cfg(target_arch = "x86_64")]
            {
                /// # Safety
                ///
                /// The CPU must support BMI2.
                #[target_feature(enable = "bmi2")]
                fn copy($($arg: $type),*) -> $out {
                    $body($($arg),*)
                }
                if crate::zstd::bmi2() {
                    // SAFETY: the CPU has BMI2.
                    return unsafe { copy($($arg),*) };
                }
            }
            $body($($arg),*)
        }
    };
}

mod bits;
mod dictionary;
mod fse;
mod lazy;
mod literals;
mod optimal;
mod parse;
mod sequences;
mod sparse;
mod split;
mod train;

use core::{
    fmt,
    hash::Hasher as _,
    ops::{Deref, Range},
};

use rscrypto::{FastHash as _, Xxh64, Xxh64Hasher};

use super::{BLOCK_MAX, MAGIC};
use crate::cache::{LINE_WORDS, Lines};
use crate::stream::{Flush, Progress, Status, word_bytes};
use bits::store;
pub use dictionary::EncoderDictionary;
use dictionary::{Lent, Parts, REACH_MAX};
use literals::{Literals, numbers, raw, text};
use parse::{Known, Search, Store};
use sequences::{Sequence, Sequences};
use split::{Counts, first_part};
pub use train::train;

/// A compression level on the scale of libzstd. A lower level takes less time and gives a longer frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(i32);

impl Level {
    /// The level with this number in libzstd: 1 to 22, or -1 to -131,072. `None` for each other number. libzstd reads 0
    /// as its default, which is level 3. A negative level skips more input the lower it is, and gives a prefix code only to
    /// literals that look like text or numbers.
    #[must_use]
    pub const fn new(level: i32) -> Option<Self> {
        match level {
            -0x2_0000..=-1 | 1..=22 => Some(Self(level)),
            _ => None,
        }
    }

    const fn window_bits_max(self) -> u32 {
        match self.0 {
            22.. => WINDOW_BITS_MAX,
            21 => 26,
            20 => 25,
            17.. => 23,
            9.. => 22,
            3.. => 21,
            2 => 20,
            _ => 19,
        }
    }
}

/// What the frames of an encoder have in common, and the sizes of the buffers that the caller lends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Settings {
    /// The level of compression.
    pub level: Level,
    /// The base-two logarithm of the window: at least 10, and at most 19 below level 2, 20 at level 2, 21 at levels 3
    /// to 8, 22 at levels 9 to 16, 23 at levels 17 to 19, and 25, 26, and 27 at levels 20, 21, and 22. With
    /// [`long_distance`](Self::long_distance), at most 27 at each level. A match reaches at most this far back. A smaller
    /// window takes less memory in the encoder and in a decoder that streams.
    pub window_bits: u32,
    /// Find repeats of 32 bytes or more in the whole window. Large archives and build outputs have them far apart. Raise
    /// [`window_bits`](Self::window_bits) with it, because the default window of a low level is small.
    pub long_distance: bool,
    /// Each frame ends with the low 32 bits of the XXH64 of its content.
    pub checksum: bool,
}

/// Why an encoder refuses its settings, its buffers, or its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EncodeError {
    /// The window has fewer than 10 bits, or more than the level allows.
    Window,
    /// The lent workspace is shorter than this many words.
    Workspace {
        /// The words that the call requires.
        required: usize,
    },
    /// The output cannot hold the frame or the part. For a trained dictionary, it has fewer than 512 bytes.
    Output,
    /// The input is longer or shorter than the size that the frame declares.
    ContentSize,
    /// The dictionary has a bad header, table, or repeat offset, or it is raw and has fewer than 8 bytes.
    Dictionary,
    /// The samples for a dictionary are too few, or it saves nothing for them.
    Samples,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Window => f.write_str("window below 10 bits or above the limit of its level"),
            Self::Workspace { required } => write!(f, "workspace requires {required} words"),
            Self::Output => f.write_str("output is too short"),
            Self::ContentSize => f.write_str("input differs from the declared content size"),
            Self::Dictionary => f.write_str("dictionary has a bad header, table, or repeat offset"),
            Self::Samples => f.write_str("samples are too few, or a dictionary saves nothing for them"),
        }
    }
}

impl core::error::Error for EncodeError {}

/// The most sequences of a block. A block that needs more ends early, which saves memory on all other data.
const SEQUENCES_MAX: usize = 1 << 14;
/// The bytes of a frame header, a block header, a checksum, and the last store past them.
const OVERHEAD_MAX: usize = 18 + 3 + 4 + 8;
/// The fewest window bits of the format, and the most that libzstd decodes by default.
const WINDOW_BITS_MIN: u32 = 10;
const WINDOW_BITS_MAX: u32 = 27;
/// The fewest bytes of a part of a frame, other than the last part.
const PART_MIN: usize = 2 * BLOCK_MAX;
/// One of so many of the last positions before a part goes in its tables. Twice the bytes at half of the positions take the
/// same time, and save more.
const PART_STRIDE: usize = 2;
/// The last distances at the start of a frame (RFC 8878, section 3.1.1.5).
const OFFSETS: [usize; 3] = [1, 4, 8];
/// A last distance that is not known. It is longer than each window, so no match has it.
const UNKNOWN: usize = u32::MAX as usize;

const fn least(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

const fn most(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

impl Settings {
    /// The settings of `level`: its largest window, and no checksum.
    #[must_use]
    pub const fn new(level: Level) -> Self {
        Self {
            level,
            window_bits: level.window_bits_max(),
            long_distance: false,
            checksum: false,
        }
    }

    const fn window_bits_max(&self) -> u32 {
        if self.long_distance {
            WINDOW_BITS_MAX
        } else {
            self.level.window_bits_max()
        }
    }

    fn check(&self) -> Result<(), EncodeError> {
        let bits = WINDOW_BITS_MIN..=self.window_bits_max();
        bits.contains(&self.window_bits).ok_or(EncodeError::Window)
    }

    /// The words that an encoder needs for [`Encoder::frame`].
    #[must_use]
    pub const fn frame_words(&self) -> usize {
        LINE_WORDS - 1 + self.block_words()
    }

    const fn block_words(&self) -> usize {
        self.ends(0)[2]
    }

    /// The words that an encoder needs for [`Encoder::encode`], which also keeps the window.
    #[must_use]
    pub const fn session_words(&self) -> usize {
        self.words_after(0)
    }

    /// The words of a session after a dictionary of `len` bytes.
    const fn words_after(&self, len: usize) -> usize {
        LINE_WORDS - 1 + self.ends(len)[3]
    }

    /// The ends of the parts of a workspace, in words: the slots, the sequences, and the literals of a block, and then the
    /// window of a session after a dictionary of `len` bytes.
    const fn ends(&self, len: usize) -> [usize; 4] {
        let block = self.block_max(true);
        let slots = Search::new(self.level, self.window() as u64, self.long_distance).words();
        let sequences = slots + 2 * least(block / 4 + 1, SEQUENCES_MAX);
        // Room for one copy past the literals.
        let literals = sequences + block / 4 + 8;
        // The history, the input of a block and one byte more, and a block that waits for output.
        let window = len + self.window() + 2 * block + 1 + OVERHEAD_MAX;
        [slots, sequences, literals, literals + window.div_ceil(4)]
    }

    /// The output that holds each frame of `len` input bytes. Each [`Flush::Sync`] can add 3 bytes.
    #[must_use]
    pub const fn bound(&self, len: usize) -> usize {
        // A full block that is not the last has at least a third of its most bytes, because a match has three bytes or
        // more. The parts of a split block are not longer than the block.
        let blocks = len / (self.block_max(false) / 3) + 1;
        len.saturating_add(3 * blocks + OVERHEAD_MAX)
    }

    /// The parts of a frame of `len` input bytes, for [`Encoder::part`]. With [`checksum`](Self::checksum), the last one
    /// is the check of the whole input.
    #[must_use]
    pub const fn parts(&self, len: usize) -> usize {
        most(len.div_ceil(self.cut(len).0), 1) + self.checksum as usize
    }

    /// The output that holds each part of a frame of `len` input bytes.
    #[must_use]
    pub const fn part_bound(&self, len: usize) -> usize {
        self.bound(least(len, self.cut(len).0))
    }

    /// The bytes of a part of a frame of `len` bytes, and the last bytes of its history that put more positions in the
    /// tables.
    const fn cut(&self, len: usize) -> (usize, usize) {
        let window = self.window();
        let reach = least(least(window, 1 << self.level.window_bits_max()), len);
        let part = most(least(len / 8, window), least(len / 16, 2 * window));
        let part = most(part, most(reach / 4, PART_MIN)).next_multiple_of(BLOCK_MAX);
        // More of these bytes save output, but take time. On average, they fill each slot of the short keys at most once.
        // Trees have a place for each position.
        let [slots, _] = Search::new(self.level, reach as u64, false).slots;
        let full = if slots > 0 { PART_STRIDE * slots } else { reach };
        (part, least(least(reach / 2, part), full))
    }

    /// The bytes of the window. [`Encoder::new`] refuses the bits that this function replaces.
    const fn window(&self) -> usize {
        let max = self.window_bits_max();
        1 << match self.window_bits {
            bits @ WINDOW_BITS_MIN.. if bits < max => bits,
            _ => max,
        }
    }

    /// The most bytes of a block, for a frame with all of its content in the window or not. A block shares the window
    /// with the history that its matches reach, so it takes at most half.
    const fn block_max(&self, whole: bool) -> usize {
        least(self.window() >> !whole as u32, BLOCK_MAX)
    }
}

/// How much work the tables of a block get.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Effort {
    /// The tables of the dictionary, when a short block can take them. A message of 1 KiB then has 1.5% more bytes at most,
    /// for two thirds of the time.
    Reuse,
    /// The usual tables, for many sequences.
    Fast,
    /// The usual tables.
    Quick,
    /// The usual tables, also for a few sequences.
    Good,
    /// The tables that make the block the shortest.
    Best,
}

/// The lent memory that each block uses.
struct Workspace<'w> {
    slots: &'w mut [u32],
    known: Option<Known<'w>>,
    sequences: &'w mut [Sequence],
    literals: &'w mut [u8],
}

impl<'w> Workspace<'w> {
    /// The workspace of a block, and the window of a session. The parts have the ends of [`Settings::ends`].
    fn new(words: &'w mut [u32], ends: [usize; 4], known: Option<Known<'w>>) -> (Self, &'w mut [u8]) {
        let (words, window) = words.split_at_mut(ends[2]);
        let (words, literals) = words.split_at_mut(ends[1]);
        let (slots, sequences) = words.split_at_mut(ends[0]);
        let workspace = Self {
            slots,
            known,
            sequences: sequences.as_chunks_mut().0,
            literals: word_bytes(literals),
        };
        (workspace, word_bytes(window))
    }
}

/// A Zstandard encoder for one frame at a time.
///
/// The caller lends the workspace, and encoding allocates nothing. [`frame`](Self::frame) encodes a whole input in one
/// call and reads it in place. [`encode`](Self::encode) takes the input in pieces, and [`part`](Self::part) lets threads
/// share one frame. A frame of `frame` or `encode` depends only on its content, the settings, the dictionary, the
/// declared size, and the flushes: each split gives the same bytes.
///
/// `D` is the pointer to its [`EncoderDictionary`], for example a reference or an `Arc`. [`new`](Self::new) needs none.
pub struct Encoder<W, D = &'static EncoderDictionary<[u32; 0]>> {
    words: Lines<W>,
    settings: Settings,
    /// The [`ends`](Settings::ends) of the parts of the words.
    ends: [usize; 4],
    dictionary: Option<D>,
    /// The bytes of the dictionary, which are before the input in the window.
    start: usize,
    coder: Coder,
    session: Session,
}

/// The open frame of [`Encoder::encode`].
struct Session {
    /// The size of the content that the caller declares.
    content: Option<u64>,
    /// The input that the calls read.
    read: u64,
    /// The input in the window that waits for a block. The history is before it.
    waiting: Range<usize>,
    /// The encoded bytes in the window that wait for output.
    pending: Range<usize>,
    /// The frame has its header, and has its last block.
    started: bool,
    ended: bool,
}

impl Session {
    /// A session whose input starts at `start` in the window, after the dictionary.
    const fn new(content: Option<u64>, start: usize) -> Self {
        Self {
            content,
            read: 0,
            waiting: start..start,
            pending: 0..0,
            started: false,
            ended: false,
        }
    }
}

impl<W, D> fmt::Debug for Encoder<W, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl<W: AsMut<[u32]>> Encoder<W> {
    /// An encoder that works in `words`: [`Settings::frame_words`], or [`Settings::session_words`] for
    /// [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// The level does not allow the window, or `words` is shorter than [`Settings::frame_words`].
    pub fn new(settings: Settings, words: W) -> Result<Self, EncodeError> {
        settings.check()?;
        Self::build(settings, None, 0, settings.frame_words(), words)
    }

    /// Encodes one part of the frame of `input`, and gives its length. The frame is its parts in order, from 0 to
    /// [`Settings::parts`]. A part depends only on `input`, `index`, and the settings. So threads that each have an
    /// encoder can take the parts in any order. A part after the last one is empty. An open frame of
    /// [`encode`](Self::encode) ends without its last bytes.
    ///
    /// # Errors
    ///
    /// `output` is shorter than the part. [`Settings::part_bound`] gives a length that always holds it.
    pub fn part(&mut self, input: &[u8], index: usize, output: &mut [u8]) -> Result<usize, EncodeError> {
        let settings = Settings {
            checksum: false,
            ..self.settings
        };
        if index < settings.parts(input.len()) {
            self.reset(None);
            let (part, near) = settings.cut(input.len());
            let start = index * part;
            let end = input.len().min(start + part);
            return self.blocks(&settings, input, start..end, near, output);
        }
        if index >= self.settings.parts(input.len()) {
            return Ok(0);
        }
        let check = output.get_mut(..4).ok_or(EncodeError::Output)?;
        check.copy_from_slice(&Xxh64::hash(input).to_le_bytes()[..4]);
        Ok(4)
    }
}

impl<W: AsMut<[u32]>, D: Deref<Target = EncoderDictionary<B>>, B: AsRef<[u32]>> Encoder<W, D> {
    /// An encoder that works in `words`, which has [`EncoderDictionary::encoder_words`]. Its frames have the settings of
    /// `dictionary`, and their decoder needs the same dictionary. Each frame copies its input into the window.
    ///
    /// # Errors
    ///
    /// `words` is too short.
    pub fn with_dictionary(dictionary: D, words: W) -> Result<Self, EncodeError> {
        let Parts { settings, len, .. } = dictionary.parts;
        let required = dictionary.encoder_words();
        Self::build(settings, Some(dictionary), len, required, words)
    }

    fn build(
        settings: Settings,
        dictionary: Option<D>,
        start: usize,
        required: usize,
        mut words: W,
    ) -> Result<Self, EncodeError> {
        if words.as_mut().len() < required {
            return Err(EncodeError::Workspace { required });
        }
        Ok(Self {
            words: Lines::new(words),
            settings,
            ends: settings.ends(start),
            dictionary,
            start,
            coder: Coder::new(),
            session: Session::new(None, start),
        })
    }

    /// Encodes `input` as one frame that declares its size, and gives the length of the frame. An open frame of
    /// [`encode`](Self::encode) ends without its last bytes.
    ///
    /// # Errors
    ///
    /// `output` is shorter than the frame. [`Settings::bound`] gives a length that always holds it.
    pub fn frame(&mut self, input: &[u8], output: &mut [u8]) -> Result<usize, EncodeError> {
        let content = Some(input.len() as u64);
        self.reset(content);
        if self.dictionary.is_some() {
            let progress = self.encode(input, output, Flush::Finish)?;
            let done = progress.status == Status::Done;
            return done.then_some(progress.written).ok_or(EncodeError::Output);
        }
        self.blocks(&{ self.settings }, input, 0..input.len(), 0, output)
    }

    /// Encodes `part`, a range of `input`, with the frame header at the start of `input`. Its history is the window before
    /// it, whose last `near` bytes put more positions in the tables.
    fn blocks(
        &mut self,
        settings: &Settings,
        input: &[u8],
        part: Range<usize>,
        near: usize,
        output: &mut [u8],
    ) -> Result<usize, EncodeError> {
        let (mut workspace, _) = Workspace::new(self.words.as_mut(), self.ends, None);
        let reach = part.start.min(settings.window());
        let data = &input[part.start - reach..part.end];
        let block_max = settings.block_max(input.len() <= settings.window());
        let first = &data[reach..data.len().min(reach + block_max)];
        self.coder
            .start(settings, None, data.len() as u64, workspace.slots, first);
        let mut at = 0;
        if part.start == 0 {
            at = frame_header(&self.settings, 0, Some(input.len() as u64), output);
        } else {
            self.coder
                .resume(settings, workspace.slots, &data[..reach], reach.min(near));
        }
        let mut from = reach;
        loop {
            let to = data.len().min(from + block_max);
            let block = (&data[..to], from, part.end == input.len() && to == data.len());
            let (read, end) = self.coder.block(settings, &mut workspace, block, output, at);
            if end > output.len() {
                return Err(EncodeError::Output);
            }
            (from, at) = (from + read, end);
            if from == data.len() {
                return Ok(at);
            }
        }
    }

    /// Starts another frame, which declares `content_bytes` as its size. Without it, a frame of more than one block
    /// declares no size. An open frame ends without its last bytes.
    pub const fn reset(&mut self, content_bytes: Option<u64>) {
        self.session = Session::new(content_bytes, self.start);
    }

    /// Encodes the next `input` of a frame into `output`. `flush` tells what the input ends with.
    ///
    /// A call that gives [`Status::Input`] read all of its input. With [`Flush::Sync`], the output then holds all of
    /// the input so far. A call that gives [`Status::Output`] filled the output: call again with more output, the
    /// unread input, and the same flush. After [`Status::Done`], [`reset`](Self::reset) starts another frame.
    ///
    /// # Errors
    ///
    /// The workspace is shorter than [`Settings::session_words`], or the input differs from the declared size. The
    /// call reads and writes nothing.
    pub fn encode(&mut self, input: &[u8], output: &mut [u8], flush: Flush) -> Result<Progress, EncodeError> {
        let required = LINE_WORDS - 1 + self.ends[3];
        let gap = self.words.gap;
        let words = self.words.as_mut().get_mut(..required - gap);
        let words = words.ok_or(EncodeError::Workspace { required })?;
        let s = &mut self.session;
        let dictionary = self.dictionary.as_deref().map(EncoderDictionary::lend);
        if let Some(lent) = dictionary
            && self.coder.behind == 0
            && !s.started
            && s.waiting.is_empty()
        {
            // This is the first frame, or the one before it moved its window over the content.
            words[self.ends[2]..][..lent.content.len()].copy_from_slice(lent.content);
        }
        let known = dictionary.map(|lent| lent.known);
        let (mut workspace, window) = Workspace::new(words, self.ends, known);
        let total = s.read.saturating_add(input.len() as u64);
        let finish = flush == Flush::Finish;
        if !s.ended
            && s.content
                .is_some_and(|content| total > content || finish && total < content)
        {
            return Err(EncodeError::ContentSize);
        }
        let (mut read, mut written) = (0, 0);
        let status = loop {
            let n = s.pending.len().min(output.len() - written);
            let from = s.pending.start;
            output[written..written + n].copy_from_slice(&window[from..from + n]);
            written += n;
            s.pending.start += n;
            if !s.pending.is_empty() {
                break Status::Output;
            }
            if s.ended {
                break Status::Done;
            }
            // Only one byte after a full block shows that the block is not the last.
            let whole = s
                .content
                .is_some_and(|content| content <= 1 << self.settings.window_bits);
            let block_max = self.settings.block_max(whole);
            let n = (block_max + 1 - s.waiting.len()).min(input.len() - read);
            if window.len() - s.waiting.end < n {
                s.waiting = self.coder.slide(&self.settings, workspace.slots, window, &s.waiting);
            }
            window[s.waiting.end..s.waiting.end + n].copy_from_slice(&input[read..read + n]);
            s.waiting.end += n;
            s.read += n as u64;
            read += n;
            let end = finish && s.waiting.len() <= block_max;
            if s.waiting.len() <= block_max && (flush == Flush::None || !end && s.waiting.is_empty()) {
                break Status::Input;
            }
            let direct = output.len() - written >= block_max + OVERHEAD_MAX;
            if !direct && window.len() - s.waiting.end < block_max + OVERHEAD_MAX {
                s.waiting = self.coder.slide(&self.settings, workspace.slots, window, &s.waiting);
            }
            let to = s.waiting.end.min(s.waiting.start + block_max);
            let (data, tail) = window.split_at_mut(s.waiting.end);
            let out = if direct { &mut output[written..] } else { tail };
            let mut at = 0;
            if !s.started {
                s.started = true;
                if end {
                    s.content = Some(s.read);
                }
                let len = s.content.unwrap_or(u64::MAX);
                let first = &data[s.waiting.start..to];
                self.coder
                    .start(&self.settings, dictionary, len, workspace.slots, first);
                let id = dictionary.map_or(0, |lent| lent.parts.id);
                at = frame_header(&self.settings, id, s.content, out);
            }
            let block = (&data[..to], s.waiting.start, end);
            let (n, at) = self.coder.block(&self.settings, &mut workspace, block, out, at);
            assert!(at <= out.len(), "the room of a block holds it");
            s.waiting.start += n;
            s.ended = end && s.waiting.is_empty();
            if direct {
                written += at;
            } else {
                s.pending = s.waiting.end..s.waiting.end + at;
            }
        };
        Ok(Progress { read, written, status })
    }
}

/// The state of a frame.
struct Coder {
    literals: Literals,
    sequences: Sequences,
    search: Search,
    /// The last three distances.
    offsets: [usize; 3],
    /// The bytes before the next block that a match can reach. The slots count from the first of them.
    reach: usize,
    /// The bytes of the dictionary at their start.
    behind: usize,
    hash: Xxh64Hasher,
}

impl Coder {
    fn new() -> Self {
        Self {
            literals: Literals::EMPTY,
            sequences: Sequences::EMPTY,
            search: Search::NONE,
            offsets: OFFSETS,
            reach: 0,
            behind: 0,
            hash: Xxh64Hasher::new(),
        }
    }

    /// Starts a frame, or a part of one, of `len` bytes with its history, whose `first` block the caller has.
    fn start(&mut self, settings: &Settings, dictionary: Option<Lent<'_>>, len: u64, slots: &mut [u32], first: &[u8]) {
        self.literals.forget();
        self.sequences.forget();
        let reach = len.min(settings.window() as u64);
        let known = dictionary.map(|lent| lent.known);
        let search = (settings.level, reach, settings.long_distance);
        self.search.restart(self.reach, search, known, slots, first);
        self.offsets = OFFSETS;
        self.behind = 0;
        self.hash = Xxh64Hasher::new();
        if let Some(Lent { parts, .. }) = dictionary {
            (self.offsets, self.behind) = (parts.offsets, parts.len);
            if parts.id > 0 {
                self.literals.tree.clone_from(&parts.tree);
                self.sequences.clone_from(&parts.sequences);
            }
        }
        self.reach = self.behind;
    }

    /// Continues a frame after `history`, whose last `near` bytes put more positions in the tables.
    fn resume(&mut self, settings: &Settings, slots: &mut [u32], history: &[u8], near: usize) {
        self.offsets = [UNKNOWN; 3];
        self.reach = history.len();
        // The entries of a long history count from a position in it.
        self.shorten(settings, slots, 0);
        self.search.learn(slots, history, history.len() - near, PART_STRIDE);
    }

    /// Encodes one block at `at`: the bytes of `data` from `from` on, which `end` the frame or not. The history is
    /// before them. Gives the bytes that the block takes, and the position after it, which is past `out` when the
    /// block does not fit.
    fn block(
        &mut self,
        settings: &Settings,
        workspace: &mut Workspace<'_>,
        (data, from, end): (&[u8], usize, bool),
        out: &mut [u8],
        at: usize,
    ) -> (usize, usize) {
        let waiting = &data[from..];
        // The header of the last part of the block is before `start`.
        let mut start = at + 3;
        // A decoder of libzstd before 1.4.4 refuses a first block of one repeated byte, so that block is never first.
        let run = self.reach > self.behind && waiting.len() > 1 && waiting[1..] == waiting[..waiting.len() - 1];
        self.shorten(settings, workspace.slots, waiting.len());
        let (kind, read, size, mut next) = if run {
            store(out, start, u64::from(waiting[0]));
            (1, waiting.len(), waiting.len(), start + 1)
        } else {
            let mut parsed = Store::new(workspace.sequences, workspace.literals);
            let offsets = self.offsets;
            let data = &data[from - self.reach..];
            // For numbers, a short match from far away takes more bits than its literals.
            let numbers = numbers(waiting);
            self.search.far = if numbers { 1 << 8 } else { 1 << 16 };
            let search = self.search;
            let known = workspace.known.filter(|_| self.behind > 0);
            let read = search.run(workspace.slots, known, data, self.reach, &mut self.offsets, &mut parsed);
            let (mut sequences, mut literals) = parsed.parts(&waiting[..read]);
            let first = self.reach == self.behind;
            let effort = match settings.level.0 {
                13.. => Effort::Best,
                4.. => Effort::Good,
                _ if first && self.behind > 0 => Effort::Reuse,
                0.. => Effort::Quick,
                _ => Effort::Fast,
            };
            // The low levels do not split the only block of a frame.
            let whole = first && end && effort < Effort::Good && read == waiting.len();
            // A step of the split is an equal share of the sequences: one share for each 16 KiB of the block, or 32 KiB at a
            // low level. Tables of their own do not pay for fewer than 128 sequences.
            let share = if effort < Effort::Good { 1 << 15 } else { 1 << 14 };
            let step = sequences.len().div_ceil(read.div_ceil(share).max(1)).max(128);
            let mut ahead = None;
            // A block that saves less than 1/64 goes out as it is, so its other form gets no more room than that.
            let room = out.len().min(at + read - (read >> 6));
            // Codes take time here and in the decoder, so a negative level gives them only to numbers and text.
            let plain = settings.level.0 < 0 && !numbers && !text(literals);
            let next = loop {
                // Too many literals without codes make the block a raw one.
                if plain && start + literals.len() > room {
                    break room + 1;
                }
                let out = &mut out[..room];
                let (count, filled, counts) = if whole || settings.level.0 < 0 {
                    let coded = if plain { &[] } else { literals };
                    (sequences.len(), literals.len(), Counts::of(sequences, coded))
                } else {
                    first_part(sequences, literals, step, &mut ahead)
                };
                let next = if plain {
                    raw(literals, out, start)
                } else {
                    let literals = &literals[..filled];
                    self.literals.write(literals, &counts.literals, effort, out, start)
                };
                let part = &sequences[..count];
                let next = self.sequences.write(part, &counts.codes, effort, out, next);
                if count == sequences.len() {
                    break next;
                }
                block_header(out, start, 2, next - start, false);
                (sequences, literals) = (&sequences[count..], &literals[filled..]);
                start = next + 3;
            };
            if next <= room {
                (2, read, next - start, next)
            } else {
                start = at + 3;
                // The decoder gets no table and no distance of these sequences.
                self.literals.forget();
                self.sequences.forget();
                self.offsets = offsets;
                if let Some(out) = out.get_mut(start..start + read) {
                    out.copy_from_slice(&waiting[..read]);
                }
                (0, read, read, start + read)
            }
        };
        let last = end && read == waiting.len();
        block_header(out, start, kind, size, last);
        self.reach += read;
        if settings.checksum {
            self.hash.write(&waiting[..read]);
            if last {
                store(out, next, self.hash.finish() & u64::from(u32::MAX));
                next += 4;
            }
        }
        (read, next)
    }

    /// Drops the history that a match of the next `len` bytes cannot reach.
    fn shorten(&mut self, settings: &Settings, slots: &mut [u32], len: usize) {
        let window = settings.window();
        if self.behind > 0 {
            // A frame reaches the dictionary until it is longer than the window (RFC 8878, section 5).
            if self.reach - self.behind + len <= least(window, REACH_MAX) {
                return;
            }
            self.search.advance(slots, self.behind, self.behind);
            self.reach -= self.behind;
            self.behind = 0;
        }
        self.reach -= self.search.shorten(slots, window, self.reach + len);
    }

    /// Moves the history of the next block and the `waiting` input to the start of the window, and gives the new place
    /// of the input.
    fn slide(
        &mut self,
        settings: &Settings,
        slots: &mut [u32],
        window: &mut [u8],
        waiting: &Range<usize>,
    ) -> Range<usize> {
        self.shorten(settings, slots, waiting.len().min(settings.block_max(false)));
        window.copy_within(waiting.start - self.reach..waiting.end, 0);
        self.reach..self.reach + waiting.len()
    }
}

/// Writes the header of a frame at the start of `out`, and gives the position after it.
fn frame_header(settings: &Settings, id: u32, content: Option<u64>, out: &mut [u8]) -> usize {
    // A frame with all of its content in the window declares no window (RFC 8878, section 3.1.1.1).
    let single = content.is_some_and(|content| content <= 1 << settings.window_bits);
    let (flag, field, bytes) = match content {
        Some(content @ 0x100..0x1_0100) => (1, content - 0x100, 2),
        Some(content @ 0x1_0100..0x1_0000_0000) => (2, content, 4),
        Some(content @ 0x1_0000_0000..) => (3, content, 8),
        Some(content) if single => (0, content, 1),
        _ => (0, 0, 0),
    };
    let (id_flag, id_bytes) = match id {
        0 => (0, 0),
        1..0x100 => (1, 1),
        0x100..0x1_0000 => (2, 2),
        _ => (3, 4),
    };
    let descriptor = flag << 6 | u64::from(single) << 5 | u64::from(settings.checksum) << 2 | id_flag;
    store(
        out,
        0,
        MAGIC | descriptor << 32 | u64::from(settings.window_bits - 10) << 43,
    );
    let at = if single { 5 } else { 6 };
    store(out, at, u64::from(id));
    store(out, at + id_bytes, field);
    at + id_bytes + bytes
}

/// Writes the header of a block in the three bytes before `start`: its kind, its size, and if it is the last one.
fn block_header(out: &mut [u8], start: usize, kind: u64, size: usize, last: bool) {
    let header = u64::from(last) | kind << 1 | (size as u64) << 3;
    if let Some(out) = out.get_mut(start - 3..start) {
        out.copy_from_slice(&header.to_le_bytes()[..3]);
    }
}
