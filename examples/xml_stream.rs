//! Prints each key of an S3 `ListObjectsV2` page from standard input. The program holds one token, not the page.

use std::io::{self, BufRead, Write};

use rscodec::xml::{ErrorKind, Limits, Session, Slot, Token};

const S3: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

fn main() -> Result<(), Box<dyn core::error::Error>> {
    // The application admits a buffer of 64 KiB.
    const BUFFER_BYTES_MAX: usize = 1 << 16;
    let limits = Limits {
        input_bytes_max: 1 << 24,
        depth_max: 4,
        name_bytes_max: 64,
        attributes_max: 1,
        text_bytes_max: 1 << 12,
        bindings_max: 1,
        expansion_bytes_max: 0,
        entity_depth_max: 0,
    };
    let mut session = Session::new(&limits, [Slot::EMPTY; 6], vec![0; 256]);
    let mut input = io::stdin().lock();
    let (mut keys, mut in_key, mut decoded) = (String::new(), false, [0; 1 << 12]);
    let mut each = |_: usize, token: Token<'_>| {
        match token {
            Token::Start(name) => in_key = name.is(S3, "Key"),
            Token::Text(text) | Token::Cdata(text) if in_key => keys.push_str(text.decode(&mut decoded)?),
            Token::End(_) if in_key => {
                keys.push('\n');
                in_key = false;
            }
            _ => {}
        }
        Ok(())
    };
    loop {
        let mut piece = input.fill_buf()?;
        let len = piece.len();
        if len == 0 {
            break;
        }
        while let Err(error) = session.visit(&mut piece, None, &mut each) {
            // A longer buffer lets the session read the rest of the piece.
            if error.kind() != ErrorKind::Token || error.offset() > BUFFER_BYTES_MAX {
                return Err(error.into());
            }
            session.grow(vec![0; error.offset()]);
        }
        input.consume(len);
    }
    session.finish(None, &mut each)?;
    io::stdout().lock().write_all(keys.as_bytes())?;
    Ok(())
}
