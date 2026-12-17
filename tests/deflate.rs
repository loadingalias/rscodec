//! Contracts of the raw DEFLATE decoder and encoder. Each expected result of the decoder comes from RFC 1951,
//! from zlib, or from an independent encoder: the input that it encoded. Each stream of the encoder decodes,
//! in libdeflate and in the decoder, to its input.

use rscodec::{
    deflate::{Decoder, Encoder, Error, ErrorKind, Flush, Level},
    stream::Status,
};

/// The most calls of one session. A decoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 20;

/// Decodes `stream` in one call into an output of `capacity` bytes.
fn decode_once(stream: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    let mut out = vec![0; capacity];
    let progress = Decoder::new().decode(stream, &mut out)?;
    assert_eq!(
        (progress.status, progress.read),
        (Status::Done, stream.len()),
        "one call reads the whole stream"
    );
    out.truncate(progress.written);
    Ok(out)
}

/// Decodes `stream` in pieces of `piece` bytes into windows of `window` bytes. Each call gets only the
/// bytes after the last byte read, so the decoder never sees a byte twice after it asks for input.
fn decode_session(stream: &[u8], piece: usize, window: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = Decoder::new();
    let (mut out, mut start, mut end) = (Vec::new(), 0, 0);
    let mut buffer = vec![0; window];
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let progress = decoder.decode(&stream[start..end], &mut buffer)?;
        out.extend_from_slice(&buffer[..progress.written]);
        start += progress.read;
        if progress.status == Status::Done {
            assert_eq!(start, stream.len(), "the stream ends at the end of its input");
            break;
        }
        if progress.status == Status::Input {
            assert_eq!(start, end, "a call that needs input reads all of it");
            assert!(end < stream.len(), "a complete stream never needs more input");
            end = (end + piece).min(stream.len());
        }
    }
    Ok(out)
}

