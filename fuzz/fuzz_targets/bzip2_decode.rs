//! Decodes each input as a bzip2 file in five ways: one call, a session of 7-byte pieces and 1-byte outputs, a session
//! whose pieces have room for a group of codes and for some runs, and two times with a job for each start. Each way must
//! give the same bytes and the same end. bzip2 1.0.8 must give the same bytes, or also refuse the file.
//! The tests in `src/bzip2/` compare each kernel with a plain model.

#![no_main]

use bzip2::{Decompress, Status as State};
use libfuzzer_sys::fuzz_target;
use rscodec::{
    bzip2::{Decoder, ErrorKind, Job, Limits, Scan, WORKSPACE_WORDS_MAX, Worker},
    stream::Status,
};

/// The longest file of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit. A file of 40 bytes can give 45 MB.
const OUTPUT_MAX: usize = 256 << 10;

/// The end of the file, or the cause and the offset of its refusal.
type End = Result<(), (ErrorKind, u64)>;

/// Gives the decoder the rest of the file in pieces, and appends what it writes.
fn feed(decoder: &mut Decoder<Vec<u32>>, file: &[u8], piece: usize, buffer: &mut [u8], out: &mut Vec<u8>) -> End {
    loop {
        let read = usize::try_from(decoder.position()).expect("a file fits a length");
        let rest = file.get(read..).unwrap_or_default();
        let progress = match decoder.decode(&rest[..rest.len().min(piece)], buffer, usize::MAX) {
            Ok(progress) => progress,
            Err(error) => {
                out.extend_from_slice(&buffer[..error.written]);
                return Err((error.kind, error.offset));
            }
        };
        out.extend_from_slice(&buffer[..progress.written]);
        if progress.read == rest.len() && progress.status != Status::Output {
            return Ok(());
        }
        assert!(progress.read != 0 || progress.written != 0, "a call without progress");
    }
}

fn run(decoder: &mut Decoder<Vec<u32>>, file: &[u8], piece: usize, room: usize) -> (Vec<u8>, End) {
    let mut out = Vec::new();
    let end = feed(decoder, file, piece, &mut vec![0; room], &mut out);
    let finish = |()| decoder.finish().map_err(|error| (error.kind, error.offset));
    (out, end.and_then(finish))
}

/// Decodes the file with a job for each start.
fn stages(decoder: &mut Decoder<Vec<u32>>, worker: &mut Worker<Vec<u32>>, file: &[u8], room: usize) -> (Vec<u8>, End) {
    let (mut scan, mut rest, mut job) = (Scan::new(), file, Job::new(vec![0; room]));
    let mut out = Vec::new();
    while let Some(start) = scan.next(&mut rest) {
        let at = usize::try_from(start.offset()).expect("a file fits a length");
        job.decode(worker, start, &file[at..]);
        if let Err(end) = feed(decoder, &file[..=at], INPUT_MAX, &mut [0; 300], &mut out) {
            return (out, Err(end));
        }
        out.extend_from_slice(decoder.take(&mut job).unwrap_or_default());
    }
    let (last, end) = run(decoder, file, INPUT_MAX, OUTPUT_MAX);
    out.extend_from_slice(&last);
    (out, end)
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
    let mut worker = Worker::new(vec![0; WORKSPACE_WORDS_MAX]);
    for room in [OUTPUT_MAX, 300] {
        decoder.reset();
        let (other, other_end) = stages(&mut decoder, &mut worker, file, room);
        assert_eq!(other_end, end, "jobs of {room} bytes end as one call does");
        assert!(other == out, "jobs of {room} bytes give the bytes of one call");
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
