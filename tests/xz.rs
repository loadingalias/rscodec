//! Contracts of the XZ decoder. XZ Utils encoded the fixtures independently.

use rscodec::{
    stream::Status,
    xz::{BlockChecks, Decoder, Error, ErrorKind, LITERAL_CONTEXT_WORDS, Limits, LzmaHeader},
};

const CRC32: &[u8] = include_bytes!("data/xz/crc32.xz");
const CRC64: &[u8] = include_bytes!("data/xz/crc64.xz");
const SHA256: &[u8] = include_bytes!("data/xz/sha256.xz");
const STORED: &[u8] = include_bytes!("data/xz/stored.xz");
const NONE: &[u8] = include_bytes!("data/xz/none.xz");
const EMPTY: &[u8] = include_bytes!("data/xz/empty.xz");
const FILTERS: &[u8] = include_bytes!("data/xz/filters.xz");
const FILTERS_START: &[u8] = include_bytes!("data/xz/filters-start.xz");
const LIMITS: Limits = Limits {
    input_bytes: u64::MAX,
    output_bytes: 1 << 20,
};

fn body() -> Vec<u8> {
    let mut plain = (0..251).collect::<Vec<u8>>().repeat(23);
    plain.extend(b"checked record\n".repeat(600));
    plain.extend((1..=250).rev().collect::<Vec<u8>>().repeat(3));
    plain
}

fn run(stream: &[u8], source: usize, destination: usize, window: usize) -> Result<Vec<u8>, Error> {
    embedded(
        &mut Decoder::new(vec![0; window], LIMITS).one_stream(),
        stream,
        source,
        destination,
    )
}

/// Decodes a stream before another field, which must stay unread. The field is longer than any symbol.
fn embedded<W: AsMut<[u8]>, L: AsMut<[u16]>>(
    decoder: &mut Decoder<W, L>,
    stream: &[u8],
    source: usize,
    destination: usize,
) -> Result<Vec<u8>, Error> {
    let input = [stream, b"the next field of the enclosing format"].concat();
    let (output, read) = collect(decoder, &input, source, destination)?;
    assert_eq!(read, stream.len(), "the enclosing field stays unread");
    Ok(output)
}

/// Decodes the input in pieces. Gives the output, and the count of the input bytes that the decoder read.
fn collect<W: AsMut<[u8]>, L: AsMut<[u16]>>(
    decoder: &mut Decoder<W, L>,
    input: &[u8],
    source: usize,
    destination: usize,
) -> Result<(Vec<u8>, usize), Error> {
    let mut buffer = vec![0; destination];
    let (mut output, mut at) = (Vec::new(), 0);
    loop {
        let piece = &input[at..input.len().min(at + source)];
        let p = decoder.decode(piece, &mut buffer, usize::MAX)?;
        at += p.read;
        output.extend_from_slice(&buffer[..p.written]);
        if p.status == Status::Output {
            assert_eq!(p.written, destination, "an output request fills the destination");
        } else if at == input.len() || (p.status == Status::Done && p.read < piece.len()) {
            decoder.finish()?;
            return Ok((output, at));
        } else {
            assert_eq!(p.read, piece.len(), "an input request consumes the offered piece");
        }
        assert!(p.read != 0 || p.written != 0);
    }
}

#[test]
fn each_checked_stream_resumes_across_short_input_and_output() {
    let expected = body();
    for stream in [CRC32, CRC64, SHA256] {
        for (source, destination) in [(1, 1), (19, 257), (21, 4095), (32768, 32768)] {
            assert_eq!(
                run(stream, source, destination, 4096).expect("checked stream"),
                expected
            );
        }
    }
    assert_eq!(
        embedded(
            &mut Decoder::with_workspace([0; 4096], &mut [], LIMITS, BlockChecks::Required).one_stream(),
            STORED,
            1,
            7,
        )
        .expect("a stored chunk needs no literal probabilities"),
        (0..73).collect::<Vec<u8>>()
    );
}

#[test]
fn dictionary_and_model_resets_reproduce_the_external_decoder_output() {
    let bytes = run(include_bytes!("data/xz/resets.xz"), 61, 273, 8 << 20).expect("reset stream");
    assert_eq!(bytes.len(), 112_882);
    assert_eq!(
        rscrypto::Sha256::digest(&bytes),
        [
            0x2a, 0x2f, 0x12, 0x7d, 0x64, 0x6b, 0xe8, 0x06, 0xb7, 0xc2, 0xe7, 0x3c, 0x8f, 0x8e, 0x50, 0xbe, 0x31, 0x24,
            0x6f, 0xe8, 0xb9, 0xa5, 0x43, 0x42, 0xbd, 0x79, 0xab, 0x48, 0xa9, 0x77, 0xfc, 0x02
        ]
    );
}

