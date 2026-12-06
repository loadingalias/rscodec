//! Reads one restricted XZ stream from standard input. Writes verified output to standard output.

use std::io::{self, BufRead, Write};

use rscodec::{
    stream::Status,
    xz::{Decoder, Limits},
};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    // The application admits one MiB for each of the dictionary, compressed input, and expanded output.
    const LIMIT: usize = 1 << 20;
    let mut decoder = Decoder::new(
        vec![0; LIMIT],
        Limits {
            input_bytes: LIMIT as u64,
            output_bytes: LIMIT as u64,
        },
    );
    let mut input = io::stdin().lock();
    let mut staged = Vec::new();
    let mut piece = [0; 4096];
    loop {
        let bytes = input.fill_buf()?;
        let at_end = bytes.is_empty();
        let progress = decoder.decode(bytes, &mut piece, 1 << 20)?;
        input.consume(progress.read);
        staged.extend_from_slice(&piece[..progress.written]);
        match progress.status {
            Status::Done => break,
            Status::Input if at_end => decoder.finish()?,
            Status::Input | Status::Output => {}
        }
    }
    io::stdout().lock().write_all(&staged)?;
    Ok(())
}
