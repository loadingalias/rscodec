# Brotli Streams

The `brotli` feature decodes and encodes RFC 7932 streams with window bits from 10 to 24. The decoder and the encoder use caller-owned storage and allocate nothing.
The shipped and native decoder builds passed the Linux speed comparison on Xeon and Graviton4. [Decoder comparison](../../benches/README.md#brotli-decoder-with-inlined-table-writes)

Enable `brotli` in a project that uses Rust 1.101 or later.

```toml
[dependencies]
rscodec = { version = "0.2.2", default-features = false, features = ["brotli"] }
```

## Decode Into One Buffer

Use `decode_at` when you keep the decoded bytes in one buffer. The buffer supplies the history for backward copies.
Give the first call an offset of zero and the decoder an empty window.

This example reads Google's `10x10y` stream in two pieces. The byte after the stream belongs to the caller.

```rust
use rscodec::{brotli::Decoder, stream::Status};

fn main() -> Result<(), rscodec::brotli::Error> {
    let input = [0x1b, 0x13, 0x00, 0x00, 0xa4, 0xb0, 0xb2, 0xea, 0x81, 0x47, 0x02, 0x8a, b'!'];
    let (first_piece, last_piece) = input.split_at(8);
    let mut tables = [0u32; 4096];
    let mut decoder = Decoder::new(&mut tables, []);
    let mut output = [0u8; 20];
    let work = 32 * 1024;

    let first = decoder.decode_at(first_piece, &mut output, 0, work)?;
    assert_eq!((first.status, first.read), (Status::Input, first_piece.len()));
    let last = decoder.decode_at(last_piece, &mut output, first.written, work)?;
    assert_eq!(last.status, Status::Done);
    assert_eq!(&output[..first.written + last.written], b"XXXXXXXXXXYYYYYYYYYY");
    assert_eq!(&last_piece[last.read..], b"!");
    Ok(())
}
```

Save the example as `src/main.rs`. With the project lockfile in place, run `cargo +nightly-2026-11-02 run --locked`.
The assertions check the decoded bytes and the stream boundary.

For each successful call, consume `read` input bytes and use the `written` new output bytes.

| Status | Next action |
| --- | --- |
| `Input` | Supply the next input piece. If the body ends here, report a truncated stream. |
| `Output` | Supply more output space and the unread input. Reject the body if it needs output beyond your limit. |
| `Done` | Keep any unread input for the next record. Call `reset` before decoding another stream. |

For the next `decode_at` call, add `written` to the offset. Preserve the preceding output if you grow the buffer.
To reuse a full buffer, consume its output and call `slide`. Use the returned offset for the next call.
Sliding frees space when the buffer holds more bytes than the stream window.

## Decode Through Short Buffers

Use `decode` when each call writes into a separate output buffer. Lend the decoder a history window at construction.
The window needs `1 << WBITS` bytes for the window bits in the stream header. `brotli::WINDOW_MAX` is 16 MiB and serves every supported header.
A smaller window sets a limit. The decoder reports `ErrorKind::Window` at the header if the stream exceeds it.

To lend only the window that a stream declares, call `brotli::window_bytes` on the input before you make the decoder.
It reads only the first byte, and it decodes and allocates nothing. Version 0.2.2 adds this call.

| Result | Next action |
| --- | --- |
| `Ok(Some(len))` | Compare `len` with your limit. Then lend a window of exactly `len` bytes. |
| `Ok(None)` | The input is empty. Wait for the first byte. |
| `Err(error)` | The stream has the reserved large-window field. The decoder gives the same `ErrorKind::Header` at byte 0. |

This example reads the window of Google's `10x10y` stream, 4 MiB, and decodes the stream through an 8-byte output buffer.

```rust
use rscodec::{
    brotli::{Decoder, TABLES_MAX, window_bytes},
    stream::Status,
};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let stream = [0x1b, 0x13, 0x00, 0x00, 0xa4, 0xb0, 0xb2, 0xea, 0x81, 0x47, 0x02, 0x8a];
    let window_limit = 4 << 20;
    let Some(window_len) = window_bytes(&stream)? else {
        return Err("the body ended before its first byte".into());
    };
    if window_len > window_limit {
        return Err(format!("the stream needs a window of {window_len} bytes").into());
    }
    let mut decoder = Decoder::new(vec![0u32; TABLES_MAX], vec![0u8; window_len]);

    let (mut input, mut output, mut decoded) = (&stream[..], [0u8; 8], Vec::new());
    loop {
        let progress = decoder.decode(input, &mut output, 32 * 1024)?;
        decoded.extend_from_slice(&output[..progress.written]);
        input = &input[progress.read..];
        match progress.status {
            Status::Output => {}
            Status::Done => break,
            Status::Input => return Err("the stream is truncated".into()),
        }
    }
    assert_eq!(decoded, b"XXXXXXXXXXYYYYYYYYYY");
    Ok(())
}
```

Call `decoder.decode(input, output, work)` and follow the same status table. Each call writes into `output[..written]`.
Track the total output size across calls. Keep the same entry point for the stream.

## Set Resource Limits and Handle Errors

Both entry points take an arena of `u32` prefix-table entries. Choose its length at construction.
`brotli::TABLES_MAX` is 667,136 entries and serves every supported stream. A smaller arena can give `ErrorKind::Workspace`.

The work limit applies to one call. It counts output bytes, four bytes per table entry written, and context-map bytes.
A stream with one uncompressed meta-block and an empty final header needs one work unit per output byte. It needs no table entries.
Exceeding it gives the terminal `ErrorKind::Work`. Enforce a separate limit on the total decoded size.

On a terminal error, `kind()` gives the cause and `offset()` gives the byte containing the start of the failed unit.
A bad prefix length or context-map symbol reports its own byte, including when the unit spans input calls.
A table that exceeds the arena or work limit reports the byte where its prefix code starts.
Discard the incomplete result and call `reset` before starting another stream.
For `ErrorKind::Buffer`, restore the expected offset and history, then continue. That call preserves the decoder state.

The decoder uses the RFC static dictionary. Brotli streams carry no checksum. [Platform evidence](support.md#brotli-decoder)

## Encode a Stream

The encoder supports qualities 4, 5, and 6.
At `1333c86`, the encoder won 1,382 of 1,392 Linux speed cases on Xeon and Graviton4. It tied six and lost four.
The comparison uses the fastest measured Rust rival that writes no more bytes. If all write more, it uses the smallest output.
All four losses were one-call 1 MiB `xml` on Xeon. The largest gap was 2.64%. [Encoder comparison](../../benches/README.md#brotli-encoder-release-comparison-at-1333c86)
No measurement qualifies the maximum work of one call.
A session can pass 4 GiB using the same workspace. Its history buffer reuses slots as old bytes leave the window.
Quality 4 writes the same stream as quality 5 and needs the same workspace. Quality 6 needs more.
Choose the quality and window bits before sizing both buffers. Window bits range from 10 to 24.
Budget `4 * Encoder::words(quality) + Encoder::bytes(quality, window_bits)` bytes per encoder for its two caller-owned buffers.
The encoder writes its long match table only for a stream past 64 KiB. Lend zeroed buffers that the system maps at the first write, such as `vec![0; n]`, and an encoder of shorter bodies leaves those pages unused.
On macOS, a process that encoded 4 KiB bodies with one encoder at window 22 peaked at 4.7 MiB resident at quality 5 and 5.9 MiB at quality 6. [Measurements](../../benches/README.md#resident-memory-of-short-bodies)

The caller allocates the workspace once. This example finishes a body in one call.

```rust
use rscodec::{
    brotli::{Encoder, Flush, Quality, SetupError},
    stream::Status,
};

fn main() -> Result<(), SetupError> {
    type BodyEncoder = Encoder<Vec<u32>, Vec<u8>>;
    let quality = Quality::Q5;
    let window_bits = 22;
    let words = vec![0; BodyEncoder::words(quality)];
    let bytes = vec![0; BodyEncoder::bytes(quality, window_bits)];
    let mut encoder = BodyEncoder::new(quality, window_bits, words, bytes)?;

    let body = b"hello from the server";
    let mut output = vec![0; BodyEncoder::bound(body.len())];
    let progress = encoder.encode(body, &mut output, Flush::Finish);
    assert_eq!((progress.status, progress.read), (Status::Done, body.len()));
    output.truncate(progress.written);
    Ok(())
}
```

For a session, give each input piece with `Flush::None`. Use `Flush::Finish` when the body ends.
With a short output buffer, even `Flush::Finish` can leave whole input blocks unread.
Advance the input by `read` bytes and keep the first `written` output bytes.

| Status | Next action |
| --- | --- |
| `Input` | Supply more input. A requested `Flush::Sync` has completed. |
| `Output` | Supply more output space, the unread input, and the same flush. |
| `Done` | Use the completed stream. Call `reset` to reuse the workspace for another body. |

If you cancel a body, discard its incomplete output. Call `reset` before you start the next body.
Use `Flush::Sync` when a decoder needs all bytes supplied so far. It ends the current meta-block on a byte boundary.
At a fixed encoder version, quality, and window, input and output splits preserve the encoded bytes when the flush positions stay the same.
An encoder update can change those bytes. Recompute any strong ETag from the encoded body when you update the encoder.