#[test]
fn known_streams_of_rfc_1951_and_zlib_decode_to_their_bytes() {
    // An empty fixed block, and zlib's raw stream of "a".
    assert_eq!(decode_once(&[0x03, 0x00], 16), Ok(Vec::new()));
    assert_eq!(decode_once(&[0x4b, 0x04, 0x00], 16), Ok(b"a".to_vec()));
    // A final stored block of "abc": LEN 3 and its complement NLEN.
    assert_eq!(
        decode_once(&[0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c'], 16),
        Ok(b"abc".to_vec())
    );
    // The bytes after the stream, as a gzip trailer, stay unread.
    let progress = Decoder::new().decode(&[0x4b, 0x04, 0x00, b'x', b'y', b'z'], &mut [0; 16]);
    assert_eq!(
        progress.map(|p| (p.read, p.written, p.status)),
        Ok((3, 1, Status::Done))
    );
    for split in 0..=3 {
        for window in 1..=2 {
            assert_eq!(
                decode_session(&[0x4b, 0x04, 0x00], split.max(1), window),
                Ok(b"a".to_vec())
            );
        }
    }
}

#[test]
fn fixed_literals_keep_their_value_across_eight_and_nine_bit_codes() {
    // RFC 1951 fixed codewords in wire order. Symbols 143 and 144 have different widths.
    let stream = [
        99, 96, 100, 98, 238, 159, 208, 223, 215, 219, 243, 191, 161, 190, 174, 150, 129, 129, 145, 137, 185, 127, 66,
        127, 95, 111, 207, 255, 134, 250, 186, 90, 6, 0,
    ];
    let expected = [0, 1, 2, 3, 143, 144, 143, 142, 141, 140, 255, 128, 127, 126, 125, 0].repeat(2);
    for capacity in [expected.len(), 512] {
        assert_eq!(decode_once(&stream, capacity).unwrap(), expected);
    }
    for window in [1, 3, 4, 5, 15, 31] {
        assert_eq!(decode_session(&stream, stream.len(), window).unwrap(), expected);
    }
}

#[test]
fn each_malformed_stream_gives_its_kind_at_the_offset_of_its_unit() {
    let refusal = |stream: &[u8]| {
        let error = Decoder::new()
            .decode(stream, &mut [0; 64])
            .expect_err("the stream breaks RFC 1951");
        (error.kind(), error.offset())
    };
    // Block type 3.
    assert_eq!(refusal(&[0x07]), (ErrorKind::BlockType, 0));
    // A stored block of 3 bytes, then a final block of type 3 at byte 8.
    assert_eq!(
        refusal(&[0x00, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c', 0x07]),
        (ErrorKind::BlockType, 8)
    );
    // LEN 1 with NLEN 0.
    assert_eq!(refusal(&[0x01, 0x01, 0x00, 0x00, 0x00]), (ErrorKind::StoredLength, 0));
    // A fixed block whose first symbol is the match of length 3 at distance 1.
    assert_eq!(refusal(&[0x03, 0x02]), (ErrorKind::Distance, 0));
    // A fixed block with literal and length symbol 286.
    assert_eq!(refusal(&[0x1b, 0x03]), (ErrorKind::Code, 0));
    // A dynamic header whose four code-length codewords all have length 0. The first codeword
    // length starts at bit 29, in byte 3.
    assert_eq!(
        refusal(&[0x05, 0x00, 0x00, 0x00, 0x00, 0x00]),
        (ErrorKind::CodeLengths, 3)
    );
    // Two runs of 138 zeros exceed the 258 lengths. The second repeat starts at bit 37 and ends in the next input.
    let stream = [0x05, 0x00, 0x80, 0xe4, 0xff, 0x1f];
    let mut decoder = Decoder::new();
    let prefix = decoder
        .decode(&stream[..5], &mut [])
        .expect("the repeat needs its last bits");
    assert_eq!((prefix.status, prefix.read, prefix.written), (Status::Input, 5, 0));
    let error = decoder
        .decode(&stream[5..], &mut [])
        .expect_err("the repeat exceeds the alphabet");
    assert_eq!((error.kind(), error.offset()), (ErrorKind::CodeLengths, 4));
    // A refusal stays until reset.
    let mut decoder = Decoder::new();
    let first = decoder.decode(&[0x07], &mut [0; 8]);
    assert_eq!(decoder.decode(&[0x03, 0x00], &mut [0; 8]), first);
    decoder.reset();
    assert_eq!(
        decoder.decode(&[0x03, 0x00], &mut [0; 8]).map(|p| p.status),
        Ok(Status::Done)
    );
}

/// A stream written bit by bit, first bit lowest, as RFC 1951 §3.1.1 packs it.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    /// Writes the `len` low bits of `value`, lowest first, as a header field or extra bits.
    fn put(&mut self, value: u32, len: u32) {
        for i in 0..len {
            if self.at.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let byte = self.bytes.last_mut().expect("a byte holds the bit");
            *byte |= u8::from((value >> i) & 1 == 1) << (self.at % 8);
            self.at += 1;
        }
    }

    /// Writes a codeword of `len` bits, its highest bit first.
    fn code(&mut self, code: u32, len: u32) {
        for i in (0..len).rev() {
            self.put(code >> i, 1);
        }
    }
}

#[test]
fn a_long_match_after_two_literals_keeps_the_distance_and_the_next_code() {
    // A stored block fills the window. The match starts two bytes into the next block, at distance 32 KiB.
    let history = (0..=u8::MAX).collect::<Vec<_>>().repeat(128);
    let mut expected = history.clone();
    expected.extend([10, 10]);
    expected.extend_from_slice(&history[2..259]);
    expected.extend([10; 16]);

    for distance_bits in [8, 15] {
        let mut bytes = vec![0, 0, 0x80, 0xff, 0x7f];
        bytes.extend_from_slice(&history);
        let mut bits = Bits {
            at: bytes.len() * 8,
            bytes,
        };
        // RFC 1951 §3.2.7. A final dynamic block uses four-bit codes for lengths 0 through 15.
        bits.put(5, 3);
        bits.put(285 - 257, 5);
        bits.put(30 - 1, 5);
        bits.put(19 - 4, 4);
        for i in 0..19 {
            bits.put(if i < 3 { 0 } else { 4 }, 3);
        }
        // Each tree has one code of each shorter length and two codes of the maximum length.
        for (first, last, width) in [(256, 284, 15), (28, 29, distance_bits)] {
            for symbol in 0..=last {
                let len = if symbol == first || symbol == last {
                    width
                } else if symbol < width - 1 {
                    symbol + 1
                } else {
                    0
                };
                bits.code(len, 4);
            }
        }
        // Two 11-bit literals, length 257 (15 + 5 bits), and distance 32768 (8 or 15 + 13 bits).
        // The main table needs 63 bits before the next lookup. The distance subtable needs 70.
        bits.code(0x7fe, 11);
        bits.code(0x7fe, 11);
        bits.code(0x7fff, 15);
        bits.put(30, 5);
        bits.code((1 << distance_bits) - 1, distance_bits);
        bits.put(8191, 13);
        // Leave room for the main loop to read both words.
        for _ in 0..16 {
            bits.code(0x7fe, 11);
        }
        bits.code(0x7ffe, 15);
        let output = decode_once(&bits.bytes, history.len() + 512).unwrap();
        assert_eq!(output, expected, "{distance_bits}-bit distance code");
    }
}

#[test]
fn a_distance_that_no_stream_holds_is_refused_in_the_main_loop() {
    // Each stream has three literals and then a match of length 3 whose distance codeword means no distance. The
    // output and the 64 bytes after the match give the main loop room for the match. zlib refuses both streams.
    let refusal = |bits: Bits| {
        let mut stream = bits.bytes;
        stream.extend([0; 64]);
        let error = Decoder::new()
            .decode(&stream, &mut [0; 4096])
            .expect_err("the stream holds a distance codeword that means no distance");
        (error.kind(), error.offset())
    };
    // A dynamic block, RFC 1951 §3.2.7: 258 literal and length codes and 1 distance code. Literals 0 to 253 have
    // 8-bit codewords, and symbols 254 to 257 have 9-bit codewords from 508. Distance symbol 0 has the one 1-bit
    // codeword 0 that RFC 1951 allows, so codeword 1 means no distance. The code-length codewords are 00, 01, 10,
    // and 11 for lengths 0, 1, 8, and 9.
    let mut bits = Bits {
        bytes: Vec::new(),
        at: 0,
    };
    bits.put(1, 1);
    bits.put(2, 2);
    bits.put(258 - 257, 5);
    bits.put(1 - 1, 5);
    bits.put(18 - 4, 4);
    for symbol in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1] {
        bits.put(if matches!(symbol, 0 | 1 | 8 | 9) { 2 } else { 0 }, 3);
    }
    for symbol in 0..258 {
        bits.code(if symbol < 254 { 2 } else { 3 }, 2);
    }
    bits.code(1, 2);
    for _ in 0..3 {
        bits.code(u32::from(b'a'), 8);
    }
    let unit = bits.at / 8;
    bits.code(508 + (257 - 254), 9);
    bits.code(1, 1);
    assert_eq!(refusal(bits), (ErrorKind::Code, unit as u64));
    // A fixed block, RFC 1951 §3.2.6: literal `a` is codeword 0x30 + 0x61, length symbol 257 is codeword 1 of 7
    // bits, and distance symbol 30 is its own 5-bit codeword.
    let mut bits = Bits {
        bytes: Vec::new(),
        at: 0,
    };
    bits.put(1, 1);
    bits.put(1, 2);
    for _ in 0..3 {
        bits.code(0x30 + u32::from(b'a'), 8);
    }
    let unit = bits.at / 8;
    bits.code(1, 7);
    bits.code(30, 5);
    assert_eq!(refusal(bits), (ErrorKind::Code, unit as u64));
}

#[test]
fn a_buffer_that_does_not_continue_the_stream_is_refused_without_a_change() {
    // zlib's raw stream of "a". Its first byte holds the block header and part of the literal.
    let stream = [0x4b, 0x04, 0x00];
    let mut buffer = [0; 16];
    let mut decoder = Decoder::new();
    let first = decoder
        .decode_at(&stream[..1], &mut buffer, 0)
        .expect("the stream is valid");
    assert_eq!((first.read, first.written, first.status), (1, 0, Status::Input));
    let wrong = decoder
        .decode_at(&stream[1..], &mut buffer, 1)
        .expect_err("the stream left the buffer at 0");
    assert_eq!((wrong.kind(), wrong.offset()), (ErrorKind::Buffer, 1));
    let right = decoder
        .decode_at(&stream[1..], &mut buffer, 0)
        .expect("the call changed nothing");
    assert_eq!((right.written, right.status, buffer[0]), (1, Status::Done, b'a'));
    // A stream continues with the entry point that it started with.
    let mut decoder = Decoder::new();
    decoder
        .decode_at(&stream[..1], &mut buffer, 0)
        .expect("the stream is valid");
    let mixed = decoder.decode(&stream[1..], &mut buffer).map_err(|e| e.kind());
    assert_eq!(mixed, Err(ErrorKind::Buffer));
    for cut in [1, 2] {
        let mut decoder = Decoder::new();
        let mut output = [0; 16];
        let first = decoder
            .decode(&stream[..cut], &mut output)
            .expect("the prefix is valid");
        assert_eq!((first.read, first.written, first.status), (cut, cut - 1, Status::Input));
        let wrong = decoder
            .decode_at(&stream[cut..], &mut output, 0)
            .expect_err("the stream started with decode");
        assert_eq!((wrong.kind(), wrong.offset()), (ErrorKind::Buffer, cut as u64));
        let rest = decoder
            .decode(&stream[cut..], &mut output[first.written..])
            .expect("the refused call kept the stream");
        assert_eq!(
            (rest.read, first.written + rest.written, rest.status),
            (3 - cut, 1, Status::Done)
        );
        assert_eq!(output[0], b'a');
    }
}

#[test]
fn an_output_of_zero_bytes_writes_nothing_and_asks_for_output() {
    let progress = Decoder::new()
        .decode(&[0x4b, 0x04, 0x00], &mut [])
        .expect("the stream is valid");
    assert_eq!((progress.written, progress.status), (0, Status::Output));
}

/// Text of words from a small dictionary: dynamic codes, short codewords, and matches.
fn words(len: usize, seed: u64) -> Vec<u8> {
    const WORDS: [&[u8]; 12] = [
        b"the ",
        b"codec ",
        b"of ",
        b"a ",
        b"stream ",
        b"window ",
        b"literal ",
        b"match ",
        b"\n",
        b"zeta ",
        b"q",
        b"!",
    ];
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.extend_from_slice(WORDS[usize::from((state >> 60).to_le_bytes()[0]) % WORDS.len()]);
    }
    out.truncate(len);
    out
}

fn random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Random bytes of one `period`, repeated: each match is at the distance `period`.
fn far(len: usize, period: usize) -> Vec<u8> {
    random(period, 9).into_iter().cycle().take(len).collect()
}

/// The levels of rsnetwork N611.
const LEVELS: [Level; 3] = [Level::L1, Level::L6, Level::L9];

fn boxed_encoder(level: Level) -> Box<Encoder> {
    cfg_select! {
        feature = "std" => Encoder::in_box(Box::new_uninit(), level),
        _ => Box::new(Encoder::new(level)),
    }
}

/// Encodes `input` in one call into an output of the bound.
fn encode_once(level: Level, input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; Encoder::bound(input.len())];
    let mut encoder = boxed_encoder(level);
    let progress = encoder.encode(input, &mut out, Flush::Finish);
    assert_eq!(
        (progress.read, progress.status),
        (input.len(), Status::Done),
        "one call into the bound encodes the whole stream"
    );
    out.truncate(progress.written);
    out
}

