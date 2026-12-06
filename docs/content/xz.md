# Decode a Restricted XZ Stream

The experimental `xz` feature decodes one XZ stream with an LZMA2 filter in each block.
The checked profile accepts CRC-32, CRC-64/XZ, and SHA-256. The decoder verifies each block check, the index, and the footer.
The caller supplies the dictionary and output buffers. The decoder allocates no memory. [XZ format](https://tukaani.org/xz/xz-file-format.txt)

## Admit the Workspace

1. Read up to 1,036 prefix bytes. Pass them to `xz::dictionary_bytes`.
2. Keep the prefix if the function returns `Ok(None)` and supply more input.
3. Compare the returned byte count with your dictionary limit. Zero means that the stream has no blocks.
4. Give the admitted dictionary and `xz::Limits` to `xz::Decoder::new`. Replay the prefix as the first input.

Each later block must fit the supplied dictionary. `ErrorKind::Dictionary(bytes)` reports the size that the block requires.
`Limits::input_bytes` includes framing. `Limits::output_bytes` bounds expanded data across all blocks.

## Decode in Pieces

Call `decode(input, output, work)`. Advance the input by `read` and stage the first `written` output bytes.
The work allowance covers structural bytes, expanded bytes, and probability-table initialization. It applies to one call.

| Result | Caller action |
| --- | --- |
| `Status::Input` | Supply the next piece. At end of input, call `finish()` to report truncation. |
| `Status::Output` | Supply more destination space and the unread input. |
| `Status::Done` | Publish the staged bytes. The input suffix starts immediately after the footer. |
| `Err(error)` | Discard staged output. Use `kind` and `offset` for diagnosis. Call `reset()` before decoding another stream. |

The example reads standard input with a 4 KiB destination buffer. It publishes the result after the footer passes.
Run it from the source checkout. The fixture expands to 15,523 bytes. [Example](../../examples/xz_stream.rs)

```sh
cargo run --quiet --locked --example xz_stream --features xz < tests/data/xz/crc64.xz | wc -c
```
