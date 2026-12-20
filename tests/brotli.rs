//! Contracts of the Brotli decoder. Each expected result comes from RFC 7932, or from an independent encoder:
//! the input that Google's library, mbrotli, or burli encoded.

use rscodec::{
    brotli::{Decoder, Error, ErrorKind, TABLES_MAX, WINDOW_MAX},
    stream::Status,
};

/// The most calls of one session. A decoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 22;

/// A work limit that no test reaches.
const WORK: usize = usize::MAX;

/// Decodes `stream` in one call, with an arena and a window for each stream.
fn decode_once(stream: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
    let mut out = vec![0; capacity];
    let progress = Decoder::new(&mut tables, &mut window).decode(stream, &mut out, WORK)?;
    assert_eq!(
        (progress.status, progress.read),
        (Status::Done, stream.len()),
        "one call reads the whole stream"
    );
    out.truncate(progress.written);
    Ok(out)
}

/// Decodes `stream` in pieces of `piece` bytes into outputs of `output` bytes, with a window of `window`
/// bytes. Each call gets only the bytes after the last byte read.
fn decode_session(stream: &[u8], piece: usize, output: usize, window: usize) -> Result<Vec<u8>, Error> {
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; window]);
    let mut decoder = Decoder::new(&mut tables, &mut window);
    let (mut out, mut start, mut end) = (Vec::new(), 0, 0);
    let mut buffer = vec![0; output];
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let progress = decoder.decode(&stream[start..end], &mut buffer, WORK)?;
        out.extend_from_slice(&buffer[..progress.written]);
        start += progress.read;
        if progress.status == Status::Done {
            assert_eq!(start, stream.len(), "the stream ends at the end of its input");
            break;
        }
        if progress.status == Status::Input {
            assert_eq!(start, end, "a call that needs input reads all of it");
            assert!(end < stream.len(), "a complete stream never needs more input");
            // A call with no input or output must keep the bits that the previous call read.
            let pause = decoder.decode(&[], &mut [], WORK)?;
            assert_eq!((pause.read, pause.written), (0, 0));
            end = (end + piece).min(stream.len());
        }
    }
    Ok(out)
}

#[test]
fn known_streams_of_rfc_7932_decode_to_their_bytes() {
    // An empty stream: window 16, then a last and empty meta-block.
    assert_eq!(decode_once(&[0x06], 16), Ok(Vec::new()));
    // An uncompressed meta-block of "hello", then a last and empty meta-block, from mbrotli's guide.
    let hello = [0x0b, 0x02, 0x80, b'h', b'e', b'l', b'l', b'o', 0x03];
    assert_eq!(decode_once(&hello, 16), Ok(b"hello".to_vec()));
    // The bytes after the stream stay unread.
    let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
    let mut stream = hello.to_vec();
    stream.extend_from_slice(b"xyz");
    let progress = Decoder::new(&mut tables, &mut window).decode(&stream, &mut [0; 16], WORK);
    assert_eq!(
        progress.map(|p| (p.read, p.written, p.status)),
        Ok((hello.len(), 5, Status::Done))
    );
}

#[test]
fn a_complete_stored_stream_respects_the_work_limit_and_leaves_the_following_bytes() {
    // RFC 7932 stores five bytes with a 22-bit window, then an empty final meta-block.
    let mut stream = [0x0b, 0x02, 0x80, b'h', b'e', b'l', b'l', b'o', 0x03, 0xd1];
    let mut decoder = Decoder::new([], []);
    let mut out = [0; 5];
    let progress = decoder
        .decode_at(&stream, &mut out, 0, 5)
        .expect("five bytes of work cover the stored block");
    assert_eq!((progress.read, progress.written, progress.status), (9, 5, Status::Done));
    assert_eq!(&out, b"hello");
    decoder.reset();
    let error = decoder
        .decode_at(&stream, &mut out, 0, 4)
        .expect_err("the fifth byte exceeds the work limit");
    assert_eq!(error.kind(), ErrorKind::Work);
    decoder.reset();
    stream[8] |= 0x80;
    let error = decoder
        .decode_at(&stream, &mut out, 0, 5)
        .expect_err("the final header has nonzero padding");
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Header, 8));
}