/// Encodes `input` in pieces of `piece` bytes into windows of `window` bytes. The last piece finishes the
/// stream. Each call gets only the bytes after the last byte read.
fn encode_session(encoder: &mut Encoder, input: &[u8], piece: usize, window: usize) -> Vec<u8> {
    let (mut out, mut start, mut end) = (Vec::new(), 0, piece.min(input.len()));
    let mut buffer = vec![0; window];
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let flush = if end == input.len() { Flush::Finish } else { Flush::None };
        let progress = encoder.encode(&input[start..end], &mut buffer, flush);
        out.extend_from_slice(&buffer[..progress.written]);
        start += progress.read;
        match progress.status {
            Status::Done => {
                assert_eq!(start, input.len(), "the stream holds the whole input");
                break;
            }
            Status::Input => {
                assert_eq!(start, end, "a call that needs input read all of it");
                assert!(flush == Flush::None, "a finished stream needs no input");
                end = (end + piece).min(input.len());
            }
            Status::Output => assert!(progress.written == window, "a call that needs output filled it"),
        }
    }
    out
}

/// Text, random bytes, and a long repeat: blocks of each kind, and slides of the window of a session.
fn mixed() -> Vec<u8> {
    let mut input = words(150_000, 11);
    input.extend(random(40_000, 12));
    input.extend(far(60_000, 20_000));
    input
}

