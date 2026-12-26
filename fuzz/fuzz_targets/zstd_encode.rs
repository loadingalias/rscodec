//! Encodes each body with the window, long-distance matching, input piece, output size, checksum, declared size, flushes,
//! and level that its first four bytes select. libzstd and the decoder of this crate give the body from each frame. A session that
//! declares the size gives the bytes of one call, and so does an output with no byte to spare.

#![no_main]

mod session;

use std::io::Read as _;

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::Status,
    zstd::{Decoder, Dictionary, EncodeError, Encoder, FrameHeader, Level, Limits, Settings},
};
use session::session;

/// The longest body: past one block of 128 KiB.
const BODY_MAX: usize = 160 << 10;
/// The most sync flushes of a session. Each ends a block, so a sync after each byte would only write headers.
const SYNCS_MAX: usize = 64;

fuzz_target!(|data: &[u8]| {
    let Some((&[window, piece, output, flags], body)) = data.split_first_chunk() else {
        return;
    };
    if body.len() > BODY_MAX {
        return;
    }
    // From 22 down to -10, without 0.
    let level = 22 - i32::from(flags >> 3);
    let level = Level::new(if level > 0 { level } else { level - 1 });
    let mut settings = Settings::new(level.expect("a level of this version"));
    settings.window_bits = settings.window_bits.min(10 + u32::from(window % 128 % 13));
    settings.long_distance = window > 127;
    settings.checksum = flags & 1 != 0;
    let (declared, sync) = (flags & 2 != 0, flags & 4 != 0);
    // Up to 254 KiB, so a piece can hold several blocks, and an output has room for each block.
    let [mut piece, output] = [piece, output].map(|byte| 1 + 4 * usize::from(byte) * usize::from(byte));
    if sync {
        piece = piece.max(body.len().div_ceil(SYNCS_MAX));
    }

    let mut encoder = Encoder::new(settings, vec![u32::MAX; settings.session_words()])
        .expect("a workspace of the size that it gives");
    let mut once = vec![0; settings.bound(body.len())];
    let len = encoder.frame(body, &mut once).expect("the bound holds the frame");
    once.truncate(len);
    check(&once, body, settings.window_bits);

    encoder.reset(declared.then_some(body.len() as u64));
    let encode = |input: &[u8], output: &mut [u8], flush| {
        encoder
            .encode(input, output, flush)
            .expect("a session workspace, and the declared size")
    };
    let frame = session(encode, body, piece, output, sync);
    if declared && !sync {
        assert!(frame == once, "a session gives the bytes of one call");
    } else {
        check(&frame, body, settings.window_bits);
    }

    // The session left other blocks behind.
    let mut exact = vec![0; len];
    assert_eq!(
        encoder.frame(body, &mut exact[1..]),
        Err(EncodeError::Output),
        "an output that is one byte short"
    );
    assert_eq!(
        encoder.frame(body, &mut exact),
        Ok(len),
        "an output of the length of the frame"
    );
    assert!(exact == once, "each output gives the same bytes");
});

/// Checks that libzstd and the decoder of this crate give `body` in the window of the encoder. A match older than the
/// window gives an error.
fn check(frame: &[u8], body: &[u8], window_bits: u32) {
    let mut theirs = Vec::with_capacity(body.len());
    let mut decoder = zstd::stream::read::Decoder::with_buffer(frame).expect("a decoder of libzstd");
    decoder.window_log_max(window_bits).expect("a window of the format");
    decoder.read_to_end(&mut theirs).expect("libzstd reads the frame");
    assert!(theirs == body, "libzstd gives the body");

    let limits = Limits {
        window_bytes_max: 1 << window_bits,
        work_max: u64::MAX,
    };
    let header = FrameHeader::read(frame, limits.window_bytes_max).expect("a window of the settings");
    let (mut out, mut literals) = (vec![0; body.len()], vec![0; header.literal_bytes_max()]);
    let progress = Decoder::new()
        .decode(frame, &mut out, &mut literals, Dictionary::None, limits)
        .expect("the frame follows RFC 8878");
    assert_eq!(
        (progress.read, progress.written, progress.status),
        (frame.len(), body.len(), Status::Done),
        "the decoder reads the whole frame"
    );
    assert!(out == body, "the decoder of this crate gives the body");
}
