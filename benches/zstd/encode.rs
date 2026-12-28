//! The encode rows. A row encodes the chunks of one rotation in turn, in one call or in pieces of 4 KiB, with an
//! encoder that it retains. The rivals are libzstd 1.6.0, zstd-native, and mzstd, which write the same bytes: the fastest
//! one, at its fastest level that writes no more bytes than rscodec. Each row prints the bytes of its frames, and libzstd
//! decodes each frame back to its chunk before the timing.
//!
//! A filter that names `versions` measures long-distance matching and no other row. An input is two versions of the
//! first 10 MiB of a file, so a repeat is past the window of each level up to 19. Both encoders have a window of 128 MiB.
//!
//! The rows below have no row of mzstd. zstd-native trains no dictionary.
//!
//! A filter that names `messages` measures small inputs with a prepared dictionary of 110 KiB and no other row. The
//! dictionary comes from other parts of the same file. It is raw, or libzstd trains it.
//!
//! A filter that names `training` measures the training of a dictionary and no other row. The samples are records of a
//! file. Each row prints the bytes of the frames of other records after its dictionary.
//!
//! A filter that names `threads` measures one frame on 1, 2, and 4 threads and no other row: rscodec with the pool of the
//! `zstd_parts` example, and libzstd with as many workers. An input is the start of a file, and the start of a second one
//! where the first is too short.

use core::ops::Deref;

use criterion::{Criterion, Throughput};
use mzstd::{EncoderConfig, Operation, StreamConfig};
use rscodec::{
    stream::Status,
    zstd::{Dictionary, Encoder, EncoderDictionary, Flush, Level, Settings, train},
};
use zstd::{
    bulk::{Compressor, Decompressor},
    dict::{self, from_continuous, from_samples},
    zstd_safe::{CParameter, InBuffer, OutBuffer, zstd_sys::ZSTD_EndDirective},
};
use zstd_native::EndOp;

use super::{
    PIECE_BYTES,
    common::Group,
    corpus::{Aligned, CHUNKS, Chunks, FILES},
    parts,
};

/// The group of these rows.
pub(super) const GROUP: &str = "zstd-encode";
/// The part of the names of the rows with long-distance matching.
pub(super) const VERSIONS: &str = "versions";
/// The part of the names of the rows with a dictionary.
pub(super) const MESSAGES: &str = "messages";
/// The part of the names of the rows that train a dictionary.
pub(super) const TRAINING: &str = "training";
/// The part of the names of the rows with threads.
pub(super) const THREADS: &str = "threads";
/// The bytes of a dictionary, which is the default of the `zstd` command.
const DICTIONARY_BYTES: usize = 110 << 10;

type Rscodec<D = &'static EncoderDictionary<[u32; 0]>> = Encoder<Aligned<u32>, D>;
type Libzstd = Compressor<'static>;
/// Encodes one chunk into a buffer and gives the length of the frame.
type Encode<E> = fn(&mut E, &[u8], &mut [u8]) -> usize;

fn rscodec(level: i32) -> Rscodec {
    let settings = Settings::new(Level::new(level).expect("rscodec encodes the level"));
    Encoder::new(settings, Aligned::zeroed(settings.session_words())).expect("a workspace of the size that it gives")
}

fn libzstd(level: i32) -> Libzstd {
    Compressor::new(level).expect("libzstd accepts each level")
}

fn rscodec_long(level: i32) -> Rscodec {
    let mut settings = Settings::new(Level::new(level).expect("rscodec encodes the level"));
    settings.long_distance = true;
    settings.window_bits = 27;
    Encoder::new(settings, Aligned::zeroed(settings.frame_words())).expect("a workspace of the size that it gives")
}

fn libzstd_long(level: i32) -> Libzstd {
    let mut encoder = libzstd(level);
    for parameter in [CParameter::EnableLongDistanceMatching(true), CParameter::WindowLog(27)] {
        encoder.set_parameter(parameter).expect("libzstd has the parameter");
    }
    encoder
}

/// An encoder for each thread, and their settings.
fn rscodec_parts(level: i32, threads: usize) -> (Vec<Encoder<Vec<u32>>>, Settings) {
    let settings = Settings::new(Level::new(level).expect("rscodec encodes the level"));
    let encoders = (0..threads).map(|_| Encoder::new(settings, vec![0; settings.frame_words()]));
    let encoders = encoders.collect::<Result<_, _>>();
    (encoders.expect("a workspace of the size that it gives"), settings)
}

