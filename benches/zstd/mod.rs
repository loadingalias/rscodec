//! The Zstd rows. A rotating row decodes the frames of one rotation in turn, and a repeated row decodes the frame of
//! one input again. Before any timing, each decoder decodes each frame back to its input. libzstd 1.6.0 writes each
//! frame at levels 1, 3, 9, and 19, with the content size and the checksum. Each destination has the exact content
//! size, as an archive reader that trusts the declared size allocates it.
//!
//! `encode.rs` has the rows of `zstd-encode`, and those of a filter that names `versions`, `messages`, `training`, or
//! `threads`.
//!
//! With a filter that names the group `zstd-decode-threads`, the bench measures the threaded rows and no other row. A
//! threaded row decodes frames of 1 MiB and of 8 MiB on 2 and on 4 threads: rscodec with the pool of the `zstd_threads`
//! example, whose threads the row starts, and zefiro with its own threads.

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;
mod encode;
#[path = "../../examples/zstd_parts/pool.rs"]
mod parts;
#[path = "../../examples/zstd_threads/pool.rs"]
mod pool;

use core::{error::Error, mem::DropGuard};
use std::{ffi::OsString, sync::LazyLock, thread, time::Instant};

use common::Group;
use corpus::{Aligned, CHUNKS, CUTS, FILES, INPUTS};
use criterion::{Criterion, Throughput};
use pool::Pool;
use rscodec::{
    stream::Status,
    zstd::{Decoder, Dictionary, FrameHeader, Limits, Sequence},
};

/// The compression levels of the frames.
const LEVELS: [i32; 4] = [1, 3, 9, 19];
/// The input and the output of each session call.
const PIECE_BYTES: usize = 4096;
/// The group of the threaded rows.
const THREADS_GROUP: &str = "zstd-decode-threads";
/// The frame of a long threaded cell: the first bytes of a file that has them.
const LONG_BYTES: usize = 8 << 20;
/// Admits each window of the profile. A one-call decode uses the destination as its history.
const LIMITS: Limits = Limits {
    window_bytes_max: 1 << 30,
    work_max: u64::MAX,
};

const USAGE: &str = "use --once <rscodec|session|zstd-native|mzstd|<zefiro|structured|rust-zstd|libzstd>[-session]> \
                     <file> <cut> <level> <rounds>, \
                     or give a Criterion filter for qualification";

fn frame(chunk: &[u8], level: i32) -> Aligned {
    let mut compressor = zstd::bulk::Compressor::new(level).expect("libzstd accepts each level");
    compressor
        .set_parameter(zstd::zstd_safe::CParameter::ChecksumFlag(true))
        .expect("libzstd writes a checksum");
    Aligned::new(&compressor.compress(chunk).expect("libzstd compresses each chunk"))
}

/// One cell: the chunks that a row decodes in turn, and the frame of each chunk.
struct Cell {
    label: String,
    cut: usize,
    chunks: Vec<&'static [u8]>,
    frames: Vec<Aligned>,
}

impl Cell {
    fn new(label: &str, cut: usize, level: i32, chunks: Vec<&'static [u8]>) -> Self {
        let frames = chunks.iter().map(|chunk| frame(chunk, level)).collect();
        Self {
            label: format!("{label}-l{level}"),
            cut,
            chunks,
            frames,
        }
    }

    fn literal_bytes(&self) -> usize {
        self.header_max(|header| header.literal_bytes_max())
    }

    fn session_bytes(&self) -> usize {
        self.header_max(|header| {
            header
                .session_bytes(self.cut as u64)
                .expect("each frame admits a session")
        })
    }

    /// The workspaces of `jobs` jobs of the stages: room for the literals and the sequences of each block.
    fn workspaces(&self, jobs: usize) -> Vec<(Vec<u8>, Vec<Sequence>)> {
        let (literals, sequences) = (self.literal_bytes(), self.header_max(|header| header.sequences_max()));
        (0..jobs)
            .map(|_| (vec![0; literals], vec![Sequence::default(); sequences]))
            .collect()
    }

    fn header_max(&self, bytes: impl Fn(FrameHeader) -> usize) -> usize {
        self.frames
            .iter()
            .map(|frame| bytes(FrameHeader::read(frame, LIMITS.window_bytes_max).expect("each header reads")))
            .max()
            .unwrap_or(0)
    }
}

/// The consecutive chunks of one file at one cut, at each level.
static ROTATIONS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    CHUNKS
        .iter()
        .flat_map(|chunks| LEVELS.map(|level| Cell::new(&chunks.label, chunks.cut, level, chunks.chunks.clone())))
        .collect()
});

