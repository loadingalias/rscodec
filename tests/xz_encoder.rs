//! Contracts of the XZ encoder. Each file must decode to its input with liblzma and with the decoder of this crate. A
//! session must give the bytes of one call.

#[path = "common/inputs.rs"]
mod inputs;

use inputs::{far, random};
use rscodec::{
    stream::{Progress, Status},
    xz::{
        BlockChecks, Check, Decoder, EncodeError, Encoder, Flush, LITERAL_CONTEXT_WORDS, LITERAL_CONTEXTS_MAX, Limits,
        Preset, Settings,
    },
};

/// The most calls of one session. An encoder that makes no progress fails at this limit.
const CALLS_MAX: usize = 1 << 22;

fn preset(number: u32) -> Preset {
    Preset::new(number).expect("a preset of `xz`")
}

fn settings(preset: Preset, dictionary_bits: u32, check: Check) -> Settings {
    let mut settings = Settings::new(preset);
    settings.dictionary_bytes = 1 << dictionary_bits;
    settings.check = check;
    settings
}

/// The presets that differ in more than the dictionary.
fn presets() -> impl Iterator<Item = Preset> {
    (0..=6).map(preset).chain([preset(6).extreme()])
}

/// Each preset with three dictionaries: the smallest, one of a segment, and one that is larger than the inputs. Each preset
/// has three of the checks.
fn each() -> impl Iterator<Item = Settings> {
    let checks = [Check::None, Check::Crc32, Check::Crc64, Check::Sha256];
    presets()
        .flat_map(|preset| [12, 16, 20].map(|bits| (preset, bits)))
        .zip(checks.into_iter().cycle())
        .map(|((preset, bits), check)| settings(preset, bits, check))
}

/// An encoder in a workspace that holds data of an earlier use.
fn encoder(settings: Settings) -> Encoder<Vec<u32>> {
    Encoder::new(settings, vec![u32::MAX; settings.session_words()]).expect("a workspace of the size that it gives")
}

/// The file of one call with an output of the bound.
fn once(settings: Settings, input: &[u8]) -> Vec<u8> {
    next(&mut encoder(settings), settings, input)
}

/// The same from an encoder that had other files.
fn next(encoder: &mut Encoder<Vec<u32>>, settings: Settings, input: &[u8]) -> Vec<u8> {
    let mut out = vec![0; settings.bound(input.len())];
    let len = encoder.stream(input, &mut out);
    out.truncate(len.expect("the bound holds the file"));
    out
}

/// The file of a session that gives the input in pieces of `piece` bytes and has outputs of `output` bytes. Each piece
/// ends with `flush`. Each call after a full output gives the unread input again.
fn session(encoder: &mut Encoder<Vec<u32>>, input: &[u8], piece: usize, output: usize, flush: Flush) -> Vec<u8> {
    let (mut file, mut buffer) = (Vec::new(), vec![0; output]);
    let (mut at, mut end) = (0, piece.min(input.len()));
    for calls in 1.. {
        assert!(calls <= CALLS_MAX, "the session passes {CALLS_MAX} calls");
        let flush = if end == input.len() { Flush::Finish } else { flush };
        let progress = encoder.encode(&input[at..end], &mut buffer, flush);
        let Progress { read, written, status } = progress.expect("a session workspace, and the declared size");
        file.extend_from_slice(&buffer[..written]);
        at += read;
        match status {
            Status::Done => break,
            Status::Output => assert_eq!(written, output, "a call that needs output fills it"),
            Status::Input => {
                assert_eq!(at, end, "a call that needs input reads all of it");
                if flush == Flush::Sync {
                    assert!(decode(&file, at).0 == input[..at], "a flush gives the input so far");
                }
                end = (at + piece).min(input.len());
            }
        }
    }
    assert_eq!(at, input.len(), "the session reads the whole input");
    file
}

