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

On Linux, run the same build for the host triple. On x86-64 Linux, the `cc` crate also builds simdjson and the shim with AddressSanitizer.
At `c4a07d2`, cargo-fuzz 0.13.2 built the target with AddressSanitizer on two hosts with 4 vCPUs.
Each host ran each of the 1,975 non-empty seeds in full, then 600 s with `-fork=4`. No input failed, ran out of memory, or timed out:

| Host                    | Reader kernel                 |      Runs | Corpus |
| ----------------------- | ----------------------------- | --------: | -----: |
| Xeon 6975P-C            | AVX-512                       | 2,613,958 |  3,774 |
| Graviton4 (Neoverse-V2) | Neon with polynomial multiply | 5,004,698 |  4,022 |

The first Linux run, at `5c984b8`, stopped in the shim at the first array or object on both hosts.
Each loop of the shim read a temporary `simdjson_result` after its end. At `c4a07d2`, each loop reads a named value.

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

At `621b206`, each kernel reads both entries that can follow an entry before the branch on its kind, and the AArch64 kernel also decodes fixed-code blocks.
Under the same conditions, the target completed 4,962,599 runs on Graviton4, with a final corpus of 508 entries.
On Xeon 6975P-C it completed 3,774,085 runs, with a final corpus of 507 entries. No input failed, ran out of memory, or timed out.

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

## Zstandard

The Zstandard targets need no simdjson. Build them with `--no-default-features`. libzstd 1.6.0, in `zstd` 0.14.5,
is the independent decoder of the first target and writes the frames of the second.

The `zstd_decode` target reads each input as one frame of at most 64 KiB. It decodes the frame in four ways:

1. One call.
2. A session of 7-byte input pieces and 13-byte outputs.
3. The [three stages](../docs/content/zstd.md#decode-one-frame-on-several-threads) on one thread, with two jobs in flight. The stages must give the result of one call.
4. The stages of the third way with a `Check`. After each block, the same thread hashes the output up to stage 3, and `finish` hashes the rest.
   One `Check` serves each frame of a run in turn. The stages must give the result of one call.

The runs at `2d542db` below compared the first two ways. The runs at `5ed06d7` compared all four.

Each way has an output limit of 512 KiB and a window limit of 8 MiB. The first two ways must end in the same way:
the frame ends at the same byte with the same count of bytes, or each way gives the same cause of refusal.
They must give the same bytes. A session that needs input at the end of the input gets `finish`, which gives `Truncated`, as one call does.

libzstd decodes the first frame of the input with the same output limit. When this crate accepts a frame,
libzstd must accept it at the same byte and give the same bytes. When libzstd accepts a frame that this crate refuses,
the cause must be one of these:

| Cause        | Why libzstd accepts the frame                                                                              |
| ------------ | ---------------------------------------------------------------------------------------------------------- |
| `Data`       | This crate refuses what RFC 8878 forbids. libzstd 1.6.0 accepts a frame whose first of four Huffman streams does not end at its first bit (section 4.2.2). |
| `Window`     | libzstd admits a window above 8 MiB.                                                                       |
| `Dictionary` | The frame names a dictionary. libzstd decodes it with none.                                                |
| `Output`     | The frame declares 2^64 − 1 bytes, more than the output limit. libzstd reads that value as no declared size. |

The `zstd_frames` target reads two parameter bytes and a program of at most 160 KiB:

| Byte | Selects                                                                                                             |
| ---- | ------------------------------------------------------------------------------------------------------------------- |
| 0    | The level −5, −1, 1, 3, 5, 9, 15, or 19: the byte modulo 8. The input piece of the session: 1 plus the byte modulo 97. |
| 1    | Bit 0 adds the checksum. Bit 1 adds the content size. Bit 2 writes raw literals. Bit 3 sets a window of `2^(10 + n)` bytes, where `n` is bits 4 to 7 modulo 8. The output size of the session: 1 plus the byte modulo 131. |

The program builds a body of at most 160 KiB, with two bytes for each step. An even first byte adds a run of at most
64 literals that start at the second byte. An odd first byte copies from a distance that the second byte gives.
So the body has matches at each length and distance, also repeats and overlaps. libzstd writes the body as one frame.
One call into a destination of exactly the body length, and a session, must each give the body.

Fetch Google's vectors as `tests/data/README.md` gives, and install the `zstd` command. Then, from the repository root, write the seeds:
the five frames of the tests and each vector as a frame of at most 64 KiB for the first target, and each of the 16
files of at most 160 KiB as a program for the second. The last seed is a program for a window of 1 KiB:
each period has a match 6 bytes back and then a match 1,017 bytes back.

```sh
python3 - <<'PY'
import subprocess
from pathlib import Path

vectors = Path("tests/data/fetched/brotli")
decode, frames = Path("fuzz/corpus/zstd_decode"), Path("fuzz/corpus/zstd_frames")
decode.mkdir(parents=True, exist_ok=True)
frames.mkdir(parents=True, exist_ok=True)
for path in Path("tests/data/zstd").glob("*.zst"):
    (decode / path.name).write_bytes(path.read_bytes())
originals = sorted(p for p in vectors.iterdir() if ".compressed" not in p.name and p.stat().st_size <= 160 << 10)
for i, path in enumerate(originals):
    # Each program seed takes another level and other flags.
    (frames / path.name).write_bytes(bytes([i, 5 * i + 1]) + path.read_bytes())
    for level in (1, 19):
        frame = subprocess.run(["zstd", "-q", f"-{level}", "--check", "-c", str(path)], check=True, capture_output=True).stdout
        if len(frame) <= 64 << 10:
            (decode / f"{path.name}.{level}.zst").write_bytes(frame)
ring = bytearray([5, 0x0A])
for i in range(40):
    ring += bytes([0xFE, i * 37 & 0xFF])
for i in range(60):
    ring += bytes([0x02, 0x40 + i, 0x05, 0x05, 0x61, 0x7F])
(frames / "window-1024").write_bytes(ring)
PY
```

From `fuzz/`, build both targets and run each one. Use at most ten minutes on a workstation.

```sh
target=aarch64-apple-darwin
cargo fuzz build --no-default-features --debug-assertions --target "$target"
./target/"$target"/release/zstd_decode corpus/zstd_decode -max_total_time=60 -max_len=65536 -timeout=60
./target/"$target"/release/zstd_frames corpus/zstd_frames -max_total_time=60 -max_len=163842 -timeout=60
```

Each target fails on the seeds with a known wrong implementation, in one run each on M1 Pro (C304).
An AArch64 kernel that reads a wrong bit of a two-symbol cell made `zstd_decode` panic.
A session ring of exactly the window size made `zstd_frames` report "the session gives the body" on `window-1024`.

The `zstd_frames` target found that defect in its first 45 s on M1 Pro. A fixed-width copy can change 32 bytes after its
sequence. In a session whose window is smaller than its output, those bytes held the oldest bytes of the window,
and a match at a distance within 32 bytes of the window read them. The ring now holds 32 bytes more than the window.
`a_session_decodes_a_match_near_the_window_distance_after_a_short_match` in `tests/zstd.rs` keeps the case.

On Linux, run the same build for the host triple. At `2d542db`, cargo-fuzz 0.13.2 built both targets with
AddressSanitizer on two hosts with 4 vCPUs. The two targets ran at the same time from the seeds, each with `-fork=2`
for 600 s. No input failed, ran out of memory, or timed out:

| Host                                | `zstd_decode` runs | Corpus | `zstd_frames` runs | Corpus |
| ----------------------------------- | -----------------: | -----: | -----------------: | -----: |
| Xeon 6975P-C, with the BMI2 kernels |          5,364,080 |    749 |             94,305 |    534 |
| Graviton4 (Neoverse-V2)             |         12,807,480 |    934 |            210,381 |    852 |

At `5ed06d7`, `zstd_decode` ran alone on Xeon 6975P-C and on Graviton4, each with 8 vCPUs and `-fork=4`, for 614 s from 38 seeds.
Xeon ran 2,402,413 inputs to a corpus of 994, and Graviton4 3,442,209 inputs to a corpus of 990. No input failed, ran out of memory, or timed out.
The first run of the stages, at `848cad2`, failed in 8 s on Graviton4 and in 22 s on Xeon. Stage 1 accepted a sequence header that one call refuses.
`the_stages_refuse_a_sequence_header_that_one_call_refuses` in `tests/zstd.rs` keeps the input of the Graviton4 run. It is also the 38th seed.

The first Linux run, at `d300646`, made `zstd_decode` panic on both hosts in less than 40 s.
The portable sequence loop took up to 16 literals more than a corrupt block holds.
`sequences_that_take_more_literals_than_the_block_holds_return_an_error` in `tests/zstd.rs` keeps the 41-byte frame.

AddressSanitizer does not check the instructions of the assembly kernels. The targets check the results of a kernel
against libzstd and against the body.

## XML Reader

The `xml_read` target needs no simdjson. Build it with `--no-default-features`. No independent parser checks every
well-formedness constraint, so the target checks the reader against itself:

1. The token visit and the typed walk give each input the same outcome: the same acceptance, or the same refusal at the same offset.
2. Each decoded text, attribute value, and CDATA section fits a buffer of its raw length.

The target uses the kernel that the CPU selects. The kernel tests in `src/xml/tests.rs` compare each kernel of the CPU
with the portable kernel on changed documents and on the W3C suite.

Its seeds are the 3,078 documents of the W3C XML Conformance Test Suite, which [`tests/data/README.md`](../tests/data/README.md) fetches.
From the repository root, replay each seed once:

```sh
cargo build --locked --release --manifest-path fuzz/Cargo.toml --no-default-features --bin xml_read
find tests/data/fetched/xmlconf -name '*.xml' -print0 | xargs -0 ./fuzz/target/release/xml_read
```

For a campaign, copy the non-empty suite documents and the documents of Silesia `xml` into `corpus/xml_read` under
distinct names. From `fuzz/`, run:

```sh
target=x86_64-unknown-linux-gnu
cargo fuzz build xml_read --no-default-features --target "$target" --debug-assertions
mkdir -p artifacts
./target/"$target"/release/xml_read -fork=4 -max_total_time=600 -max_len=16384 \
  -timeout=10 -artifact_prefix=artifacts/ corpus/xml_read
```

At `d1c6558`, cargo-fuzz 0.13.2 built the target with AddressSanitizer on Xeon 6975P-C, with 4 vCPUs and the AVX-512 kernel.
The host ran each of the 3,096 non-empty seeds in full: 3,075 suite documents and 21 Silesia documents. Then it ran 600 s with `-fork=4`.
The campaign completed 39,232,178 runs with a final corpus of 1,186 entries. No input failed, ran out of memory, or timed out.
On the same host, the kernel tests passed with ten times their rounds of changed documents and texts.
