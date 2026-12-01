//! The DEFLATE rivals of C301 and C309. Each row measures one rival in one cell of the compression measurement
//! profile.
//! Before any timing, each decoder decodes the stream of each encoder back to its input.
//! Each decode row checks its output against the input, and libdeflate decodes the output of each encode row.

mod codecs;
#[path = "../common/mod.rs"]
mod common;

use std::{fs, path::Path, sync::LazyLock};

use codecs::{
    Decode, Encode, LibdeflateDecode, LibdeflateEncode, MinizDecode, MinizEncode, MinizSession, RscodecDecode,
    RscodecEncode, RscodecSession, Session, SiroccoEncode, SiroccoSession, ZenflateDecode, ZenflateEncode,
    ZenflateSession, ZlibRsDecode, ZlibRsEncode, ZuneDecode,
};
use common::Group;
use criterion::{Criterion, Throughput};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Raw,
    Zlib,
    Gzip,
}

impl Format {
    const ALL: [Self; 3] = [Self::Raw, Self::Zlib, Self::Gzip];

    const fn label(self) -> &'static str {
        match self {
            Self::Raw => "deflate",
            Self::Zlib => "zlib",
            Self::Gzip => "gzip",
        }
    }
}

/// The encode levels of N611, on the scale of zlib.
const LEVELS: [u8; 3] = [1, 6, 9];
/// The level of the streams in the cross-decode check.
const CHECK_LEVEL: u8 = 6;
/// Each input is the first bytes of one corpus file. A file shorter than a cut gives no input of that cut.
const CUTS: [usize; 4] = [512, 4096, 65536, 1 << 20];
/// The input of each session call.
const PIECE_BYTES: usize = 4096;
/// The output window of each session call.
const WINDOW_BYTES: usize = 4096;
/// zenflate stores up to 32 bytes past the decoded end, within the output.
const MARGIN: usize = 64;
/// The distinct input that a rotating cell cycles through, in chunks of its cut. One repeated input lets the
/// branch predictor learn it, and a server never encodes or decodes one body twice in a row. A single input of
/// 1 MiB was too long to learn, so a cell has at least two chunks.
const ROTATION_BYTES: usize = 1 << 20;

const SILESIA: [&str; 12] = [
    "dickens", "mozilla", "mr", "nci", "ooffice", "osdb", "reymont", "samba", "sao", "webster", "x-ray", "xml",
];
const JSON: [&str; 3] = ["twitter", "citm_catalog", "canada"];

struct Input {
    label: String,
    bytes: Vec<u8>,
}

/// Each corpus file and its name.
static FILES: LazyLock<Vec<(&str, Vec<u8>)>> = LazyLock::new(|| {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/data/fetched");
    let silesia = SILESIA.map(|name| (name, data.join("silesia").join(name)));
    let json = JSON.map(|name| (name, data.join(format!("{name}.json"))));
    silesia
        .into_iter()
        .chain(json)
        .map(|(name, path)| {
            (
                name,
                fs::read(path).expect("fetch the corpora of benches/data/README.md first"),
            )
        })
        .collect()
});

static INPUTS: LazyLock<Vec<Input>> = LazyLock::new(|| {
    FILES
        .iter()
        .flat_map(|(name, bytes)| {
            CUTS.into_iter()
                .filter(|&cut| cut <= bytes.len())
                .map(move |cut| Input {
                    label: format!("{name}-{cut}"),
                    bytes: bytes[..cut].to_vec(),
                })
        })
        .collect()
});

