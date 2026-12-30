//! The inputs of the encoders. rscodec, libzstd 1.6.0, zstd-native, and mzstd encode each one at each level, with an encoder
//! that they keep. The rivals write the bytes of libzstd. libzstd decodes each frame back to its chunk before the timing.

use core::{hint::black_box, ops::Deref};
use std::thread;

use mzstd::{
    EncoderConfig, LdmParams, LongDistanceMatching, Operation, StreamConfig,
    compressor::parallel::{ParallelCompressor, ParallelConfig, TaskCount},
    dictionary::DictionaryBuilder,
};
use rscodec::{
    stream::Status,
    zstd::{Dictionary, Encoder, EncoderDictionary, Flush, Level, Settings, train},
};
use zstd::{
    bulk::{Compressor, Decompressor},
    dict::{self, from_continuous, from_samples},
    zstd_safe::{CParameter, InBuffer, OutBuffer, compress_bound, zstd_sys::ZSTD_EndDirective},
};
use zstd_native::EndOp;

use super::{
    Codec, PIECE_BYTES, codec,
    corpus::{Aligned, FILES},
    input, parts, pieces,
    turns::{Clock, Entry, Group, Input},
};

/// The bytes of a dictionary, which is the default of the `zstd` command.
const DICTIONARY_BYTES: usize = 110 << 10;
const FRAME: &str = "the output holds the frame";
const WORKSPACE: &str = "a workspace of the size that it gives";

/// The slowest inputs come first, so that no CPU waits for them at the end.
pub(super) const GROUPS: [Group; 8] = [
    // Long-distance matching with a window of 128 MiB.
    Group {
        name: "long",
        threads: 1,
        inputs: versions,
    },
    // One call for each chunk of a file.
    Group {
        name: "frame",
        threads: 1,
        inputs: || files(&[512, 4 << 10, 16 << 10, 64 << 10, 256 << 10, 1 << 20], frame),
    },
    // The same in pieces of 4 KiB.
    Group {
        name: "session",
        threads: 1,
        inputs: || files(&[512, 4 << 10, 64 << 10, 1 << 20], session),
    },
    // Messages with a prepared dictionary from other parts of the same file. It is raw, or libzstd trains it.
    Group {
        name: "raw",
        threads: 1,
        inputs: || messages(false),
    },
    Group {
        name: "trained",
        threads: 1,
        inputs: || messages(true),
    },
    // The training of a dictionary from the records of a file.
    Group {
        name: "training",
        threads: 1,
        inputs: training,
    },
    // One frame on several threads: rscodec with the pool of the `zstd_parts` example.
    Group {
        name: "threads2",
        threads: 2,
        inputs: threaded::<2>,
    },
    Group {
        name: "threads4",
        threads: 4,
        inputs: threaded::<4>,
    },
];

fn settings(level: i32) -> Settings {
    Settings::new(Level::new(level).expect("rscodec encodes the level"))
}

fn rscodec<D, B>(mut encoder: Encoder<Aligned<u32>, D>) -> Codec
where
    D: Deref<Target = EncoderDictionary<B>> + 'static,
    B: AsRef<[u32]>,
{
    codec("rscodec", move |chunk, out| encoder.frame(chunk, out).expect(FRAME))
}

pub(super) fn compressor(level: i32, parameters: &[CParameter]) -> Compressor<'static> {
    let mut encoder = Compressor::new(level).expect("libzstd accepts each level");
    for &parameter in parameters {
        encoder.set_parameter(parameter).expect("libzstd has the parameter");
    }
    encoder
}

fn libzstd(mut encoder: Compressor<'static>) -> Codec {
    codec("libzstd", move |chunk, out| {
        encoder.compress_to_buffer(chunk, &mut out[..]).expect(FRAME)
    })
}

fn native(mut encoder: zstd_native::Compressor) -> Codec {
    codec("zstd-native", move |chunk, out| {
        encoder.compress_to_slice(chunk, out).expect(FRAME)
    })
}

fn config(level: i32) -> EncoderConfig {
    EncoderConfig::default().with_level(mzstd::Level::try_from(level).expect("mzstd accepts each level"))
}

fn mzstd(config: EncoderConfig) -> Codec {
    let mut encoder = mzstd::Compressor::new(config).expect("mzstd accepts the settings");
    codec("mzstd", move |chunk, out| {
        encoder.compress_to_slice(chunk, out).expect(FRAME)
    })
}

