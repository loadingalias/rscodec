//! Contracts of the Brotli encoder. Each stream must decode to its input with independent decoders: Google's
//! library, mbrotli, burli, and the decoder of this crate. A session must give the bytes of one call.

use rscodec::{
    brotli::{Decoder, Encoder, Flush, Quality, SetupError, TABLES_MAX, WINDOW_MAX},
    stream::Status,
};

type Lent = Encoder<Vec<u32>, Vec<u8>>;

const QUALITIES: [Quality; 3] = [Quality::Q4, Quality::Q5, Quality::Q6];

/// The most calls of one session. An encoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 24;

fn encoder(quality: Quality, window_bits: u32) -> Lent {
    Encoder::new(
        quality,
        window_bits,
        vec![0; Lent::words(quality)],
        vec![0; Lent::bytes(quality, window_bits)],
    )
    .expect("buffers of the sizes that the encoder gives")
}

/// The stream of one call with an output of the bound.
fn once<W: AsMut<[u32]>, B: AsMut<[u8]>>(encoder: &mut Encoder<W, B>, input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; Lent::bound(input.len())];
    let progress = encoder.encode(input, &mut out, Flush::Finish);
    assert_eq!(
        (progress.read, progress.status),
        (input.len(), Status::Done),
        "one call with an output of the bound reads the whole input and ends the stream"
    );
    out.truncate(progress.written);
    out
}

/// The stream of a session that gives the input in pieces of `piece` bytes and has outputs of `output` bytes.
/// Each call after a full output gives the unread input again.
fn session<W: AsMut<[u32]>, B: AsMut<[u8]>>(
    encoder: &mut Encoder<W, B>,
    input: &[u8],
    piece: usize,
    output: usize,
) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut buffer = vec![0; output];
    let (mut at, mut end) = (0, 0);
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        if at == end {
            end = (at + piece).min(input.len());
        }
        let flush = if end == input.len() { Flush::Finish } else { Flush::None };
        let progress = encoder.encode(&input[at..end], &mut buffer, flush);
        stream.extend_from_slice(&buffer[..progress.written]);
        at += progress.read;
        match progress.status {
            Status::Done => break,
            Status::Input => assert_eq!(at, end, "a call that needs input reads all of it"),
            Status::Output => assert_eq!(progress.written, output, "a call that needs output fills it"),
        }
    }
    assert_eq!(at, input.len(), "the session reads the whole input");
    stream
}

/// The bytes that the decoder of this crate gives for `stream`.
fn decode(stream: &[u8], capacity: usize) -> Vec<u8> {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
    let mut out = vec![0; capacity + 1];
    let progress = Decoder::new(&mut tables, &mut window)
        .decode(stream, &mut out, usize::MAX)
        .expect("the stream follows RFC 7932");
    assert_eq!((progress.read, progress.status), (stream.len(), Status::Done));
    out.truncate(progress.written);
    out
}

/// English text with the words of the dictionary: the guides of this repository.
fn text() -> Vec<u8> {
    [
        include_str!("../README.md"),
        include_str!("../docs/content/deflate.md"),
        include_str!("../docs/content/json.md"),
        include_str!("../docs/content/base64-and-hex.md"),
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

/// A sampled signal, like a row of an image: 16-bit samples of a slow wave with noise. The encoder writes such
/// data as meta-blocks of literals.
fn signal(len: usize) -> Vec<u8> {
    let noise = random(len / 2 + 1, 3);
    let mut out: Vec<u8> = (0_u32..)
        .zip(noise)
        .flat_map(|(i, n)| {
            let sample = 1024 + (i % 512).abs_diff(256) * 8 + u32::from(n & 63);
            u16::try_from(sample).expect("a sample is below 3,200").to_le_bytes()
        })
        .collect();
    out.truncate(len);
    out
}

/// Binary records whose high nibble often persists while the low nibble changes.
fn related_bytes() -> Vec<u8> {
    let mut previous = 0;
    random(160_000, 79)
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = if pair[0] < 192 { previous } else { pair[1] & 0xf0 };
            previous = high;
            high | (pair[0] & 0x0f)
        })
        .collect()
}

