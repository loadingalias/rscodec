# Decode Raw DEFLATE

The `deflate` feature is on the Git `main` branch. Release 0.1.0 does not have it.

```toml
[dependencies]
rscodec = { git = "https://github.com/loadingalias/rscodec", features = ["deflate"] }
```

`deflate::Decoder` decodes raw DEFLATE streams ([RFC 1951](https://www.rfc-editor.org/rfc/rfc1951.html)). A raw stream has no zlib or gzip header and no checksum.
Remove the header of a wrapper before the stream, and check its trailer yourself.

The decoder allocates nothing. You own the decoder, the input, and the output.
A decoder holds the 32 KiB history that DEFLATE needs and its code tables, about 44 KiB, so keep it on the heap, for example in a `Box`.
The decoder has public-data timing: its time depends on the stream.

## Decode in One Call

Give the whole stream and an output that holds all of the decoded bytes. One call then returns `Status::Done`.
`written` is the decoded length, and `read` ends at the last byte of the stream. Bytes after the stream stay unread.

```rust
use rscodec::deflate::{Decoder, Status};

fn main() -> Result<(), rscodec::deflate::Error> {
    // The raw stream of "a" from zlib, then 2 bytes that follow the stream.
    let stream = [0x4b, 0x04, 0x00, 0xaa, 0xbb];
    let mut decoder = Box::new(Decoder::new());
    let mut out = [0; 16];
    let progress = decoder.decode(&stream, &mut out)?;
    assert_eq!(progress.status, Status::Done);
    assert_eq!(&out[..progress.written], b"a");
    assert_eq!(&stream[progress.read..], [0xaa, 0xbb]);
    Ok(())
}
```

## Decode a Body in Pieces

A session gives the stream in pieces, for example the chunks or DATA frames of an HTTP body. Each call can also get a short output.
Each call returns the bytes that it read, the bytes that it wrote, and one status:

| Status   | Meaning                                                               | Next call                                  |
| -------- | --------------------------------------------------------------------- | ------------------------------------------ |
| `Input`  | The call read all of its input, and the stream continues.             | Give the next piece.                       |
| `Output` | The output is full.                                                   | Give the unread input and an output again. |
| `Done`   | The stream ended. Bytes after it, such as a gzip trailer, are unread. | Stop, or call `reset` for the next stream. |

Never give a byte again after a call reads it. The decoder keeps a partial codeword in its state.
The pieces can be in different buffers, and each split gives the same bytes as one call.

The work of a call is linear in the lengths of its input and output. The decoder does not limit the decoded size of a stream.
Count the bytes that each call writes, and stop at your limit.

The [body example](../../examples/deflate_body.rs) decodes a body in pieces of 16 bytes through a 256-byte output. It refuses a body that ends inside the stream or decodes to more than its limit.

```sh
cargo run --locked --example deflate_body --features deflate
```

## Decode into One Buffer

If you keep the decoded bytes in one buffer, call `decode_at` in place of `decode`. The buffer then holds the history, so a call copies no history.
`decode` keeps its own copy of the last 32 KiB, which costs one copy of each byte that it writes.

1. Start each stream with `at = 0`.
2. After each call, the call's output is `buf[at..at + written]`. Add `written` to `at`.
3. On `Status::Input`, give the next piece. On `Status::Done`, stop.
4. On `Status::Output`, the buffer is full. Call `slide`, which moves the last 32 KiB to the front and gives the new `at`. Then give the unread input again.

Use a buffer of more than 32 KiB, so that `slide` can make room. To use a smaller buffer, grow it when it is full: copy it into a larger buffer, and keep `at`.

```rust
use rscodec::deflate::{Decoder, Status};

fn main() -> Result<(), rscodec::deflate::Error> {
    // The raw stream of "a" from zlib, in two pieces.
    let pieces: [&[u8]; 2] = [&[0x4b], &[0x04, 0x00]];
    let mut decoder = Box::new(Decoder::new());
    let mut buf = vec![0; 64 * 1024];
    let (mut at, mut body) = (0, Vec::new());
    'stream: for piece in pieces {
        let mut input = piece;
        loop {
            let progress = decoder.decode_at(input, &mut buf, at)?;
            body.extend_from_slice(&buf[at..at + progress.written]);
            at += progress.written;
            input = &input[progress.read..];
            match progress.status {
                Status::Done => break 'stream,
                Status::Input => break,
                Status::Output => at = decoder.slide(&mut buf),
            }
        }
    }
    assert_eq!(body, b"a");
    Ok(())
}
```

A stream keeps the entry point that it started with. To change it, call `reset`.

## Handle a Refusal

A call that finds a stream that breaks RFC 1951 returns an `Error`. `kind()` gives the cause, and `offset()` gives the byte of the stream that holds the start of the unit with the cause.
A unit is one header field, one codeword length, or one symbol with its distance.

| `ErrorKind`    | Cause                                                                           |
| -------------- | ------------------------------------------------------------------------------- |
| `BlockType`    | A block of type 3, which RFC 1951 reserves.                                     |
| `StoredLength` | A stored block whose length is not the complement of its `NLEN`.                |
| `CodeLengths`  | A dynamic header whose counts or codeword lengths give no valid code.           |
| `Code`         | A codeword for literal and length 286 or 287, or for distance 30 or 31.         |
| `Distance`     | A distance behind the start of the stream.                                      |
| `Buffer`       | `at` is not where the last call of `decode_at` left the stream, or the stream started with `decode`. |

After a refusal, each call returns the same error until `reset`. The output of the stream is then incomplete.
`Buffer` is the exception: the call changes nothing, so a call with the right `at` continues the stream.
A truncated stream returns `Status::Input` and never `Done`. If the body ends before `Done`, the body is truncated.

Bytes of the output after `written` are unspecified. A call can change them.
