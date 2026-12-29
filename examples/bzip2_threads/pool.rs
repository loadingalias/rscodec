//! The threads that decode one bzip2 file with the stages of rscodec.
//!
//! The file goes through the threads in parts, and each part has at most one block for a job. Each thread runs the same
//! loop. If the next part is decoded, the thread writes it. Otherwise it reads a part and decodes its block. One thread
//! at a time reads, and one writes.

use core::mem::{self, DropGuard};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread,
};

use rscodec::{
    bzip2::{Decoder, Error, Job, Limits, Scan, Start, WORKSPACE_WORDS_MAX, Worker},
    stream::Status,
};

/// The parts in flight for each thread.
const PARTS_PER_THREAD: usize = 2;

/// The bytes that a thread reads from the file at one time.
const READ_BYTES: usize = 64 << 10;

/// The fewest bytes of a part. The thread that writes decodes the shorter blocks, because a job costs more than they do.
/// This also bounds the cost of a file with many false starts.
const PART_BYTES_MIN: usize = 4 << 10;

/// The most bytes of a part, without the last read. A block of the program `bzip2` is shorter. The thread that writes
/// decodes a longer one.
const PART_BYTES_MAX: usize = 1 << 20;

/// The bytes at the end of the input that can have the first bits of a start.
const START_BYTES: usize = 6;

/// The output of a job. If a block has more, the thread that writes expands the rest of it.
const JOB_BYTES: usize = 1 << 20;

/// Some bytes of the file, and the job for a block that can start in them.
struct Part {
    offset: u64,
    input: Vec<u8>,
    start: Option<Start>,
    job: Job<Vec<u8>>,
}

impl Part {
    fn new() -> Self {
        Self {
            offset: 0,
            input: Vec::new(),
            start: None,
            job: Job::new(vec![0; JOB_BYTES]),
        }
    }

    /// The place in the input of an offset in the file.
    fn at(&self, offset: u64) -> usize {
        usize::try_from(offset - self.offset).expect("the offset is in the part")
    }
}

/// The file, and the bytes that it gave after the last part.
struct Source<R> {
    file: R,
    scan: Scan,
    /// The first bytes of the next part, and how many of them the scan read.
    next: Vec<u8>,
    scanned: usize,
    offset: u64,
    start: Option<Start>,
}

/// The decoder, which takes the parts in order.
struct Sink<W> {
    decoder: Decoder<Vec<u32>>,
    buffer: Vec<u8>,
    output: W,
}

struct State<R, W> {
    /// `None` while a thread reads or writes.
    source: Option<Source<R>>,
    sink: Option<Sink<W>>,
    free: Vec<Part>,
    /// The parts that are read and not written, in order. `None` while a thread decodes one.
    parts: VecDeque<Option<Part>>,
    /// The count of the parts that left `parts`.
    written: usize,
    is_read: bool,
    result: Option<io::Result<()>>,
}

struct Pool<R, W> {
    state: Mutex<State<R, W>>,
    work: Condvar,
}

/// Decodes a file on `threads` threads: this one, and the others that it starts.
///
/// # Errors
///
/// Gives the error of the reader or of the writer. If the decoder refuses the file, the error has the kind
/// `ErrorKind::InvalidData` and holds the [`Error`] of one call.
pub(crate) fn decode<R: Read + Send, W: Write + Send>(
    file: R,
    output: W,
    threads: usize,
    limits: Limits,
) -> io::Result<()> {
    let threads = threads.max(1);
    let pool = Pool {
        state: Mutex::new(State {
            source: Some(Source {
                file,
                scan: Scan::new(),
                next: Vec::new(),
                scanned: 0,
                offset: 0,
                start: None,
            }),
            sink: Some(Sink {
                decoder: Decoder::new(vec![0; WORKSPACE_WORDS_MAX], limits),
                buffer: vec![0; READ_BYTES],
                output,
            }),
            free: (0..PARTS_PER_THREAD * threads).map(|_| Part::new()).collect(),
            parts: VecDeque::new(),
            written: 0,
            is_read: false,
            result: None,
        }),
        work: Condvar::new(),
    };
    thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(|| pool.run());
        }
        pool.run();
    });
    let state = pool.state.into_inner().unwrap_or_else(PoisonError::into_inner);
    state.result.expect("a thread leaves its loop only with a result")
}