/// One rotating cell: consecutive chunks of one file and the stream that zlib-rs writes for each.
struct Rotation {
    format: Format,
    level: u8,
    label: String,
    cut: usize,
    chunks: Vec<(&'static [u8], Vec<u8>)>,
}

static ROTATIONS: LazyLock<Vec<Rotation>> = LazyLock::new(|| {
    let mut rotations = Vec::new();
    for format in Format::ALL {
        for (name, bytes) in FILES.iter() {
            for cut in CUTS {
                let count = (ROTATION_BYTES / cut).max(2).min(bytes.len() / cut);
                if count < 2 {
                    continue;
                }
                for level in LEVELS {
                    let chunks = bytes
                        .chunks_exact(cut)
                        .take(count)
                        .map(|chunk| {
                            let (_, stream) =
                                encoded::<ZlibRsEncode>(format, level, chunk).expect("zlib-rs writes each format");
                            (chunk, stream)
                        })
                        .collect();
                    rotations.push(Rotation {
                        format,
                        level,
                        label: format!("{name}-{cut}-{level}"),
                        cut,
                        chunks,
                    });
                }
            }
        }
    }
    rotations
});

/// One decode cell: the stream that zlib-rs writes, as an HTTP server based on zlib does.
struct Case {
    format: Format,
    label: String,
    input: &'static [u8],
    stream: Vec<u8>,
}

static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let mut cases = Vec::new();
    for format in Format::ALL {
        for input in INPUTS.iter() {
            for level in LEVELS {
                let (_, stream) =
                    encoded::<ZlibRsEncode>(format, level, &input.bytes).expect("zlib-rs writes each format");
                let label = format!("{}-{level}", input.label);
                cases.push(Case {
                    format,
                    label,
                    input: &input.bytes,
                    stream,
                });
            }
        }
    }
    cases
});

/// Stored blocks add 5 bytes for each 65,535 input bytes, and a wrapper adds at most 18 bytes.
const fn bound(len: usize) -> usize {
    len + len / 8 + 1024
}

fn encoded<E: Encode>(format: Format, level: u8, input: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; bound(input.len())];
    let len = E::new(format, level)?.encode(input, &mut out);
    out.truncate(len);
    Some((E::NAME, out))
}

fn decoded<D: Decode>(format: Format, stream: &[u8], len: usize) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; len + MARGIN];
    Some((D::NAME, D::new(format)?.decode(stream, &mut out).to_vec()))
}

/// Runs one session and copies each drained part to `out`. Returns the length of the output.
fn drive<S: Session>(session: &mut S, input: &[u8], window: &mut [u8], out: &mut [u8]) -> usize {
    let mut len = 0;
    session.run(input, window, &mut |part| {
        out[len..len + part.len()].copy_from_slice(part);
        len += part.len();
    });
    len
}

fn session_encoded<S: Session>(format: Format, level: u8, input: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; bound(input.len())];
    let len = drive(&mut S::new(format, level)?, input, &mut [0; WINDOW_BYTES], &mut out);
    out.truncate(len);
    Some((S::NAME, out))
}

fn session_decoded<S: Session>(format: Format, stream: &[u8], len: usize) -> Option<(&'static str, Vec<u8>)> {
    let mut out = vec![0; len];
    let len = drive(
        &mut S::new(format, CHECK_LEVEL)?,
        stream,
        &mut [0; WINDOW_BYTES],
        &mut out,
    );
    out.truncate(len);
    Some((S::NAME, out))
}

type Encoder = fn(Format, u8, &[u8]) -> Option<(&'static str, Vec<u8>)>;
type Decoder = fn(Format, &[u8], usize) -> Option<(&'static str, Vec<u8>)>;

const ENCODERS: [Encoder; 10] = [
    encoded::<RscodecEncode>,
    encoded::<SiroccoEncode>,
    encoded::<ZenflateEncode>,
    encoded::<ZlibRsEncode>,
    encoded::<MinizEncode>,
    encoded::<LibdeflateEncode>,
    session_encoded::<RscodecEncode>,
    session_encoded::<SiroccoSession>,
    session_encoded::<ZlibRsEncode>,
    session_encoded::<MinizEncode>,
];

const DECODERS: [Decoder; 10] = [
    decoded::<RscodecDecode>,
    session_decoded::<RscodecSession>,
    decoded::<ZenflateDecode>,
    decoded::<ZuneDecode>,
    decoded::<ZlibRsDecode>,
    decoded::<MinizDecode>,
    decoded::<LibdeflateDecode>,
    session_decoded::<ZenflateSession>,
    session_decoded::<ZlibRsDecode>,
    session_decoded::<MinizSession>,
];

/// Each decoder decodes the stream of each encoder back to its input. A wrong adapter fails here before it is timed.
fn cross_check() {
    for input in INPUTS.iter() {
        for format in Format::ALL {
            for encoder in ENCODERS {
                let Some((encoder, stream)) = encoder(format, CHECK_LEVEL, &input.bytes) else {
                    continue;
                };
                for decoder in DECODERS {
                    let Some((decoder, output)) = decoder(format, &stream, input.bytes.len()) else {
                        continue;
                    };
                    assert!(
                        output == input.bytes,
                        "{decoder} gives other bytes for the {} stream of {encoder} on {}",
                        format.label(),
                        input.label,
                    );
                }
            }
        }
    }
}

#[expect(
    clippy::print_stdout,
    reason = "a benchmark binary reports the stream size of each encode row on standard output, beside Criterion"
)]
fn report_size(group: &str, codec: &str, input: &str, len: usize) {
    println!("size {group}/{codec}/{input} bytes={len}");
}

