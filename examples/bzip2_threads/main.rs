//! Decodes a bzip2 file from standard input on several threads, while it arrives. Writes the output to standard output.
//! The first argument gives the count of threads, 2 without it.
//!
//! rscodec starts no thread: the [pool](pool) starts them, and gives each one its work.

mod pool;

use std::io;

use rscodec::bzip2::Limits;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    const LIMITS: Limits = Limits {
        input_bytes: 1 << 30,
        output_bytes: 4 << 30,
    };
    let threads = match std::env::args().nth(1) {
        Some(count) => count.parse()?,
        None => 2,
    };
    pool::decode(io::stdin(), io::stdout(), threads, LIMITS)?;
    Ok(())
}