/// The first bytes of one file at one cut, as one frame that a row decodes again, at each level.
static REPEATED: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    INPUTS
        .iter()
        .flat_map(|input| LEVELS.map(|level| Cell::new(&input.label, input.bytes.len(), level, vec![input.bytes])))
        .collect()
});

/// The cells of the threaded rows, at each level: the rotation of 1 MiB chunks of each file, and the first 8 MiB of
/// each file that has them, as one frame that a row decodes again.
static THREADED: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    let rotations = CHUNKS
        .iter()
        .filter(|chunks| chunks.cut == 1 << 20)
        .map(|chunks| (chunks.label.clone(), chunks.cut, chunks.chunks.clone()));
    let long = FILES
        .iter()
        .filter(|(_, bytes)| bytes.len() >= LONG_BYTES)
        .map(|(name, bytes)| (format!("{name}-{LONG_BYTES}"), LONG_BYTES, vec![&bytes[..LONG_BYTES]]));
    rotations
        .chain(long)
        .flat_map(|(label, cut, chunks)| LEVELS.map(|level| Cell::new(&label, cut, level, chunks.clone())))
        .collect()
});

/// A decoder that a row retains across the frames of its cell.
trait Decode {
    fn new(cell: &Cell) -> Self;
    /// Decodes one whole frame into `out` and returns the length of its output.
    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize;
}

/// One call with the literal workspace of the cell.
struct Rscodec {
    decoder: Box<Decoder>,
    literals: Aligned,
}

impl Decode for Rscodec {
    fn new(cell: &Cell) -> Self {
        Self {
            decoder: Box::new(Decoder::new()),
            literals: Aligned::zeroed(cell.literal_bytes()),
        }
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        let progress = self
            .decoder
            .decode(frame, out, &mut self.literals, Dictionary::None, LIMITS)
            .expect("rscodec decodes the frame");
        assert_eq!(progress.status, Status::Done, "one call decodes the whole frame");
        progress.written
    }
}

/// A session with 4 KiB input and output pieces.
struct Session {
    decoder: Box<Decoder>,
    workspace: Aligned,
}

impl Decode for Session {
    fn new(cell: &Cell) -> Self {
        Self {
            decoder: Box::new(Decoder::new()),
            workspace: Aligned::zeroed(cell.session_bytes()),
        }
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        let mut session = self
            .decoder
            .session(&mut self.workspace, Dictionary::None, out.len() as u64, LIMITS);
        let (mut read, mut written) = (0, 0);
        loop {
            let input = &frame[read..frame.len().min(read + PIECE_BYTES)];
            let end = out.len().min(written + PIECE_BYTES);
            let progress = session
                .decode(input, &mut out[written..end], u64::MAX)
                .expect("rscodec decodes the frame");
            read += progress.read;
            written += progress.written;
            if progress.status == Status::Done {
                session.finish().expect("the frame ends");
                return written;
            }
        }
    }
}

/// zefiro's decoder on the calling thread.
struct Zefiro(zefiro::Decoder);

impl Zefiro {
    fn new_decoder() -> zefiro::Decoder {
        let mut decoder = zefiro::Decoder::new();
        decoder.set_threads(1);
        decoder
    }
}

impl Decode for Zefiro {
    fn new(_: &Cell) -> Self {
        Self(Self::new_decoder())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0.decompress_into(frame, out).expect("zefiro decodes the frame")
    }
}

/// zefiro's decoder with `THREADS` threads, which it starts at its first frame and keeps.
struct ZefiroThreads<const THREADS: usize>(zefiro::Decoder);

impl<const THREADS: usize> Decode for ZefiroThreads<THREADS> {
    fn new(_: &Cell) -> Self {
        let mut decoder = zefiro::Decoder::new();
        decoder.set_threads(THREADS);
        Self(decoder)
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0.decompress_into(frame, out).expect("zefiro decodes the frame")
    }
}

/// structured-zstd's frame decoder with its SIMD kernels.
struct Structured(structured_zstd::decoding::FrameDecoder);

impl Decode for Structured {
    fn new(_: &Cell) -> Self {
        Self(structured_zstd::decoding::FrameDecoder::new())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0
            .decode_all(frame, out)
            .expect("structured-zstd decodes the frame")
    }
}

/// rust-zstd's decompressor without its `parallel` feature.
struct RustZstd(rust_zstd::Decompressor);

