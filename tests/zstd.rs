//! Archive frame admission, dictionary selection, and integrity checks against reference Zstandard streams.

#![cfg(feature = "zstd")]

use core::sync::atomic::{AtomicBool, Ordering};

use rscodec::stream::{Progress, Status};
use rscodec::zstd::{Check, Decoder, Dictionary, Error, ErrorKind, Frame, FrameHeader, Job, Limits, Sequence, Worker};

const LIMITS: Limits = Limits {
    window_bytes_max: 8 << 20,
    work_max: 4 << 20,
};
const RECORDS: &[u8] = include_bytes!("data/zstd/records.zst");
const TRAINED: &[u8] = include_bytes!("data/zstd/records.dict");
const WITH_ID: &[u8] = include_bytes!("data/zstd/trained.zst");
const NO_ID: &[u8] = include_bytes!("data/zstd/trained-no-id.zst");
const RAW: &[u8] = include_bytes!("data/zstd/raw.zst");

fn records(first: usize, count: usize) -> Vec<u8> {
    let mut bytes = String::new();
    use core::fmt::Write as _;
    for n in first..first + count {
        write!(
            bytes,
            "GET /objects/{}/chunk/{} HTTP/1.1\r\nContent-Type: application/octet-stream\r\nETag: \"part-{}\"\r\n\r\n",
            n % 19,
            n % 13,
            n % 7
        )
        .expect("write to string");
    }
    bytes.into_bytes()
}

#[test]
fn archive_frames_recover_reference_blocks_and_dictionary_matches() {
    let raw = records(90, 12);
    let mut decoder = Decoder::new();
    for (frame, dictionary, first, count) in [
        (RECORDS, Dictionary::None, 0, 2200),
        (WITH_ID, Dictionary::Formatted(TRAINED), 19, 6),
        (NO_ID, Dictionary::Formatted(TRAINED), 19, 6),
        (RAW, Dictionary::Raw(&raw), 95, 9),
    ] {
        let expected = records(first, count);
        let mut input = frame.to_vec();
        input.extend_from_slice(b"next entry");
        let mut output = vec![0xa5; expected.len() + 1];
        let h = FrameHeader::read(&input, LIMITS.window_bytes_max).expect("header");
        let mut literals = vec![0; h.literal_bytes_max()];
        let done = decoder
            .decode(&input, &mut output, &mut literals, dictionary, LIMITS)
            .expect("reference frame");
        assert_eq!(
            (done.read, done.written, done.status),
            (frame.len(), expected.len(), Status::Done)
        );
        assert_eq!(&output[..done.written], expected);
    }
}

#[test]
fn each_huffman_stream_ends_at_its_own_last_literal() {
    // Two one-bit codes give four streams of seven, seven, seven, and four literals.
    let frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x19, 0x85, 0, 0, 0x96, 1, 3, 0x80, 0x10, 1, 0, 1, 0, 1, 0, 0x96, 0xd3, 0xa4,
        0x19, 0,
    ];
    let expected = [
        0, 0, 1, 0, 1, 1, 0, 1, 0, 1, 0, 0, 1, 1, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1,
    ];
    let mut output = [0xa5; 25];
    let mut scratch = [0; 25];
    let mut decoder = Decoder::new();
    let done = decoder
        .decode(&frame, &mut output, &mut scratch, Dictionary::None, LIMITS)
        .expect("four literal streams");
    assert_eq!(
        (done.read, done.written, output),
        (frame.len(), expected.len(), expected)
    );
    for i in 20..24 {
        let mut short = frame;
        short[i] >>= 1;
        let error = decoder
            .decode(&short, &mut output, &mut scratch, Dictionary::None, LIMITS)
            .expect_err("missing literal bit");
        assert_eq!(error.kind, ErrorKind::Data);
    }
}

/// Four streams of 400 literals each run in the four-stream loops: one-bit codes take the one-symbol table, and
/// two-bit codes take the two-symbol table. A stream that lacks 32 bytes reads them below its start, in the stream or
/// the tree description before it. RFC 8878, section 4.2.2, requires each stream to end at its first bit.
/// libzstd 1.6.0 decodes each whole frame and refuses a short second, third, or fourth stream. It accepts a short
/// first stream.
#[test]
fn a_huffman_stream_shorter_than_its_literals_returns_an_error() {
    // The direct weights of two and of four symbols of weight one, and the bytes of 400 zero codes below an end mark.
    for (tree, bytes) in [(&[0x80, 0x10][..], 50), (&[0x82, 0x11, 0x10][..], 100)] {
        let frame = |short: Option<usize>| {
            let sizes: [usize; 4] = core::array::from_fn(|k| if short == Some(k) { bytes - 31 } else { bytes + 1 });
            let section = u32::try_from(tree.len() + 6 + sizes.iter().sum::<usize>()).expect("a small section");
            // A single segment of 1600 bytes, then one last compressed block: its literals and no sequence.
            let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x60, 0x40, 0x05];
            frame.extend_from_slice(&(1 | 2 << 1 | (4 + section + 1) << 3).to_le_bytes()[..3]);
            frame.extend_from_slice(&(2 | 2 << 2 | 1600 << 4 | section << 18).to_le_bytes());
            frame.extend_from_slice(tree);
            for size in &sizes[..3] {
                frame.extend_from_slice(&u16::try_from(*size).expect("a small stream").to_le_bytes());
            }
            for size in sizes {
                frame.extend(core::iter::repeat_n(0, size - 1));
                frame.push(1);
            }
            frame.push(0);
            frame
        };
        let mut output = [0xa5; 1600];
        let mut scratch = [0; 1600];
        let mut decoder = Decoder::new();
        let whole = frame(None);
        let done = decoder
            .decode(&whole, &mut output, &mut scratch, Dictionary::None, LIMITS)
            .expect("four whole streams");
        assert_eq!((done.read, done.written, output), (whole.len(), 1600, [0; 1600]));
        for k in 0..4 {
            let error = decoder
                .decode(&frame(Some(k)), &mut output, &mut scratch, Dictionary::None, LIMITS)
                .expect_err("a stream without its last 256 bits");
            // The block starts after the seven bytes of the frame header.
            assert_eq!((error.kind, error.offset), (ErrorKind::Data, 7));
        }
    }
}

