//! One frame in three stages, so that a caller can decode its blocks on several threads.
//!
//! Stage 1, [`Frame::plan`], reads the block headers and the table descriptions in order. Stage 2, [`Job::decode`],
//! decodes the literals and the sequences of one block into the workspace of its job, on any thread. Stage 3,
//! [`Frame::execute`], runs the copies in order. No stage starts a thread or allocates.
//!
//! The one-thread decoder gives the result of each frame that the stages do not complete: [`Frame::finish`] calls
//! it for a refusal, a skippable frame, a formatted dictionary, and a workspace that is too small. So each frame
//! gives the bytes, the error kind, and the offset of [`Decoder::decode`].

use core::fmt;
use core::hash::Hasher as _;
use core::sync::atomic::{AtomicU64, Ordering};

use rscrypto::{FastHash, Xxh64, Xxh64Hasher};

use super::super::entropy::{Fse, Reverse, choose_pairs};
use super::super::{
    Block as Header, Decoder, Dictionary, Error, ErrorKind, FrameHeader, Limits, Work, byte, le, padded, take,
};
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
use super::{Exit, kernel};
use super::{
    Fast, LL, LL_CODES, Literals, ML, ML_CODES, OF, OF_CODES, Output, Result, Room, SHORT_SHARE, Tables, WILD, exact,
    repeat, wild,
};
use crate::stream::{Progress, Status};

/// The next identity. Each frame and each table description of each frame takes one. So a worker never takes the
/// tables of another frame for those of its block, and a frame runs no job of another frame. Zero is the identity
/// of no frame and of no description.
static IDENTITIES: AtomicU64 = AtomicU64::new(1);

fn identity() -> u64 {
    IDENTITIES.fetch_add(1, Ordering::Relaxed)
}

/// One sequence of a block between stage 2 and stage 3: its literals, its match length, and its distance.
/// A caller lends a slice of them to each [`Job`].
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct Sequence {
    literals: u32,
    length: u32,
    /// The match distance, or a [`SYMBOL`] for a repeat offset from before the block.
    distance: u32,
}

/// Stage 2 does not know the three repeat offsets at the start of its block, because stage 3 of the block before
/// it gives them. It decodes with a symbol for each one: `SYMBOL`, plus the number of the offset in bits 24 and
/// 25, plus `LESS_MAX`. The repeat rule of RFC 8878 can take one from a repeat offset, so the symbol less `k` is
/// that offset less `k`. A block has fewer than `LESS_MAX` sequences. Stage 3 gives each symbol its distance.
const SYMBOL: usize = 1 << 31;
pub(super) const LESS_MAX: usize = 1 << 23;
const SYMBOLS: [usize; 3] = [
    SYMBOL + LESS_MAX,
    SYMBOL + (1 << 24) + LESS_MAX,
    SYMBOL + (2 << 24) + LESS_MAX,
];

/// What stage 2 measures on the sequences of a block for the copy kernel of stage 3: the output and the literals
/// of the sequences, and their largest distance that is not a symbol. Stage 3 gives the kernel the two totals as
/// the positions after the sequences.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    pub(super) output: usize,
    pub(super) literals: usize,
    pub(super) reach: usize,
}

#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
fn measure(sequences: &[Sequence]) -> Result<Bounds> {
    // A symbol is negative as a signed value, so the largest signed value is the largest distance.
    let (mut literals, mut matches, mut reach) = (0, 0, 0);
    for sequence in sequences {
        literals += u64::from(sequence.literals);
        matches += u64::from(sequence.length);
        reach = reach.max(sequence.distance.cast_signed());
    }
    Ok(Bounds {
        output: usize::try_from(literals + matches).map_err(|_| ErrorKind::Data)?,
        literals: usize::try_from(literals).map_err(|_| ErrorKind::Data)?,
        reach: usize::try_from(reach).map_err(|_| ErrorKind::Data)?,
    })
}

/// The distance of a symbol, from the repeat offsets at the start of its block. A distance of zero is an error of
/// the stream, as in [`repeat`].
#[cold]
fn resolve(entry: &[usize; 3], symbol: usize) -> Result<usize> {
    let field = symbol - SYMBOL;
    LESS_MAX
        .checked_sub(field & ((1 << 24) - 1))
        .and_then(|less| entry.get(field >> 24)?.checked_sub(less))
        .filter(|&distance| distance != 0)
        .ok_or(ErrorKind::Data)
}

/// The Huffman tree of a block: the literals section that describes it, and whether that block built the two-symbol
/// table.
#[derive(Clone, Copy, Debug)]
struct Tree<'a> {
    section: &'a [u8],
    double: bool,
}

/// The source of one sequence table of a block.
#[derive(Clone, Copy, Debug)]
enum Source<'a> {
    /// No block of the frame gave the table yet.
    None,
    /// The table of RFC 8878.
    Standard,
    /// One code for each sequence.
    One(u8),
    /// The normalized counts start this slice.
    Described(&'a [u8]),
}