/// Text, random bytes, far repeats, and a signal cross both finder switch positions and the session lookahead.
/// The encoder changes from a parse to meta-blocks of literals and back.
fn mixed() -> Vec<u8> {
    let text = text();
    [
        random(5_000, 9),
        text.clone(),
        far(100_000, 40_000),
        signal(100_000),
        random(300, 5),
        text,
        related_bytes(),
    ]
    .concat()
}

#[test]
fn a_window_outside_10_to_24_bits_or_a_short_buffer_is_refused() {
    let quality = Quality::Q5;
    let words = || vec![0; Lent::words(quality)];
    let bytes = || vec![0; Lent::bytes(quality, 22)];
    for window_bits in [0, 9, 25, 32] {
        let refusal = Encoder::new(quality, window_bits, words(), bytes()).map(drop);
        assert_eq!(refusal, Err(SetupError::Window), "window bits {window_bits}");
    }
    let refusal = Encoder::new(quality, 22, vec![0; Lent::words(quality) - 1], bytes()).map(drop);
    assert_eq!(refusal, Err(SetupError::Words));
    let refusal = Encoder::new(quality, 22, words(), vec![0; Lent::bytes(quality, 22) - 1]).map(drop);
    assert_eq!(refusal, Err(SetupError::Bytes));
}

#[test]
fn an_output_of_the_bound_holds_each_stream_of_bytes_with_no_structure() {
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 22);
        for len in [0, 1, 2, 3, 100, (1 << 16) + 1, (1 << 20) + 1] {
            encoder.reset();
            let input = random(len, 11);
            let stream = once(&mut encoder, &input);
            assert!(stream.len() <= Lent::bound(len), "{quality:?}, {len} bytes");
            assert_eq!(decode(&stream, len), input, "{quality:?}, {len} bytes");
        }
    }
}

#[test]
fn two_encodes_of_one_input_give_equal_bytes() {
    let (text, other) = (mixed(), random(200_000, 4));
    for quality in QUALITIES {
        let first = once(&mut encoder(quality, 22), &text);
        // The tables of an encoder keep the positions of its earlier streams.
        let mut reused = encoder(quality, 22);
        for input in [&other, &text, &other] {
            once(&mut reused, input);
            reused.reset();
        }
        assert!(once(&mut reused, &text) == first, "{quality:?}");
    }
}

#[test]
fn a_workspace_that_held_an_earlier_encoder_gives_the_bytes_of_a_zeroed_one() {
    // A pool lends the same buffers to each new encoder. The stream passes the switch to the long table, which the
    // encoder clears at its first use, and the entries of the earlier encoder fall inside the window of this stream.
    let text = mixed();
    for quality in QUALITIES {
        let clean = once(&mut encoder(quality, 22), &text);
        // The second item of an allocation is as far from the next cache line as an item can be.
        let (mut words, mut bytes) = (vec![0; 1 + Lent::words(quality)], vec![0; 1 + Lent::bytes(quality, 22)]);
        let (words, bytes) = (&mut words[1..], &mut bytes[1..]);
        fn lend<'a>(
            quality: Quality,
            words: &'a mut [u32],
            bytes: &'a mut [u8],
        ) -> Encoder<&'a mut [u32], &'a mut [u8]> {
            Encoder::new(quality, 22, words, bytes).expect("buffers of the sizes that the encoder gives")
        }
        once(&mut lend(quality, words, bytes), &text);
        let one_call = once(&mut lend(quality, words, bytes), &text);
        assert!(one_call == clean, "{quality:?} in one call");
        let pieces = session(&mut lend(quality, words, bytes), &text, 4097, 63);
        assert!(pieces == clean, "{quality:?} in a session");
    }
}

#[test]
fn reset_discards_the_unwritten_bytes_of_a_cancelled_stream() {
    let mut enc = encoder(Quality::Q4, 16);
    let prior = far(4096, 64);
    let body = b"The next response has its own body.\n".repeat(32);
    for next in [&[][..], body.as_slice()] {
        let progress = enc.encode(&prior, &mut [0; 1], Flush::Sync);
        assert_eq!(
            (progress.read, progress.written, progress.status),
            (prior.len(), 1, Status::Output)
        );
        enc.reset();
        let stream = session(&mut enc, next, 17, 3);
        assert_eq!(decode(&stream, next.len()), next);
        enc.reset();
    }
}

