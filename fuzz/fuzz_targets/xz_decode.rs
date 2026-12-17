//! Decodes each input as an XZ stream in two ways: one call, and a session of 7-byte pieces and 1-byte outputs. Both
//! ways must give the same bytes and the same end. The decoder keeps up to 21 input bytes between calls, so the symbol
//! kernel of the target decodes nearly each symbol in both ways: the session moves each call boundary.
//! `src/xz/lzma/tests.rs` compares each kernel with the portable loop.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::Status,
    xz::{BlockChecks, Decoder, ErrorKind, Limits},
};

/// The longest stream of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit of each way. A stream of a few bytes can give MiB.
const OUTPUT_MAX: usize = 256 << 10;
/// The largest dictionary that a stream can use. A larger one ends both ways with the same error.
const WINDOW: usize = 1 << 20;
/// The input pieces of the session.
const PIECE: usize = 7;
/// More calls than a decode needs: each call with input or room reads or writes a byte, or ends the decode.
const CALLS_MAX: usize = 1 << 20;

/// How a decode ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// The stream ended after this many bytes of input.
    Done(usize),
    /// The decoder read the whole input and needs more.
    Input,
    /// The stream is malformed or passes a limit. Each way reads up to the error in other calls, so only the kind and
    /// the offset compare.
    Error(ErrorKind, u64),
}

fn decoder() -> Decoder<Vec<u8>> {
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: OUTPUT_MAX as u64,
    };
    Decoder::with_checks(vec![0; WINDOW], limits, BlockChecks::AllowNone)
}

fn once(stream: &[u8]) -> (Vec<u8>, End) {
    let mut out = vec![0; OUTPUT_MAX];
    match decoder().decode(stream, &mut out, usize::MAX) {
        Ok(progress) => {
            out.truncate(progress.written);
            let end = match progress.status {
                Status::Done => End::Done(progress.read),
                Status::Input => End::Input,
                Status::Output => unreachable!("the output holds the output limit"),
            };
            (out, end)
        }
        Err(error) => (Vec::new(), End::Error(error.kind, error.offset)),
    }
}

fn session(stream: &[u8]) -> (Vec<u8>, End) {
    let mut decoder = decoder();
    let (mut out, mut read) = (Vec::new(), 0);
    for _ in 0..CALLS_MAX {
        let mut byte = [0];
        let input = &stream[read..stream.len().min(read + PIECE)];
        match decoder.decode(input, &mut byte, usize::MAX) {
            Ok(progress) => {
                read += progress.read;
                out.extend_from_slice(&byte[..progress.written]);
                match progress.status {
                    Status::Done => return (out, End::Done(read)),
                    Status::Input if read == stream.len() => return (out, End::Input),
                    Status::Input | Status::Output => {}
                }
            }
            Err(error) => return (Vec::new(), End::Error(error.kind, error.offset)),
        }
    }
    unreachable!("each call reads or writes a byte, or ends the decode")
}

fuzz_target!(|stream: &[u8]| {
    if stream.len() > INPUT_MAX {
        return;
    }
    let (out, end) = once(stream);
    let (other, other_end) = session(stream);
    assert_eq!(other_end, end, "a session of 1-byte outputs ends as one call does");
    assert!(other == out, "a session of 1-byte outputs gives the bytes of one call");
});
