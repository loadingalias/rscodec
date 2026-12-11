//! One Brotli measurement for a file range or a rotation of consecutive chunks.

use core::{error::Error, time::Duration};
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

use super::{
    Aligned, BUFFER_BYTES, BurliEncode, BurliSession, ENCODE_WINDOW, Encode, GoogleEncode, MbrotliEncode,
    RscodecEncode, Session, bound, check_stream,
    corpus::{CUTS, rotation_chunks},
    drive,
};

pub(super) const USAGE: &str = "use --once <encode|session> <rscodec|mbrotli|burli|google> <quality> <file> <bytes> [offset|rotation] [--vs <codec> <quality>]..., or give a Criterion filter for qualification";

enum Mode {
    Encode,
    Session,
}

fn measure(inputs: &[Aligned], mut encode: impl FnMut(&[u8], &mut [u8]) -> usize) -> (usize, Duration) {
    let mut outputs: Vec<_> = inputs
        .iter()
        .map(|input| (Aligned::zeroed(bound(input.len())), 0))
        .collect();
    // Touch the output pages before the timer starts.
    for (out, _) in &mut outputs {
        out.fill(0xa5);
        core::hint::black_box(out.as_mut());
    }
    // A retained encoder has its tables: an untimed encode of the last chunk builds them. Without it, an encoder that
    // builds its tables at its first call pays for them inside the first of the two chunks at 1 MiB.
    if let (Some(input), Some((out, _))) = (inputs.last(), outputs.last_mut()) {
        encode(input, out);
    }
    let start = Instant::now();
    for (input, (out, len)) in inputs.iter().zip(&mut outputs) {
        *len = encode(input, out);
    }
    let elapsed = start.elapsed();
    let mut total = 0;
    for (input, (out, len)) in inputs.iter().zip(outputs) {
        check_stream(&out[..len], input);
        total += len;
    }
    (total, elapsed)
}

fn encode<E: Encode, S: Session>(
    mode: Mode,
    quality: u8,
    inputs: &[Aligned],
) -> Result<(usize, Duration), &'static str> {
    let unsupported = "the selected encoder does not support this quality";
    Ok(match mode {
        Mode::Encode => {
            let mut encoder = E::new(quality, ENCODE_WINDOW).ok_or(unsupported)?;
            measure(inputs, |input, out| encoder.encode(input, out))
        }
        Mode::Session => {
            let mut encoder = S::new(quality, ENCODE_WINDOW).ok_or(unsupported)?;
            let mut piece = Aligned::zeroed(BUFFER_BYTES);
            measure(inputs, |input, out| drive(&mut encoder, input, &mut piece, out))
        }
    })
}

#[expect(clippy::print_stdout, reason = "the benchmark reports one verified measurement")]
pub(super) fn run(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    let [mode, codec, quality, path, bytes, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let op = mode.to_str().ok_or(USAGE)?;
    let mode = match op {
        "encode" => Mode::Encode,
        "session" => Mode::Session,
        _ => return Err(USAGE.into()),
    };
    let codec = codec.to_str().ok_or(USAGE)?;
    let quality = quality.to_str().ok_or(USAGE)?.parse::<u8>()?;
    if quality > 11 {
        return Err("Brotli quality must be between 0 and 11".into());
    }
    let bytes = bytes.to_str().ok_or(USAGE)?.parse::<usize>()?;
    if bytes > 1 << 20 {
        return Err("the largest development chunk is 1 MiB".into());
    }
    let mut file = File::open(path)?;
    let (offset, count) = match rest {
        [] => (0, 1),
        [value] if value == "rotation" => {
            if !CUTS.contains(&bytes) {
                return Err("a rotation uses chunks of 512, 4096, 65536, or 1048576 bytes".into());
            }
            let size = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
            let count = rotation_chunks(size, bytes);
            if count < 2 {
                return Err("a rotation needs two complete chunks in the file".into());
            }
            (0, count)
        }
        [value] => (value.to_str().ok_or(USAGE)?.parse::<u64>()?, 1),
        _ => return Err(USAGE.into()),
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut inputs = Vec::with_capacity(count);
    for _ in 0..count {
        let mut input = Aligned::zeroed(bytes);
        file.read_exact(&mut input)?;
        inputs.push(input);
    }
    let (written, elapsed) = match codec {
        "rscodec" => encode::<RscodecEncode, RscodecEncode>(mode, quality, &inputs)?,
        "mbrotli" => encode::<MbrotliEncode, MbrotliEncode>(mode, quality, &inputs)?,
        "burli" => encode::<BurliEncode, BurliSession>(mode, quality, &inputs)?,
        "google" => encode::<GoogleEncode, GoogleEncode>(mode, quality, &inputs)?,
        _ => return Err(USAGE.into()),
    };
    println!(
        "{op} {codec} quality={quality} offset={offset} input_bytes={} output_bytes={written} elapsed_ns={} iterations=1 chunks={count}",
        bytes * count,
        elapsed.as_nanos()
    );
    Ok(())
}