/// One stream of 200 literals with one-bit codes runs in the one-stream loop. Its tree description has 32 bytes: the
/// direct weights of symbol 0 and of 60 symbols without a code. A stream that lacks 16 bytes reads them below its
/// start, in the tree description. RFC 8878, section 4.2.2, requires the stream to end at its first bit.
#[test]
fn a_single_huffman_stream_shorter_than_its_literals_returns_an_error() {
    let frame = |zeros: usize| {
        let section = u32::try_from(32 + zeros + 1).expect("a small section");
        // A single segment of 200 bytes, then one last compressed block: its literals and no sequence.
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 200];
        frame.extend_from_slice(&(1 | 2 << 1 | (3 + section + 1) << 3).to_le_bytes()[..3]);
        frame.extend_from_slice(&(2 | 200 << 4 | section << 14).to_le_bytes()[..3]);
        frame.extend_from_slice(&[0x80 + 60, 0x10]);
        frame.extend([0; 30]);
        // The zero codes below an end mark, then no sequence.
        frame.extend(core::iter::repeat_n(0, zeros));
        frame.extend([1, 0]);
        frame
    };
    let mut output = [0xa5; 200];
    let mut scratch = [0; 200];
    let mut decoder = Decoder::new();
    let whole = frame(25);
    let done = decoder
        .decode(&whole, &mut output, &mut scratch, Dictionary::None, LIMITS)
        .expect("one whole stream");
    assert_eq!((done.read, done.written, output), (whole.len(), 200, [0; 200]));
    let error = decoder
        .decode(&frame(9), &mut output, &mut scratch, Dictionary::None, LIMITS)
        .expect_err("a stream without its last 128 bits");
    // The block starts after the six bytes of the frame header.
    assert_eq!((error.kind, error.offset), (ErrorKind::Data, 6));
}

/// The exact path runs a sequence that ends 10 bytes before the end of a full literal buffer. The next sequence then
/// starts with fewer than 16 literal bytes of room, while the stream still holds more than 16 bytes.
/// libzstd 1.6.0 refuses the frame, because the three sequences leave stream bits unread.
#[test]
fn a_sequence_near_the_end_of_a_full_literal_buffer_returns_an_error() {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0, 0xe5, 1, 0];
    // Two one-bit codes, then one stream of 100 literals: 100 zero bits below its end mark.
    frame.extend([0x42, 0xc6, 0x03, 0x80, 0x10]);
    frame.extend([0; 12]);
    frame.push(0x10);
    // Three sequences with the default tables of RFC 8878, appendix A. A stream starts at its last byte: the end
    // mark, literal-length state 17 for lengths 64 to 127, offset state 0 and match-length state 0 for code 0, then
    // the 6 bits of length 90. The first sequence copies 90 literals and 3 bytes from distance 1.
    frame.extend([3, 0]);
    frame.extend([0; 37]);
    frame.extend([0x1a, 0x00, 0xa2]);
    let mut output = [0; 1024];
    let mut literals = [0; 100];
    let error = Decoder::new()
        .decode(&frame, &mut output, &mut literals, Dictionary::None, LIMITS)
        .expect_err("unread stream bits");
    assert_eq!((error.kind, error.offset), (ErrorKind::Data, 6));
}

/// A block of 32 bytes with no literals and five sequences, from the fuzz target `zstd_decode`. The sequences take
/// literals, and a sequence cannot take more literals than its block holds (RFC 8878, section 3.1.1.4). The bytes
/// after an empty section of raw literals are the sequences section, and a fixed-width copy can read them.
/// libzstd 1.6.0 refuses the frame.
#[test]
fn sequences_that_take_more_literals_than_the_block_holds_return_an_error() {
    let frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x24, 0x05, 0x01, 0x00, 0x00, 0x05, 0x28, 0xe1, 0xfb, 0x02, 0x00, 0x06, 0x00,
        0x00, 0x91, 0x00, 0x00, 0x00, 0x3b, 0x00, 0x00, 0x20, 0x05, 0x01, 0x00, 0x00, 0x05, 0x00, 0xfb, 0x02, 0x00,
        0x00, 0x00, 0x00, 0x28, 0xb5,
    ];
    let mut output = [0; 1024];
    let error = Decoder::new()
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect_err("literals past the section");
    assert_eq!((error.kind, error.offset), (ErrorKind::Data, 6));
}

/// A block of 1024 equal bytes, then 16 sequences without literals, with the default tables of RFC 8878. The first
/// has offset value 2, the third repeat offset, and each later one copies 3 bytes from distance 1.
/// Offset value 3 is the first repeat offset less one byte, which is zero at the start of a frame.
/// libzstd 1.6.0 decodes the first frame and refuses the second.
#[test]
fn a_repeat_offset_of_zero_returns_an_error() {
    let mut frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0, 0, 2, 0x20, 0, 0x7a, 0x35, 1, 0, 0, 0x10, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1,
        0x80, 3, 0, 7, 0, 0x0e, 0, 0x1c, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0, 0x0e, 0, 0xc0, 5, 2,
    ];
    let mut output = [0; 1072];
    let mut decoder = Decoder::new();
    let done = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect("third repeat offset");
    assert_eq!((done.read, done.written, output), (frame.len(), 1072, [b'z'; 1072]));
    frame[47] = 0x80;
    let error = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect_err("distance zero");
    assert_eq!((error.kind, error.offset), (ErrorKind::Data, 10));
}

/// Two blocks of 1024 equal bytes in a window of 1024 bytes, then 16 sequences without literals. The first match
/// starts 1024 bytes back, and each later one copies 3 bytes from distance 1.
/// RFC 8878, section 3.1.1.4, keeps each offset into decoded data inside the window: a first match from 1500 bytes
/// back fails, although the destination holds those bytes.
#[test]
fn a_match_beyond_the_window_returns_an_error() {
    let mut frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0, 0, 2, 0x20, 0, 0x7a, 2, 0x20, 0, 0x7a, 0x3d, 1, 0, 0, 0x10, 0, 0x38, 0, 0x70, 0,
        0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0, 0x0e, 0, 0x1c, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0,
        0x0e, 0x80, 1, 0x80, 0x0c, 4,
    ];
    let mut output = [0; 2096];
    let mut decoder = Decoder::new();
    let done = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect("match at the window");
    assert_eq!((done.read, done.written, output), (frame.len(), 2096, [b'z'; 2096]));
    frame[52] = 0xef;
    let error = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect_err("match beyond the window");
    assert_eq!((error.kind, error.offset), (ErrorKind::Data, 14));
}

