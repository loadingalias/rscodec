//! The jobs and the threads that decode Zstandard frames with the three stages of rscodec.
//!
//! The thread that calls [`Pool::decode`] reads the block headers and runs the copies, in order. Each thread that
//! calls [`Pool::serve`] decodes the literals and the sequences of the blocks that wait, and the caller does the
//! same while its next block is not ready. The threads also compute the checksum of the output that the copies have
//! left. A pool serves each frame of one input buffer, one frame at a time.

use core::hint;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use rscodec::stream::Progress;
use rscodec::zstd::{Check, Dictionary, Error, Frame, Job, Limits, Sequence, Worker};

/// The jobs in flight for each thread, and the threads that count. More jobs give stage 3 colder sequences.
const JOBS_PER_THREAD: usize = 6;
const JOB_THREADS_MAX: usize = 4;

/// The turns that a thread waits for a job before it sleeps or gives its turn to the system.
const SPINS: u32 = 4096;

/// From this count of threads, a thread hashes the output before it decodes a block, and the caller hashes only
/// while it waits. Then the hash keeps up with stage 3. When the caller hashed what the others left, the hash took a
/// fifth of its time on Graviton4. With 2 threads, stage 2 has no time to spare: a hash first cost Xeon up to 10%.
const HASH_FIRST_THREADS: usize = 4;

/// With fewer threads, the output that the caller leaves to the other threads, before it hashes older output itself.
const BEHIND: usize = 1 << 19;

/// With fewer threads, the other threads hash only on AArch64. Elsewhere stage 3 hashes each block after its copies.
/// With 2 threads, each rule led zefiro on one host only, at eight stack positions: on Graviton4 by up to 13.9% with
/// the other threads, and on Xeon by 5.2% to 13.0% with stage 3. A lag of 256 KiB or 512 KiB helped neither host.
const SHARE_HASH_BELOW: bool = cfg!(target_arch = "aarch64");

/// With more threads, the blocks that the hash stays behind stage 3 at most, in blocks of at most 128 KiB. Stage 3
/// reads that output as match sources. Near the start and the end of a frame, the hash stays closer.
const LAG_BLOCKS: usize = 8;
const BLOCK_BYTES: usize = 1 << 17;

/// The jobs of a pool for a count of threads.
pub(crate) fn jobs(threads: usize) -> usize {
    JOBS_PER_THREAD * threads.clamp(1, JOB_THREADS_MAX)
}