fn frame(level: i32) -> Vec<Codec> {
    let settings = settings(level);
    let words = Aligned::zeroed(settings.frame_words());
    vec![
        rscodec(Encoder::new(settings, words).expect(WORKSPACE)),
        libzstd(compressor(level, &[])),
        native(zstd_native::Compressor::new(level)),
        mzstd(config(level)),
    ]
}

fn session(level: i32) -> Vec<Codec> {
    let settings = settings(level);
    let words = Aligned::<u32>::zeroed(settings.session_words());
    let mut rscodec = Encoder::new(settings, words).expect(WORKSPACE);
    let mut libzstd = compressor(level, &[]);
    let mut native = zstd_native::StreamEncoder::new(level);
    let mut mzstd = mzstd::Compressor::new(config(level)).expect("mzstd accepts the settings");
    vec![
        codec("rscodec", move |chunk, out| {
            rscodec.reset(None);
            pieces(chunk, out, |piece, out, last| {
                let flush = if last { Flush::Finish } else { Flush::None };
                let progress = rscodec
                    .encode(piece, out, flush)
                    .expect("the workspace holds a session");
                (progress.read, progress.written, progress.status == Status::Done)
            })
        }),
        codec("libzstd", move |chunk, out| {
            use ZSTD_EndDirective::{ZSTD_e_continue, ZSTD_e_end};
            pieces(chunk, out, |piece, out, last| {
                let end = if last { ZSTD_e_end } else { ZSTD_e_continue };
                let (mut input, mut output) = (InBuffer::around(piece), OutBuffer::around(out));
                let left = libzstd.context_mut().compress_stream2(&mut output, &mut input, end);
                (
                    input.pos(),
                    output.pos(),
                    left.expect("libzstd encodes each chunk") == 0 && last,
                )
            })
        }),
        codec("zstd-native", move |chunk, out| {
            pieces(chunk, out, |piece, out, last| {
                let end = if last { EndOp::End } else { EndOp::Continue };
                let progress = native
                    .compress(piece, out, end)
                    .expect("zstd-native encodes each chunk");
                (progress.read, progress.written, progress.remaining == 0 && last)
            })
        }),
        codec("mzstd", move |chunk, out| {
            let mut session = mzstd.start(StreamConfig::default());
            pieces(chunk, out, |piece, out, last| {
                let end = if last { Operation::End } else { Operation::Continue };
                let progress = session.process(piece, out, end).expect("mzstd encodes each chunk");
                (progress.consumed, progress.produced, session.is_finished())
            })
        }),
    ]
}

fn after(level: i32, dictionary: &[u8], given: Dictionary<'_>) -> Vec<Codec> {
    let settings = settings(level);
    let words = Aligned::zeroed(settings.dictionary_words(DICTIONARY_BYTES));
    let ready = EncoderDictionary::new(settings, given, words).expect("a dictionary that follows RFC 8878");
    let words = Aligned::zeroed(ready.encoder_words());
    let rscodec = rscodec(Encoder::with_dictionary(Box::new(ready), words).expect(WORKSPACE));
    let ready = Box::leak(Box::new(dict::EncoderDictionary::copy(dictionary, level)));
    let libzstd = libzstd(Compressor::with_prepared_dictionary(ready).expect("libzstd accepts the dictionary"));
    let ready = zstd_native::EncoderDictionary::new(dictionary, level).expect("zstd-native accepts the dictionary");
    let native = native(zstd_native::Compressor::with_prepared_dictionary(&ready));
    let ready = DictionaryBuilder::new(dictionary).with_config(config(level)).build();
    let ready = ready.expect("mzstd accepts the dictionary");
    let mut mzstd = mzstd::Compressor::new(config(level)).expect("mzstd accepts the settings");
    let mzstd = codec("mzstd", move |chunk, out| {
        mzstd
            .compress_with_dictionary_to_slice(&ready, chunk, out)
            .expect(FRAME)
    });
    vec![rscodec, libzstd, native, mzstd]
}