#[test]
fn a_short_destination_resumes_and_a_bad_block_check_terminates_the_stream() {
    let mut decoder = Decoder::new([0; 4096], LIMITS);
    let mut damaged = CRC64.to_vec();
    // XZ Utils reports a 512-byte block at offset 12. Its final eight bytes contain CRC-64/XZ.
    damaged[516] ^= 1;
    let progress = decoder
        .decode(&damaged, &mut [], usize::MAX)
        .expect("short destination");
    assert_eq!((progress.status, progress.written), (Status::Output, 0));
    let mut output = vec![0; body().len()];
    let failure = decoder
        .decode(&damaged[progress.read..], &mut output, usize::MAX)
        .expect_err("block check");
    assert_eq!(failure.kind, ErrorKind::BlockCheck);
    assert_eq!(progress.read + failure.read, 524);
    assert_eq!(failure.written, output.len());
    assert_eq!(output, body());
    let sticky = decoder
        .decode(CRC64, &mut output, usize::MAX)
        .expect_err("a failed stream needs reset");
    assert_eq!(
        (sticky.kind, sticky.offset, sticky.read, sticky.written),
        (failure.kind, failure.offset, 0, 0)
    );
    decoder.reset();
    assert_eq!(
        decoder
            .decode(CRC64, &mut output, usize::MAX)
            .expect("new stream")
            .status,
        Status::Done
    );
}

/// Code for each branch filter in the order of the IDs, from x86: 32 groups of four words. Then 64 groups of all.
fn code() -> Vec<u8> {
    /// For each filter, the bits that its instructions fix in a group of little-endian words, and their values.
    const WORDS: [[(u32, u32); 4]; 8] = [
        // x86: bytes that are often an opcode or the top byte of an operand replace these words.
        [(0, 0); 4],
        // PowerPC: BL.
        [(0x0300_00fc, 0x0100_0048); 4],
        // IA-64: a bundle with a branch in each slot that its template allows.
        [
            (0x0001_c010, 0x0000_0010),
            (0x0380_3c00, 0x0000_1400),
            (0x0078_0000, 0x0028_0000),
            (0xf000_0007, 0x5000_0000),
        ],
        // ARM: BL, with one other instruction.
        [
            (0xff00_0000, 0xeb00_0000),
            (0, 0),
            (0xff00_0000, 0xeb00_0000),
            (0xff00_0000, 0xeb00_0000),
        ],
        // ARM Thumb: BL at a multiple of four bytes, and between two words.
        [
            (0xf800_f800, 0xf800_f000),
            (0xf800_0000, 0xf000_0000),
            (0x0000_f800, 0x0000_f800),
            (0xf800_f800, 0xf800_f000),
        ],
        // SPARC: CALL forward and back.
        [
            (0x0000_c0ff, 0x0000_0040),
            (0x0000_c0ff, 0x0000_c07f),
            (0, 0),
            (0x0000_c0ff, 0x0000_0040),
        ],
        // ARM64: BL, then ADRP forward, back, and to a target that the filter leaves.
        [
            (0xfc00_0000, 0x9400_0000),
            (0x9ff0_0000, 0x9000_0000),
            (0x9ff0_0000, 0x90f0_0000),
            (0x9ff0_0000, 0x9070_0000),
        ],
        // RISC-V: JAL, AUIPC with the instruction that takes its result, and the form that the filter gives such a pair.
        [
            (0x0000_0dff, 0x0000_00ef),
            (0x0000_0fff, 0x0000_0097),
            (0x000f_8003, 0x0000_8003),
            (0x0000_2fff, 0x0000_2117),
        ],
    ];
    let mut next = random();
    let mut code = Vec::new();
    for group in 0..320 {
        let filter = if group < 256 { group / 32 } else { group % 8 };
        for (mask, value) in WORDS[filter] {
            let word = (next() & !mask | value).to_le_bytes();
            code.extend(if filter == 0 {
                word.map(|byte| [0xe8, 0xe9, 0, 0xff, byte][usize::from(byte % 5)])
            } else {
                word
            });
        }
    }
    code
}

#[test]
fn each_filter_chain_reproduces_its_code_in_any_pieces() {
    let plain = code();
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, BlockChecks::AllowNone).one_stream();
    for stream in [FILTERS, FILTERS_START] {
        // An output of 64 bytes or more takes the conversion in place.
        for size in 1..=100 {
            for (source, destination) in [(size, plain.len()), (stream.len(), size), (size, size)] {
                decoder.reset();
                assert!(
                    embedded(&mut decoder, stream, source, destination).expect("filtered stream") == plain,
                    "pieces={source},{destination}"
                );
            }
        }
    }
}

