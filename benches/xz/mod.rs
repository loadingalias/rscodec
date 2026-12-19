//! The XZ rivals of C303. A rotating row decodes the streams of one rotation of the compression measurement profile
//! in turn, and a repeated row decodes the stream of one input again. Before its timing, each row decodes each stream
//! of its cell back to its input.
//! lzma-turbo's encoder writes each stream at preset 6, with CRC-64/XZ and a dictionary of the cut, at least 4 KiB.
//! A row names its input with the preset, as a DEFLATE row names it with the level.

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;

use core::error::Error;
use std::{ffi::OsString, io::Read, sync::LazyLock, time::Instant};

use common::Group;
use corpus::{Aligned, CHUNKS, CUTS, INPUTS};
use criterion::{Criterion, Throughput};
use rscodec::{
    stream::Status,
    xz::{Decoder, Limits},
};

/// The xz preset of the streams: the default of XZ Utils.
const PRESET: u32 = 6;
/// The smallest dictionary of an XZ stream.
const DICTIONARY_MIN: usize = 4096;
/// The input and the output of each session call.
const PIECE_BYTES: usize = 4096;

const USAGE: &str =
    "use --once <rscodec|session|turbo|rust2> <file> <cut> <rounds>, or give a Criterion filter for qualification";

// Criterion filters rows after setup. `benches/qualify.py` selects the inputs of a batch before the streams are built.
static BATCH: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("RSCODEC_BATCH").ok());

fn selected(label: &str) -> bool {
    BATCH
        .as_deref()
        .is_none_or(|batch| batch.split_ascii_whitespace().skip(1).any(|name| name == label))
}

fn dictionary(cut: usize) -> usize {
    cut.max(DICTIONARY_MIN)
}

fn stream(chunk: &[u8], cut: usize) -> Aligned {
    let dictionary = u32::try_from(dictionary(cut)).expect("a cut fits a dictionary size");
    let props = lzma_turbo::LzmaEncProps::xz_preset(PRESET, false)
        .expect("preset 6 exists")
        .with_dict_size(dictionary);
    let stream = lzma_turbo::encode_xz(
        chunk,
        &props,
        lzma_turbo::xz::CheckType::Crc64,
        lzma_turbo::BLOCK_SIZE_SOLID,
    )
    .expect("lzma-turbo encodes each chunk");
    Aligned::new(&stream)
}

/// One cell: the chunks that a row decodes in turn, and the stream of each chunk.
struct Cell {
    label: String,
    cut: usize,
    chunks: Vec<&'static [u8]>,
    streams: Vec<Aligned>,
}

impl Cell {
    fn new(label: &str, cut: usize, chunks: Vec<&'static [u8]>) -> Self {
        let streams = chunks.iter().map(|chunk| stream(chunk, cut)).collect();
        Self {
            label: label.to_owned(),
            cut,
            chunks,
            streams,
        }
    }
}

/// The consecutive chunks of one file at one cut.
static ROTATIONS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    CHUNKS
        .iter()
        .filter(|chunks| selected(&chunks.label))
        .map(|chunks| Cell::new(&chunks.label, chunks.cut, chunks.chunks.clone()))
        .collect()
});

/// The first bytes of one file at one cut, as one stream that a row decodes again.
static REPEATED: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    INPUTS
        .iter()
        .filter(|input| selected(&input.label))
        .map(|input| Cell::new(&input.label, input.bytes.len(), vec![input.bytes]))
        .collect()
});

/// A decoder that a row retains across the streams of its cell.
trait Decode {
    fn new(cut: usize) -> Self;
    /// Decodes one whole stream into `out` and returns the length of its output.
    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize;
}

fn limits() -> Limits {
    Limits {
        input_bytes: u64::MAX,
        output_bytes: u64::MAX,
    }
}

struct Rscodec(Decoder<Aligned>);

impl Decode for Rscodec {
    fn new(cut: usize) -> Self {
        Self(Decoder::new(Aligned::zeroed(dictionary(cut)), limits()))
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let progress = self
            .0
            .decode(stream, out, usize::MAX)
            .expect("rscodec decodes the stream");
        assert_eq!(progress.status, Status::Done, "one call decodes the whole stream");
        progress.written
    }
}

struct Session(Decoder<Aligned>);

impl Decode for Session {
    fn new(cut: usize) -> Self {
        Self(Decoder::new(Aligned::zeroed(dictionary(cut)), limits()))
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let (mut read, mut written) = (0, 0);
        loop {
            let input = &stream[read..stream.len().min(read + PIECE_BYTES)];
            let end = out.len().min(written + PIECE_BYTES);
            let progress = self
                .0
                .decode(input, &mut out[written..end], usize::MAX)
                .expect("rscodec decodes the stream");
            read += progress.read;
            written += progress.written;
            if progress.status == Status::Done {
                return written;
            }
        }
    }
}

/// Reads the whole output of one stream reader into `out`.
fn read_all(mut reader: impl Read, out: &mut [u8]) -> usize {
    let mut written = 0;
    loop {
        match reader.read(&mut out[written..]).expect("the rival decodes the stream") {
            0 => return written,
            n => written += n,
        }
    }
}

/// lzma-turbo's reader, which runs 7-Zip's assembly decode loop. A reader decodes one stream.
struct Turbo;

impl Decode for Turbo {
    fn new(_: usize) -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        read_all(lzma_turbo::xz::XzReader::new(stream), out)
    }
}

/// lzma-rust2's reader. A reader decodes one stream.
struct Rust2;

impl Decode for Rust2 {
    fn new(_: usize) -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        read_all(lzma_rust2::XzReader::new(stream, false), out)
    }
}