impl<R: Read, W: Write> Pool<R, W> {
    fn lock(&self) -> MutexGuard<'_, State<R, W>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        // When one thread ends, each one ends, also after a panic of the reader or of the writer.
        let _end = DropGuard::new((), |()| {
            self.lock().result.get_or_insert(Ok(()));
            self.work.notify_all();
        });
        let mut worker = Worker::new(vec![0; WORKSPACE_WORDS_MAX]);
        let mut state = self.lock();
        while state.result.is_none() {
            if matches!(state.parts.front(), Some(Some(_)))
                && let Some(mut sink) = state.sink.take()
                && let Some(mut part) = state.parts.pop_front().flatten()
            {
                state.written += 1;
                let is_last = state.is_read && state.parts.is_empty();
                drop(state);
                let result = sink.write(&mut part, is_last);
                state = self.lock();
                state.sink = Some(sink);
                state.free.push(part);
                if result.is_err() || is_last {
                    state.result = Some(result);
                }
                // This thread can write the next part, so another one reads.
                self.work.notify_one();
            } else if !state.is_read
                && !state.free.is_empty()
                && let Some(mut source) = state.source.take()
                && let Some(mut part) = state.free.pop()
            {
                drop(state);
                let read = source.read(&mut part);
                state = self.lock();
                state.source = Some(source);
                let number = state.written + state.parts.len();
                state.parts.push_back(None);
                match read {
                    Ok(is_last) => state.is_read = is_last,
                    Err(error) => state.result = Some(Err(error)),
                }
                self.work.notify_one();
                drop(state);
                if let Some(start) = part.start {
                    let at = part.at(start.offset());
                    part.job.decode(&mut worker, start, &part.input[at..]);
                }
                state = self.lock();
                let place = number - state.written;
                state.parts[place] = Some(part);
            } else {
                state = self.work.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}

impl<R: Read> Source<R> {
    /// Reads the next part, up to the next start. Gives `true` at the end of the file.
    fn read(&mut self, part: &mut Part) -> io::Result<bool> {
        part.input.clear();
        mem::swap(&mut part.input, &mut self.next);
        (part.offset, part.start) = (self.offset, self.start);
        loop {
            let mut rest = &part.input[self.scanned..];
            self.start = self.scan.next(&mut rest);
            self.scanned = part.input.len() - rest.len();
            let end = match self.start {
                Some(start) if part.at(start.offset()) >= PART_BYTES_MIN => part.at(start.offset()),
                None if part.input.len() >= PART_BYTES_MAX => part.input.len() - START_BYTES,
                None if self
                    .file
                    .by_ref()
                    .take(READ_BYTES as u64)
                    .read_to_end(&mut part.input)?
                    == 0 =>
                {
                    return Ok(true);
                }
                None => continue,
                start => {
                    part.start = start;
                    continue;
                }
            };
            // A block can start inside a byte, so both parts have this byte.
            self.next.extend_from_slice(&part.input[end..]);
            part.input.truncate(end + 1);
            self.scanned -= end;
            self.offset += end as u64;
            return Ok(false);
        }
    }
}

impl<W: Write> Sink<W> {
    /// Writes the next part: what is before its block, the block, and what is after it.
    fn write(&mut self, part: &mut Part, is_last: bool) -> io::Result<()> {
        if let Some(start) = part.start {
            self.decode(part, part.at(start.offset()) + 1)?;
            if let Some(bytes) = self.decoder.take(&mut part.job) {
                self.output.write_all(bytes)?;
            }
        }
        self.decode(part, part.input.len())?;
        if is_last {
            self.decoder.finish().map_err(refused)?;
        }
        Ok(())
    }

    /// Decodes the bytes before `end` that the decoder did not read.
    fn decode(&mut self, part: &Part, end: usize) -> io::Result<()> {
        loop {
            let input = &part.input[part.at(self.decoder.position())..end];
            let result = self.decoder.decode(input, &mut self.buffer, usize::MAX);
            let written = result.map_or_else(|error| error.written, |progress| progress.written);
            self.output.write_all(&self.buffer[..written])?;
            if result.map_err(refused)?.status != Status::Output {
                return Ok(());
            }
        }
    }
}

fn refused(error: Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, error)
}
