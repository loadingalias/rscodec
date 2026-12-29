//! The bzip2 rows. A rotating row decodes the streams of one rotation in turn, and a repeated row decodes the stream of
//! one input again. Before its timing, each row decodes each stream of its cell back to its input. bzip2 1.0.8 writes
//! each stream at level 9. A row names its input and the level.
//!
//! With a filter that names the group `bzip2-decode-threads`, the bench measures the threaded rows and no other row. They
//! decode whole files on 1 to 16 threads: rscodec with the pool of the `bzip2_threads` example, and mibz2 with its own.

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;
#[path = "../../examples/bzip2_threads/pool.rs"]
mod pool;

use core::error::Error;
use std::{ffi::OsString, sync::LazyLock, time::Instant};

use common::Group;
use corpus::{Aligned, CHUNKS, CUTS, FILES, INPUTS};
use criterion::{Criterion, Throughput};
use rscodec::{
    bzip2::{Decoder, Limits, WORKSPACE_WORDS_MAX},
    stream::Status,
};

/// The level of the streams: the default of bzip2.
const LEVEL: u32 = 9;
/// The input and the output of each session call.
const PIECE_BYTES: usize = 4096;
/// The group of the threaded rows.
const THREADS_GROUP: &str = "bzip2-decode-threads";
const LIMITS: Limits = Limits {
    input_bytes: u64::MAX,
    output_bytes: u64::MAX,
};

const USAGE: &str = "use --once <rscodec|session|mibz2|libbz2-rs|bzip2> <file> <cut> <rounds>, or give a Criterion \
                     filter for qualification";

// Criterion filters rows after setup. `benches/qualify.py` selects the inputs of a batch before the streams are built.
static BATCH: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("RSCODEC_BATCH").ok());

fn selected(label: &str) -> bool {
    BATCH
        .as_deref()
        .is_none_or(|batch| batch.split_ascii_whitespace().skip(1).any(|name| name == label))
}

/// One cell: the chunks that a row decodes in turn, and the stream of each chunk.
struct Cell {
    label: String,
    cut: usize,
    chunks: Vec<&'static [u8]>,
    streams: Vec<Aligned>,
}

impl Cell {
    fn new(label: &str, cut: usize, chunks: &[&'static [u8]]) -> Self {
        let stream = |chunk: &&[u8]| {
            let mut stream = Vec::with_capacity(cut + cut / 100 + 700);
            let status = bzip2::Compress::new(bzip2::Compression::new(LEVEL), 0)
                .compress_vec(chunk, &mut stream, bzip2::Action::Finish)
                .expect("bzip2 encodes each chunk");
            assert_eq!(status, bzip2::Status::StreamEnd, "the output has room for the stream");
            Aligned::new(&stream)
        };
        Self {
            label: label.to_owned(),
            cut,
            chunks: chunks.to_vec(),
            streams: chunks.iter().map(stream).collect(),
        }
    }

    fn bytes(&self) -> usize {
        self.chunks.len() * self.cut
    }
}

/// The consecutive chunks of one file at one cut.
static ROTATIONS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    let inputs = CHUNKS.iter().filter(|input| selected(&input.label));
    inputs
        .map(|input| Cell::new(&input.label, input.cut, &input.chunks))
        .collect()
});

/// The first bytes of one file at one cut, as one stream that a row decodes again.
static REPEATED: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    let inputs = INPUTS.iter().filter(|input| selected(&input.label));
    inputs
        .map(|input| Cell::new(&input.label, input.bytes.len(), &[input.bytes]))
        .collect()
});

/// A decoder that a row retains across the streams of its cell.
trait Decode {
    fn new() -> Self;
    /// Decodes one whole stream and returns the length of its output. `out` has the length of the output, and a decoder
    /// that allocates its output replaces it.
    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize;
}

fn decoder() -> Decoder<Aligned<u32>> {
    Decoder::new(Aligned::zeroed(WORKSPACE_WORDS_MAX), LIMITS)
}

struct Rscodec(Decoder<Aligned<u32>>);

impl Decode for Rscodec {
    fn new() -> Self {
        Self(decoder())
    }

    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize {
        self.0.reset();
        let progress = self
            .0
            .decode(stream, out, usize::MAX)
            .expect("rscodec decodes the stream");
        assert_eq!(progress.status, Status::Done, "one call decodes the whole stream");
        progress.written
    }
}

struct Session(Decoder<Aligned<u32>>);

