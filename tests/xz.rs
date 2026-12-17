//! Contracts of the restricted XZ decoder. XZ Utils encoded the fixtures independently.

use rscodec::{
    stream::Status,
    xz::{BlockChecks, Decoder, Error, ErrorKind, LITERAL_CONTEXT_WORDS, Limits},
};

const CRC32: &[u8] = include_bytes!("data/xz/crc32.xz");
const CRC64: &[u8] = include_bytes!("data/xz/crc64.xz");
const SHA256: &[u8] = include_bytes!("data/xz/sha256.xz");
const STORED: &[u8] = include_bytes!("data/xz/stored.xz");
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
    collect(&mut Decoder::new(vec![0; window], LIMITS), stream, source, destination)
}

fn collect<W: AsMut<[u8]>, L: AsMut<[u16]>>(
    decoder: &mut Decoder<W, L>,
    stream: &[u8],
    source: usize,
    destination: usize,
) -> Result<Vec<u8>, Error> {
    let mut input = stream.to_vec();
    input.extend(b"next field");
    let mut buffer = vec![0; destination];
    let mut output = Vec::new();
    let mut at = 0;
    loop {
        let end = (at + source).min(input.len());
        let p = decoder.decode(&input[at..end], &mut buffer, usize::MAX)?;
        at += p.read;
        output.extend_from_slice(&buffer[..p.written]);
        match p.status {
            Status::Input => {
                assert_eq!(at, end, "an input request consumes the offered piece");
                if at == input.len() {
                    decoder.finish()?;
                }
            }
            Status::Output => assert_eq!(p.written, destination, "an output request fills the destination"),
            Status::Done => {
                assert_eq!(at, stream.len(), "the enclosing field stays unread");
                decoder.finish()?;
                return Ok(output);
            }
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
        collect(
            &mut Decoder::with_workspace([0; 4096], &mut [], LIMITS, BlockChecks::Required),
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

#[test]
fn the_decoder_refuses_a_filter_or_dictionary_before_expansion() {
    assert_eq!(
        run(include_bytes!("data/xz/filters.xz"), 3, 1, 4096)
            .expect_err("two filters")
            .kind,
        ErrorKind::Filter
    );
    let error = run(CRC64, 3, 1, 4095).expect_err("dictionary too large");
    assert_eq!(
        (error.kind, error.offset, error.written),
        (ErrorKind::Dictionary(4096), 12, 0)
    );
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
    assert_eq!((refusal.kind, refusal.written), (ErrorKind::Dictionary(u32::MAX), 0));
}

#[test]
fn the_checked_profile_refuses_a_stream_without_a_block_check() {
    let stream = include_bytes!("data/xz/none.xz");
    assert_eq!(rscodec::xz::dictionary_bytes(stream), Err(ErrorKind::UnsupportedCheck));
    let err = run(stream, 1, 17, 4096).expect_err("unchecked stream");
    assert_eq!((err.kind, err.offset, err.written), (ErrorKind::UnsupportedCheck, 0, 0));
}

#[test]
fn an_explicit_opt_in_admits_an_unchecked_archive_and_survives_reset() {
    let stream = include_bytes!("data/xz/none.xz");
    let checks = BlockChecks::AllowNone;
    assert_eq!(checks.dictionary_bytes(&stream[..11]), Ok(None));
    assert_eq!(checks.dictionary_bytes(stream), Ok(Some(4096)));
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, checks);
    for (input, output) in [(1, 1), (4096, 4096)] {
        assert_eq!(
            collect(&mut decoder, stream, input, output).expect("unchecked stream"),
            body()
        );
        decoder.reset();
    }
}

#[test]
fn allowing_an_absent_check_still_verifies_present_checks_and_the_container() {
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    let checks = BlockChecks::AllowNone;
    let mut decoder = Decoder::with_checks([0; 4096], LIMITS, checks);
    let stream = include_bytes!("data/xz/none.xz");
    for (bytes, offset, expected) in [
        (stream.as_slice(), 8, ErrorKind::Header),
        (stream.as_slice(), stream.len() - 16, ErrorKind::Index),
        (stream.as_slice(), stream.len() - 1, ErrorKind::Footer),
        (CRC64, 516, ErrorKind::BlockCheck),
    ] {
        let mut damaged = bytes.to_vec();
        damaged[offset] ^= 1;
        assert_eq!(
            collect(&mut decoder, &damaged, 31, 257)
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
    let stream = include_bytes!("data/xz/empty.xz");
    assert_eq!(rscodec::xz::dictionary_bytes(stream), Ok(Some(0)));
    let mut input = stream.to_vec();
    input.extend(b"next field");
    let mut decoder = Decoder::new(
        [],
        Limits {
            output_bytes: 0,
            ..LIMITS
        },
    );
    let progress = decoder
        .decode(&input, &mut [], usize::MAX)
        .expect("complete empty stream");
    assert_eq!(
        (progress.status, progress.read, progress.written),
        (Status::Done, stream.len(), 0)
    );
}

#[test]
fn a_larger_dictionary_in_a_later_block_needs_admission_before_its_first_byte() {
    use rscrypto::checksum::{Checksum, Crc32Ieee};

    // XZ Utils places block two at 296. Property one declares a 6 KiB dictionary.
    let mut stream = CRC32.to_vec();
    stream[304] = 1;
    let sum = Crc32Ieee::checksum(&stream[296..308]).to_le_bytes();
    stream[308..312].copy_from_slice(&sum);
    assert_eq!(rscodec::xz::dictionary_bytes(&stream), Ok(Some(4096)));
    let mut output = vec![0; body().len()];
    let err = Decoder::new([0; 4096], LIMITS)
        .decode(&stream, &mut output, usize::MAX)
        .expect_err("second dictionary");
    assert_eq!(
        (err.kind, err.offset, err.read, err.written),
        (ErrorKind::Dictionary(6144), 296, 312, 4096)
    );
    assert_eq!(&output[..err.written], &body()[..4096]);
    assert_eq!(run(&stream, 17, 103, 6144).expect("larger dictionary"), body());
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
    let mut decoder = Decoder::with_workspace([0; 4096], &mut tables, LIMITS, BlockChecks::Required);
    assert_eq!(
        collect(&mut decoder, stream, 1, 31).expect("sixteen borrowed contexts"),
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

/// Words, then binary words, a long run, and a copy at more than 64 KiB: each kind of symbol and distance.
fn mixed() -> Vec<u8> {
    const WORDS: &str =
        "the probability of a literal range coder match distance window stream block check decoder and tree";
    let mut state = 0x2545_f491_u32;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state
    };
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
