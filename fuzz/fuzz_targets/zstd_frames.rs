//! Builds a body from each input, has libzstd write it as one frame, and decodes the frame in two ways: one call
//! into an exact destination, and a session of short pieces and outputs. Each way must give the body. The README
//! gives each rule.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::Status,
    zstd::{Decoder, Dictionary, FrameHeader, Limits},
};
use zstd::zstd_safe::{CParameter, ParamSwitch};

/// The longest body: more than one block of 128 KiB.
const BODY_MAX: usize = 160 << 10;
const LIMITS: Limits = Limits {
    window_bytes_max: 8 << 20,
    work_max: u64::MAX,
};
/// The levels of the frames: the fast negative levels, and each strategy of libzstd.
const LEVELS: [i32; 8] = [-5, -1, 1, 3, 5, 9, 15, 19];

fuzz_target!(|data: &[u8]| {
    let [level, flags, program @ ..] = data else {
        return;
    };
    let body = body(program);
    let mut compressor =
        zstd::bulk::Compressor::new(LEVELS[usize::from(*level) % LEVELS.len()]).expect("a level of libzstd");
    let mut set = |parameter| compressor.set_parameter(parameter).expect("a parameter of libzstd");
    set(CParameter::ChecksumFlag(flags & 1 != 0));
    set(CParameter::ContentSizeFlag(flags & 2 != 0));
    // Raw literals send every literal through the copies of the sequence loop.
    if flags & 4 != 0 {
        set(CParameter::LiteralCompressionMode(ParamSwitch::Disable));
    }
    // A window below the body makes the session wrap its history.
    if flags & 8 != 0 {
        set(CParameter::WindowLog(10 + u32::from(flags >> 4) % 8));
    }
    let frame = compressor.compress(&body).expect("a frame of libzstd");

    let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("the header of a frame of libzstd");
    let mut decoder = Decoder::new();
    // An exact destination: the last sequences have no room after them.
    let mut output = vec![0; body.len()];
    let mut literals = vec![0; header.literal_bytes_max()];
    let done = decoder
        .decode(&frame, &mut output, &mut literals, Dictionary::None, LIMITS)
        .expect("one call decodes a frame of libzstd");
    assert_eq!(
        (done.read, done.written),
        (frame.len(), body.len()),
        "one call reads the frame and writes the body"
    );
    assert!(output == body, "one call gives the body");

    let limit = body.len() as u64;
    let mut workspace = vec![0; header.session_bytes(limit).expect("the session workspace")];
    let mut session = decoder.session(&mut workspace, Dictionary::None, limit, LIMITS);
    // The piece and the output size change with the input, so block boundaries fall at each position.
    let (piece, slice) = (1 + usize::from(*level) % 97, 1 + usize::from(*flags) % 131);
    let (mut at, mut written) = (0, 0);
    loop {
        let end = (written + slice).min(output.len());
        let progress = session
            .decode(
                &frame[at..(at + piece).min(frame.len())],
                &mut output[written..end],
                u64::MAX,
            )
            .expect("the session decodes a frame of libzstd");
        at += progress.read;
        written += progress.written;
        if progress.status == Status::Done {
            break;
        }
        assert!(
            at < frame.len() || written < body.len(),
            "the session ends at the end of the frame"
        );
    }
    session.finish().expect("a verified frame");
    assert_eq!(
        (at, written),
        (frame.len(), body.len()),
        "the session reads the frame and writes the body"
    );
    assert!(output == body, "the session gives the body");
});

/// A body with matches and literal runs, from a program of two-byte steps. An even first byte adds literals that
/// start at the second byte. An odd first byte copies from a distance that the second byte gives. So the encoder
/// finds matches at each length and distance, also repeats and overlaps.
fn body(program: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(BODY_MAX);
    for &[op, value] in program.as_chunks::<2>().0 {
        let count = 1 + usize::from(op >> 1) * (1 + usize::from(value & 3) * 7);
        if op & 1 == 0 {
            // A run of bytes that rise by a small step: few symbols, so the literals take a Huffman table.
            body.extend((0..count.min(64)).map(|i| value.wrapping_add((i % 5) as u8)));
        } else if !body.is_empty() {
            let distance = 1 + (usize::from(value) << (op >> 5)) % body.len();
            for _ in 0..count {
                body.push(body[body.len() - distance]);
            }
        }
        if body.len() >= BODY_MAX {
            body.truncate(BODY_MAX);
            break;
        }
    }
    body
}
