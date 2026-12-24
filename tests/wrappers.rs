//! Contracts of the gzip and zlib wrappers. Each expected result of a decoder comes from RFC 1952 or RFC 1950,
//! from zlib through Python, or from an independent encoder: the input that it encoded. libdeflate and zlib-rs
//! decode each stream of the encoders to its input.

use core::num::NonZero;

use rscodec::{
    deflate::{self, Flush, Level},
    gzip,
    stream::{Progress, Status},
    zlib,
};

/// The most calls of one session. A decoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 20;

/// Each level of the encoder.
const LEVELS: [Level; 3] = [Level::L1, Level::L6, Level::L9];

/// Constructs an encoder in its box. It takes about 650 KiB, and the stack of a WASI program holds 1 MiB.
macro_rules! boxed_encoder {
    ($format:ident, $level:expr) => {
        cfg_select! {
            feature = "std" => $format::Encoder::in_box(Box::new_uninit(), $level),
            _ => Box::new($format::Encoder::new($level)),
        }
    };
}

const ONE: NonZero<u32> = NonZero::<u32>::MIN;
const TWO: NonZero<u32> = NonZero::new(2).expect("2 is not 0");

/// The data of [`GZIP`] and [`ZLIB`].
const TEXT: &[u8] = b"hello, gzip! hello, gzip! hello, gzip!\n";

/// `gzip.compress(TEXT, compresslevel=9, mtime=0)` of Python 3.13: the header at 0, the DEFLATE stream at 10,
/// the CRC-32 at 29, and ISIZE at 33.
const GZIP: [u8; 37] = [
    0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0x48, 0xaf,
    0xca, 0x2c, 0x50, 0x54, 0xc8, 0xc0, 0xc5, 0xe1, 0x02, 0x00, 0xa8, 0x1b, 0x9f, 0xf2, 0x27, 0x00, 0x00, 0x00,
];

/// The data of [`FIELDS`].
const FIELDS_TEXT: &[u8] = b"optional fields\n";

/// A member with each optional field, from Python's `zlib`: FEXTRA with the subfield `AB` of 2 bytes, FNAME
/// `name.txt`, FCOMMENT `a comment`, and FHCRC at 37. The DEFLATE stream starts at 39, and the trailer at 57.
const FIELDS: [u8; 65] = [
    0x1f, 0x8b, 0x08, 0x1e, 0x00, 0x10, 0x5e, 0x5f, 0x00, 0x03, 0x06, 0x00, 0x41, 0x42, 0x02, 0x00, 0x78, 0x79, 0x6e,
    0x61, 0x6d, 0x65, 0x2e, 0x74, 0x78, 0x74, 0x00, 0x61, 0x20, 0x63, 0x6f, 0x6d, 0x6d, 0x65, 0x6e, 0x74, 0x00, 0xda,
    0xc9, 0xcb, 0x2f, 0x28, 0xc9, 0xcc, 0xcf, 0x4b, 0xcc, 0x51, 0x48, 0xcb, 0x4c, 0xcd, 0x49, 0x29, 0xe6, 0x02, 0x00,
    0x5f, 0x91, 0x2f, 0x4e, 0x10, 0x00, 0x00, 0x00,
];

/// `zlib.compress(TEXT, 6)` of Python 3.13: the header at 0, the DEFLATE stream at 2, and the Adler-32 at 21.
const ZLIB: [u8; 25] = [
    0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0x48, 0xaf, 0xca, 0x2c, 0x50, 0x54, 0xc8, 0xc0, 0xc5, 0xe1,
    0x02, 0x00, 0x0d, 0x78, 0x0c, 0xfc,
];

/// The raw DEFLATE stream of "a" from zlib, with no wrapper.
const RAW: [u8; 3] = [0x4b, 0x04, 0x00];

/// The calls of a decoder of either format, so that one driver runs both.
trait Decode {
    type Error: core::fmt::Debug + PartialEq;
    fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Self::Error>;
    fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize) -> Result<Progress, Self::Error>;
    fn slide(&mut self, buf: &mut [u8]) -> usize;
}

