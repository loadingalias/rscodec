//! Contracts of the Zstandard encoder. Each frame must decode to its input with libzstd and with the decoder of this
//! crate. A session must give the bytes of one call.

#![cfg(feature = "zstd")]

#[cfg(not(target_family = "wasm"))]
#[path = "../examples/zstd_parts/pool.rs"]
mod pool;

use core::ops::Deref;

use rscodec::{
    stream::{Progress, Status},
    zstd::{
        Decoder, Dictionary, EncodeError, Encoder, EncoderDictionary, Flush, FrameHeader, Level, Limits, Settings,
        train,
    },
};

/// A level of each search, and the bits of its largest window.
const LEVELS: [(i32, u32); 14] = [
    (-5, 19),
    (1, 19),
    (2, 20),
    (3, 21),
    (4, 21),
    (5, 21),
    (6, 21),
    (7, 21),
    (9, 22),
    (10, 22),
    (11, 22),
    (12, 22),
    (13, 22),
    (16, 22),
];

/// The most calls of one session. An encoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 22;

fn settings(level: i32, window_bits: u32, checksum: bool) -> Settings {
    let mut settings = Settings::new(Level::new(level).expect("a level of this version"));
    settings.window_bits = window_bits;
    settings.checksum = checksum;
    settings
}

/// `settings` with long-distance matching.
fn long(settings: Settings) -> Settings {
    let mut settings = settings;
    settings.long_distance = true;
    settings
}