#[test]
fn the_test_vectors_of_googles_repository_decode_to_their_files() {
    // The checksum list names each fetched file: `X.compressed` and `X.compressed.NN` decode to `X`.
    let data = std::path::Path::new("tests/data");
    let read = |name: &str| std::fs::read(data.join(name)).expect("fetch the Brotli vectors of tests/data/README.md");
    let list = String::from_utf8(read("brotli.sha256")).expect("the list is text");
    let mut vectors = 0;
    for name in list
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, name)| name))
    {
        let Some((file, _)) = name.split_once(".compressed") else {
            continue;
        };
        let (stream, expected) = (read(name), read(file));
        assert_eq!(
            decode_once(&stream, expected.len()).as_deref(),
            Ok(expected.as_slice()),
            "{name}"
        );
        assert_eq!(
            decode_session(&stream, 61, 777, WINDOW_MAX).as_deref(),
            Ok(expected.as_slice()),
            "{name} in a session"
        );
        vectors += 1;
    }
    assert_eq!(vectors, 45, "each vector of the list decodes");
}

#[test]
fn a_distant_copy_reads_the_start_of_the_output() {
    // The first meta-block stores 6 MiB minus three bytes in a 24-bit window.
    const HISTORY: usize = (3 << 21) - 3;
    let mut stream = vec![0x4f, 0xfe, 0xff, 0xaf, b'a', b'b'];
    stream.resize(4 + HISTORY, b'x');
    // The final meta-block copies two bytes. Its only distance symbol is 57, with 21 zero extra bits.
    stream.extend_from_slice(&[0x11, 0, 0, 0, 0x02, 0x20, 0, 0x89, 0x1c, 0, 0, 0]);
    let end = stream.len();
    stream.extend_from_slice(&[0xff; 16]);
    let mut tables = vec![0; TABLES_MAX];
    let mut output = vec![0; HISTORY + 2];
    let mut decoder = Decoder::new(&mut tables, []);
    for input in [&stream[..end], &stream] {
        decoder.reset();
        output[HISTORY..].fill(0);
        let progress = decoder
            .decode_at(input, &mut output, 0, WORK)
            .expect("the long distance fits the window");
        assert_eq!(
            (progress.status, progress.read, progress.written),
            (Status::Done, end, output.len())
        );
        assert_eq!(&output[HISTORY..], b"ab");
    }
}

#[test]
fn each_malformed_header_gives_its_kind_at_the_offset_of_its_unit() {
    let refusal = |stream: &[u8]| {
        let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
        let error = Decoder::new(&mut tables, &mut window)
            .decode(stream, &mut [0; 64], WORK)
            .expect_err("the stream breaks RFC 7932");
        (error.kind(), error.offset())
    };
    // 0010001 is the large window of RFC 9841.
    assert_eq!(refusal(&[0x11, 0x00]), (ErrorKind::Header, 0));
    // A padding bit after the last and empty meta-block.
    assert_eq!(refusal(&[0x86]), (ErrorKind::Header, 0));
    // A meta-block length of 5 nibbles whose last nibble is zero.
    assert_eq!(refusal(&[0x14, 0x00, 0x00, 0x00]), (ErrorKind::Header, 0));
    // The reserved bit of a metadata block.
    assert_eq!(refusal(&[0x1c]), (ErrorKind::Header, 0));
    // The padding of the final header is invalid after the stored "hello" block.
    let stored = [0x0b, 0x02, 0x80, b'h', b'e', b'l', b'l', b'o', 0x83];
    assert_eq!(refusal(&stored), (ErrorKind::Header, 8));
    let error = decode_session(&stored, 1, 2, WINDOW_MAX).expect_err("the last header has a nonzero padding bit");
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Header, 8));
}