impl Decode for gzip::Decoder {
    type Error = gzip::Error;
    fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, gzip::Error> {
        self.decode(input, output)
    }
    fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize) -> Result<Progress, gzip::Error> {
        self.decode_at(input, buf, at)
    }
    fn slide(&mut self, buf: &mut [u8]) -> usize {
        self.slide(buf)
    }
}

impl Decode for zlib::Decoder {
    type Error = zlib::Error;
    fn decode(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, zlib::Error> {
        self.decode(input, output)
    }
    fn decode_at(&mut self, input: &[u8], buf: &mut [u8], at: usize) -> Result<Progress, zlib::Error> {
        self.decode_at(input, buf, at)
    }
    fn slide(&mut self, buf: &mut [u8]) -> usize {
        self.slide(buf)
    }
}

/// Where a session writes: a window of `decode` of this size, or one buffer of `decode_at` of this size, which
/// slides when it is full.
#[derive(Clone, Copy, Debug)]
enum Entry {
    Window(usize),
    Buffer(usize),
}

/// Decodes `stream` in pieces of `piece` bytes. Each call gets only the bytes after the last byte read, so the
/// decoder never sees a byte twice. Gives the output and the status of the last call.
fn session<D: Decode>(
    decoder: &mut D,
    stream: &[u8],
    piece: usize,
    entry: Entry,
) -> Result<(Vec<u8>, Status), D::Error> {
    let (Entry::Window(size) | Entry::Buffer(size)) = entry;
    let mut buffer = vec![0; size];
    let (mut out, mut start, mut end, mut at, mut calls) = (Vec::new(), 0, 0, 0, 0);
    loop {
        calls += 1;
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let progress = match entry {
            Entry::Window(_) => decoder.decode(&stream[start..end], &mut buffer)?,
            Entry::Buffer(_) => decoder.decode_at(&stream[start..end], &mut buffer, at)?,
        };
        out.extend_from_slice(&buffer[at..at + progress.written]);
        start += progress.read;
        if let Entry::Buffer(_) = entry {
            at += progress.written;
        }
        if progress.status == Status::Output {
            if let Entry::Buffer(_) = entry {
                at = decoder.slide(&mut buffer);
            }
            continue;
        }
        assert_eq!(
            start, end,
            "a call that does not fill its output reads all of its input"
        );
        if end == stream.len() {
            return Ok((out, progress.status));
        }
        end = (end + piece).min(stream.len());
    }
}

/// The entries of the small sessions: windows of 1, 5, and 64 bytes, and one buffer.
const SMALL: [Entry; 4] = [Entry::Window(1), Entry::Window(5), Entry::Window(64), Entry::Buffer(64)];

#[test]
fn known_gzip_members_decode_through_each_entry_point_and_each_split() {
    let two = [&GZIP[..], &FIELDS].concat();
    let text = [TEXT, FIELDS_TEXT].concat();
    for (stream, expected) in [(&GZIP[..], TEXT), (&FIELDS[..], FIELDS_TEXT), (&two[..], &text[..])] {
        for piece in 1..=stream.len() {
            for entry in SMALL {
                assert_eq!(
                    session(&mut gzip::Decoder::new(TWO), stream, piece, entry),
                    Ok((expected.to_vec(), Status::Done)),
                    "{} bytes, pieces of {piece}, {entry:?}",
                    stream.len()
                );
            }
        }
    }
}

#[test]
fn known_zlib_streams_decode_through_each_entry_point_and_each_split() {
    // The streams of Python's zlib at levels 1, 6, and 9 differ only in FLEVEL and FCHECK.
    for flg in [0x01, 0x9c, 0xda] {
        let stream = [&[0x78, flg][..], &ZLIB[2..]].concat();
        for piece in 1..=stream.len() {
            for entry in SMALL {
                assert_eq!(
                    session(&mut zlib::Decoder::new(), &stream, piece, entry),
                    Ok((TEXT.to_vec(), Status::Done)),
                    "FLG {flg:#04x}, pieces of {piece}, {entry:?}"
                );
            }
        }
    }
}

#[test]
fn a_stream_cut_inside_a_member_never_gives_done() {
    // Only a cut at the end of a gzip member gives `Done`. So a body that ends in a trailer is truncated.
    let two = [&GZIP[..], &FIELDS].concat();
    for cut in 0..=two.len() {
        let progress = gzip::Decoder::new(TWO).decode(&two[..cut], &mut [0; 64]);
        let status = if cut == GZIP.len() || cut == two.len() {
            Status::Done
        } else {
            Status::Input
        };
        assert_eq!(
            progress.map(|p| (p.read, p.status)),
            Ok((cut, status)),
            "gzip, cut at {cut}"
        );
    }
    for cut in 0..=ZLIB.len() {
        let progress = zlib::Decoder::new().decode(&ZLIB[..cut], &mut [0; 64]);
        let status = if cut == ZLIB.len() { Status::Done } else { Status::Input };
        assert_eq!(
            progress.map(|p| (p.read, p.status)),
            Ok((cut, status)),
            "zlib, cut at {cut}"
        );
    }
}

/// The refusal of a gzip `stream` with a limit of `members_max` members.
fn gzip_refusal(stream: &[u8], members_max: NonZero<u32>) -> (gzip::ErrorKind, u64) {
    let mut decoder = gzip::Decoder::new(members_max);
    let error = decoder
        .decode(stream, &mut [0; 64])
        .expect_err("the stream breaks a rule");
    assert_eq!(
        decoder.decode(&[], &mut [0; 1]),
        Err(error),
        "each call gives the refusal again"
    );
    (error.kind(), error.offset())
}

/// `stream` with `byte` at `at`.
fn with(stream: &[u8], at: usize, byte: u8) -> Vec<u8> {
    let mut stream = stream.to_vec();
    stream[at] = byte;
    stream
}

#[test]
fn each_malformed_gzip_stream_gives_its_kind_at_its_offset() {
    use gzip::ErrorKind::{Checksum, Deflate, Header, Length, Members, TrailingData};
    // ID1, ID2, CM, and a reserved bit of FLG.
    assert_eq!(gzip_refusal(&with(&GZIP, 0, 0x1e), ONE), (Header, 0));
    assert_eq!(gzip_refusal(&with(&GZIP, 1, 0x8c), ONE), (Header, 1));
    assert_eq!(gzip_refusal(&with(&GZIP, 2, 7), ONE), (Header, 2));
    assert_eq!(gzip_refusal(&with(&GZIP, 3, 0x20), ONE), (Header, 3));
    // Raw DEFLATE is not a gzip stream.
    assert_eq!(gzip_refusal(&RAW, ONE), (Header, 0));
    // The header CRC, the CRC-32, and ISIZE.
    assert_eq!(gzip_refusal(&with(&FIELDS, 37, FIELDS[37] ^ 1), ONE), (Checksum, 37));
    assert_eq!(gzip_refusal(&with(&GZIP, 29, GZIP[29] ^ 1), ONE), (Checksum, 29));
    assert_eq!(gzip_refusal(&with(&GZIP, 33, GZIP[33] + 1), ONE), (Length, 33));
    // A DEFLATE block of the reserved type 3 at the start of the DEFLATE stream.
    assert_eq!(
        gzip_refusal(&[&GZIP[..10], &[0x07]].concat(), ONE),
        (Deflate(deflate::ErrorKind::BlockType), 10)
    );
    // Zero padding, and a byte after a member that starts no member.
    assert_eq!(gzip_refusal(&[&GZIP[..], &[0]].concat(), TWO), (TrailingData, 37));
    assert_eq!(gzip_refusal(&[&GZIP[..], &[0x1f, 0]].concat(), TWO), (TrailingData, 37));
    // A second member after a limit of one.
    assert_eq!(gzip_refusal(&[&GZIP[..], &FIELDS].concat(), ONE), (Members, 37));
}

/// The caller owns the bytes after the member, as with the `GzDecoder` of flate2: the decoder neither reads nor
/// refuses them, wherever the input splits.
#[test]
fn a_decoder_of_one_member_leaves_the_bytes_after_it_to_the_caller() {
    for suffix in [&GZIP[..], &[0; 4], b"no member", &[]] {
        let stream = [&GZIP[..], suffix].concat();
        for piece in 1..=stream.len() {
            let mut decoder = gzip::Decoder::one_member();
            let (mut out, mut read, mut written) = ([0; 64], 0, 0);
            for input in stream.chunks(piece) {
                let progress = decoder.decode(input, &mut out[written..]).expect("the member is valid");
                read += progress.read;
                written += progress.written;
                let status = if read == GZIP.len() {
                    Status::Done
                } else {
                    Status::Input
                };
                assert_eq!(progress.status, status, "{read} bytes read in pieces of {piece}");
            }
            assert_eq!((read, &out[..written]), (GZIP.len(), TEXT), "pieces of {piece}");
        }
    }
    let mut decoder = gzip::Decoder::one_member();
    let error = decoder
        .decode(&with(&GZIP, 33, GZIP[33] + 1), &mut [0; 64])
        .map_err(gzip::Error::kind);
    assert_eq!(error, Err(gzip::ErrorKind::Length));
}

/// The refusal of a zlib `stream`.
fn zlib_refusal(stream: &[u8]) -> (zlib::ErrorKind, u64) {
    let mut decoder = zlib::Decoder::new();
    let error = decoder
        .decode(stream, &mut [0; 64])
        .expect_err("the stream breaks a rule");
    assert_eq!(
        decoder.decode(&[], &mut [0; 1]),
        Err(error),
        "each call gives the refusal again"
    );
    (error.kind(), error.offset())
}

#[test]
fn each_malformed_zlib_stream_gives_its_kind_at_its_offset() {
    use zlib::ErrorKind::{Checksum, Deflate, Dictionary, Header, TrailingData};
    // CM 7, CINFO 8, and FCHECK.
    assert_eq!(zlib_refusal(&with(&ZLIB, 0, 0x77)), (Header, 0));
    assert_eq!(zlib_refusal(&with(&ZLIB, 0, 0x88)), (Header, 0));
    assert_eq!(zlib_refusal(&with(&ZLIB, 1, 0x9d)), (Header, 1));
    // Raw DEFLATE is not HTTP `deflate`.
    assert_eq!(zlib_refusal(&RAW), (Header, 0));
    // FDICT with a valid FCHECK, then DICTID and a DEFLATE block of the reserved type 3. The refusal comes before
    // the decoder reads the dictionary or the DEFLATE stream.
    assert_eq!(zlib_refusal(&[0x78, 0x20, 0, 0, 0, 1, 0x07]), (Dictionary, 1));
    assert_eq!(
        zlib_refusal(&[&ZLIB[..2], &[0x07]].concat()),
        (Deflate(deflate::ErrorKind::BlockType), 2)
    );
    assert_eq!(zlib_refusal(&with(&ZLIB, 21, ZLIB[21] ^ 1)), (Checksum, 21));
    // A byte after the trailer: zero padding, in the call of the trailer and in a later call.
    assert_eq!(zlib_refusal(&[&ZLIB[..], &[0]].concat()), (TrailingData, 25));
    let mut decoder = zlib::Decoder::new();
    let done = decoder.decode(&ZLIB, &mut [0; 64]).map(|p| p.status);
    assert_eq!(done, Ok(Status::Done));
    let later = decoder.decode(&[0], &mut [0; 64]).map_err(|e| (e.kind(), e.offset()));
    assert_eq!(later, Err((TrailingData, 25)));
}

#[test]
fn a_buffer_that_does_not_continue_the_stream_is_refused_without_a_change() {
    use gzip::ErrorKind::Buffer;
    let two = [&GZIP[..], &FIELDS].concat();
    // The first call ends in the DEFLATE stream of the second member.
    let cut = GZIP.len() + 39 + 5;
    let mut buf = [0; 128];
    let mut decoder = gzip::Decoder::new(TWO);
    let first = decoder
        .decode_at(&two[..cut], &mut buf, 0)
        .expect("the start of the stream is valid");
    assert_eq!((first.read, first.status), (cut, Status::Input));
    let at = first.written;
    let refused = |decoder: &mut gzip::Decoder, buf: &mut [u8], at: Option<usize>| {
        let result = match at {
            Some(at) => decoder.decode_at(&two[cut..], buf, at),
            None => decoder.decode(&two[cut..], buf),
        };
        result.map_err(|e| (e.kind(), e.offset()))
    };
    // An `at` past the output so far, a buffer shorter than `at`, and a call of `decode`.
    assert_eq!(refused(&mut decoder, &mut buf, Some(at + 1)), Err((Buffer, cut as u64)));
    assert_eq!(
        refused(&mut decoder, &mut buf[..at - 1], Some(at)),
        Err((Buffer, cut as u64))
    );
    assert_eq!(refused(&mut decoder, &mut buf, None), Err((Buffer, cut as u64)));
    // The right `at` continues the stream.
    let rest = decoder
        .decode_at(&two[cut..], &mut buf, at)
        .map(|p| (p.written, p.status));
    assert_eq!(rest, Ok((TEXT.len() + FIELDS_TEXT.len() - at, Status::Done)));
    assert_eq!(&buf[..TEXT.len() + FIELDS_TEXT.len()], [TEXT, FIELDS_TEXT].concat());
    // A stream that started with `decode` keeps it.
    let mut decoder = zlib::Decoder::new();
    assert!(decoder.decode(&ZLIB[..5], &mut buf).is_ok_and(|p| p.read == 5));
    let refused = decoder
        .decode_at(&ZLIB[5..], &mut buf, 0)
        .map_err(|e| (e.kind(), e.offset()));
    assert_eq!(refused, Err((zlib::ErrorKind::Buffer, 5)));
}

/// Text of words from a small dictionary.
fn words(len: usize, seed: u64) -> Vec<u8> {
    const WORDS: [&[u8]; 8] = [b"the ", b"codec ", b"of ", b"a ", b"stream ", b"member ", b"\n", b"q"];
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.extend_from_slice(WORDS[usize::from((state >> 61).to_le_bytes()[0])]);
    }
    out.truncate(len);
    out
}

