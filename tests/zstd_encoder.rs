//! Contracts of the Zstandard encoder. Each frame must decode to its input with libzstd and with the decoder of this
//! crate. A session must give the bytes of one call.

#![cfg(feature = "zstd")]

use rscodec::{
    stream::{Progress, Status},
    zstd::{Decoder, Dictionary, EncodeError, Encoder, Flush, FrameHeader, Level, Limits, Settings},
};

/// The windows of level 1: the smallest, one below a block, and the largest.
const WINDOWS: [u32; 3] = [10, 16, 19];

/// The most calls of one session. An encoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 22;

fn settings(window_bits: u32, checksum: bool) -> Settings {
    let mut settings = Settings::new(Level::new(1).expect("this version encodes level 1"));
    settings.window_bits = window_bits;
    settings.checksum = checksum;
    settings
}

/// An encoder in a workspace that holds data of an earlier use.
fn encoder(settings: Settings) -> Encoder<Vec<u32>> {
    Encoder::new(settings, vec![u32::MAX; settings.session_words()]).expect("a workspace of the size that it gives")
}

/// The frame of one call with an output of the bound.
fn once(settings: Settings, input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; settings.bound(input.len())];
    let len = encoder(settings).frame(input, &mut out);
    out.truncate(len.expect("the bound holds the frame"));
    out
}

/// The frame of a session that gives the input in pieces of `piece` bytes and has outputs of `output` bytes.
/// Each piece ends with `flush`. Each call after a full output gives the unread input again.
fn session(encoder: &mut Encoder<Vec<u32>>, input: &[u8], piece: usize, output: usize, flush: Flush) -> Vec<u8> {
    let mut frame = Vec::new();
    let mut buffer = vec![0; output];
    let (mut at, mut end) = (0, piece.min(input.len()));
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let flush = if end == input.len() { Flush::Finish } else { flush };
        let progress = encoder.encode(&input[at..end], &mut buffer, flush);
        let Progress { read, written, status } = progress.expect("a session workspace, and the declared size");
        frame.extend_from_slice(&buffer[..written]);
        at += read;
        match status {
            Status::Done => break,
            Status::Output => assert_eq!(written, output, "a call that needs output fills it"),
            Status::Input => {
                assert_eq!(at, end, "a call that needs input reads all of it");
                if flush == Flush::Sync {
                    assert!(
                        decode(&frame, 19, at).0 == input[..at],
                        "a flush gives the input so far"
                    );
                }
                end = (at + piece).min(input.len());
            }
        }
    }
    assert_eq!(at, input.len(), "the session reads the whole input");
    frame
}

/// What the decoder of this crate gives for `frame` with a window limit of `window_bits`, and its last status.
fn decode(frame: &[u8], window_bits: u32, len: usize) -> (Vec<u8>, Status) {
    let limits = Limits {
        window_bytes_max: 1 << window_bits,
        work_max: u64::MAX,
    };
    let header = FrameHeader::read(frame, limits.window_bytes_max).expect("a window inside the settings");
    let mut workspace = vec![0; header.session_bytes(len as u64).expect("a standard frame")];
    let mut decoder = Decoder::new();
    let mut session = decoder.session(&mut workspace, Dictionary::None, len as u64, limits);
    let mut out = vec![0; len + 1];
    let progress = session
        .decode(frame, &mut out, u64::MAX)
        .expect("the frame follows RFC 8878");
    assert_eq!(progress.read, frame.len(), "the decoder reads the whole frame");
    out.truncate(progress.written);
    (out, progress.status)
}

/// The guides of this repository.
fn text() -> Vec<u8> {
    [
        include_str!("../README.md"),
        include_str!("../docs/content/deflate.md"),
        include_str!("../docs/content/json.md"),
        include_str!("../docs/content/xml.md"),
        include_str!("../docs/content/base64-and-hex.md"),
        include_str!("../docs/content/brotli.md"),
        include_str!("../docs/content/gzip-and-zlib.md"),
        include_str!("../docs/content/protobuf.md"),
    ]
    .concat()
    .into_bytes()
}

/// Bytes with no structure, from a fixed seed.
fn random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Random bytes that repeat every `period` bytes.
fn far(len: usize, period: usize) -> Vec<u8> {
    random(period, 7).into_iter().cycle().take(len).collect()
}

/// A repeat in which each sixth byte differs, after a start that gives its distance. So a block of 128 KiB needs more
/// sequences than the workspace holds.
fn dense(len: usize) -> Vec<u8> {
    let mut out = far(len, 30_000);
    for (byte, new) in out.iter_mut().skip(31_000).step_by(6).zip(random(len, 9)) {
        *byte = new;
    }
    out
}