#[test]
fn reusing_a_workspace_preserves_tied_long_copies() {
    let prefix = random(700, 15);
    let suffix = random(64, 65);
    let mut input = Vec::new();
    for (len, tail) in [
        (350, 1..19),
        (350, 17..28),
        (350, 5..34),
        (700, 2..21),
        (700, 18..31),
        (350, 9..38),
        (700, 10..23),
    ] {
        input.extend_from_slice(&prefix[..len]);
        input.extend_from_slice(&suffix[tail]);
    }
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 22);
        let first = once(&mut encoder, &input);
        assert_eq!(decode(&first, input.len()), input);
        for _ in 0..5 {
            encoder.reset();
            assert_eq!(once(&mut encoder, &input), first, "{quality:?}");
        }
    }
}

#[test]
fn each_split_of_the_input_gives_the_bytes_of_one_call() {
    let input = mixed();
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 22);
        let one = once(&mut encoder, &input);
        for piece in [1, 7, 4096, (1 << 16) + 1, (1 << 17) + 1] {
            encoder.reset();
            let stream = session(&mut encoder, &input, piece, 1 << 20);
            assert!(stream == one, "{quality:?}, pieces of {piece} bytes");
        }
    }
}

#[test]
fn splitting_text_at_the_long_key_change_preserves_the_stream() {
    let text = text();
    let change = 1 << 17;
    let body = &text.repeat((change + 8192_usize).div_ceil(text.len()))[..change + 8192];
    let mut encoder = encoder(Quality::Q4, 10);
    let one = once(&mut encoder, body);
    assert_eq!(decode(&one, body.len()), body);
    for piece in [change - 511, change - 1, change, change + 1] {
        encoder.reset();
        assert!(
            session(&mut encoder, body, piece, 63) == one,
            "first piece of {piece} bytes"
        );
    }
}

#[test]
fn splitting_decimal_text_at_the_first_sample_keeps_each_match() {
    let mut input = Vec::new();
    for number in 10_000..11_000 {
        input.extend_from_slice(number.to_string().as_bytes());
        input.push(b',');
    }
    let mut encoder = encoder(Quality::Q4, 10);
    let one = once(&mut encoder, &input);
    assert_eq!(decode(&one, input.len()), input);
    for piece in [1, 511, 512, 513] {
        encoder.reset();
        assert!(
            session(&mut encoder, &input, piece, 63) == one,
            "first piece of {piece} bytes"
        );
    }
}

#[test]
fn finishing_at_a_change_in_literal_context_preserves_the_stream() {
    let prefix = random(1 << 16, 9);
    let input = [prefix.as_slice(), &text()[..4_097]].concat();
    let mut encoder = encoder(Quality::Q5, 22);
    for suffix in [4_095, 4_096, 4_097] {
        let body = &input[..prefix.len() + suffix];
        let one = once(&mut encoder, body);
        encoder.reset();
        let split = session(&mut encoder, body, 4_095, 63);
        assert!(split == one, "a final text piece of {suffix} bytes");
        assert_eq!(decode(&split, body.len()).as_slice(), body);
        encoder.reset();
    }
}

#[test]
fn a_split_inside_a_shared_prefix_keeps_the_longer_copy() {
    let original = random(3_000, 23);
    let other = random(1_000, 31);
    let input = [original.as_slice(), &original[..384], &other, &original].concat();
    let start = original.len() + 384 + other.len();
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 22);
        let one = once(&mut encoder, &input);
        for piece in [1, 255, start + 320, start + 383, start + 385] {
            encoder.reset();
            let stream = session(&mut encoder, &input, piece, 37);
            assert!(stream == one, "{quality:?}, pieces of {piece} bytes");
        }
        assert_eq!(decode(&one, input.len()), input);
    }
}

#[test]
fn each_output_from_1_to_64_bytes_gives_the_bytes_of_one_call() {
    let input = [text(), far(20_000, 3_000)].concat();
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 22);
        let one = once(&mut encoder, &input);
        for output in 1..=64 {
            encoder.reset();
            let stream = session(&mut encoder, &input, 4096, output);
            assert!(stream == one, "{quality:?}, outputs of {output} bytes");
        }
    }
}