#[test]
fn an_input_request_comes_after_each_byte_that_the_input_gives() {
    let mut buffer = [0; 4096];
    for stream in [FILTERS, FILTERS_START] {
        let [mut wide, mut narrow] = [(); 2].map(|()| Decoder::with_checks([0; 4096], LIMITS, BlockChecks::AllowNone));
        for (at, byte) in stream.chunks(1).enumerate() {
            let all = wide.decode(byte, &mut buffer, usize::MAX).expect("filtered stream");
            let (mut input, mut count) = (byte, 0);
            loop {
                let p = narrow
                    .decode(input, &mut buffer[..1], usize::MAX)
                    .expect("filtered stream");
                (input, count) = (&input[p.read..], count + p.written);
                if p.status != Status::Output {
                    break;
                }
            }
            assert_eq!(count, all.written, "input byte {at}");
        }
    }
}

#[test]
fn each_file_of_the_xz_utils_suite_decodes_as_in_liblzma_or_refuses() {
    /// Starts of file names, and the first eight bytes of the SHA-256 of the output of `xz -dc`, or the refusal. The
    /// first match counts.
    const FILES: [(&str, Result<u64, ErrorKind>); 18] = [
        ("good-0 good-1-empty good-1-lzma2-5", Ok(0xe3b0_c442_98fc_1c14)),
        (
            "good-1-block good-1-check good-2 good-known good-unknown",
            Ok(0x8e59_35e7_e133_68cd),
        ),
        ("good-1-3delta good-1-lzma2", Ok(0xa643_326f_cc13_46e9)),
        ("good-1-arm64", Ok(0x022b_faef_ea07_d164)),
        ("good-1-delta", Ok(0xecff_f4f7_718d_c4fc)),
        ("bad-0cat-alone bad-0catpad bad-0pad", Err(ErrorKind::TrailingData)),
        ("bad-0cat-header", Err(ErrorKind::Header)),
        ("bad-0-empty bad-unknown", Err(ErrorKind::Truncated)),
        ("bad-too", Err(ErrorKind::Data)),
        ("bad-1-powerpc unsupported-filter", Err(ErrorKind::Filter)),
        ("unsupported-check", Err(ErrorKind::UnsupportedCheck)),
        ("bad-1-block_header-4", Err(ErrorKind::InputLimit)),
        (
            "bad-1-block_header-5 bad-1-lzma2-9 bad-1-lzma2-10 bad-1-lzma2-11",
            Err(ErrorKind::BlockSize),
        ),
        (
            "bad-1-block_header-6 bad-0-index bad-0-nonempty bad-1-index bad-2-index bad-3-index",
            Err(ErrorKind::Index),
        ),
        (
            "bad-1-stream_flags-2 bad-0-header bad-1-block_header bad-1-vli bad-2-compressed unsupported-block",
            Err(ErrorKind::Header),
        ),
        ("bad-0-backward bad-0-footer bad-1-stream_flags", Err(ErrorKind::Footer)),
        ("bad-1-check", Err(ErrorKind::BlockCheck)),
        ("bad-1-lzma2", Err(ErrorKind::Data)),
    ];
    let decoder = || Decoder::with_checks(vec![0; 8 << 20], LIMITS, BlockChecks::AllowNone);
    let (mut xz, mut lzma) = (decoder(), decoder().lzma());
    for line in include_str!("data/xz-utils.sha256").lines() {
        let (_, path) = line.split_once("  ").expect("a checksum and a path");
        let stream = std::fs::read(format!("tests/data/{path}")).expect("run tests/data/fetch.sh");
        let name = path.trim_start_matches("fetched/xz-utils/");
        let (_, expected) = FILES
            .iter()
            .find(|(starts, _)| starts.split(' ').any(|start| name.starts_with(start)))
            .expect("each file has a result");
        let decoder = if name.ends_with(".lzma") { &mut lzma } else { &mut xz };
        for (source, destination) in [(1 << 20, 1 << 20), (61, 273), (1, 1)] {
            decoder.reset();
            let result = collect(decoder, &stream, source, destination)
                .map(|(bytes, _)| u64::from_be_bytes(*rscrypto::Sha256::digest(&bytes).first_chunk().unwrap()))
                .map_err(|error| {
                    if error.kind == ErrorKind::Filter {
                        assert_eq!((error.offset, error.written), (12, 0), "the block header of {name}");
                    }
                    error.kind
                });
            assert_eq!(result, *expected, "{name}");
        }
    }
}