/// What the decoder of this crate gives for `file` with only the dictionary that it declares, and whether the file ends.
fn decode(file: &[u8], len: usize) -> (Vec<u8>, bool) {
    let checks = BlockChecks::AllowNone;
    let dictionary = checks.dictionary_bytes(file).expect("the headers follow the format");
    let window = vec![0; dictionary.expect("whole headers") as usize];
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: len as u64,
    };
    let mut literals = vec![0; LITERAL_CONTEXTS_MAX * LITERAL_CONTEXT_WORDS];
    let mut decoder = Decoder::with_workspace(window, &mut literals, limits, checks);
    let mut out = vec![0; len + 1];
    let progress = decoder.decode(file, &mut out, usize::MAX);
    let progress = progress.expect("the file follows the format");
    assert_eq!(progress.read, file.len(), "the decoder reads the whole file");
    out.truncate(progress.written);
    (out, decoder.finish().is_ok())
}

/// What liblzma gives for `file`.
#[cfg(not(target_family = "wasm"))]
#[expect(unsafe_code, reason = "liblzma has a C interface")]
fn liblzma(file: &[u8], len: usize) -> Vec<u8> {
    let (mut memory, mut read, mut written) = (u64::MAX, 0, 0);
    let mut out = vec![0; len + 1];
    // SAFETY: each slice is valid for its length, and a null allocator selects that of C.
    let result = unsafe {
        liblzma_sys::lzma_stream_buffer_decode(
            &raw mut memory,
            0,
            core::ptr::null(),
            file.as_ptr(),
            &raw mut read,
            file.len(),
            out.as_mut_ptr(),
            &raw mut written,
            out.len(),
        )
    };
    assert_eq!((result, read), (liblzma_sys::LZMA_OK, file.len()));
    out.truncate(written);
    out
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

/// Integers of `size` bytes, each with a small distance to the one before it.
fn samples(len: usize, size: usize) -> Vec<u8> {
    let mut last = 1u32 << 20;
    let steps = random(len / size, 5).into_iter();
    steps
        .flat_map(|step| {
            last = last.wrapping_add(u32::from(step)).wrapping_sub(128);
            last.to_le_bytes().into_iter().take(size)
        })
        .collect()
}

/// Data of each kind of chunk, with changes between them.
fn mixed() -> Vec<u8> {
    let text = text();
    [
        &text[..30_000],
        &random(70_000, 3),
        &text[..20_000],
        &[0; 60_000],
        &samples(10_000, 2),
        &far(50_000, 20_000),
        &text[20_000..50_000],
    ]
    .concat()
}

#[test]
fn a_preset_a_dictionary_or_a_workspace_that_the_encoder_does_not_take_is_refused() {
    for number in [10, u32::MAX] {
        assert_eq!(Preset::new(number), None, "preset {number}");
    }
    for number in 0..=9 {
        let largest = if number < 6 { 1 << 23 } else { 1 << 26 };
        for preset in [preset(number), preset(number).extreme()] {
            let largest = if preset == preset.extreme() { 1 << 26 } else { largest };
            for dictionary_bytes in [0, 1, 1 << 11, 4097, largest + 1, 2 * largest, u32::MAX] {
                let mut settings = Settings::new(preset);
                settings.dictionary_bytes = dictionary_bytes;
                // The caller asks for the sizes before the encoder sees the dictionary.
                let words = settings.stream_words().min(settings.session_words());
                let refusal = Encoder::new(settings, vec![0; words.min(1)]).map(drop);
                assert_eq!(refusal, Err(EncodeError::Dictionary), "{settings:?}");
            }
        }
    }
    let settings = settings(preset(1), 16, Check::Crc64);
    let required = settings.stream_words();
    let refusal = Encoder::new(settings, vec![0; required - 1]).map(drop);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));

    // A workspace for one call serves no session, and still serves one call.
    let mut encoder = Encoder::new(settings, vec![0; required]).expect("a workspace for one call");
    let (input, mut out) = (text(), vec![0; settings.bound(text().len())]);
    let required = settings.session_words();
    let refusal = encoder.encode(&input, &mut out, Flush::Finish);
    assert_eq!(refusal, Err(EncodeError::Workspace { required }));
    let len = encoder.stream(&input, &mut out).expect("the bound holds the file");
    assert!(out[..len] == once(settings, &input));
}

