//! Decodes each input as a Zstandard frame in five ways: one call, a session of short pieces and outputs, a session of
//! one piece, the three stages of a frame, and the stages with a `Check`. Each way must end in the same way and give the
//! same bytes.
//! libzstd must accept each frame that this crate accepts, at the same byte with the same bytes. The README gives
//! each rule.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::{Progress, Status},
    zstd::{Check, Decoder, Dictionary, Error, ErrorKind, Frame, FrameHeader, Job, Limits, Sequence, Worker},
};

/// The longest frame of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit of each way. A frame of a few bytes can give GiB.
const OUTPUT_MAX: usize = 512 << 10;
/// No call reaches the work limit, so only the frame, the window, and the output limit end a decode.
const LIMITS: Limits = Limits {
    window_bytes_max: 8 << 20,
    work_max: u64::MAX,
};
/// The short input pieces and outputs of a session.
const PIECE: usize = 7;
const SLICE: usize = 13;
/// More calls than a decode needs: each call with input or room reads or writes a byte, or ends the decode.
const CALLS_MAX: usize = 1 << 18;
/// The checksum of the stages in the last way. Each frame takes it after the frame before it.
static CHECK: Check = Check::new();

/// How a decode of this crate ends: the bytes read and written, or the cause of the refusal. Each way reads up to
/// an error in other calls, so only the cause compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Done(usize, usize),
    Error(ErrorKind),
}

fuzz_target!(|frame: &[u8]| {
    if frame.len() > INPUT_MAX {
        return;
    }
    let (out, result) = once(frame);
    let end = match result {
        Ok(done) => End::Done(done.read, done.written),
        Err(error) => End::Error(error.kind),
    };
    let (other, other_result) = session(frame, PIECE, SLICE);
    let other_end = match other_result {
        Ok(read) => End::Done(read, other.len()),
        Err(error) => End::Error(error.kind),
    };
    assert_eq!(other_end, end, "the session ends as one call does");
    assert!(other == out, "the session gives the bytes of one call");
    let (whole, whole_result) = session(frame, INPUT_MAX, OUTPUT_MAX);
    assert_eq!(
        whole_result, other_result,
        "each split ends in the same way, at the same offset"
    );
    assert!(whole == other, "each split gives the same bytes");
    for check in [None, Some(&CHECK)] {
        let (other, other_result) = stages(frame, check);
        assert_eq!(
            other_result, result,
            "the stages end as one call does, at the same offset"
        );
        assert!(other == out, "the stages give the bytes of one call");
    }

    let theirs = reference(frame);
    match (end, theirs) {
        (End::Done(read, written), Some((size, bytes))) => {
            assert_eq!(read, size, "both decoders end the frame at the same byte");
            assert_eq!(written, bytes.len(), "both decoders give the same count of bytes");
            assert!(out == bytes, "both decoders give the same bytes");
        }
        (End::Done(..), None) => panic!("only rscodec accepts the frame: {end:?}"),
        // This crate refuses what RFC 8878 forbids and libzstd accepts, a window above its limit, a frame that names a
        // dictionary, and a declared size above the output limit: libzstd reads a size of 2^64 - 1 as no size. Any
        // other refusal of a frame that libzstd accepts is a defect.
        (End::Error(kind), Some(_)) => assert!(
            matches!(kind, ErrorKind::Data | ErrorKind::Window | ErrorKind::Dictionary { .. })
                || (kind == ErrorKind::Output && declared(frame) > OUTPUT_MAX as u64),
            "only libzstd accepts the frame: {kind:?}"
        ),
        (End::Error(_), None) => {}
    }
});

/// One call with the whole input and an output of `OUTPUT_MAX` bytes.
fn once(frame: &[u8]) -> (Vec<u8>, Result<Progress, Error>) {
    let mut out = vec![0; OUTPUT_MAX];
    let mut literals = vec![0; literals(frame)];
    let result = Decoder::new().decode(frame, &mut out, &mut literals, Dictionary::None, LIMITS);
    if let Ok(done) = result {
        assert_eq!(done.status, Status::Done, "one call ends the frame");
    }
    out.truncate(result.map_or(0, |done| done.written));
    (out, result)
}