fn libzstd_workers(level: i32, threads: usize) -> Libzstd {
    let mut encoder = libzstd(level);
    let workers = CParameter::NbWorkers(u32::try_from(threads).expect("a small count"));
    encoder.set_parameter(workers).expect("libzstd has its workers");
    encoder
}

fn rscodec_after(level: i32, dictionary: Dictionary<'_>) -> Rscodec<Box<EncoderDictionary<Aligned<u32>>>> {
    let settings = Settings::new(Level::new(level).expect("rscodec encodes the level"));
    let words = Aligned::zeroed(settings.dictionary_words(DICTIONARY_BYTES));
    let ready = EncoderDictionary::new(settings, dictionary, words).expect("a dictionary that follows RFC 8878");
    let words = Aligned::zeroed(ready.encoder_words());
    Encoder::with_dictionary(Box::new(ready), words).expect("a workspace of the size that it gives")
}

fn libzstd_after(level: i32, dictionary: &[u8]) -> Libzstd {
    let ready = Box::leak(Box::new(dict::EncoderDictionary::copy(dictionary, level)));
    Compressor::with_prepared_dictionary(ready).expect("libzstd accepts the dictionary")
}

fn rscodec_call<D: Deref<Target = EncoderDictionary<B>>, B: AsRef<[u32]>>(
    encoder: &mut Rscodec<D>,
    chunk: &[u8],
    out: &mut [u8],
) -> usize {
    encoder.frame(chunk, out).expect("the output holds the frame")
}

fn rscodec_threads(
    (encoders, settings): &mut (Vec<Encoder<Vec<u32>>>, Settings),
    chunk: &[u8],
    out: &mut [u8],
) -> usize {
    parts::encode(encoders, *settings, chunk, out).expect("the output holds the parts")
}

fn libzstd_call(encoder: &mut Libzstd, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder
        .compress_to_buffer(chunk, out)
        .expect("the output holds the frame")
}

/// Encodes a chunk in pieces of [`PIECE_BYTES`]. A step takes a piece, which is the last one or not, and gives the bytes that
/// it read and wrote, and whether the frame is complete.
fn pieces(chunk: &[u8], out: &mut [u8], mut step: impl FnMut(&[u8], &mut [u8], bool) -> (usize, usize, bool)) -> usize {
    let (mut read, mut written) = (0, 0);
    loop {
        let piece = &chunk[read..chunk.len().min(read + PIECE_BYTES)];
        let last = read + piece.len() == chunk.len();
        let (taken, given, done) = step(piece, &mut out[written..written + PIECE_BYTES], last);
        read += taken;
        written += given;
        if done {
            return written;
        }
    }
}

fn rscodec_session(encoder: &mut Rscodec, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder.reset(None);
    pieces(chunk, out, |piece, out, last| {
        let flush = if last { Flush::Finish } else { Flush::None };
        let progress = encoder
            .encode(piece, out, flush)
            .expect("the workspace holds a session");
        (progress.read, progress.written, progress.status == Status::Done)
    })
}

fn libzstd_session(encoder: &mut Libzstd, chunk: &[u8], out: &mut [u8]) -> usize {
    use ZSTD_EndDirective::{ZSTD_e_continue, ZSTD_e_end};
    pieces(chunk, out, |piece, out, last| {
        let end = if last { ZSTD_e_end } else { ZSTD_e_continue };
        let (mut input, mut output) = (InBuffer::around(piece), OutBuffer::around(out));
        let left = encoder.context_mut().compress_stream2(&mut output, &mut input, end);
        let left = left.expect("libzstd encodes each chunk");
        (input.pos(), output.pos(), left == 0 && last)
    })
}

fn native_call(encoder: &mut zstd_native::Compressor, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder
        .compress_to_slice(chunk, out)
        .expect("the output holds the frame")
}

fn native_session(encoder: &mut zstd_native::StreamEncoder, chunk: &[u8], out: &mut [u8]) -> usize {
    pieces(chunk, out, |piece, out, last| {
        let end = if last { EndOp::End } else { EndOp::Continue };
        let progress = encoder
            .compress(piece, out, end)
            .expect("zstd-native encodes each chunk");
        (progress.read, progress.written, progress.remaining == 0 && last)
    })
}

