//! The Brotli rivals of C305. Each row measures one rival in one cell of the compression measurement profile.
//! Before any timing, each decoder decodes the stream of each encoder back to its input.
//! Each decode row checks its output against the input, and Google's decoder decodes the output of each encode row.
//! A cell writes its streams when its first row runs, so a filtered run writes only the streams that it times.

mod codecs;
#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;
mod once;

use std::sync::{LazyLock, OnceLock};

use codecs::{
    BurliDecode, BurliDecodeCold, BurliEncode, BurliEncodeCold, BurliPush, BurliSession, Decode, Encode, GoogleDecode,
    GoogleEncode, MbrotliDecode, MbrotliDecodeCold, MbrotliEncode, MbrotliEncodeCold, RscodecDecode, RscodecEncode,
    RscodecSession, Session,
};
use common::Group;
use corpus::{Aligned, CHUNKS, Chunks, INPUTS};
use criterion::{Criterion, Throughput};

/// The qualities of the decode cells.
const DECODE_QUALITIES: [u8; 5] = [0, 2, 5, 8, 11];
/// The windows of the decode cells, in bits. A window of 22 bits holds each input of at most 1 MiB, so the window
/// changes only the stream header and the history that a decoder sets up.
const WINDOWS: [u8; 2] = [22, 24];
/// The encode qualities of N614 (the user, 2026-12-02).
const ENCODE_QUALITIES: [u8; 3] = [4, 5, 6];
/// The warm rivals also run at every supported quality outside the N614 profile.
/// For example, a higher quality can be the first to write as few bytes as rscodec.
const OTHER_QUALITIES: [u8; 9] = [0, 1, 2, 3, 7, 8, 9, 10, 11];
/// The window of the encode cells: the default of Google's encoder.
const ENCODE_WINDOW: u8 = 22;
/// The input of each session call.
const PIECE_BYTES: usize = 4096;
/// The output buffer of each session call.
const BUFFER_BYTES: usize = 4096;
/// The largest input of the cross-check. With the 1 MiB inputs, the cross-check took 255 s on M1 Pro, and without
/// them at most 22 s. The row checks decode each 1 MiB stream that a row times.
const CHECK_BYTES_MAX: usize = 65536;

/// Google's bound adds 4 bytes for each 16 KiB of input and 6 bytes for the stream. This bound holds it with a
/// wide margin.
const fn bound(len: usize) -> usize {
    len + len / 8 + 1024
}

/// The stream of `mbrotli`, which writes Google's bytes, as an HTTP server that uses Google's library does.
fn stream(input: &[u8], quality: u8, window: u8) -> Aligned {
    encoded::<MbrotliEncode>(input, quality, window)
        .map(|(_, stream)| Aligned::new(&stream))
        .expect("mbrotli encodes each quality")
}

/// One decode cell: one input, decoded from the same stream in each iteration.
struct Case {
    label: String,
    input: &'static [u8],
    quality: u8,
    window: u8,
    stream: OnceLock<Aligned>,
}

impl Case {
    fn stream(&self) -> &[u8] {
        self.stream
            .get_or_init(|| stream(self.input, self.quality, self.window))
    }
}

static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let mut cases = Vec::new();
    for input in INPUTS.iter() {
        for quality in DECODE_QUALITIES {
            for window in WINDOWS {
                cases.push(Case {
                    label: format!("{}-q{quality}-w{window}", input.label),
                    input: input.bytes,
                    quality,
                    window,
                    stream: OnceLock::new(),
                });
            }
        }
    }
    cases
});

/// One rotating decode cell: the chunks of one file, and the stream of each chunk at one quality and window.
struct Rotation {
    label: String,
    chunks: &'static Chunks,
    quality: u8,
    window: u8,
    streams: OnceLock<Vec<Aligned>>,
}

impl Rotation {
    /// The stream of each chunk.
    fn streams(&self) -> &[Aligned] {
        self.streams.get_or_init(|| {
            self.chunks
                .chunks
                .iter()
                .map(|chunk| stream(chunk, self.quality, self.window))
                .collect()
        })
    }

    fn pairs(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.chunks
            .chunks
            .iter()
            .copied()
            .zip(self.streams().iter().map(AsRef::as_ref))
    }
}

