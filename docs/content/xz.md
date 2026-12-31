# XZ Files

```toml
[dependencies]
rscodec = { version = "0.4.2", features = ["xz"] }
```

The experimental `xz` feature decodes `.xz` files with each [filter](#filters) of the format, and [`.lzma` files](#decode-a-lzma-file). It also [encodes `.xz` files](#encode-a-file).
The decoder verifies each block check, index, and footer. You lend the buffers, and the codec allocates nothing.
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

## Encode a File

The encoder comes with the release after 0.4.2. `Encoder::stream` reads the input in place and writes one file.

```rust
use rscodec::xz::{EncodeError, Encoder, Preset, Settings};

const SETTINGS: Settings = Settings::new(Preset::new(6).unwrap());

fn main() -> Result<(), EncodeError> {
    let mut encoder = Encoder::new(SETTINGS, vec![0; SETTINGS.stream_words()])?;
    let input = b"hello from the server";
    let mut output = vec![0; SETTINGS.bound(input.len())];
    let len = encoder.stream(input, &mut output)?;
    output.truncate(len);
    Ok(())
}
```

`Preset::new` takes a preset of `xz`: 0 to 9. It gives `None` for each other number. In a constant, that stops the build.

| Preset | Time | Output | Dictionary | `stream_words` | `session_words` |
| --- | --- | --- | --- | --- | --- |
| 0 | 1 | 1 | 256 KiB | 1.8 MiB | 2.2 MiB |
| 1 | 1.2 | 0.98 | 1 MiB | 4.3 MiB | 5.6 MiB |
| 2 | 1.3 | 0.97 | 2 MiB | 8.3 MiB | 10.9 MiB |
| 3 | 1.4 | 0.97 | 4 MiB | 12.3 MiB | 17.4 MiB |
| 4 | 5.2 | 0.94 | 4 MiB | 12.5 MiB | 17.7 MiB |
| 5 | 6.5 | 0.92 | 8 MiB | 24.5 MiB | 34.7 MiB |
| 6 | 8.3 | 0.91 | 8 MiB | 72.5 MiB | 82.7 MiB |
| 7 | 8.3 | 0.91 | 16 MiB | 144.5 MiB | 164.7 MiB |
| 8 | 8.3 | 0.91 | 32 MiB | 272.5 MiB | 312.7 MiB |
| 9 | 8.3 | 0.91 | 64 MiB | 528.5 MiB | 608.7 MiB |

Time and output are relative to preset 0. They are the geometric means of six Silesia files at 1 MiB, on Xeon 6975P-C and Graviton4.
Presets 6 to 9 differ only by their dictionaries.
`Preset::extreme` keeps the dictionary of its preset. It takes 1.4 times the time of preset 6, for 0.3% less output, and at presets 0 to 5 more workspace.

`dictionary_bytes` sets how far back a match can reach, and the memory that a decoder needs.
It is a power of two from 4 KiB to 64 MiB, and at most 8 MiB at presets 0 to 5. For an input of `len` bytes, `len.next_power_of_two()` is enough.

`check` is CRC-64 by default, as in `xz`. The file has one block, and no filter before LZMA2.
The encoder itself takes 29 KB. It serves file after file with its workspace.

For an input in pieces, lend `session_words`:

1. If you know the size of the content, call `reset(Some(len))`. A short file then declares a smaller dictionary.
2. Call `encode` with each piece and `Flush::None`, or with `Flush::Sync` when a decoder needs all bytes so far.
3. End the file with `Flush::Finish`. Call `reset` before the next file.

After each call, advance the input by `read` bytes and send the first `written` output bytes.

| Status | Next action |
| --- | --- |
| `Input` | Supply the next piece. A requested `Flush::Sync` has completed. |
| `Output` | Supply more output space, the unread input, and the same flush. |
| `Done` | The file is complete. |

Input and output splits do not change the file. The settings, the declared size, the flush positions, and a new encoder version can.