#[test]
fn each_split_of_the_input_and_the_output_gives_the_bytes_of_one_call() {
    // Streams short enough that one call sizes its hash to them, the shorter one also its minimum match length,
    // and a long one.
    for input in [words(9000, 18), words(6000, 20), mixed()] {
        for level in LEVELS {
            let once = encode_once(level, &input);
            let mut encoder = boxed_encoder(level);
            for (piece, window) in [(1, 4096), (13, 7), (4096, 4096), (70_000, 1), (input.len(), 3)] {
                encoder.reset(level);
                let session = encode_session(&mut encoder, &input, piece, window);
                assert!(
                    session == once,
                    "{level:?}, {} bytes, piece {piece}, window {window}",
                    input.len()
                );
            }
        }
    }
}

#[test]
fn each_output_size_gives_the_bytes_of_one_call() {
    let mut input = words(3000, 13);
    input.extend(random(500, 14));
    for level in LEVELS {
        let once = encode_once(level, &input);
        let mut encoder = boxed_encoder(level);
        for window in 1..=64 {
            encoder.reset(level);
            let session = encode_session(&mut encoder, &input, input.len(), window);
            assert!(session == once, "{level:?}, window {window}");
        }
        // A call into an empty output writes nothing and asks for output.
        encoder.reset(level);
        let progress = encoder.encode(&input, &mut [], Flush::Finish);
        assert_eq!((progress.written, progress.status), (0, Status::Output), "{level:?}");
        let mut out = vec![0; Encoder::bound(input.len())];
        let rest = encoder.encode(&input[progress.read..], &mut out, Flush::Finish);
        assert_eq!(rest.status, Status::Done, "{level:?}");
        assert!(out[..rest.written] == once, "{level:?}");
    }
}

