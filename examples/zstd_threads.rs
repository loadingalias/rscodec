//! Decodes one Zstandard frame from standard input on several threads. Writes the verified output to standard
//! output. The first argument gives the count of threads, 2 without it.
//!
//! This thread reads the block headers and runs the copies, in order. Each thread decodes the literals and the
//! sequences of the blocks that wait. rscodec starts no thread: `std::thread::scope` starts them here.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use rscodec::stream::Progress;
use rscodec::zstd::{Dictionary, Error, Frame, FrameHeader, Job, Limits, Sequence, Worker};

/// The jobs between the stages: those that wait for stage 2, and those that left it.
struct Queue {
    planned: VecDeque<usize>,
    decoded: Vec<bool>,
    closed: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Decodes `frame` into `output` on `threads` threads.
fn decode(frame: &[u8], output: &mut [u8], threads: usize, limits: Limits) -> Result<Progress, Error> {
    let header = FrameHeader::read(frame, limits.window_bytes_max)?;
    // Two blocks in flight for each thread, and one that stage 3 runs. Each job has the workspace of one block.
    let count = 2 * threads + 1;
    let mut workspaces: Vec<(Vec<u8>, Vec<Sequence>)> = (0..count)
        .map(|_| {
            (
                vec![0; header.literal_bytes_max()],
                vec![Sequence::default(); header.sequences_max()],
            )
        })
        .collect();
    let jobs: Vec<Mutex<Job<'_>>> = workspaces
        .iter_mut()
        .map(|(literals, sequences)| Mutex::new(Job::new(literals, sequences)))
        .collect();
    let queue = Mutex::new(Queue {
        planned: VecDeque::new(),
        decoded: vec![false; count],
        closed: false,
    });
    let (planned, decoded) = (Condvar::new(), Condvar::new());
    let mut stages = Frame::new(frame, output, Dictionary::None, limits);
    let mut worker = Worker::new();
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(|| {
                // Stage 2 on this thread, with its own tables.
                let mut worker = Worker::new();
                let mut waiting = lock(&queue);
                loop {
                    if let Some(index) = waiting.planned.pop_front() {
                        drop(waiting);
                        lock(&jobs[index]).decode(&mut worker);
                        waiting = lock(&queue);
                        waiting.decoded[index] = true;
                        decoded.notify_one();
                    } else if waiting.closed {
                        break;
                    } else {
                        waiting = planned.wait(waiting).unwrap_or_else(PoisonError::into_inner);
                    }
                }
            });
        }
        let mut free: Vec<usize> = (0..count).collect();
        let mut order = VecDeque::new();
        loop {
            // Stage 1: each free job takes the next block.
            while let Some(&index) = free.last()
                && stages.plan(&mut lock(&jobs[index]))
            {
                free.pop();
                order.push_back(index);
                lock(&queue).planned.push_back(index);
                planned.notify_one();
            }
            // Stage 3: the oldest block. While it is not decoded, this thread decodes a block that waits.
            let Some(index) = order.pop_front() else { break };
            let mut waiting = lock(&queue);
            while !waiting.decoded[index] {
                if let Some(other) = waiting.planned.pop_front() {
                    drop(waiting);
                    lock(&jobs[other]).decode(&mut worker);
                    waiting = lock(&queue);
                    waiting.decoded[other] = true;
                } else {
                    waiting = decoded.wait(waiting).unwrap_or_else(PoisonError::into_inner);
                }
            }
            waiting.decoded[index] = false;
            drop(waiting);
            if !stages.execute(&mut lock(&jobs[index])) {
                break;
            }
            free.push(index);
        }
        let mut waiting = lock(&queue);
        waiting.planned.clear();
        waiting.closed = true;
        planned.notify_all();
    });
    // After the scope, no thread uses a job. The result is that of the one-thread decoder.
    stages.finish(&mut worker, &mut lock(&jobs[0]))
}

fn main() -> Result<(), Box<dyn core::error::Error>> {
    // The application admits a window of 8 MiB and work for 4 GiB.
    const LIMITS: Limits = Limits {
        window_bytes_max: 8 << 20,
        work_max: 4 << 30,
    };
    let threads = match std::env::args().nth(1) {
        Some(count) => count.parse::<usize>()?.max(1),
        None => 2,
    };
    let mut frame = Vec::new();
    io::stdin().lock().read_to_end(&mut frame)?;
    let FrameHeader::Data {
        content_bytes: Some(content_bytes),
        ..
    } = FrameHeader::read(&frame, LIMITS.window_bytes_max)?
    else {
        return Err("the frame must give its content size".into());
    };
    let mut output = vec![0; usize::try_from(content_bytes)?];
    let done = decode(&frame, &mut output, threads, LIMITS)?;
    io::stdout().lock().write_all(&output[..done.written])?;
    Ok(())
}