/// Decodes each stream of a cell in turn and returns the output bytes.
fn rotate<D: Decode>(decoder: &mut D, cell: &Cell, outputs: &mut [Aligned]) -> usize {
    cell.streams
        .iter()
        .zip(outputs)
        .map(|(stream, out)| decoder.decode(stream, out))
        .sum()
}

/// Each destination has one byte more than its chunk. With an exact destination, lzma-rust2 0.26.0 reports a block
/// check error on 6 of the 16 `dickens` chunks of 64 KiB, which XZ Utils accepts.
fn outputs(cell: &Cell) -> Vec<Aligned> {
    cell.chunks
        .iter()
        .map(|chunk| Aligned::zeroed(chunk.len() + 1))
        .collect()
}

fn check(cell: &Cell, outputs: &[Aligned], codec: &str) {
    for (chunk, out) in cell.chunks.iter().zip(outputs) {
        assert!(
            **chunk == out[..chunk.len()],
            "{codec} reproduces each chunk of {}",
            cell.label
        );
    }
}

fn row<D: Decode + 'static>(group: &mut Group<'_>, codec: &'static str, cell: &'static Cell) {
    let state = (D::new(cell.cut), outputs(cell));
    group.row(
        codec,
        &format!("{}-{PRESET}", cell.label),
        state,
        |(decoder, outputs)| rotate(decoder, cell, outputs),
        |written, (_, outputs)| {
            assert_eq!(
                written,
                cell.chunks.len() * cell.cut,
                "{codec} writes each chunk of {}",
                cell.label
            );
            check(cell, outputs, codec);
        },
    );
}

fn rows(criterion: &mut Criterion, name: &str, cells: &'static [Cell]) {
    let mut group = Group::new(criterion, name);
    for cell in cells {
        let bytes = cell.chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        group.throughput(Throughput::Bytes(u64::try_from(bytes).unwrap_or(u64::MAX)));
        row::<Rscodec>(&mut group, "rscodec", cell);
        row::<Session>(&mut group, "rscodec-session", cell);
        row::<Turbo>(&mut group, "lzma-turbo", cell);
        // A batch times the rival of the gate. lzma-turbo was the fastest rival in each of the 936 cases of C303.
        if BATCH.is_none() {
            row::<Rust2>(&mut group, "lzma-rust2", cell);
        }
    }
}

fn rotation(criterion: &mut Criterion) {
    rows(criterion, "xz-decode-rotation", &ROTATIONS);
}

fn repeated(criterion: &mut Criterion) {
    rows(criterion, "xz-decode", &REPEATED);
}

/// One timed measurement of one decoder on one rotation, for a development screen or a profile.
#[expect(clippy::print_stdout, reason = "the benchmark reports one verified measurement")]
fn once(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    fn measure<D: Decode>(cell: &Cell, rounds: usize, codec: &str) -> core::time::Duration {
        let mut decoder = D::new(cell.cut);
        let mut outputs = outputs(cell);
        rotate(&mut decoder, cell, &mut outputs);
        check(cell, &outputs, codec);
        let start = Instant::now();
        for _ in 0..rounds {
            rotate(&mut decoder, cell, &mut outputs);
        }
        start.elapsed()
    }
    let [codec, file, cut, rounds] = args else {
        return Err(USAGE.into());
    };
    let (codec, file) = (codec.to_str().ok_or(USAGE)?, file.to_str().ok_or(USAGE)?);
    let cut = cut.to_str().ok_or(USAGE)?.parse::<usize>()?;
    let rounds = rounds.to_str().ok_or(USAGE)?.parse::<usize>()?;
    if !CUTS.contains(&cut) {
        return Err("a rotation uses chunks of 512, 4096, 65536, or 1048576 bytes".into());
    }
    let label = format!("{file}-{cut}");
    let chunks = CHUNKS
        .iter()
        .find(|chunks| chunks.label == label)
        .ok_or("the corpus holds no rotation of this file and cut")?;
    let cell = &Cell::new(&chunks.label, cut, chunks.chunks.clone());
    let elapsed = match codec {
        "rscodec" => measure::<Rscodec>(cell, rounds, codec),
        "session" => measure::<Session>(cell, rounds, codec),
        "turbo" => measure::<Turbo>(cell, rounds, codec),
        "rust2" => measure::<Rust2>(cell, rounds, codec),
        _ => return Err(USAGE.into()),
    };
    let bytes = cell.chunks.len() * cut * rounds;
    println!(
        "decode {codec} {label} output_bytes={bytes} elapsed_ns={} rounds={rounds}",
        elapsed.as_nanos()
    );
    Ok(())
}

pub(super) fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // `cargo bench` appends `--bench`.
    if args.last().is_some_and(|arg| arg == "--bench") {
        args.pop();
    }
    if let [flag, rest @ ..] = args.as_slice()
        && flag == "--once"
    {
        return once(rest);
    }
    let groups: &[fn(&mut Criterion)] = if let Some(batch) = BATCH.as_deref() {
        let mut fields = batch.split_ascii_whitespace();
        let (groups, available): (&[fn(&mut Criterion)], usize) = match fields.next() {
            Some("decode") => (&[rotation], ROTATIONS.len()),
            Some("repeat") => (&[repeated], REPEATED.len()),
            _ => return Err("an XZ batch must start with decode or repeat".into()),
        };
        if available == 0 || available != fields.count() {
            return Err("each XZ batch needs distinct inputs that support its operation".into());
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
        &[rotation, repeated]
    };
    common::run(groups);
    Ok(())
}