static ROTATIONS: LazyLock<Vec<Rotation>> = LazyLock::new(|| {
    let mut rotations = Vec::new();
    for chunks in CHUNKS.iter() {
        for quality in DECODE_QUALITIES {
            for window in WINDOWS {
                rotations.push(Rotation {
                    label: format!("{}-q{quality}-w{window}", chunks.label),
                    chunks,
                    quality,
                    window,
                    streams: OnceLock::new(),
                });
            }
        }
    }
    rotations
});

fn encoded<E: Encode>(input: &[u8], quality: u8, window: u8) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; bound(input.len())];
    let len = E::new(quality, window)?.encode(input, &mut out);
    out.truncate(len);
    Some((E::NAME, out))
}

fn decoded<D: Decode>(stream: &[u8], len: usize) -> (&'static str, Vec<u8>) {
    let mut out = vec![0; len];
    let len = D::new().decode(stream, &mut out);
    out.truncate(len);
    (D::NAME, out)
}

/// Runs one session and copies each drained part to `out`. Returns the length of the output.
fn drive<S: Session>(session: &mut S, input: &[u8], buffer: &mut [u8], out: &mut [u8]) -> usize {
    let mut len = 0;
    session.run(input, buffer, &mut |part| {
        out[len..len + part.len()].copy_from_slice(part);
        len += part.len();
    });
    len
}

fn session_encoded<S: Session>(input: &[u8], quality: u8, window: u8) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; bound(input.len())];
    let len = drive(&mut S::new(quality, window)?, input, &mut [0; BUFFER_BYTES], &mut out);
    out.truncate(len);
    Some((S::NAME, out))
}

fn session_decoded<S: Session>(stream: &[u8], len: usize) -> (&'static str, Vec<u8>) {
    let mut out = vec![0; len];
    let session = &mut S::new(0, 0).expect("each decoder session starts");
    let len = drive(session, stream, &mut [0; BUFFER_BYTES], &mut out);
    out.truncate(len);
    (S::NAME, out)
}

type Encoder = fn(&[u8], u8, u8) -> Option<(&'static str, Vec<u8>)>;
type Decoder = fn(&[u8], usize) -> (&'static str, Vec<u8>);

const ENCODERS: [Encoder; 8] = [
    encoded::<RscodecEncode>,
    encoded::<MbrotliEncode>,
    encoded::<BurliEncode>,
    encoded::<GoogleEncode>,
    session_encoded::<RscodecEncode>,
    session_encoded::<MbrotliEncode>,
    session_encoded::<BurliSession>,
    session_encoded::<GoogleEncode>,
];

const DECODERS: [Decoder; 8] = [
    decoded::<MbrotliDecode>,
    decoded::<BurliDecode>,
    decoded::<GoogleDecode>,
    decoded::<RscodecDecode>,
    session_decoded::<MbrotliDecode>,
    session_decoded::<BurliPush>,
    session_decoded::<GoogleDecode>,
    session_decoded::<RscodecSession>,
];

/// Each decoder decodes the stream of each encoder back to its input, at each quality of a cell and each window,
/// for each input of at most [`CHECK_BYTES_MAX`]. A wrong adapter fails here before it is timed.
fn cross_check() {
    let mut qualities = [DECODE_QUALITIES.as_slice(), ENCODE_QUALITIES.as_slice()].concat();
    qualities.sort_unstable();
    qualities.dedup();
    for input in INPUTS.iter().filter(|input| input.bytes.len() <= CHECK_BYTES_MAX) {
        for &quality in &qualities {
            for window in WINDOWS {
                for encoder in ENCODERS {
                    let Some((encoder, stream)) = encoder(input.bytes, quality, window) else {
                        continue;
                    };
                    for decoder in DECODERS {
                        let (decoder, output) = decoder(&stream, input.bytes.len());
                        assert!(
                            output == input.bytes,
                            "{decoder} gives other bytes for the stream of {encoder} on {}-q{quality}-w{window}",
                            input.label,
                        );
                    }
                }
            }
        }
    }
}

#[expect(
    clippy::print_stdout,
    reason = "a benchmark binary reports the stream size of each encode row on standard output, beside Criterion"
)]
fn report_size(group: &str, codec: &str, label: &str, len: usize) {
    println!("size {group}/{codec}/{label} bytes={len}");
}

/// Google's decoder is the oracle of each encode row. It is independent of each pure-Rust rival.
fn check_stream(stream: &[u8], input: &[u8]) {
    let (_, output) = decoded::<GoogleDecode>(stream, input.len());
    assert!(output == input, "Google's decoder decodes the stream to its input");
}

fn throughput(len: usize) -> Throughput {
    Throughput::Bytes(u64::try_from(len).expect("a length fits u64"))
}