/// Encodes `input` in pieces of `piece` bytes into windows of `window` bytes, with `encode` of either format. The
/// last piece finishes the stream.
fn encode_session(
    mut encode: impl FnMut(&[u8], &mut [u8], Flush) -> Progress,
    input: &[u8],
    piece: usize,
    window: usize,
) -> Vec<u8> {
    let (mut out, mut start, mut end, mut calls) = (Vec::new(), 0, piece.min(input.len()), 0);
    let mut buffer = vec![0; window];
    loop {
        calls += 1;
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let flush = if end == input.len() { Flush::Finish } else { Flush::None };
        let progress = encode(&input[start..end], &mut buffer, flush);
        out.extend_from_slice(&buffer[..progress.written]);
        start += progress.read;
        match progress.status {
            Status::Done => {
                assert_eq!(start, input.len(), "the stream holds the whole input");
                return out;
            }
            Status::Input => end = (end + piece).min(input.len()),
            Status::Output => assert!(progress.written == window, "a call that needs output filled it"),
        }
    }
}

#[test]
fn each_split_of_the_input_and_the_output_gives_the_bytes_of_one_call() {
    // Outputs of 1 to 11 bytes split the header and the trailer of each format.
    let input = words(3000, 1);
    for level in LEVELS {
        let mut gzip = boxed_encoder!(gzip, level);
        let mut once = vec![0; gzip::Encoder::bound(input.len())];
        let done = gzip.encode(&input, &mut once, Flush::Finish);
        once.truncate(done.written);
        let mut zlib = boxed_encoder!(zlib, level);
        let mut zlib_once = vec![0; zlib::Encoder::bound(input.len())];
        let done = zlib.encode(&input, &mut zlib_once, Flush::Finish);
        zlib_once.truncate(done.written);
        for (piece, window) in [(1, 1), (7, 2), (1000, 9), (3000, 10), (3000, 11), (1000, 4096)] {
            gzip.reset(level);
            let split = encode_session(|i, o, f| gzip.encode(i, o, f), &input, piece, window);
            assert!(split == once, "gzip, {level:?}, pieces of {piece}, windows of {window}");
            zlib.reset(level);
            let split = encode_session(|i, o, f| zlib.encode(i, o, f), &input, piece, window);
            assert!(
                split == zlib_once,
                "zlib, {level:?}, pieces of {piece}, windows of {window}"
            );
        }
    }
}

