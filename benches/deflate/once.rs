//! Rounds over the raw DEFLATE rotation of one file with one decoder, for `perf` and paired runs. It builds only the
//! selected rotation, so a profile holds the decoder and not the setup of every row.

use core::{error::Error, hint::black_box, time::Duration};
use std::{ffi::OsString, fs, time::Instant};

use super::{
    Aligned, CHECK_LEVEL, Format, LibdeflateDecode, MARGIN, RscodecDecode, RscodecSession, SiroccoDecode,
    SiroccoDecodeSession, WINDOW_BYTES, ZenflateDecode, ZenflateSession, ZlibRsEncode,
    codecs::{Decode, Session},
    corpus::{CUTS, rotation_chunks},
    drive, encoded,
};

pub(super) const USAGE: &str = "use --once <decode|session> <rscodec|sirocco|zenflate|libdeflate> <level> <file> <bytes> <rounds>, or give a Criterion filter for qualification";

/// The streams of one rotation, each beside its chunk.
type Rotation<'f> = [(&'f [u8], Aligned)];

fn decode<D: Decode>(chunks: &Rotation<'_>, cut: usize, rounds: usize) -> Option<Duration> {
    let mut decoder = D::new(Format::Raw)?;
    let mut out = Aligned::zeroed(cut + MARGIN);
    for (chunk, stream) in chunks {
        assert!(
            decoder.decode(stream, &mut out) == *chunk,
            "each stream decodes to its chunk"
        );
    }
    let start = Instant::now();
    for _ in 0..rounds {
        for (_, stream) in chunks {
            black_box(decoder.decode(black_box(stream), &mut out).len());
        }
    }
    Some(start.elapsed())
}

fn session<S: Session>(chunks: &Rotation<'_>, cut: usize, rounds: usize) -> Option<Duration> {
    let mut session = S::new(Format::Raw, CHECK_LEVEL)?;
    let (mut window, mut out) = (Aligned::zeroed(WINDOW_BYTES), Aligned::zeroed(cut));
    for (chunk, stream) in chunks {
        let len = drive(&mut session, stream, &mut window, &mut out);
        assert!(out[..len] == **chunk, "each stream decodes to its chunk");
    }
    let start = Instant::now();
    for _ in 0..rounds {
        for (_, stream) in chunks {
            black_box(drive(&mut session, black_box(stream), &mut window, &mut out));
        }
    }
    Some(start.elapsed())
}

#[expect(clippy::print_stdout, reason = "the benchmark reports one verified measurement")]
pub(super) fn run(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    let [mode, codec, level, path, cut, rounds] = args else {
        return Err(USAGE.into());
    };
    let [mode, codec, level, cut, rounds] = [mode, codec, level, cut, rounds].map(|arg| arg.to_str().ok_or(USAGE));
    let (mode, codec) = (mode?, codec?);
    let (level, cut, rounds) = (level?.parse::<u8>()?, cut?.parse::<usize>()?, rounds?.parse::<usize>()?);
    if !CUTS.contains(&cut) {
        return Err("a rotation uses chunks of 512, 4096, 65536, or 1048576 bytes".into());
    }
    let file = fs::read(path)?;
    let count = rotation_chunks(file.len(), cut);
    if count < 2 {
        return Err("a rotation needs two complete chunks in the file".into());
    }
    let chunks: Vec<_> = file
        .chunks_exact(cut)
        .take(count)
        .map(|chunk| {
            let (_, stream) = encoded::<ZlibRsEncode>(Format::Raw, level, chunk).ok_or("zlib-rs writes raw DEFLATE")?;
            Ok::<_, &str>((chunk, Aligned::new(&stream)))
        })
        .collect::<Result<_, _>>()?;
    let elapsed = match (mode, codec) {
        ("decode", "rscodec") => decode::<RscodecDecode>(&chunks, cut, rounds),
        ("decode", "sirocco") => decode::<SiroccoDecode>(&chunks, cut, rounds),
        ("decode", "zenflate") => decode::<ZenflateDecode>(&chunks, cut, rounds),
        ("decode", "libdeflate") => decode::<LibdeflateDecode>(&chunks, cut, rounds),
        ("session", "rscodec") => session::<RscodecSession>(&chunks, cut, rounds),
        ("session", "sirocco") => session::<SiroccoDecodeSession>(&chunks, cut, rounds),
        ("session", "zenflate") => session::<ZenflateSession>(&chunks, cut, rounds),
        _ => return Err(USAGE.into()),
    }
    .ok_or("the decoder supports raw DEFLATE")?;
    println!(
        "{mode} {codec} level={level} cut={cut} chunks={count} rounds={rounds} elapsed_ns={}",
        elapsed.as_nanos()
    );
    Ok(())
}
