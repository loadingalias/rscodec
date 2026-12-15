# Zstandard Archive Frames

The `zstd` feature decodes one standard or skippable frame. Supply the input, destination, and workspace.
The decoder accepts raw, run-length, and compressed blocks. It supports raw and trained dictionaries.
The archive reader is under qualification on `blocked/C304`. HTTP encoding remains open. [Frame format](https://www.rfc-editor.org/rfc/rfc8878.html)

## Decode One Frame

This checksummed frame contains `abc`. The trailing byte belongs to the enclosing archive.

```rust
use rscodec::zstd::{Decoder, Dictionary, Limits};

fn main() -> Result<(), rscodec::zstd::Error> {
    let input = b"\x28\xb5\x2f\xfd\x24\x03\x19\0\0abc\x99\x09\x77\xad!";
    let limits = Limits { window_bytes_max: 8 << 20, work_max: 1024 };
    let mut output = [0; 3];
    let result = Decoder::new().decode(input, &mut output, &mut [], Dictionary::None, limits)?;
    assert_eq!((&output, &input[result.read..]), (b"abc", &b"!"[..]));
    Ok(())
}
```

The destination also holds match history. A raw block needs no scratch space.
For any standard frame, read its header with `FrameHeader::read`. Its `literal_bytes_max()` gives sufficient scratch space for Huffman literals.
A known content size above the destination length fails before the decoder writes output.
A frame with an unknown content size uses the same destination limit.

## Decode in Pieces

1. Read up to 18 header bytes to determine the workspace size. Retain them for the session.
2. Call `header.session_bytes(output_bytes_max)`. Pass that workspace to `decoder.session` with the same output limit.
3. Call `session.decode(input, output, work_max)`. Advance by `read` bytes and retain the `written` output bytes.
4. On `Status::Output`, supply another output slice and the unread input. On `Status::Input`, supply the next input piece.
5. On `Status::Done`, commit the output and retain the unread input for the next unit.
6. If the enclosing input ends after `Status::Input`, call `finish()` to report truncation.

The session stores a fragmented block and lends complete blocks directly to the decoder.
When a final raw block completes the declared size and fits both slices, the session copies it directly to the caller.
Use the same workspace size and work limits for this case.

Its history holds at most the admitted output size, or the declared window and 32 bytes, whichever is smaller.
The 32 bytes are room for the fixed-width copies of the decoder.
The session also needs two block buffers of at most 128 KiB each.
It reserves space past the history window only for output that can cross that window, up to one block.
Both the caller’s output limit and the frame’s declared content size bound this space. A skippable frame uses no workspace.

## Dictionaries, Integrity, and Limits

Supply `Dictionary::Raw(bytes)` for raw history or `Dictionary::Formatted(bytes)` for a trained dictionary.
A frame that names a dictionary requires its exact identifier. For a frame without an identifier, the enclosing protocol selects the dictionary.
The decoder checks the content size and verifies every present checksum with the low 32 bits of seed-zero XXH64 from rscrypto.

Output stays provisional until the frame succeeds. Discard it on any error.
In one call, the bytes of the output after `written` are unspecified, because the decoder copies in fixed widths. A session writes only the bytes that it reports.
The error gives the cause and compressed byte offset. A one-call decoder can start another frame immediately.
A session repeats a terminal error until you drop it. The decoder and its caller-owned buffers can then serve another frame.

The work budget counts encoded bytes, decoded bytes, regenerated Huffman literals, entropy table entries, and checksum bytes.
A session also charges output delivery and copies at a history boundary. Set both frame and per-call work limits.
The example above needs 22 work units in one call. A session needs 25 because it delivers three bytes.
A work refusal ends the session. Start a new session at the frame boundary to try a larger limit.
An oversized declared window fails before the decoder uses a dictionary or workspace. The HTTP window boundary is 8 MiB. [RFC 9659](https://www.rfc-editor.org/rfc/rfc9659.html)