/// What stage 1 reads of one block.
#[derive(Clone, Copy, Debug)]
struct Plan<'a> {
    /// The identity of the frame, and the position of the block in it.
    frame: u64,
    index: u64,
    kind: u8,
    /// The decoded size of a block of one repeated byte.
    size: usize,
    body: &'a [u8],
    last: bool,
    /// The largest block of the frame.
    maximum: usize,
    /// The tree of a block that describes none, with its identity.
    tree: Option<Tree<'a>>,
    tree_id: u64,
    /// The literal length, offset, and match length tables, with their identities.
    tables: [Source<'a>; 3],
    table_ids: [u64; 3],
    /// The sequences of the block.
    count: usize,
    /// The offset in the body of the byte with the modes of the three tables.
    modes: usize,
}

impl Plan<'_> {
    const EMPTY: Self = Self {
        frame: 0,
        index: 0,
        kind: 0,
        size: 0,
        body: &[],
        last: false,
        maximum: 0,
        tree: None,
        tree_id: 0,
        tables: [Source::None; 3],
        table_ids: [0; 3],
        count: 0,
        modes: 0,
    };
}

/// Where stage 2 leaves the literals of a block.
#[derive(Clone, Copy, Debug)]
enum Stored {
    /// One repeated byte.
    Run { value: u8, len: usize },
    /// The first bytes of the workspace of the job.
    Workspace { end: usize },
    /// Bytes of the block, from `at`.
    Block { at: usize, end: usize },
}

/// What stage 2 gives stage 3.
#[derive(Clone, Copy, Debug)]
struct Decoded {
    literals: Stored,
    /// The work that the one-thread decoder charges for the literals and the tables of the block.
    work: u64,
    /// The offset table gives short distances often enough for the straight copy.
    straight: bool,
    /// The repeat offsets after the block: distances and symbols.
    repeats: [usize; 3],
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    totals: Bounds,
}

#[derive(Clone, Copy, Debug)]
enum State {
    Idle,
    Planned,
    Decoded(Decoded),
    Refused,
}

/// One block between the stages, with the workspace that the caller lends it.
///
/// [`FrameHeader::literal_bytes_max`] and [`FrameHeader::sequences_max`] give the workspace that holds each block
/// of a frame. With less, a block that needs more sends its frame to the one-thread decoder.
pub struct Job<'a> {
    literals: &'a mut [u8],
    sequences: &'a mut [Sequence],
    plan: Plan<'a>,
    state: State,
}

impl fmt::Debug for Job<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("block", &self.plan.index)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// The entropy tables of one thread for stage 2. A thread keeps its worker across blocks and frames.
pub struct Worker {
    decoder: Decoder,
    /// The identities of the tree and of the three sequence tables that the worker holds.
    held: [u64; 4],
}

impl fmt::Debug for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Worker")
            .field("held", &self.held)
            .finish_non_exhaustive()
    }
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    /// A worker with no table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            held: [0; 4],
        }
    }
}

impl<'a> Job<'a> {
    /// A job with its workspace: room for the literals and for the sequences of one block.
    #[must_use]
    pub const fn new(literals: &'a mut [u8], sequences: &'a mut [Sequence]) -> Self {
        Self {
            literals,
            sequences,
            plan: Plan::EMPTY,
            state: State::Idle,
        }
    }

    /// Stage 2: decodes the literals and the sequences of the planned block into the workspace, on any thread.
    /// A refusal stays in the job, and [`Frame::execute`] reads it.
    pub fn decode(&mut self, worker: &mut Worker) {
        if !matches!(self.state, State::Planned) || self.plan.kind != 2 {
            return;
        }
        self.state = match self.streams(worker) {
            Ok(decoded) => State::Decoded(decoded),
            Err(_) => State::Refused,
        };
    }