#[test]
fn the_bound_holds_each_file_of_bytes_with_no_structure() {
    for settings in each() {
        for len in [0, 1, 4095, 4096, (1 << 16) - 1, 1 << 16, (1 << 16) + 1, (1 << 19) + 1] {
            let input = random(len, 11);
            assert!(
                decode(&once(settings, &input), len) == (input, true),
                "{len} bytes with {settings:?}"
            );
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn liblzma_gives_the_input_of_each_file() {
    let check = |encoder: &mut Encoder<_>, settings: Settings, input: &[u8]| {
        let file = next(encoder, settings, input);
        let context = || format!("{} bytes with {settings:?}", input.len());
        assert!(liblzma(&file, input.len()) == input, "{}", context());
        assert!(decode(&file, input.len()) == (input.to_vec(), true), "{}", context());
    };
    // A chunk expands to at most 2 MiB, and each of the integers has its own contexts.
    let inputs = [
        mixed(),
        vec![0; (2 << 20) + 9000],
        samples(90_000, 2),
        samples(90_000, 4),
    ];
    for settings in each() {
        // Two repeats: the farthest that a match reaches, and one past the dictionary.
        let dictionary = settings.dictionary_bytes as usize;
        let repeats = [dictionary, dictionary + 1].map(|period| far(dictionary + 9000, period));
        let mut encoder = encoder(settings);
        for input in inputs.iter().chain(&repeats) {
            check(&mut encoder, settings, input);
        }
    }
    let (text, few) = (text(), random(600, 5).iter().map(|byte| byte & 5).collect::<Vec<_>>());
    for preset in presets() {
        let settings = settings(preset, 12, Check::Crc32);
        let mut encoder = encoder(settings);
        for len in 0..600 {
            check(&mut encoder, settings, &text[len..2 * len]);
            check(&mut encoder, settings, &few[..len]);
        }
    }
}

#[test]
fn each_match_reaches_seven_eighths_of_the_dictionary() {
    for settings in each() {
        let reach = settings.dictionary_bytes as usize / 8 * 7;
        let input = far(4 * reach, reach);
        let file = session(&mut encoder(settings), &input, 70_000, 70_000, Flush::None);
        assert!(
            file.len() < reach + reach / 50 + 400,
            "{} bytes with {settings:?}",
            file.len()
        );
    }
}

#[test]
fn a_match_reaches_past_16_mib() {
    // The first 24 bits of a position are not enough to find the repeat.
    let chunk = random(100_000, 7);
    let input = [&chunk[..], &vec![0; 17 << 20], &chunk].concat();
    let file = once(settings(preset(8), 25, Check::Crc64), &input);
    assert!(file.len() < 104_000, "{} bytes", file.len());
    assert!(decode(&file, input.len()) == (input, true));
}

#[test]
fn a_file_past_16_mib_keeps_its_matches() {
    // The entries of the presets up to 5 count to 2^24. Here they pass it in the text, so a later match needs entries of both
    // sides.
    let text = text();
    let start = vec![0; (1 << 24) - text.len() / 2];
    for number in 0..=5 {
        let settings = settings(preset(number), 20, Check::Crc64);
        let [one, two] = [&text[..0], &text].map(|again| {
            let input = [&start[..], &text, again].concat();
            let file = once(settings, &input);
            assert!(decode(&file, input.len()) == (input, true), "preset {number}");
            file.len()
        });
        assert!(
            two < one + 200,
            "preset {number}: {two} bytes, and {one} without the repeat"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_file_is_about_as_short_as_that_of_liblzma_and_shorter_for_samples() {
    let theirs = |input: &[u8], preset: u32| {
        let (mut out, mut written) = (vec![0; 2 * input.len()], 0);
        #[expect(unsafe_code, reason = "liblzma has a C interface")]
        // SAFETY: each slice is valid for its length, and a null allocator selects that of C.
        let result = unsafe {
            liblzma_sys::lzma_easy_buffer_encode(
                preset,
                liblzma_sys::LZMA_CHECK_CRC64,
                core::ptr::null(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                &raw mut written,
                out.len(),
            )
        };
        assert_eq!(result, liblzma_sys::LZMA_OK);
        written
    };
    // Each input has the lowest preset that the limit holds for, and the limit in thousandths of the file of liblzma.
    for (input, lowest, limit) in [
        (text(), 0, 1010),
        (samples(60_000, 2), 0, 985),
        (samples(60_000, 4), 4, 1000),
    ] {
        for number in lowest..=6 {
            let extreme = liblzma_sys::LZMA_PRESET_EXTREME;
            for (preset, flags) in [(preset(number), 0), (preset(number).extreme(), extreme)] {
                let ours = once(Settings::new(preset), &input).len();
                let theirs = theirs(&input, number | flags);
                assert!(
                    1000 * ours <= limit * theirs,
                    "{preset:?}: {ours} bytes, and {theirs} of liblzma, for a limit of {limit}"
                );
            }
        }
    }
}

#[test]
fn an_earlier_file_changes_no_byte_of_the_next_one() {
    let inputs = [mixed(), random(3000, 9), samples(9000, 2), far(9000, 500), Vec::new()];
    for settings in each() {
        let mut encoder = encoder(settings);
        for input in &inputs {
            // The session stops while it has output for the caller.
            encoder.reset(None);
            let progress = encoder.encode(&inputs[0][..90_000], &mut [0; 1000], Flush::Sync);
            progress.expect("a session workspace");
            let first = once(settings, input);
            assert!(next(&mut encoder, settings, input) == first, "{settings:?}");
            encoder.reset(Some(input.len() as u64));
            let file = session(&mut encoder, input, 70_000, 5000, Flush::None);
            assert!(file == first, "{settings:?} in a session");
        }
    }
}

#[test]
fn each_split_of_the_input_and_of_the_output_gives_the_bytes_of_one_call() {
    let input = mixed();
    for (i, settings) in each().enumerate() {
        // Every second file declares its size.
        let content = (i % 2 == 0).then_some(input.len() as u64);
        let mut encoder = encoder(settings);
        encoder.reset(content);
        let one = session(&mut encoder, &input, input.len(), 1 << 20, Flush::None);
        assert!(decode(&one, input.len()) == (input.clone(), true), "{settings:?}");
        assert!(content.is_none() || one == once(settings, &input), "{settings:?}");
        for (piece, output) in [(1, 1 << 20), (1 << 16, 1), ((1 << 16) + 513, 9999)] {
            encoder.reset(content);
            let file = session(&mut encoder, &input, piece, output, Flush::None);
            assert!(file == one, "{settings:?}, pieces of {piece}, outputs of {output}");
        }
    }
}

#[test]
fn each_sync_flush_gives_the_input_so_far() {
    let input = mixed();
    for settings in each() {
        for (piece, output) in [(1, 7), (4096, 100), (100_000, 1 << 20)] {
            // The decoder reads each flushed prefix again, so short pieces take a short input.
            let input = &input[..input.len().min(100 * piece)];
            let file = session(&mut encoder(settings), input, piece, output, Flush::Sync);
            assert!(
                decode(&file, input.len()) == (input.to_vec(), true),
                "{settings:?}, pieces of {piece}"
            );
        }
    }
}

#[test]
fn an_input_that_differs_from_the_declared_size_is_refused_and_the_caller_continues() {
    let input = text();
    let settings = settings(preset(1), 16, Check::Crc64);
    let mut encoder = encoder(settings);
    let mut out = vec![0; settings.bound(input.len())];
    encoder.reset(Some(input.len() as u64 - 1));
    let whole = &input[..input.len() - 1];
    for (input, flush) in [(&input[..], Flush::None), (&whole[1..], Flush::Finish)] {
        assert_eq!(encoder.encode(input, &mut out, flush), Err(EncodeError::ContentSize));
    }
    let done = encoder
        .encode(whole, &mut out, Flush::Finish)
        .expect("the declared size");
    assert_eq!((done.read, done.status), (whole.len(), Status::Done));
    assert!(out[..done.written] == once(settings, whole));
}

#[test]
fn an_output_shorter_than_the_file_is_refused_and_the_next_call_gives_the_file() {
    let text = text();
    for preset in presets() {
        for input in [&[][..], &text[..700], &random(300, 5), &[7; 5]] {
            let settings = settings(preset, 12, Check::Sha256);
            let (mut encoder, file) = (encoder(settings), once(settings, input));
            let mut out = vec![0; file.len()];
            for len in 0..file.len() {
                let refusal = encoder.stream(input, &mut out[..len]);
                assert_eq!(refusal, Err(EncodeError::Output), "{len} bytes with {settings:?}");
            }
            assert_eq!(encoder.stream(input, &mut out), Ok(file.len()));
            assert_eq!(out, file);
        }
    }
}