fn native_long(level: i32) -> zstd_native::StreamEncoder {
    let mut encoder = zstd_native::StreamEncoder::new(level);
    encoder.set_long_distance_matching(true);
    encoder.set_window_log(27).expect("zstd-native has the window");
    encoder
}

fn native_long_call(encoder: &mut zstd_native::StreamEncoder, chunk: &[u8], out: &mut [u8]) -> usize {
    let progress = encoder
        .compress(chunk, out, EndOp::End)
        .expect("zstd-native encodes each chunk");
    assert_eq!(progress.remaining, 0, "one call encodes the whole chunk");
    progress.written
}

fn native_workers(level: i32, threads: usize) -> zstd_native::Compressor {
    let mut encoder = zstd_native::Compressor::new(level);
    encoder.set_workers(u32::try_from(threads).expect("a small count"));
    encoder
}

fn native_after(level: i32, dictionary: &[u8]) -> zstd_native::Compressor {
    let ready = zstd_native::EncoderDictionary::new(dictionary, level).expect("zstd-native accepts the dictionary");
    zstd_native::Compressor::with_prepared_dictionary(&ready)
}

fn mzstd(level: i32) -> mzstd::Compressor {
    let level = mzstd::Level::try_from(level).expect("mzstd accepts each level");
    mzstd::Compressor::new(EncoderConfig::default().with_level(level)).expect("mzstd accepts the settings")
}

fn mzstd_call(encoder: &mut mzstd::Compressor, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder
        .compress_to_slice(chunk, out)
        .expect("the output holds the frame")
}

fn mzstd_session(encoder: &mut mzstd::Compressor, chunk: &[u8], out: &mut [u8]) -> usize {
    let mut session = encoder.start(StreamConfig::default());
    pieces(chunk, out, |piece, out, last| {
        let end = if last { Operation::End } else { Operation::Continue };
        let progress = session.process(piece, out, end).expect("mzstd encodes each chunk");
        (progress.consumed, progress.produced, session.is_finished())
    })
}

/// The room of each frame and of the last piece of a session.
fn output(cut: usize) -> Aligned {
    Aligned::zeroed(zstd::zstd_safe::compress_bound(cut) + PIECE_BYTES)
}

/// Encodes each chunk of a rotation in turn, and gives the bytes of the frames.
fn rotate<E>(encoder: &mut E, encode: Encode<E>, chunks: &Chunks, out: &mut [u8]) -> usize {
    chunks.chunks.iter().map(|chunk| encode(encoder, chunk, out)).sum()
}

#[expect(
    clippy::print_stdout,
    reason = "the benchmark reports the bytes of each row beside Criterion"
)]
fn row<E>(
    group: &mut Group<'_>,
    codec: &str,
    level: i32,
    (chunks, dictionary): (&Chunks, &[u8]),
    encoder: E,
    encode: Encode<E>,
) {
    let label = format!("{}-l{level}", chunks.label);
    let mut decoder = Decompressor::with_dictionary(dictionary).expect("libzstd accepts the dictionary");
    group.row(
        codec,
        &label,
        (encoder, output(chunks.cut)),
        |(encoder, out)| rotate(encoder, encode, chunks, out),
        |bytes, (encoder, out)| {
            for chunk in &chunks.chunks {
                let len = encode(encoder, chunk, out);
                let decoded = decoder.decompress(&out[..len], chunks.cut);
                let decoded = decoded.expect("libzstd decodes the frame");
                assert!(decoded == *chunk, "{codec} encodes each chunk of {label}");
            }
            println!("size {GROUP}/{codec}/{label} bytes={bytes}");
        },
    );
}

fn file(file: &str) -> &'static [u8] {
    let (_, bytes) = FILES
        .iter()
        .find(|(name, _)| *name == file)
        .expect("a file of the corpus");
    bytes
}

/// Two versions of the start of a file. In the second one, each piece of 2,000 bytes loses up to 23 bytes, and comes
/// after up to four new ones.
fn versions(file: &str) -> Chunks {
    let first = &self::file(file)[..10 << 20];
    let mut both = first.to_vec();
    for (i, piece) in first.chunks(2000).enumerate() {
        both.extend_from_slice(&i.to_le_bytes()[..i % 5]);
        both.extend_from_slice(&piece[i % 24..]);
    }
    Chunks {
        label: format!("{file}-{VERSIONS}"),
        cut: both.len(),
        chunks: vec![both.leak()],
    }
}