#[test]
fn a_split_header_reports_the_byte_of_the_failed_prefix_or_map_unit() {
    // The first literal code starts at bit 41. A singleton length code for length eight fills a 256-entry table.
    let table = &[0x5b, 0, 0, 1, 0, 0, 0, 0x80, 3, 0, 0][..];
    let cases = [
        // All 18 code length code lengths are zero. The last starts at bit 77.
        (
            &[0x5b, 0, 0, 1, 0, 0, 0, 0, 0, 0][..],
            ErrorKind::CodeLengths,
            9,
            0,
            WORK,
        ),
        // Three consecutive zero repeats describe 10, 74, then 586 symbols. The third starts at bit 87.
        (
            &[0x5b, 0, 0, 1, 0, 0, 0x80, 3, 0, 0, 0xfe, 3],
            ErrorKind::CodeLengths,
            10,
            0,
            WORK,
        ),
        // Lengths 2, 1, 1 exceed the code space. The third starts at bit 50 in the length alphabet.
        (&[0x5b, 0, 0, 1, 0, 0xd8, 0x1d], ErrorKind::CodeLengths, 6, 0, WORK),
        // The same lengths exceed the literal code space at bit 53.
        (&[0x5b, 0, 0, 1, 0, 0xb8, 0x0b], ErrorKind::CodeLengths, 6, 0, WORK),
        // The simple context-map code starts at bit 48 and gives symbol 2 twice.
        (
            &[0x5b, 0, 0, 1, 0x80, 0x28, 0x25, 1],
            ErrorKind::CodeLengths,
            6,
            0,
            WORK,
        ),
        // Four runs of 15 fill 60 entries of the 64-entry map. The next run of eight starts at bit 74.
        (
            &[0x5b, 0, 0, 1, 0x80, 0x28, 0x85, 0xfd, 0xff, 7],
            ErrorKind::Header,
            9,
            0,
            WORK,
        ),
        // Each table needs at least 1,024 bytes of work. The map table starts at bit 48.
        (&[0x5b, 0, 0, 1, 0x80, 0x28, 0x85, 1], ErrorKind::Work, 6, 0, 1023),
        (table, ErrorKind::Workspace, 5, 0, WORK),
        (table, ErrorKind::Work, 5, 256, 1023),
    ];
    for (stream, kind, offset, entries, work) in cases {
        for split in 0..=stream.len() {
            let mut tables = vec![u32::MAX; entries];
            let mut decoder = Decoder::new(&mut tables, []);
            let result = match decoder.decode_at(&stream[..split], &mut [], 0, work) {
                Ok(p) => {
                    assert_eq!((p.status, p.read, p.written), (Status::Input, split, 0));
                    decoder.decode_at(&stream[split..], &mut [], 0, work)
                }
                err => err,
            };
            let error = result.expect_err("the final field exceeds its format or resource limit");
            assert_eq!(
                (error.kind(), error.offset()),
                (kind, offset),
                "split {split} of {stream:02x?}"
            );
            assert!(
                tables.iter().all(|&entry| entry == u32::MAX),
                "a refused table writes no entries"
            );
        }
    }
}

#[test]
fn a_context_map_work_limit_reports_the_first_byte_of_its_symbol() {
    // The table takes 1,024 bytes. Four runs of 14 leave eight entries. The last run starts at bit 74.
    let run = [0x5b, 0, 0, 1, 0x80, 0x28, 0x85, 0x75, 0x77, 7];
    // Four runs of 15 and three individual entries leave one entry. Its symbol starts at bit 77.
    let single = [0x5b, 0, 0, 1, 0x80, 0x28, 0x85, 0xfd, 0xff, 3];
    for (stream, work) in [(run, 1024 + 56), (single, 1024 + 63)] {
        let error = Decoder::new([], [])
            .decode_at(&stream, &mut [], 0, work)
            .expect_err("the final map symbol exceeds the remaining work");
        assert_eq!((error.kind(), error.offset()), (ErrorKind::Work, 9));
    }
}

#[test]
fn a_window_larger_than_the_lent_window_refuses_before_the_tables() {
    // Window 24: bits 1111, then a last and empty meta-block.
    let stream = [0x3f];
    let (mut tables, mut window) = (vec![7; TABLES_MAX], vec![0; 1 << 20]);
    let error = Decoder::new(&mut tables, &mut window)
        .decode(&stream, &mut [0; 16], WORK)
        .expect_err("the stream needs a window of 16 MiB");
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Window, 0));
    assert!(tables.iter().all(|&entry| entry == 7), "the refusal writes no table");
    // decode_at needs no window.
    let mut tables = vec![0; TABLES_MAX];
    let progress = Decoder::new(&mut tables, [0u8; 0]).decode_at(&stream, &mut [0; 16], 0, WORK);
    assert_eq!(progress.map(|p| p.status), Ok(Status::Done));
}

#[cfg(not(target_family = "wasm"))]
mod rivals {
    use rscodec::brotli::window_bytes;

    use super::{
        CALLS_MAX, Decoder, Error, ErrorKind, Status, TABLES_MAX, WINDOW_MAX, WORK, decode_once, decode_session,
    };