#[test]
fn a_full_length_match_after_a_literal_keeps_its_last_byte_across_input_splits() {
    // At byte 4096 a three-byte copy competes with a 258-byte copy one byte later.
    let mut input = random(4096, 23);
    input.copy_within(0..2, 4065);
    input[4067] = !input[2];
    input.push(input[4064]);
    input.extend_from_within(..258);
    input.resize(16_384, 0);

    for level in [Level::L6, Level::L9] {
        let once = encode_once(level, &input);
        // A one-byte feed stops the parser between the two positions.
        let fragmented = encode_session(&mut boxed_encoder(level), &input, 1, 257);
        assert!(fragmented == once, "{level:?}");
        assert!(decode_once(&fragmented, input.len()).unwrap() == input);
    }
}

#[test]
fn a_longer_match_outside_the_window_cannot_change_a_fragmented_encode() {
    // Short local repeats also have a longer prefix more than one window back.
    let mut period = random(64_001, 99);
    for at in (1024..period.len() - 6).step_by(97) {
        period.copy_within(at - 128..at - 125, at);
    }
    let input = period.repeat(8);
    let mut encoder = boxed_encoder(Level::L6);
    for level in [Level::L6, Level::L9] {
        encoder.reset(level);
        let once = encode_once(level, &input);
        let fragmented = encode_session(&mut encoder, &input, 4093, 257);
        assert!(fragmented == once, "{level:?}");
        assert!(decode_once(&fragmented, input.len()).unwrap() == input);
    }
}

#[test]
fn a_reused_encoder_gives_the_bytes_of_a_new_one() {
    // The second stream repeats the first, so a position of the first stream that the reset kept would match.
    let first = words(100_000, 15);
    let mut second = first[..60_000].to_vec();
    second.extend(words(40_000, 16));
    for level in LEVELS {
        let mut encoder = boxed_encoder(level);
        encode_session(&mut encoder, &first, first.len(), 1 << 20);
        encoder.reset(level);
        let reused = encode_session(&mut encoder, &second, second.len(), 1 << 20);
        assert!(reused == encode_once(level, &second), "{level:?}");
    }
    // A short stream uses only part of the previous binary index. The following stream needs the full index.
    let binary = random(70_000, 47);
    let mut encoder = boxed_encoder(Level::L6);
    for (level, input) in [
        (Level::L6, &binary[..]),
        (Level::L1, &first[..512]),
        (Level::L9, &first),
        (Level::L6, &binary),
    ] {
        encoder.reset(level);
        let reused = encode_session(&mut encoder, input, input.len(), Encoder::bound(input.len()));
        assert!(reused == encode_once(level, input), "{level:?}");
    }
}

