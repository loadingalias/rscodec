//! Decodes each input as a Brotli stream in three ways: one call, a session of short pieces and outputs, and
//! `decode_at` into one buffer. Each way must give the same bytes and the same end. Google's decoder must agree
//! where the output limit cannot hide a difference. The README gives each rule.

#![no_main]

use brotlic::{BrotliDecoder, decode::DecoderInfo};
use libfuzzer_sys::fuzz_target;
use rscodec::{
    brotli::{Decoder, Error, TABLES_MAX, WINDOW_MAX},
    stream::Status,
};

/// The longest stream of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit of each way. A stream of a few bytes can give GiB.
const OUTPUT_MAX: usize = 256 << 10;
/// No call reaches this work limit, so only the stream and the output limit end a decode.
const WORK: usize = usize::MAX;
/// The input pieces of the session and of `decode_at`, and the outputs of the session.
const PIECE: usize = 7;
const PIECE_AT: usize = 5;
const SLICE: usize = 13;
/// More calls than a decode needs: each call with input or room reads or writes a byte, or ends the decode.
const CALLS_MAX: usize = 1 << 17;

/// How a decode of this crate ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// The stream ended after this many bytes of input.
    Done(usize),
    /// The decoder read the whole input and needs more.
    Input,
    /// The output reached `OUTPUT_MAX`, and the stream continues.
    Full,
    /// The stream breaks RFC 7932. Each way reads up to the error in other calls, so only the error compares.
    Error(Error),
}

/// How Google's decoder ends, with the same output limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Google {
    Done(usize),
    Input,
    Full,
    Error,
}

fuzz_target!(|stream: &[u8]| {
    if stream.len() > INPUT_MAX {
        return;
    }
    let (out, end) = once(stream);
    for (way, (other, other_end)) in [
        ("a session of 7-byte pieces and 13-byte outputs", session(stream)),
        ("decode_at with 5-byte pieces", into_buffer(stream)),
    ] {
        assert_eq!(other_end, end, "{way} ends as one call does");
        assert!(other == out, "{way} gives the bytes of one call");
    }
    let (theirs, google_end) = google(stream);
    match (end, google_end) {
        (End::Done(read), Google::Done(google_read)) => {
            assert_eq!(read, google_read, "both decoders end the stream at the same byte");
            assert!(out == theirs, "both decoders give the same bytes");
        }
        (End::Done(_), _) | (_, Google::Done(_)) => {
            panic!("only one decoder completes the stream: rscodec {end:?}, Google {google_end:?}")
        }
        // Google decodes ahead of its output, so either decoder can stop at an error that the other has not reached.
        (End::Error(_), _) | (_, Google::Error) => {}
        _ => {
            let common = out.len().min(theirs.len());
            assert!(
                out[..common] == theirs[..common],
                "both decoders give the same bytes: rscodec {end:?}, Google {google_end:?}"
            );
        }
    }
});

/// One call with the whole stream and an output of `OUTPUT_MAX` bytes. A full output gets one more call with no
/// room, which tells a stream that ends there from one that continues.
fn once(stream: &[u8]) -> (Vec<u8>, End) {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; window(stream)]);
    let mut decoder = Decoder::new(&mut tables, &mut window);
    let mut out = vec![0; OUTPUT_MAX];
    let first = match decoder.decode(stream, &mut out, WORK) {
        Ok(progress) => progress,
        Err(error) => return (Vec::new(), End::Error(error)),
    };
    out.truncate(first.written);
    let end = match first.status {
        Status::Done => End::Done(first.read),
        Status::Input => {
            assert_eq!(first.read, stream.len(), "a call that needs input reads all of it");
            End::Input
        }
        Status::Output => {
            assert_eq!(first.written, OUTPUT_MAX, "a call that needs output fills it");
            let next = match decoder.decode(&stream[first.read..], &mut [], WORK) {
                Ok(progress) => progress,
                Err(error) => return (Vec::new(), End::Error(error)),
            };
            let read = first.read + next.read;
            match next.status {
                Status::Done => End::Done(read),
                Status::Input => {
                    assert_eq!(read, stream.len(), "a call that needs input reads all of it");
                    End::Input
                }
                Status::Output => End::Full,
            }
        }
    };
    (out, end)
}