    /// Decodes `stream` into one buffer with `decode_at`, in pieces of `piece` bytes, and slides when it is full.
    fn decode_at_session(stream: &[u8], piece: usize, capacity: usize) -> Result<Vec<u8>, Error> {
        let mut tables = vec![0; TABLES_MAX];
        let mut decoder = Decoder::new(&mut tables, [0u8; 0]);
        let mut buf = vec![0; capacity];
        let (mut out, mut at, mut start, mut end) = (Vec::new(), 0, 0, 0);
        for calls in 1.. {
            assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
            let progress = decoder.decode_at(&stream[start..end], &mut buf, at, WORK)?;
            out.extend_from_slice(&buf[at..at + progress.written]);
            at += progress.written;
            start += progress.read;
            match progress.status {
                Status::Done => break,
                Status::Input => end = (end + piece).min(stream.len()),
                Status::Output => at = decoder.slide(&mut buf),
            }
        }
        Ok(out)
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

    /// Text with repeats that reach `period` bytes back.
    fn far(len: usize, period: usize) -> Vec<u8> {
        let block = random(period, 7);
        block.iter().copied().cycle().take(len).collect()
    }

    /// Google's stream of `input` at `quality` and window `lgwin`.
    fn google(input: &[u8], quality: u8, lgwin: u8) -> Vec<u8> {
        let mut out = vec![0; input.len() * 2 + 1024];
        let len = brotlic::compress(
            input,
            &mut out,
            brotlic::Quality::new(quality).expect("a quality from 0 to 11"),
            brotlic::WindowSize::new(lgwin).expect("a window from 10 to 24"),
            brotlic::CompressionMode::Generic,
        )
        .expect("the output holds the stream");
        out.truncate(len);
        out
    }

    fn mbrotli(input: &[u8], quality: u8, lgwin: u8) -> Vec<u8> {
        let config = mbrotli::EncoderConfig::new()
            .with_quality(mbrotli::Quality::try_from(quality).expect("a quality from 0 to 11"))
            .with_window(mbrotli::Window::standard(lgwin).expect("a window from 10 to 24"));
        let mut compressor = mbrotli::Compressor::new(config).expect("the configuration is valid");
        compressor.compress(input).expect("mbrotli encodes each input")
    }

    fn burli(input: &[u8], quality: u8, lgwin: u8) -> Vec<u8> {
        let options = burli::Options::default()
            .with_quality(quality)
            .and_then(|options| options.with_window_bits(lgwin))
            .expect("a quality from 0 to 5 and a window from 10 to 24");
        burli::compress_with_options(input, &options).expect("burli encodes each input")
    }

    fn inputs() -> Vec<(&'static str, Vec<u8>)> {
        let text = text();
        vec![
            ("empty", Vec::new()),
            ("one", b"a".to_vec()),
            ("short", text[..61].to_vec()),
            ("text", text.clone()),
            ("text-twice", [text.as_slice(), text.as_slice()].concat()),
            ("random", random(70_000, 3)),
            ("far", far(100_000, 40_000)),
            ("mixed", [random(5_000, 9), text.clone(), random(300, 5), text].concat()),
        ]
    }

    #[test]
    fn each_stream_of_each_encoder_decodes_to_its_input() {
        for (name, input) in inputs() {
            for quality in 0..=11 {
                for lgwin in [10, 16, 22, 24] {
                    let mut streams = vec![("google", google(&input, quality, lgwin))];
                    streams.push(("mbrotli", mbrotli(&input, quality, lgwin)));
                    if quality <= 5 {
                        streams.push(("burli", burli(&input, quality, lgwin)));
                    }
                    for (encoder, stream) in streams {
                        let decoded = decode_once(&stream, input.len());
                        assert!(
                            decoded.as_deref() == Ok(input.as_slice()),
                            "the stream of {encoder} at quality {quality}, window {lgwin}, of {name} decodes to \
                             its input: {:?}",
                            decoded.map(|out| out.len())
                        );
                    }
                }
            }
        }
    }

    /// A stream of about 4 KiB with copies that wrap the smallest window that `decode` takes, 1,024 bytes.
    fn wrapping_stream() -> (Vec<u8>, Vec<u8>) {
        let input = [&text()[..9_000], &far(12_000, 900)].concat();
        let stream = google(&input, 11, 10);
        assert!(
            (3_000..6_000).contains(&stream.len()),
            "the stream has about 4 KiB: {}",
            stream.len()
        );
        (input, stream)
    }

    #[test]
    fn each_split_of_the_input_and_the_output_gives_the_bytes_of_one_call() {
        let (input, stream) = wrapping_stream();
        let window = 1 << 10;
        for piece in 1..=64 {
            assert_eq!(
                decode_session(&stream, piece, 4096, window).as_deref(),
                Ok(input.as_slice()),
                "pieces of {piece} bytes"
            );
        }
        for output in 1..=64 {
            assert_eq!(
                decode_session(&stream, stream.len(), output, window).as_deref(),
                Ok(input.as_slice()),
                "outputs of {output} bytes"
            );
            assert_eq!(
                decode_at_session(&stream, 7, 2 * window + output).as_deref(),
                Ok(input.as_slice()),
                "a buffer of {} bytes",
                2 * window + output
            );
        }
    }

    #[test]
    fn an_output_of_zero_bytes_writes_nothing_and_asks_for_output() {
        let (_, stream) = wrapping_stream();
        let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
        let mut decoder = Decoder::new(&mut tables, &mut window);
        let mut read = 0;
        for calls in 1.. {
            assert!(calls <= CALLS_MAX, "the decoder makes progress");
            let progress = decoder
                .decode(&stream[read..], &mut [], WORK)
                .expect("the stream is valid");
            assert_eq!(progress.written, 0, "an empty output takes no byte");
            read += progress.read;
            if progress.status == Status::Output && progress.read == 0 {
                break;
            }
        }
    }

    #[test]
    fn each_truncated_prefix_asks_for_input() {
        let (_, stream) = wrapping_stream();
        let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
        let mut decoder = Decoder::new(&mut tables, &mut window);
        let mut out = vec![0; 64 << 10];
        for len in 0..stream.len() {
            decoder.reset();
            let progress = decoder
                .decode(&stream[..len], &mut out, WORK)
                .expect("a prefix breaks no rule");
            assert_eq!(
                (progress.status, progress.read),
                (Status::Input, len),
                "a prefix of {len} bytes never completes"
            );
        }
    }

    #[test]
    fn an_expansion_bomb_stops_at_the_output_limit_with_exact_counts() {
        let stream = mbrotli(&vec![0; 8 << 20], 5, 22);
        assert!(stream.len() < 1024, "8 MiB of zeros encode to a few bytes");
        let (mut tables, mut window) = (vec![0; TABLES_MAX], vec![0; WINDOW_MAX]);
        let mut decoder = Decoder::new(&mut tables, &mut window);
        let mut out = vec![1; 64 << 10];
        let progress = decoder.decode(&stream, &mut out, WORK).expect("the stream is valid");
        assert_eq!(
            (progress.status, progress.written),
            (Status::Output, 64 << 10),
            "the call stops at a full output"
        );
        assert!(out.iter().all(|&byte| byte == 0), "the output holds the decoded zeros");
        assert!(progress.read <= stream.len(), "the call reads at most the stream");
    }

    #[test]
    fn a_small_arena_refuses_the_codes_that_do_not_fit_it() {
        let input = text();
        let stream = google(&input, 11, 22);
        let mut tables = vec![0; 256];
        let error = Decoder::new(&mut tables, [0u8; 0])
            .decode_at(&stream, &mut vec![0; input.len()], 0, WORK)
            .expect_err("one code of 256 entries leaves no room");
        assert_eq!(error.kind(), ErrorKind::Workspace);
        // The smallest arena that serves the stream is too small for the wide roots, so it decodes with narrow
        // roots, and one entry less refuses. A typical stream needs a small part of the worst case.
        let decode = |entries: usize| {
            let mut tables = vec![0; entries];
            let mut buf = vec![0; input.len()];
            let progress = Decoder::new(&mut tables, [0u8; 0]).decode_at(&stream, &mut buf, 0, WORK);
            progress.map(|p| (p.status, buf[..p.written] == *input))
        };
        let (mut refused, mut served) = (256, TABLES_MAX / 64);
        while served - refused > 1 {
            let middle = refused.midpoint(served);
            match decode(middle) {
                Ok(_) => served = middle,
                Err(error) if error.kind() == ErrorKind::Workspace => refused = middle,
                Err(error) => panic!("an arena of {middle} entries gives {error}"),
            }
        }
        assert_eq!(decode(served), Ok((Status::Done, true)));
        assert_eq!(
            decode(served - 1).map_err(rscodec::brotli::Error::kind),
            Err(ErrorKind::Workspace)
        );
    }

    #[test]
    fn three_short_codes_fit_the_work_budget_also_in_a_large_arena() {
        let input = b"ab".repeat(64);
        let stream = google(&input, 11, 22);
        // Three eight-bit roots hold all codes. The literal and distance maps have 64 and four entries.
        let entries = 3 * 256;
        let work = entries * size_of::<u32>() + 64 + 4 + input.len();
        for capacity in [entries, TABLES_MAX] {
            let mut tables = vec![0; capacity];
            let mut out = vec![0; input.len()];
            let progress = Decoder::new(&mut tables, []).decode_at(&stream, &mut out, 0, work);
            assert_eq!(
                progress.map(|p| (p.status, p.read, p.written)),
                Ok((Status::Done, stream.len(), input.len()))
            );
            assert_eq!(out, input);
        }
    }

    #[test]
    fn the_work_limit_stops_a_call_that_passes_it() {
        let input = text();
        let stream = google(&input, 11, 22);
        let mut tables = vec![0; TABLES_MAX];
        let error = Decoder::new(&mut tables, [0u8; 0])
            .decode_at(&stream, &mut vec![0; input.len()], 0, input.len())
            .expect_err("the tables and the output pass the length of the output");
        assert_eq!(error.kind(), ErrorKind::Work);
        let progress = Decoder::new(&mut tables, [0u8; 0]).decode_at(&stream, &mut vec![0; input.len()], 0, 4 << 20);
        assert_eq!(progress.map(|p| p.status), Ok(Status::Done));
    }

    #[test]
    fn decode_at_refuses_a_buffer_that_does_not_continue_the_stream() {
        let input = text();
        let stream = google(&input, 5, 22);
        let mut tables = vec![0; TABLES_MAX];
        let mut decoder = Decoder::new(&mut tables, [0u8; 0]);
        let mut buf = vec![0; input.len()];
        let first = decoder
            .decode_at(&stream[..100], &mut buf, 0, WORK)
            .expect("the prefix is valid");
        let error = decoder
            .decode_at(&stream[first.read..], &mut buf, first.written + 1, WORK)
            .expect_err("the buffer skips a byte");
        assert_eq!(error.kind(), ErrorKind::Buffer);
        let rest = decoder
            .decode_at(&stream[first.read..], &mut buf, first.written, WORK)
            .expect("the right buffer continues");
        assert_eq!(rest.status, Status::Done);
        assert_eq!(buf, input);
        // A stream that started with decode refuses decode_at.
        let mut window = vec![0; WINDOW_MAX];
        let mut decoder = Decoder::new(&mut tables, &mut window);
        let progress = decoder
            .decode(&stream[..100], &mut [0; 64], WORK)
            .expect("the prefix is valid");
        let error = decoder
            .decode_at(&stream[progress.read..], &mut buf, 0, WORK)
            .expect_err("the stream keeps its window");
        assert_eq!(error.kind(), ErrorKind::Buffer);
    }

    #[test]
    fn a_window_of_any_size_from_the_stream_window_decodes_each_session() {
        let input = far(300_000, 40_000);
        let stream = google(&input, 5, 16);
        for window in [1 << 16, (1 << 16) + 1, 100_000] {
            assert_eq!(
                decode_session(&stream, 1000, 777, window).as_deref(),
                Ok(input.as_slice()),
                "a window of {window} bytes"
            );
        }
        // A window without the 16 bytes past the stream window refuses.
        let error = decode_session(&stream, 1000, 777, (1 << 16) - 1).expect_err("the window is 1 byte short");
        assert_eq!(error.kind(), ErrorKind::Window);
    }

    #[test]
    fn the_first_byte_gives_the_window_that_decodes_the_stream() {
        assert_eq!(window_bytes(&[]), Ok(None), "an empty prefix requests more input");
        // 0010001 is the large window of RFC 9841.
        let refusal = window_bytes(&[0x11]).map_err(|error| (error.kind(), error.offset()));
        assert_eq!(refusal, Err((ErrorKind::Header, 0)));
        let input = text();
        for lgwin in 10..=24 {
            let stream = google(&input, 5, lgwin);
            let window = 1 << lgwin;
            assert_eq!(window_bytes(&stream[..1]), Ok(Some(window)), "window bits {lgwin}");
            assert_eq!(
                decode_session(&stream, 1000, 777, window).as_deref(),
                Ok(input.as_slice()),
                "a window of {window} bytes"
            );
        }
    }
}