    fn streams(&mut self, worker: &mut Worker) -> Result<Decoded> {
        let plan = self.plan;
        let tables = &mut worker.decoder.tables;
        let held = &mut worker.held;
        // The work of a table that an earlier block described is not the work of this block.
        let mut spare = Work(u64::MAX);
        let kind = plan.body.first().ok_or(ErrorKind::Data)? & 3;
        // Zero is the identity of no description, and also what a worker with no table holds. A block that repeats
        // a tree or a table that no block described needs the refusal of the match below.
        if kind == 3 && (plan.tree_id == 0 || held[0] != plan.tree_id) {
            let tree = plan.tree.ok_or(ErrorKind::Data)?;
            held[0] = 0;
            tables.huff.load(&mut { tree.section }, &mut spare, tree.double)?;
            held[0] = plan.tree_id;
        }
        if kind == 2 {
            held[0] = 0;
        }
        let mut work = Work(u64::MAX);
        let mut input = plan.body;
        let workspace = self.literals.as_ptr();
        let literals = match tables.literals(&mut input, self.literals, plan.maximum, &mut work)? {
            Literals::Run { value, left } => Stored::Run { value, len: left },
            Literals::Bytes { src, end, .. } if core::ptr::eq(src.as_ptr(), workspace) => Stored::Workspace { end },
            Literals::Bytes { src, end, .. } => Stored::Block {
                at: src.as_ptr().addr() - plan.body.as_ptr().addr(),
                end,
            },
        };
        if kind == 2 {
            held[0] = plan.tree_id;
        }
        let mut straight = false;
        let mut repeats = SYMBOLS;
        if plan.count != 0 {
            // Stage 1 read the count of the sequences. The byte with the modes follows it.
            let mut input = plan.body.get(plan.modes..).ok_or(ErrorKind::Data)?;
            let mode = byte(&mut input)?;
            let modes = [mode >> 6, (mode >> 4) & 3, (mode >> 2) & 3];
            Self::table(
                &mut tables.ll,
                &LL,
                &LL_CODES,
                modes[0],
                &mut input,
                &mut work,
                &plan,
                0,
                held,
            )?;
            Self::table(
                &mut tables.of,
                &OF,
                &OF_CODES,
                modes[1],
                &mut input,
                &mut work,
                &plan,
                1,
                held,
            )?;
            Self::table(
                &mut tables.ml,
                &ML,
                &ML_CODES,
                modes[2],
                &mut input,
                &mut work,
                &plan,
                2,
                held,
            )?;
            straight = tables.of.short_share() >= SHORT_SHARE;
            // An offset code of 31 gives a distance that a symbol could also be. The one-thread decoder takes it.
            let cells = tables.of.cells.get(..1 << tables.of.log).ok_or(ErrorKind::Data)?;
            if cells.iter().any(|cell| cell.extra() > 30) {
                return Err(ErrorKind::Data);
            }
            let room = self.sequences.len();
            let out = self
                .sequences
                .get_mut(..plan.count)
                .ok_or(ErrorKind::Workspace { required: room })?;
            // The stream ends the block, and a kernel can read the block bytes before it.
            sequences(tables, (plan.body, plan.body.len() - input.len()), out, &mut repeats)?;
        }
        Ok(Decoded {
            literals,
            work: u64::MAX - work.0,
            straight,
            repeats,
            #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
            totals: measure(self.sequences.get(..plan.count).unwrap_or_default())?,
        })
    }

    /// Gives a worker the table `which` of the block: the table that the block describes, or the table of an
    /// earlier block, which the worker builds again if it holds another one.
    #[expect(
        clippy::too_many_arguments,
        reason = "one call for each of three tables of different sizes"
    )]
    fn table<const N: usize, const D: usize>(
        table: &mut Fse<N>,
        standard: &Fse<D>,
        codes: &super::super::entropy::Codes,
        mode: u8,
        input: &mut &[u8],
        work: &mut Work,
        plan: &Plan<'_>,
        which: usize,
        held: &mut [u64; 4],
    ) -> Result<()> {
        let id = plan.table_ids[which];
        if mode != 3 {
            held[which + 1] = 0;
            table.select(mode, input, standard, codes, work)?;
            held[which + 1] = id;
        } else if id == 0 || held[which + 1] != id {
            held[which + 1] = 0;
            let mut spare = Work(u64::MAX);
            match plan.tables[which] {
                Source::None => return Err(ErrorKind::Data),
                Source::Standard => table.select(0, &mut &[][..], standard, codes, &mut spare)?,
                Source::One(code) => table.select(1, &mut &[code][..], standard, codes, &mut spare)?,
                Source::Described(mut counts) => table.select(2, &mut counts, standard, codes, &mut spare)?,
            }
            held[which + 1] = id;
        }
        Ok(())
    }
}

/// Decodes each sequence of a stream into `out`, as the one-thread decoder reads them, without a copy. `repeats`
/// starts as the symbols of the repeat offsets and ends as the repeat offsets after the block.
fn sequences(
    tables: &Tables,
    (block, start): (&[u8], usize),
    out: &mut [Sequence],
    repeats: &mut [usize; 3],
) -> Result<()> {
    let mut bits = Reverse::new(&block[start..])?;
    let mut ls = bits.read(tables.ll.log) as usize;
    let mut os = bits.read(tables.of.log) as usize;
    let mut ms = bits.read(tables.ml.log) as usize;
    bits.reload();
    let mut left = out.len();
    #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
    {
        let mut states = [ls, ms, os];
        let stream = (&mut bits, block, start);
        if matches!(
            kernel::decode(stream, tables, &mut states, repeats, out, &mut left),
            Exit::Corrupt
        ) {
            return Err(ErrorKind::Data);
        }
        [ls, ms, os] = states;
    }
    let decoded = out.len() - left;
    for sequence in &mut out[decoded..] {
        left -= 1;
        let ll = tables.ll.cell(ls);
        let of = tables.of.cell(os);
        let ml = tables.ml.cell(ms);
        // Each base leaves room for its extra bits below 2^32.
        let value = of.base().wrapping_add(bits.read(of.extra())) as usize;
        let length = ml.base().wrapping_add(bits.read(ml.extra()));
        // After a reload, the fields and three states of a sequence fit 57 bits unless the extra bits exceed 31.
        if u32::from(of.extra()) + u32::from(ml.extra()) + u32::from(ll.extra()) > 31 {
            bits.reload();
        }
        let literals = ll.base().wrapping_add(bits.read(ll.extra()));
        if left != 0 {
            ls = ll.state(&mut bits);
            ms = ml.state(&mut bits);
            os = of.state(&mut bits);
            bits.reload();
        }
        if bits.overflow() {
            return Err(ErrorKind::Data);
        }
        #[expect(clippy::cast_possible_truncation, reason = "a distance and a symbol are below 2^32")]
        let distance = repeat(repeats, value, literals as usize)? as u32;
        *sequence = Sequence {
            literals,
            length,
            distance,
        };
    }
    if bits.finished() { Ok(()) } else { Err(ErrorKind::Data) }
}

