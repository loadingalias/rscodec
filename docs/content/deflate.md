# Encode and Decode Raw DEFLATE

The `deflate` feature is on the Git `main` branch. Release 0.1.0 does not have it.

```toml
[dependencies]
rscodec = { git = "https://github.com/loadingalias/rscodec", features = ["deflate"] }
```

`deflate::Encoder` writes raw DEFLATE streams ([RFC 1951](https://www.rfc-editor.org/rfc/rfc1951.html)), and `deflate::Decoder` reads them. A raw stream has no zlib or gzip header and no checksum.
For gzip, or for zlib, which is HTTP `deflate`, use the `gzip` and `zlib` features. [gzip and zlib guide](gzip-and-zlib.md)

You own the encoder or decoder, the input, and the output. With `std`, pass `Box::new_uninit()` to `Encoder::in_box` on a worker thread.
The constructor writes the workspace directly into your allocation. A caller with space for the complete value can use `Encoder::new`.

| Type      | Size          | What it holds                                                         |
| --------- | ------------- | --------------------------------------------------------------------- |
| `Encoder` | about 650 KiB | Its match tables, a 128 KiB window, and room for one block of output. |
| `Decoder` | about 44 KiB  | The 32 KiB history that DEFLATE needs and its code tables.            |

Both have public-data timing: their time depends on the data. If you compress a secret together with data that an attacker controls, the length of the output can show the secret. Your application decides whether to compress such a body.
Each call of either type returns a `Progress`: the bytes that it read, the bytes that it wrote, and a `Status`.

## Encode in One Call

Choose `Level::L1`, `Level::L6`, or `Level::L9`. The levels are on the scale of zlib: level 1 is the fastest, and level 9 searches the most.
Level 9 can write more bytes than level 6 on some binary inputs.

Give the whole input, `Flush::Finish`, and an output of `Encoder::bound(input.len())` bytes. One call then returns `Status::Done` and reads the input in place, with no copy.

```rust
use rscodec::{
    deflate::{Decoder, Encoder, Flush, Level},
    stream::Status,
};

fn main() -> Result<(), rscodec::deflate::Error> {
    let input = b"hello hello hello hello";
    let mut encoder = Encoder::in_box(Box::new_uninit(), Level::L6);
    let mut stream = vec![0; Encoder::bound(input.len())];
    let progress = encoder.encode(input, &mut stream, Flush::Finish);
    assert_eq!((progress.read, progress.status), (input.len(), Status::Done));
    stream.truncate(progress.written);

    let mut decoder = Box::new(Decoder::new());
    let mut out = [0; 64];
    let decoded = decoder.decode(&stream, &mut out)?;
    assert_eq!(&out[..decoded.written], input);
    Ok(())
}
```

To encode the next stream, call `reset` with its level. Reuse the same workspace across levels. A new stream initializes only the index range it uses.

## Reproduce Compressed Bytes

For a fixed encoder revision, input, level, and flush points, the input and output buffer sizes do not change the compressed bytes.
At levels 6 and 9, this unreleased encoder prefers a longer match one byte later over a three-byte match.
This can change raw DEFLATE, gzip, and zlib bytes for the same input compared with revisions `a404e07` and `833fe0e`.
For a stream of 8 KiB or more, it searches for three-byte matches only when a 4 KiB sample of the input repeats three-byte sequences.
This can change the bytes for input with many byte values and few such repeats, such as compressed data, compared with revision `74dc029`.

To reproduce stored bytes, keep the encoder revision, level, and flush points with the original input.
After an upgrade, compute each strong HTTP entity tag from the new encoded representation.

## Encode a Body in Pieces

A session gives the input in pieces, for example the chunks of a streamed response. Each call can also get a short output.
The same [byte guarantee](#reproduce-compressed-bytes) applies across the 32-bit position limit.
The encoder copies each piece into its window, so the pieces can be in different buffers. The last argument tells what the input of the call ends with:

| `Flush`  | Use                                                                                                                              |
| -------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `None`   | More input follows. The encoder can keep the end of the input for later matches, so a call can write nothing.                    |
| `Sync`   | The peer must get all of the input so far, for example at the end of an event. The output then ends on a byte boundary with the empty stored block `00 00 ff ff`. |
| `Finish` | The input ends the stream.                                                                                                       |

| Status   | Meaning                                                                                       | Next call                                                    |
| -------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| `Input`  | The call read all of its input. After `Flush::Sync`, the output so far holds all of the input. | Give the next piece.                                         |
| `Output` | The output is full.                                                                           | Give the unread input, the same flush, and an output again.  |
| `Done`   | The stream ended.                                                                             | Stop, or call `reset` for the next stream.                   |

A flush takes effect when a call reads all of its input. After that, a call with `Flush::Finish` reads no more input until `Status::Done`.
A sync flush costs a few bytes and ends a block, so do not flush after each small piece.

```rust
use rscodec::{
    deflate::{Decoder, Encoder, Flush, Level},
    stream::Status,
};

fn main() -> Result<(), rscodec::deflate::Error> {
    // The pieces stand in for the chunks of a response.
    let pieces: [&[u8]; 3] = [b"event: a\n\n", b"event: b\n\n", b"event: c\n\n"];
    let mut encoder = Encoder::in_box(Box::new_uninit(), Level::L1);
    let mut window = [0; 64];
    let mut body = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let flush = if i + 1 == pieces.len() { Flush::Finish } else { Flush::Sync };
        let mut input = *piece;
        loop {
            let progress = encoder.encode(input, &mut window, flush);
            // Send these bytes to the peer.
            body.extend_from_slice(&window[..progress.written]);
            input = &input[progress.read..];
            match progress.status {
                Status::Input | Status::Done => break,
                Status::Output => {}
            }
        }
    }
    // A decoder gives back the whole body.
    let mut decoder = Box::new(Decoder::new());
    let mut out = [0; 64];
    let decoded = decoder.decode(&body, &mut out)?;
    assert_eq!(&out[..decoded.written], b"event: a\n\nevent: b\n\nevent: c\n\n");
    Ok(())
}
```

Without a sync flush, the session produces the same bytes as one call with `Flush::Finish`.
The work of a call is linear in the lengths of its input and output.

## Decode in One Call

Give the whole stream and an output that holds all of the decoded bytes. One call then returns `Status::Done`.
`written` is the decoded length, and `read` ends at the last byte of the stream. Bytes after the stream stay unread.

```rust
use rscodec::{deflate::Decoder, stream::Status};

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
use rscodec::{deflate::Decoder, stream::Status};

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

Only the decoder refuses: each input to the encoder is valid.

A call that finds a stream that breaks RFC 1951 returns an `Error`. `kind()` gives the cause, and `offset()` gives the byte of the stream that holds the start of the unit with the cause.
A unit is one header field, one codeword length, or one symbol with its distance.

| `ErrorKind`    | Cause                                                                           |
| -------------- | ------------------------------------------------------------------------------- |
| `BlockType`    | A block of type 3, which RFC 1951 reserves.                                     |
| `StoredLength` | A stored block whose length is not the complement of its `NLEN`.                |
| `CodeLengths`  | A dynamic header whose counts or codeword lengths give no valid code.           |
| `Code`         | A codeword for literal and length 286 or 287, or for distance 30 or 31.         |
| `Distance`     | A distance behind the start of the stream.                                      |
| `Buffer`       | `at` is not where the last call of `decode_at` left the stream, or `decode` already read input for this stream. |

A `Buffer` refusal preserves the stream. Continue with its original entry point and the expected offset if it uses `decode_at`.
After any other refusal, each call returns the same error until `reset`. The output of the stream is then incomplete.
A truncated stream returns `Status::Input` and never `Done`. If the body ends before `Done`, the body is truncated.

Bytes of the output after `written` are unspecified. A call can change them.
