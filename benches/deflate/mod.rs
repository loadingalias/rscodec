//! The DEFLATE rivals of C301 and C309. Each row measures one rival in one cell of the compression measurement
//! profile.
//! Before any timing, each decoder decodes the stream of each encoder back to its input.
//! Each decode row checks its output against the input, and libdeflate decodes the output of each encode row.

mod codecs;
#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;
mod once;

use core::ops::RangeInclusive;
use std::sync::LazyLock;

use codecs::{
    Decode, Encode, LibdeflateDecode, LibdeflateEncode, MinizDecode, MinizEncode, MinizSession, RscodecDecode,
    RscodecEncode, RscodecSession, Session, SiroccoDecode, SiroccoDecodeSession, SiroccoEncode, SiroccoSession,
    ZenflateDecode, ZenflateEffort, ZenflateEncode, ZenflateSession, ZlibRsDecode, ZlibRsEncode, ZuneDecode,
};
use common::Group;
use corpus::{Aligned, CHUNKS, INPUTS, Input};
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
/// The highest effort of zenflate that the gate scans. Higher efforts run its Zopfli parser.
const ZENFLATE_EFFORT_MAX: u8 = 30;
/// The level of the streams in the cross-decode check.
const CHECK_LEVEL: u8 = 6;
/// The input of each session call.
const PIECE_BYTES: usize = 4096;
/// The output window of each session call.
const WINDOW_BYTES: usize = 4096;
/// zenflate stores up to 32 bytes past the decoded end, within the output.
const MARGIN: usize = 64;

// Criterion filters rows after setup. Select the inputs before building streams or scanning encoder levels.
static BATCH: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("RSCODEC_DEFLATE_BATCH").ok());

fn selected(label: &str) -> bool {
    BATCH
        .as_deref()
        .is_none_or(|batch| batch.split_ascii_whitespace().skip(1).any(|name| name == label))
}

/// One rotating encode cell: consecutive chunks of one file. Its rows add the level to its label.
struct Cell {
    format: Format,
    label: String,
    cut: usize,
    chunks: Vec<&'static [u8]>,
}

static CELLS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    Format::ALL
        .into_iter()
        .flat_map(|format| {
            CHUNKS
                .iter()
                .filter(|chunks| selected(&chunks.label))
                .map(move |chunks| Cell {
                    format,
                    label: chunks.label.clone(),
                    cut: chunks.cut,
                    chunks: chunks.chunks.clone(),
                })
        })
        .collect()
});