/// The copy kernel on the sequences that stage 3 has left of a block, with the bounds that stage 2 measured.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
#[expect(
    unsafe_code,
    reason = "stage 2 measures the sequences of a job, and only stage 2 writes them"
)]
fn measured<const STRAIGHT: bool>(
    cursor: &mut wild::Cursor<'_>,
    sequences: &[Sequence],
    entry: &[usize; 3],
    window: usize,
    bounds: &Bounds,
) -> (usize, Exit) {
    // SAFETY: `Job::streams` took the totals of `bounds` from each sequence of the block. `Frame::copies` added
    // them to the positions at the start of the block, and runs the sequences in order, so `bounds` holds the
    // positions after `sequences`. Each distance of the block is at most `reach`.
    unsafe { kernel::copies::<STRAIGHT>(cursor, sequences, entry, window, bounds) }
}

/// The checksum of staged frames on the threads that the caller chooses.
#[expect(
    unsafe_code,
    reason = "a thread reads the output that stage 3 has left, while `busy` gives it the state"
)]
mod check {
    use core::cell::UnsafeCell;
    use core::hash::Hasher as _;
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
    use core::{fmt, hint, ptr, slice};

    use rscrypto::{FastHash, Xxh64, Xxh64Hasher};

    use super::super::Room;
    use super::{Dictionary, Frame, Limits};

    /// The checksum of staged frames on the threads that the caller chooses.
    ///
    /// Stage 3 computes the checksum of a frame on the thread of the copies. A caller with a thread to spare
    /// decodes the frame in [`frame`](Self::frame). Then each call of [`hash`](Self::hash), on any thread, hashes
    /// output that stage 3 has left, and [`Frame::finish`] hashes only the rest. One value serves one frame at a
    /// time, and a thread pool keeps one for its frames.
    pub struct Check {
        /// A thread reads or changes `state`.
        busy: AtomicBool,
        /// The address of the output of the frame, and the output position that stage 3 writes no byte before.
        root: AtomicPtr<u8>,
        done: AtomicUsize,
        /// The output bytes in the hash of `state`. Only the thread that set `busy` stores it.
        hashed: AtomicUsize,
        state: UnsafeCell<State>,
    }

    struct State {
        /// A frame is in `frame`.
        attached: bool,
        hash: Option<Xxh64Hasher>,
    }

    // SAFETY: `busy` gives the state to one thread at a time.
    unsafe impl Sync for Check {}