#[test]
fn archive_refuses_the_wrong_dictionary_before_writing_output() {
    let mut decoder = Decoder::new();
    let mut output = [0xa5; 548];
    let mut wrong = TRAINED.to_vec();
    wrong[4] ^= 1;
    for dictionary in [
        Dictionary::None,
        Dictionary::Raw(b"abcdefgh"),
        Dictionary::Formatted(&wrong),
    ] {
        let err = decoder
            .decode(WITH_ID, &mut output, &mut [], dictionary, LIMITS)
            .expect_err("dictionary ID");
        assert_eq!(err.kind, ErrorKind::Dictionary { expected: 42073 });
        assert_eq!(output, [0xa5; 548]);
    }
    let err = decoder
        .decode(
            WITH_ID,
            &mut output,
            &mut [],
            Dictionary::Formatted(&TRAINED[..9]),
            LIMITS,
        )
        .expect_err("dictionary tables");
    assert_eq!(err.kind, ErrorKind::DictionaryFormat);
    assert_eq!(output, [0xa5; 548]);
}

#[test]
fn archive_checks_the_low_xxh64_word_and_leaves_the_next_frame_unread() {
    // XXH64("abc", 0) = 44bc2cf5ad770999.
    let mut frame = *b"\x28\xb5\x2f\xfd\x24\x03\x19\0\0abc\x99\x09\x77\xad!";
    let mut output = [0; 3];
    let mut decoder = Decoder::new();
    let done = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect("known checksum");
    assert_eq!(output, *b"abc");
    assert_eq!((done.read, done.written), (16, 3));
    frame[12..16].reverse();
    let err = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect_err("reversed check");
    assert_eq!((err.kind, err.offset), (ErrorKind::Checksum, 12));
    for len in [0, 4, 8, 11, 15] {
        let err = decoder
            .decode(&frame[..len], &mut output, &mut [], Dictionary::None, LIMITS)
            .expect_err("short frame");
        assert_eq!((err.kind, err.offset), (ErrorKind::Truncated, len as u64));
    }
    let skip = b"\x5f\x2a\x4d\x18\x02\0\0\0ok!";
    let done = decoder
        .decode(skip, &mut [], &mut [], Dictionary::None, LIMITS)
        .expect("metadata");
    assert_eq!((done.read, done.written), (10, 0));
}

#[test]
fn archive_checks_the_window_output_and_work_before_using_them() {
    let mut frame = *b"\x28\xb5\x2f\xfd\0\x68\x1b\0\0x";
    let mut decoder = Decoder::new();
    let mut output = [0xa5; 3];
    let done = decoder
        .decode(&frame, &mut output, &mut [], Dictionary::None, LIMITS)
        .expect("8 MiB window");
    assert_eq!((done.written, output), (3, [b'x'; 3]));
    let compressed_run = b"\x28\xb5\x2f\xfd\x20\x14\x1d\0\0\xa1x\0";
    let mut run = [0; 20];
    decoder
        .decode(compressed_run, &mut run, &mut [], Dictionary::None, LIMITS)
        .expect("run-length literals need no scratch");
    assert_eq!(run, [b'x'; 20]);
    frame[5] += 1;
    let err = decoder
        .decode(&frame[..6], &mut [], &mut [], Dictionary::None, LIMITS)
        .expect_err("larger window");
    assert_eq!((err.kind, err.offset), (ErrorKind::Window, 5));
    frame[5] -= 1;
    output.fill(0xa5);
    let err = decoder
        .decode(&frame, &mut output[..2], &mut [], Dictionary::None, LIMITS)
        .expect_err("output limit");
    assert_eq!(err.kind, ErrorKind::Output);
    let err = decoder
        .decode(
            &frame,
            &mut output,
            &mut [],
            Dictionary::None,
            Limits { work_max: 12, ..LIMITS },
        )
        .expect_err("output work limit");
    assert_eq!(err.kind, ErrorKind::Work);
    assert_eq!(output, [0xa5; 3]);
}

#[test]
fn archive_sessions_preserve_dictionary_history_and_wraps_on_short_buffers() {
    let raw = records(90, 12);
    let mut decoder = Decoder::new();
    for (frame, dictionary, expected) in [
        (
            &include_bytes!("data/zstd/window.zst")[..],
            Dictionary::None,
            records(0, 200),
        ),
        (WITH_ID, Dictionary::Formatted(TRAINED), records(19, 6)),
        (RAW, Dictionary::Raw(&raw), records(95, 9)),
        (RECORDS, Dictionary::None, records(0, 2200)),
    ] {
        let header = FrameHeader::read(frame, LIMITS.window_bytes_max).expect("header");
        let limit = expected.len() as u64;
        let mut workspace = vec![0xa5; header.session_bytes(limit).expect("workspace")];
        let mut enclosing = frame.to_vec();
        enclosing.extend_from_slice(b"next member");
        for piece in [1, 73, frame.len() + 5] {
            let mut session = decoder.session(&mut workspace, dictionary, limit, LIMITS);
            let mut output = Vec::new();
            let mut at = 0;
            let mut calls = 0;
            loop {
                let end = (at + piece).min(enclosing.len());
                let mut buf = [0xa5; 63];
                let room = if calls % 5 == 0 { 0 } else { piece.min(buf.len()) };
                let p = session
                    .decode(&enclosing[at..end], &mut buf[..room], LIMITS.work_max)
                    .expect("reference session");
                assert!(p.read <= end - at && p.written <= room);
                assert!(buf[p.written..].iter().all(|&b| b == 0xa5));
                at += p.read;
                output.extend_from_slice(&buf[..p.written]);
                calls += 1;
                match p.status {
                    Status::Done => break,
                    Status::Input => assert_eq!(at, end),
                    Status::Output => assert_eq!(p.written, room),
                }
                assert!(calls <= 2 * (frame.len() + expected.len()));
            }
            session.finish().expect("verified frame");
            assert_eq!(at, frame.len());
            assert_eq!(output, expected);
        }
    }
}

