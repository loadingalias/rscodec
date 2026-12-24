//! Encodes each body at the quality, window, input piece, output size, and flush that its first four bytes select.
//! Without sync flushes, a session gives the bytes of one call. The decoder of this crate, with the window of the
//! encoder, and Google's decoder give the body from each stream.

#![no_main]

mod session;

use libfuzzer_sys::fuzz_target;
use rscodec::{
    brotli::{Decoder, Encoder, Flush, Quality, TABLES_MAX},
    stream::Status,
};
use session::session;

type Lent = Encoder<Vec<u32>, Vec<u8>>;

/// The longest body: past 128 KiB, where qualities 5 and 6 change to their long match table.
const BODY_MAX: usize = 160 << 10;
/// The most sync flushes of a session. Each ends a meta-block, so a sync after each byte would only build codes.
const SYNCS_MAX: usize = 64;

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
    let encode = |input: &[u8], output: &mut [u8], flush| encoder.encode(input, output, flush);
    let pieces = session(encode, body, piece, output, sync);
    if sync {
        check(&pieces, body, window_bits);
    } else {
        assert!(pieces == once, "a session gives the bytes of one call");
    }
});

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