    impl fmt::Debug for Check {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Check")
                .field("done", &self.done)
                .finish_non_exhaustive()
        }
    }

    impl Default for Check {
        fn default() -> Self {
            Self::new()
        }
    }

    /// The state of a check, for the thread that set `busy`.
    struct Held<'c>(&'c Check);

    impl Held<'_> {
        fn state(&mut self) -> &mut State {
            // SAFETY: this thread set `busy`, and it clears it when this value drops.
            unsafe { &mut *self.0.state.get() }
        }

        /// No frame has output for a reader.
        fn clear(&mut self) {
            self.0.done.store(0, Ordering::Release);
            self.0.hashed.store(0, Ordering::Relaxed);
            self.state().hash = None;
        }
    }

    impl Drop for Held<'_> {
        fn drop(&mut self) {
            self.0.busy.store(false, Ordering::Release);
        }
    }

    /// Ends the frame of a check when `Check::frame` returns or unwinds.
    struct Attached<'c>(&'c Check);

    impl Drop for Attached<'_> {
        fn drop(&mut self) {
            let mut held = self.0.hold();
            held.clear();
            held.state().attached = false;
        }
    }

    impl Check {
        /// A check with no frame.
        #[must_use]
        pub const fn new() -> Self {
            Self {
                busy: AtomicBool::new(false),
                root: AtomicPtr::new(ptr::null_mut()),
                done: AtomicUsize::new(0),
                hashed: AtomicUsize::new(0),
                state: UnsafeCell::new(State {
                    attached: false,
                    hash: None,
                }),
            }
        }

        fn take(&self) -> Option<Held<'_>> {
            // The value that clears `busy` exists only after this thread set it.
            self.busy
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
                .then(|| Held(self))
        }

        /// Waits for the state. A thread holds it only while it hashes or changes a few words.
        fn hold(&self) -> Held<'_> {
            loop {
                if let Some(held) = self.take() {
                    return held;
                }
                // A waiter only reads `busy`: the thread that clears it then needs no exchange for the line.
                while self.busy.load(Ordering::Relaxed) {
                    hint::spin_loop();
                }
            }
        }

        /// Runs `decode` with the frame at the start of `input`, as [`Frame::new`] makes it. While `decode` runs,
        /// stage 3 of the frame computes no checksum: the calls of [`hash`](Self::hash) do, and
        /// [`Frame::finish`] hashes the rest. The frame gives each result that it gives without this value.
        ///
        /// A frame with no checksum, and a frame that starts while this value has another one, hashes in stage 3.
        pub fn frame<'a, 'o, R>(
            &'o self,
            input: &'a [u8],
            output: &'o mut [u8],
            dictionary: Dictionary<'o>,
            limits: Limits,
            decode: impl for<'s> FnOnce(Frame<'a, 's>) -> R,
        ) -> R {
            let mut frame = Frame::new(input, output, dictionary, limits);
            let attached = frame.hashes() && {
                let mut held = self.hold();
                let state = held.state();
                let free = !state.attached;
                if free {
                    state.attached = true;
                    self.root.store(frame.out.buf.parts().0.as_ptr(), Ordering::Release);
                }
                free
            };
            let _attached = attached.then(|| {
                frame.check = Some(self);
                Attached(self)
            });
            decode(frame)
        }

        /// Hashes the output that stage 3 has left, but not its last `behind` bytes, which stage 3 can still read
        /// as match sources. Gives false when it hashed nothing: no frame has that much output, or another thread
        /// hashes.
        pub fn hash(&self, behind: usize) -> bool {
            // A thread with nothing to hash only reads, so it does not take the line of `busy` from a thread with
            // work. With an exchange on each idle turn, 1 MiB frames on 4 threads took up to 4.5 times as long on
            // Graviton4.
            let ready = self.done.load(Ordering::Relaxed).saturating_sub(behind);
            if ready <= self.hashed.load(Ordering::Relaxed) || self.busy.load(Ordering::Relaxed) {
                return false;
            }
            let Some(mut held) = self.take() else {
                return false;
            };
            let done = self.done.load(Ordering::Acquire).saturating_sub(behind);
            let hashed = self.hashed.load(Ordering::Relaxed);
            let more = hashed < done;
            if more {
                // SAFETY: `done` is not zero, so a frame is in `frame`, which borrows its output until it clears
                // `done` with the state held. `root` is the address of that output, and `done` is a position in
                // it. Stage 3 writes no byte before `done` after it stores it.
                let bytes = unsafe {
                    let root = self.root.load(Ordering::Acquire).cast_const();
                    slice::from_raw_parts(root.add(hashed), done - hashed)
                };
                held.state().hash.get_or_insert_with(Xxh64Hasher::new).write(bytes);
                self.hashed.store(done, Ordering::Relaxed);
            }
            more
        }

        /// Stage 3 writes no byte before `done` from now on.
        pub(super) fn publish(&self, done: usize) {
            self.done.store(done, Ordering::Release);
        }

        /// The checksum of the first `end` bytes of the output. No thread reads the output after this call.
        pub(super) fn digest(&self, room: &Room<'_>, end: usize) -> u64 {
            let mut held = self.hold();
            let hashed = self.hashed.load(Ordering::Relaxed);
            let digest = match held.state().hash.take() {
                Some(mut hash) => {
                    hash.write(room.range(hashed..end));
                    hash.finish()
                }
                None => Xxh64::hash_with_seed(0, room.range(0..end)),
            };
            held.clear();
            digest
        }

        /// The whole output of a frame for the one-thread decoder, after the last read of its check.
        pub(super) fn whole<'o>(check: Option<&Self>, room: Room<'o>) -> &'o mut [u8] {
            if let Some(check) = check {
                check.hold().clear();
            }
            // SAFETY: a frame without a check has no reader. Else `done` is zero now, and only stage 3 of this
            // frame stores it. So no thread reads the output from now on.
            unsafe { room.into_slice() }
        }
    }
}
pub use check::Check;