/// libdeflate is the oracle of each encode row. It is independent of each pure-Rust rival.
fn check_stream(format: Format, stream: &[u8], input: &[u8]) {
    let (_, output) = decoded::<LibdeflateDecode>(format, stream, input.len()).expect("libdeflate reads each format");
    assert!(output == input, "libdeflate decodes the stream to its input");
}

fn encode_row<E: Encode>(group: &mut Group<'_>, name: &str, format: Format, level: u8, input: &'static Input) {
    let Some(encoder) = E::new(format, level) else { return };
    let label = format!("{}-{level}", input.label);
    let check_label = label.clone();
    let group_name = name.to_owned();
    group.row(
        E::NAME,
        &label,
        (encoder, vec![0; bound(input.bytes.len())]),
        |(encoder, out)| encoder.encode(&input.bytes, out),
        move |len, (_, out)| {
            check_stream(format, &out[..len], &input.bytes);
            report_size(&group_name, E::NAME, &check_label, len);
        },
    );
}

fn decode_row<D: Decode>(group: &mut Group<'_>, case: &'static Case) {
    let Some(decoder) = D::new(case.format) else { return };
    group.row(
        D::NAME,
        &case.label,
        (decoder, vec![0; case.input.len() + MARGIN]),
        |(decoder, out)| decoder.decode(&case.stream, out).len(),
        |len, (decoder, out)| {
            assert_eq!(len, case.input.len(), "the decoded length is the input length");
            assert!(
                decoder.decode(&case.stream, out) == case.input,
                "the stream decodes to its input"
            );
        },
    );
}

fn session_decode_row<S: Session>(group: &mut Group<'_>, case: &'static Case) {
    let Some(session) = S::new(case.format, CHECK_LEVEL) else {
        return;
    };
    let state = (session, [0; WINDOW_BYTES], vec![0; case.input.len()]);
    group.row(
        S::NAME,
        &case.label,
        state,
        |(session, window, out)| drive(session, &case.stream, window, out),
        |len, (_, _, out)| assert!(out[..len] == *case.input, "the session decodes the stream to its input"),
    );
}

fn session_encode_row<S: Session>(group: &mut Group<'_>, name: &str, format: Format, level: u8, input: &'static Input) {
    let Some(session) = S::new(format, level) else { return };
    let label = format!("{}-{level}", input.label);
    let check_label = label.clone();
    let group_name = name.to_owned();
    let state = (session, [0; WINDOW_BYTES], vec![0; bound(input.bytes.len())]);
    group.row(
        S::NAME,
        &label,
        state,
        |(session, window, out)| drive(session, &input.bytes, window, out),
        move |len, (_, _, out)| {
            check_stream(format, &out[..len], &input.bytes);
            report_size(&group_name, S::NAME, &check_label, len);
        },
    );
}

fn throughput(len: usize) -> Throughput {
    Throughput::Bytes(u64::try_from(len).expect("a length fits u64"))
}

fn encode(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-encode", format.label());
        let mut group = Group::new(criterion, &name);
        for input in INPUTS.iter() {
            group.throughput(throughput(input.bytes.len()));
            for level in LEVELS {
                encode_row::<RscodecEncode>(&mut group, &name, format, level, input);
                encode_row::<SiroccoEncode>(&mut group, &name, format, level, input);
                encode_row::<ZenflateEncode>(&mut group, &name, format, level, input);
                encode_row::<ZlibRsEncode>(&mut group, &name, format, level, input);
                encode_row::<MinizEncode>(&mut group, &name, format, level, input);
                encode_row::<LibdeflateEncode>(&mut group, &name, format, level, input);
            }
        }
    }
}

