# Fuzz the Codecs

## JSON Reader

The `read` target runs both JSON profiles. It compares token visits, typed reads, alternating skips,
whole-value skips, and reads that leave validation to the reader.
It checks retained keys and values in order, number conversions, and the first error kind and byte offset.

Two independent parsers check the RFC tree. serde_json sorts keys and drops earlier duplicates.
The simdjson shim preserves every member in order. The harness checks each exception against the input.

| Difference            | Required evidence                                                                                                    |
| --------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Duplicate key         | The error points to a repeated decoded key in the same object.                                                       |
| Depth                 | Only simdjson can accept the empty 128th container when the harness limit is 127.                                    |
| Numeric overflow      | Replace each verified overflow with zero, pad with spaces to preserve offsets, and compare the whole document again. |
| UTF-8 byte order mark | Compare simdjson with the rscodec result after removing the mark.                                                    |

## Build and Replay

Fetch simdjson 5.2.0 and verify both files. Only the fuzz workspace builds its C++ shim.

```sh
cd fuzz
mkdir -p simdjson
for name in simdjson.h simdjson.cpp; do
  curl -fsSL -o "simdjson/$name" "https://github.com/simdjson/simdjson/releases/download/v5.2.0/$name"
done
sha256sum -c simdjson.sha256    # On macOS: shasum -a 256 -c simdjson.sha256
```

From the repository root, run the comparison tests and replay each permanent seed once.

```sh
cargo test --locked --manifest-path fuzz/Cargo.toml --bin read
cargo build --locked --release --manifest-path fuzz/Cargo.toml --bin read
./fuzz/target/release/read tests/data/fuzz-seeds/*.json
```

Both seeds are 4,096 bytes and enter the dense number loop. The valid seed emits 988 numbers.
The malformed seed emits 987 numbers and returns `Syntax` at byte 4,093.

## Run a Campaign

From `fuzz/`, build for the host you intend to test. This example selects Apple Silicon.
The target uses the CPU's selected reader. The kernel differential tests also replay the saved corpus.

```sh
target=aarch64-apple-darwin
cargo fuzz build read --target "$target" --debug-assertions
mkdir -p artifacts corpus/read
cp ../tests/data/fuzz-seeds/*.json ../tests/data/fuzz/* ../tests/data/JSONTestSuite/test_parsing/*.json corpus/read/
for file in ../benches/data/json/*/*.jsonl; do split -l 1 "$file" "corpus/read/$(basename "$file")-"; done
cp ../benches/data/json/a*/*.json corpus/read/
./target/"$target"/release/read -fork=4 -max_total_time=600 -max_len=4096 \
  -timeout=10 -dict=json.dict -artifact_prefix=artifacts/ corpus/read
```

Use at most ten minutes on a workstation. A failure saves its input under `artifacts/`.
In fork mode, send SIGTERM to the parent to stop early.

To minimize a corpus, build the target on each architecture you tested. Run each binary once against the same initially empty output directory.

```sh
mkdir minimized
./target/"$target"/release/read -merge=1 -use_counters=0 -max_len=4096 minimized corpus/read
```

Review the result before replacing `tests/data/fuzz/`. Keep both permanent inputs in `tests/data/fuzz-seeds/`.

## Raw DEFLATE

The `deflate` target compares one call with the checked loops on the same raw stream.
The checked decoder takes seven input bytes and up to 13 output bytes per call.
Both decoders must give the same output and status, or the same error kind and byte offset.
They must also agree on the input position when the stream ends or needs more input. The input and output limits are each 64 KiB.

From the repository root, create one seed for each DEFLATE block type. Each stream decodes to 46,425 bytes.

```sh
python3 - <<'PY'
from pathlib import Path
import zlib

corpus = Path("fuzz/corpus/deflate")
corpus.mkdir(parents=True, exist_ok=True)
data = (bytes(range(256)) + b"The decoder retains its history.\n" * 11) * 75
for name, level, strategy in [("stored", 0, 0), ("fixed", 6, zlib.Z_FIXED), ("dynamic", 6, 0)]:
    encoder = zlib.compressobj(level, zlib.DEFLATED, -15, 8, strategy)
    (corpus / name).write_bytes(encoder.compress(data) + encoder.flush())
PY
```

Run one approved five-minute campaign from the repository root. The default sanitizer is AddressSanitizer.

```sh
cargo fuzz run --no-default-features deflate -- -max_total_time=300 -max_len=65536
```

On Linux x86-64, the `d339b62` decoder completed 630,219 runs in 301 seconds with AddressSanitizer.
The stored, fixed, and dynamic seeds produced a final corpus of 562 entries. The seed was 4155319030.
Both decode paths agreed throughout the campaign.

On the same decoder, ten DEFLATE integration tests passed directly under Miri.
Seven longer tests passed their original assertions in 363 disjoint batches. Native libdeflate checked all 704 streams before Miri ran the Rust calls.
For the remaining test, Miri ran the Rust encoder and decoder against 33 streams checked by native libdeflate.
These results cover the 18 DEFLATE integration tests on Linux x86-64 with the pinned nightly. Miri reported no error.

