//! The encode rows. A row encodes the chunks of one rotation in turn, in one call or in pieces of 4 KiB, with an
//! encoder that it retains. libzstd 1.6.0 is the rival, at its fastest level that writes no more bytes than rscodec.
//! Each row prints the bytes of its frames, and libzstd decodes each frame back to its chunk before the timing.

use criterion::{Criterion, Throughput};
use rscodec::{
    stream::Status,
    zstd::{Encoder, Flush, Level, Settings},
};
use zstd::{
    bulk::Compressor,
    zstd_safe::{InBuffer, OutBuffer, zstd_sys::ZSTD_EndDirective},
};

use super::{
    PIECE_BYTES,
    common::Group,
    corpus::{Aligned, CHUNKS, Chunks},
};

/// The group of these rows.
pub(super) const GROUP: &str = "zstd-encode";
/// The levels of rscodec.
const LEVELS: [i32; 14] = [-5, -1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
/// The levels of libzstd that can be the fastest with as few bytes.
const RIVAL_LEVELS: [i32; 18] = [-5, -4, -3, -2, -1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];

type Rscodec = Encoder<Aligned<u32>>;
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

fn rscodec_call(encoder: &mut Rscodec, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder.frame(chunk, out).expect("the output holds the frame")
}

fn libzstd_call(encoder: &mut Libzstd, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder
        .compress_to_buffer(chunk, out)
        .expect("the output holds the frame")
}

fn rscodec_session(encoder: &mut Rscodec, chunk: &[u8], out: &mut [u8]) -> usize {
    encoder.reset(None);
    let (mut read, mut written) = (0, 0);
    loop {
        let piece = &chunk[read..chunk.len().min(read + PIECE_BYTES)];
        let last = read + piece.len() == chunk.len();
        let flush = if last { Flush::Finish } else { Flush::None };
        let progress = encoder.encode(piece, &mut out[written..written + PIECE_BYTES], flush);
        let progress = progress.expect("the workspace holds a session");
        read += progress.read;
        written += progress.written;
        if progress.status == Status::Done {
            return written;
        }
    }
}

fn libzstd_session(encoder: &mut Libzstd, chunk: &[u8], out: &mut [u8]) -> usize {
    let (mut read, mut written) = (0, 0);
    loop {
        let piece = &chunk[read..chunk.len().min(read + PIECE_BYTES)];
        let last = read + piece.len() == chunk.len();
        let end = if last {
            ZSTD_EndDirective::ZSTD_e_end
        } else {
            ZSTD_EndDirective::ZSTD_e_continue
        };
        let mut input = InBuffer::around(piece);
        let mut output = OutBuffer::around(&mut out[written..written + PIECE_BYTES]);
        let left = encoder.context_mut().compress_stream2(&mut output, &mut input, end);
        read += input.pos();
        written += output.pos();
        if left.expect("libzstd encodes each chunk") == 0 && last {
            return written;
        }
    }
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
fn row<E>(group: &mut Group<'_>, codec: &str, level: i32, chunks: &Chunks, new: fn(i32) -> E, encode: Encode<E>) {
    let label = format!("{}-l{level}", chunks.label);
    group.row(
        codec,
        &label,
        (new(level), output(chunks.cut)),
        |(encoder, out)| rotate(encoder, encode, chunks, out),
        |bytes, (encoder, out)| {
            for chunk in &chunks.chunks {
                let len = encode(encoder, chunk, out);
                let decoded = zstd::bulk::decompress(&out[..len], chunks.cut).expect("libzstd decodes the frame");
                assert!(decoded == *chunk, "{codec} encodes each chunk of {label}");
            }
            println!("size {GROUP}/{codec}/{label} bytes={bytes}");
        },
    );
}

pub(super) fn rows(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, GROUP);
    for chunks in CHUNKS.iter() {
        let bytes = chunks.chunks.len() * chunks.cut;
        group.throughput(Throughput::Bytes(u64::try_from(bytes).unwrap_or(u64::MAX)));
        for level in LEVELS {
            row(&mut group, "rscodec", level, chunks, rscodec, rscodec_call);
            row(&mut group, "rscodec-session", level, chunks, rscodec, rscodec_session);
        }
        for level in RIVAL_LEVELS {
            row(&mut group, "libzstd", level, chunks, libzstd, libzstd_call);
            row(&mut group, "libzstd-session", level, chunks, libzstd, libzstd_session);
        }
    }
}