/// A session of `PIECE`-byte input pieces and `SLICE`-byte outputs. Each call gets only the bytes after the last
/// byte read. At the output limit, the calls have no room, as the last call of `once`.
fn session(stream: &[u8]) -> (Vec<u8>, End) {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; window(stream)]);
    let mut decoder = Decoder::new(&mut tables, &mut window);
    let (mut out, mut slice) = (Vec::new(), [0; SLICE]);
    let (mut start, mut end) = (0, 0);
    for _ in 0..CALLS_MAX {
        let room = SLICE.min(OUTPUT_MAX - out.len());
        let progress = match decoder.decode(&stream[start..end], &mut slice[..room], WORK) {
            Ok(progress) => progress,
            Err(error) => return (Vec::new(), End::Error(error)),
        };
        out.extend_from_slice(&slice[..progress.written]);
        start += progress.read;
        match progress.status {
            Status::Done => return (out, End::Done(start)),
            Status::Input => {
                assert_eq!(start, end, "a call that needs input reads all of it");
                if end == stream.len() {
                    return (out, End::Input);
                }
                end = (end + PIECE).min(stream.len());
            }
            Status::Output if room == 0 => return (out, End::Full),
            Status::Output => assert_eq!(progress.written, room, "a call that needs output fills it"),
        }
    }
    panic!("the session passed {CALLS_MAX} calls");
}

/// `decode_at` into one buffer of `OUTPUT_MAX` bytes, in `PIECE_AT`-byte input pieces. The buffer holds the
/// history, so the decoder has no window. A full buffer gets calls with no room, as the last call of `once`.
fn into_buffer(stream: &[u8]) -> (Vec<u8>, End) {
    let mut tables = vec![0; TABLES_MAX];
    let mut decoder = Decoder::new(&mut tables, [0u8; 0]);
    let mut buf = vec![0; OUTPUT_MAX];
    let (mut at, mut start, mut end) = (0, 0, 0);
    for _ in 0..CALLS_MAX {
        let progress = match decoder.decode_at(&stream[start..end], &mut buf, at, WORK) {
            Ok(progress) => progress,
            Err(error) => return (Vec::new(), End::Error(error)),
        };
        at += progress.written;
        start += progress.read;
        match progress.status {
            Status::Done => {
                buf.truncate(at);
                return (buf, End::Done(start));
            }
            Status::Input => {
                assert_eq!(start, end, "a call that needs input reads all of it");
                if end == stream.len() {
                    buf.truncate(at);
                    return (buf, End::Input);
                }
                end = (end + PIECE_AT).min(stream.len());
            }
            Status::Output => {
                assert_eq!(at, OUTPUT_MAX, "a call that needs output fills the buffer");
                if progress.written == 0 {
                    return (buf, End::Full);
                }
            }
        }
    }
    panic!("decode_at passed {CALLS_MAX} calls");
}

/// The window that the header of the stream needs, `1 << WBITS` (RFC 7932 section 9.1). It is the least that `decode`
/// takes, so the ring of the window wraps within the output limit for each WBITS up to 17. A header with no valid WBITS
/// gets the largest window, and the decoder refuses the stream.
fn window(stream: &[u8]) -> usize {
    let Some(&header) = stream.first() else {
        return WINDOW_MAX;
    };
    let wbits = match (header & 1, header >> 1 & 7, header >> 4 & 7) {
        (0, _, _) => 16,
        (_, 0, 0) => 17,
        (_, 0, 1) => return WINDOW_MAX,
        (_, 0, m) => 8 + m,
        (_, n, _) => 17 + n,
    };
    1 << wbits
}

/// Google's decoder in one call with an output of `OUTPUT_MAX` bytes, and one more call with no room after a full
/// output, as `once`.
fn google(stream: &[u8]) -> (Vec<u8>, Google) {
    let mut decoder = BrotliDecoder::new();
    let mut out = vec![0; OUTPUT_MAX];
    let Ok(first) = decoder.decompress(stream, &mut out) else {
        return (Vec::new(), Google::Error);
    };
    out.truncate(first.bytes_written);
    let end = match first.info {
        DecoderInfo::Finished => Google::Done(first.bytes_read),
        DecoderInfo::NeedsMoreInput => Google::Input,
        DecoderInfo::NeedsMoreOutput => match decoder.decompress(&stream[first.bytes_read..], &mut []) {
            Err(_) => Google::Error,
            Ok(next) => match next.info {
                DecoderInfo::Finished => Google::Done(first.bytes_read + next.bytes_read),
                DecoderInfo::NeedsMoreInput => Google::Input,
                DecoderInfo::NeedsMoreOutput => Google::Full,
            },
        },
    };
    (out, end)
}