On Graviton4 at `80ef37c`, one call ran the AArch64 kernel of the main loop. The same seeds and limits ran for 600 s with `-fork=2`
on a host with 4 vCPUs. The target completed 3,239,923 runs with a final corpus of 621 entries, and no input failed, ran out of memory,
or timed out. AddressSanitizer does not instrument the instructions of the kernel, so this run checks the kernel by its results.

On Xeon 6975P-C at `7dea0c4`, one call ran the x86-64 kernel, with BMI2 and SSSE3, under the same conditions. The target completed
2,620,854 runs with a final corpus of 516 entries, and no input failed, ran out of memory, or timed out.
At `13d59c3`, the kernel also decodes fixed-code blocks. The same run completed 2,724,831 runs with a final corpus of 466 entries, with no failure.

## Brotli

The Brotli targets need no simdjson. Build them with `--no-default-features`.

The `brotli_decode` target reads each input as a stream of at most 64 KiB. It decodes the stream in three ways:

1. One call.
2. A session of 7-byte input pieces and 13-byte outputs.
3. `decode_at` into one buffer, in 5-byte input pieces.

Each way has an output limit of 256 KiB. The three ways must end in the same way: the stream ends at the same byte,
the decoder needs more input, the output is full, or the same error kind at the same offset. They must give the same bytes.
A decode with a window gets `1 << WBITS` bytes, the least that the stream header allows. So the ring wraps within
the output limit for each WBITS up to 17.

Google's decoder, `brotlic` 0.8.4, decodes the stream with the same output limit. When either decoder completes the stream,
the other must complete it at the same byte with the same bytes. When neither reports an error, the shorter output
must start the longer one. Google decodes ahead of its output, so either decoder can stop at an error that the other
has not reached. That is not a difference.

The `brotli_encode` target reads four parameter bytes and a body of at most 160 KiB:

| Byte | Selects                                                                                       |
| ---- | --------------------------------------------------------------------------------------------- |
| 0    | Quality 4, 5, or 6: the byte modulo 3                                                         |
| 1    | Window bits from 10 to 24: 10 plus the byte modulo 15                                         |
| 2    | Input piece: 1 plus the square of the byte                                                    |
| 3    | Output size from 1 to 64 bytes: 1 plus the byte modulo 64. Bit 7 adds a sync flush after each piece but the last. |

One call encodes the body, and a session encodes it again after `reset`. Without sync, the session must give the bytes
of one call. With sync, a session makes at most 64 flushes. The decoder of this crate, with a window of exactly
`1 << window bits` bytes, and Google's decoder must give the body from each stream.

Fetch Google's vectors as `tests/data/README.md` gives. Then, from the repository root, write the seeds:
each of the 45 streams for the decoder, and each of the 16 other files of at most 160 KiB for the encoder.

```sh
python3 - <<'PY'
from pathlib import Path

vectors = Path("tests/data/fetched/brotli")
decode, encode = Path("fuzz/corpus/brotli_decode"), Path("fuzz/corpus/brotli_encode")
decode.mkdir(parents=True, exist_ok=True)
encode.mkdir(parents=True, exist_ok=True)
for path in vectors.iterdir():
    if ".compressed" in path.name:
        (decode / path.name).write_bytes(path.read_bytes())
originals = sorted(p for p in vectors.iterdir() if ".compressed" not in p.name and p.stat().st_size <= 160 << 10)
for i, path in enumerate(originals):
    # Each seed takes another quality and window. Every fourth adds sync flushes.
    prefix = bytes([i % 3, i, 3 * i + 2, (7 * i + 13) % 64 | (0x80 if i % 4 == 3 else 0)])
    (encode / path.name).write_bytes(prefix + path.read_bytes())
PY
```

From `fuzz/`, build both targets and run each one. Use at most ten minutes on a workstation.

```sh
target=aarch64-apple-darwin
cargo fuzz build --no-default-features --debug-assertions --target "$target"
./target/"$target"/release/brotli_decode corpus/brotli_decode -max_total_time=60 -max_len=65536 -timeout=60
./target/"$target"/release/brotli_encode corpus/brotli_encode -max_total_time=60 -max_len=163844 -timeout=60
```

Each target fails on the seeds with a known wrong implementation, in one run each on M1 Pro (C318).
A copy that ignores the end of the ring made the decoder panic on `zerosukkanooa`, which has a 10-bit window.
A search that ignores the window gave a stream that the decoder refused with `Distance` at byte 21, on `backward65536` with 14 bits.

On Linux, run the same build for the host triple. At `f6c426e`, cargo-fuzz 0.13.2 built both targets with
AddressSanitizer on two hosts with 4 vCPUs. The two targets ran at the same time from the seeds, each with `-fork=2`
for 600 s. No input failed, ran out of memory, or timed out:

| Host                             | `brotli_decode` runs | Corpus | `brotli_encode` runs | Corpus |
| -------------------------------- | -------------------: | -----: | -------------------: | -----: |
| Xeon 6975P-C, with the BMI2 loop |               87,670 |  1,068 |               17,722 |  2,374 |
| Graviton4 (Neoverse-V2)          |              121,858 |    980 |               18,514 |  2,625 |