fn long(level: i32) -> Vec<Codec> {
    let mut settings = settings(level);
    settings.long_distance = true;
    settings.window_bits = 27;
    let words = Aligned::zeroed(settings.frame_words());
    let parameters = [CParameter::EnableLongDistanceMatching(true), CParameter::WindowLog(27)];
    let mut native = zstd_native::StreamEncoder::new(level);
    native.set_long_distance_matching(true);
    native.set_window_log(27).expect("zstd-native has the window");
    let mut codecs = vec![
        rscodec(Encoder::new(settings, words).expect(WORKSPACE)),
        libzstd(compressor(level, &parameters)),
        codec("zstd-native", move |chunk, out| {
            let progress = native.compress(chunk, out, EndOp::End).expect(FRAME);
            assert_eq!(progress.remaining, 0, "one call encodes the whole chunk");
            progress.written
        }),
    ];
    // Before 0.2.20, its frames are wrong at levels 1 and 2. Its window grows to 128 MiB.
    if level > 2 {
        let far = LongDistanceMatching::Enabled(LdmParams::default());
        codecs.push(mzstd(config(level).with_long_distance_matching(far)));
    }
    codecs
}

fn on_threads(level: i32, threads: usize) -> Vec<Codec> {
    let settings = settings(level);
    let encoders = (0..threads).map(|_| Encoder::new(settings, vec![0; settings.frame_words()]).expect(WORKSPACE));
    let mut encoders: Vec<Encoder<Vec<u32>>> = encoders.collect();
    let workers = u32::try_from(threads).expect("a small count");
    let mut native = zstd_native::Compressor::new(level);
    native.set_workers(workers);
    let mut mzstd =
        ParallelCompressor::new(config(level), ParallelConfig::default()).expect("mzstd accepts the settings");
    vec![
        codec("rscodec", move |chunk, out| {
            parts::encode(&mut encoders, settings, chunk, out).expect("the output holds the parts")
        }),
        libzstd(compressor(level, &[CParameter::NbWorkers(workers)])),
        self::native(native),
        codec("mzstd", move |chunk, out| {
            let mut batch = mzstd.prepare_slice(chunk, TaskCount::try_from(threads).expect("a small count"));
            thread::scope(|scope| {
                let mut tasks = batch.take_tasks().into_iter();
                let own = tasks.next();
                for task in tasks {
                    scope.spawn(|| task.run());
                }
                own.expect("a batch has a task").run();
            });
            out.clear();
            batch.finish_into(out).expect("mzstd encodes each chunk");
            out.len()
        }),
    ]
}

/// The levels up to `last`. Zero is the name of level 3 in libzstd.
fn levels(last: i32) -> impl Iterator<Item = i32> {
    (-10..=last).filter(|&level| level != 0)
}

/// Each codec at each level.
fn entries(
    clock: &mut Clock,
    chunks: &[&'static [u8]],
    dictionary: &[u8],
    levels: impl Iterator<Item = i32>,
    codecs: impl Fn(i32) -> Vec<Codec>,
) -> Vec<Entry> {
    let mut decoder = Decompressor::with_dictionary(dictionary).expect("libzstd accepts the dictionary");
    let longest = chunks.iter().map(|chunk| chunk.len()).max().unwrap_or(0);
    let mut entries = Vec::new();
    for level in levels {
        for (codec, mut encode) in codecs(level) {
            let mut out = vec![0; compress_bound(longest) + PIECE_BYTES];
            let mut frames = Vec::new();
            let first = clock.time(|| {
                for chunk in chunks {
                    let len = encode(chunk, &mut out);
                    frames.push(out[..len].to_vec());
                }
            });
            for (chunk, frame) in chunks.iter().zip(&frames) {
                let decoded = decoder.decompress(frame, chunk.len());
                assert!(
                    decoded.is_ok_and(|decoded| decoded == *chunk),
                    "{codec} writes a wrong frame at level {level}"
                );
            }
            let bytes = frames.iter().map(Vec::len).sum();
            let chunks = chunks.to_vec();
            let pass = move || {
                for chunk in &chunks {
                    black_box(encode(chunk, &mut out));
                }
            };
            entries.push(Entry::new(codec, level, bytes, first, Box::new(pass)));
        }
    }
    entries
}

/// The first MiB of each file, in chunks of each size.
fn files(cuts: &[usize], codecs: fn(i32) -> Vec<Codec>) -> Vec<Input> {
    let mut inputs = Vec::new();
    for (name, bytes) in FILES.iter() {
        let bytes: &'static [u8] = &bytes[..bytes.len().min(1 << 20)];
        for &cut in cuts.iter().filter(|&&cut| cut <= bytes.len()) {
            let chunks: Vec<_> = bytes.chunks_exact(cut).collect();
            let entries = move |clock: &mut Clock| entries(clock, &chunks, &[], levels(19), codecs);
            inputs.push(input(format!("{name}-{cut}"), entries));
        }
    }
    inputs
}

fn file(file: &str) -> &'static [u8] {
    let (_, bytes) = FILES
        .iter()
        .find(|(name, _)| *name == file)
        .expect("a file of the corpus");
    bytes
}