/// The settings of each level with a frame check and three windows: the smallest, one below a block, and the largest.
/// Levels 13 and 16 are slow, so they have two: the smallest, and the first whose trees are larger than the caches.
/// Then a level of each search with long-distance matching, and the lowest level.
fn each() -> impl Iterator<Item = Settings> {
    let far = [1, 7, 13]
        .into_iter()
        .flat_map(|level| [10, 20].map(|bits| long(settings(level, bits, true))));
    let near = LEVELS.into_iter().flat_map(|(level, largest)| {
        let windows = if level < 13 {
            vec![10, 16, largest]
        } else {
            vec![10, 20]
        };
        windows.into_iter().map(move |bits| settings(level, bits, true))
    });
    near.chain(far).chain([settings(-131_072, 19, true)])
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

/// One part of the frame of `input`, in an output of the bound.
fn part(encoder: &mut Encoder<Vec<u32>>, settings: Settings, input: &[u8], index: usize) -> Vec<u8> {
    let mut out = vec![0; settings.part_bound(input.len())];
    let len = encoder.part(input, index, &mut out);
    out.truncate(len.expect("the bound holds each part"));
    out
}

/// The parts of the frame of `input`, each from an encoder of its own.
fn parts(settings: Settings, input: &[u8]) -> Vec<Vec<u8>> {
    let indexes = 0..settings.parts(input.len());
    indexes
        .map(|index| part(&mut encoder(settings), settings, input, index))
        .collect()
}

/// The frame of a session that gives the input in pieces of `piece` bytes and has outputs of `output` bytes.
/// Each piece ends with `flush`. Each call after a full output gives the unread input again.
fn session<W: AsMut<[u32]>, D: Deref<Target = EncoderDictionary<B>>, B: AsRef<[u32]>>(
    encoder: &mut Encoder<W, D>,
    input: &[u8],
    piece: usize,
    output: usize,
    flush: Flush,
) -> Vec<u8> {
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
                        decode(&frame, 22, at).0 == input[..at],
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
    decode_after(Dictionary::None, frame, window_bits, len)
}

/// The same with a dictionary.
fn decode_after(dictionary: Dictionary<'_>, frame: &[u8], window_bits: u32, len: usize) -> (Vec<u8>, Status) {
    let limits = Limits {
        window_bytes_max: 1 << window_bits,
        work_max: u64::MAX,
    };
    let header = FrameHeader::read(frame, limits.window_bytes_max).expect("a window inside the settings");
    let mut workspace = vec![0; header.session_bytes(len as u64).expect("a standard frame")];
    let mut decoder = Decoder::new();
    let mut session = decoder.session(&mut workspace, dictionary, len as u64, limits);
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

/// Copies of five bytes, so a block of 128 KiB needs more sequences than the workspace holds. Of each three, two follow
/// a new byte and have the last distance. The third follows no literal, and has the distance before it. So a full block
/// leaves the two distances in the other order. The first copies are long, so the search finds the distances.
fn dense(len: usize) -> Vec<u8> {
    let (mut out, mut new) = (random(30_000, 7), random(len, 9).into_iter());
    let (mut last, mut before) = (30_000, 32_002);
    while out.len() < len {
        let copy = if out.len() == 30_000 { 1000 } else { 5 };
        for literals in [1, 1, 0] {
            if literals == 0 {
                (last, before) = (before, last);
            }
            out.extend(new.by_ref().take(literals));
            let from = out.len() - last;
            out.extend_from_within(from..from + copy);
        }
    }
    out.truncate(len);
    out
}

/// Data of each kind of block: compressed, raw, and of one repeated byte, with each kind of entropy table.
fn mixed() -> Vec<u8> {
    let text = text();
    // Positions near each other, and far from each other, that start with the same four bytes.
    let runs = random(10_000, 5)
        .into_iter()
        .flat_map(|byte| vec![byte % 3; 1 + usize::from(byte >> 5)]);
    [
        &text[..],
        &random(200_000, 3),
        &[0; 300_000],
        &text,
        &dense(300_000),
        b"ab".repeat(70_000).as_slice(),
        &far(200_000, 65_000),
        &random(90_000, 5).iter().map(|byte| byte & 3).collect::<Vec<_>>(),
        &runs.collect::<Vec<_>>(),
    ]
    .concat()
}

#[test]
fn a_level_a_window_or_a_workspace_that_the_encoder_does_not_take_is_refused() {
    for level in [i32::MIN, -131_073, 0, 23, i32::MAX] {
        assert_eq!(Level::new(level), None, "level {level}");
    }
    for (level, largest) in LEVELS.into_iter().chain([(17, 23), (20, 25), (21, 26), (22, 27)]) {
        for window_bits in [0, 9, largest + 1, 64, u32::MAX] {
            // The caller asks for the sizes before the encoder sees the window.
            let settings = settings(level, window_bits, false);
            let words = vec![0; settings.session_words().max(settings.bound(1))];
            let refusal = Encoder::new(settings, words).map(drop);
            assert_eq!(refusal, Err(EncodeError::Window), "{settings:?}");
        }
        for window_bits in [9, 28] {
            let settings = long(settings(level, window_bits, false));
            let refusal = Encoder::new(settings, vec![0; settings.session_words()]).map(drop);
            assert_eq!(refusal, Err(EncodeError::Window), "{settings:?}");
        }
    }
    let settings = settings(3, 17, false);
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
    for settings in each() {
        for len in [0, 1, 255, 256, 512, 513, 1025, (1 << 17) + 1, (1 << 20) + 1] {
            let input = random(len, 11);
            let frame = once(settings, &input);
            assert!(
                decode(&frame, settings.window_bits, len) == (input, Status::Done),
                "{len} bytes with {settings:?}"
            );
        }
    }
    // The last position has the largest number that an entry of levels 4 to 12 can hold.
    let input = random((1 << 24) - 1, 11);
    let frame = once(settings(4, 21, true), &input);
    assert!(decode(&frame, 21, input.len()) == (input, Status::Done));
}

#[test]
fn the_history_keeps_its_matches_while_the_window_moves() {
    // The bytes without a dictionary, and after one with no match, which leaves the window in the frame.
    let lens = |settings: Settings, input: &[u8]| {
        let ready = ready(settings, Dictionary::Raw(&random(5000, 9)));
        let after = encoder_after(&ready).frame(input, &mut vec![0; settings.bound(input.len())]);
        [once(settings, input).len(), after.expect("the bound holds the frame")]
    };
    for (level, _) in LEVELS {
        let mut chunks = random(4096, 7);
        if level >= 3 {
            // With four symbols, each short key occurs again and again. Only a long key finds the chunk.
            chunks.iter_mut().for_each(|byte| *byte &= 3);
        }
        // Each round has the 32 chunks in another order, so only the slots give the distance of a chunk. Half of the
        // chunks come from an earlier block.
        let order = (0..512).map(|i| i * (2 * (i / 32) + 1) % 32 * 128);
        let input: Vec<u8> = order.flat_map(|at| &chunks[at..at + 128]).copied().collect();
        let lens = lens(settings(level, 14, true), &input);
        assert!(
            lens.iter().all(|&len| len < input.len() / 7),
            "{lens:?} bytes at level {level}"
        );
    }
    // Above 16 MiB, the tables of levels 4 to 12 reach only a part of the window. Between two blocks with the same
    // chunks, both starts move. The chunks are too short for a long-distance search. Their marks are matches, so the
    // search enters each position.
    let mut chunks = random(1 << 17, 7);
    chunks
        .as_chunks_mut::<24>()
        .0
        .iter_mut()
        .for_each(|chunk| chunk[18..].copy_from_slice(b"a mark"));
    let again: Vec<u8> = (0..5461)
        .flat_map(|i| &chunks[i * 5 % 5461 * 24..][..24])
        .copied()
        .collect();
    let input = [&vec![0; (32 << 20) - (1 << 17)], &chunks[..], &again].concat();
    for level in [4, 7, 12] {
        let lens = lens(long(settings(level, 25, true)), &input);
        assert!(lens.iter().all(|&len| len < 140_000), "{lens:?} bytes at level {level}");
    }
}

#[test]
fn a_long_distance_search_finds_each_repeat_that_the_tables_of_the_level_lost() {
    // Each round has the 56 chunks in another order, so only the table gives the distance of a chunk: at most 3.5 MiB.
    // The five rounds take more than two windows.
    let chunks = random(56 << 15, 7);
    let order = [1, 3, 5, 9, 11]
        .into_iter()
        .flat_map(|step| (0..56).map(move |i| (i * step % 56) << 15));
    let input: Vec<u8> = order.flat_map(|at| &chunks[at..at + (1 << 15)]).copied().collect();
    let check = |frame: &[u8], level| {
        let len = frame.len();
        assert!(100 * len < 101 * chunks.len(), "{len} bytes at level {level}");
        let decoded = decode(frame, 22, input.len());
        assert!(decoded == (input.clone(), Status::Done), "level {level}");
    };
    for (level, _) in LEVELS {
        check(&once(long(settings(level, 22, true)), &input), level);
    }
    // A dictionary with no match leaves the window in the third round.
    let settings = long(settings(1, 22, true));
    let ready = ready(settings, Dictionary::Raw(&random(5000, 9)));
    let mut out = vec![0; settings.bound(input.len())];
    let len = encoder_after(&ready).frame(&input, &mut out);
    check(&out[..len.expect("the bound holds the frame")], 1);
}

#[test]
fn a_long_distance_search_cuts_no_longer_match_of_the_level() {
    // Each record repeats a whole earlier one. All of them have the same middle, so its last copies are in other records.
    let (middle, ends) = (random(400, 7), random(16 * 120, 9));
    let records: Vec<_> = ends
        .chunks(120)
        .map(|ends| [&ends[..8], &middle, &ends[8..]].concat())
        .collect();
    let input: Vec<u8> = random(4000, 5)
        .iter()
        .flat_map(|&byte| &records[usize::from(byte % 16)])
        .copied()
        .collect();
    for (level, _) in LEVELS {
        let near = settings(level, 19, false);
        let [near, far] = [near, long(near)].map(|settings| once(settings, &input).len());
        assert!(
            20 * far <= 21 * near,
            "level {level}: {far} bytes, and {near} without the search"
        );
    }
}

#[test]
fn a_later_start_of_the_same_data_changes_no_byte_of_its_blocks() {
    let text = text();
    for level in [13, 16] {
        // After eight windows, the trees count their positions from the start again: in the text of the second frame.
        let [early, late] = [2, 7].map(|windows| {
            let input = [&vec![0; windows << 12], &text[..4 << 12]].concat();
            once(settings(level, 12, false), &input)
        });
        // The late frame only has more blocks of one repeated byte, of four bytes each.
        assert!(late.ends_with(&early[24..]), "level {level}");
    }
}

#[test]
fn a_match_reaches_the_far_half_of_the_window_past_blocks_of_one_byte() {
    // The trees of level 20 hold the last 16 MiB of its window of 32 MiB.
    let chunk = random(100_000, 7);
    let input = [&chunk[..], &vec![0; 17 << 20], &chunk].concat();
    let settings = settings(20, 25, true);
    let frame = once(settings, &input);
    assert!(frame.len() < 102_000, "{} bytes", frame.len());
    assert!(decode(&frame, 25, input.len()) == (input, Status::Done));
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_high_level_writes_at_most_one_percent_more_than_libzstd() {
    let text = text();
    for level in 13..=22 {
        let ours = once(settings(level, 17, false), &text).len();
        let theirs = zstd::bulk::compress(&text, level).expect("libzstd encodes").len();
        assert!(
            100 * ours <= 101 * theirs,
            "level {level}: {ours} bytes, and {theirs} of libzstd"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_negative_level_gives_a_code_to_text_and_to_numbers() {
    // Coordinates as a writer of JSON gives them.
    let coordinate = |&bytes: &[u8; 4]| format!("{:.15},", f64::from(u32::from_le_bytes(bytes) >> 4) / 1e6);
    let numbers: String = random(256, 3).as_chunks().0.iter().map(coordinate).collect();
    for (name, input) in [("text", &text()[..4096]), ("numbers", &numbers.as_bytes()[..1024])] {
        for level in [-1, -4, -10] {
            let ours = once(settings(level, 19, false), input).len();
            // libzstd gives no code to literals at these levels.
            let theirs = zstd::bulk::compress(input, level).expect("libzstd encodes").len();
            assert!(
                5 * ours <= 4 * theirs,
                "{name} at level {level}: {ours} bytes, and {theirs} of libzstd"
            );
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_long_match_at_a_later_position_replaces_a_short_one() {
    // The marks are matches, so the search enters each position.
    let mut source = random(200 * 64, 7);
    source
        .chunks_mut(64)
        .for_each(|chunk| chunk[56..].copy_from_slice(b"the mark"));
    for (level, _) in LEVELS.into_iter().filter(|(level, _)| *level >= 4) {
        // Levels 4 and 5 look one position ahead, and the others two.
        let ahead = if level < 6 { 1 } else { 2 };
        // Each record has a match of `ahead + 4` bytes in the baits, and at the next positions one of 40 in the source.
        let first = random(200 * ahead, 9);
        let records = first.chunks(ahead).zip(source.chunks(64));
        let baits = records
            .clone()
            .flat_map(|(first, chunk)| [first, &chunk[8..12], b"the mark"].concat());
        let start: Vec<u8> = source.iter().copied().chain(baits).collect();
        let records = records.flat_map(|(first, chunk)| [first, &chunk[8..48]].concat());
        let whole: Vec<u8> = start.iter().copied().chain(records).collect();
        let ours = |input: &[u8]| once(settings(level, 17, false), input).len();
        let theirs = |input: &[u8]| zstd::bulk::compress(input, 8).expect("libzstd encodes").len();
        let (ours, theirs) = (ours(&whole) - ours(&start), theirs(&whole) - theirs(&start));
        // A parse that takes the first match, or that looks one position less ahead, is over the limit.
        assert!(
            25 * ours <= 26 * theirs,
            "level {level}: {ours} bytes, and {theirs} of libzstd"
        );
    }
}

#[test]
fn a_long_repeat_that_the_search_finds_at_its_end_gives_its_input() {
    // The search looks at fewer positions the longer it finds no match. The repeat has the last bytes of the first block,
    // where it looked at few positions, and the first five of the second, where it looks at each. So it often finds only
    // the end of the repeat. The start is then farther back than the 32,770 bytes that one sequence copies.
    let bytes = random(256 << 10, 7);
    let from = (128 << 10) - 32_769;
    for level in [-5, 3, 4] {
        let settings = settings(level, 18, false);
        let mut encoder = encoder(settings);
        let mut out = vec![0; settings.bound(bytes.len())];
        // For some of these places, the copy of 32,770 bytes ends at a position that the search looked at before.
        for to in 141_000..141_400 {
            let mut input = bytes.clone();
            input.copy_within(from..from + 32_775, to);
            let len = encoder.frame(&input, &mut out).expect("the bound holds the frame");
            assert!(
                decode(&out[..len], 18, input.len()) == (input, Status::Done),
                "a repeat at {to} at level {level}"
            );
        }
    }
}

#[test]
fn an_earlier_frame_changes_no_byte_of_the_next_one() {
    // Short repeats of random bytes. The search finds only those of the positions that it visited.
    let mut sparse = random(100_000, 9);
    for at in (8192..99_000).step_by(32) {
        let from = at * 37 % 8000;
        sparse.copy_within(from..from + 16, at);
    }
    // The end of a block that comes again after a block of one byte, which the search does not visit. The first of the
    // two frames has another byte in that block.
    let ends = |seed, last| {
        let block = random(1 << 17, seed);
        [
            &block[..],
            &[0; (1 << 17) - 1],
            &[last],
            &block[(1 << 17) - 40..],
            &[0; 40],
        ]
        .concat()
    };
    let inputs = [mixed(), random(3000, 9), sparse, far(3000, 500), ends(3, 1), ends(3, 0)];
    for settings in each() {
        let mut encoder = encoder(settings);
        let bound = settings.bound(inputs[0].len());
        let mut out = vec![0; bound];
        for input in &inputs {
            // A session of short blocks visits more positions than one call. It stops while a block waits for output.
            encoder.reset(None);
            let pieces = input.chunks(1000).take(50).map(|piece| (piece, bound));
            for (piece, room) in pieces.chain([(&input[..1], 1)]) {
                let progress = encoder.encode(piece, &mut out[..room], Flush::Sync);
                progress.expect("a session workspace");
            }
            let first = once(settings, input);
            let len = encoder.frame(input, &mut out).expect("the bound holds the frame");
            assert!(out[..len] == first, "{settings:?}");
            encoder.reset(Some(input.len() as u64));
            let frame = session(&mut encoder, input, 70_000, 5000, Flush::None);
            assert!(frame == first, "{settings:?} in a session");
        }
    }
}

/// Checks that 16 frames of `input` from one encoder, and a session of `many` between them, have the bytes of a `new` one.
#[track_caller]
fn check_many<D: Deref<Target = EncoderDictionary<B>>, B: AsRef<[u32]>>(
    new: impl Fn() -> Encoder<Vec<u32>, D>,
    [input, many]: [&[u8]; 2],
) {
    let frame = |encoder: &mut Encoder<_, D>| {
        let mut out = vec![0; 2 * input.len()];
        let len = encoder.frame(input, &mut out).expect("room for the frame");
        out.truncate(len);
        out
    };
    let open = |encoder: &mut Encoder<_, D>| {
        encoder.reset(None);
        session(encoder, many, 1 << 20, 1 << 17, Flush::None)
    };
    let (first, first_open) = (frame(&mut new()), open(&mut new()));
    let mut encoder = new();
    for count in 1..=16 {
        assert!(frame(&mut encoder) == first, "frame {count} of {encoder:?}");
        assert!(
            count != 7 || open(&mut encoder) == first_open,
            "a session of {encoder:?}"
        );
    }
}

#[test]
fn a_frame_after_many_megabytes_has_the_bytes_of_a_new_encoder() {
    // Levels up to 12 clear their tables after 8 MiB of frames, not between two frames. In a session, the entries also move
    // 16 MiB after that clear. Here, that is between pieces of the text, so the matches after it need entries of both sides.
    let text = text();
    let input = [&text[..], &vec![0; (1 << 20) - text.len()]].concat();
    let pieces = random(70, 3)
        .into_iter()
        .map(|n| &text[300 * usize::from(n)..][..10_000]);
    let many = [vec![0; 17 << 19], pieces.collect::<Vec<_>>().concat()].concat();
    for (level, window_bits) in LEVELS.into_iter().filter(|(level, _)| [1, 3, 4, 7, 12].contains(level)) {
        let settings = settings(level, window_bits, false);
        let ready = ready(settings, Dictionary::Raw(&text[..text.len() / 2]));
        check_many(|| encoder(settings), [&input, &many]);
        check_many(|| encoder_after(&ready), [&input, &many]);
    }
}

#[test]
fn a_part_depends_on_no_earlier_use_of_its_encoder() {
    let input = mixed();
    for settings in each() {
        let mut encoder = encoder(settings);
        let expected = parts(settings, &input);
        assert!(expected.len() > 4, "{} parts", expected.len());
        for (index, expected) in expected.iter().enumerate().rev() {
            // A part ends the open frame of a session.
            let progress = encoder.encode(&input[..3000], &mut [0; 1000], Flush::Sync);
            progress.expect("a session workspace");
            assert!(
                part(&mut encoder, settings, &input, index) == *expected,
                "part {index} with {settings:?}"
            );
        }
        let after = part(&mut encoder, settings, &input, expected.len());
        assert!(after.is_empty(), "a part after the last one");
        let frame = session(&mut encoder, &input, 70_000, 5000, Flush::None);
        assert!(
            decode(&frame, settings.window_bits, input.len()) == (input.clone(), Status::Done),
            "a session after a part, with {settings:?}"
        );
    }
}

#[test]
fn a_part_finds_the_repeats_of_the_bytes_before_it() {
    // Repeats that are too short for the sparse table. Each 24th byte is new, so an older copy is a worse one. The period
    // is even, because the tables have each second position of the last bytes before a part.
    let mut near = random(800_000, 7);
    for at in (30_002..near.len()).filter(|at| at % 24 > 0) {
        near[at] = near[at - 30_002];
    }
    // Repeats that start with a block, from the start of a window of 20 bits less that block.
    let far = far(2_000_000, 7 << 17);
    // The last part starts after more bytes than an entry of the levels 1 to 12 can count.
    let late = [&vec![0; 1 << 24], &near[..], &near, &near].concat();
    let levels = LEVELS
        .into_iter()
        .flat_map(|(level, largest)| [16, largest].map(|bits| settings(level, bits, false)));
    let far_levels = [(1, 20), (7, 20), (13, 20), (3, 25), (4, 25), (12, 25)];
    for settings in levels.chain(far_levels.map(|(level, bits)| long(settings(level, bits, false)))) {
        let count = 1 + usize::from(settings.window_bits > 19) + usize::from(settings.window_bits > 24);
        for input in &[&near, &far, &late][..count] {
            let (one, parts) = (once(settings, input).len(), parts(settings, input));
            assert!(parts.len() >= 4, "{} parts", parts.len());
            let len = parts.concat().len();
            assert!(
                len < one + 100 * parts.len(),
                "{len} bytes, and {one} of one call, with {settings:?}"
            );
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn each_count_of_threads_gives_the_frame_of_one_thread_or_a_refusal() {
    let input = mixed();
    for level in [1, 6, 13] {
        let settings = settings(level, 19, true);
        let frame = parts(settings, &input).concat();
        let room = settings.parts(input.len()) * settings.part_bound(input.len());
        for threads in [1, 2, 4] {
            let mut encoders: Vec<_> = (0..threads).map(|_| encoder(settings)).collect();
            for len in [0, room / 2, frame.len()] {
                let refusal = pool::encode(&mut encoders, settings, &input, &mut vec![0; len]);
                assert_eq!(refusal, Err(EncodeError::Output), "{len} bytes on {threads} threads");
            }
            let mut out = vec![0; room];
            let len = pool::encode(&mut encoders, settings, &input, &mut out);
            assert!(
                out[..len.expect("the bound holds each part")] == frame,
                "{threads} threads"
            );
        }
    }
}

#[test]
fn each_split_of_the_input_and_of_the_output_gives_the_bytes_of_one_call() {
    let input = mixed();
    for (i, settings) in each().enumerate() {
        // Every second frame declares its size: at each level, and with each window.
        let content = (i % 2 == 0).then_some(input.len() as u64);
        let mut encoder = encoder(settings);
        encoder.reset(content);
        let bound = settings.bound(input.len());
        let one = session(&mut encoder, &input, input.len(), bound, Flush::None);
        assert!(decode(&one, settings.window_bits, input.len()) == (input.clone(), Status::Done));
        if content.is_some() {
            assert!(
                one == once(settings, &input),
                "a declared size gives the frame of one call"
            );
        }
        for (piece, output) in [
            (1, 1 << 20),
            (777, 1 << 17),
            (1 << 17, 64),
            ((1 << 17) + 1, 9999),
            (1 << 20, 1),
        ] {
            encoder.reset(content);
            let frame = session(&mut encoder, &input, piece, output, Flush::None);
            assert!(frame == one, "{settings:?}, pieces of {piece}, outputs of {output}");
        }
    }
}

/// A workspace that moves at each use to the next of 16 places, as an array moves with its encoder.
struct Moving {
    words: Vec<u32>,
    place: usize,
}

impl AsMut<[u32]> for Moving {
    fn as_mut(&mut self) -> &mut [u32] {
        let (from, len) = (self.place, self.words.len() - 16);
        self.place = (from + 1) % 16;
        self.words.copy_within(from..from + len, self.place);
        &mut self.words[self.place..][..len]
    }
}

#[test]
fn a_workspace_at_each_address_that_moves_in_a_frame_gives_the_same_bytes() {
    let (settings, input) = (settings(4, 10, true), &text()[..5000]);
    let (first, mut out) = (once(settings, input), vec![0; settings.bound(input.len())]);
    for place in 0..16 {
        let encoder = |len: usize| {
            let words = vec![u32::MAX; len + 16];
            Encoder::new(settings, Moving { words, place }).expect("a workspace of the size that it gives")
        };
        let len = encoder(settings.frame_words()).frame(input, &mut out);
        let len = len.expect("the bound holds the frame");
        assert!(out[..len] == first, "place {place}");
        let mut encoder = encoder(settings.session_words());
        encoder.reset(Some(input.len() as u64));
        let frame = session(&mut encoder, input, 700, 700, Flush::None);
        assert!(frame == first, "place {place} in a session");
    }
}

#[test]
fn each_sync_flush_gives_the_input_so_far() {
    let input = &mixed()[80_000..420_000];
    for settings in each() {
        for (piece, output) in [(1, 7), (4096, 100), (200_000, 1 << 20)] {
            // The decoder reads each flushed prefix again, so short pieces take a short input.
            let input = &input[..input.len().min(200 * piece)];
            let frame = session(&mut encoder(settings), input, piece, output, Flush::Sync);
            assert!(
                decode(&frame, settings.window_bits, input.len()) == (input.to_vec(), Status::Done),
                "{settings:?}, pieces of {piece}"
            );
        }
    }
}

#[test]
fn an_input_that_differs_from_the_declared_size_is_refused_and_the_caller_continues() {
    let input = text();
    let settings = settings(1, 19, false);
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
    for (level, window_bits) in LEVELS {
        for input in [&[][..], &text[..700], &text[..701], &random(300, 5), &[7; 5]] {
            let settings = settings(level, window_bits, input.len() % 2 == 0);
            let mut encoder = encoder(settings);
            let frame = once(settings, input);
            let mut out = vec![0; frame.len()];
            for len in 0..frame.len() {
                assert_eq!(
                    encoder.frame(input, &mut out[..len]),
                    Err(EncodeError::Output),
                    "{len} bytes with {settings:?}"
                );
            }
            assert_eq!(encoder.frame(input, &mut out), Ok(frame.len()));
            assert_eq!(out, frame);
            let parts = parts(settings, input);
            for (index, part) in parts.iter().enumerate() {
                for len in 0..part.len() {
                    let refusal = encoder.part(input, index, &mut out[..len]);
                    assert_eq!(refusal, Err(EncodeError::Output), "part {index}, {len} bytes");
                }
                assert_eq!(encoder.part(input, index, &mut out[..part.len()]), Ok(part.len()));
                assert_eq!(out[..part.len()], part[..]);
            }
        }
    }
}

#[test]
fn a_frame_that_does_not_fit_changes_no_byte_after_its_output() {
    // Each sequence has a distance of its own and two lengths above 256, so it takes more than three bytes. The
    // sequences end the frame.
    let (old, new) = (random(20_000, 7), random(20_000, 9));
    let pairs = new.chunks(300).zip(old.chunks(600));
    let copies: Vec<_> = pairs.flat_map(|(new, old)| [new, old]).collect();
    let input = [&old[..], &copies.concat()].concat();
    let settings = settings(1, 19, false);
    let fits = once(settings, &input).len();
    let mut encoder = encoder(settings);
    let mut out = vec![7; 2 * fits];
    for len in fits - 64..fits {
        assert_eq!(encoder.frame(&input, &mut out[..len]), Err(EncodeError::Output));
        assert!(out[len..].iter().all(|&byte| byte == 7), "{len} bytes of {fits}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn libzstd_gives_the_input_of_each_frame() {
    use std::io::Read as _;

    let check = |settings: Settings, input: &[u8]| {
        let mut encoder = encoder(settings);
        for frame in [
            once(settings, input),
            session(&mut encoder, input, 1 << 20, 1 << 20, Flush::None),
            parts(settings, input).concat(),
        ] {
            // The streaming decoder of libzstd keeps only the declared window, and refuses a larger one.
            let mut decoder = zstd::stream::read::Decoder::with_buffer(&frame[..]).expect("a decoder");
            decoder
                .window_log_max(settings.window_bits)
                .expect("a window of the format");
            let mut out = Vec::new();
            let read = decoder.read_to_end(&mut out);
            assert!(
                read.is_ok() && out == input,
                "{settings:?}, {} bytes: {read:?}",
                input.len()
            );
            assert!(decode(&frame, settings.window_bits, input.len()) == (input.to_vec(), Status::Done));
        }
    };
    let mixed = mixed();
    for settings in each() {
        // Two repeats: the farthest that a match reaches, and one past the window.
        let window = 1 << settings.window_bits;
        for input in [&mixed, &far(3 * window, window - 10), &far(3 * window, window + 8)] {
            check(settings, input);
        }
    }
    // Raw blocks for which the encoder found a distance, a tree, or tables, each before a block that would repeat them.
    let mut distance = random(512, 7);
    distance.copy_within(..12, 40);
    distance.extend(distance[472..].repeat(38));
    let mut tree = random(48 << 10, 3);
    for (symbols, bytes) in (212..).zip(tree.chunks_mut(4096)) {
        bytes.iter_mut().for_each(|byte| *byte %= symbols);
    }
    let mut tables = random(128 << 10, 5);
    for (block, gap) in tables.chunks_mut(32 << 10).zip([460, 330, 460, 330]) {
        for bytes in block.chunks_exact_mut(gap) {
            bytes[..8].copy_from_slice(b"the mark");
        }
    }
    // Two halves with literals of their own, so levels 4 to 22 split the block. The marks are too far apart to pay.
    let mut halves = random(128 << 10, 9);
    for (i, bytes) in halves.chunks_mut(1 << 10).enumerate() {
        bytes
            .iter_mut()
            .for_each(|byte| *byte = *byte % 250 + if i < 64 { 0 } else { 6 });
        bytes[..8].copy_from_slice(b"the mark");
    }
    let (text, few) = (text(), random(1100, 5).iter().map(|byte| byte & 5).collect::<Vec<_>>());
    for (level, _) in LEVELS {
        for (input, window_bits) in [(&distance, 10), (&tree, 12), (&tables, 16), (&halves, 17)] {
            check(settings(level, window_bits, true), input);
        }
        // Each length up to 1,100 bytes passes the limits of the literal streams and of the tables.
        for len in 0..1100 {
            let settings = settings(level, 11, len % 2 == 0);
            check(settings, &text[len..2 * len]);
            check(settings, &few[..len]);
        }
    }
}

/// A dictionary that is ready for encoders with `settings`, in a workspace that holds data of an earlier use.
fn ready(settings: Settings, dictionary: Dictionary<'_>) -> EncoderDictionary<Vec<u32>> {
    let (Dictionary::Raw(bytes) | Dictionary::Formatted(bytes)) = dictionary else {
        panic!("a dictionary with content");
    };
    let words = vec![u32::MAX; settings.dictionary_words(bytes.len())];
    EncoderDictionary::new(settings, dictionary, words).expect("a dictionary that follows RFC 8878")
}

/// An encoder after `dictionary`, in a workspace that holds data of an earlier use.
fn encoder_after(dictionary: &EncoderDictionary<Vec<u32>>) -> Encoder<Vec<u32>, &EncoderDictionary<Vec<u32>>> {
    let words = vec![u32::MAX; dictionary.encoder_words()];
    Encoder::with_dictionary(dictionary, words).expect("a workspace of the size that it gives")
}

/// A dictionary that libzstd trained on requests of HTTP. Its last distances are the default ones of a frame.
const TRAINED: &[u8] = include_bytes!("data/zstd/records.dict");

/// The header and the tables of [`TRAINED`], which are before its last distances.
fn tables() -> &'static [u8] {
    let defaults = [1, 0, 0, 0, 4, 0, 0, 0, 8, 0, 0, 0];
    let at = TRAINED.windows(12).position(|bytes| bytes == defaults);
    &TRAINED[..at.expect("the default distances")]
}

/// The tables of [`TRAINED`] with another ID, other last distances, and another content.
fn formatted(id: u32, offsets: [u32; 3], content: &[u8]) -> Vec<u8> {
    let mut bytes = [tables(), offsets.map(u32::to_le_bytes).as_flattened(), content].concat();
    bytes[4..8].copy_from_slice(&id.to_le_bytes());
    bytes
}

/// Requests that share their form with those of [`TRAINED`].
fn requests(count: usize) -> Vec<Vec<u8>> {
    let request = |n: usize| {
        let (object, chunk, part) = (n * 37 % 1000, n * 11 % 100, n * 7 % 50);
        format!(
            "GET /objects/{object}/chunk/{chunk} HTTP/1.1\r\nContent-Type: application/octet-stream\r\nETag: \"part-{part}\"\r\n\r\n"
        )
    };
    (0..count).map(|n| request(n).repeat(1 + n % 3).into_bytes()).collect()
}

/// Checks that the decoder of this crate and libzstd give `input` for a frame after `dictionary`.
fn check_after(dictionary: Dictionary<'_>, frame: &[u8], settings: Settings, input: &[u8]) {
    let context = || format!("{} bytes with {settings:?}", input.len());
    let ours = decode_after(dictionary, frame, settings.window_bits, input.len());
    assert!(ours == (input.to_vec(), Status::Done), "{}", context());
    #[cfg(not(target_family = "wasm"))]
    {
        use std::io::Read as _;
        use zstd::zstd_safe::{get_dict_id_from_dict, get_dict_id_from_frame};

        let (Dictionary::Raw(bytes) | Dictionary::Formatted(bytes)) = dictionary else {
            panic!("a dictionary with content");
        };
        let ids = [get_dict_id_from_frame(frame), get_dict_id_from_dict(bytes)];
        assert_eq!(ids[0], ids[1], "the ID in the header, {}", context());
        let mut decoder = zstd::stream::read::Decoder::with_dictionary(frame, bytes).expect("a decoder");
        decoder
            .window_log_max(settings.window_bits)
            .expect("a window of the format");
        let mut out = Vec::new();
        let read = decoder.read_to_end(&mut out);
        assert!(read.is_ok() && out == input, "{}: {read:?}", context());
    }
}

#[test]
fn a_frame_after_a_dictionary_gives_its_input_at_each_split_and_after_each_frame() {
    let text = text();
    let (content, rest) = text.split_at(50_000);
    let far = random(9000, 7);
    // A window of 1 KiB or of 64 KiB ends the reach of the dictionary inside of a frame. The content comes again after it.
    let inputs = [
        &rest[..700],
        &content[45_000..],
        &[&far[..], &far, content].concat(),
        &[],
        &[7; 300],
        &[rest, rest].concat(),
    ];
    // The header takes an ID in one, two, or four bytes.
    let formatted = [7, 300, 1 << 20].map(|id| formatted(id, [500, 9, 45_000], content));
    for (settings, formatted) in each().zip(formatted.iter().cycle()) {
        for dictionary in [Dictionary::Raw(content), Dictionary::Formatted(formatted)] {
            let ready = ready(settings, dictionary);
            let mut encoder = encoder_after(&ready);
            for input in inputs {
                let mut out = vec![0; settings.bound(input.len())];
                let len = encoder.frame(input, &mut out).expect("the bound holds the frame");
                let mut first = vec![0; len];
                encoder_after(&ready)
                    .frame(input, &mut first)
                    .expect("the length of the frame");
                assert!(
                    out[..len] == first,
                    "an earlier frame changes the next one, {settings:?}"
                );
                check_after(dictionary, &first, settings, input);
                for (piece, output) in [(333, 1 << 17), (1 << 17, 100)] {
                    encoder.reset(Some(input.len() as u64));
                    let split = session(&mut encoder, input, piece, output, Flush::None);
                    assert!(split == first, "pieces of {piece} with {settings:?}");
                }
                encoder.reset(None);
                let open = session(&mut encoder, input, 5000, 1 << 17, Flush::None);
                check_after(dictionary, &open, settings, input);
            }
        }
    }
}

#[test]
fn a_frame_after_a_dictionary_of_one_byte_gives_its_input() {
    // The second last distance matches at the second byte of the frame, and no sequence has the first one yet.
    let dictionary = formatted(9, [1; 3], &[7]);
    let dictionary = Dictionary::Formatted(&dictionary);
    for settings in each() {
        let mut frame = vec![0; settings.bound(300)];
        let len = encoder_after(&ready(settings, dictionary)).frame(&[7; 300], &mut frame);
        let len = len.expect("the bound holds the frame");
        check_after(dictionary, &frame[..len], settings, &[7; 300]);
    }
}

#[test]
fn a_frame_does_not_start_with_a_block_of_one_repeated_byte() {
    // libzstd before 1.4.4 refuses such a block as the first one.
    let settings = settings(3, 17, false);
    let ready = ready(settings, Dictionary::Raw(&[7; 8]));
    let [mut alone, mut after] = [[0; 64]; 2];
    encoder(settings)
        .frame(&[7; 300], &mut alone)
        .expect("room for the frame");
    encoder_after(&ready)
        .frame(&[7; 300], &mut after)
        .expect("room for the frame");
    for frame in [alone, after] {
        // The magic number, the descriptor, and two bytes of the size are before the block.
        assert_ne!(frame[7] >> 1 & 3, 1, "the kind of the first block");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_message_after_a_dictionary_takes_at_most_four_percent_more_than_in_libzstd() {
    // Matches of eight bytes, each at one of the last three distances of the dictionary.
    let (content, new) = (random(4000, 7), random(400, 9));
    let near = new.chunks(4).map(|new| {
        let mut data = content.clone();
        for (&byte, distance) in new.iter().zip([1000, 2000, 1000, 3000]) {
            data.push(byte);
            data.extend_from_within(data.len() - distance..data.len() - distance + 8);
        }
        data.split_off(content.len())
    });
    let far = formatted(9, [1000, 2000, 3000], &content);
    for (dictionary, messages) in [(&far[..], near.collect()), (TRAINED, requests(200))] {
        for (level, _) in LEVELS {
            let ready = ready(settings(level, 17, false), Dictionary::Formatted(dictionary));
            let (mut ours, mut out) = (encoder_after(&ready), vec![0; 1 << 12]);
            let mut theirs = zstd::bulk::Compressor::with_dictionary(level, dictionary).expect("libzstd takes it");
            let [mut mine, mut other] = [0; 2];
            for message in &messages {
                mine += ours.frame(message, &mut out).expect("room for the frame");
                other += theirs.compress(message).expect("libzstd encodes").len();
            }
            assert!(
                100 * mine <= 104 * other,
                "level {level}: {mine} bytes, and {other} of libzstd"
            );
        }
    }
}

#[test]
fn a_bad_dictionary_and_a_short_workspace_are_refused() {
    fn refusal(dictionary: Dictionary<'_>) -> Result<(), EncodeError> {
        EncoderDictionary::new(settings(3, 17, false), dictionary, vec![0; 1 << 20]).map(drop)
    }

    let settings = settings(3, 17, false);
    for len in 0..TRAINED.len() {
        // The content must hold the last distances, of which the largest is 8.
        let short = len < tables().len() + 12 + 8;
        let expected = if short { Err(EncodeError::Dictionary) } else { Ok(()) };
        assert_eq!(refusal(Dictionary::Formatted(&TRAINED[..len])), expected, "{len} bytes");
    }
    for offsets in [[0, 4, 8], [1, 0, 8], [1, 4, 101]] {
        let dictionary = formatted(9, offsets, &[7; 100]);
        assert_eq!(
            refusal(Dictionary::Formatted(&dictionary)),
            Err(EncodeError::Dictionary),
            "{offsets:?}"
        );
    }
    assert_eq!(
        refusal(Dictionary::Formatted(&formatted(9, [1, 4, 100], &[7; 100]))),
        Ok(())
    );
    assert_eq!(refusal(Dictionary::Raw(b"7 bytes")), Err(EncodeError::Dictionary));

    let dictionary = Dictionary::Raw(TRAINED);
    let required = settings.dictionary_words(TRAINED.len());
    let refusal = EncoderDictionary::new(settings, dictionary, vec![0; required - 1]).map(drop);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));
    let ready = ready(settings, dictionary);
    let required = ready.encoder_words();
    let refusal = Encoder::with_dictionary(&ready, vec![0; required - 1]).map(drop);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));
}

/// The dictionary of at most `size` bytes that this crate trains, in a workspace that holds data of an earlier use.
fn trained<S: AsRef<[u8]>>(settings: Settings, samples: &[S], size: usize) -> Vec<u8> {
    let (mut words, mut out) = (vec![u32::MAX; settings.train_words(size)], vec![0; size]);
    let len = train(settings, samples, &mut words, &mut out);
    out.truncate(len.expect("samples that have a part in common"));
    out
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn messages_after_a_trained_dictionary_take_at_most_one_percent_more_than_after_one_of_libzstd() {
    let lines = |file: &str| file.lines().map(|line| line.as_bytes().to_vec()).collect();
    let sets: [Vec<_>; 3] = [
        lines(include_str!("../benches/data/json/b1-sparse-index/aws-sdk-s3.jsonl")),
        lines(include_str!(
            "../benches/data/json/b2-rustc-diagnostics/clippy-pedantic.jsonl"
        )),
        requests(4000),
    ];
    for messages in &sets {
        // Every second message trains. The others are new to the dictionary.
        let samples: Vec<_> = messages.iter().step_by(2).collect();
        for size in [4 << 10, 16 << 10, 112 << 10] {
            let theirs = zstd::dict::from_samples(&samples, size).expect("libzstd trains a dictionary");
            for level in [-5, 3, 9, 16] {
                let settings = settings(level, 17, false);
                let ours = trained(settings, &samples, size);
                let [ours, theirs] = [&ours, &theirs].map(|dictionary| {
                    let ready = ready(settings, Dictionary::Formatted(dictionary));
                    let (mut encoder, mut out) = (encoder_after(&ready), vec![0; 1 << 17]);
                    let new = messages.iter().skip(1).step_by(2);
                    let lens = new.map(|message| encoder.frame(message, &mut out).expect("room for the frame"));
                    lens.sum::<usize>()
                });
                assert!(
                    100 * ours <= 101 * theirs,
                    "{size} bytes from {} samples at level {level}: {ours} bytes, and {theirs} of libzstd",
                    samples.len()
                );
            }
        }
    }
}

/// Checks that `dictionary` has `part`, and the distance to it from the byte `at` of a message.
fn check_part(dictionary: &[u8], part: &[u8], at: usize) {
    let place = dictionary.windows(part.len()).position(|bytes| bytes == part);
    let place = place.expect("the part in the dictionary");
    // So the first match of a message needs no new distance.
    let distance = u32::try_from(at + dictionary.len() - place).expect("a short dictionary");
    let mut header = dictionary[..place].windows(4);
    assert!(
        header.any(|bytes| bytes == distance.to_le_bytes()),
        "the distance {distance}"
    );
}

#[test]
fn a_trained_dictionary_has_the_part_of_all_messages_when_one_candidate_has_it() {
    let shared = random(400, 5);
    for place in 0..12 {
        // Every second sample votes. Of the others, only one has the part. Each sample has a short part in common with all,
        // and a long run of one byte, which takes few bytes in a frame without a dictionary.
        let samples: Vec<_> = (0..24)
            .map(|i| {
                let own = random(2000, i + 9);
                let has = i % 2 == 1 || i == 2 * place;
                let start = if has { &shared } else { &own[..400] };
                [start, b"in each sample", &own[400..700], &[0; 1500], &own[700..]].concat()
            })
            .collect();
        let dictionary = trained(settings(3, 17, false), &samples, 1024);
        assert_eq!(dictionary.len(), 1024, "the samples have enough bytes");
        check_part(&dictionary, &shared, 0);
    }
}

#[test]
fn a_trained_dictionary_has_the_part_of_the_most_messages() {
    let [often, rare] = [5, 7].map(|seed| random(700, seed));
    // Of ten messages, two have another part, and a repeat of their own bytes. The dictionary has room for one part.
    let samples: Vec<_> = (0..200)
        .map(|i| {
            let own = random(200, i + 9);
            let (part, end) = if i / 2 % 10 < 8 { (&often, 4) } else { (&rare, 44) };
            [&own[..4], part, &own[4..], &own[4..end]].concat()
        })
        .collect();
    check_part(&trained(settings(3, 17, false), &samples, 1024), &often, 4);
}

#[test]
fn a_trained_dictionary_has_the_part_that_only_the_last_of_many_samples_have() {
    let shared = random(400, 5);
    // The samples have more bytes than the training reads.
    let samples: Vec<_> = (0..3000)
        .map(|i| {
            let own = random(1000, i + 9);
            let start = if i < 2300 { &own[..400] } else { &shared };
            [start, &own[400..]].concat()
        })
        .collect();
    check_part(&trained(settings(3, 17, false), &samples, 1024), &shared, 0);
}

#[test]
fn a_trained_dictionary_is_valid_when_the_start_of_the_messages_fills_it() {
    // Some bytes are more frequent than others, so the tables take another number of bytes for each length.
    let bytes: Vec<u8> = random(10_000, 5).iter().map(|byte| byte & byte >> 3).collect();
    for level in [-5, 3, 19] {
        let settings = settings(level, 17, false);
        for len in 340..400 {
            // The first match of a message reaches the first byte of the content.
            let samples = (1..25).map(|i| [&bytes[..len], &bytes[400 * i..][..300]].concat());
            let dictionary = trained(settings, &samples.collect::<Vec<_>>(), 512);
            ready(settings, Dictionary::Formatted(&dictionary));
        }
    }
}

#[test]
fn a_trained_dictionary_is_valid_when_the_messages_are_few() {
    // Each code of the tables is then rare, so the rounded counts have more states than the table.
    let settings = settings(3, 17, false);
    for count in 2..20 {
        let dictionary = trained(settings, &requests(count), 1024);
        ready(settings, Dictionary::Formatted(&dictionary));
    }
}

#[test]
fn each_trained_dictionary_serves_this_crate_and_libzstd_and_does_not_depend_on_the_workspace() {
    let text = text();
    let sets = [
        // Equal samples, and samples with a short part in common before bytes with no structure.
        vec![text[..3000].to_vec(); 2],
        (0..200)
            .map(|i| [&b"a short part"[..], &random(1000, i + 1)].concat())
            .collect(),
        // Samples that are empty or short, and samples that are longer than the part that serves.
        text.split(|&byte| byte == b'\n').map(<[u8]>::to_vec).collect(),
        text.chunks(40_000).map(<[u8]>::to_vec).collect(),
    ];
    for samples in &sets {
        for (size, level) in [(512, -5), (4096, 3), (4096, 19), (600 << 10, 3)] {
            let settings = settings(level, 17, false);
            let dictionary = trained(settings, samples, size);
            let mut again = vec![0; size];
            let len = train(settings, samples, &mut vec![0; settings.train_words(size)], &mut again);
            assert!(
                again[..len.expect("the same samples")] == dictionary,
                "{size} bytes at level {level}"
            );
            let id = u32::from_le_bytes([dictionary[4], dictionary[5], dictionary[6], dictionary[7]]);
            assert!((1 << 15..1 << 31).contains(&id), "the ID {id} is not for private use");
            let given = Dictionary::Formatted(&dictionary);
            let ready = ready(settings, given);
            for message in [
                &samples[0][..],
                &samples[samples.len() - 1],
                &text[10_000..15_000],
                &random(300, 5),
            ] {
                let mut out = vec![0; settings.bound(message.len())];
                let len = encoder_after(&ready)
                    .frame(message, &mut out)
                    .expect("the bound holds the frame");
                check_after(given, &out[..len], settings, message);
                #[cfg(not(target_family = "wasm"))]
                {
                    let encoder = zstd::bulk::Compressor::with_dictionary(level, &dictionary);
                    let theirs = encoder.expect("an encoder").compress(message);
                    check_after(given, &theirs.expect("libzstd takes the dictionary"), settings, message);
                }
            }
        }
    }
}

#[test]
fn samples_that_need_no_dictionary_a_short_output_and_a_short_workspace_are_refused() {
    let settings = settings(3, 17, false);
    let (text, mut out) = (text(), [0; 4096]);
    let required = settings.train_words(out.len());
    let mut words = vec![0; required];
    let equal = [&text[..5000]; 2];
    assert_eq!(
        train(settings, &equal, &mut words, &mut out[..511]),
        Err(EncodeError::Output)
    );
    let short = train(settings, &equal, &mut words[1..], &mut out);
    assert_eq!(short, Err(EncodeError::Workspace { required }));
    let [one, other] = [7, 9].map(|seed| random(5000, seed));
    let sets: [&[&[u8]]; 7] = [
        &[],
        &[&text],
        &[&text, &[]],
        &[&[], &text],
        &[&one, &other],
        &[b"7 bytes", b"7 bytes"],
        // A repeat takes few bytes without a dictionary.
        &[&[7; 5000], &[7; 5000]],
    ];
    for samples in sets {
        let refusal = train(settings, samples, &mut words, &mut out);
        assert_eq!(refusal, Err(EncodeError::Samples), "{} samples", samples.len());
    }
    train(settings, &equal, &mut words, &mut out[..512]).unwrap();
}
