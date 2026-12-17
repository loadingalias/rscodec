//! Decodes one Zstandard frame from standard input on several threads. Writes the verified output to standard
//! output. The first argument gives the count of threads, 2 without it.
//!
//! rscodec starts no thread: `std::thread::scope` starts them here, and the [pool](pool) gives each one its work.

mod pool;

use std::io::{self, Read, Write};
use std::thread;

use pool::Pool;
use rscodec::zstd::{FrameHeader, Limits, Sequence};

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
    let header = FrameHeader::read(&frame, LIMITS.window_bytes_max)?;
    let FrameHeader::Data {
        content_bytes: Some(content_bytes),
        ..
    } = header
    else {
        return Err("the frame must give its content size".into());
    };
    let mut output = vec![0; usize::try_from(content_bytes)?];
    // Each job has the workspace of one block of this frame.
    let mut workspaces: Vec<(Vec<u8>, Vec<Sequence>)> = (0..pool::jobs(threads))
        .map(|_| {
            (
                vec![0; header.literal_bytes_max()],
                vec![Sequence::default(); header.sequences_max()],
            )
        })
        .collect();
    let pool = Pool::new(&mut workspaces, threads);
    let done = thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(|| pool.serve());
        }
        let done = pool.decode(&frame, &mut output, LIMITS);
        pool.close();
        done
    })?;
    io::stdout().lock().write_all(&output[..done.written])?;
    Ok(())
}
