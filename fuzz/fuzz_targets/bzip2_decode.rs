//! Decodes each input as a bzip2 file in three ways: one call, a session of 7-byte pieces and 1-byte outputs, and a
//! session whose pieces have room for a group of codes and for some runs. Each way must give the same bytes and the same
//! end. bzip2 1.0.8 must give the same bytes, or also refuse the file.
//! The tests in `src/bzip2/` compare each kernel with a plain model.

#![no_main]

use bzip2::{Decompress, Status as State};
use libfuzzer_sys::fuzz_target;
use rscodec::{
    bzip2::{Decoder, ErrorKind, Limits, WORKSPACE_WORDS_MAX},
    stream::Status,
};

/// The longest file of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit. A file of 40 bytes can give 45 MB.
const OUTPUT_MAX: usize = 256 << 10;

/// The end of the file, or the cause and the offset of its refusal.
type End = Result<(), (ErrorKind, u64)>;

fn run(decoder: &mut Decoder<Vec<u32>>, file: &[u8], piece: usize, room: usize) -> (Vec<u8>, End) {
    let mut buffer = vec![0; room];
    let (mut out, mut read) = (Vec::new(), 0);
    loop {
        let progress = match decoder.decode(&file[read..file.len().min(read + piece)], &mut buffer, usize::MAX) {
            Ok(progress) => progress,
            Err(error) => {
                out.extend_from_slice(&buffer[..error.written]);
                return (out, Err((error.kind, error.offset)));
            }
        };
        read += progress.read;
        out.extend_from_slice(&buffer[..progress.written]);
        if read == file.len() && progress.status != Status::Output {
            return (out, decoder.finish().map_err(|error| (error.kind, error.offset)));
        }
        assert!(progress.read != 0 || progress.written != 0, "a call without progress");
    }
}

/// The bytes that bzip2 gives for the streams of a file, at most one more than the limit. `None` is a refusal.
fn reference(mut file: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(OUTPUT_MAX + 1);
    loop {
        let mut stream = Decompress::new(false);
        let state = stream.decompress_vec(file, &mut out).ok()?;
        if out.len() > OUTPUT_MAX {
            return Some(out);
        }
        if state != State::StreamEnd {
            return None;
        }
        file = &file[usize::try_from(stream.total_in()).expect("a file fits a length")..];
        if file.is_empty() {
            return Some(out);
        }
    }
}

fuzz_target!(|file: &[u8]| {
    if file.len() > INPUT_MAX {
        return;
    }
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: OUTPUT_MAX as u64,
    };
    let mut decoder = Decoder::new(vec![0; WORKSPACE_WORDS_MAX], limits);
    let (out, end) = run(&mut decoder, file, INPUT_MAX, OUTPUT_MAX);
    for (piece, room) in [(7, 1), (211, 300)] {
        decoder.reset();
        let (other, other_end) = run(&mut decoder, file, piece, room);
        assert_eq!(other_end, end, "a session of {room}-byte outputs ends as one call does");
        assert!(
            other == out,
            "a session of {room}-byte outputs gives the bytes of one call"
        );
    }
    match (reference(file), end) {
        (Some(bytes), Ok(())) => assert!(bytes == out, "bzip2 gives other bytes"),
        (Some(bytes), Err((ErrorKind::OutputLimit, _))) => {
            assert!(
                bytes.len() > OUTPUT_MAX && bytes.starts_with(&out),
                "bzip2 gives other bytes"
            );
        }
        (None, Err((kind, _))) => assert_ne!(kind, ErrorKind::OutputLimit, "bzip2 gives fewer bytes"),
        (bytes, end) => panic!(
            "bzip2 gives {:?} bytes, and rscodec {end:?}",
            bytes.map(|bytes| bytes.len())
        ),
    }
});
