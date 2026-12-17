use rscodec::{
    deflate::{Decoder, Error},
    stream::{Progress, Status},
};

/// These slices keep each call in the checked loops of the decoder.
const INPUT_BYTES: usize = 7;
const OUTPUT_BYTES: usize = 13;

fn checked_decode(stream: &[u8], out: &mut [u8]) -> Result<Progress, Error> {
    let mut decoder = Decoder::new();
    let (mut read, mut written) = (0, 0);
    let mut end = INPUT_BYTES.min(stream.len());
    loop {
        let limit = (written + OUTPUT_BYTES).min(out.len());
        let step = decoder.decode(&stream[read..end], &mut out[written..limit])?;
        read += step.read;
        written += step.written;
        match step.status {
            Status::Input if end < stream.len() => {
                assert_eq!(read, end, "the decoder consumed the input piece");
                end = (end + INPUT_BYTES).min(stream.len());
            }
            Status::Output if written < out.len() => {
                assert_eq!(written, limit, "the decoder filled the output piece");
            }
            status => return Ok(Progress { read, written, status }),
        }
    }
}

/// Compares the output and the stream boundary, or the refusal and its offset.
pub(crate) fn agrees_with_checked(stream: &[u8], capacity: usize) -> bool {
    let mut whole = vec![0; capacity];
    let mut pieces = vec![0; capacity];
    match (
        Decoder::new().decode(stream, &mut whole),
        checked_decode(stream, &mut pieces),
    ) {
        (Ok(a), Ok(b)) => {
            // A prior input piece can leave bytes in the bit buffer when the output fills.
            a.status == b.status
                && (a.status == Status::Output || a.read == b.read)
                && whole[..a.written] == pieces[..b.written]
        }
        (Err(a), Err(b)) => a == b,
        _ => false,
    }
}
