//! The XZ rows. A rotating row decodes the streams of one rotation in turn, and a repeated row decodes the stream of
//! one input again. Before its timing, each row decodes each stream of its cell back to its input. lzma-turbo's encoder
//! writes each stream at preset 6, with a dictionary of the cut, at least 4 KiB. An `.xz` stream has CRC-64/XZ. A row
//! names its input with its filter, or with `lzma` for a `.lzma` file, and the preset. An encode row encodes the chunks of
//! one rotation at one preset. liblzma decodes each of its files, and the row prints their size.

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/corpus.rs"]
mod corpus;

use core::{error::Error, iter, ptr};
use std::{
    ffi::OsString,
    io::{Read, Write},
    sync::LazyLock,
    time::Instant,
};

use common::Group;
use corpus::{Aligned, CHUNKS, CUTS, Chunks, INPUTS};
use criterion::{Criterion, Throughput};
use lzma_turbo::{
    FinishMode, LzmaAloneHeader, LzmaDecoder,
    xz::{CheckType, FilterFlags},
};
use rscodec::{
    stream::Status,
    xz::{Decoder, Encoder, Limits, Preset, Settings},
};

/// The xz preset of the streams: the default of XZ Utils.
const PRESET: u32 = 6;
/// The presets of the encode rows. Ten more than a preset is its extreme form.
const ENCODED: [u32; 8] = [0, 1, 2, 3, 4, 5, 6, 16];
/// The smallest dictionary of an XZ stream.
const DICTIONARY_MIN: usize = 4096;
/// The filters that a file also gets, each with its name, ID, and properties: a branch filter reads x86 code, and delta
/// reads samples of 16 bits.
const FILTERS: [(&str, &str, u64, &[u8]); 9] = [
    ("ooffice", "x86", 4, &[]),
    ("ooffice", "powerpc", 5, &[]),
    ("ooffice", "ia64", 6, &[]),
    ("ooffice", "arm", 7, &[]),
    ("ooffice", "armthumb", 8, &[]),
    ("ooffice", "sparc", 9, &[]),
    ("ooffice", "arm64", 10, &[]),
    ("ooffice", "riscv", 11, &[]),
    ("x-ray", "delta", 3, &[1]),
];
/// The files that a row also reads as `.lzma` files: text, code, and samples.
const LZMA: [&str; 3] = ["dickens", "mozilla", "x-ray"];
/// The input and the output of each session call.
const PIECE_BYTES: usize = 4096;

const USAGE: &str = "use --once <rscodec|session|turbo|rust2|liblzma> <file> <cut> <rounds>, or give a Criterion \
                     filter for qualification";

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

/// How lzma-turbo encodes a stream.
enum Format {
    /// An `.xz` file with these filters before LZMA2.
    Xz(Vec<FilterFlags>),
    /// A `.lzma` file with its size in the header.
    Lzma,
}

fn stream(chunk: &[u8], cut: usize, format: &Format) -> Aligned {
    let dictionary = u32::try_from(dictionary(cut)).expect("a cut fits a dictionary size");
    let props = lzma_turbo::LzmaEncProps::xz_preset(PRESET, false)
        .expect("preset 6 exists")
        .with_dict_size(dictionary);
    let stream = match format {
        Format::Xz(filters) => {
            lzma_turbo::encode_xz_with_filters(chunk, &props, CheckType::Crc64, lzma_turbo::BLOCK_SIZE_SOLID, filters)
        }
        Format::Lzma => lzma_turbo::encode_lzma_alone(chunk, &props),
    };
    Aligned::new(&stream.expect("lzma-turbo encodes each chunk"))
}

/// The header of a `.lzma` file, and its data. An `.xz` file starts with a byte that no such header has.
fn lzma(stream: &[u8]) -> Option<(LzmaAloneHeader, &[u8])> {
    let (header, data) = stream.split_first_chunk()?;
    Some((LzmaAloneHeader::parse(header).ok()?, data))
}

/// One cell: the chunks that a row decodes in turn, and the stream of each chunk.
struct Cell {
    label: String,
    cut: usize,
    chunks: Vec<&'static [u8]>,
    streams: Vec<Aligned>,
}