/// Decodes the next chunk of the rotation in each iteration. The check decodes each chunk once.
fn decode_rotation_row<D: Decode>(group: &mut Group<'_>, rotation: &'static Rotation) {
    let Some(decoder) = D::new(rotation.format) else { return };
    group.row(
        D::NAME,
        &rotation.label,
        (decoder, vec![0; rotation.cut + MARGIN], 0),
        |(decoder, out, next)| {
            let (_, stream) = &rotation.chunks[*next];
            *next += 1;
            if *next == rotation.chunks.len() {
                *next = 0;
            }
            decoder.decode(stream, out).len()
        },
        |_, (decoder, out, _)| {
            for (chunk, stream) in &rotation.chunks {
                assert!(
                    decoder.decode(stream, out) == *chunk,
                    "each stream of the rotation decodes to its chunk"
                );
            }
        },
    );
}

/// Encodes the next chunk of the rotation in each iteration. The check encodes each chunk once, libdeflate
/// decodes each stream, and the reported size is the sum of the streams.
fn encode_rotation_row<E: Encode>(group: &mut Group<'_>, name: &str, rotation: &'static Rotation) {
    let Some(encoder) = E::new(rotation.format, rotation.level) else {
        return;
    };
    let group_name = name.to_owned();
    group.row(
        E::NAME,
        &rotation.label,
        (encoder, vec![0; bound(rotation.cut)], 0),
        |(encoder, out, next)| {
            let (chunk, _) = rotation.chunks[*next];
            *next += 1;
            if *next == rotation.chunks.len() {
                *next = 0;
            }
            encoder.encode(chunk, out)
        },
        move |_, (encoder, out, _)| {
            let mut total = 0;
            for &(chunk, _) in &rotation.chunks {
                let len = encoder.encode(chunk, out);
                check_stream(rotation.format, &out[..len], chunk);
                total += len;
            }
            report_size(&group_name, E::NAME, &rotation.label, total);
        },
    );
}

fn session_encode_rotation_row<S: Session>(group: &mut Group<'_>, name: &str, rotation: &'static Rotation) {
    let Some(session) = S::new(rotation.format, rotation.level) else {
        return;
    };
    let group_name = name.to_owned();
    let state = (session, [0; WINDOW_BYTES], vec![0; bound(rotation.cut)], 0);
    group.row(
        S::NAME,
        &rotation.label,
        state,
        |(session, window, out, next)| {
            let (chunk, _) = rotation.chunks[*next];
            *next += 1;
            if *next == rotation.chunks.len() {
                *next = 0;
            }
            drive(session, chunk, window, out)
        },
        move |_, (session, window, out, _)| {
            let mut total = 0;
            for &(chunk, _) in &rotation.chunks {
                let len = drive(session, chunk, window, out);
                check_stream(rotation.format, &out[..len], chunk);
                total += len;
            }
            report_size(&group_name, S::NAME, &rotation.label, total);
        },
    );
}

fn session_decode_rotation_row<S: Session>(group: &mut Group<'_>, rotation: &'static Rotation) {
    let Some(session) = S::new(rotation.format, CHECK_LEVEL) else {
        return;
    };
    let state = (session, [0; WINDOW_BYTES], vec![0; rotation.cut], 0);
    group.row(
        S::NAME,
        &rotation.label,
        state,
        |(session, window, out, next)| {
            let (_, stream) = &rotation.chunks[*next];
            *next += 1;
            if *next == rotation.chunks.len() {
                *next = 0;
            }
            drive(session, stream, window, out)
        },
        |_, (session, window, out, _)| {
            for (chunk, stream) in &rotation.chunks {
                let len = drive(session, stream, window, out);
                assert!(
                    out[..len] == **chunk,
                    "each stream of the rotation decodes to its chunk"
                );
            }
        },
    );
}

fn decode(criterion: &mut Criterion) {
    for format in Format::ALL {
        let mut group = Group::new(criterion, &format!("{}-decode", format.label()));
        for case in CASES.iter().filter(|case| case.format == format) {
            group.throughput(throughput(case.input.len()));
            decode_row::<RscodecDecode>(&mut group, case);
            decode_row::<ZenflateDecode>(&mut group, case);
            decode_row::<ZuneDecode>(&mut group, case);
            decode_row::<ZlibRsDecode>(&mut group, case);
            decode_row::<MinizDecode>(&mut group, case);
            decode_row::<LibdeflateDecode>(&mut group, case);
        }
    }
}

