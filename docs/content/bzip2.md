# Decode Bzip2 Files

```toml
[dependencies]
rscodec = { version = "0.4.0", features = ["bzip2"] }
```

The `bzip2` feature decodes `.bz2` files of every level and verifies each checksum.
You lend the memory and the buffers, and it allocates nothing.
[Platform support](support.md) · [Speed](../../benches/README.md#results)

## Decode a File

```rust
use rscodec::bzip2::{Decoder, Limits, workspace_words};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = b"BZh11AY&SY\x19\x31\x65\x3d\0\0\0\x81\0\x02\x44\xa0\0\x21\x9a\x68\x33\x4d\x07\x33\x8b\xb9\x22\
        \x9c\x28\x48\x0c\x98\xb2\x9e\x80";
    let limits = Limits { input_bytes: 1 << 20, output_bytes: 1 << 20 };
    let words = workspace_words(file)?.ok_or("the file ends in its header")?;
    let mut decoder = Decoder::new(vec![0; words], limits);
    let mut output = vec![0; 1 << 20];
    let progress = decoder.decode(file, &mut output, usize::MAX)?;
    decoder.finish()?;
    assert_eq!(output[..progress.written], *b"hello");
    Ok(())
}
```

## Memory

`workspace_words` reads the level in the first four bytes, and gives the `u32` words that the decoder needs. `WORKSPACE_WORDS_MAX` is enough for every level.

| Level | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| MB, rounded up | 0.77 | 1.29 | 1.80 | 2.32 | 2.83 | 3.35 | 3.86 | 4.38 | 4.90 |

If a later stream has a higher level, the decoder returns `ErrorKind::Workspace { required_words }`.

## Decode in Pieces

Call `decode(input, output, work)` in a loop. Advance the input by `read`, and keep the first `written` bytes of the output.
`work` bounds one call. It counts the bytes of each block before its runs expand, and the expanded bytes.

| Result | Next action |
| --- | --- |
| `Status::Input` | Give the next piece. |
| `Status::Output` | Give more output and the unread input. |
| `Status::Done` | The file can end here. If it goes on, give the next piece. |
| `Err(error)` | Discard the output. `kind` and `offset` give the cause. To decode another file, call `reset()`. |

At the end of the input, call `finish()`. The output is provisional until `finish()` succeeds.
The decoder gives the bytes of a block when it has the whole block, which is at most 900,000 bytes before its runs expand.

The [example](../../examples/bzip2_stream.rs) decodes standard input:

```sh
bzip2 -c README.md | cargo run --quiet --locked --example bzip2_stream --features bzip2 | cmp - README.md
```

## Concatenated Streams

A file can hold several streams. The decoder gives the output of each one.
Other bytes after a stream return `ErrorKind::TrailingData`. The program `bzip2` ignores them with a warning.

For a stream inside another format, use `Decoder::new(workspace, limits).one_stream()`. `Status::Done` then leaves the bytes after the stream to you.