impl Decode for RustZstd {
    fn new(_: &Cell) -> Self {
        Self(rust_zstd::Decompressor::new())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0
            .decompress_to_slice(frame, out)
            .expect("rust-zstd decodes the frame")
    }
}

/// zstd-native's decompressor.
struct ZstdNative(zstd_native::Decompressor);

impl Decode for ZstdNative {
    fn new(_: &Cell) -> Self {
        Self(zstd_native::Decompressor::new())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0
            .decompress_to_slice(frame, out)
            .expect("zstd-native decodes the frame")
    }
}

/// mzstd's decompressor.
struct Mzstd(mzstd::Decompressor);

impl Decode for Mzstd {
    fn new(_: &Cell) -> Self {
        Self(mzstd::Decompressor::default())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0.decompress_to_slice(frame, out).expect("mzstd decodes the frame")
    }
}

/// libzstd 1.6.0, the reference row.
struct Libzstd(zstd::bulk::Decompressor<'static>);

impl Decode for Libzstd {
    fn new(_: &Cell) -> Self {
        Self(zstd::bulk::Decompressor::new().expect("libzstd makes a context"))
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0
            .decompress_to_buffer(frame, out)
            .expect("libzstd decodes the frame")
    }
}

/// zefiro's stream decoder with 4 KiB input and output pieces.
struct ZefiroSession(zefiro::Decoder);

impl Decode for ZefiroSession {
    fn new(_: &Cell) -> Self {
        Self(Zefiro::new_decoder())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        let (mut read, mut written) = (0, 0);
        loop {
            let input = &frame[read..frame.len().min(read + PIECE_BYTES)];
            let end = out.len().min(written + PIECE_BYTES);
            let progress = self
                .0
                .decompress_stream(input, &mut out[written..end])
                .expect("zefiro decodes the frame");
            read += progress.consumed();
            written += progress.written();
            if progress.frame_done() {
                return written;
            }
        }
    }
}

/// structured-zstd's streaming reader over a source of 4 KiB pieces, into 4 KiB outputs.
struct StructuredSession(structured_zstd::decoding::FrameDecoder);

/// A source that gives at most 4 KiB for each read.
struct Pieces<'a>(&'a [u8]);

impl std::io::Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.0.len()).min(PIECE_BYTES);
        let (piece, rest) = self.0.split_at(n);
        buf[..n].copy_from_slice(piece);
        self.0 = rest;
        Ok(n)
    }
}

impl Decode for StructuredSession {
    fn new(_: &Cell) -> Self {
        Self(structured_zstd::decoding::FrameDecoder::new())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        use std::io::Read as _;
        let mut reader = structured_zstd::decoding::StreamingDecoder::new_with_decoder(Pieces(frame), &mut self.0);
        let mut written = 0;
        loop {
            let end = out.len().min(written + PIECE_BYTES);
            match reader
                .read(&mut out[written..end])
                .expect("structured-zstd decodes the frame")
            {
                0 => return written,
                n => written += n,
            }
        }
    }
}

/// rust-zstd's stream decoder with 4 KiB input and output pieces.
struct RustZstdSession(rust_zstd::Decompressor);

impl Decode for RustZstdSession {
    fn new(_: &Cell) -> Self {
        Self(rust_zstd::Decompressor::new())
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let (mut read, mut written) = (0, 0);
        loop {
            let end = out.len().min(written + PIECE_BYTES);
            let left = self
                .0
                .decompress_stream(
                    &frame[..frame.len().min(read + PIECE_BYTES)],
                    &mut read,
                    &mut out[..end],
                    &mut written,
                )
                .expect("rust-zstd decodes the frame");
            if left == 0 {
                return written;
            }
        }
    }
}

