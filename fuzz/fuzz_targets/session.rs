//! The session of the encoder targets.

use rscodec::stream::{Flush, Progress, Status};

/// More calls than a session needs: each call reads or writes a byte, or ends the stream.
const CALLS_MAX: usize = 1 << 20;

/// The stream of a session that gives the body to `encode` in pieces of `piece` bytes and has outputs of `output`
/// bytes. With `sync`, each piece but the last ends with a sync flush. A call after a full output gives the unread
/// input and the same flush again.
pub fn session(
    mut encode: impl FnMut(&[u8], &mut [u8], Flush) -> Progress,
    body: &[u8],
    piece: usize,
    output: usize,
    sync: bool,
) -> Vec<u8> {
    let (mut stream, mut buffer) = (Vec::new(), vec![0; output]);
    let (mut at, mut end, mut status, mut flush) = (0, 0, Status::Input, Flush::None);
    for _ in 0..CALLS_MAX {
        // A new piece follows a call that read all of its input and completed its flush.
        if status == Status::Input {
            end = (at + piece).min(body.len());
            flush = match (end == body.len(), sync) {
                (true, _) => Flush::Finish,
                (false, true) => Flush::Sync,
                (false, false) => Flush::None,
            };
        }
        let progress = encode(&body[at..end], &mut buffer, flush);
        stream.extend_from_slice(&buffer[..progress.written]);
        at += progress.read;
        status = progress.status;
        match status {
            Status::Done => {
                assert_eq!(at, body.len(), "the session reads the whole body");
                return stream;
            }
            Status::Input => assert_eq!(at, end, "a call that needs input reads all of it"),
            Status::Output => assert_eq!(progress.written, output, "a call that needs output fills it"),
        }
    }
    panic!("the session passed {CALLS_MAX} calls");
}