/// Stage 1 and stage 3 of one frame, on the thread that owns the output.
///
/// Call [`plan`](Self::plan) for each job that is free, [`Job::decode`] for each planned job on any thread, and
/// [`execute`](Self::execute) for each decoded job in the order of the plans. Then [`finish`](Self::finish) gives
/// the result of the frame.
///
/// The jobs borrow the input, and the frame borrows the output. So one set of jobs serves each frame of one input
/// buffer, and each frame takes its own output.
pub struct Frame<'a, 'o> {
    id: u64,
    input: &'a [u8],
    out: Output<'o>,
    dictionary: Dictionary<'o>,
    limits: Limits,
    /// The input offset of the next block header.
    at: usize,
    planned: u64,
    executed: u64,
    /// Stage 1 read the last block.
    closed: bool,
    /// The one-thread decoder gives the result of the frame.
    serial: bool,
    checksum: bool,
    content: Option<u64>,
    /// The checksum of the blocks before the last one, when stage 3 computes it, or the value that computes it.
    hash: Option<Xxh64Hasher>,
    check: Option<&'o Check>,
    /// A block before the last one ran.
    parts: bool,
    work: Work,
    repeats: [usize; 3],
    tree: Option<Tree<'a>>,
    tree_id: u64,
    tables: [Source<'a>; 3],
    table_ids: [u64; 3],
}

impl fmt::Debug for Frame<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("planned", &self.planned)
            .field("executed", &self.executed)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

impl<'a, 'o> Frame<'a, 'o> {
    /// Reads the header of the frame at the start of `input`. `output` holds the decoded frame, and its contents
    /// are provisional until [`finish`](Self::finish) succeeds.
    #[must_use]
    pub fn new(input: &'a [u8], output: &'o mut [u8], dictionary: Dictionary<'o>, limits: Limits) -> Self {
        let mut work = Work(limits.work_max);
        // A frame that the stages do not take keeps `serial`, and `finish` gives its result.
        let mut taken = None;
        if let Ok(header) = FrameHeader::parse(input, limits.window_bytes_max)
            && let FrameHeader::Data {
                header_bytes,
                window_bytes,
                content_bytes,
                dictionary_id: 0,
                checksum,
            } = header
            && content_bytes.is_none_or(|n| n <= output.len() as u64)
            && work.charge(header_bytes).is_ok()
        {
            let history = match dictionary {
                Dictionary::None => Some(&[][..]),
                Dictionary::Raw(bytes) if bytes.len() >= 8 => Some(bytes),
                _ => None,
            };
            if let Some(history) = history {
                taken = Some((
                    header_bytes,
                    window_bytes,
                    content_bytes,
                    checksum,
                    header.literal_bytes_max(),
                    history,
                ));
            }
        }
        let (at, window, content, checksum, maximum, history) = taken.unwrap_or((0, 0, None, false, 0, &[]));
        Self {
            id: identity(),
            input,
            out: Output {
                limit: output.len(),
                buf: Room::new(output),
                prior: 0,
                ring: 0,
                pos: 0,
                start: 0,
                maximum,
                declared: content.unwrap_or(u64::MAX),
                window,
                dictionary: history,
            },
            dictionary,
            limits,
            at,
            planned: 0,
            executed: 0,
            closed: false,
            serial: taken.is_none(),
            checksum,
            content,
            hash: None,
            check: None,
            parts: false,
            work,
            repeats: [1, 4, 8],
            tree: None,
            tree_id: 0,
            tables: [Source::None; 3],
            table_ids: [0; 3],
        }
    }

    /// Stage 1: reads the next block into `job`. Gives false when the frame has no further block for the stages.
    pub fn plan(&mut self, job: &mut Job<'a>) -> bool {
        if self.serial || self.closed {
            return false;
        }
        match self.read() {
            Ok(plan) => {
                self.planned += 1;
                self.closed = plan.last;
                (job.plan, job.state) = (plan, State::Planned);
                true
            }
            Err(_) => {
                self.serial = true;
                false
            }
        }
    }

    fn read(&mut self) -> Result<Plan<'a>> {
        let mut rest = self.input.get(self.at..).ok_or(ErrorKind::Truncated)?;
        let field = le(rest, 3).ok_or(ErrorKind::Truncated)?;
        rest = &rest[3..];
        let header = Header::read(u32::try_from(field).unwrap_or(u32::MAX), self.out.maximum)?;
        let body = take(&mut rest, header.encoded()).map_err(|_| ErrorKind::Truncated)?;
        let mut plan = Plan {
            frame: self.id,
            index: self.planned,
            kind: header.kind,
            size: header.size,
            body,
            last: header.last,
            maximum: self.out.maximum,
            ..Plan::EMPTY
        };
        if header.kind == 2 {
            self.sections(&mut plan)?;
        }
        self.at = self.input.len() - rest.len();
        Ok(plan)
    }

