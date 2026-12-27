# Zstandard Frames

```toml
[dependencies]
rscodec = { version = "0.4.0", features = ["zstd"] }
```

The `zstd` feature decodes and encodes Zstandard frames in caller-owned buffers, and allocates nothing.
The decoder takes standard and skippable frames, raw and trained dictionaries, and [several threads](#decode-one-frame-on-several-threads).
The encoder supports levels 1 to 22, the negative levels, [several threads](#encode-one-frame-on-several-threads), and [dictionaries](#encode-with-a-dictionary). It can [train](#train-a-dictionary) a dictionary.
[Frame format](https://www.rfc-editor.org/rfc/rfc8878.html) · [Platform support](support.md) · [Speed](../../benches/README.md#results)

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

## Decode One Frame on Several Threads

A frame of many blocks can decode on threads that you start. rscodec starts no thread and allocates nothing.
The thread that owns the output reads the block headers and runs the copies, in order. Any thread can decode the literals and the sequences of a block.

1. Read the header with `FrameHeader::read`. For each block in flight, lend a `Job` its workspace: `literal_bytes_max()` bytes and `sequences_max()` values of `Sequence`.
2. Give each thread one `Worker`. A worker holds the entropy tables of its thread. Keep it across blocks and frames.
3. Call `Frame::new(input, output, dictionary, limits)` with the arguments of `Decoder::decode`.
4. Call `frame.plan(&mut job)` for each free job until it gives `false`. Then call `job.decode(&mut worker)` on any thread.
5. On the thread of the frame, call `frame.execute(&mut job)` for each decoded job, in the order of the plans. Stop when it gives `false`.
6. When no thread uses a job, call `frame.finish(&mut worker, &mut job)`. It gives the `Progress` or the `Error` of the frame.

`finish` gives the result of `Decoder::decode` for each frame, also with your limits. When the stages do not take a frame, `finish` decodes it again on its thread.
Examples are a skippable frame, a formatted dictionary, a damaged block, a workspace that is too small, and a job out of order or of another frame.
The output stays provisional until `finish` succeeds.

Without more, step 5 also computes the checksum of the frame on the thread of the output. To compute it on other threads, keep one `Check` for your threads:

1. In place of step 3, call `check.frame(input, output, dictionary, limits, |frame| ...)`, and run steps 4 to 6 in the closure.
2. On any thread, call `check.hash(behind)`. It hashes the output that the copies have left, in order, but not the last `behind` bytes. It gives `false` when it hashed nothing.
3. `finish` hashes the rest of the frame. It gives the same result as without `Check`.

One `Check` serves one frame at a time. A frame that starts while it has another frame computes its checksum in step 5.

The [example](../../examples/zstd_threads/main.rs) and its [pool](../../examples/zstd_threads/pool.rs) keep the threads, the jobs, and one `Check` across frames.
A thread with no block hashes the output, or waits a short time, then sleeps. From 4 threads, a thread hashes before it decodes a block, and the caller hashes only while it waits.
With one block left in a frame, the other threads hash all the output before that block, so `finish` hashes only the last block.
With fewer threads, the pool lends a `Check` only on AArch64. On Xeon, the hash in step 5 took less time with 2 threads.
To decode a frame from standard input on 4 threads, run this command from the source checkout:

```sh
cargo run --release --example zstd_threads --features zstd -- 4 < frame.zst > frame
```

[Speed on 2 and 4 threads](../../benches/README.md#results)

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

## Encode a Frame

`Encoder::frame` reads the input in place and writes one frame that declares its size.

```rust
use rscodec::zstd::{EncodeError, Encoder, Level, Settings};

const SETTINGS: Settings = Settings::new(Level::new(1).unwrap());

fn main() -> Result<(), EncodeError> {
    let mut encoder = Encoder::new(SETTINGS, vec![0; SETTINGS.frame_words()])?;
    let input = b"hello from the server";
    let mut output = vec![0; SETTINGS.bound(input.len())];
    let len = encoder.frame(input, &mut output)?;
    output.truncate(len);
    Ok(())
}
```

`Level::new` takes a level of libzstd: 1 to 22, or -1 to -131,072. It gives `None` for each other level. In a constant, that stops the build.

| Level | Time | Output | Largest window | `frame_words` | `session_words` |
| --- | --- | --- | --- | --- | --- |
| -5 | 0.6 | 1.38 | 19 bits | 320 KiB | 1.06 MiB |
| -1 | 0.75 | 1.21 | 19 bits | 320 KiB | 1.06 MiB |
| 1 | 1 | 1 | 19 bits | 320 KiB | 1.06 MiB |
| 2 | 1.15 | 0.96 | 20 bits | 512 KiB | 1.75 MiB |
| 3 | 1.6 | 0.92 | 21 bits | 1 MiB | 3.25 MiB |
| 4 | 2.6 | 0.89 | 21 bits | 1.25 MiB | 3.5 MiB |
| 5 | 3.1 | 0.87 | 21 bits | 1.75 MiB | 4 MiB |
| 6 | 4.1 | 0.86 | 21 bits | 2.25 MiB | 4.5 MiB |
| 7 | 4.7 | 0.85 | 21 bits | 3.25 MiB | 5.5 MiB |
| 8 | 6.2 | 0.84 | 21 bits | 6.25 MiB | 8.5 MiB |
| 9 | 6.2 | 0.84 | 22 bits | 8.25 MiB | 12.5 MiB |
| 10 | 7.6 | 0.83 | 22 bits | 12.25 MiB | 16.5 MiB |
| 11 | 8.1 | 0.83 | 22 bits | 16.25 MiB | 20.5 MiB |
| 12 | 10.4 | 0.83 | 22 bits | 24.25 MiB | 28.5 MiB |
| 13 | 58 | 0.79 | 22 bits | 36.4 MiB | 40.7 MiB |
| 14 | 61 | 0.78 | 22 bits | 36.4 MiB | 40.7 MiB |
| 15 | 65 | 0.78 | 22 bits | 36.4 MiB | 40.7 MiB |
| 16 | 74 | 0.78 | 22 bits | 36.4 MiB | 40.7 MiB |
| 17 to 19 | 74 | 0.78 | 23 bits | 72.4 MiB | 80.7 MiB |
| 20 | 74 | 0.78 | 25 bits | 144.4 MiB | 176.7 MiB |
| 21 | 74 | 0.78 | 26 bits | 272.4 MiB | 336.7 MiB |
| 22 | 74 | 0.78 | 27 bits | 528.4 MiB | 656.7 MiB |

Time and output are relative to level 1, on the [benchmark inputs](../../benches/README.md) at 1 MiB.
Levels 16 to 22 differ only by their windows. For an input of at most 2 MiB, level 9 is level 8.
On whole files, up to 51 MB, the output falls from level 8 to 9 by 0.7%, to 10 by 1.2%, to 12 by 1%, to 13 by 6.4%, to 16 by 1.2%, to 17 by 0.7%, and to 20 by 0.5%.

The largest window is the default. Fewer `window_bits`, down to 10, limit the memory of the encoder and of a decoder that streams.
A window that just holds the input costs no output. For `len` bytes, set `window_bits` to `len.next_power_of_two().ilog2().clamp(10, settings.window_bits)`.
For HTTP, set at most 23 bits.

An archive of versions or of build outputs repeats data farther back than the window of its level. For such data, search a larger window for long repeats:

```rust
use rscodec::zstd::{Level, Settings};

const ARCHIVE: Settings = {
    let mut settings = Settings::new(Level::new(3).unwrap());
    settings.long_distance = true;
    settings.window_bits = 27;
    settings
};
```

With `long_distance`, each level takes a window of up to 27 bits, the largest one that libzstd decodes by default.
The search finds repeats of 32 bytes or more. It takes a sixteenth of the window, so 8 MiB for 27 bits, and `frame_words` counts it.
A session and a decoder that streams keep the window itself, up to 128 MiB.
Two versions of a source archive, 43 MB in all, took half the output of the default window at levels 1 to 9.
Data without far repeats saves 0.3% to 5%, and takes up to a quarter more time.

The encoder itself takes 12 KB. It serves frame after frame with its workspace.
Set `checksum` to end each frame with an XXH64 check.

For an input in pieces, lend `session_words`:

1. Call `reset(Some(len))` when you know the size of the content. The frame then declares it, so a decoder can size its buffers.
2. Call `encode` with each piece and `Flush::None`, or with `Flush::Sync` when a decoder needs all bytes so far.
3. End the frame with `Flush::Finish`. Call `reset` before the next frame.

After each call, advance the input by `read` bytes and send the first `written` output bytes.

| Status | Next action |
| --- | --- |
| `Input` | Supply the next piece. A requested `Flush::Sync` has completed. |
| `Output` | Supply more output space, the unread input, and the same flush. |
| `Done` | The frame is complete. |

Input and output splits do not change the bytes of a frame. The settings, the declared size, the flush positions, and a new encoder version can.

## Encode One Frame on Several Threads

The parts of a frame can encode on threads that you start. rscodec starts no thread.

1. Give each thread an `Encoder` with its own `frame_words`, all with the same settings.
2. For each `index` below `settings.parts(input.len())`, call `encoder.part(input, index, output)` on any thread, in any order.
   Lend `settings.part_bound(input.len())` bytes of output.
3. Write the parts in the order of their indexes. Together they are the frame.

A part depends only on the input, its index, and the settings. So each number of threads gives the same frame.
An input of up to 256 KiB has one part, and one of 1 MiB has four. More threads than parts do not help.
With `checksum`, the last part is the check. It reads the whole input, so start with it.

Each part searches some positions of the window before it. So the frame usually takes more output than one call: 0.3% to 0.5% at levels up to 12, and 1.1% to 1.6% above.
For 64 MiB, it took 0.1% and 0.4%. The most was 6%, for 4 MiB of source files at level 3.
With `long_distance`, each part first reads that whole window. For 64 MiB with 27 `window_bits`, the parts took 1.5 times the CPU time of one call at level 1, and no more at level 12.
An encoder with a dictionary has no parts.

The [example](../../examples/zstd_parts/main.rs) and its [pool](../../examples/zstd_parts/pool.rs) encode standard input on 4 threads:

```sh
cargo run --release --example zstd_parts --features zstd -- 4 < file > file.zst
```

## Encode With a Dictionary

A small message repeats little in itself. A dictionary holds what the messages of one kind have in common.
Prepare it one time, and lend it to each encoder:

```rust
use rscodec::zstd::{Dictionary, EncodeError, Encoder, EncoderDictionary, Level, Settings};

fn frames(trained: &[u8], messages: &[&[u8]]) -> Result<Vec<Vec<u8>>, EncodeError> {
    let settings = Settings::new(Level::new(3).unwrap());
    let words = vec![0; settings.dictionary_words(trained.len())];
    let dictionary = EncoderDictionary::new(settings, Dictionary::Formatted(trained), words)?;
    let mut encoder = Encoder::with_dictionary(&dictionary, vec![0; dictionary.encoder_words()])?;
    let encode = |message: &&[u8]| {
        let mut output = vec![0; settings.bound(message.len())];
        let len = encoder.frame(message, &mut output)?;
        output.truncate(len);
        Ok(output)
    };
    messages.iter().map(encode).collect()
}
```

`Dictionary::Formatted` takes a dictionary of [`train`](#train-a-dictionary) or of `zstd --train`. `Dictionary::Raw` takes 8 bytes or more that resemble the messages.
A decoder needs the same dictionary. Each frame names the ID of a trained one. For a raw one, the enclosing protocol selects it.
A dictionary with a bad header, table, or repeat offset gives `EncodeError::Dictionary` before any output.

The prepared dictionary has its own copy of the bytes. Threads can share it, and each thread has its own encoder.
`with_dictionary` takes a reference to it. For an encoder that lives longer than the function, give an `Arc`.
An encoder with a dictionary always keeps the window. For messages of at most 128 KiB, set `window_bits` to 17. For a dictionary of 110 KiB:

| Level | `dictionary_words` | `encoder_words` | With 17 `window_bits` |
| --- | --- | --- | --- |
| 1 | 0.2 MiB | 1.2 MiB | 0.8 MiB |
| 3 | 0.6 MiB | 3.4 MiB | 1.2 MiB |
| 9 | 2.1 MiB | 12.6 MiB | 2.7 MiB |
| 19 | 1.8 MiB | 80.8 MiB | 2.4 MiB |

At level 3, with a trained dictionary of 110 KiB, pieces of 256 B from a source archive took 24% less output. Pieces of 2 KiB took 12% less, and pieces of 64 KiB 4% less.
A frame reaches the dictionary until its content is longer than its window or than 8 MiB.

## Train a Dictionary

`train` makes a dictionary from real messages, for others like them. It does the work of `zstd::dict::from_samples`.

```rust
use rscodec::zstd::{EncodeError, Level, Settings, train};

fn trained(messages: &[Vec<u8>]) -> Result<Vec<u8>, EncodeError> {
    let settings = Settings::new(Level::new(3).unwrap());
    let mut dictionary = vec![0; 16 << 10];
    let mut words = vec![0; settings.train_words(dictionary.len())];
    let len = train(settings, messages, &mut words, &mut dictionary)?;
    dictionary.truncate(len);
    Ok(dictionary)
}
```

1. Collect at least a hundred messages of the real use. Give each one as its own sample. The dictionary holds parts of them, so leave out secret data.
2. Select the length, from 512 bytes to 512 KiB. Start with 16 KiB. The dictionary fills it when the samples have enough bytes.
3. Give the level that encodes the messages. The dictionary has entropy tables for the frames of this level.
4. Give the dictionary to the encoder and to each decoder. libzstd and `zstd -D` also take it.

This table gives the output as a share of the input, at level 3. The samples and the messages are different records of one file.

| Messages | Samples | No dictionary | 4 KiB | 16 KiB | 110 KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Package index, 4.3 KB each | 184 | 19.0% | 9.2% | 7.8% | 6.6% |
| Compiler messages, 2.5 KB each | 186 | 32.2% | 9.9% | 9.2% | 10.7% |
| Word definitions, 190 B each | 200,998 | 77.9% | 51.9% | 49.7% | 46.4% |

At level 3, `train_words` is 1.6 MiB for up to 16 KiB, and 5.7 MiB for 110 KiB. No level needs more than 7.4 MiB for 110 KiB.
The time has a limit: of many samples, `train` reads some at equal distances. Of each sample, it reads the first 32 KiB.
On Xeon 6975P-C and Graviton4, `train` took at most 0.13 s for each set of 100 to 100,000 samples of the [benchmark](../../benches/README.md).

`EncodeError::Samples` means that the samples are too few, or that a dictionary saves nothing for them. Then encode without one.

The same samples always give the same bytes. The ID comes from the content, so a new dictionary has a new ID, and each frame names the one it needs.
When the messages change, train again, and keep the old dictionary for the old frames. `FrameHeader::Data` has the `dictionary_id` of a frame. Bytes 4 to 7 of a dictionary hold its ID, in little-endian order.
