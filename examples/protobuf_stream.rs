//! Copy the `data` of each `ReadResponse` in a gRPC response body from standard input to standard output.
//!
//! `message ReadResponse { bytes data = 10; }`

use core::error::Error;
use std::io::{self, Read as _, Write as _};

use rscodec::protobuf::Session;

fn main() -> Result<(), Box<dyn Error>> {
    let (mut body, mut out) = (io::stdin().lock(), io::stdout().lock());
    let mut buffer = [0; 1 << 14];
    // A gRPC message has a prefix: one byte for the compression, and the length in four bytes.
    let mut prefix = [0; 5];
    while body.read(&mut prefix[..1])? == 1 {
        body.read_exact(&mut prefix[1..])?;
        let [0, len @ ..] = prefix else {
            return Err("a compressed message".into());
        };
        let len = u32::from_be_bytes(len) as usize;
        let mut session = Session::new(len);
        let mut left = len;
        while left > 0 {
            let count = body.read(&mut buffer[..left.min(1 << 14)])?;
            if count == 0 {
                break;
            }
            left -= count;
            let mut piece = &buffer[..count];
            while let Some(part) = session.next(&mut piece)? {
                if part.number() == 10 {
                    out.write_all(part.bytes()?)?;
                }
            }
        }
        session.finish()?;
    }
    Ok(())
}