    /// Reads the section headers of a compressed block: the tree and the tables that it describes, in order.
    fn sections(&mut self, plan: &mut Plan<'a>) -> Result<()> {
        let mut input = plan.body;
        let first = *input.first().ok_or(ErrorKind::Data)?;
        let (kind, format) = (first & 3, (first >> 2) & 3);
        let (bytes, shift, width) = if kind >= 2 {
            let n = usize::from(format.saturating_sub(1));
            (3 + n, 4, 10 + 4 * n)
        } else if format & 1 == 0 {
            (1, 3, 5)
        } else {
            let bytes = 2 + usize::from(format == 3);
            (bytes, 4, bytes * 8 - 4)
        };
        let fields = le(input, bytes).ok_or(ErrorKind::Data)? >> shift;
        input = &input[bytes..];
        let regenerated = usize::try_from(fields & ((1 << width) - 1)).map_err(|_| ErrorKind::Data)?;
        let section = match kind {
            0 => regenerated,
            1 => 1,
            _ => usize::try_from(fields >> width).map_err(|_| ErrorKind::Data)?,
        };
        let section = take(&mut input, section)?;
        if kind == 2 {
            self.tree = Some(Tree {
                section,
                double: format != 0 && choose_pairs(regenerated, section.len()),
            });
            self.tree_id = identity();
        }
        (plan.tree, plan.tree_id) = (self.tree, self.tree_id);
        plan.count = match byte(&mut input)? {
            0 => 0,
            v @ 1..128 => usize::from(v),
            255 => usize::from(u16::from_le_bytes(padded(take(&mut input, 2)?))) + 0x7f00,
            v => (usize::from(v - 128) << 8) + usize::from(byte(&mut input)?),
        };
        if plan.count != 0 {
            plan.modes = plan.body.len() - input.len();
            let mode = byte(&mut input)?;
            // The work of a description counts in stage 2, where its block builds the table.
            let mut spare = Work(u64::MAX);
            for (which, mode) in [mode >> 6, (mode >> 4) & 3, (mode >> 2) & 3].into_iter().enumerate() {
                let source = match mode {
                    0 => Source::Standard,
                    1 => Source::One(byte(&mut input)?),
                    2 => {
                        let counts = input;
                        match which {
                            0 => Fse::<512>::skip(&mut input, &LL_CODES, &mut spare)?,
                            1 => Fse::<256>::skip(&mut input, &OF_CODES, &mut spare)?,
                            _ => Fse::<512>::skip(&mut input, &ML_CODES, &mut spare)?,
                        }
                        Source::Described(counts)
                    }
                    _ => continue,
                };
                (self.tables[which], self.table_ids[which]) = (source, identity());
            }
        }
        (plan.tables, plan.table_ids) = (self.tables, self.table_ids);
        Ok(())
    }

    /// Stage 3: runs the copies of `job`, which must be the next job of this frame in the order of the plans.
    /// Gives false when the stages stop: call [`finish`](Self::finish) then.
    pub fn execute(&mut self, job: &mut Job<'a>) -> bool {
        if self.serial || job.plan.frame != self.id || job.plan.index != self.executed || self.executed == self.planned
        {
            self.serial = true;
            return false;
        }
        let ran = self.run(job);
        job.state = State::Idle;
        self.executed += 1;
        self.serial = ran.is_err();
        ran.is_ok()
    }

    fn run(&mut self, job: &Job<'a>) -> Result<()> {
        let plan = &job.plan;
        self.work.charge(3 + plan.body.len())?;
        self.out.start = self.out.pos;
        match (plan.kind, job.state) {
            (0, State::Planned) => self.out.put(plan.body, &mut self.work)?,
            (1, State::Planned) => self.out.fill(plan.body[0], plan.size, &mut self.work)?,
            (2, State::Decoded(decoded)) => {
                self.work
                    .charge(usize::try_from(decoded.work).map_err(|_| ErrorKind::Work)?)?;
                let mut literals = match decoded.literals {
                    Stored::Run { value, len } => Literals::Run { value, left: len },
                    Stored::Workspace { end } => Literals::Bytes {
                        src: job.literals,
                        at: 0,
                        end,
                    },
                    Stored::Block { at, end } => Literals::Bytes {
                        src: &plan.body[at..],
                        at: 0,
                        end,
                    },
                };
                let sequences = &job.sequences[..plan.count];
                if decoded.straight {
                    self.copies::<true>(sequences, &mut literals, &decoded)?;
                } else {
                    self.copies::<false>(sequences, &mut literals, &decoded)?;
                }
                let end = self.out.end(literals.len(), &mut self.work)?;
                literals.copy(self.out.buf.range_mut(self.out.pos..end))?;
                self.out.pos = end;
            }
            _ => return Err(ErrorKind::Data),
        }
        if !plan.last && self.checksum {
            self.work.charge(self.out.pos - self.out.start)?;
            self.parts = true;
            match self.check {
                Some(check) => {
                    self.out.buf.keep(self.out.pos);
                    check.publish(self.out.pos);
                }
                None => self
                    .hash
                    .get_or_insert_with(Xxh64Hasher::new)
                    .write(self.out.buf.range(self.out.start..self.out.pos)),
            }
        }
        Ok(())
    }