/// The cells of the chunks of one file, without a filter, with each filter of the file, and as `.lzma` files, for each
/// label that `wanted` selects.
fn cells(label: &str, cut: usize, chunks: &[&'static [u8]], wanted: impl Fn(&str) -> bool) -> Vec<Cell> {
    let file = label.trim_suffix(&format!("-{cut}"));
    let filtered = FILTERS
        .iter()
        .filter(|(of, ..)| *of == file)
        .map(|&(_, name, id, properties)| {
            let filter = FilterFlags::new(id, properties).expect("lzma-turbo has each filter");
            (format!("{file}-{name}-{cut}"), Format::Xz(vec![filter]))
        });
    let lzma = LZMA
        .contains(&file)
        .then(|| (format!("{file}-lzma-{cut}"), Format::Lzma));
    iter::once((label.to_owned(), Format::Xz(Vec::new())))
        .chain(filtered)
        .chain(lzma)
        .filter(|(label, _)| wanted(label))
        .map(|(label, format)| Cell {
            label,
            cut,
            chunks: chunks.to_vec(),
            streams: chunks.iter().map(|chunk| stream(chunk, cut, &format)).collect(),
        })
        .collect()
}

/// The consecutive chunks of one file at one cut.
static ROTATIONS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    CHUNKS
        .iter()
        .flat_map(|input| cells(&input.label, input.cut, &input.chunks, selected))
        .collect()
});

/// The first bytes of one file at one cut, as one stream that a row decodes again.
static REPEATED: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    INPUTS
        .iter()
        .flat_map(|input| cells(&input.label, input.bytes.len(), &[input.bytes], selected))
        .collect()
});

/// A decoder that a row retains across the streams of its cell.
trait Decode {
    fn new(cell: &Cell) -> Self;
    /// Decodes one whole stream into `out` and returns the length of its output.
    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize;
}

fn decoder(cell: &Cell) -> Decoder<Aligned> {
    let limits = Limits {
        input_bytes: u64::MAX,
        output_bytes: u64::MAX,
    };
    let decoder = Decoder::new(Aligned::zeroed(dictionary(cell.cut)), limits);
    if lzma(&cell.streams[0]).is_some() {
        decoder.lzma()
    } else {
        decoder
    }
}

struct Rscodec(Decoder<Aligned>);