fn decode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let mut group = Group::new(criterion, &format!("{}-decode-rotation", format.label()));
        for rotation in ROTATIONS.iter().filter(|rotation| rotation.format == format) {
            group.throughput(throughput(rotation.cut));
            decode_rotation_row::<RscodecDecode>(&mut group, rotation);
            decode_rotation_row::<ZenflateDecode>(&mut group, rotation);
            decode_rotation_row::<ZuneDecode>(&mut group, rotation);
            decode_rotation_row::<ZlibRsDecode>(&mut group, rotation);
            decode_rotation_row::<MinizDecode>(&mut group, rotation);
            decode_rotation_row::<LibdeflateDecode>(&mut group, rotation);
        }
    }
}

fn session_decode(criterion: &mut Criterion) {
    for format in Format::ALL {
        let mut group = Group::new(criterion, &format!("{}-session-decode", format.label()));
        for case in CASES.iter().filter(|case| case.format == format) {
            group.throughput(throughput(case.input.len()));
            session_decode_row::<RscodecSession>(&mut group, case);
            session_decode_row::<ZenflateSession>(&mut group, case);
            session_decode_row::<ZlibRsDecode>(&mut group, case);
            session_decode_row::<MinizSession>(&mut group, case);
        }
    }
}

fn session_decode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let mut group = Group::new(criterion, &format!("{}-session-decode-rotation", format.label()));
        for rotation in ROTATIONS.iter().filter(|rotation| rotation.format == format) {
            group.throughput(throughput(rotation.cut));
            session_decode_rotation_row::<RscodecSession>(&mut group, rotation);
            session_decode_rotation_row::<ZenflateSession>(&mut group, rotation);
            session_decode_rotation_row::<ZlibRsDecode>(&mut group, rotation);
            session_decode_rotation_row::<MinizSession>(&mut group, rotation);
        }
    }
}

fn encode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-encode-rotation", format.label());
        let mut group = Group::new(criterion, &name);
        for rotation in ROTATIONS.iter().filter(|rotation| rotation.format == format) {
            group.throughput(throughput(rotation.cut));
            encode_rotation_row::<RscodecEncode>(&mut group, &name, rotation);
            encode_rotation_row::<SiroccoEncode>(&mut group, &name, rotation);
            encode_rotation_row::<ZenflateEncode>(&mut group, &name, rotation);
            encode_rotation_row::<ZlibRsEncode>(&mut group, &name, rotation);
            encode_rotation_row::<MinizEncode>(&mut group, &name, rotation);
            encode_rotation_row::<LibdeflateEncode>(&mut group, &name, rotation);
        }
    }
}

fn session_encode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-session-encode-rotation", format.label());
        let mut group = Group::new(criterion, &name);
        for rotation in ROTATIONS.iter().filter(|rotation| rotation.format == format) {
            group.throughput(throughput(rotation.cut));
            session_encode_rotation_row::<RscodecEncode>(&mut group, &name, rotation);
            session_encode_rotation_row::<SiroccoSession>(&mut group, &name, rotation);
            session_encode_rotation_row::<ZlibRsEncode>(&mut group, &name, rotation);
            session_encode_rotation_row::<MinizEncode>(&mut group, &name, rotation);
        }
    }
}

fn session_encode(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-session-encode", format.label());
        let mut group = Group::new(criterion, &name);
        for input in INPUTS.iter() {
            group.throughput(throughput(input.bytes.len()));
            for level in LEVELS {
                session_encode_row::<RscodecEncode>(&mut group, &name, format, level, input);
                session_encode_row::<SiroccoSession>(&mut group, &name, format, level, input);
                session_encode_row::<ZlibRsEncode>(&mut group, &name, format, level, input);
                session_encode_row::<MinizEncode>(&mut group, &name, format, level, input);
            }
        }
    }
}

pub(super) fn main() {
    cross_check();
    common::run(&[
        encode,
        decode,
        decode_rotation,
        session_decode,
        session_decode_rotation,
        session_encode,
        encode_rotation,
        session_encode_rotation,
    ]);
}
