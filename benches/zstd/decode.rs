//! The inputs of the decoders. libzstd 1.6.0 writes each frame at levels 1, 3, 9, and 19, with the content size and the
//! checksum. Each output has the exact content size, as an archive reader that trusts the declared size allocates it.

use core::{hint::black_box, mem::DropGuard};
use std::{io::Read, thread};

use mzstd::{DecodeOperation, DecoderStatus};
use rscodec::{
    stream::Status,
    zstd::{Decoder, Dictionary, FrameHeader, Limits, Sequence},
};
use structured_zstd::decoding::{FrameDecoder, StreamingDecoder};
use zstd::zstd_safe::CParameter;

use super::{
    Codec, PIECE_BYTES, codec,
    corpus::{Aligned, CHUNKS, FILES, INPUTS},
    encode::compressor,
    input, pieces,
    pool::{self, Pool},
    turns::{Clock, Entry, Group, Input},
};

/// The compression levels of the frames.
const LEVELS: [i32; 4] = [1, 3, 9, 19];
/// The frame of a long input on threads: the first bytes of a file that has them.
const LONG_BYTES: usize = 8 << 20;
/// Admits each window of the profile. A one-call decode uses the destination as its history.
const LIMITS: Limits = Limits {
    window_bytes_max: 1 << 30,
    work_max: u64::MAX,
};
const DECODES: &str = "each decoder decodes the frame";

pub(super) const GROUPS: [Group; 6] = [
    // The frames of the consecutive chunks of a file in turn, in one call and in pieces of 4 KiB.
    Group {
        name: "decode",
        threads: 1,
        inputs: || rotating(one_call),
    },
    Group {
        name: "decode-session",
        threads: 1,
        inputs: || rotating(session),
    },
    // The frame of the first chunk of a file, again and again.
    Group {
        name: "decode-repeated",
        threads: 1,
        inputs: || repeated(one_call),
    },
    Group {
        name: "decode-repeated-session",
        threads: 1,
        inputs: || repeated(session),
    },
    // Frames of 1 MiB and of 8 MiB on several threads: rscodec with the pool of the `zstd_threads` example.
    Group {
        name: "decode-threads2",
        threads: 2,
        inputs: threaded::<2>,
    },
    Group {
        name: "decode-threads4",
        threads: 4,
        inputs: threaded::<4>,
    },
];

/// The decoders of frames that each have this number of bytes in them.
type Decoders = fn(&[Vec<u8>], usize) -> Vec<Codec>;

/// The most that the header of a frame gives.
fn most(frames: &[Vec<u8>], bytes: impl Fn(FrameHeader) -> usize) -> usize {
    let headers = frames
        .iter()
        .map(|frame| FrameHeader::read(frame, LIMITS.window_bytes_max));
    headers
        .map(|header| bytes(header.expect("each header reads")))
        .max()
        .unwrap_or(0)
}

fn zefiro(threads: usize) -> Codec {
    let mut decoder = zefiro::Decoder::new();
    decoder.set_threads(threads);
    codec("zefiro", move |frame, out| {
        decoder.decompress_into(frame, out).expect(DECODES)
    })
}

fn one_call(frames: &[Vec<u8>], _: usize) -> Vec<Codec> {
    let mut literals = Aligned::<u8>::zeroed(most(frames, |header| header.literal_bytes_max()));
    let mut rscodec = Box::new(Decoder::new());
    let mut structured = FrameDecoder::new();
    let mut rust = rust_zstd::Decompressor::new();
    let mut native = zstd_native::Decompressor::new();
    let mut mzstd = mzstd::Decompressor::default();
    vec![
        codec("rscodec", move |frame, out| {
            let progress = rscodec
                .decode(frame, out, &mut literals, Dictionary::None, LIMITS)
                .expect(DECODES);
            assert_eq!(progress.status, Status::Done, "one call decodes the whole frame");
            progress.written
        }),
        zefiro(1),
        codec("structured-zstd", move |frame, out| {
            structured.decode_all(frame, out).expect(DECODES)
        }),
        codec("rust-zstd", move |frame, out| {
            rust.decompress_to_slice(frame, out).expect(DECODES)
        }),
        codec("zstd-native", move |frame, out| {
            native.decompress_to_slice(frame, out).expect(DECODES)
        }),
        codec("mzstd", move |frame, out| {
            mzstd.decompress_to_slice(frame, out).expect(DECODES)
        }),
    ]
}

/// A source that gives at most 4 KiB for each read.
struct Pieces<'a>(&'a [u8]);

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = buf.len().min(PIECE_BYTES);
        self.0.read(&mut buf[..len])
    }
}