/// The index of the next chunk of a rotation of `count` chunks.
fn advance(next: &mut usize, count: usize) -> usize {
    let index = *next;
    *next = if index + 1 == count { 0 } else { index + 1 };
    index
}

fn decode_row<D: Decode>(group: &mut Group<'_>, case: &'static Case) {
    group.row(
        D::NAME,
        &case.label,
        (D::new(), Aligned::zeroed(case.input.len())),
        |(decoder, out)| decoder.decode(case.stream(), out),
        |len, (_, out)| assert!(out[..len] == *case.input, "the stream decodes to its input"),
    );
}

/// Decodes the next chunk of the rotation in each iteration. The check decodes each chunk once.
fn decode_rotation_row<D: Decode>(group: &mut Group<'_>, rotation: &'static Rotation) {
    group.row(
        D::NAME,
        &rotation.label,
        (D::new(), Aligned::zeroed(rotation.chunks.cut), 0),
        |(decoder, out, next)| {
            let index = advance(next, rotation.chunks.chunks.len());
            decoder.decode(&rotation.streams()[index], out)
        },
        |_, (decoder, out, _)| {
            for (chunk, stream) in rotation.pairs() {
                let len = decoder.decode(stream, out);
                assert!(out[..len] == *chunk, "each stream of the rotation decodes to its chunk");
            }
        },
    );
}

fn session_decode_rotation_row<S: Session>(group: &mut Group<'_>, rotation: &'static Rotation) {
    let session = S::new(0, 0).expect("each decoder session starts");
    let state = (
        session,
        Aligned::zeroed(BUFFER_BYTES),
        Aligned::zeroed(rotation.chunks.cut),
        0,
    );
    group.row(
        S::NAME,
        &rotation.label,
        state,
        |(session, buffer, out, next)| {
            let index = advance(next, rotation.chunks.chunks.len());
            drive(session, &rotation.streams()[index], buffer, out)
        },
        |_, (session, buffer, out, _)| {
            for (chunk, stream) in rotation.pairs() {
                let len = drive(session, stream, buffer, out);
                assert!(out[..len] == *chunk, "each stream of the rotation decodes to its chunk");
            }
        },
    );
}

/// Encodes the next chunk of the cell in each iteration. The check encodes each chunk again, has Google's decoder
/// decode each stream, and prints the sum of the stream sizes.
fn encode_rotation_row<E: Encode>(group: &mut Group<'_>, name: &'static str, chunks: &'static Chunks, quality: u8) {
    let Some(encoder) = E::new(quality, ENCODE_WINDOW) else {
        return;
    };
    let label = format!("{}-q{quality}", chunks.label);
    let check_label = label.clone();
    group.row(
        E::NAME,
        &label,
        (encoder, Aligned::zeroed(bound(chunks.cut)), 0),
        |(encoder, out, next)| encoder.encode(chunks.chunks[advance(next, chunks.chunks.len())], out),
        move |_, (encoder, out, _)| {
            let mut total = 0;
            for chunk in &chunks.chunks {
                let len = encoder.encode(chunk, out);
                check_stream(&out[..len], chunk);
                total += len;
            }
            report_size(name, E::NAME, &check_label, total);
        },
    );
}

fn session_encode_rotation_row<S: Session>(
    group: &mut Group<'_>,
    name: &'static str,
    chunks: &'static Chunks,
    quality: u8,
) {
    let Some(session) = S::new(quality, ENCODE_WINDOW) else {
        return;
    };
    let label = format!("{}-q{quality}", chunks.label);
    let check_label = label.clone();
    let state = (
        session,
        Aligned::zeroed(BUFFER_BYTES),
        Aligned::zeroed(bound(chunks.cut)),
        0,
    );
    group.row(
        S::NAME,
        &label,
        state,
        |(session, buffer, out, next)| drive(session, chunks.chunks[advance(next, chunks.chunks.len())], buffer, out),
        move |_, (session, buffer, out, _)| {
            let mut total = 0;
            for chunk in &chunks.chunks {
                let len = drive(session, chunk, buffer, out);
                check_stream(&out[..len], chunk);
                total += len;
            }
            report_size(name, S::NAME, &check_label, total);
        },
    );
}

/// One repeated stream for each cell, for comparison with the rotation rows.
fn decode(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "brotli-decode");
    for case in CASES.iter() {
        group.throughput(throughput(case.input.len()));
        decode_row::<RscodecDecode>(&mut group, case);
        decode_row::<MbrotliDecode>(&mut group, case);
        decode_row::<BurliDecode>(&mut group, case);
        decode_row::<GoogleDecode>(&mut group, case);
    }
}

