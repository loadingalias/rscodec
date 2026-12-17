//! The jobs and the threads that decode Zstandard frames with the three stages of rscodec.
//!
//! The thread that calls [`Pool::decode`] reads the block headers and runs the copies, in order. Each thread that
//! calls [`Pool::serve`] decodes the literals and the sequences of the blocks that wait, and the caller does the
//! same while its next block is not ready. A thread with no block computes the checksum of the output that the
//! copies have left. A pool serves each frame of one input buffer, one frame at a time.

use core::hint;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use rscodec::stream::Progress;
use rscodec::zstd::{Check, Dictionary, Error, Job, Limits, Sequence, Worker};

/// The jobs in flight for each thread, and the threads that count. More jobs give stage 3 colder sequences.
const JOBS_PER_THREAD: usize = 6;
const JOB_THREADS_MAX: usize = 4;

/// The turns that a thread waits for a job before it sleeps or gives its turn to the system.
const SPINS: u32 = 4096;

/// The output that the caller leaves to the other threads for the checksum, before it hashes older output itself.
/// On Graviton4 and Xeon, this rule gave 4 threads less time than threads that hash only while they wait.
const BEHIND: usize = 1 << 19;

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
    /// The threads that sleep until a block waits.
    sleepers: AtomicUsize,
    asleep: Mutex<()>,
    wake: Condvar,
    closed: AtomicBool,
    /// The checksum of the frame, for each thread that has no block.
    check: Check,
    /// The thread that decodes a frame: its tables for stage 2, and the count of its frames.
    caller: Mutex<(Worker, u64)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a> Pool<'a> {
    /// A pool with one job for each workspace: room for the literals and for the sequences of one block.
    /// `FrameHeader::literal_bytes_max` and `FrameHeader::sequences_max` give the room that holds each block.
    pub(crate) fn new(workspaces: &'a mut [(Vec<u8>, Vec<Sequence>)]) -> Self {
        Self {
            decoded: workspaces.iter().map(|_| AtomicBool::new(false)).collect(),
            jobs: workspaces
                .iter_mut()
                .map(|(literals, sequences)| Mutex::new(Job::new(literals, sequences)))
                .collect(),
            planned: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            sleepers: AtomicUsize::new(0),
            asleep: Mutex::new(()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            check: Check::new(),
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

    /// Stage 2 on this thread, with its own tables, until the pool closes.
    pub(crate) fn serve(&self) {
        let mut worker = Worker::new();
        let mut idle = 0;
        while !self.closed.load(SeqCst) {
            if self.take(&mut worker) || self.check.hash(0) {
                idle = 0;
            } else if idle < SPINS {
                idle += 1;
                hint::spin_loop();
            } else {
                // The caller wakes a sleeper after it plans a block. It reads `sleepers` after it writes
                // `planned`, and this thread reads `planned` after it writes `sleepers`, so one sees the other.
                self.sleepers.fetch_add(1, SeqCst);
                let mut asleep = lock(&self.asleep);
                while self.taken.load(SeqCst) >= self.planned.load(SeqCst) && !self.closed.load(SeqCst) {
                    asleep = self.wake.wait(asleep).unwrap_or_else(PoisonError::into_inner);
                }
                drop(asleep);
                self.sleepers.fetch_sub(1, SeqCst);
                idle = 0;
            }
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
        self.check.frame(frame, output, Dictionary::None, limits, |mut stages| {
            let (mut planned, mut executed) = (0, 0);
            loop {
                // Stage 1: each free job takes the next block.
                while planned - executed < jobs && stages.plan(&mut lock(&self.jobs[planned % jobs])) {
                    self.decoded[planned % jobs].store(false, SeqCst);
                    planned += 1;
                    self.planned.store(count | planned as u64, SeqCst);
                    if self.sleepers.load(SeqCst) != 0 {
                        drop(lock(&self.asleep));
                        self.wake.notify_one();
                    }
                }
                if executed == planned {
                    break;
                }
                // Stage 3: the oldest block. While it is not decoded, this thread decodes a block that waits.
                let job = executed % jobs;
                let mut idle = 0;
                while !self.decoded[job].load(SeqCst) {
                    if self.take(worker) {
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
                // This thread hashes the output that the other threads left, but not the last `BEHIND` bytes.
                self.check.hash(BEHIND);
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
        })
    }
}