pub(super) fn long_rows(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, GROUP);
    for chunks in ["samba", "mozilla"].map(versions) {
        group.throughput(Throughput::Bytes(u64::try_from(chunks.cut).unwrap_or(u64::MAX)));
        for level in 1..=22 {
            row(
                &mut group,
                "rscodec",
                level,
                (&chunks, &[]),
                rscodec_long(level),
                rscodec_call,
            );
            row(
                &mut group,
                "libzstd",
                level,
                (&chunks, &[]),
                libzstd_long(level),
                libzstd_call,
            );
            row(
                &mut group,
                "zstd-native",
                level,
                (&chunks, &[]),
                native_long(level),
                native_long_call,
            );
        }
    }
}

pub(super) fn thread_rows(criterion: &mut Criterion) {
    let first = file("mozilla");
    let both: &'static [u8] = [first, file("webster")].concat().leak();
    let mut group = Group::new(criterion, GROUP);
    for (name, start) in [("mozilla", 0), ("webster", first.len())] {
        for cut in [1 << 20, 4 << 20, 16 << 20, 64 << 20] {
            let Some(input) = both[start..].get(..cut) else {
                continue;
            };
            let chunks = Chunks {
                label: format!("{THREADS}-{name}-{cut}"),
                cut,
                chunks: vec![input],
            };
            group.throughput(Throughput::Bytes(u64::try_from(cut).unwrap_or(u64::MAX)));
            for threads in [1, 2, 4] {
                for level in [-5, -1].into_iter().chain(1..=22) {
                    row(
                        &mut group,
                        &format!("rscodec-{threads}"),
                        level,
                        (&chunks, &[]),
                        rscodec_parts(level, threads),
                        rscodec_threads,
                    );
                }
                // Each level can be the fastest one that writes no more bytes.
                for level in (-5..=-1).chain(1..=22) {
                    row(
                        &mut group,
                        &format!("libzstd-{threads}"),
                        level,
                        (&chunks, &[]),
                        libzstd_workers(level, threads),
                        libzstd_call,
                    );
                    row(
                        &mut group,
                        &format!("zstd-native-{threads}"),
                        level,
                        (&chunks, &[]),
                        native_workers(level, threads),
                        native_call,
                    );
                }
            }
        }
    }
}

pub(super) fn message_rows(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, GROUP);
    for cut in [256, 2 << 10, 16 << 10, 64 << 10] {
        let pieces: Vec<&'static [u8]> = file("samba").chunks_exact(cut).collect();
        // Every second piece is for the dictionary. The messages come from the whole file.
        let samples: Vec<_> = pieces.iter().copied().step_by(2).collect();
        let count = (1 << 18 >> cut.ilog2()).max(8);
        let messages = pieces.into_iter().skip(1).step_by(2);
        let messages: Vec<_> = messages.step_by(samples.len() / count).collect();
        group.throughput(Throughput::Bytes(
            u64::try_from(messages.len() * cut).unwrap_or(u64::MAX),
        ));
        let joined = samples.concat();
        let raw = &joined[joined.len() - DICTIONARY_BYTES..];
        let trained = from_samples(&samples, DICTIONARY_BYTES).expect("libzstd trains the dictionary");
        for (kind, dictionary, given) in [
            ("raw", raw, Dictionary::Raw(raw)),
            ("trained", &trained[..], Dictionary::Formatted(&trained)),
        ] {
            let chunks = Chunks {
                label: format!("{MESSAGES}-{kind}-{cut}"),
                cut,
                chunks: messages.clone(),
            };
            for level in [-5, -1].into_iter().chain(1..=22) {
                let input = (&chunks, dictionary);
                row(
                    &mut group,
                    "rscodec",
                    level,
                    input,
                    rscodec_after(level, given),
                    rscodec_call,
                );
                row(
                    &mut group,
                    "libzstd",
                    level,
                    input,
                    libzstd_after(level, dictionary),
                    libzstd_call,
                );
                row(
                    &mut group,
                    "zstd-native",
                    level,
                    input,
                    native_after(level, dictionary),
                    native_call,
                );
            }
        }
    }
}