/// Data of each kind of block: compressed, raw, and of one repeated byte, with each kind of entropy table.
fn mixed() -> Vec<u8> {
    let text = text();
    [
        &text[..],
        &random(200_000, 3),
        &[0; 300_000],
        &text,
        &dense(300_000),
        b"ab".repeat(70_000).as_slice(),
        &far(200_000, 65_000),
        &random(90_000, 5).iter().map(|byte| byte & 3).collect::<Vec<_>>(),
    ]
    .concat()
}

#[test]
fn a_level_a_window_or_a_workspace_that_the_encoder_does_not_take_is_refused() {
    for level in [-1, 0, 2, 22] {
        assert_eq!(Level::new(level), None, "level {level}");
    }
    for window_bits in [0, 9, 20, 64, u32::MAX] {
        // The caller asks for the sizes before the encoder sees the window.
        let settings = settings(window_bits, false);
        let words = vec![0; settings.session_words().max(settings.bound(1))];
        let refusal = Encoder::new(settings, words).map(drop);
        assert_eq!(refusal, Err(EncodeError::Window), "window bits {window_bits}");
    }
    let settings = settings(17, false);
    let required = settings.frame_words();
    let refusal = Encoder::new(settings, vec![0; required - 1]).map(drop);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));

    // A workspace for one call serves no session, and still serves one call.
    let mut encoder = Encoder::new(settings, vec![0; required]).expect("a workspace for one call");
    let (input, mut out) = (text(), vec![0; settings.bound(text().len())]);
    let required = settings.session_words();
    let refusal = encoder.encode(&input, &mut out, Flush::Finish);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));
    let len = encoder.frame(&input, &mut out).expect("the bound holds the frame");
    assert!(out[..len] == once(settings, &input));
}

#[test]
fn the_bound_holds_each_frame_of_bytes_with_no_structure() {
    for window_bits in WINDOWS {
        let settings = settings(window_bits, true);
        for len in [0, 1, 255, 256, 512, 513, 1025, (1 << 17) + 1, (1 << 20) + 1] {
            let input = random(len, 11);
            let frame = once(settings, &input);
            assert!(decode(&frame, window_bits, len) == (input, Status::Done), "{len} bytes");
        }
    }
}

#[test]
fn an_earlier_frame_changes_no_byte_of_the_next_one() {
    let (input, other) = (mixed(), dense(400_000));
    for window_bits in WINDOWS {
        let settings = settings(window_bits, true);
        let mut encoder = encoder(settings);
        let mut out = vec![0; settings.bound(input.len())];
        let first = once(settings, &input);
        for other in [&other[..], &other[..3000], &input] {
            encoder.frame(other, &mut out).expect("the bound holds the frame");
            let len = encoder.frame(&input, &mut out).expect("the bound holds the frame");
            assert!(out[..len] == first, "window bits {window_bits}");
            // A session that stops in the middle leaves its blocks to no later frame.
            encoder.reset(None);
            encoder
                .encode(other, &mut out[..100], Flush::Sync)
                .expect("a session workspace");
            encoder.reset(Some(input.len() as u64));
            let frame = session(&mut encoder, &input, 70_000, 5000, Flush::None);
            assert!(frame == first, "window bits {window_bits} in a session");
        }
    }
}

#[test]
fn each_split_of_the_input_and_of_the_output_gives_the_bytes_of_one_call() {
    let input = mixed();
    for window_bits in WINDOWS {
        let settings = settings(window_bits, true);
        let mut encoder = encoder(settings);
        for content in [Some(input.len() as u64), None] {
            encoder.reset(content);
            let one = session(
                &mut encoder,
                &input,
                input.len(),
                settings.bound(input.len()),
                Flush::None,
            );
            if content.is_some() {
                assert!(
                    one == once(settings, &input),
                    "a declared size gives the frame of one call"
                );
            }
            assert!(decode(&one, window_bits, input.len()) == (input.clone(), Status::Done));
            for (piece, output) in [
                (1, 1 << 20),
                (777, 1 << 17),
                (1 << 17, 64),
                ((1 << 17) + 1, 9999),
                (1 << 20, 1),
            ] {
                encoder.reset(content);
                let frame = session(&mut encoder, &input, piece, output, Flush::None);
                assert!(
                    frame == one,
                    "window bits {window_bits}, pieces of {piece}, outputs of {output}"
                );
            }
        }
    }
}