#[test]
fn a_session_reserves_only_the_output_that_can_cross_its_window() {
    // A 1 KiB window and two RLE blocks. The first block produces 1,000 bytes.
    for (last, declared) in [(8_u16, true), (32, false)] {
        let size = 1000 + usize::from(last);
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, if declared { 0x80 } else { 0 }, 0];
        if declared {
            frame.extend_from_slice(&u32::try_from(size).expect("short frame").to_le_bytes());
        }
        frame.extend_from_slice(&[0x42, 0x1f, 0, b'a']);
        frame.extend_from_slice(&((last << 3) | 3).to_le_bytes());
        frame.extend_from_slice(&[0, b'b']);

        let limit = if declared { u64::MAX } else { size as u64 };
        let header = FrameHeader::read(&frame, 1024).expect("1 KiB window");
        // Two 1 KiB block buffers and space for exactly the admitted output.
        let mut workspace = vec![0xa5; 2048 + size];
        assert!(header.session_bytes(limit).expect("bounded workspace") <= workspace.len());
        let mut output = vec![0xa5; size];
        let mut decoder = Decoder::new();
        let mut session = decoder.session(&mut workspace, Dictionary::None, limit, LIMITS);
        let p = session
            .decode(&frame, &mut output, LIMITS.work_max)
            .expect("both blocks");
        assert_eq!((p.status, p.read, p.written), (Status::Done, frame.len(), size));
        assert!(output[..1000].iter().all(|&b| b == b'a'));
        assert!(output[1000..].iter().all(|&b| b == b'b'));
    }
}

#[test]
fn stored_frame_charges_the_checksum_and_each_delivered_byte() {
    // 16 input bytes, 3 decoded bytes and 3 bytes to hash. A session also delivers 3 bytes.
    let frame = b"\x28\xb5\x2f\xfd\x24\x03\x19\0\0abc\x99\x09\x77\xad!";
    let mut decoder = Decoder::new();
    let mut output = [0xa5; 4];
    let mut workspace = [0; 9];
    let err = decoder
        .decode(
            frame,
            &mut output,
            &mut [],
            Dictionary::None,
            Limits { work_max: 21, ..LIMITS },
        )
        .expect_err("last checksum byte exceeds the frame budget");
    assert_eq!((err.kind, err.offset), (ErrorKind::Work, 12));

    for budget in [20, 24] {
        output.fill(0xa5);
        let mut session = decoder.session(&mut workspace, Dictionary::None, 3, LIMITS);
        let err = session
            .decode(frame, &mut output, budget)
            .expect_err("short call budget");
        assert_eq!((err.kind, err.offset), (ErrorKind::Work, 12));
        assert_eq!(session.finish(), Err(err));
    }

    for (room, status) in [(1, Status::Output), (3, Status::Input)] {
        output.fill(0xa5);
        let mut session = decoder.session(&mut workspace, Dictionary::None, 3, Limits { work_max: 25, ..LIMITS });
        let first = session
            .decode(&frame[..12], &mut output[..room], 15 + 2 * room as u64)
            .expect("exact delivery budget");
        assert_eq!((first.status, first.read, first.written), (status, 12, room));
        let last = session
            .decode(&frame[12..], &mut output[room..], 4 + 2 * (3 - room) as u64)
            .expect("exact remaining budget");
        assert_eq!((last.status, last.read, last.written), (Status::Done, 4, 3 - room));
        assert_eq!(output, [b'a', b'b', b'c', 0xa5]);
    }
}

/// A session gives the same bytes, the same error, and the same charge of work for each split of a frame. A call that
/// gets all of the content and room for it decodes in its output. Each other call keeps its history in the workspace.
#[test]
fn a_session_gives_the_same_result_for_each_split_of_a_frame() {
    // A window of 1 KiB. After the runs, the history of a session starts over. The first match of the last block is a
    // window back, in the first run, and each later match copies that byte. libzstd 1.6.0 decodes the frame.
    let blocks =
        b"\x28\xb5\x2f\xfd\x44\0\x7c\x03\x42\x1f\0y\x22\x03\0z\x3d\x01\0\0\x10\0\x38\0\x70\0\xe0\0\xc0\x01\x80\
        \x03\0\x07\0\x0e\0\x1c\0\x38\0\x70\0\xe0\0\xc0\x01\x80\x03\0\x07\0\x0e\x80\x01\x80\x0c\x04\x11\xa9\xd9\x6f";
    let stored = b"\x28\xb5\x2f\xfd\x24\x03\x19\0\0abc\x99\x09\x77\xad";
    let raw = records(90, 12);
    for (frame, dictionary, expected) in [
        (&stored[..], Dictionary::None, b"abc".to_vec()),
        (
            blocks,
            Dictionary::None,
            [&[b'y'; 1000][..], &[b'z'; 100], &[b'y'; 48]].concat(),
        ),
        (WITH_ID, Dictionary::Formatted(TRAINED), records(19, 6)),
        (RAW, Dictionary::Raw(&raw), records(95, 9)),
    ] {
        let limit = expected.len() as u64;
        let header = FrameHeader::read(frame, LIMITS.window_bytes_max).expect("header");
        let bytes = header.session_bytes(limit).expect("workspace");
        // The bytes read and the output, or the error.
        let decode = |frame: &[u8], work_max, piece: usize, room: usize| {
            let (mut decoder, mut workspace) = (Decoder::new(), vec![0xa5; bytes]);
            let mut session = decoder.session(&mut workspace, dictionary, limit, Limits { work_max, ..LIMITS });
            let (mut at, mut output) = (0, Vec::new());
            loop {
                let mut slice = vec![0xa5; room];
                let p = session.decode(&frame[at..frame.len().min(at + piece)], &mut slice, u64::MAX)?;
                at += p.read;
                assert!(
                    slice[p.written..].iter().all(|&b| b == 0xa5),
                    "only the reported bytes change"
                );
                output.extend_from_slice(&slice[..p.written]);
                if p.status == Status::Done || (p.status == Status::Input && at == frame.len()) {
                    return session.finish().map(|()| (at, output));
                }
            }
        };
        let compare = |frame: &[u8], work_max| {
            // A copy of a fixed width can pass the end of the content, into the room after it.
            let room = expected.len() + 32;
            let whole = decode(frame, work_max, frame.len(), room);
            for (piece, room) in [(frame.len(), 13), (1, room), (7, 13)] {
                let split = decode(frame, work_max, piece, room);
                assert_eq!(
                    split, whole,
                    "pieces of {piece} and {room} bytes, and a work limit of {work_max}"
                );
            }
            whole
        };
        assert_eq!(compare(frame, u64::MAX), Ok((frame.len(), expected.clone())));
        // Each work limit up to the least one that decodes the frame.
        assert!((0..1 << 14).any(|work_max| compare(frame, work_max).is_ok()));
        for len in 1..frame.len() {
            compare(&frame[..len], u64::MAX).unwrap_err();
        }
        for bit in 0..8 * frame.len() {
            let mut damaged = frame.to_vec();
            damaged[bit / 8] ^= 1 << (bit % 8);
            drop(compare(&damaged, 1 << 14));
        }
    }
}

