# Fuzz the Codecs

Fourteen targets compare each codec with an independent library, with another path of the crate, or with both.

| Target | Input | Check |
| --- | --- | --- |
| `read` | JSON text | Token visits, `Tokens`, typed reads, and skips give the same values and the same first error, with each profile. serde_json and simdjson 5.2.0 agree. |
| `deflate` | Raw DEFLATE stream | One call and the checked loops give the same bytes, status, and error. |
| `brotli_decode` | Brotli stream | One call, a session, and `decode_at` give the same bytes and the same end. Google's decoder agrees. |
| `brotli_encode` | Four parameter bytes and a body | A session without a sync flush gives the bytes of one call. This crate and Google's decoder decode each stream to the body. |
| `bzip2_decode` | bzip2 file | One call, two sessions, and the [stages](../docs/content/bzip2.md#decode-a-file-on-several-threads) give the same bytes and the same end. bzip2 1.0.8 agrees. |
| `zstd_decode` | Zstandard frame | One call, a session in short pieces and in one piece, and the [stages](../docs/content/zstd.md#decode-one-frame-on-several-threads), with and without a `Check`, give the same bytes and the same end. libzstd 1.6.0 agrees. |
| `zstd_encode` | Four parameter bytes, a raw dictionary or the last distances and content of a trained one, and a body | libzstd 1.6.0 and this crate decode each frame to the body, in the window of the encoder, and the frame of the parts of a longer input to that input. A session that declares the size, and an output with no byte to spare, give the bytes of one call. |
| `zstd_frames` | Two parameter bytes and a program that builds a body | One call and a session decode the frame of libzstd to the body. |
| `zstd_train` | The length and the level of a dictionary in three bytes, and samples, one for each line | The samples give the same dictionary in each workspace. libzstd 1.6.0 decodes a frame that this crate encodes after it. |
| `xz_decode` | `.xz` or `.lzma` file | One call and a session give the same bytes and the same end. No dictionary larger than the output limit is necessary. |
| `xml_read` | Six parameter bytes, an XML document, and its external entities | The token visit, the typed walk, and a session accept the document, or refuse it at the same offset. The session reads the document in pieces, and gives the tokens of the visit. Each decoded text fits its raw length. The secret read of the root gives the text of the public read, or refuses its form. |
| `xml_write` | Four parameter bytes and a list of events | One call and a session with a short buffer take the same events, refuse the others at the same offsets, and give the same bytes. The reader gives the accepted events back. |
| `protobuf_read` | Two parameter bytes and a Protocol Buffers message | One call, a session, and a walk that skips each value give the same fields and the same refusal. prost gives the same fields. Each byte field also reads as a string, as lists, and as a message. |
| `protobuf_write` | Two parameter bytes and a program of calls | Each accepted call adds the bytes of the encoder of prost. Each other call gives its refusal at its offset, and adds nothing. |

No target compares a SIMD or assembly kernel with the portable code. The kernel tests in `src/` do.
AddressSanitizer does not check the instructions of the assembly kernels.

## Build and Replay

Only `read` uses simdjson. Fetch it and verify both files:

```sh
cd fuzz
mkdir -p simdjson
for name in simdjson.h simdjson.cpp; do
  curl -fsSL -o "simdjson/$name" "https://github.com/simdjson/simdjson/releases/download/v5.2.0/$name"
done
sha256sum -c simdjson.sha256    # On macOS: shasum -a 256 -c simdjson.sha256
```

Fetch the [test data](../tests/data/README.md) and install the `zstd` command.
From the repository root, write the seeds, build the targets, and replay each seed once:

```sh
python3 -I fuzz/seeds.py
cargo build --locked --release --manifest-path fuzz/Cargo.toml
for target in read deflate brotli_decode brotli_encode bzip2_decode zstd_decode zstd_encode zstd_frames zstd_train \
  xz_decode xml_read xml_write protobuf_read protobuf_write; do
  ./fuzz/target/release/$target -runs=0 "fuzz/corpus/$target" || break
done
```

Without simdjson, add `--no-default-features` to the build, and leave out `read`.
After a change to `read.rs`, test its comparison: `cargo test --locked --manifest-path fuzz/Cargo.toml --bin read`.

## Run a Campaign

From the repository root, run one target for ten minutes:

```sh
cargo fuzz run --no-default-features --debug-assertions --target "$(rustc --print host-tuple)" deflate -- \
  -fork=4 -ignore_timeouts=0 -ignore_ooms=0 -max_total_time=600 -timeout=60 -max_len=65536
```

Without the two `ignore` options, a campaign with `-fork` ends with success after a timeout or an exhausted memory.

For `read`, leave out `--no-default-features` and add `-dict=fuzz/json.dict`. Set `-max_len` for the target:

| Target | `-max_len` |
| --- | ---: |
| `read`, `xml_write`, `protobuf_read`, `protobuf_write` | 4,096 |
| `xml_read` | 16,384 |
| `deflate`, `brotli_decode`, `bzip2_decode`, `zstd_decode`, `zstd_train`, `xz_decode` | 65,536 |
| `zstd_frames` | 163,842 |
| `brotli_encode`, `zstd_encode` | 163,844 |

A failure saves its input under `fuzz/artifacts/`. To stop a campaign early, send SIGTERM to the parent process.

## Accepted Differences

`read` accepts a difference from a rival parser only with its evidence:

| Difference | Evidence |
| --- | --- |
| Duplicate key | The error points to a repeated decoded key of the same object. With `RepeatedKeys`, simdjson agrees on each member. |
| Depth | Only simdjson accepts an empty 128th container, above the limit of 127. |
| Numeric overflow | With zero in place of each overflow, the parsers agree on the whole document. |
| Byte order mark | simdjson agrees with rscodec on the document after the mark. |

Google's decoder decodes ahead of its output. So one Brotli decoder can stop at an error that the other has not reached.
When neither reports an error, the shorter output must start the longer one.

`zstd_decode` accepts a refusal by rscodec of a frame that libzstd accepts only with one of these causes:

| Cause | Why libzstd accepts the frame |
| --- | --- |
| `Data` | libzstd 1.6.0 accepts a first Huffman stream that does not end at its first bit. RFC 8878 section 4.2.2 forbids it. |
| `Window` | libzstd admits a window above 8 MiB. |
| `Dictionary` | libzstd decodes a frame that names a dictionary with none. |
| `Output` | libzstd reads a declared size of 2^64 − 1 as no declared size. |

## Last Campaigns

These campaigns ran with AddressSanitizer on Linux. No input failed, ran out of memory, or timed out.

| Target | Commit | Xeon 6975P-C runs | Graviton4 runs | Later changes of the tested code |
| --- | --- | ---: | ---: | --- |
| `read` | `1327484` | 2,567,843 | 4,885,167 | None |
| `deflate` | `621b206` | 3,774,085 | 4,962,599 | None |
| `brotli_decode` | `f6c426e` | 87,670 | 121,858 | The prefix table writes |
| `brotli_encode` | `f6c426e` | 17,722 | 18,514 | The match search, the block types, and the start of the tables |
| `bzip2_decode` | `83a479f` | 87,178 | 128,326 | None |
| `zstd_decode` | `5ed06d7` | 2,402,413 | 3,442,209 | The build of the FSE tables, the registers of the x86-64 sequence kernel, and the output of a session as its history |
| `zstd_encode` | `170734d` | 28,590 | 46,445 | The build of the FSE tables |
| `zstd_frames` | `8f2aa0c` | 82,695 | 212,826 | The split of the sequence kernel in two halves, and the changes of `zstd_decode` |
| `zstd_train` | `170734d` | 27,822 | 44,913 | The build of the FSE tables |
| `xz_decode` | `5701a7a` | 773,440 | 1,790,602 | None |
| `xml_read` | `77b0f55` | 1,904,408 | 4,292,508 | The secret read |
| `xml_write` | `77b0f55` | 470,416 | 897,485 | The copy of short values |
| `protobuf_read` | `c927357` | 1,863,511 | 3,848,167 | None |
| `protobuf_write` | `c927357` | 1,770,769 | 3,291,571 | None |