#[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
mod independent {
    use super::{Entry, Flush, LEVELS, Level, NonZero, Status, gzip, session, words, zlib};

    #[cfg(feature = "std")]
    #[test]
    fn boxed_encoders_preserve_the_input_on_a_two_mib_thread_stack() {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(|| {
                let input = words(4096, 1);
                let mut decoded = vec![0; input.len()];
                let mut rival = libdeflater::Decompressor::new();
                macro_rules! check {
                    ($encoder:ty, $decode:ident, $level:expr) => {{
                        let mut encoder = <$encoder>::in_box(Box::new_uninit(), $level);
                        let mut output = vec![0; <$encoder>::bound(input.len())];
                        let p = encoder.encode(&input, &mut output, Flush::Finish);
                        assert_eq!((p.read, p.status), (input.len(), Status::Done));
                        decoded.fill(0xff);
                        assert_eq!(
                            rival.$decode(&output[..p.written], &mut decoded),
                            Ok(input.len())
                        );
                        assert_eq!(decoded, input);
                    }};
                }
                for level in LEVELS {
                    check!(rscodec::deflate::Encoder, deflate_decompress, level);
                    check!(gzip::Encoder, gzip_decompress, level);
                    check!(zlib::Encoder, zlib_decompress, level);
                }
            })
            .expect("the worker starts")
            .join()
            .expect("the worker encodes each format");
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

    fn inputs() -> Vec<Vec<u8>> {
        vec![
            Vec::new(),
            b"a".to_vec(),
            words(1000, 1),
            words(100_000, 2),
            random(70_000, 4),
            // The longest distance, 32 KiB.
            random(1 << 15, 9).into_iter().cycle().take(100_000).collect(),
        ]
    }

    /// The streams of libdeflate and zlib-rs at their levels: gzip members if `gzip`, else zlib streams, with
    /// those of miniz_oxide.
    fn streams(input: &[u8], gzip: bool) -> Vec<(String, Vec<u8>)> {
        let mut streams = Vec::new();
        for level in [1, 6, 12] {
            let lvl = libdeflater::CompressionLvl::new(level).expect("libdeflate has the level");
            let mut compressor = libdeflater::Compressor::new(lvl);
            let mut out = vec![0; input.len() + 1024];
            let written = if gzip {
                compressor.gzip_compress(input, &mut out)
            } else {
                compressor.zlib_compress(input, &mut out)
            };
            out.truncate(written.expect("the output holds the stream"));
            streams.push((format!("libdeflate-{level}"), out));
        }
        for level in [1, 6, 9] {
            let mut out = vec![0; input.len() * 2 + 1024];
            let config = zlib_rs::DeflateConfig {
                level,
                window_bits: if gzip { 31 } else { 15 },
                ..zlib_rs::DeflateConfig::default()
            };
            let (stream, code) = zlib_rs::compress_slice(&mut out, input, config);
            assert_eq!(code, zlib_rs::ReturnCode::Ok, "zlib-rs encodes the input");
            streams.push((format!("zlib-rs-{level}"), stream.to_vec()));
        }
        if !gzip {
            for level in [1, 6, 10] {
                streams.push((
                    format!("miniz_oxide-{level}"),
                    miniz_oxide::deflate::compress_to_vec_zlib(input, level),
                ));
            }
        }
        streams
    }

    #[test]
    fn the_streams_of_independent_encoders_decode_to_their_input() {
        for input in inputs() {
            let members = streams(&input, true);
            let count = NonZero::new(u32::try_from(members.len()).expect("a few members")).expect("members");
            let all = members
                .iter()
                .flat_map(|(_, member)| member.clone())
                .collect::<Vec<u8>>();
            let label = format!("{} bytes", input.len());
            // One call with each stream and all of its output, small and large sessions, and sessions of
            // `decode_at` in a buffer that slides.
            let entries = [
                (1 << 30, Entry::Window(input.len() * members.len() + 1)),
                (7, Entry::Window(13)),
                (4096, Entry::Window(4096)),
                (4096, Entry::Buffer(40 << 10)),
            ];
            for (piece, entry) in entries {
                for (encoder, member) in &members {
                    assert_eq!(
                        session(&mut gzip::Decoder::new(count), member, piece, entry),
                        Ok((input.clone(), Status::Done)),
                        "gzip of {encoder}, {label}, pieces of {piece}, {entry:?}"
                    );
                }
                assert_eq!(
                    session(&mut gzip::Decoder::new(count), &all, piece, entry),
                    Ok((input.repeat(members.len()), Status::Done)),
                    "the members of each encoder in one gzip stream, {label}, pieces of {piece}, {entry:?}"
                );
                for (encoder, stream) in streams(&input, false) {
                    assert_eq!(
                        session(&mut zlib::Decoder::new(), &stream, piece, entry),
                        Ok((input.clone(), Status::Done)),
                        "zlib of {encoder}, {label}, pieces of {piece}, {entry:?}"
                    );
                }
            }
        }
    }

    /// The level of libdeflate whose header the encoder writes at `level`.
    const fn libdeflate_level(level: Level) -> i32 {
        match level {
            Level::L1 => 1,
            Level::L6 => 6,
            _ => 9,
        }
    }

    #[test]
    fn rivals_decode_each_stream_of_the_encoders_to_its_input_and_the_headers_are_those_of_libdeflate() {
        let mut inputs = inputs();
        inputs.push(random(1 << 20, 18));
        let mut gzip = boxed_encoder!(gzip, Level::L1);
        let mut zlib = boxed_encoder!(zlib, Level::L1);
        for input in inputs {
            for level in LEVELS {
                let label = format!("{level:?}, {} bytes", input.len());
                let lvl = libdeflater::CompressionLvl::new(libdeflate_level(level)).expect("libdeflate has the level");
                let mut reference = vec![0; input.len() + 1024];
                let mut compressor = libdeflater::Compressor::new(lvl);
                let mut decompressor = libdeflater::Decompressor::new();
                let mut out = vec![0; input.len()];

                let mut member = vec![0; gzip::Encoder::bound(input.len())];
                gzip.reset(level);
                let progress = gzip.encode(&input, &mut member, Flush::Finish);
                assert_eq!(progress.status, Status::Done, "{label}");
                member.truncate(progress.written);
                let len = compressor
                    .gzip_compress(&input, &mut reference)
                    .expect("the output holds it");
                assert_eq!(member[..10], reference[..10.min(len)], "the gzip header, {label}");
                let decoded = decompressor.gzip_decompress(&member, &mut out).ok();
                assert!(
                    decoded == Some(input.len()) && out == input,
                    "libdeflate decodes the member, {label}"
                );
                assert!(
                    zlib_rs_decode(&member, 31, input.len()) == input,
                    "zlib-rs decodes the member, {label}"
                );

                let mut stream = vec![0; zlib::Encoder::bound(input.len())];
                zlib.reset(level);
                let progress = zlib.encode(&input, &mut stream, Flush::Finish);
                assert_eq!(progress.status, Status::Done, "{label}");
                stream.truncate(progress.written);
                let len = compressor
                    .zlib_compress(&input, &mut reference)
                    .expect("the output holds it");
                assert_eq!(stream[..2], reference[..2.min(len)], "the zlib header, {label}");
                let decoded = decompressor.zlib_decompress(&stream, &mut out).ok();
                assert!(
                    decoded == Some(input.len()) && out == input,
                    "libdeflate decodes the stream, {label}"
                );
                assert!(
                    zlib_rs_decode(&stream, 15, input.len()) == input,
                    "zlib-rs decodes the stream, {label}"
                );
                let miniz = miniz_oxide::inflate::decompress_to_vec_zlib(&stream);
                assert!(
                    miniz.ok().as_deref() == Some(&input[..]),
                    "miniz_oxide decodes the stream, {label}"
                );
            }
        }
    }

    /// The output of zlib-rs for `stream` with `window_bits`, which decodes to `len` bytes.
    fn zlib_rs_decode(stream: &[u8], window_bits: i32, len: usize) -> Vec<u8> {
        let mut out = vec![0; len + 1];
        let (decoded, code) = zlib_rs::decompress_slice(&mut out, stream, zlib_rs::InflateConfig { window_bits });
        assert_eq!(code, zlib_rs::ReturnCode::Ok, "zlib-rs decodes the stream");
        decoded.to_vec()
    }
}