/// The time of a session follows the length of the frame. A session that searches the last block of the frame again at
/// each empty block does not end within the time limit of a test.
#[test]
fn a_session_decodes_many_empty_blocks_in_linear_time() {
    let mut frame = b"\x28\xb5\x2f\xfd\x20\0".to_vec();
    frame.extend_from_slice(&[0; 3 << 20]);
    frame.extend_from_slice(&[1, 0, 0]);
    let (mut decoder, mut workspace) = (Decoder::new(), [0; 1]);
    let mut session = decoder.session(&mut workspace, Dictionary::None, 0, LIMITS);
    let p = session.decode(&frame, &mut [], u64::MAX).expect("empty blocks");
    assert_eq!((p.status, p.read, p.written), (Status::Done, frame.len(), 0));
}

#[test]
fn a_refused_or_truncated_archive_session_cannot_publish_success() {
    let mut decoder = Decoder::new();
    let mut frame = *b"\x28\xb5\x2f\xfd\x24\x03\x19\0\0abc\x99\x09\x77\xad";
    let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("header");
    let bytes = header.session_bytes(3).expect("workspace");
    let mut workspace = vec![0; bytes];
    let mut output = [0xa5; 3];
    let mut short = decoder.session(&mut workspace[..bytes - 1], Dictionary::None, 3, LIMITS);
    let error = short
        .decode(&frame, &mut output, LIMITS.work_max)
        .expect_err("short workspace");
    assert_eq!(error.kind, ErrorKind::Workspace { required: bytes });
    assert_eq!(error, short.finish().expect_err("terminal workspace refusal"));
    assert_eq!(output, [0xa5; 3]);

    let mut partial = decoder.session(&mut workspace, Dictionary::None, 3, LIMITS);
    let p = partial
        .decode(&frame[..15], &mut output, LIMITS.work_max)
        .expect("one checksum byte missing");
    assert_eq!((p.status, output), (Status::Input, *b"abc"));
    let error = partial.finish().expect_err("truncated checksum");
    assert_eq!((error.kind, error.offset), (ErrorKind::Truncated, 15));
    assert_eq!(partial.decode(&frame[15..], &mut [], LIMITS.work_max), Err(error));

    let mut limited = decoder.session(&mut workspace, Dictionary::None, 3, LIMITS);
    let error = limited.decode(&frame, &mut output, 2).expect_err("turn budget");
    assert_eq!(error.kind, ErrorKind::Work);
    assert_eq!(limited.decode(&frame, &mut output, LIMITS.work_max), Err(error));

    frame[12] ^= 1;
    let mut corrupt = decoder.session(&mut workspace, Dictionary::None, 3, LIMITS);
    let error = corrupt
        .decode(&frame, &mut output, LIMITS.work_max)
        .expect_err("checksum");
    assert_eq!((error.kind, error.offset), (ErrorKind::Checksum, 12));
    assert_eq!(corrupt.finish(), Err(error));
}

/// One block whose first sequence has 39 extra bits: 16 for 65,700 literals, 15 for a match of 33,000 bytes, and 8
/// for its distance of 300. A reader of 64 bits must load again between those fields and the three next states.
/// Short matches follow, so the sequence stream is long.
#[cfg(not(target_family = "wasm"))]
#[test]
fn a_sequence_with_more_than_31_extra_bits_reloads_between_its_fields() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()[0]
    };
    let mut input: Vec<u8> = (0..65_700).map(|_| random()).collect();
    for _ in 0..33_000 {
        input.push(input[input.len() - 300]);
    }
    // Words from a small set give many short matches.
    while input.len() < 128 << 10 {
        let word = usize::from(random() % 61);
        input.extend_from_slice(&RECORDS[word * 7..word * 7 + 3 + word % 5]);
    }
    let frame = zstd::bulk::compress(&input, 3).expect("reference frame");
    let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("header");
    let mut output = vec![0; input.len()];
    let mut literals = vec![0; header.literal_bytes_max()];
    let done = Decoder::new()
        .decode(&frame, &mut output, &mut literals, Dictionary::None, LIMITS)
        .expect("one call");
    assert_eq!((done.read, done.written), (frame.len(), input.len()));
    assert!(output == input);
}

/// A session keeps a window that is smaller than its output in a ring. Each period of the body has a match six
/// bytes back, whose fixed-width copy can change the 32 bytes after it, and then a match 1,016 bytes back in a
/// window of 1,024 bytes: its source is the oldest bytes of the ring, in those 32 bytes.
#[cfg(not(target_family = "wasm"))]
#[test]
fn a_session_decodes_a_match_near_the_window_distance_after_a_short_match() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()[0]
    };
    let mut body: Vec<u8> = (0..1024).map(|_| random()).collect();
    while body.len() < 16 << 10 {
        let fresh: [u8; 6] = core::array::from_fn(|_| random());
        body.extend_from_slice(&[fresh, fresh, fresh].concat());
        for _ in 0..16 {
            body.push(body[body.len() - 1016]);
        }
    }
    let mut compressor = zstd::bulk::Compressor::new(9).expect("level");
    compressor
        .set_parameter(zstd::zstd_safe::CParameter::WindowLog(10))
        .expect("window");
    let frame = compressor.compress(&body).expect("reference frame");
    let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("header");
    assert!(matches!(header, FrameHeader::Data { window_bytes: 1024, .. }));

    let limit = body.len() as u64;
    let mut workspace = vec![0; header.session_bytes(limit).expect("workspace")];
    let mut decoder = Decoder::new();
    let mut session = decoder.session(&mut workspace, Dictionary::None, limit, LIMITS);
    let mut output = vec![0; body.len()];
    let (mut at, mut written) = (0, 0);
    loop {
        let end = (written + 89).min(output.len());
        let p = session
            .decode(
                &frame[at..(at + 73).min(frame.len())],
                &mut output[written..end],
                u64::MAX,
            )
            .expect("session");
        at += p.read;
        written += p.written;
        if p.status == Status::Done {
            break;
        }
    }
    session.finish().expect("complete frame");
    assert_eq!((at, written), (frame.len(), body.len()));
    assert!(output == body);
}