fn decode_rotation(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "brotli-decode-rotation");
    for rotation in ROTATIONS.iter() {
        group.throughput(throughput(rotation.chunks.cut));
        decode_rotation_row::<RscodecDecode>(&mut group, rotation);
        decode_rotation_row::<MbrotliDecode>(&mut group, rotation);
        decode_rotation_row::<MbrotliDecodeCold>(&mut group, rotation);
        decode_rotation_row::<BurliDecode>(&mut group, rotation);
        decode_rotation_row::<BurliDecodeCold>(&mut group, rotation);
        decode_rotation_row::<GoogleDecode>(&mut group, rotation);
    }
}

fn session_decode_rotation(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "brotli-session-decode-rotation");
    for rotation in ROTATIONS.iter() {
        group.throughput(throughput(rotation.chunks.cut));
        session_decode_rotation_row::<RscodecSession>(&mut group, rotation);
        session_decode_rotation_row::<MbrotliDecode>(&mut group, rotation);
        session_decode_rotation_row::<BurliPush>(&mut group, rotation);
        session_decode_rotation_row::<GoogleDecode>(&mut group, rotation);
    }
}

fn encode_rotation(criterion: &mut Criterion) {
    const NAME: &str = "brotli-encode-rotation";
    let mut group = Group::new(criterion, NAME);
    for chunks in CHUNKS.iter() {
        group.throughput(throughput(chunks.cut));
        for quality in ENCODE_QUALITIES {
            encode_rotation_row::<RscodecEncode>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<MbrotliEncode>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<MbrotliEncodeCold>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<BurliEncode>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<BurliEncodeCold>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<GoogleEncode>(&mut group, NAME, chunks, quality);
        }
        for quality in OTHER_QUALITIES {
            encode_rotation_row::<MbrotliEncode>(&mut group, NAME, chunks, quality);
            encode_rotation_row::<BurliEncode>(&mut group, NAME, chunks, quality);
        }
    }
}

fn session_encode_rotation(criterion: &mut Criterion) {
    const NAME: &str = "brotli-session-encode-rotation";
    let mut group = Group::new(criterion, NAME);
    for chunks in CHUNKS.iter() {
        group.throughput(throughput(chunks.cut));
        for quality in ENCODE_QUALITIES {
            session_encode_rotation_row::<RscodecEncode>(&mut group, NAME, chunks, quality);
            session_encode_rotation_row::<MbrotliEncode>(&mut group, NAME, chunks, quality);
            session_encode_rotation_row::<BurliSession>(&mut group, NAME, chunks, quality);
            session_encode_rotation_row::<GoogleEncode>(&mut group, NAME, chunks, quality);
        }
        for quality in OTHER_QUALITIES {
            session_encode_rotation_row::<MbrotliEncode>(&mut group, NAME, chunks, quality);
            session_encode_rotation_row::<BurliSession>(&mut group, NAME, chunks, quality);
        }
    }
}

pub(super) fn main() -> Result<(), Box<dyn core::error::Error>> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.last().is_some_and(|arg| arg == "--bench") {
        args.pop();
    }
    if let Some((action, args)) = args.split_first()
        && action == "--once"
    {
        if let [_, _, _, _, _, tail @ ..] = args
            && let Some(first) = tail.iter().position(|arg| arg == "--vs")
        {
            let (row, comparisons) = args.split_at(5 + first);
            let (comparisons, trailing) = comparisons.as_chunks::<3>();
            if !trailing.is_empty() || comparisons.iter().any(|[flag, _, _]| flag != "--vs") {
                return Err(once::USAGE.into());
            }
            let mut row = row.to_vec();
            let mut comparisons = comparisons.iter();
            loop {
                once::run(&row)?;
                let Some([_, codec, quality]) = comparisons.next() else {
                    break;
                };
                row[1].clone_from(codec);
                row[2].clone_from(quality);
            }
            return Ok(());
        }
        return once::run(args);
    }
    if args.is_empty() {
        return Err(once::USAGE.into());
    }
    if !args.iter().any(|arg| arg == "--help" || arg == "-h" || arg == "--list") {
        cross_check();
    }
    common::run(&[
        decode,
        decode_rotation,
        session_decode_rotation,
        encode_rotation,
        session_encode_rotation,
    ]);
    Ok(())
}