/// The records of a file. Each one ends with `end`.
fn records(mut file: &'static [u8], end: &[u8]) -> Vec<&'static [u8]> {
    let mut records = Vec::new();
    while let Some(at) = file.windows(end.len()).position(|bytes| bytes == end) {
        let (record, rest) = file.split_at(at + end.len());
        records.push(record);
        file = rest;
    }
    records
}

#[expect(
    clippy::print_stdout,
    reason = "the benchmark reports the bytes of each row beside Criterion"
)]
pub(super) fn training_rows(criterion: &mut Criterion) {
    let index = include_bytes!("../data/json/b1-sparse-index/aws-sdk-s3.jsonl");
    let settings = Settings::new(Level::new(3).expect("rscodec encodes the level"));
    let mut group = Group::new(criterion, GROUP);
    for (name, file, end, counts) in [
        ("index", &index[..], "\n", &[100][..]),
        ("nci", file("nci"), "$$$$\n", &[100, 1000, 8000]),
        ("webster", file("webster"), "\r\n\r\n", &[100, 1000, 10_000, 100_000]),
    ] {
        // Every 13th record is a message. The samples come evenly from the others.
        let records = records(file, end.as_bytes()).into_iter().enumerate();
        let (messages, others): (Vec<_>, Vec<_>) = records.partition(|(i, _)| i % 13 == 0);
        for &count in counts {
            let samples = others.iter().step_by(others.len() / count).take(count);
            let samples: Vec<_> = samples.map(|(_, record)| *record).collect();
            let (joined, lens) = (
                samples.concat(),
                samples.iter().map(|sample| sample.len()).collect::<Vec<_>>(),
            );
            group.throughput(Throughput::Bytes(u64::try_from(joined.len()).unwrap_or(u64::MAX)));
            for size in [4 << 10, 16 << 10, DICTIONARY_BYTES] {
                let label = format!("{TRAINING}-{name}-{count}-{size}");
                let check = |codec: &str, dictionary: &[u8]| {
                    let mut encoder = rscodec_after(3, Dictionary::Formatted(dictionary));
                    let mut out = output(1 << 17);
                    let frames = messages
                        .iter()
                        .map(|(_, message)| rscodec_call(&mut encoder, message, &mut out));
                    println!("size {GROUP}/{codec}/{label} bytes={}", frames.sum::<usize>());
                };
                let words = Aligned::<u32>::zeroed(settings.train_words(size));
                group.row(
                    "rscodec",
                    &label,
                    (words, Aligned::zeroed(size)),
                    |(words, out)| train(settings, &samples, words, out).expect("rscodec trains a dictionary"),
                    |len, (_, out)| check("rscodec", &out[..len]),
                );
                group.row(
                    "libzstd",
                    &label,
                    (),
                    |()| from_continuous(&joined, &lens, size).expect("libzstd trains a dictionary"),
                    |dictionary, ()| check("libzstd", &dictionary),
                );
            }
        }
    }
}

pub(super) fn rows(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, GROUP);
    let group = &mut group;
    for chunks in CHUNKS.iter() {
        let (input, bytes) = ((chunks, &[][..]), chunks.chunks.len() * chunks.cut);
        group.throughput(Throughput::Bytes(u64::try_from(bytes).unwrap_or(u64::MAX)));
        for level in [-5, -1].into_iter().chain(1..=22) {
            row(group, "rscodec", level, input, rscodec(level), rscodec_call);
            row(group, "rscodec-session", level, input, rscodec(level), rscodec_session);
        }
        // Each level can be the fastest one that writes no more bytes.
        for level in (-5..=-1).chain(1..=22) {
            row(group, "libzstd", level, input, libzstd(level), libzstd_call);
            row(group, "libzstd-session", level, input, libzstd(level), libzstd_session);
            let native = zstd_native::Compressor::new(level);
            row(group, "zstd-native", level, input, native, native_call);
            let native = zstd_native::StreamEncoder::new(level);
            row(group, "zstd-native-session", level, input, native, native_session);
            row(group, "mzstd", level, input, mzstd(level), mzstd_call);
            row(group, "mzstd-session", level, input, mzstd(level), mzstd_session);
        }
    }
}