#[test]
fn workspace_admission_reads_the_verified_first_header_before_allocation() {
    use rscodec::xz::dictionary_bytes;
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    for len in 0..24 {
        assert_eq!(dictionary_bytes(&CRC64[..len]), Ok(None));
    }
    assert_eq!(dictionary_bytes(&CRC64[..24]), Ok(Some(4096)));
    let mut header = CRC64[..24].to_vec();
    header[16] = 40;
    assert_eq!(dictionary_bytes(&header), Err(ErrorKind::Header));
    let crc = Crc32Ieee::checksum(&header[12..20]).to_le_bytes();
    header[20..].copy_from_slice(&crc);
    assert_eq!(dictionary_bytes(&header), Ok(Some(u32::MAX)));
    let refusal = Decoder::new([0; 4096], LIMITS)
        .decode(&header, &mut [], usize::MAX)
        .expect_err("window limit");
    assert_eq!(
        (refusal.kind, refusal.offset, refusal.written),
        (ErrorKind::Dictionary(1 << 20), 12, 0),
        "no block needs more than the output limit"
    );
}

#[test]
fn the_checked_profile_refuses_a_stream_without_a_block_check() {
    let stream = NONE;
    assert_eq!(rscodec::xz::dictionary_bytes(stream), Err(ErrorKind::UnsupportedCheck));
    let err = run(stream, 1, 17, 4096).expect_err("unchecked stream");
    assert_eq!((err.kind, err.offset, err.written), (ErrorKind::UnsupportedCheck, 0, 0));
}

#[test]
fn an_explicit_opt_in_admits_an_unchecked_archive_and_survives_reset() {
    let stream = NONE;
    let checks = BlockChecks::AllowNone;
    assert_eq!(checks.dictionary_bytes(&stream[..11]), Ok(None));
    assert_eq!(checks.dictionary_bytes(stream), Ok(Some(4096)));
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, checks).one_stream();
    for (input, output) in [(1, 1), (4096, 4096)] {
        assert_eq!(
            embedded(&mut decoder, stream, input, output).expect("unchecked stream"),
            body()
        );
        decoder.reset();
    }
}

#[test]
fn allowing_an_absent_check_still_verifies_present_checks_and_the_container() {
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    let checks = BlockChecks::AllowNone;
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, checks).one_stream();
    let stream = NONE;
    for (bytes, offset, expected) in [
        (stream, 8, ErrorKind::Header),
        (stream, stream.len() - 16, ErrorKind::Index),
        (stream, stream.len() - 1, ErrorKind::Footer),
        (CRC64, 516, ErrorKind::BlockCheck),
    ] {
        let mut damaged = bytes.to_vec();
        damaged[offset] ^= 1;
        assert_eq!(
            embedded(&mut decoder, &damaged, 31, 257)
                .expect_err("invalid stream")
                .kind,
            expected
        );
        decoder.reset();
    }
    let mut unknown = stream[..12].to_vec();
    unknown[7] = 2;
    let crc = Crc32Ieee::checksum(&unknown[6..8]).to_le_bytes();
    unknown[8..].copy_from_slice(&crc);
    assert_eq!(checks.dictionary_bytes(&unknown), Err(ErrorKind::UnsupportedCheck));
    let err = decoder
        .decode(&unknown, &mut [], usize::MAX)
        .expect_err("reserved check");
    assert_eq!(
        (err.kind, err.offset, err.read, err.written),
        (ErrorKind::UnsupportedCheck, 0, 12, 0)
    );
}

#[test]
fn an_empty_stream_finishes_without_a_dictionary_or_destination() {
    let stream = EMPTY;
    assert_eq!(rscodec::xz::dictionary_bytes(stream), Ok(Some(0)));
    let mut input = stream.to_vec();
    input.extend(b"next field");
    let mut decoder = Decoder::new(
        [],
        Limits {
            output_bytes: 0,
            ..LIMITS
        },
    )
    .one_stream();
    let progress = decoder
        .decode(&input, &mut [], usize::MAX)
        .expect("complete empty stream");
    assert_eq!(
        (progress.status, progress.read, progress.written),
        (Status::Done, stream.len(), 0)
    );
}