#[test]
fn an_output_of_zero_bytes_writes_nothing_and_asks_for_output() {
    let input = text();
    let mut encoder = encoder(Quality::Q5, 22);
    let progress = encoder.encode(&input, &mut [], Flush::Finish);
    assert_eq!((progress.written, progress.status), (0, Status::Output));
    let mut stream = vec![0; Lent::bound(input.len())];
    let rest = encoder.encode(&input[progress.read..], &mut stream, Flush::Finish);
    assert_eq!((progress.read + rest.read, rest.status), (input.len(), Status::Done));
    stream.truncate(rest.written);
    assert_eq!(decode(&stream, input.len()), input);
}

#[test]
fn a_full_output_leaves_later_blocks_with_the_caller() {
    const MIB: usize = 1 << 20;
    let mut input = random(3 * MIB, 37);
    for record in input.as_chunks_mut::<16>().0 {
        for b in &mut *record {
            *b = b' ' + (*b & 63);
        }
        record[0] = 0xff;
    }
    let mut enc = encoder(Quality::Q5, 22);
    let expected = once(&mut enc, &input);
    enc.reset();
    let mut out = vec![0; Lent::bound(input.len())];
    let first = enc.encode(&input, &mut out[..1], Flush::Finish);
    assert_eq!((first.status, first.written), (Status::Output, 1));
    assert!(
        input.len() - first.read >= MIB,
        "a complete later block stays with the caller"
    );
    let rest = enc.encode(&input[first.read..], &mut out[1..], Flush::Finish);
    assert_eq!((rest.status, first.read + rest.read), (Status::Done, input.len()));
    out.truncate(1 + rest.written);
    assert!(out == expected);
    assert_eq!(decode(&out, input.len()), input);
}

#[test]
fn a_sliding_window_gives_the_bytes_of_one_call() {
    // Over 1 MiB with a window of 16 bits, the window of a session slides over the history.
    let input: Vec<u8> = [text(), far(200_000, 50_000), random(100_000, 2)]
        .concat()
        .into_iter()
        .cycle()
        .take(1_300_000)
        .collect();
    for quality in QUALITIES {
        let mut encoder = encoder(quality, 16);
        let one = once(&mut encoder, &input);
        encoder.reset();
        assert!(session(&mut encoder, &input, 4096, 1 << 16) == one, "{quality:?}");
        assert_eq!(decode(&one, input.len()), input, "{quality:?}");
    }
}

#[test]
fn each_sync_flush_gives_the_bytes_so_far_on_a_byte_boundary() {
    let input = mixed();
    for quality in QUALITIES {
        for (piece, output) in [(777, 13), (30_000, 1 << 16)] {
            let mut encoder = encoder(quality, 22);
            let mut stream = Vec::new();
            let mut buffer = vec![0; output];
            let (mut at, mut end, mut status) = (0, 0, Status::Input);
            let mut flush = Flush::Sync;
            for calls in 1.. {
                assert!(calls <= CALLS_MAX);
                // A new piece follows a complete flush. Until then, a call gives the unread input again.
                if status == Status::Input {
                    end = (at + piece).min(input.len());
                    flush = if end == input.len() { Flush::Finish } else { Flush::Sync };
                }
                let progress = encoder.encode(&input[at..end], &mut buffer, flush);
                stream.extend_from_slice(&buffer[..progress.written]);
                at += progress.read;
                status = progress.status;
                if status == Status::Done {
                    break;
                }
                if status == Status::Input {
                    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
                    let mut out = vec![0; at + 1];
                    let decoded = Decoder::new(&mut tables, &mut window).decode(&stream, &mut out, usize::MAX);
                    let decoded = decoded.expect("a flushed stream follows RFC 7932");
                    assert_eq!(
                        (decoded.read, decoded.status),
                        (stream.len(), Status::Input),
                        "{quality:?}: the decoder reads the flushed stream and waits for more"
                    );
                    assert!(
                        out[..decoded.written] == input[..at],
                        "{quality:?}: the bytes before {at}"
                    );
                }
            }
            assert_eq!(
                decode(&stream, input.len()),
                input,
                "{quality:?}, pieces of {piece} bytes"
            );
        }
    }
}