/// libzstd's `ZSTD_decompressStream` with 4 KiB input and output pieces.
struct LibzstdSession(zstd::stream::raw::Decoder<'static>);

impl Decode for LibzstdSession {
    fn new(_: &Cell) -> Self {
        Self(zstd::stream::raw::Decoder::new().expect("libzstd makes a context"))
    }

    fn decode(&mut self, frame: &[u8], out: &mut [u8]) -> usize {
        use zstd::stream::raw::{InBuffer, Operation as _, OutBuffer};
        self.0.reinit().expect("libzstd starts a frame");
        let (mut read, mut written) = (0, 0);
        loop {
            let mut input = InBuffer::around(&frame[read..frame.len().min(read + PIECE_BYTES)]);
            let end = out.len().min(written + PIECE_BYTES);
            let mut output = OutBuffer::around(&mut out[written..end]);
            let left = self.0.run(&mut input, &mut output).expect("libzstd decodes the frame");
            read += input.pos();
            written += output.pos();
            if left == 0 {
                return written;
            }
        }
    }
}

/// Decodes each frame of a cell in turn and returns the output bytes.
fn rotate<D: Decode>(decoder: &mut D, cell: &Cell, outputs: &mut [Aligned]) -> usize {
    cell.frames
        .iter()
        .zip(outputs)
        .map(|(frame, out)| decoder.decode(frame, out))
        .sum()
}

fn outputs(cell: &Cell) -> Vec<Aligned> {
    cell.chunks.iter().map(|chunk| Aligned::zeroed(chunk.len())).collect()
}

fn check(cell: &Cell, outputs: &[Aligned], codec: &str) {
    for (chunk, out) in cell.chunks.iter().zip(outputs) {
        assert!(**chunk == **out, "{codec} reproduces each chunk of {}", cell.label);
    }
}

fn row<D: Decode + 'static>(group: &mut Group<'_>, codec: &'static str, cell: &'static Cell) {
    let state = (D::new(cell), outputs(cell));
    group.row(
        codec,
        &cell.label,
        state,
        |(decoder, outputs)| rotate(decoder, cell, outputs),
        |_, (_, outputs)| check(cell, outputs, codec),
    );
}

fn rows(criterion: &mut Criterion, name: &str, cells: &'static [Cell]) {
    let mut group = Group::new(criterion, name);
    for cell in cells {
        let bytes = cell.chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        group.throughput(Throughput::Bytes(u64::try_from(bytes).unwrap_or(u64::MAX)));
        row::<Rscodec>(&mut group, "rscodec", cell);
        row::<Session>(&mut group, "rscodec-session", cell);
        row::<Zefiro>(&mut group, "zefiro", cell);
        row::<Structured>(&mut group, "structured-zstd", cell);
        row::<RustZstd>(&mut group, "rust-zstd", cell);
        row::<ZstdNative>(&mut group, "zstd-native", cell);
        row::<Mzstd>(&mut group, "mzstd", cell);
        row::<Libzstd>(&mut group, "libzstd", cell);
        row::<ZefiroSession>(&mut group, "zefiro-session", cell);
        row::<StructuredSession>(&mut group, "structured-zstd-session", cell);
        row::<RustZstdSession>(&mut group, "rust-zstd-session", cell);
        row::<LibzstdSession>(&mut group, "libzstd-session", cell);
    }
}

/// One row of rscodec on `threads` threads: this thread and the threads that the row starts for the pool. The row
/// keeps them across its frames, as zefiro keeps its threads.
fn pooled(group: &mut Group<'_>, codec: &'static str, cell: &'static Cell, threads: usize) {
    let mut workspaces = cell.workspaces(pool::jobs(threads));
    let pool = Pool::new(&mut workspaces, threads);
    thread::scope(|scope| {
        let _close = DropGuard::new((), |()| pool.close());
        for _ in 1..threads {
            scope.spawn(|| pool.serve());
        }
        group.row(
            codec,
            &cell.label,
            outputs(cell),
            |outputs| {
                let frames = cell.frames.iter().zip(outputs);
                frames
                    .map(|(frame, out)| {
                        let progress = pool.decode(frame, out, LIMITS).expect("rscodec decodes the frame");
                        assert_eq!(progress.status, Status::Done, "the stages decode the whole frame");
                        progress.written
                    })
                    .sum::<usize>()
            },
            |_, outputs| check(cell, outputs, codec),
        );
    });
}

fn threads(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, THREADS_GROUP);
    for cell in THREADED.iter() {
        let bytes = cell.chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        group.throughput(Throughput::Bytes(u64::try_from(bytes).unwrap_or(u64::MAX)));
        row::<Rscodec>(&mut group, "rscodec", cell);
        row::<Zefiro>(&mut group, "zefiro", cell);
        pooled(&mut group, "rscodec-2", cell, 2);
        row::<ZefiroThreads<2>>(&mut group, "zefiro-2", cell);
        pooled(&mut group, "rscodec-4", cell, 4);
        row::<ZefiroThreads<4>>(&mut group, "zefiro-4", cell);
    }
}

fn decode(criterion: &mut Criterion) {
    rows(criterion, "zstd-decode", &ROTATIONS);
    rows(criterion, "zstd-decode-repeated", &REPEATED);
}