#[test]
fn a_file_gives_each_of_its_streams_and_admits_only_padding_of_whole_words() {
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, BlockChecks::AllowNone);
    for padding in 0..=9 {
        let mut file = Vec::new();
        for stream in [CRC32, EMPTY, SHA256, NONE, CRC64, EMPTY] {
            file.extend(stream);
            file.extend(vec![0; padding]);
        }
        // Without the later streams, the end of the input shows the padding.
        let single = [CRC32, &vec![0; padding]].concat();
        for (file, bodies) in [(file, 4), (single, 1)] {
            for (source, destination) in [(file.len(), 1 << 17), (1, 1), (4, 257), (19, 4096)] {
                decoder.reset();
                let result = collect(&mut decoder, &file, source, destination);
                if padding % 4 == 0 {
                    assert!(result.unwrap() == (body().repeat(bodies), file.len()));
                } else {
                    let error = result.map(drop).expect_err("incomplete padding");
                    assert_eq!(
                        (error.kind, error.offset),
                        (ErrorKind::TrailingData, CRC32.len() as u64)
                    );
                }
            }
        }
    }
}

#[test]
fn a_refusal_after_the_first_stream_names_the_offset_in_the_file() {
    let mut bad_footer = CRC64.to_vec();
    *bad_footer.last_mut().unwrap() ^= 1;
    let start = CRC32.len() + 4;
    for (second, kind, offset) in [
        (&b"not a stream"[..], ErrorKind::TrailingData, CRC32.len()),
        (&b"\xfd7zXZ\0 a bad flag"[..], ErrorKind::Header, start),
        (&bad_footer[..], ErrorKind::Footer, start + CRC64.len() - 12),
        (&CRC64[..CRC64.len() - 1], ErrorKind::Truncated, start + CRC64.len() - 1),
    ] {
        let file = [CRC32, &[0; 4], second].concat();
        for source in [file.len(), 1] {
            let error = collect(&mut Decoder::new([0; 4096], LIMITS), &file, source, 4096).expect_err("bad file");
            assert_eq!((error.kind, error.offset), (kind, offset as u64));
        }
    }
}

#[test]
fn the_limits_and_the_dictionary_hold_for_the_whole_file() {
    // The second stream declares a dictionary of 8 MiB, and no size.
    let file = [CRC64, include_bytes!("data/xz/resets.xz")].concat();
    let (first, second) = (body().len(), 112_882);
    let mut output = vec![0; first + second];
    let mut decode = |window: usize, input_bytes: usize, output_bytes: usize| {
        let limits = Limits {
            input_bytes: input_bytes as u64,
            output_bytes: output_bytes as u64,
        };
        Decoder::new(vec![0; window], limits)
            .decode(&file, &mut output, usize::MAX)
            .map(|progress| (progress.status, progress.written))
            .map_err(|error| (error.kind, error.read, error.written))
    };
    let (window, input, size) = (second, file.len(), first + second);
    assert_eq!(
        decode(window, input, size),
        Ok((Status::Done, size)),
        "a dictionary of the output that the limit leaves is enough"
    );
    assert_eq!(
        decode(window - 1, input, size),
        Err((ErrorKind::Dictionary(112_882), CRC64.len() + 24, first)),
        "a later block needs admission before its first byte"
    );
    assert_eq!(
        decode(window, CRC64.len(), size),
        Err((ErrorKind::InputLimit, CRC64.len(), first))
    );
    assert!(matches!(
        decode(window, input, size - 1),
        Err((ErrorKind::OutputLimit, ..))
    ));
}

#[test]
fn a_block_of_a_known_size_needs_no_larger_dictionary() {
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    // The first block declares its 4,096 bytes. Property 28 declares a dictionary of 64 MiB.
    let mut stream = CRC32.to_vec();
    stream[20] = 28;
    let sum = Crc32Ieee::checksum(&stream[12..24]).to_le_bytes();
    stream[24..28].copy_from_slice(&sum);
    assert_eq!(rscodec::xz::dictionary_bytes(&stream), Ok(Some(64 << 20)));
    assert_eq!(run(&stream, 17, 103, 4096).expect("a dictionary of the block"), body());
}