impl Decode for Session {
    fn new() -> Self {
        Self(decoder())
    }

    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize {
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

/// mibz2 on the calling thread. It allocates its output.
struct Mibz2;

impl Decode for Mibz2 {
    fn new() -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize {
        *out = mibz2::decode(stream).expect("mibz2 decodes the stream");
        out.len()
    }
}

/// The Rust translation of bzip2 1.0.8.
struct Libbz2Rs;

impl Decode for Libbz2Rs {
    fn new() -> Self {
        Self
    }

    #[expect(unsafe_code, reason = "libbz2-rs-sys has the C interface of bzip2")]
    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize {
        let length = |bytes: usize| u32::try_from(bytes).expect("a cut fits a C length");
        let mut written = length(out.len());
        // SAFETY: each pointer is valid for its length, and the function does not write to its source.
        let result = unsafe {
            libbz2_rs_sys::BZ2_bzBuffToBuffDecompress(
                out.as_mut_ptr().cast(),
                &raw mut written,
                stream.as_ptr().cast_mut().cast(),
                length(stream.len()),
                0,
                0,
            )
        };
        assert_eq!(result, libbz2_rs_sys::BZ_OK, "libbz2-rs-sys decodes the stream");
        written as usize
    }
}

/// bzip2 1.0.8, in C.
struct Bzip2;

impl Decode for Bzip2 {
    fn new() -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut Vec<u8>) -> usize {
        let mut decoder = bzip2::Decompress::new(false);
        let status = decoder.decompress(stream, out).expect("bzip2 decodes the stream");
        assert_eq!(status, bzip2::Status::StreamEnd, "one call decodes the whole stream");
        usize::try_from(decoder.total_out()).expect("a cut fits a length")
    }
}

/// Decodes each stream of a cell in turn and returns the output bytes.
fn rotate<D: Decode>(decoder: &mut D, cell: &Cell, outputs: &mut [Vec<u8>]) -> usize {
    cell.streams
        .iter()
        .zip(outputs)
        .map(|(stream, out)| decoder.decode(stream, out))
        .sum()
}

fn outputs(cell: &Cell) -> Vec<Vec<u8>> {
    vec![vec![0; cell.cut]; cell.chunks.len()]
}

fn row<D: Decode + 'static>(group: &mut Group<'_>, codec: &'static str, cell: &'static Cell) {
    group.row(
        codec,
        &format!("{}-{LEVEL}", cell.label),
        (D::new(), outputs(cell)),
        |(decoder, outputs)| rotate(decoder, cell, outputs),
        |written, (_, outputs)| {
            assert_eq!(written, cell.bytes(), "{codec} writes each chunk of {}", cell.label);
            assert!(
                *outputs == cell.chunks,
                "{codec} reproduces each chunk of {}",
                cell.label
            );
        },
    );
}

fn rows(criterion: &mut Criterion, name: &str, cells: &'static [Cell]) {
    let mut group = Group::new(criterion, name);
    for cell in cells {
        group.throughput(Throughput::Bytes(u64::try_from(cell.bytes()).unwrap_or(u64::MAX)));
        row::<Rscodec>(&mut group, "rscodec", cell);
        row::<Session>(&mut group, "rscodec-session", cell);
        row::<Mibz2>(&mut group, "mibz2", cell);
        row::<Libbz2Rs>(&mut group, "libbz2-rs-sys", cell);
        row::<Bzip2>(&mut group, "bzip2", cell);
    }
}

fn rotation(criterion: &mut Criterion) {
    rows(criterion, "bzip2-decode-rotation", &ROTATIONS);
}

fn repeated(criterion: &mut Criterion) {
    rows(criterion, "bzip2-decode", &REPEATED);
}

fn pooled(stream: &[u8], threads: usize) -> Vec<u8> {
    let mut out = Vec::new();
    pool::decode(stream, &mut out, threads, LIMITS).expect("rscodec decodes the stream");
    out
}

fn mibz2_threads(stream: &[u8], threads: usize) -> Vec<u8> {
    mibz2::decode_parallel(stream, threads).expect("mibz2 decodes the stream")
}

fn threads(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, THREADS_GROUP);
    for (name, file) in FILES.iter().filter(|(name, _)| ["mozilla", "webster"].contains(name)) {
        let cell = Cell::new(name, file.len(), &[file]);
        group.throughput(Throughput::Bytes(u64::try_from(file.len()).unwrap_or(u64::MAX)));
        for threads in [1, 2, 4, 8, 16] {
            for (codec, decode) in [
                ("rscodec", pooled as fn(&[u8], usize) -> Vec<u8>),
                ("mibz2", mibz2_threads),
            ] {
                group.row(
                    &format!("{codec}-{threads}"),
                    name,
                    (),
                    |()| decode(&cell.streams[0], threads),
                    |out, ()| assert!(out[..] == file[..], "{codec} reproduces {name}"),
                );
            }
        }
    }
}

/// One timed measurement of one decoder on one rotation, for a development screen or a profile.
#[expect(clippy::print_stdout, reason = "the benchmark reports one verified measurement")]
fn once(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    fn measure<D: Decode>(cell: &Cell, rounds: usize) -> core::time::Duration {
        let (mut decoder, mut outputs) = (D::new(), outputs(cell));
        rotate(&mut decoder, cell, &mut outputs);
        assert!(outputs == cell.chunks, "the decoder reproduces each chunk");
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
    let input = CHUNKS
        .iter()
        .find(|input| input.label == label)
        .ok_or("the corpus holds no rotation of this file and cut")?;
    let cell = &Cell::new(&label, cut, &input.chunks);
    let elapsed = match codec {
        "rscodec" => measure::<Rscodec>(cell, rounds),
        "session" => measure::<Session>(cell, rounds),
        "mibz2" => measure::<Mibz2>(cell, rounds),
        "libbz2-rs" => measure::<Libbz2Rs>(cell, rounds),
        "bzip2" => measure::<Bzip2>(cell, rounds),
        _ => return Err(USAGE.into()),
    };
    println!(
        "decode {codec} {label} output_bytes={} elapsed_ns={} rounds={rounds}",
        cell.bytes() * rounds,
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
    // The threaded rows take whole files, so only a filter that names their group makes them.
    if args
        .iter()
        .any(|arg| arg.to_str().is_some_and(|arg| arg.contains(THREADS_GROUP)))
    {
        common::run(&[threads]);
        return Ok(());
    }
    let groups: &[fn(&mut Criterion)] = if let Some(batch) = BATCH.as_deref() {
        let mut fields = batch.split_ascii_whitespace();
        let (groups, available): (&[fn(&mut Criterion)], usize) = match fields.next() {
            Some("decode") => (&[rotation], ROTATIONS.len()),
            Some("repeat") => (&[repeated], REPEATED.len()),
            _ => return Err("a bzip2 batch must start with decode or repeat".into()),
        };
        if available == 0 || available != fields.count() {
            return Err("each bzip2 batch needs distinct inputs that support its operation".into());
        }
        groups
    } else {
        &[rotation, repeated]
    };
    common::run(groups);
    Ok(())
}
