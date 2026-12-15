//! Encodes each body at the quality, window, input piece, output size, and flush that its first four bytes select.
//! Without sync flushes, a session gives the bytes of one call. The decoder of this crate, with the window of the
//! encoder, and Google's decoder give the body from each stream.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::{
    brotli::{Decoder, Encoder, Flush, Quality, TABLES_MAX},
    stream::Status,
};

type Lent = Encoder<Vec<u32>, Vec<u8>>;

/// The longest body: past 128 KiB, where qualities 5 and 6 change to their long match table.
const BODY_MAX: usize = 160 << 10;
/// The most sync flushes of a session. Each ends a meta-block, so a sync after each byte would only build codes.
const SYNCS_MAX: usize = 64;
/// More calls than a session needs: each call reads or writes a byte, or ends the stream.
const CALLS_MAX: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    let Some((&[q, w, p, o], body)) = data.split_first_chunk() else {
        return;
    };
    if body.len() > BODY_MAX {
        return;
    }
    let quality = [Quality::Q4, Quality::Q5, Quality::Q6][usize::from(q % 3)];
    let window_bits = 10 + u32::from(w % 15);
    let output = 1 + usize::from(o % 64);
    let sync = o & 0x80 != 0;
    let mut piece = 1 + usize::from(p) * usize::from(p);
    if sync {
        piece = piece.max(body.len().div_ceil(SYNCS_MAX));
    }
    let mut encoder = Lent::new(
        quality,
        window_bits,
        vec![0; Lent::words(quality)],
        vec![0; Lent::bytes(quality, window_bits)],
    )
    .expect("buffers of the sizes that the encoder gives");
    let mut once = vec![0; Lent::bound(body.len())];
    let progress = encoder.encode(body, &mut once, Flush::Finish);
    assert_eq!(
        (progress.read, progress.status),
        (body.len(), Status::Done),
        "one call with an output of the bound reads the body and ends the stream"
    );
    once.truncate(progress.written);
    check(&once, body, window_bits);
    encoder.reset();
    let pieces = session(&mut encoder, body, piece, output, sync);
    if sync {
        check(&pieces, body, window_bits);
    } else {
        assert!(pieces == once, "a session gives the bytes of one call");
    }
});

/// The stream of a session that gives the body in pieces of `piece` bytes and has outputs of `output` bytes. With
/// `sync`, each piece but the last ends with a sync flush. A call after a full output gives the unread input and
/// the same flush again.
fn session(encoder: &mut Lent, body: &[u8], piece: usize, output: usize, sync: bool) -> Vec<u8> {
    let (mut stream, mut buffer) = (Vec::new(), vec![0; output]);
    let (mut at, mut end, mut status, mut flush) = (0, 0, Status::Input, Flush::None);
    for _ in 0..CALLS_MAX {
        // A new piece follows a call that read all of its input and completed its flush.
        if status == Status::Input {
            end = (at + piece).min(body.len());
            flush = match (end == body.len(), sync) {
                (true, _) => Flush::Finish,
                (false, true) => Flush::Sync,
                (false, false) => Flush::None,
            };
        }
        let progress = encoder.encode(&body[at..end], &mut buffer, flush);
        stream.extend_from_slice(&buffer[..progress.written]);
        at += progress.read;
        status = progress.status;
        match status {
            Status::Done => {
                assert_eq!(at, body.len(), "the session reads the whole body");
                return stream;
            }
            Status::Input => assert_eq!(at, end, "a call that needs input reads all of it"),
            Status::Output => assert_eq!(progress.written, output, "a call that needs output fills it"),
        }
    }
    panic!("the session passed {CALLS_MAX} calls");
}

/// Checks that this crate's decoder, with the window of the encoder, and Google's decoder give `body`. A match
/// older than the window gives other bytes or an error.
fn check(stream: &[u8], body: &[u8], window_bits: u32) {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; 1 << window_bits]);
    let mut out = vec![0; body.len() + 1];
    let progress = Decoder::new(&mut tables, &mut window)
        .decode(stream, &mut out, usize::MAX)
        .expect("the stream follows RFC 7932 in the window of the encoder");
    assert_eq!(
        (progress.read, progress.status),
        (stream.len(), Status::Done),
        "the decoder reads the whole stream"
    );
    assert!(
        out[..progress.written] == *body,
        "the decoder of this crate gives the body"
    );
    let mut theirs = vec![0; body.len() + 1];
    let len = brotlic::decompress(stream, &mut theirs).expect("Google's decoder reads the stream");
    assert!(theirs[..len] == *body, "Google's decoder gives the body");
}