#[test]
fn a_larger_literal_context_in_the_same_block_needs_admission_before_its_first_byte() {
    let stream = include_bytes!("data/xz/literal-contexts.xz");
    let mut output = [0xdb; 512];
    let mut tables = [u16::MAX; 16 * LITERAL_CONTEXT_WORDS];
    let mut decoder = Decoder::with_workspace(
        [0; 4096],
        &mut tables[..8 * LITERAL_CONTEXT_WORDS],
        LIMITS,
        BlockChecks::Required,
    );
    let err = decoder
        .decode(stream, &mut output, usize::MAX)
        .expect_err("second chunk needs sixteen contexts");
    assert_eq!(
        (err.kind, err.offset, err.read, err.written),
        (ErrorKind::LiteralWorkspace { required_words: 12_288 }, 37, 43, 256)
    );
    assert_eq!(output[..256], [b'A'; 256]);
    assert_eq!(output[256..], [0xdb; 256]);

    let mut expected = vec![b'A'; 256];
    expected.extend((0..16u8).map(|i| i * 17).cycle().take(256));
    let mut decoder = Decoder::with_workspace([0; 4096], &mut tables, LIMITS, BlockChecks::Required).one_stream();
    assert_eq!(
        embedded(&mut decoder, stream, 1, 31).expect("sixteen borrowed contexts"),
        expected
    );
    assert_eq!(
        run(stream, stream.len(), 512, 4096).expect("default workspace"),
        expected
    );
}

#[test]
fn input_output_and_work_limits_are_terminal_and_distinct_from_truncation() {
    let mut output = [0; 73];
    let mut decoder = Decoder::new(
        [0; 4096],
        Limits {
            input_bytes: 127,
            ..LIMITS
        },
    );
    let error = decoder
        .decode(STORED, &mut output, usize::MAX)
        .expect_err("last footer byte exceeds limit");
    assert_eq!(
        (error.kind, error.read, error.written),
        (ErrorKind::InputLimit, 127, 73)
    );
    let mut decoder = Decoder::new(
        [0; 4096],
        Limits {
            output_bytes: 72,
            ..LIMITS
        },
    );
    let error = decoder
        .decode(STORED, &mut output, usize::MAX)
        .expect_err("chunk exceeds limit");
    assert_eq!((error.kind, error.written), (ErrorKind::OutputLimit, 0));
    let mut decoder = Decoder::new([0; 4096], LIMITS);
    assert_eq!(
        decoder.decode(STORED, &mut output, 11).expect_err("header work").kind,
        ErrorKind::Work
    );
    for len in 0..STORED.len() {
        decoder.reset();
        assert_eq!(
            decoder
                .decode(&STORED[..len], &mut output, usize::MAX)
                .expect("valid prefix")
                .status,
            Status::Input
        );
        let error = decoder.finish().expect_err("stream incomplete");
        assert_eq!((error.kind, error.offset), (ErrorKind::Truncated, len as u64));
    }
}

#[test]
fn valid_crcs_do_not_admit_an_index_or_footer_for_different_blocks() {
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    // XZ Utils places the index at 960 and the footer at 984. Swap the first two unpadded sizes.
    // Both sizes use two bytes. The block count, total sizes, and the recomputed index CRC still agree.
    let mut index = CRC32.to_vec();
    index.swap(962, 966);
    index.swap(963, 967);
    let sum = Crc32Ieee::checksum(&index[960..980]).to_le_bytes();
    index[980..984].copy_from_slice(&sum);
    assert_eq!(
        run(&index, 1, 71, 4096).expect_err("index records are ordered").kind,
        ErrorKind::Index
    );

    let mut footer = CRC32.to_vec();
    footer[988] = 4;
    let sum = Crc32Ieee::checksum(&footer[988..994]).to_le_bytes();
    footer[984..988].copy_from_slice(&sum);
    assert_eq!(
        run(&footer, 31, 273, 4096).expect_err("wrong backward size").kind,
        ErrorKind::Footer
    );
}

/// The words of a linear congruential generator.
fn random() -> impl FnMut() -> u32 {
    let mut state = 0x2545_f491_u32;
    move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state
    }
}

/// Words, then binary words, a long run, and a copy at more than 64 KiB: each kind of symbol and distance.
fn mixed() -> Vec<u8> {
    const WORDS: &str =
        "the probability of a literal range coder match distance window stream block check decoder and tree";
    let mut next = random();
    let words: Vec<&str> = WORDS.split(' ').collect();
    let mut plain = Vec::new();
    while plain.len() < 60_000 {
        let r = next();
        plain.extend_from_slice(words[usize::try_from(r >> 28).unwrap()].as_bytes());
        plain.push(if r & 15 == 0 { b'\n' } else { b' ' });
    }
    for i in 0..16_384u32 {
        plain.extend_from_slice(&(i ^ (next() >> 28)).to_le_bytes());
    }
    // A run of a byte that no fresh or reused window holds: copies at distance one repeat it.
    plain.extend([0xa5; 2000]);
    plain.extend_from_within(..40_000);
    plain
}

