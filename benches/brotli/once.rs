//! One Brotli encode from a selected file range. Setup and verification run outside the measurement.

use core::{error::Error, time::Duration};
use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

use super::{
    Aligned, BUFFER_BYTES, BurliEncode, BurliSession, ENCODE_WINDOW, Encode, GoogleEncode, MbrotliEncode,
    RscodecEncode, Session, bound, check_stream, drive,
};

pub(super) const USAGE: &str = "use --once <encode|session> <rscodec|mbrotli|burli|google> <quality> <file> <bytes> [offset], or give a Criterion filter for qualification";

enum Mode {
    Encode,
    Session,
}

fn measure<T>(operation: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let output = operation();
    (output, start.elapsed())
}

fn encode<E: Encode, S: Session>(mode: Mode, quality: u8, input: &[u8]) -> Result<(usize, Duration), &'static str> {
    let mut out = Aligned::zeroed(bound(input.len()));
    let unsupported = "the selected encoder does not support this quality";
    let (len, elapsed) = match mode {
        Mode::Encode => {
            let mut encoder = E::new(quality, ENCODE_WINDOW).ok_or(unsupported)?;
            measure(|| encoder.encode(input, &mut out))
        }
        Mode::Session => {
            let mut encoder = S::new(quality, ENCODE_WINDOW).ok_or(unsupported)?;
            let mut piece = Aligned::zeroed(BUFFER_BYTES);
            measure(|| drive(&mut encoder, input, &mut piece, &mut out))
        }
    };
    check_stream(&out[..len], input);
    Ok((len, elapsed))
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
    let offset = match rest {
        [] => 0,
        [value] => value.to_str().ok_or(USAGE)?.parse::<u64>()?,
        _ => return Err(USAGE.into()),
    };
    if bytes > 1 << 20 {
        return Err("the largest development input is 1 MiB".into());
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut input = Aligned::zeroed(bytes);
    file.read_exact(&mut input)?;
    let (written, elapsed) = match codec {
        "rscodec" => encode::<RscodecEncode, RscodecEncode>(mode, quality, &input)?,
        "mbrotli" => encode::<MbrotliEncode, MbrotliEncode>(mode, quality, &input)?,
        "burli" => encode::<BurliEncode, BurliSession>(mode, quality, &input)?,
        "google" => encode::<GoogleEncode, GoogleEncode>(mode, quality, &input)?,
        _ => return Err(USAGE.into()),
    };
    println!(
        "{op} {codec} quality={quality} offset={offset} input_bytes={bytes} output_bytes={written} elapsed_ns={} iterations=1",
        elapsed.as_nanos()
    );
    Ok(())
}
