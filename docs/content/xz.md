# Decode XZ Files

```toml
[dependencies]
rscodec = { version = "0.3.0", features = ["xz"] }
```

The experimental `xz` feature decodes `.xz` files with each [filter](#filters) of the format, and [`.lzma` files](#decode-a-lzma-file).
The decoder verifies each block check, index, and footer. You lend the dictionary and the buffers, and it allocates nothing.
Release 0.3.0 stops after the first stream, and refuses filters and `.lzma` files.
[XZ format](https://tukaani.org/xz/xz-file-format.txt) · [Platform support](support.md) · [Speed](../../benches/README.md#results)

## Decode a File

```rust
use rscodec::xz::{Decoder, Limits, dictionary_bytes};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = b"\xfd7zXZ\0\0\x01\x69\x22\xde\x36\x02\0\x21\x01\x16\0\0\0\x74\x2f\xe5\xa3\x01\0\x04hello\0\0\0\0\
        \x86\xa6\x10\x36\0\x01\x19\x05\xbc\xe8\xec\xcb\x90\x42\x99\x0d\x01\0\0\0\0\x01YZ";
    let limits = Limits { input_bytes: 1 << 20, output_bytes: 1 << 20 };
    let dictionary = dictionary_bytes(file)?.ok_or("the file ends in its first header")?;
    let mut decoder = Decoder::new(vec![0; dictionary.min(1 << 20) as usize], limits);
    let mut output = vec![0; 1 << 20];
    let progress = decoder.decode(file, &mut output, usize::MAX)?;
    decoder.finish()?;
    assert_eq!(output[..progress.written], *b"hello");
    Ok(())
}
```

`dictionary_bytes` reads at most the first 1,036 bytes. It returns `Ok(None)` if it needs more.
No block needs a dictionary larger than your output limit, so allocate the smaller of the two sizes.
If a later block needs a larger one, the decoder returns `ErrorKind::Dictionary(bytes)`.

The limits apply to the whole file. `input_bytes` includes its framing and padding.

## Decode in Pieces

Call `decode(input, output, work)` in a loop. Advance the input by `read`, and keep the first `written` bytes of the output. A call can change the output after them.
`work` bounds one call. It counts structural bytes, expanded bytes, and the probabilities that a model reset initializes.

| Result | Next action |
| --- | --- |
| `Status::Input` | Give the next piece. |
| `Status::Output` | Give more output and the unread input. |
| `Status::Done` | The file can end here. If it goes on, give the next piece. |
| `Err(error)` | Discard the output. `kind` and `offset` give the cause. To decode another file, call `reset()`. |

At the end of the input, call `finish()`. The output is provisional until `finish()` succeeds.

The [example](../../examples/xz_stream.rs) decodes standard input through a 4 KiB buffer. This file expands to 15,523 bytes:

```sh
cargo run --quiet --locked --example xz_stream --features xz < tests/data/xz/crc64.xz | wc -c
```

## Concatenated Streams

An `.xz` file can hold several streams, with zero bytes between them in multiples of four. The decoder gives the output of each one.
Other bytes after a stream return `ErrorKind::TrailingData`.

For a stream inside another format, use `Decoder::new(dictionary, limits).one_stream()`. `Status::Done` then leaves the bytes after the footer to you.

## Decode a `.lzma` File

`.lzma` is the format before `.xz`. It has no check, so verify the output in another way.

1. Give the first 13 bytes to `LzmaHeader::read`. It returns the dictionary and the literal workspace that the file needs, and the size of its output if the file declares it.
2. Give the whole file to `Decoder::new(dictionary, limits).lzma()`.

A file of XZ Utils needs at most the 16 literal contexts of `Decoder::new`. If `literal_words` is above 12,288, lend that many values to [`Decoder::with_workspace`](#literal-workspace).
`Status::Done` leaves the bytes after the file to you.

## Filters

A block can have up to three filters before LZMA2. The decoder applies them with no call or workspace from you:

- Delta, with a distance of 1 to 256 bytes.
- The branch filters (BCJ) for x86, ARM, ARM Thumb, ARM64, PowerPC, IA-64, SPARC, and RISC-V, with any aligned start offset.

An unknown filter, invalid properties, or a chain without LZMA2 at its end returns `ErrorKind::Filter` at the offset of the block header.

## Files with No Block Check

Some archives, such as those of Rust releases, have no block check. The decoder refuses them by default.
If you verify the archive with a trusted digest, use `BlockChecks::AllowNone.dictionary_bytes(prefix)` and `Decoder::with_checks(dictionary, limits, BlockChecks::AllowNone)`.
The decoder still verifies the framing and each check that is present.

## Literal Workspace

`Decoder::new` holds 16 literal contexts of 1,536 bytes each, which is the most that an `.xz` file can use.
To use less memory, lend a slice to `Decoder::with_workspace(dictionary, &mut literals, limits, checks)`. Each context takes `xz::LITERAL_CONTEXT_WORDS` values, and stored chunks take none.
A chunk that needs more returns `ErrorKind::LiteralWorkspace { required_words }` before it writes output. Decode the file again with that many values.