    /// Runs each sequence of a block, as the one-thread decoder runs it: a sequence away from every limit takes
    /// fixed-width copies, and any other takes the exact path. Then the block gives its repeat offsets.
    fn copies<const STRAIGHT: bool>(
        &mut self,
        sequences: &[Sequence],
        literals: &mut Literals<'_>,
        decoded: &Decoded,
    ) -> Result<()> {
        let (out, work) = (&mut self.out, &mut self.work);
        let window = usize::try_from(out.window).unwrap_or(usize::MAX);
        let entry = self.repeats;
        let (lits, mut at) = match *literals {
            Literals::Bytes { src, at, end } => (&src[..(end + WILD).min(src.len())], at),
            Literals::Run { .. } => (&[][..], 0),
        };
        let mut fast = Fast::new(out, work);
        // The totals of the block as positions. The kernel and the exact path run the sequences in order, so
        // these are also the positions after the sequences that are left.
        #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
        let bounds = Bounds {
            output: out.pos.saturating_add(decoded.totals.output),
            literals: at.saturating_add(decoded.totals.literals),
            reach: decoded.totals.reach,
        };
        let mut rest = sequences.iter();
        while !rest.as_slice().is_empty() {
            let Some(mut cursor) = wild::Cursor::new(&mut out.buf, fast.end, out.pos, lits, at) else {
                break;
            };
            let mut pending = None;
            #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
            {
                let (ran, exit) = measured::<STRAIGHT>(&mut cursor, rest.as_slice(), &entry, window, &bounds);
                rest = rest.as_slice()[ran..].iter();
                match exit {
                    Exit::Near => {}
                    Exit::Pending(sequence) => {
                        pending = Some(sequence);
                        rest.next();
                    }
                    Exit::Corrupt => return Err(ErrorKind::Data),
                }
            }
            if pending.is_none() {
                for sequence in rest.by_ref() {
                    let mut distance = sequence.distance as usize;
                    if distance >= SYMBOL {
                        distance = resolve(&entry, distance)?;
                    }
                    if distance > window || !cursor.sequence::<STRAIGHT>(sequence.literals, distance, sequence.length) {
                        pending = Some([sequence.literals as usize, sequence.length as usize, distance]);
                        break;
                    }
                }
            }
            (out.pos, at) = cursor.positions();
            if let Some(sequence) = pending {
                (at, fast) = exact(literals, out, work, fast, at, sequence)?;
            }
        }
        literals.seek(at);
        fast.charge(out.pos, work)?;
        // The last sequences of the block, each with a check of each limit and with copies of its exact length.
        for sequence in rest {
            let mut distance = sequence.distance as usize;
            if distance >= SYMBOL {
                distance = resolve(&entry, distance)?;
            }
            let end = out.end(sequence.literals as usize + sequence.length as usize, work)?;
            let after_literals = end - sequence.length as usize;
            literals.copy(out.buf.range_mut(out.pos..after_literals))?;
            out.pos = after_literals;
            out.copy(distance, end)?;
        }
        let mut repeats = decoded.repeats;
        for repeat in &mut repeats {
            if *repeat >= SYMBOL {
                *repeat = resolve(&entry, *repeat)?;
            }
        }
        self.repeats = repeats;
        Ok(())
    }

    /// Gives the result of the frame: its content size and checksum after the stages ran each block, and else
    /// the result of the one-thread decoder, which decodes the frame again from its start. `worker` and `job`
    /// lend that decoder its tables and its literal workspace. No job of the frame can be in use.
    ///
    /// # Errors
    ///
    /// The frame has the refusal that [`Decoder::decode`] gives for it. The output is then incomplete.
    pub fn finish(mut self, worker: &mut Worker, job: &mut Job<'_>) -> core::result::Result<Progress, Error> {
        if !self.serial
            && self.closed
            && self.executed == self.planned
            && let Ok(progress) = self.close()
        {
            return Ok(progress);
        }
        worker.held = [0; 4];
        let output = Check::whole(self.check, self.out.buf);
        worker
            .decoder
            .decode(self.input, output, job.literals, self.dictionary, self.limits)
    }

    /// The stages take the frame, and it has a checksum.
    fn hashes(&self) -> bool {
        self.checksum && !self.serial
    }

    fn close(&mut self) -> Result<Progress> {
        let out = &self.out;
        if self.content.is_some_and(|n| n != out.pos as u64) {
            return Err(ErrorKind::ContentSize);
        }
        let mut rest = &self.input[self.at..];
        if self.checksum {
            let expected = take(&mut rest, 4)?;
            let from = if self.parts { out.start } else { 0 };
            self.work.charge(4 + (out.pos - from))?;
            let digest = match (self.check, self.hash.take()) {
                (Some(check), _) => check.digest(&out.buf, out.pos),
                (None, Some(mut hash)) => {
                    hash.write(out.buf.range(from..out.pos));
                    hash.finish()
                }
                (None, None) => Xxh64::hash_with_seed(0, out.buf.range(0..out.pos)),
            };
            if digest.to_le_bytes()[..4] != *expected {
                return Err(ErrorKind::Checksum);
            }
        }
        Ok(Progress {
            read: self.input.len() - rest.len(),
            written: out.pos,
            status: Status::Done,
        })
    }
}