#[cfg(not(target_family = "wasm"))]
mod rivals {
    use super::{QUALITIES, decode, encoder, far, mixed, once, random, related_bytes, signal, text};

    /// The finder clock crosses 4 GiB with recent copies and infrequent binary data on both sides.
    fn check_rollover(quality: super::Quality) {
        use std::io::Read as _;

        use super::{Flush, Status};
        const PIECES: usize = (1 << 16) + 128;
        let zeros = vec![0; 1 << 16];
        let records = random(1 << 16, 71);
        let piece = |i: usize| if i.is_multiple_of(257) { &records } else { &zeros };
        let mut out = vec![0; 1 << 16];
        let mut enc = encoder(quality, 22);
        let mut stream = Vec::new();
        for i in 0..PIECES {
            let mut input = piece(i).as_slice();
            let flush = if i + 1 == PIECES { Flush::Finish } else { Flush::None };
            loop {
                let p = enc.encode(input, &mut out, flush);
                stream.extend_from_slice(&out[..p.written]);
                input = &input[p.read..];
                if p.status != Status::Output {
                    assert!(input.is_empty());
                    assert_eq!(
                        p.status,
                        if flush == Flush::Finish {
                            Status::Done
                        } else {
                            Status::Input
                        }
                    );
                    break;
                }
                assert_eq!(p.written, out.len());
            }
        }
        let mut decoder = brotlic::DecompressorReader::new(&stream[..]);
        for i in 0..PIECES {
            decoder.read_exact(&mut out).expect("a complete decoded input piece");
            assert_eq!(out, *piece(i), "{quality:?} at piece {i}");
        }
        assert_eq!(decoder.read(&mut out).expect("the input stream ends"), 0);
        enc.reset();
        assert!(once(&mut enc, &records) == once(&mut encoder(quality, 22), &records));
    }

    #[test]
    #[ignore = "reads and independently decodes more than 4 GiB"]
    fn a_session_past_four_gibibytes_preserves_every_byte_at_quality_5() {
        check_rollover(super::Quality::Q5);
    }

    #[test]
    #[ignore = "reads and independently decodes more than 4 GiB"]
    fn a_session_past_four_gibibytes_preserves_every_byte_at_quality_6() {
        check_rollover(super::Quality::Q6);
    }

    #[test]
    fn each_decoder_gives_the_input_of_each_stream() {
        let text = text();
        let inputs = [
            ("empty", Vec::new()),
            ("one", b"a".to_vec()),
            ("short", text[..61].to_vec()),
            ("text", text.clone()),
            ("random", random(70_000, 3)),
            ("mixed", mixed()),
            ("signal", signal(70_000)),
            ("related bytes", related_bytes()),
            // Repeats just past the windows of 10 and 16 bits, which no copy may reach.
            ("past 10 bits", far(30_000, 1_010)),
            ("past 16 bits", far(200_000, (1 << 16) - 10)),
        ];
        for (name, input) in &inputs {
            for quality in QUALITIES {
                for window_bits in [10, 16, 22, 24] {
                    let stream = once(&mut encoder(quality, window_bits), input);
                    let at = format!("{name}, {quality:?}, window {window_bits}");
                    let mut out = vec![0; input.len()];
                    let google = brotlic::decompress(&stream, &mut out).map(|n| &out[..n] == input.as_slice());
                    assert_eq!(google, Ok(true), "Google: {at}");
                    let mut mbrotli =
                        mbrotli::Decompressor::new(mbrotli::DecoderConfig::new().with_window_limit(
                            mbrotli::WindowLimit::standard(24).expect("24 bits is a standard window"),
                        ))
                        .expect("the configuration is valid");
                    let n = mbrotli.decompress_to_slice(&stream, &mut out);
                    assert!(n.is_ok_and(|n| &out[..n] == input.as_slice()), "mbrotli: {at}");
                    let n = burli::Decompressor::new().decompress_into_slice(&stream, &mut out);
                    assert!(n.is_ok_and(|n| &out[..n] == input.as_slice()), "burli: {at}");
                    assert!(decode(&stream, input.len()) == *input, "this crate: {at}");
                }
            }
        }
    }
}