/// The mixed bytes as XZ streams, each with its name and the size of its ring. lzma-turbo encodes each property set
/// at preset 6.
#[cfg(not(target_family = "wasm"))]
fn mixed_streams(plain: &[u8]) -> Vec<(String, Vec<u8>, usize)> {
    let mut streams = Vec::new();
    for (lc, lp, pb) in [(3, 0, 2), (0, 0, 0), (4, 0, 4), (0, 4, 0), (1, 3, 1), (2, 2, 3)] {
        // A ring of 4 KiB wraps many times. A ring larger than the input holds the copy at more than 64 KiB.
        for window in [4096, 1 << 18] {
            let props = lzma_turbo::LzmaEncProps::xz_preset(6, false)
                .unwrap()
                .with_dict_size(window)
                .with_lclppb(lc, lp, pb);
            let stream = lzma_turbo::encode_xz(
                plain,
                &props,
                lzma_turbo::xz::CheckType::Crc64,
                lzma_turbo::BLOCK_SIZE_SOLID,
            )
            .unwrap();
            streams.push((
                format!("lc={lc} lp={lp} pb={pb}"),
                stream,
                usize::try_from(window).unwrap(),
            ));
        }
    }
    streams
}

/// WebAssembly has no encoder, and only the portable loop. It decodes the two stored streams that lzma-turbo wrote
/// for `lc=1 lp=3 pb=1`.
#[cfg(target_family = "wasm")]
fn mixed_streams(_: &[u8]) -> Vec<(String, Vec<u8>, usize)> {
    vec![
        (
            "stored lc=1 lp=3 pb=1".into(),
            include_bytes!("data/xz/mixed-4k.xz").to_vec(),
            4096,
        ),
        (
            "stored lc=1 lp=3 pb=1".into(),
            include_bytes!("data/xz/mixed-256k.xz").to_vec(),
            1 << 18,
        ),
    ]
}

#[test]
fn each_literal_property_and_ring_size_reproduces_an_independent_stream_in_any_pieces() {
    let plain = mixed();
    for (name, stream, window) in mixed_streams(&plain) {
        for (source, destination) in [(stream.len(), plain.len()), (1, 1), (21, 300), (4096, 4096)] {
            assert!(
                run(&stream, source, destination, window).unwrap() == plain,
                "{name} window={window} pieces={source},{destination}"
            );
        }
    }
}