fn session(frames: &[Vec<u8>], bytes: usize) -> Vec<Codec> {
    let session_bytes = |header: FrameHeader| header.session_bytes(bytes as u64).expect("each frame admits a session");
    let mut workspace = Aligned::<u8>::zeroed(most(frames, session_bytes));
    let mut rscodec = Box::new(Decoder::new());
    let mut zefiro = zefiro::Decoder::new();
    zefiro.set_threads(1);
    let mut structured = FrameDecoder::new();
    let mut rust = rust_zstd::Decompressor::new();
    let mut native = zstd_native::StreamDecoder::new();
    let mut mzstd = mzstd::Decompressor::default();
    vec![
        codec("rscodec", move |frame, out| {
            let mut session = rscodec.session(&mut workspace, Dictionary::None, out.len() as u64, LIMITS);
            let written = pieces(frame, out, |piece, out, _| {
                let progress = session.decode(piece, out, u64::MAX).expect(DECODES);
                (progress.read, progress.written, progress.status == Status::Done)
            });
            session.finish().expect("the frame ends");
            written
        }),
        codec("zefiro", move |frame, out| {
            pieces(frame, out, |piece, out, _| {
                let progress = zefiro.decompress_stream(piece, out).expect(DECODES);
                (progress.consumed(), progress.written(), progress.frame_done())
            })
        }),
        codec("structured-zstd", move |frame, out| {
            let mut reader = StreamingDecoder::new_with_decoder(Pieces(frame), &mut structured);
            let mut written = 0;
            loop {
                let end = out.len().min(written + PIECE_BYTES);
                match reader.read(&mut out[written..end]).expect(DECODES) {
                    0 => return written,
                    n => written += n,
                }
            }
        }),
        codec("rust-zstd", move |frame, out| {
            rust.reset();
            pieces(frame, out, |piece, out, _| {
                let (mut read, mut written) = (0, 0);
                let left = rust
                    .decompress_stream(piece, &mut read, out, &mut written)
                    .expect(DECODES);
                (read, written, left == 0)
            })
        }),
        codec("zstd-native", move |frame, out| {
            pieces(frame, out, |piece, out, _| {
                let progress = native.decode(piece, out).expect(DECODES);
                (progress.read, progress.written, progress.at_frame_boundary)
            })
        }),
        codec("mzstd", move |frame, out| {
            let mut session = mzstd.start();
            pieces(frame, out, |piece, out, last| {
                let end = if last {
                    DecodeOperation::Finish
                } else {
                    DecodeOperation::Process
                };
                let progress = session.process(piece, out, end).expect(DECODES);
                (
                    progress.consumed,
                    progress.produced,
                    progress.status == DecoderStatus::Finished,
                )
            })
        }),
    ]
}

/// Each decoder keeps its threads. The memory of the pool of rscodec stays until the process ends.
fn on_threads<const THREADS: usize>(frames: &[Vec<u8>], _: usize) -> Vec<Codec> {
    let literals = most(frames, |header| header.literal_bytes_max());
    let sequences = most(frames, |header| header.sequences_max());
    let workspace = || (vec![0; literals], vec![Sequence::default(); sequences]);
    let workspaces: Vec<_> = (0..pool::jobs(THREADS)).map(|_| workspace()).collect();
    let pool: &Pool<'_> = Box::leak(Box::new(Pool::new(workspaces.leak(), THREADS)));
    for _ in 1..THREADS {
        thread::spawn(|| pool.serve());
    }
    let close = DropGuard::new(pool, |pool| pool.close());
    vec![
        codec("rscodec", move |frame, out| {
            let progress = close.decode(frame, out, LIMITS).expect(DECODES);
            assert_eq!(progress.status, Status::Done, "the stages decode the whole frame");
            progress.written
        }),
        zefiro(THREADS),
    ]
}

/// Each decoder on the frames of the chunks at one level. A pass decodes about 1 MiB or more, so the clock costs nothing.
/// The frames stay until the process ends.
fn entries(clock: &mut Clock, chunks: &[&'static [u8]], level: i32, decoders: Decoders) -> Vec<Entry> {
    let mut compressor = compressor(level, &[CParameter::ChecksumFlag(true)]);
    let frames = chunks
        .iter()
        .map(|chunk| compressor.compress(chunk).expect("libzstd compresses each chunk"));
    let frames: &'static [Vec<u8>] = frames.collect::<Vec<_>>().leak();
    let turns = ((1 << 20) / (chunks.len() * chunks[0].len())).max(1);
    let entry = |(codec, mut decode): Codec| {
        let mut outputs: Vec<_> = chunks.iter().map(|chunk| vec![0; chunk.len()]).collect();
        let mut pass = move |outputs: &mut [Vec<u8>]| {
            for _ in 0..turns {
                for (frame, out) in frames.iter().zip(&mut *outputs) {
                    black_box(decode(frame, out));
                }
            }
        };
        let first = clock.time(|| pass(&mut outputs));
        assert!(
            chunks.iter().eq(&outputs),
            "{codec} reproduces each chunk at level {level}"
        );
        Entry::new(codec, level, 0, first, Box::new(move || pass(&mut outputs)))
    };
    decoders(frames, chunks[0].len()).into_iter().map(entry).collect()
}

/// An input for each level.
fn levels(chunks: impl Iterator<Item = (String, Vec<&'static [u8]>)>, decoders: Decoders) -> Vec<Input> {
    let at = |(name, chunks): (String, Vec<&'static [u8]>)| {
        LEVELS.map(|level| {
            let chunks = chunks.clone();
            input(name.clone(), move |clock| entries(clock, &chunks, level, decoders))
        })
    };
    chunks.flat_map(at).collect()
}

fn rotating(decoders: Decoders) -> Vec<Input> {
    levels(
        CHUNKS.iter().map(|input| (input.label.clone(), input.chunks.clone())),
        decoders,
    )
}

fn repeated(decoders: Decoders) -> Vec<Input> {
    levels(
        INPUTS.iter().map(|input| (input.label.clone(), vec![input.bytes])),
        decoders,
    )
}

fn threaded<const THREADS: usize>() -> Vec<Input> {
    let chunks = CHUNKS.iter().filter(|input| input.cut == 1 << 20);
    let chunks = chunks.map(|input| (input.label.clone(), input.chunks.clone()));
    let long = FILES.iter().filter(|(_, bytes)| bytes.len() >= LONG_BYTES);
    let long = long.map(|(name, bytes)| (format!("{name}-{LONG_BYTES}"), vec![&bytes[..LONG_BYTES]]));
    levels(chunks.chain(long), on_threads::<THREADS>)
}
