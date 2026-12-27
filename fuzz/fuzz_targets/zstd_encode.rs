//! Encodes each body with the window, dictionary, long-distance matching, input piece, output size, checksum, declared
//! size, flushes, and level that its first four bytes select. libzstd and the decoder of this crate give the body from each
//! frame. A session that declares the size gives the bytes of one call, and so does an output with no byte to spare. A body
//! can also go many times in an input of several parts.

#![no_main]

mod session;

use std::{io::Read as _, ops::Deref};

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::Status,
    zstd::{Decoder, Dictionary, EncodeError, Encoder, EncoderDictionary, FrameHeader, Level, Limits, Settings},
};
use session::session;

/// The longest body: past one block of 128 KiB.
const BODY_MAX: usize = 160 << 10;
/// The least input that goes in parts. A part has 256 KiB or more.
const PARTS_MIN: usize = 600 << 10;
/// The most sync flushes of a session. Each ends a block, so a sync after each byte would only write headers.
const SYNCS_MAX: usize = 64;
/// A dictionary of libzstd, and the length of its header and its tables. Its last distances and its content are after them.
const TRAINED: &[u8] = include_bytes!("../../tests/data/zstd/records.dict");
const TABLES: usize = 109;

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

    // A dictionary has the first quarter of the body, and the frame has the others.
    let kind = window % 128 / 13;
    let (content, body) = body.split_at(if kind < 5 { 0 } else { body.len() / 4 });
    let Some(distances) = content.first_chunk::<12>().or((kind < 5).then_some(&[0; 12])) else {
        return;
    };
    let distances = distances.as_chunks().0.iter().map(|bytes| {
        let distance = u32::from_le_bytes(*bytes) as usize % content.len().max(1) + 1;
        u32::try_from(distance)
            .expect("a distance in the content")
            .to_le_bytes()
    });
    let formatted = [
        &TRAINED[..TABLES],
        distances.collect::<Vec<_>>().as_flattened(),
        content,
    ]
    .concat();
    let dictionary = match kind {
        ..5 => Dictionary::None,
        // libzstd reads bytes that start as a formatted dictionary does as one.
        5..8 if content[..4] == TRAINED[..4] => return,
        5..8 => Dictionary::Raw(content),
        _ => Dictionary::Formatted(&formatted),
    };
    let check = |frame: &[u8]| check(frame, body, dictionary, settings.window_bits);

    let words = vec![u32::MAX; settings.dictionary_words(content.len())];
    let ready = EncoderDictionary::new(settings, dictionary, words).expect("a dictionary that follows RFC 8878");
    let words = vec![u32::MAX; ready.encoder_words()];
    let size = "a workspace of the size that it gives";
    let (cuts, flags) = ([piece, output], [declared, sync]);
    if let Dictionary::None = dictionary {
        let mut encoder = Encoder::new(settings, words).expect(size);
        frames(&mut encoder, body, settings.bound(body.len()), cuts, flags, check);
        if kind == 4 {
            parts(&mut encoder, settings, body);
        }
    } else {
        let mut encoder = Encoder::with_dictionary(&ready, words).expect(size);
        frames(&mut encoder, body, settings.bound(body.len()), cuts, flags, check);
    }
});

/// Encodes the body in one call, in a session, and in an output with no byte to spare, and gives the frames to `check`.
fn frames<D: Deref<Target = EncoderDictionary<B>>, B: AsRef<[u32]>>(
    encoder: &mut Encoder<Vec<u32>, D>,
    body: &[u8],
    bound: usize,
    [piece, output]: [usize; 2],
    [declared, sync]: [bool; 2],
    check: impl Fn(&[u8]),
) {
    let mut once = vec![0; bound];
    let len = encoder.frame(body, &mut once).expect("the bound holds the frame");
    once.truncate(len);
    check(&once);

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
        check(&frame);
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
}

/// Encodes the parts of an input that has the body many times, and checks the frame of them.
fn parts(encoder: &mut Encoder<Vec<u32>>, settings: Settings, body: &[u8]) {
    let input = body.repeat(PARTS_MIN.div_ceil(body.len().max(1)));
    let mut out = vec![0; settings.part_bound(input.len())];
    let mut frame = Vec::new();
    for index in 0..settings.parts(input.len()) {
        let len = encoder.part(&input, index, &mut out);
        frame.extend_from_slice(&out[..len.expect("the bound holds each part")]);
    }
    check(&frame, &input, Dictionary::None, settings.window_bits);
}

/// Checks that libzstd and the decoder of this crate give `body` in the window of the encoder, after `dictionary`. A match
/// older than the window gives an error.
fn check(frame: &[u8], body: &[u8], dictionary: Dictionary<'_>, window_bits: u32) {
    let mut theirs = Vec::with_capacity(body.len());
    let bytes = match dictionary {
        Dictionary::Raw(bytes) | Dictionary::Formatted(bytes) => bytes,
        Dictionary::None => &[],
    };
    let mut decoder = zstd::stream::read::Decoder::with_dictionary(frame, bytes).expect("a decoder of libzstd");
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
        .decode(frame, &mut out, &mut literals, dictionary, limits)
        .expect("the frame follows RFC 8878");
    assert_eq!(
        (progress.read, progress.written, progress.status),
        (frame.len(), body.len(), Status::Done),
        "the decoder reads the whole frame"
    );
    assert!(out == body, "the decoder of this crate gives the body");
}