/// Every second piece of a file is for the dictionary. The messages come from the whole file.
fn messages(trained: bool) -> Vec<Input> {
    let message = |cut: usize| {
        input(format!("samba-{cut}"), move |clock| {
            let pieces: Vec<&'static [u8]> = file("samba").chunks_exact(cut).collect();
            let samples: Vec<_> = pieces.iter().copied().step_by(2).collect();
            let count = (1 << 18 >> cut.ilog2()).max(8);
            let messages = pieces.into_iter().skip(1).step_by(2);
            let messages: Vec<_> = messages.step_by(samples.len() / count).collect();
            let dictionary = if trained {
                from_samples(&samples, DICTIONARY_BYTES).expect("libzstd trains the dictionary")
            } else {
                let joined = samples.concat();
                joined[joined.len() - DICTIONARY_BYTES..].to_vec()
            };
            entries(clock, &messages, &dictionary, levels(19), |level| {
                let given = if trained {
                    Dictionary::Formatted(&dictionary)
                } else {
                    Dictionary::Raw(&dictionary)
                };
                after(level, &dictionary, given)
            })
        })
    };
    [256, 2 << 10, 16 << 10, 64 << 10].map(message).into()
}

/// Two versions of the first 10 MiB of a file, so a repeat is past the window of each level. In the second one, each piece of
/// 2,000 bytes loses up to 23 bytes, and comes after up to four new ones.
fn versions() -> Vec<Input> {
    let both = |name: &'static str| {
        input(name.to_owned(), move |clock| {
            let first = &file(name)[..10 << 20];
            let mut both = first.to_vec();
            for (i, piece) in first.chunks(2000).enumerate() {
                both.extend_from_slice(&i.to_le_bytes()[..i % 5]);
                both.extend_from_slice(&piece[i % 24..]);
            }
            entries(clock, &[both.leak()], &[], 1..=19, long)
        })
    };
    ["samba", "mozilla"].map(both).into()
}

fn threaded<const THREADS: usize>() -> Vec<Input> {
    let mut inputs = Vec::new();
    for name in ["mozilla", "samba", "webster"] {
        for cut in [1 << 20, 4 << 20, 16 << 20] {
            let entries = move |clock: &mut Clock| {
                entries(clock, &[&file(name)[..cut]], &[], levels(12), |level| {
                    on_threads(level, THREADS)
                })
            };
            inputs.push(input(format!("{name}-{cut}"), entries));
        }
    }
    inputs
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

/// The samples come evenly from the records of a file. zstd-native and mzstd train no dictionary.
fn training() -> Vec<Input> {
    let index = include_bytes!("../data/json/b1-sparse-index/aws-sdk-s3.jsonl");
    let mut inputs = Vec::new();
    for (name, file, end, counts) in [
        ("index", &index[..], "\n", &[100][..]),
        ("nci", file("nci"), "$$$$\n", &[100, 1000, 8000]),
        ("webster", file("webster"), "\r\n\r\n", &[100, 1000, 10_000, 100_000]),
    ] {
        for &count in counts {
            for size in [4 << 10, 16 << 10, DICTIONARY_BYTES] {
                inputs.push(input(format!("{name}-{count}-{size}"), move |clock| {
                    let records = records(file, end.as_bytes());
                    let samples: Vec<_> = records
                        .iter()
                        .copied()
                        .step_by(records.len() / count)
                        .take(count)
                        .collect();
                    let (joined, lens) = (
                        samples.concat(),
                        samples.iter().map(|sample| sample.len()).collect::<Vec<_>>(),
                    );
                    let settings = settings(3);
                    let mut words = Aligned::<u32>::zeroed(settings.train_words(size));
                    let mut out = vec![0; size];
                    let mut rscodec = move || {
                        let len = train(settings, &samples, &mut words, &mut out);
                        black_box(len.expect("rscodec trains a dictionary"));
                    };
                    let mut libzstd = move || {
                        let dictionary = from_continuous(&joined, &lens, size);
                        black_box(dictionary.expect("libzstd trains a dictionary"));
                    };
                    vec![
                        Entry::new("rscodec", 3, 0, clock.time(&mut rscodec), Box::new(rscodec)),
                        Entry::new("libzstd", 3, 0, clock.time(&mut libzstd), Box::new(libzstd)),
                    ]
                }));
            }
        }
    }
    inputs
}