/// The bytes as a `.lzma` file of lzma-turbo at preset 6, in each form that tells its end: the size, the size and an end
/// marker, and only the marker.
#[cfg(not(target_family = "wasm"))]
fn lzma_files(plain: &[u8], (lc, lp, pb): (u8, u8, u8)) -> [Vec<u8>; 3] {
    let encode = |marker| {
        let props = lzma_turbo::LzmaEncProps::xz_preset(6, false)
            .unwrap()
            .with_dict_size(1 << 16)
            .with_lclppb(lc, lp, pb)
            .with_end_mark(marker);
        lzma_turbo::encode_lzma_alone(plain, &props).unwrap()
    };
    let mut unsized_file = encode(true);
    unsized_file[5..13].fill(0xff);
    [encode(false), encode(true), unsized_file]
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_lzma_file_with_each_property_and_each_end_reproduces_its_input_in_any_pieces() {
    let plain = mixed();
    let mut literals = vec![0; LITERAL_CONTEXT_WORDS << 12];
    // XZ Utils reads a sum of `lc` and `lp` up to 4. The format goes to 12.
    for properties in [
        (0, 4, 0),
        (1, 0, 4),
        (2, 2, 3),
        (3, 0, 2),
        (4, 0, 1),
        (5, 0, 2),
        (6, 1, 0),
        (7, 3, 4),
        (8, 4, 2),
    ] {
        for (form, file) in lzma_files(&plain, properties).iter().enumerate() {
            let header = LzmaHeader::read(file.first_chunk().unwrap()).unwrap();
            let window = vec![0; header.dictionary_bytes as usize];
            let literals = &mut literals[..header.literal_words];
            let mut decoder = Decoder::with_workspace(window, literals, LIMITS, BlockChecks::Required).lzma();
            for (source, destination) in [(file.len() + 99, plain.len()), (1, 1), (21, 300), (4096, 4096)] {
                decoder.reset();
                assert!(
                    embedded(&mut decoder, file, source, destination).unwrap() == plain,
                    "{properties:?} form={form} pieces={source},{destination}"
                );
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn an_output_of_the_exact_size_is_enough_for_each_end_of_a_lzma_file() {
    let plain = &mixed()[..3000];
    for (form, file) in lzma_files(plain, (3, 0, 2)).iter().enumerate() {
        let mut decoder = Decoder::new(vec![0; 1 << 16], LIMITS).lzma();
        for split in 0..=file.len() {
            decoder.reset();
            let mut output = vec![0; plain.len()];
            let first = decoder.decode(&file[..split], &mut output, usize::MAX).unwrap();
            let expected = if split == file.len() {
                Status::Done
            } else {
                Status::Input
            };
            assert_eq!(
                (first.read, first.status),
                (split, expected),
                "form={form} split={split}"
            );
            let last = decoder
                .decode(&file[split..], &mut output[first.written..], usize::MAX)
                .unwrap();
            assert_eq!(
                (split + last.read, last.status),
                (file.len(), Status::Done),
                "form={form} split={split}"
            );
            assert!(output == plain, "form={form} split={split}");
            if split < file.len() {
                decoder.reset();
                decoder.decode(&file[..split], &mut output, usize::MAX).unwrap();
                let error = decoder.finish().expect_err("a file without its end");
                assert_eq!(
                    (error.kind, error.offset),
                    (ErrorKind::Truncated, split as u64),
                    "form={form}"
                );
            }
        }
    }
}

#[test]
fn a_lzma_header_gives_the_memory_and_a_limit_refuses_the_file_before_its_first_byte() {
    // `lc=3 lp=0 pb=2` with a dictionary of 8 MiB, and `lc=8 lp=4 pb=4` with one of a byte.
    let header = |property: u8, dictionary: u32, size: u64| {
        let mut bytes = [property; 13];
        bytes[1..5].copy_from_slice(&dictionary.to_le_bytes());
        bytes[5..].copy_from_slice(&size.to_le_bytes());
        bytes
    };
    let sized = header(0x5d, 8 << 20, 5000);
    let unsized_file = header(224, 1, u64::MAX);
    assert_eq!(
        LzmaHeader::read(&sized),
        Ok(LzmaHeader {
            dictionary_bytes: 5000,
            literal_words: 8 * LITERAL_CONTEXT_WORDS,
            output_bytes: Some(5000),
        })
    );
    assert_eq!(
        LzmaHeader::read(&unsized_file),
        Ok(LzmaHeader {
            dictionary_bytes: 4096,
            literal_words: 4096 * LITERAL_CONTEXT_WORDS,
            output_bytes: None,
        })
    );
    assert_eq!(LzmaHeader::read(&header(225, 1 << 16, 1)), Err(ErrorKind::Header));
    assert_eq!(LzmaHeader::read(CRC64.first_chunk().unwrap()), Err(ErrorKind::Header));

    let refusal = |file: &[u8], window: usize, output_bytes: u64, work: usize| {
        let limits = Limits { output_bytes, ..LIMITS };
        let mut decoder = Decoder::new(vec![0; window], limits).lzma();
        let error = decoder.decode(file, &mut [0; 64], work).expect_err("a limit");
        assert_eq!((error.offset, error.read, error.written), (0, 13, 0));
        error.kind
    };
    assert_eq!(refusal(&sized, 4999, 5000, usize::MAX), ErrorKind::Dictionary(5000));
    assert_eq!(refusal(&sized, 5000, 4999, usize::MAX), ErrorKind::OutputLimit);
    assert_eq!(refusal(&sized, 5000, 5000, 13), ErrorKind::Work);
    assert_eq!(
        refusal(&unsized_file, 4096, 5000, usize::MAX),
        ErrorKind::LiteralWorkspace {
            required_words: 4096 * LITERAL_CONTEXT_WORDS
        }
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_lzma_file_of_unknown_size_stops_at_the_output_and_the_work_limit() {
    let plain = &mixed()[..3000];
    let [_, _, file] = lzma_files(plain, (3, 0, 2));
    let decode = |output_bytes: u64, work: usize| {
        let limits = Limits { output_bytes, ..LIMITS };
        let mut output = [0; 4000];
        Decoder::new([0; 3000], limits)
            .lzma()
            .decode(&file, &mut output, work)
            .map(|progress| (progress.status, progress.written))
            .map_err(|error| (error.kind, error.written))
    };
    assert_eq!(decode(3000, usize::MAX), Ok((Status::Done, 3000)));
    assert_eq!(decode(2999, usize::MAX), Err((ErrorKind::OutputLimit, 2999)));
    // The least work that gives a byte: the header, the reset of the model, and the byte.
    let model = (1..20_000)
        .find(|&work| decode(3000, work) != Err((ErrorKind::Work, 0)))
        .unwrap();
    assert_eq!(decode(3000, model + 99), Err((ErrorKind::Work, 100)));
    assert_eq!(decode(3000, model + 2999), Ok((Status::Done, 3000)));
}