#[test]
fn a_prefix_across_a_sync_flush_keeps_the_same_match_after_an_input_split() {
    // ABC at zero goes out of reach. ABCD straddles the flush. XAB competes with the second ABCD.
    let mut input: Vec<_> = (0..=u8::MAX).map(|x| x.wrapping_mul(37)).cycle().take(32_768).collect();
    input[..4].copy_from_slice(b"ABC!");
    input.extend_from_slice(b"ABCD!XAB?XABCDE");
    input.resize(32_769 + 16_384, 0);
    let (head, tail) = input.split_at(32_769);

    for level in [Level::L6, Level::L9] {
        let mut encoder = boxed_encoder(level);
        let mut encode = |piece| {
            encoder.reset(level);
            let mut out = vec![0; 65_536];
            let p = encoder.encode(head, &mut out, Flush::Sync);
            assert_eq!((p.read, p.status), (head.len(), Status::Input));
            out.truncate(p.written);
            out.extend(encode_session(&mut encoder, tail, piece, 257));
            out
        };
        let once = encode(tail.len());
        assert!(encode(1) == once, "{level:?}");
        assert!(decode_once(&once, input.len()).unwrap() == input);
    }
}

#[test]
fn a_sync_flush_gives_a_decoder_all_of_the_input_so_far() {
    let input = words(50_000, 17);
    for level in LEVELS {
        let mut encoder = boxed_encoder(level);
        let mut window = vec![0; 1000];
        // A sync flush with no input since the start or the last flush writes nothing.
        let empty = encoder.encode(&[], &mut window, Flush::Sync);
        assert_eq!((empty.written, empty.status), (0, Status::Input), "{level:?}");
        let mut out = Vec::new();
        for (i, piece) in input.chunks(7000).enumerate() {
            let mut rest = piece;
            loop {
                let progress = encoder.encode(rest, &mut window, Flush::Sync);
                out.extend_from_slice(&window[..progress.written]);
                rest = &rest[progress.read..];
                if progress.status == Status::Input {
                    break;
                }
            }
            assert!(out.ends_with(&[0, 0, 0xff, 0xff]), "{level:?}, piece {i}");
            let again = encoder.encode(&[], &mut window, Flush::Sync);
            assert_eq!(
                (again.written, again.status),
                (0, Status::Input),
                "{level:?}, piece {i}"
            );
            let mut decoded = vec![0; input.len()];
            let progress = Decoder::new().decode(&out, &mut decoded).expect("the stream is valid");
            let so_far = 7000 * i + piece.len();
            assert_eq!(progress.status, Status::Input, "{level:?}, piece {i}");
            assert!(decoded[..progress.written] == input[..so_far], "{level:?}, piece {i}");
        }
        let done = encoder.encode(&[], &mut window, Flush::Finish);
        assert_eq!(done.status, Status::Done, "{level:?}");
        out.extend_from_slice(&window[..done.written]);
        assert_eq!(decode_session(&out, 4096, 4096).as_deref(), Ok(&input[..]), "{level:?}");
    }
}

#[test]
fn after_done_a_call_reads_and_writes_nothing() {
    for level in LEVELS {
        let mut encoder = boxed_encoder(level);
        let mut out = [0; 64];
        let first = encoder.encode(b"abc", &mut out, Flush::Finish);
        assert_eq!(first.status, Status::Done, "{level:?}");
        let again = encoder.encode(b"more", &mut out, Flush::None);
        assert_eq!(
            (again.read, again.written, again.status),
            (0, 0, Status::Done),
            "{level:?}"
        );
    }
}

#[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
#[path = "common/deflate.rs"]
mod compare;

#[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
mod independent {
    use super::{CALLS_MAX, decode_once, decode_session, far, random, words};
    use rscodec::{
        deflate::{Decoder, Error},
        stream::Status,
    };

    /// Decodes `stream` with `decode_at` in pieces of `piece` bytes into one buffer of `size` bytes, which slides
    /// when it is full.
    fn decode_in_buffer(stream: &[u8], piece: usize, size: usize) -> Result<Vec<u8>, Error> {
        let mut decoder = Decoder::new();
        let (mut out, mut start, mut end, mut at) = (Vec::new(), 0, 0, 0);
        let mut buffer = vec![0; size];
        for calls in 1.. {
            assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
            let progress = decoder.decode_at(&stream[start..end], &mut buffer, at)?;
            out.extend_from_slice(&buffer[at..at + progress.written]);
            at += progress.written;
            start += progress.read;
            match progress.status {
                Status::Done => {
                    assert_eq!(start, stream.len(), "the stream ends at the end of its input");
                    break;
                }
                Status::Input => {
                    assert_eq!(start, end, "a call that needs input reads all of it");
                    assert!(end < stream.len(), "a complete stream never needs more input");
                    end = (end + piece).min(stream.len());
                }
                Status::Output => at = decoder.slide(&mut buffer),
            }
        }
        Ok(out)
    }