/// The three stages of the frame on this thread, with the output of `once`. Two jobs are in flight, and each
/// block takes the other of two workers, so a block that repeats a table finds another table in its worker.
/// With `check`, this thread hashes the output after each block, and `finish` hashes the rest.
fn stages(frame: &[u8], check: Option<&'static Check>) -> (Vec<u8>, Result<Progress, Error>) {
    let header = FrameHeader::read(frame, LIMITS.window_bytes_max);
    let mut out = vec![0; OUTPUT_MAX];
    let mut workspaces = [(); 2].map(|()| {
        (
            vec![0; literals(frame)],
            vec![Sequence::default(); header.map_or(0, FrameHeader::sequences_max)],
        )
    });
    let [first, second] = &mut workspaces;
    let mut jobs = [
        Job::new(&mut first.0, &mut first.1),
        Job::new(&mut second.0, &mut second.1),
    ];
    let mut workers = [Worker::new(), Worker::new()];
    let result = match check {
        Some(check) => check.frame(frame, &mut out, Dictionary::None, LIMITS, |stages| {
            drive(stages, &mut jobs, &mut workers, Some(check))
        }),
        None => drive(
            Frame::new(frame, &mut out, Dictionary::None, LIMITS),
            &mut jobs,
            &mut workers,
            None,
        ),
    };
    out.truncate(result.map_or(0, |done| done.written));
    (out, result)
}

fn drive<'a>(
    mut stages: Frame<'a, '_>,
    jobs: &mut [Job<'a>; 2],
    workers: &mut [Worker; 2],
    check: Option<&Check>,
) -> Result<Progress, Error> {
    let (mut planned, mut executed) = (0, 0);
    loop {
        while planned - executed < 2 && stages.plan(&mut jobs[planned % 2]) {
            jobs[planned % 2].decode(&mut workers[planned % 2]);
            planned += 1;
        }
        if executed == planned || !stages.execute(&mut jobs[executed % 2]) {
            break;
        }
        executed += 1;
        if let Some(check) = check {
            check.hash(0);
        }
    }
    let [worker, _] = workers;
    let [job, _] = jobs;
    stages.finish(worker, job)
}

/// A session of input pieces and outputs with these lengths, and with the output limit of `once`. Each call gets only
/// the bytes after the last byte read. At the end of the input, `finish` gives the refusal of a short frame.
fn session(frame: &[u8], piece: usize, room: usize) -> (Vec<u8>, Result<usize, Error>) {
    let bytes = FrameHeader::read(frame, LIMITS.window_bytes_max)
        .ok()
        .and_then(|header| header.session_bytes(OUTPUT_MAX as u64).ok())
        .unwrap_or(0);
    let mut workspace = vec![0; bytes];
    let mut decoder = Decoder::new();
    let mut session = decoder.session(&mut workspace, Dictionary::None, OUTPUT_MAX as u64, LIMITS);
    let (mut out, mut slice) = (Vec::new(), vec![0; room]);
    let (mut start, mut end) = (0, 0);
    for _ in 0..CALLS_MAX {
        let progress = match session.decode(&frame[start..end], &mut slice, u64::MAX) {
            Ok(progress) => progress,
            Err(error) => return (Vec::new(), Err(error)),
        };
        out.extend_from_slice(&slice[..progress.written]);
        start += progress.read;
        match progress.status {
            Status::Done => return (out, Ok(start)),
            Status::Input => {
                assert_eq!(start, end, "a call that needs input reads all of it");
                if end == frame.len() {
                    let error = session.finish().expect_err("a frame that needs input is short");
                    return (Vec::new(), Err(error));
                }
                end = (end + piece).min(frame.len());
            }
            Status::Output => assert_eq!(progress.written, room, "a call that needs output fills it"),
        }
    }
    panic!("the session passed {CALLS_MAX} calls");
}

/// The content size that the header of the frame declares, or zero for none.
fn declared(frame: &[u8]) -> u64 {
    match FrameHeader::read(frame, LIMITS.window_bytes_max) {
        Ok(FrameHeader::Data {
            content_bytes: Some(bytes),
            ..
        }) => bytes,
        _ => 0,
    }
}

/// The literals workspace that the header of the frame gives, or none for a header that this crate refuses.
fn literals(frame: &[u8]) -> usize {
    FrameHeader::read(frame, LIMITS.window_bytes_max).map_or(0, FrameHeader::literal_bytes_max)
}

/// libzstd on the first frame of the input, with the output limit of `once`: the size of the frame and its bytes,
/// or `None` for a frame that libzstd refuses.
fn reference(frame: &[u8]) -> Option<(usize, Vec<u8>)> {
    let size = zstd::zstd_safe::find_frame_compressed_size(frame).ok()?;
    let mut out = vec![0; OUTPUT_MAX];
    let written = zstd::zstd_safe::decompress(&mut out[..], &frame[..size]).ok()?;
    out.truncate(written);
    Some((size, out))
}