/// A frame of byte runs has one code in each sequence table, and a frame of short records selects the standard
/// tables. One decoder decodes them in turn, so the standard tables follow the one-code tables.
#[cfg(not(target_family = "wasm"))]
#[test]
fn the_standard_sequence_tables_decode_after_one_code_tables() {
    let runs: Vec<u8> = (1..=40).flat_map(|byte| [byte; 12]).collect();
    let text = records(0, 4);
    let mut decoder = Decoder::new();
    for input in [&text, &runs, &text] {
        let frame = zstd::bulk::compress(input, 3).expect("reference frame");
        let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("header");
        let mut output = vec![0; input.len()];
        let mut literals = vec![0; header.literal_bytes_max()];
        let done = decoder
            .decode(&frame, &mut output, &mut literals, Dictionary::None, LIMITS)
            .expect("one call");
        assert_eq!((done.read, done.written), (frame.len(), input.len()));
        assert!(output == **input);
    }
}

/// libzstd writes each Brotli test file, and all of them as one multi-block input, at each level.
/// One call into an exact destination, a session of short pieces, and a session of one piece recover each input.
#[cfg(not(target_family = "wasm"))]
#[test]
fn reference_encoder_frames_decode_at_each_level_in_one_call_and_in_sessions() {
    let data = std::path::Path::new("tests/data/fetched/brotli");
    let read = |name: &str| std::fs::read(data.join(name)).expect("fetch the Brotli vectors of tests/data/README.md");
    let mut inputs: Vec<Vec<u8>> = [
        "alice29.txt",
        "compressed_repeated",
        "mapsdatazrh",
        "monkey",
        "random_org_10k.bin",
        "zeros",
    ]
    .into_iter()
    .map(read)
    .collect();
    inputs.push(inputs.concat());
    let mut decoder = Decoder::new();
    for input in &inputs {
        for level in [-5, 1, 3, 9, 19] {
            let mut compressor = zstd::bulk::Compressor::new(level).expect("level");
            compressor
                .set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))
                .expect("checksum");
            let frame = compressor.compress(input).expect("reference frame");
            let header = FrameHeader::read(&frame, LIMITS.window_bytes_max).expect("header");
            let limits = Limits {
                work_max: u64::MAX,
                ..LIMITS
            };
            let mut output = vec![0; input.len()];
            let mut literals = vec![0; header.literal_bytes_max()];
            let done = decoder
                .decode(&frame, &mut output, &mut literals, Dictionary::None, limits)
                .expect("one call");
            assert_eq!((done.read, done.written), (frame.len(), input.len()));
            assert!(output == *input, "one call at level {level}");

            let limit = input.len() as u64;
            let mut workspace = vec![0; header.session_bytes(limit).expect("workspace")];
            for (piece, room) in [(73, 89), (frame.len(), input.len())] {
                output.fill(0);
                let mut session = decoder.session(&mut workspace, Dictionary::None, limit, limits);
                let (mut at, mut written) = (0, 0);
                loop {
                    let end = (written + room).min(output.len());
                    let p = session
                        .decode(
                            &frame[at..(at + piece).min(frame.len())],
                            &mut output[written..end],
                            u64::MAX,
                        )
                        .expect("session");
                    at += p.read;
                    written += p.written;
                    if p.status == Status::Done {
                        break;
                    }
                }
                session.finish().expect("verified frame");
                assert_eq!((at, written), (frame.len(), input.len()));
                assert!(output == *input, "session at level {level} in pieces of {piece} bytes");
            }
        }
    }
}

/// The workspace of the jobs of one staged decode, and the workers of its stage 2.
struct Stages {
    literal_bytes: usize,
    sequences: usize,
    jobs: usize,
    workers: Vec<Worker>,
    /// A second thread computes the checksum of the frame.
    checked: bool,
    /// The blocks that stage 3 ran in the last decode.
    executed: usize,
}

impl Stages {
    /// The workspace that holds each block of `frame`, for `jobs` jobs in flight and `workers` workers in turn.
    fn of(frame: &[u8], jobs: usize, workers: usize) -> Self {
        let header = FrameHeader::read(frame, u64::MAX);
        Self {
            literal_bytes: header.map_or(1 << 17, FrameHeader::literal_bytes_max),
            sequences: header.map_or((1 << 17) / 3, FrameHeader::sequences_max),
            jobs,
            workers: (0..workers).map(|_| Worker::new()).collect(),
            checked: false,
            executed: 0,
        }
    }

    /// Runs the three stages of one frame on this thread. Each planned block takes the next worker, so a block
    /// that repeats a table of an earlier block finds another table in its worker.
    fn decode(
        &mut self,
        frame: &[u8],
        output: &mut [u8],
        dictionary: Dictionary<'_>,
        limits: Limits,
    ) -> Result<Progress, Error> {
        let mut literals = vec![vec![0; self.literal_bytes]; self.jobs];
        let mut sequences = vec![vec![Sequence::default(); self.sequences]; self.jobs];
        let mut jobs: Vec<Job<'_>> = literals
            .iter_mut()
            .zip(&mut sequences)
            .map(|(literals, sequences)| Job::new(literals, sequences))
            .collect();
        let workers = &mut self.workers;
        let (executed, result) = if self.checked {
            // The second thread hashes while the frame has output for it.
            let (check, ended) = (Check::new(), AtomicBool::new(false));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !ended.load(Ordering::Relaxed) {
                        check.hash(0);
                    }
                });
                let run = check.frame(frame, output, dictionary, limits, |stages| {
                    drive(stages, &mut jobs, workers)
                });
                ended.store(true, Ordering::Relaxed);
                run
            })
        } else {
            drive(Frame::new(frame, output, dictionary, limits), &mut jobs, workers)
        };
        self.executed = executed;
        result
    }
}

/// The three stages of one frame on this thread, and the blocks that stage 3 ran.
fn drive<'a>(
    mut stages: Frame<'a, '_>,
    jobs: &mut [Job<'a>],
    workers: &mut [Worker],
) -> (usize, Result<Progress, Error>) {
    let (mut planned, mut executed) = (0, 0);
    loop {
        while planned - executed < jobs.len() && stages.plan(&mut jobs[planned % jobs.len()]) {
            jobs[planned % jobs.len()].decode(&mut workers[planned % workers.len()]);
            planned += 1;
        }
        if executed == planned || !stages.execute(&mut jobs[executed % jobs.len()]) {
            break;
        }
        executed += 1;
    }
    (executed, stages.finish(&mut workers[0], &mut jobs[0]))
}