    fn inputs() -> Vec<Vec<u8>> {
        let mut runs = vec![b'x'; 5000];
        runs.extend(words(3000, 3));
        vec![
            Vec::new(),
            b"a".to_vec(),
            words(1000, 1),
            words(100_000, 2),
            random(70_000, 4),
            runs,
            // The longest distance, 32 KiB, which libdeflate emits and zlib does not.
            far(100_000, 1 << 15),
        ]
    }

    /// The raw streams of three independent encoders at their levels.
    fn streams(input: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut streams = Vec::new();
        for level in [0, 1, 6, 9, 10] {
            streams.push((
                format!("miniz_oxide-{level}"),
                miniz_oxide::deflate::compress_to_vec(input, level),
            ));
        }
        for level in [1, 6, 9] {
            let mut out = vec![0; input.len() * 2 + 1024];
            let config = zlib_rs::DeflateConfig {
                level,
                window_bits: -15,
                ..zlib_rs::DeflateConfig::default()
            };
            let (stream, code) = zlib_rs::compress_slice(&mut out, input, config);
            assert_eq!(code, zlib_rs::ReturnCode::Ok, "zlib-rs encodes the input");
            streams.push((format!("zlib-rs-{level}"), stream.to_vec()));
        }
        for level in [1, 6, 12] {
            let mut compressor = zenflate::Compressor::new(zenflate::CompressionLevel::libdeflate(level));
            let mut out = vec![0; zenflate::Compressor::deflate_compress_bound(input.len())];
            let len = compressor
                .deflate_compress(input, &mut out, zenflate::Unstoppable)
                .expect("the bound holds");
            out.truncate(len);
            streams.push((format!("zenflate-{level}"), out));
        }
        streams
    }

    #[test]
    fn the_streams_of_independent_encoders_decode_to_their_input() {
        for input in inputs() {
            for (encoder, stream) in streams(&input) {
                assert_eq!(
                    decode_once(&stream, input.len() + 64).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, one call"
                );
                // An output of the exact length also holds the whole stream in one call.
                assert_eq!(
                    decode_once(&stream, input.len()).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, one call of the exact length"
                );
                assert_eq!(
                    decode_session(&stream, 7, 13).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, a session"
                );
            }
        }
    }

    #[test]
    fn a_match_at_each_short_distance_repeats_its_bytes() {
        // Each period gives long matches at that distance. Below 16 the decoder stores a pattern, and
        // below 48 its chunks read bytes that the same match wrote.
        for period in 1..=50 {
            let input = far(3000, period);
            for (encoder, stream) in streams(&input) {
                assert_eq!(
                    decode_once(&stream, input.len() + 64).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, period {period}"
                );
                assert_eq!(
                    decode_session(&stream, 7, 13).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, period {period}, a session"
                );
            }
        }
    }

    #[test]
    fn each_split_and_each_output_size_gives_the_bytes_of_one_call() {
        let mut input = words(1500, 5);
        input.extend(random(300, 6));
        for (encoder, stream) in streams(&input) {
            for piece in 1..=stream.len() {
                assert_eq!(
                    decode_session(&stream, piece, 4096).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, piece {piece}"
                );
            }
            for window in 1..=64 {
                assert_eq!(
                    decode_session(&stream, stream.len(), window).as_deref(),
                    Ok(&input[..]),
                    "{encoder}, window {window}"
                );
            }
        }
    }

    #[test]
    fn a_call_without_room_after_a_stop_for_input_gives_the_bytes_of_one_call() {
        // A unit that stops for input keeps the whole bytes of that input. After each such stop, the next call
        // has no room before its first symbol, so it reads none of its own input.
        let input = words(5000, 10);
        for (encoder, stream) in streams(&input) {
            let mut decoder = Decoder::new();
            let (mut out, mut start, mut end) = (Vec::new(), 0, 0);
            let mut window = [0; 13];
            loop {
                let progress = decoder
                    .decode(&stream[start..end], &mut window)
                    .expect("the stream is valid");
                out.extend_from_slice(&window[..progress.written]);
                start += progress.read;
                match progress.status {
                    Status::Done => break,
                    Status::Input => {
                        end = (end + 7).min(stream.len());
                        let empty = decoder
                            .decode(&stream[start..end], &mut [])
                            .expect("the stream is valid");
                        assert_eq!(empty.written, 0, "{encoder}: an empty output holds nothing");
                        start += empty.read;
                    }
                    Status::Output => {}
                }
            }
            assert!(out == input, "{encoder}");
        }
    }

