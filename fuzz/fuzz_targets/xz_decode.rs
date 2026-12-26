//! Decodes each input as an `.xz` or a `.lzma` file in two ways: one call, and a session of 7-byte pieces and 1-byte
//! outputs. Both ways must give the same bytes and the same end. The decoder keeps up to 21 input bytes between calls, so
//! the symbol kernel of the target decodes nearly each symbol in both ways: the session moves each call boundary.
//! `src/xz/lzma/tests.rs` compares each kernel with the portable loop.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::{
    stream::Status,
    xz::{BlockChecks, Decoder, ErrorKind, LITERAL_CONTEXT_WORDS, LITERAL_CONTEXTS_MAX, Limits, LzmaHeader},
};

/// The longest file of a run.
const INPUT_MAX: usize = 64 << 10;
/// The output limit of each way. A file of a few bytes can give MiB.
const OUTPUT_MAX: usize = 256 << 10;

/// The count of the input bytes that the decoder read, or the cause and the offset of its refusal.
type End = Result<usize, (ErrorKind, u64)>;

fn run(decoder: &mut Decoder<Vec<u8>, &mut [u16]>, file: &[u8], piece: usize, room: usize) -> (Vec<u8>, End) {
    let mut buffer = vec![0; room];
    let (mut out, mut read) = (Vec::new(), 0);
    loop {
        let input = &file[read..file.len().min(read + piece)];
        let progress = match decoder.decode(input, &mut buffer, usize::MAX) {
            Ok(progress) => progress,
            // Each way reads up to the error in other calls, so their provisional bytes can differ.
            Err(error) => return (Vec::new(), Err((error.kind, error.offset))),
        };
        read += progress.read;
        out.extend_from_slice(&buffer[..progress.written]);
        let is_end = read == file.len() && progress.status != Status::Output;
        // The decoder leaves the bytes after a `.lzma` file.
        if is_end || (progress.status == Status::Done && progress.read < input.len()) {
            let end = decoder.finish().map_err(|error| (error.kind, error.offset));
            return (out, end.map(|()| read));
        }
        assert!(progress.read != 0 || progress.written != 0, "a call without progress");
    }
}

fuzz_target!(|file: &[u8]| {
    if file.len() > INPUT_MAX {
        return;
    }
    // No `.lzma` header starts with the first byte of an `.xz` file.
    let lzma = file.first_chunk().and_then(|header| LzmaHeader::read(header).ok());
    let words = lzma.map_or(LITERAL_CONTEXTS_MAX * LITERAL_CONTEXT_WORDS, |header| {
        header.literal_words
    });
    let mut literals = vec![0; words];
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: OUTPUT_MAX as u64,
    };
    let decoder = Decoder::with_workspace(vec![0; OUTPUT_MAX], &mut literals[..], limits, BlockChecks::AllowNone);
    let mut decoder = if lzma.is_some() { decoder.lzma() } else { decoder };
    let (out, end) = run(&mut decoder, file, INPUT_MAX, OUTPUT_MAX);
    assert!(
        !matches!(
            end,
            Err((ErrorKind::Dictionary(_) | ErrorKind::LiteralWorkspace { .. }, _))
        ),
        "the memory of the output limit and of the header is enough"
    );
    decoder.reset();
    let (other, other_end) = run(&mut decoder, file, 7, 1);
    assert_eq!(other_end, end, "a session of 1-byte outputs ends as one call does");
    assert!(other == out, "a session of 1-byte outputs gives the bytes of one call");
});