#[test]
fn each_sync_flush_gives_the_input_so_far() {
    let input = &mixed()[80_000..420_000];
    for (piece, output) in [(1, 7), (4096, 100), (200_000, 1 << 20)] {
        // The decoder reads each flushed prefix again, so short pieces take a short input.
        let input = &input[..input.len().min(200 * piece)];
        let frame = session(&mut encoder(settings(19, true)), input, piece, output, Flush::Sync);
        assert!(
            decode(&frame, 19, input.len()) == (input.to_vec(), Status::Done),
            "pieces of {piece}"
        );
    }
}

#[test]
fn an_input_that_differs_from_the_declared_size_is_refused_and_the_caller_continues() {
    let input = text();
    let settings = settings(19, false);
    let mut encoder = encoder(settings);
    let mut out = vec![0; settings.bound(input.len())];
    encoder.reset(Some(input.len() as u64 - 1));
    assert_eq!(
        encoder.encode(&input, &mut out, Flush::None),
        Err(EncodeError::ContentSize)
    );
    let short = &input[..input.len() - 2];
    assert_eq!(
        encoder.encode(short, &mut out, Flush::Finish),
        Err(EncodeError::ContentSize)
    );
    let whole = &input[..input.len() - 1];
    let done = encoder
        .encode(whole, &mut out, Flush::Finish)
        .expect("the declared size");
    assert_eq!((done.read, done.status), (whole.len(), Status::Done));
    assert!(out[..done.written] == once(settings, whole));
}

#[test]
fn an_output_shorter_than_the_frame_is_refused_and_the_next_call_gives_the_frame() {
    let text = text();
    for input in [&[][..], &text[..700], &text[..701], &random(300, 5), &[7; 5]] {
        let settings = settings(19, input.len() % 2 == 0);
        let mut encoder = encoder(settings);
        let frame = once(settings, input);
        let mut out = vec![0; frame.len()];
        for len in 0..frame.len() {
            assert_eq!(
                encoder.frame(input, &mut out[..len]),
                Err(EncodeError::Output),
                "{len} bytes"
            );
        }
        assert_eq!(encoder.frame(input, &mut out), Ok(frame.len()));
        assert_eq!(out, frame);
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn libzstd_gives_the_input_of_each_frame() {
    use std::io::Read as _;

    let check = |frame: &[u8], window_bits: u32, input: &[u8]| {
        // The streaming decoder of libzstd keeps only the declared window, and refuses a larger one.
        let mut decoder = zstd::stream::read::Decoder::with_buffer(frame).expect("a decoder");
        decoder.window_log_max(window_bits).expect("a window of the format");
        let mut out = Vec::new();
        let read = decoder.read_to_end(&mut out);
        assert!(
            read.is_ok() && out == input,
            "window bits {window_bits}, {} bytes: {read:?}",
            input.len()
        );
        assert!(decode(frame, window_bits, input.len()) == (input.to_vec(), Status::Done));
    };
    // Each length up to 1,100 bytes passes the limits of the literal streams and of the tables.
    let (text, few) = (text(), random(1100, 5).iter().map(|byte| byte & 5).collect::<Vec<_>>());
    let short = (0..1100).flat_map(|len| [&text[len..2 * len], &few[..len]]);
    let mixed = mixed();
    let past = [
        far(30_000, 1_020),
        far(300_000, (1 << 16) - 10),
        far(1_300_000, (1 << 19) - 10),
    ];
    let long = past.iter().chain([&mixed]).map(Vec::as_slice);
    // Raw blocks for which the encoder found a distance, a tree, or tables, each before a block that would repeat them.
    let mut distance = random(512, 7);
    distance.copy_within(..12, 40);
    distance.extend(distance[472..].repeat(38));
    let mut tree = random(48 << 10, 3);
    for (symbols, bytes) in (212..).zip(tree.chunks_mut(4096)) {
        bytes.iter_mut().for_each(|byte| *byte %= symbols);
    }
    let mut tables = random(128 << 10, 5);
    for (block, gap) in tables.chunks_mut(32 << 10).zip([508, 158, 508, 308]) {
        for bytes in block.chunks_exact_mut(gap) {
            bytes[..8].copy_from_slice(b"the mark");
        }
    }
    let raw = [(&distance, &[10][..]), (&tree, &[12]), (&tables, &[16])];
    for (input, windows) in short
        .map(|input| (input, &WINDOWS[2..]))
        .chain(long.map(|input| (input, &WINDOWS[..])))
        .chain(raw.map(|(input, windows)| (&input[..], windows)))
    {
        for &window_bits in windows {
            let settings = settings(window_bits, input.len() % 2 == 0);
            check(&once(settings, input), window_bits, input);
            let frame = session(&mut encoder(settings), input, 1 << 20, 1 << 20, Flush::None);
            check(&frame, window_bits, input);
        }
    }
}