/// The frames of the staged tests: each Brotli test file and all of them as one input of several blocks, at
/// each level, with a checksum.
#[cfg(not(target_family = "wasm"))]
fn reference_frames() -> Vec<(Vec<u8>, Vec<u8>)> {
    let data = std::path::Path::new("tests/data/fetched/brotli");
    let read = |name: &str| std::fs::read(data.join(name)).expect("fetch the Brotli vectors of tests/data/README.md");
    let mut inputs: Vec<Vec<u8>> = [
        "alice29.txt",
        "compressed_repeated",
        "mapsdatazrh",
        "random_org_10k.bin",
        "zeros",
    ]
    .into_iter()
    .map(read)
    .collect();
    inputs.push(inputs.concat());
    let mut frames = Vec::new();
    for input in inputs {
        for level in [-5, 1, 3, 9, 19] {
            let mut compressor = zstd::bulk::Compressor::new(level).expect("level");
            compressor
                .set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))
                .expect("checksum");
            frames.push((compressor.compress(&input).expect("reference frame"), input.clone()));
        }
    }
    frames
}

#[cfg(not(target_family = "wasm"))]
const UNBOUNDED: Limits = Limits {
    work_max: u64::MAX,
    ..LIMITS
};

/// The result of the one-thread decoder and its output up to the written count.
fn one_call(
    frame: &[u8],
    capacity: usize,
    dictionary: Dictionary<'_>,
    limits: Limits,
) -> (Result<Progress, Error>, Vec<u8>) {
    let mut output = vec![0; capacity];
    let mut literals = vec![0; 1 << 17];
    let result = Decoder::new().decode(frame, &mut output, &mut literals, dictionary, limits);
    output.truncate(result.map_or(0, |progress| progress.written));
    (result, output)
}

/// The result of the stages and their output up to the written count.
fn staged(
    stages: &mut Stages,
    frame: &[u8],
    capacity: usize,
    dictionary: Dictionary<'_>,
    limits: Limits,
) -> (Result<Progress, Error>, Vec<u8>) {
    let mut output = vec![0; capacity];
    let result = stages.decode(frame, &mut output, dictionary, limits);
    output.truncate(result.map_or(0, |progress| progress.written));
    (result, output)
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_stages_give_the_bytes_of_the_reference_input_with_each_count_of_jobs_and_workers() {
    for (frame, input) in reference_frames() {
        for (jobs, workers) in [(1, 1), (2, 3), (5, 2)] {
            let mut stages = Stages::of(&frame, jobs, workers);
            let (result, output) = staged(&mut stages, &frame, input.len(), Dictionary::None, UNBOUNDED);
            let done = result.expect("the stages decode a reference frame");
            assert_eq!(
                (done.read, done.written, done.status),
                (frame.len(), input.len(), Status::Done)
            );
            assert!(output == input, "{jobs} jobs and {workers} workers");
            // Stage 3 ran each block: libzstd writes blocks of at most 128 KiB.
            assert!(stages.executed >= input.len().div_ceil(128 << 10).max(1));
        }
    }
}

#[cfg(not(target_family = "wasm"))]
/// The compressed block of `a_repeat_offset_of_zero_returns_an_error` without the 1024 bytes before it: its first
/// match takes a repeat offset of the frame start, which reaches before the output. Stage 3 resolves that offset.
#[test]
fn the_stages_refuse_a_repeat_offset_before_the_output_as_one_call_does() {
    let frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0, 0, 0x35, 1, 0, 0, 0x10, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0,
        0x0e, 0, 0x1c, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0, 0x0e, 0, 0xc0, 5, 2,
    ];
    let expected = one_call(&frame, 1072, Dictionary::None, LIMITS);
    assert_eq!(expected.0.map_err(|error| error.kind), Err(ErrorKind::Data));
    let actual = staged(&mut Stages::of(&frame, 2, 1), &frame, 1072, Dictionary::None, LIMITS);
    assert!(actual == expected, "the stages and one call differ");
}

