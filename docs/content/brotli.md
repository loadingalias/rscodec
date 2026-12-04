# Decode Brotli Streams

The experimental `brotli` feature decodes RFC 7932 streams with window bits from 10 to 24. It uses caller-owned storage and allocates nothing.
The decoder is on the local `blocked/C306` branch. Its release depends on the speed comparison. [30 selected Xeon cases](../../benches/README.md#brotli-decoder-timings-on-xeon) · [Literal context measurements on Xeon and Graviton4](../../benches/README.md#brotli-literal-contexts-in-prefix-entries) · [All 1,160 Linux cases at one stack position](../../benches/README.md#brotli-decoder-across-the-full-corpus) · [Closest cases at eight positions](../../benches/README.md#brotli-cases-closest-to-the-fastest-rival)

Use Rust 1.101 or later in the sibling Cargo project. Add the local decoder as a path dependency.

```toml
[dependencies]
rscodec = { path = "../rscodec", default-features = false, features = ["brotli"] }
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

The decoder uses the RFC static dictionary. Brotli streams carry no checksum. [Platform evidence](support.md#experimental-brotli-decoder)
