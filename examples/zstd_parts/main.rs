//! Encodes standard input as one Zstandard frame on several threads, and writes the frame to standard output. The
//! arguments give the count of threads, 2 without it, and the level, 3 without it.
//!
//! rscodec starts no thread: `std::thread::scope` starts them in the [pool](pool), which gives each one an encoder.

mod pool;

use std::io::{self, Read, Write};

use rscodec::zstd::{Encoder, Level, Settings};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let mut args = std::env::args().skip(1);
    let threads = args.next().map_or(Ok(2), |count| count.parse::<usize>())?.max(1);
    let level = args.next().map_or(Ok(3), |level| level.parse::<i32>())?;
    let mut settings = Settings::new(Level::new(level).ok_or("a level is 1 to 22, or -1 to -131072")?);
    settings.checksum = true;
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    let mut encoders = (0..threads)
        .map(|_| Encoder::new(settings, vec![0; settings.frame_words()]))
        .collect::<Result<Vec<_>, _>>()?;
    let mut output = vec![0; settings.parts(input.len()) * settings.part_bound(input.len())];
    let len = pool::encode(&mut encoders, settings, &input, &mut output)?;
    io::stdout().lock().write_all(&output[..len])?;
    Ok(())
}