/// Three empty raw blocks, then a compressed block with no sequence and 9 bytes after its count: the `zstd_decode`
/// fuzz target found it. Then the frame of `a_repeat_offset_of_zero_returns_an_error` with a reserved bit of the
/// modes. One call refuses each header, and so must the stages.
#[test]
fn the_stages_refuse_a_sequence_header_that_one_call_refuses() {
    let trailing = [
        0x28, 0xb5, 0x2f, 0xfd, 0, 0x62, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x5d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0x1d, 0xdf, 0x8f,
    ];
    let mut reserved = vec![
        0x28, 0xb5, 0x2f, 0xfd, 0, 0, 2, 0x20, 0, 0x7a, 0x35, 1, 0, 0, 0x10, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1,
        0x80, 3, 0, 7, 0, 0x0e, 0, 0x1c, 0, 0x38, 0, 0x70, 0, 0xe0, 0, 0xc0, 1, 0x80, 3, 0, 7, 0, 0x0e, 0, 0xc0, 5, 2,
    ];
    reserved[15] = 1;
    for frame in [&trailing[..], &reserved] {
        let expected = one_call(frame, 1072, Dictionary::None, LIMITS);
        assert_eq!(expected.0.map_err(|error| error.kind), Err(ErrorKind::Data));
        let actual = staged(&mut Stages::of(frame, 2, 1), frame, 1072, Dictionary::None, LIMITS);
        assert!(actual == expected, "the stages and one call differ");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_stages_give_the_refusal_of_one_call_for_each_damaged_frame() {
    let frames = reference_frames();
    // The input of several blocks at level 3, and the text at level 19, whose blocks repeat tables.
    for (frame, input) in [&frames[27], &frames[4]] {
        let mut stages = Stages::of(frame, 3, 2);
        let mut compare = |damaged: &[u8], capacity: usize| {
            let expected = one_call(damaged, capacity, Dictionary::None, UNBOUNDED);
            let actual = staged(&mut stages, damaged, capacity, Dictionary::None, UNBOUNDED);
            assert!(actual == expected, "the stages and one call differ");
        };
        // Each short prefix, and each longer prefix in steps.
        for len in (0..64).chain((64..frame.len()).step_by(977)) {
            compare(&frame[..len], input.len());
        }
        // One changed byte at each early position, and at later positions in steps.
        for at in (0..96).chain((96..frame.len()).step_by(211)) {
            let mut damaged = frame.clone();
            damaged[at] ^= 0x41;
            compare(&damaged, input.len());
        }
        // An output one byte short, and an output with room to spare.
        compare(frame, input.len() - 1);
        compare(frame, input.len() + 4096);
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_stages_stop_at_the_work_limit_of_one_call() {
    let frames = reference_frames();
    let (frame, input) = &frames[27];
    let limits = |work_max| Limits { work_max, ..LIMITS };
    // The least work that one call decodes the frame with.
    let (mut refused, mut enough) = (0u64, 64 << 20);
    while enough - refused > 1 {
        let middle = refused + (enough - refused) / 2;
        if one_call(frame, input.len(), Dictionary::None, limits(middle)).0.is_ok() {
            enough = middle;
        } else {
            refused = middle;
        }
    }
    let mut stages = Stages::of(frame, 3, 2);
    for work in [
        0,
        1,
        17,
        enough / 3,
        enough / 2,
        enough - 4097,
        refused,
        enough,
        enough + 1,
    ] {
        let expected = one_call(frame, input.len(), Dictionary::None, limits(work));
        let actual = staged(&mut stages, frame, input.len(), Dictionary::None, limits(work));
        assert!(
            actual == expected,
            "the stages and one call differ at a work limit of {work}"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_workspace_too_small_for_a_block_gives_the_result_of_one_call() {
    let frames = reference_frames();
    let (frame, input) = &frames[27];
    let expected = one_call(frame, input.len(), Dictionary::None, UNBOUNDED);
    // One sequence of room: each block with more sequences sends the frame to the one-thread decoder.
    let mut stages = Stages {
        sequences: 1,
        ..Stages::of(frame, 2, 1)
    };
    assert!(staged(&mut stages, frame, input.len(), Dictionary::None, UNBOUNDED) == expected);
    // No room for the literals: the one-thread decoder names the bytes that the section needs.
    let mut stages = Stages {
        literal_bytes: 16,
        ..Stages::of(frame, 2, 1)
    };
    let (result, _) = staged(&mut stages, frame, input.len(), Dictionary::None, UNBOUNDED);
    let mut output = vec![0; input.len()];
    let refusal = Decoder::new().decode(frame, &mut output, &mut [0; 16], Dictionary::None, UNBOUNDED);
    assert!(matches!(
        refusal,
        Err(Error {
            kind: ErrorKind::Workspace { .. },
            ..
        })
    ));
    assert_eq!(result, refusal);
}

#[test]
fn the_stages_give_the_result_of_one_call_for_each_kind_of_dictionary() {
    let raw = records(90, 12);
    for (frame, dictionary) in [
        (WITH_ID, Dictionary::Formatted(TRAINED)),
        (NO_ID, Dictionary::Formatted(TRAINED)),
        (WITH_ID, Dictionary::None),
        // The header names no dictionary, and the first block repeats tables that only the dictionary gives.
        (NO_ID, Dictionary::None),
        (RAW, Dictionary::Raw(&raw)),
        (RAW, Dictionary::Raw(&raw[..7])),
        (RAW, Dictionary::None),
        (RECORDS, Dictionary::None),
    ] {
        let mut stages = Stages::of(frame, 2, 2);
        let actual = staged(&mut stages, frame, 1 << 18, dictionary, LIMITS);
        assert!(actual == one_call(frame, 1 << 18, dictionary, LIMITS));
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_frame_with_its_checksum_on_a_second_thread_gives_the_result_of_one_call() {
    let frames = reference_frames();
    for (frame, input) in &frames {
        let mut stages = Stages {
            checked: true,
            ..Stages::of(frame, 3, 2)
        };
        let mut compare = |frame: &[u8], limits: Limits| {
            let expected = one_call(frame, input.len(), Dictionary::None, limits);
            let actual = staged(&mut stages, frame, input.len(), Dictionary::None, limits);
            assert!(actual == expected, "the stages and one call differ");
        };
        compare(frame, UNBOUNDED);
        // A wrong checksum, a frame that ends in its last block, and a work limit that stops the frame.
        let mut damaged = frame.clone();
        *damaged.last_mut().expect("a frame has bytes") ^= 1;
        compare(&damaged, UNBOUNDED);
        compare(&frame[..frame.len() - 5], UNBOUNDED);
        compare(
            frame,
            Limits {
                work_max: input.len() as u64 / 2,
                ..LIMITS
            },
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_frame_that_gets_the_job_of_another_frame_gives_the_result_of_one_call() {
    // Two frames of one size, each one block with no checksum. The first block of each has the same position.
    let text = std::fs::read("tests/data/fetched/brotli/alice29.txt").expect("fetch the Brotli vectors");
    let inputs = [&text[..100_000], &text[50_000..150_000]];
    let frames = inputs.map(|input| zstd::bulk::compress(input, 3).expect("reference frame"));
    let mut workspaces = [(); 2].map(|()| (vec![0; 1 << 17], vec![Sequence::default(); (1 << 17) / 3]));
    let [first, second] = &mut workspaces;
    let mut jobs = [
        Job::new(&mut first.0, &mut first.1),
        Job::new(&mut second.0, &mut second.1),
    ];
    let mut outputs = [vec![0; 100_000], vec![0; 100_000]];
    let [output, other_output] = &mut outputs;
    let mut worker = Worker::new();
    let mut other = Frame::new(&frames[0], other_output, Dictionary::None, UNBOUNDED);
    let mut stages = Frame::new(&frames[1], output, Dictionary::None, UNBOUNDED);
    assert!(other.plan(&mut jobs[0]) && stages.plan(&mut jobs[1]));
    jobs[0].decode(&mut worker);
    jobs[1].decode(&mut worker);
    stages.execute(&mut jobs[0]);
    let progress = stages
        .finish(&mut worker, &mut jobs[1])
        .expect("one call decodes the frame");
    assert!(progress.written == 100_000 && outputs[0] == inputs[1]);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_worker_decodes_frames_in_turn_without_a_table_of_the_frame_before() {
    let frames = reference_frames();
    // One worker and one job serve each frame in turn, also after a refusal sent a frame to one call.
    let mut stages = Stages::of(&frames[27].0, 1, 1);
    for (frame, input) in frames.iter().chain(&frames[..4]) {
        let (result, output) = staged(&mut stages, frame, input.len(), Dictionary::None, UNBOUNDED);
        assert!(result.is_ok() && output == *input);
        let damaged = &frame[..frame.len() - 5];
        staged(&mut stages, damaged, input.len(), Dictionary::None, UNBOUNDED)
            .0
            .unwrap_err();
    }
}