    #[test]
    fn each_truncated_prefix_asks_for_input() {
        let input = words(2000, 7);
        for (encoder, stream) in streams(&input) {
            for end in 0..stream.len() {
                let mut out = vec![0; input.len() + 64];
                let progress = Decoder::new().decode(&stream[..end], &mut out);
                assert_eq!(progress.map(|p| p.status), Ok(Status::Input), "{encoder}, prefix {end}");
            }
        }
    }

    #[test]
    fn a_buffer_that_holds_the_history_gives_the_bytes_of_one_call() {
        // A buffer just over 32 KiB slides after each call that fills it, and one of the whole output never
        // slides. The far inputs read 32 KiB back, across each slide.
        const WINDOW: usize = 1 << 15;
        for input in [words(100_000, 2), far(200_000, WINDOW), far(200_000, 20_000)] {
            for (encoder, stream) in streams(&input) {
                for (piece, size) in [
                    (7, WINDOW + 97),
                    (4096, WINDOW + 4096),
                    (4096, 1 << 16),
                    (stream.len(), input.len() + 64),
                ] {
                    assert_eq!(
                        decode_in_buffer(&stream, piece, size).as_deref(),
                        Ok(&input[..]),
                        "{encoder}, piece {piece}, buffer {size}"
                    );
                }
            }
        }
    }

    #[test]
    fn each_corrupt_stream_gives_the_result_of_the_checked_loops() {
        // One call into a large output runs the main loop, which checks only the distance of each match. Pieces
        // of 7 bytes and windows of 13 bytes run only the checked loops. A flipped byte gives the same bytes, or
        // the same kind at the same offset.
        let mut input = words(20_000, 8);
        input.extend(random(2000, 9));
        let cap = 4 * input.len();
        for (encoder, stream) in streams(&input) {
            for at in (0..stream.len()).step_by(stream.len() / 64 + 1) {
                for flip in [0x01, 0x80, 0xff] {
                    let mut corrupt = stream.clone();
                    corrupt[at] ^= flip;
                    assert!(
                        super::compare::agrees_with_checked(&corrupt, cap),
                        "{encoder}, byte {at} flipped by {flip:#x}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_match_behind_the_start_of_a_call_reads_the_history_across_its_wrap() {
        // Each window is shorter than the period, so each match reaches behind the start of its call.
        // Its source crosses the end of the 32 KiB history once for each 32 KiB of output.
        let input = far(200_000, 20_000);
        for (encoder, stream) in streams(&input) {
            assert_eq!(
                decode_session(&stream, 4096, 4096).as_deref(),
                Ok(&input[..]),
                "{encoder}"
            );
            assert_eq!(
                decode_session(&stream, 1000, 3001).as_deref(),
                Ok(&input[..]),
                "{encoder}"
            );
        }
    }

    /// The output of libdeflate for `stream`, which decodes to `len` bytes.
    fn libdeflate(stream: &[u8], len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        let written = libdeflater::Decompressor::new()
            .deflate_decompress(stream, &mut out)
            .expect("libdeflate decodes the stream");
        out.truncate(written);
        out
    }

    #[test]
    fn libdeflate_and_the_decoder_decode_each_stream_of_the_encoder_to_its_input() {
        let mut inputs = inputs();
        // The first repeated three-byte prefix can copy only from byte zero.
        // The larger record stream includes every byte value.
        for records in [128, 1024] {
            let input = (0..=u8::MAX)
                .cycle()
                .take(records)
                .flat_map(|payload| [0xdf, 0xe3, 0xf7, payload])
                .collect();
            inputs.insert(0, input);
        }
        // Repeats just past the window, and far past it: a match finder that keeps a position older than 32 KiB
        // emits a distance that no stream can hold.
        inputs.push(far(150_000, (1 << 15) + 1));
        inputs.push(far(150_000, 40_000));
        inputs.push(super::mixed());
        inputs.push(random(1 << 20, 18));
        for input in inputs {
            for level in super::LEVELS {
                let stream = super::encode_once(level, &input);
                let label = format!("{level:?}, {} bytes", input.len());
                assert!(libdeflate(&stream, input.len()) == input, "{label}");
                assert_eq!(decode_once(&stream, input.len()).as_deref(), Ok(&input[..]), "{label}");
            }
        }
    }
}
