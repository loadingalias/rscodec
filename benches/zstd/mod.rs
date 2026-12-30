//! Each group of `encode.rs` and `decode.rs` compares codecs on the same inputs. `turns.rs` has the method.

#[path = "../common/corpus.rs"]
mod corpus;
mod decode;
mod encode;
#[path = "../../examples/zstd_parts/pool.rs"]
mod parts;
#[path = "../../examples/zstd_threads/pool.rs"]
mod pool;
#[path = "../common/turns.rs"]
mod turns;

use turns::{Clock, Entry, Input};

/// The input and the output of each session call.
const PIECE_BYTES: usize = 4096;

/// The name of a codec, and what codes one input into a buffer and gives the length of the output.
type Codec = (&'static str, Box<dyn FnMut(&'static [u8], &mut Vec<u8>) -> usize>);

fn codec(name: &'static str, code: impl FnMut(&'static [u8], &mut Vec<u8>) -> usize + 'static) -> Codec {
    (name, Box::new(code))
}

fn input(name: String, entries: impl FnOnce(&mut Clock) -> Vec<Entry> + Send + 'static) -> Input {
    (name, Box::new(entries))
}

/// Codes an input in pieces of [`PIECE_BYTES`]. A step takes a piece of the input, which is the last one or not, and a piece
/// of the output. It gives the bytes that it read and wrote, and whether the output is complete.
fn pieces(input: &[u8], out: &mut [u8], mut step: impl FnMut(&[u8], &mut [u8], bool) -> (usize, usize, bool)) -> usize {
    let (mut read, mut written) = (0, 0);
    loop {
        let piece = &input[read..input.len().min(read + PIECE_BYTES)];
        let last = read + piece.len() == input.len();
        let end = out.len().min(written + PIECE_BYTES);
        let (taken, given, done) = step(piece, &mut out[written..end], last);
        read += taken;
        written += given;
        if done {
            return written;
        }
    }
}

pub(super) fn main() {
    let groups = encode::GROUPS.into_iter().chain(decode::GROUPS);
    turns::compare(&groups.collect::<Vec<_>>());
}