/// One rotating decode cell: the chunks of a cell and the stream that zlib-rs writes for each at one level.
struct Rotation {
    format: Format,
    label: String,
    cut: usize,
    chunks: Vec<(&'static [u8], Aligned)>,
}

static ROTATIONS: LazyLock<Vec<Rotation>> = LazyLock::new(|| {
    CELLS
        .iter()
        .flat_map(|cell| {
            LEVELS.map(|level| Rotation {
                format: cell.format,
                label: format!("{}-{level}", cell.label),
                cut: cell.cut,
                chunks: cell
                    .chunks
                    .iter()
                    .map(|&chunk| {
                        let (_, stream) =
                            encoded::<ZlibRsEncode>(cell.format, level, chunk).expect("zlib-rs writes each format");
                        (chunk, Aligned::new(&stream))
                    })
                    .collect(),
            })
        })
        .collect()
});

/// One decode cell: the stream that zlib-rs writes, as an HTTP server based on zlib does.
struct Case {
    format: Format,
    label: String,
    input: &'static [u8],
    stream: Aligned,
}

static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    let mut cases = Vec::new();
    for format in Format::ALL {
        for input in INPUTS.iter().filter(|input| selected(&input.label)) {
            for level in LEVELS {
                let (_, stream) =
                    encoded::<ZlibRsEncode>(format, level, input.bytes).expect("zlib-rs writes each format");
                let label = format!("{}-{level}", input.label);
                cases.push(Case {
                    format,
                    label,
                    input: input.bytes,
                    stream: Aligned::new(&stream),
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

const ENCODERS: [Encoder; 11] = [
    encoded::<RscodecEncode>,
    encoded::<SiroccoEncode>,
    encoded::<ZenflateEncode>,
    encoded::<ZenflateEffort>,
    encoded::<ZlibRsEncode>,
    encoded::<MinizEncode>,
    encoded::<LibdeflateEncode>,
    session_encoded::<RscodecEncode>,
    session_encoded::<SiroccoSession>,
    session_encoded::<ZlibRsEncode>,
    session_encoded::<MinizEncode>,
];

const DECODERS: [Decoder; 12] = [
    decoded::<RscodecDecode>,
    decoded::<SiroccoDecode>,
    session_decoded::<RscodecSession>,
    session_decoded::<SiroccoDecodeSession>,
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
    for input in INPUTS.iter().filter(|input| selected(&input.label)) {
        for format in Format::ALL {
            for encoder in ENCODERS {
                let Some((encoder, stream)) = encoder(format, CHECK_LEVEL, input.bytes) else {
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
        (encoder, Aligned::zeroed(bound(input.bytes.len()))),
        |(encoder, out)| encoder.encode(input.bytes, out),
        move |len, (_, out)| {
            check_stream(format, &out[..len], input.bytes);
            report_size(&group_name, E::NAME, &check_label, len);
        },
    );
}

fn decode_row<D: Decode>(group: &mut Group<'_>, case: &'static Case) {
    let Some(decoder) = D::new(case.format) else { return };
    group.row(
        D::NAME,
        &case.label,
        (decoder, Aligned::zeroed(case.input.len() + MARGIN)),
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
    let state = (
        session,
        Aligned::zeroed(WINDOW_BYTES),
        Aligned::zeroed(case.input.len()),
    );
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
    let state = (
        session,
        Aligned::zeroed(WINDOW_BYTES),
        Aligned::zeroed(bound(input.bytes.len())),
    );
    group.row(
        S::NAME,
        &label,
        state,
        |(session, window, out)| drive(session, input.bytes, window, out),
        move |len, (_, _, out)| {
            check_stream(format, &out[..len], input.bytes);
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
        (decoder, Aligned::zeroed(rotation.cut + MARGIN), 0),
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

/// Encodes each chunk of a cell once, has libdeflate decode each stream, and prints and returns the sum of the
/// stream sizes.
fn scan_total(
    name: &str,
    codec: &str,
    cell: &Cell,
    level: u8,
    mut encode: impl FnMut(&[u8], &mut [u8]) -> usize,
) -> usize {
    // The driver scans once per build. Each timed row checks its total again at each stack position.
    static SCAN: LazyLock<Option<String>> = LazyLock::new(|| {
        std::env::var_os("RSCODEC_DEFLATE_SCAN").map(|path| std::fs::read_to_string(path).expect("read the size scan"))
    });
    if let Some(scan) = SCAN.as_deref() {
        let prefix = format!("size {name}/{codec}/{}-{level} bytes=", cell.label);
        return scan
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .expect("the size scan includes each level")
            .parse()
            .expect("the size is a byte count");
    }
    let mut out = vec![0; bound(cell.cut)];
    let mut total = 0;
    for chunk in &cell.chunks {
        let len = encode(chunk, &mut out);
        check_stream(cell.format, &out[..len], chunk);
        total += len;
    }
    report_size(name, codec, &format!("{}-{level}", cell.label), total);
    total
}

fn encode_total<E: Encode>(name: &str, cell: &Cell, level: u8) -> Option<usize> {
    let mut encoder = E::new(cell.format, level)?;
    Some(scan_total(name, E::NAME, cell, level, |chunk, out| {
        encoder.encode(chunk, out)
    }))
}

fn session_total<S: Session>(name: &str, cell: &Cell, level: u8) -> Option<usize> {
    let mut session = S::new(cell.format, level)?;
    let mut window = [0; WINDOW_BYTES];
    Some(scan_total(name, S::NAME, cell, level, |chunk, out| {
        drive(&mut session, chunk, &mut window, out)
    }))
}

/// The levels of one rival that a cell times, with their totals. For each total of rscodec, the scan from the
/// lowest level takes the first level whose total is no larger. Where no level is, it takes the smallest total.
/// Each rival documents a higher level as slower, so a level above the one taken is not faster at that size.
fn gate_levels(
    ours: &[usize],
    levels: RangeInclusive<u8>,
    mut total_at: impl FnMut(u8) -> Option<usize>,
) -> Vec<(u8, usize)> {
    let mut open = ours.to_vec();
    let mut taken = Vec::new();
    let mut smallest: Option<(u8, usize)> = None;
    for level in levels {
        let Some(total) = total_at(level) else { return taken };
        if smallest.is_none_or(|(_, least)| total < least) {
            smallest = Some((level, total));
        }
        let before = open.len();
        open.retain(|&our| total > our);
        if open.len() < before {
            taken.push((level, total));
        }
        if open.is_empty() {
            return taken;
        }
    }
    if let Some(level) = smallest.filter(|level| !taken.contains(level)) {
        taken.push(level);
    }
    taken
}

/// Encodes the next chunk of the cell in each iteration. The check encodes each chunk again and finds the total
/// of the scan, so the timed encoder writes the streams that libdeflate decoded.
fn encode_rotation_row<E: Encode>(group: &mut Group<'_>, cell: &'static Cell, level: u8, total: usize) {
    let encoder = E::new(cell.format, level).expect("the scan built this encoder");
    group.row(
        E::NAME,
        &format!("{}-{level}", cell.label),
        (encoder, Aligned::zeroed(bound(cell.cut)), 0),
        |(encoder, out, next)| {
            let chunk = cell.chunks[*next];
            *next += 1;
            if *next == cell.chunks.len() {
                *next = 0;
            }
            encoder.encode(chunk, out)
        },
        move |_, (encoder, out, _)| {
            let again: usize = cell.chunks.iter().map(|chunk| encoder.encode(chunk, out)).sum();
            assert_eq!(again, total, "the timed encoder writes the streams of the scan");
        },
    );
}

fn session_encode_rotation_row<S: Session>(group: &mut Group<'_>, cell: &'static Cell, level: u8, total: usize) {
    let session = S::new(cell.format, level).expect("the scan built this session");
    let state = (
        session,
        Aligned::zeroed(WINDOW_BYTES),
        Aligned::zeroed(bound(cell.cut)),
        0,
    );
    group.row(
        S::NAME,
        &format!("{}-{level}", cell.label),
        state,
        |(session, window, out, next)| {
            let chunk = cell.chunks[*next];
            *next += 1;
            if *next == cell.chunks.len() {
                *next = 0;
            }
            drive(session, chunk, window, out)
        },
        move |_, (session, window, out, _)| {
            let again: usize = cell.chunks.iter().map(|chunk| drive(session, chunk, window, out)).sum();
            assert_eq!(again, total, "the timed session writes the streams of the scan");
        },
    );
}

/// The rows of one rival in a one-call cell: the levels that [`gate_levels`] takes.
fn encode_gate<E: Encode>(
    group: &mut Group<'_>,
    name: &str,
    cell: &'static Cell,
    ours: &[usize],
    levels: RangeInclusive<u8>,
) {
    for (level, total) in gate_levels(ours, levels, |level| encode_total::<E>(name, cell, level)) {
        encode_rotation_row::<E>(group, cell, level, total);
    }
}

/// The rows of one rival in a session cell: the levels that [`gate_levels`] takes.
fn session_gate<S: Session>(
    group: &mut Group<'_>,
    name: &str,
    cell: &'static Cell,
    ours: &[usize],
    levels: RangeInclusive<u8>,
) {
    for (level, total) in gate_levels(ours, levels, |level| session_total::<S>(name, cell, level)) {
        session_encode_rotation_row::<S>(group, cell, level, total);
    }
}

fn session_decode_rotation_row<S: Session>(group: &mut Group<'_>, rotation: &'static Rotation) {
    let Some(session) = S::new(rotation.format, CHECK_LEVEL) else {
        return;
    };
    let state = (session, Aligned::zeroed(WINDOW_BYTES), Aligned::zeroed(rotation.cut), 0);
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
            decode_row::<SiroccoDecode>(&mut group, case);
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
            decode_rotation_row::<SiroccoDecode>(&mut group, rotation);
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
            session_decode_row::<SiroccoDecodeSession>(&mut group, case);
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
            session_decode_rotation_row::<SiroccoDecodeSession>(&mut group, rotation);
            session_decode_rotation_row::<ZenflateSession>(&mut group, rotation);
            session_decode_rotation_row::<ZlibRsDecode>(&mut group, rotation);
            session_decode_rotation_row::<MinizSession>(&mut group, rotation);
        }
    }
}

/// The gate rows of each format that rscodec writes. Each rival scans its own scale of levels.
fn encode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-encode-rotation", format.label());
        let mut group = Group::new(criterion, &name);
        for cell in CELLS.iter().filter(|cell| cell.format == format) {
            let ours = LEVELS.map(|level| encode_total::<RscodecEncode>(&name, cell, level));
            let Some(ours) = ours.into_iter().collect::<Option<Vec<_>>>() else {
                continue;
            };
            group.throughput(throughput(cell.cut));
            for (level, total) in LEVELS.into_iter().zip(ours.iter().copied()) {
                encode_rotation_row::<RscodecEncode>(&mut group, cell, level, total);
            }
            encode_gate::<SiroccoEncode>(&mut group, &name, cell, &ours, 0..=9);
            encode_gate::<ZlibRsEncode>(&mut group, &name, cell, &ours, 0..=9);
            encode_gate::<ZenflateEncode>(&mut group, &name, cell, &ours, 0..=12);
            encode_gate::<ZenflateEffort>(&mut group, &name, cell, &ours, 0..=ZENFLATE_EFFORT_MAX);
            encode_gate::<MinizEncode>(&mut group, &name, cell, &ours, 0..=10);
            encode_gate::<LibdeflateEncode>(&mut group, &name, cell, &ours, 0..=12);
        }
    }
}

fn session_encode_rotation(criterion: &mut Criterion) {
    for format in Format::ALL {
        let name = format!("{}-session-encode-rotation", format.label());
        let mut group = Group::new(criterion, &name);
        for cell in CELLS.iter().filter(|cell| cell.format == format) {
            let ours = LEVELS.map(|level| session_total::<RscodecEncode>(&name, cell, level));
            let Some(ours) = ours.into_iter().collect::<Option<Vec<_>>>() else {
                continue;
            };
            group.throughput(throughput(cell.cut));
            for (level, total) in LEVELS.into_iter().zip(ours.iter().copied()) {
                session_encode_rotation_row::<RscodecEncode>(&mut group, cell, level, total);
            }
            session_gate::<SiroccoSession>(&mut group, &name, cell, &ours, 0..=9);
            session_gate::<ZlibRsEncode>(&mut group, &name, cell, &ours, 0..=9);
            session_gate::<MinizEncode>(&mut group, &name, cell, &ours, 0..=10);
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

pub(super) fn main() -> Result<(), Box<dyn core::error::Error>> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.last().is_some_and(|arg| arg == "--bench") {
        args.pop();
    }
    if let Some((action, args)) = args.split_first()
        && action == "--once"
    {
        return once::run(args);
    }
    let groups: &[fn(&mut Criterion)] = if let Some(batch) = BATCH.as_deref() {
        let mut fields = batch.split_ascii_whitespace();
        let operation = fields.next();
        let groups: &[fn(&mut Criterion)] = match operation {
            Some("decode") => &[decode_rotation, session_decode_rotation],
            Some("repeat") => &[decode, session_decode],
            Some("encode") => &[encode_rotation, session_encode_rotation],
            _ => return Err("a DEFLATE batch must start with decode, repeat, or encode".into()),
        };
        let available = if operation == Some("repeat") {
            INPUTS.iter().filter(|input| selected(&input.label)).count()
        } else {
            CHUNKS.iter().filter(|chunks| selected(&chunks.label)).count()
        };
        if available == 0 || available != fields.count() {
            return Err("each DEFLATE batch needs distinct inputs that support its operation".into());
        }
        #[expect(
            clippy::print_stdout,
            reason = "the driver checks the stack position before each batch"
        )]
        {
            println!("stack {}", (&raw const args).addr() % 4096);
        }
        groups
    } else {
        &[
            encode,
            decode,
            decode_rotation,
            session_decode,
            session_decode_rotation,
            session_encode,
            encode_rotation,
            session_encode_rotation,
        ]
    };
    cross_check();
    common::run(groups);
    Ok(())
}