/// Before any timing, each decoder decodes each frame of each cell back to its chunk.
fn cross_check() {
    fn each<D: Decode>(codec: &str) {
        for cell in ROTATIONS.iter().chain(REPEATED.iter()) {
            let mut outputs = outputs(cell);
            let written = rotate(&mut D::new(cell), cell, &mut outputs);
            assert_eq!(written, cell.chunks.len() * cell.cut);
            check(cell, &outputs, codec);
        }
    }
    each::<Rscodec>("rscodec");
    each::<Session>("rscodec-session");
    each::<Zefiro>("zefiro");
    each::<Structured>("structured-zstd");
    each::<RustZstd>("rust-zstd");
    each::<ZstdNative>("zstd-native");
    each::<Mzstd>("mzstd");
    each::<Libzstd>("libzstd");
    each::<ZefiroSession>("zefiro-session");
    each::<StructuredSession>("structured-zstd-session");
    each::<RustZstdSession>("rust-zstd-session");
    each::<LibzstdSession>("libzstd-session");
}

/// One timed measurement of one decoder on one rotation, for a development screen or a profile.
#[expect(clippy::print_stdout, reason = "the benchmark reports one verified measurement")]
fn once(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    fn measure<D: Decode>(cell: &Cell, rounds: usize, codec: &str) -> core::time::Duration {
        let mut decoder = D::new(cell);
        let mut outputs = outputs(cell);
        rotate(&mut decoder, cell, &mut outputs);
        check(cell, &outputs, codec);
        let start = Instant::now();
        for _ in 0..rounds {
            rotate(&mut decoder, cell, &mut outputs);
        }
        start.elapsed()
    }
    let [codec, file, cut, level, rounds] = args else {
        return Err(USAGE.into());
    };
    let (codec, file) = (codec.to_str().ok_or(USAGE)?, file.to_str().ok_or(USAGE)?);
    let cut = cut.to_str().ok_or(USAGE)?.parse::<usize>()?;
    let level = level.to_str().ok_or(USAGE)?.parse::<i32>()?;
    let rounds = rounds.to_str().ok_or(USAGE)?.parse::<usize>()?;
    if !CUTS.contains(&cut) || !LEVELS.contains(&level) {
        return Err("a rotation uses chunks of 512, 4096, 65536, or 1048576 bytes at level 1, 3, 9, or 19".into());
    }
    let label = format!("{file}-{cut}");
    let chunks = CHUNKS
        .iter()
        .find(|chunks| chunks.label == label)
        .ok_or("the corpus holds no rotation of this file and cut")?;
    let cell = &Cell::new(&chunks.label, cut, level, chunks.chunks.clone());
    let elapsed = match codec {
        "rscodec" => measure::<Rscodec>(cell, rounds, codec),
        "session" => measure::<Session>(cell, rounds, codec),
        "zefiro" => measure::<Zefiro>(cell, rounds, codec),
        "structured" => measure::<Structured>(cell, rounds, codec),
        "rust-zstd" => measure::<RustZstd>(cell, rounds, codec),
        "zstd-native" => measure::<ZstdNative>(cell, rounds, codec),
        "mzstd" => measure::<Mzstd>(cell, rounds, codec),
        "libzstd" => measure::<Libzstd>(cell, rounds, codec),
        "zefiro-session" => measure::<ZefiroSession>(cell, rounds, codec),
        "structured-session" => measure::<StructuredSession>(cell, rounds, codec),
        "rust-zstd-session" => measure::<RustZstdSession>(cell, rounds, codec),
        "libzstd-session" => measure::<LibzstdSession>(cell, rounds, codec),
        _ => return Err(USAGE.into()),
    };
    let bytes = cell.chunks.len() * cut * rounds;
    println!(
        "decode {codec} {} output_bytes={bytes} elapsed_ns={} rounds={rounds}",
        cell.label,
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
    let named = |group| {
        args.iter()
            .any(|arg| arg.to_str().is_some_and(|arg| arg.contains(group)))
    };
    // The threaded cells take long frames, so only a filter that names their group makes them.
    if named(THREADS_GROUP) {
        common::run(&[threads]);
        return Ok(());
    }
    for (name, rows) in [
        (encode::VERSIONS, encode::long_rows as fn(&mut Criterion)),
        (encode::MESSAGES, encode::message_rows),
        (encode::TRAINING, encode::training_rows),
        (encode::THREADS, encode::thread_rows),
    ] {
        if named(name) {
            common::run(&[rows]);
            return Ok(());
        }
    }
    if !named(encode::GROUP) {
        cross_check();
    }
    common::run(&[decode, encode::rows]);
    Ok(())
}