/// The jobs of one input buffer. Block `n` of a frame uses job `n % jobs`.
pub(crate) struct Pool<'a> {
    jobs: Vec<Mutex<Job<'a>>>,
    /// Stage 2 left the job.
    decoded: Vec<AtomicBool>,
    /// The blocks of the frame that stage 1 planned, and those that a thread took for stage 2. The high half of
    /// each value counts the frames of the pool, so no thread takes a block with a count of the frame before.
    planned: AtomicU64,
    taken: AtomicU64,
    /// The blocks that stage 3 ran after the last plan of each frame. Each one can leave output to hash.
    executed: AtomicUsize,
    /// The threads that sleep until a block waits or stage 3 runs a block after the last plan.
    sleepers: AtomicUsize,
    asleep: Mutex<()>,
    wake: Condvar,
    closed: AtomicBool,
    /// The checksum of the frame, and the output that a thread leaves unhashed behind stage 3.
    check: Check,
    hash_first: bool,
    share_hash: bool,
    behind: AtomicUsize,
    /// The thread that decodes a frame: its tables for stage 2, and the count of its frames.
    caller: Mutex<(Worker, u64)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a> Pool<'a> {
    /// A pool with one job for each workspace: room for the literals and for the sequences of one block.
    /// `FrameHeader::literal_bytes_max` and `FrameHeader::sequences_max` give the room that holds each block.
    /// `threads` counts the caller and each thread that calls [`serve`](Self::serve).
    pub(crate) fn new(workspaces: &'a mut [(Vec<u8>, Vec<Sequence>)], threads: usize) -> Self {
        Self {
            decoded: workspaces.iter().map(|_| AtomicBool::new(false)).collect(),
            jobs: workspaces
                .iter_mut()
                .map(|(literals, sequences)| Mutex::new(Job::new(literals, sequences)))
                .collect(),
            planned: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            executed: AtomicUsize::new(0),
            sleepers: AtomicUsize::new(0),
            asleep: Mutex::new(()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            check: Check::new(),
            hash_first: threads >= HASH_FIRST_THREADS,
            share_hash: threads >= HASH_FIRST_THREADS || SHARE_HASH_BELOW,
            behind: AtomicUsize::new(0),
            caller: Mutex::new((Worker::new(), 0)),
        }
    }

    /// Stage 2 of the next block that waits. Gives false when none waits.
    fn take(&self, worker: &mut Worker) -> bool {
        let next = self.taken.load(SeqCst);
        let planned = self.planned.load(SeqCst);
        if next >> 32 != planned >> 32 || next >= planned {
            return false;
        }
        if self.taken.compare_exchange(next, next + 1, SeqCst, SeqCst).is_ok() {
            let job = (next & 0xffff_ffff) as usize % self.jobs.len();
            lock(&self.jobs[job]).decode(worker);
            self.decoded[job].store(true, SeqCst);
        }
        true
    }

    /// Stage 2 and the checksum on this thread, with its own tables, until the pool closes.
    pub(crate) fn serve(&self) {
        let mut worker = Worker::new();
        let mut idle = 0;
        while !self.closed.load(SeqCst) {
            // Read before each look for work: a block that stage 3 runs after it can leave output to hash.
            let executed = self.executed.load(SeqCst);
            let behind = self.behind.load(SeqCst);
            if self.hash_first && self.check.hash(behind) || self.take(&mut worker) || self.check.hash(behind) {
                idle = 0;
            } else if idle < SPINS {
                idle += 1;
                hint::spin_loop();
            } else {
                // The caller wakes a sleeper after it writes `planned` or `executed`, then reads `sleepers`. This
                // thread reads them after it writes `sleepers`, so one sees the other.
                self.sleepers.fetch_add(1, SeqCst);
                let mut asleep = lock(&self.asleep);
                while self.taken.load(SeqCst) >= self.planned.load(SeqCst)
                    && self.executed.load(SeqCst) == executed
                    && !self.closed.load(SeqCst)
                {
                    asleep = self.wake.wait(asleep).unwrap_or_else(PoisonError::into_inner);
                }
                drop(asleep);
                self.sleepers.fetch_sub(1, SeqCst);
                idle = 0;
            }
        }
    }

    /// Wakes a thread that sleeps in [`serve`](Self::serve), if one does.
    fn rouse(&self) {
        if self.sleepers.load(SeqCst) != 0 {
            drop(lock(&self.asleep));
            self.wake.notify_one();
        }
    }

    /// Ends each call of [`serve`](Self::serve).
    pub(crate) fn close(&self) {
        self.closed.store(true, SeqCst);
        drop(lock(&self.asleep));
        self.wake.notify_all();
    }

    /// Decodes one frame of the input buffer into `output`: stages 1 and 3 on this thread, which also takes
    /// blocks that wait. Gives the result of the one-thread decoder.
    ///
    /// # Errors
    ///
    /// The frame has the refusal that `Decoder::decode` gives for it.
    pub(crate) fn decode(&self, frame: &'a [u8], output: &mut [u8], limits: Limits) -> Result<Progress, Error> {
        let mut caller = lock(&self.caller);
        let (worker, frames) = &mut *caller;
        let jobs = self.jobs.len();
        *frames += 1;
        let count = *frames << 32;
        self.planned.store(count, SeqCst);
        self.taken.store(count, SeqCst);
        self.behind.store(0, SeqCst);
        let mut run = |mut stages: Frame<'a, '_>| {
            let (mut planned, mut executed, mut closed) = (0, 0, false);
            loop {
                // Stage 1: each free job takes the next block.
                while planned - executed < jobs && stages.plan(&mut lock(&self.jobs[planned % jobs])) {
                    self.decoded[planned % jobs].store(false, SeqCst);
                    planned += 1;
                    self.planned.store(count | planned as u64, SeqCst);
                    self.rouse();
                }
                // A job that stage 1 left free: the frame has no further block.
                closed |= planned - executed < jobs;
                if executed == planned {
                    break;
                }
                // Stage 3: the oldest block. While it is not decoded, this thread decodes a block that waits.
                let job = executed % jobs;
                let mut idle = 0;
                while !self.decoded[job].load(SeqCst) {
                    if self.take(worker) || self.hash_first && self.check.hash(self.behind.load(SeqCst)) {
                        idle = 0;
                    } else if idle < SPINS {
                        idle += 1;
                        hint::spin_loop();
                    } else {
                        thread::yield_now();
                    }
                }
                if !stages.execute(&mut lock(&self.jobs[job])) {
                    break;
                }
                executed += 1;
                if self.hash_first {
                    let left = if closed { planned - executed } else { LAG_BLOCKS };
                    self.behind
                        .store(LAG_BLOCKS.min(left).min(executed / 4) * BLOCK_BYTES, SeqCst);
                } else {
                    // This thread hashes the output that the other threads left, but not the last `BEHIND` bytes.
                    self.check.hash(BEHIND);
                }
                // After the last plan, only this wake lets a sleeper hash the output. Else `finish` hashes it here.
                if closed && self.share_hash {
                    self.executed.fetch_add(1, SeqCst);
                    self.rouse();
                }
            }
            // A stop leaves blocks in flight. No thread takes another one, and each one that a thread took ends.
            let taken = (self.taken.swap(count | planned as u64, SeqCst) & 0xffff_ffff) as usize;
            for block in executed..taken.min(planned) {
                while !self.decoded[block % jobs].load(SeqCst) {
                    thread::yield_now();
                }
            }
            // No thread uses a job now. The result is that of the one-thread decoder.
            stages.finish(worker, &mut lock(&self.jobs[0]))
        };
        if self.share_hash {
            self.check.frame(frame, output, Dictionary::None, limits, run)
        } else {
            run(Frame::new(frame, output, Dictionary::None, limits))
        }
    }
}
