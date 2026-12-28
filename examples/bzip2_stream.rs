//! Reads a bzip2 file from standard input. Writes its verified output to standard output.

use std::io::{self, BufRead, Write};

use rscodec::{
    bzip2::{Decoder, Limits, WORKSPACE_WORDS_MAX},
    stream::Status,
};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    // The application admits one MiB for each of the compressed input and the expanded output.
    const LIMIT: usize = 1 << 20;
    let mut decoder = Decoder::new(
        vec![0; WORKSPACE_WORDS_MAX],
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
        if at_end && progress.status != Status::Output {
            decoder.finish()?;
            break;
        }
    }
    io::stdout().lock().write_all(&staged)?;
    Ok(())
}
