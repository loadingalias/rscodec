# Decode an XZ Stream

```toml
[dependencies]
rscodec = { version = "0.3.0", features = ["xz"] }
```

The experimental `xz` feature decodes one XZ stream of LZMA2 blocks, with each [filter](#read-filtered-blocks) of the format. Release 0.3.0 refuses each filter.
The default profile requires CRC-32, CRC-64/XZ, or SHA-256. The decoder verifies each block check, the index, and the footer.
The caller supplies the dictionary and output buffers. The decoder allocates no memory. [XZ format](https://tukaani.org/xz/xz-file-format.txt)
[Platform support](support.md) · [Speed](../../benches/README.md#results)

## Admit the Workspace

1. Read up to 1,036 prefix bytes. Pass them to `xz::dictionary_bytes`.
2. Keep the prefix if the function returns `Ok(None)` and supply more input.
3. Compare the returned byte count with your dictionary limit. Zero means that the stream has no blocks.
4. Give the admitted dictionary and `xz::Limits` to `xz::Decoder::new`. Replay the prefix as the first input.

Each later block must fit the supplied dictionary. `ErrorKind::Dictionary(bytes)` reports the size that the block requires.
`Limits::input_bytes` includes framing. `Limits::output_bytes` bounds expanded data across all blocks.

### Set a Literal Workspace Limit

`Decoder::new` holds all sixteen LZMA2 literal contexts. Each context uses 768 `u16` values, or 1,536 bytes.
To set a smaller limit, lend a slice to `Decoder::with_workspace(dictionary, &mut literals, limits, checks)`.
For eight contexts, declare `let mut literals = [0u16; 8 * xz::LITERAL_CONTEXT_WORDS];`.
The decoder initializes the values it needs. A stream with only stored chunks needs zero values.

The required size can change within a block. A short slice returns `ErrorKind::LiteralWorkspace { required_words }` before that chunk writes output.
Discard the staged output. To admit that stream, restart from its beginning with at least `required_words` values.

## Read Filtered Blocks

A block can have up to three filters before LZMA2. The decoder applies them with no call or workspace from you:

- Delta, with a distance of 1 to 256 bytes.
- The branch filters (BCJ) for x86, ARM, ARM Thumb, ARM64, PowerPC, IA-64, SPARC, and RISC-V, with any aligned start offset.

An unknown filter, invalid properties, or a chain without LZMA2 at its end returns `ErrorKind::Filter` at the offset of the block header.

## Read an Archive With No Block Check

Some Rust distribution archives omit the XZ block check. Use `BlockChecks::AllowNone` when your caller verifies the archive against its trusted digest.
Pass the prefix to `checks.dictionary_bytes(prefix)`, where `checks` is that policy. Construct the decoder with `Decoder::with_checks(dictionary, limits, checks)`.
The policy also accepts checked streams. It verifies every present check and the container framing. `reset()` retains the policy for the next stream.
Publish output after both the external verification and `Status::Done`.

## Decode in Pieces

Call `decode(input, output, work)`. Advance the input by `read` and stage the first `written` output bytes.
Bytes of the output after `written` are unspecified. A call can change them.
The work allowance covers structural bytes, expanded bytes, and probability-table initialization. It applies to one call.

| Result | Caller action |
| --- | --- |
| `Status::Input` | Supply the next piece. At end of input, call `finish()` to report truncation. |
| `Status::Output` | Supply more destination space and the unread input. |
| `Status::Done` | The input suffix starts immediately after the footer. Publish after the integrity checks your profile requires. |
| `Err(error)` | Discard staged output. Use `kind` and `offset` for diagnosis. Call `reset()` before decoding another stream. |

The example reads standard input with a 4 KiB destination buffer. It publishes the result after the footer passes.
Run it from the source checkout. The fixture expands to 15,523 bytes. [Example](../../examples/xz_stream.rs)

```sh
cargo run --quiet --locked --example xz_stream --features xz < tests/data/xz/crc64.xz | wc -c
```