impl Decode for Rscodec {
    fn new(cell: &Cell) -> Self {
        Self(decoder(cell))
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
    fn new(cell: &Cell) -> Self {
        Self(decoder(cell))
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

/// lzma-turbo, which runs 7-Zip's assembly decode loop. Its reader decodes one `.xz` stream. For `.lzma` files with the
/// same properties, one decoder serves each file. It takes less time than the reader, which allocates for each.
struct Turbo(Option<LzmaDecoder>);

impl Decode for Turbo {
    fn new(cell: &Cell) -> Self {
        Self(lzma(&cell.streams[0]).map(|(header, _)| LzmaDecoder::new(header.props).expect("the decoder has memory")))
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        let Some(decoder) = &mut self.0 else {
            return read_all(lzma_turbo::xz::XzReader::new(stream), out);
        };
        let (header, data) = lzma(stream).expect("each stream of the cell has one format");
        assert_eq!(
            header.props,
            decoder.props(),
            "each stream of the cell has the same properties"
        );
        let size = header.uncompressed_size.and_then(|size| usize::try_from(size).ok());
        decoder.reset();
        let progress = decoder
            .decode(
                data,
                &mut out[..size.expect("the header has the size")],
                FinishMode::End,
            )
            .expect("lzma-turbo decodes the stream");
        assert_eq!(progress.status, lzma_turbo::Status::MaybeFinishedWithoutMark);
        progress.written
    }
}

/// lzma-rust2's reader. A reader decodes one stream.
struct Rust2;

impl Decode for Rust2 {
    fn new(_: &Cell) -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        if lzma(stream).is_none() {
            return read_all(lzma_rust2::XzReader::new(stream, false), out);
        }
        let reader = lzma_rust2::LzmaReader::new_mem_limit(stream, u32::MAX, None);
        read_all(reader.expect("lzma-rust2 reads the header"), out)
    }
}

/// liblzma's one call, a reference row of the `.xz` cells.
struct Liblzma;

impl Decode for Liblzma {
    fn new(_: &Cell) -> Self {
        Self
    }

    #[expect(unsafe_code, reason = "liblzma has a C interface")]
    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        let (mut memory_limit, mut read, mut written) = (u64::MAX, 0, 0);
        // SAFETY: each slice is valid for its length, and a null allocator selects `malloc`.
        let result = unsafe {
            liblzma_sys::lzma_stream_buffer_decode(
                &raw mut memory_limit,
                0,
                ptr::null(),
                stream.as_ptr(),
                &raw mut read,
                stream.len(),
                out.as_mut_ptr(),
                &raw mut written,
                out.len(),
            )
        };
        assert_eq!(result, liblzma_sys::LZMA_OK, "liblzma decodes the stream");
        written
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
    let state = (D::new(cell), outputs(cell));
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
        // A batch times the rival of the gate. lzma-turbo was the fastest rival in each of the 936 cells.
        if BATCH.is_none() {
            row::<Rust2>(&mut group, "lzma-rust2", cell);
            if lzma(&cell.streams[0]).is_none() {
                row::<Liblzma>(&mut group, "liblzma", cell);
            }
        }
    }
}

fn rotation(criterion: &mut Criterion) {
    rows(criterion, "xz-decode-rotation", &ROTATIONS);
}

fn repeated(criterion: &mut Criterion) {
    rows(criterion, "xz-decode", &REPEATED);
}

/// An encoder of one preset that a row retains. The rivals have a dictionary of the cut, so that each file costs them no more
/// memory than it needs. rscodec does this for each file.
type Encode = Box<dyn FnMut(&[u8], &mut Vec<u8>)>;
/// Makes an encoder from the number of a preset, whether it has the extreme form, and a dictionary.
type Make = fn(u32, bool, u32) -> Encode;

fn rscodec_encoder(number: u32, extreme: bool, _: u32) -> Encode {
    let preset = Preset::new(number).expect("a preset of `xz`");
    let settings = Settings::new(if extreme { preset.extreme() } else { preset });
    let words = Aligned::<u32>::zeroed(settings.stream_words());
    let mut encoder = Encoder::new(settings, words).expect("a workspace of the size that it gives");
    Box::new(move |chunk, out| {
        out.resize(settings.bound(chunk.len()), 0);
        let len = encoder.stream(chunk, out).expect("the bound holds the file");
        out.truncate(len);
    })
}

fn turbo_encoder(number: u32, extreme: bool, dictionary: u32) -> Encode {
    let props = lzma_turbo::LzmaEncProps::xz_preset(number, extreme)
        .expect("lzma-turbo has each preset")
        .with_dict_size(dictionary);
    Box::new(move |chunk, out| {
        let file = lzma_turbo::encode_xz(chunk, &props, CheckType::Crc64, lzma_turbo::BLOCK_SIZE_SOLID);
        *out = file.expect("lzma-turbo encodes each chunk");
    })
}

fn rust2_encoder(number: u32, extreme: bool, dictionary: u32) -> Encode {
    let mut options = lzma_rust2::XzOptions::with_preset(number);
    let lzma = &mut options.lzma_options;
    lzma.dict_size = dictionary;
    if extreme {
        // lzma-rust2 has no extreme form. This is that of preset 6 in XZ Utils.
        (lzma.nice_len, lzma.depth_limit) = (273, 512);
    }
    Box::new(move |chunk, out| {
        out.clear();
        let mut writer = lzma_rust2::XzWriter::new(out, options.clone()).expect("lzma-rust2 accepts the options");
        writer.write_all(chunk).expect("lzma-rust2 encodes each chunk");
        writer.finish().expect("lzma-rust2 ends the file");
    })
}

fn liblzma_encoder(number: u32, extreme: bool, dictionary: u32) -> Encode {
    #[expect(unsafe_code, reason = "liblzma has a C interface")]
    Box::new(move |chunk, out| {
        // SAFETY: the options and the filters live through the calls, zeros are a valid start, each slice is valid for its
        // length, and a null allocator selects `malloc`.
        unsafe {
            let mut options: liblzma_sys::lzma_options_lzma = core::mem::zeroed();
            let flags = if extreme { liblzma_sys::LZMA_PRESET_EXTREME } else { 0 };
            assert_eq!(liblzma_sys::lzma_lzma_preset(&raw mut options, number | flags), 0);
            options.dict_size = dictionary;
            let filter = |id, options| liblzma_sys::lzma_filter { id, options };
            let mut filters = [
                filter(liblzma_sys::LZMA_FILTER_LZMA2, (&raw mut options).cast()),
                filter(liblzma_sys::LZMA_VLI_UNKNOWN, ptr::null_mut()),
            ];
            out.resize(liblzma_sys::lzma_stream_buffer_bound(chunk.len()), 0);
            let mut written = 0;
            let result = liblzma_sys::lzma_stream_buffer_encode(
                filters.as_mut_ptr(),
                liblzma_sys::LZMA_CHECK_CRC64,
                ptr::null(),
                chunk.as_ptr(),
                chunk.len(),
                out.as_mut_ptr(),
                &raw mut written,
                out.len(),
            );
            assert_eq!(result, liblzma_sys::LZMA_OK, "liblzma encodes each chunk");
            out.truncate(written);
        }
    })
}

#[expect(
    clippy::print_stdout,
    reason = "an encode row reports the size of its files, beside Criterion"
)]
fn encoded(criterion: &mut Criterion) {
    const NAME: &str = "xz-encode-rotation";
    const ENCODERS: [(&str, Make); 4] = [
        ("rscodec", rscodec_encoder),
        ("lzma-turbo", turbo_encoder),
        ("lzma-rust2", rust2_encoder),
        ("liblzma", liblzma_encoder),
    ];
    let mut group = Group::new(criterion, NAME);
    for Chunks { label, cut, chunks } in CHUNKS.iter().filter(|input| selected(&input.label)) {
        group.throughput(Throughput::Bytes(u64::try_from(chunks.len() * cut).unwrap_or(u64::MAX)));
        let dictionary = u32::try_from(dictionary(*cut)).expect("a cut fits a dictionary size");
        for (preset, (codec, encoder)) in ENCODED
            .into_iter()
            .flat_map(|preset| ENCODERS.map(|codec| (preset, codec)))
        {
            let row = format!("{label}-{preset}");
            let encoder = encoder(preset % 10, preset > 9, dictionary);
            group.row(
                codec,
                &row,
                (encoder, vec![Vec::new(); chunks.len()]),
                |(encode, files)| {
                    for (chunk, file) in chunks.iter().zip(files) {
                        encode(chunk, file);
                    }
                },
                |(), (_, files)| {
                    for (chunk, file) in chunks.iter().zip(&*files) {
                        let mut out = vec![0; chunk.len() + 1];
                        let len = Liblzma.decode(file, &mut out);
                        assert!(out[..len] == **chunk, "{codec} keeps each chunk of {row}");
                    }
                    let bytes: usize = files.iter().map(Vec::len).sum();
                    println!("size {NAME}/{codec}/{row} bytes={bytes}");
                },
            );
        }
    }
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
    let cell = &CHUNKS
        .iter()
        .flat_map(|input| cells(&input.label, input.cut, &input.chunks, |name| name == label))
        .next()
        .ok_or("the corpus holds no rotation of this file and cut")?;
    let elapsed = match codec {
        "rscodec" => measure::<Rscodec>(cell, rounds, codec),
        "session" => measure::<Session>(cell, rounds, codec),
        "turbo" => measure::<Turbo>(cell, rounds, codec),
        "rust2" => measure::<Rust2>(cell, rounds, codec),
        "liblzma" => measure::<Liblzma>(cell, rounds, codec),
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
            Some("encode") => (&[encoded], CHUNKS.iter().filter(|input| selected(&input.label)).count()),
            _ => return Err("an XZ batch must start with decode, repeat, or encode".into()),
        };
        if available == 0 || available != fields.count() {
            return Err("each XZ batch needs distinct inputs that support its operation".into());
        }
        groups
    } else {
        &[rotation, repeated, encoded]
    };
    common::run(groups);
    Ok(())
}
