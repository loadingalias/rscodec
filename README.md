# rscodec

Encode and decode base64, base64url, and lowercase hex. Read and write JSON. Encode and decode Brotli, raw DEFLATE, gzip, and zlib.
Decode Zstandard archive frames and restricted XZ streams. All codecs use caller-owned buffers.
The library allocates no memory. The `gzip`, `xz`, `zlib`, and `zstd` features use rscrypto for their checksums.

```toml
[dependencies]
rscodec = { version = "0.1.0", features = ["base64"] }
```

```rust
use rscodec::base64::Profile;

fn main() -> Result<(), rscodec::base64::Error> {
    let mut bytes = [0; 4];
    assert_eq!(Profile::Url.decode(b"AQID_w", &mut bytes)?, [1, 2, 3, 255]);
    Ok(())
}
```

Only enable the features you use. The default feature, `std`, enables runtime CPU detection.
Set `default-features = false` for a `core`-only build. The crate includes the guides and examples. The minimum Rust version is 1.101.
The repository tests `nightly-2026-11-02`.

| Feature   | Operations                                                                         |
| --------- | ---------------------------------------------------------------------------------- |
| `base64`  | Padded base64 and unpadded base64url.                                              |
| `brotli`  | Decode RFC 7932 streams. Encode them at qualities 4, 5, and 6. Available in the source checkout. [Brotli guide](docs/content/brotli.md) |
| `deflate` | Encode raw DEFLATE at levels 1, 6, and 9. Decode it in one call, in pieces through a short output, or into one buffer that holds the history. Not in 0.1.0. |
| `gzip`    | The same operations for gzip members, with their CRC-32 and length checks. Not in 0.1.0. |
| `hex`     | Lowercase hex.                                                                     |
| `json`    | Read borrowed tokens or typed values. Reject duplicate keys. Write compact JSON.   |
| `zlib`    | The same operations for zlib, which is HTTP `deflate`, with its Adler-32 check. Not in 0.1.0. |
| `xml`     | Read XML 1.0 documents in UTF-8: tokens with offsets, or a typed walk of elements. Refuse a DTD. Write compact XML. Faster than each rival in each of the 33 measured cells on Xeon and Graviton4. In the source checkout. [XML guide](docs/content/xml.md) |
| `xz`      | Decode LZMA2 streams in XZ. Block checks are required by default. Experimental in the source checkout. [XZ guide](docs/content/xz.md) |
| `zstd`    | Decode archive frames and dictionaries with bounded work, also on threads that you start. Available in the source checkout. [Archive guide](docs/content/zstd.md) |

For secret data, the constant-time functions `encode_secret` and `decode_secret` avoid branches and memory addresses derived from secret bytes.
[Timing evidence and limits](https://github.com/loadingalias/rscodec/blob/main/docs/content/base64-and-hex.md#timing-evidence)

[Base64 and hex guide](https://github.com/loadingalias/rscodec/blob/main/docs/content/base64-and-hex.md) ·
[Migrate a JSON reader](https://github.com/loadingalias/rscodec/blob/main/docs/content/json.md#migrate-a-json-reader) ·
[DEFLATE guide](https://github.com/loadingalias/rscodec/blob/main/docs/content/deflate.md) ·
[gzip and zlib guide](https://github.com/loadingalias/rscodec/blob/main/docs/content/gzip-and-zlib.md) ·
[Runnable examples](https://github.com/loadingalias/rscodec/tree/main/examples) ·
[Platform support](https://github.com/loadingalias/rscodec/blob/main/docs/content/support.md)

## Benchmarks

A win requires all eight rscodec medians to beat all eight rival medians. Overlapping ranges tie.
The gap compares the mean of the eight medians with the fastest eligible rival's mean.
A positive gap means rscodec took more time. The limit is 5% per case.

### Compression

Each case rotates distinct input chunks in the shipped and native builds.
Brotli and Zstd include one call and sessions. Raw DEFLATE covers one-call encoding at levels 6 and 9.
Linux ran on Xeon 6975P-C and Graviton4. The macOS hosts used virtual Apple M1 processors.
The encoder compares speed against rivals that write no more bytes. If none qualifies, it uses the smallest rival output.

| Operation and measurements | System | Cases | Wins | Ties | Losses | Largest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [Raw DEFLATE encode, levels 6 and 9](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#deflate-direct-reads-at-a0461e1) | Linux | 176 | 164 | 4 | 8 | +3.54% |
| [Brotli encode](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#brotli-encoder-release-comparison-at-1333c86) | Linux | 1,392 | 1,382 | 6 | 4 | +2.64% |
| [Brotli decode](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#brotli-decoder-with-inlined-table-writes) | Linux | 2,320 | 2,316 | 2 | 2 | +2.42% |
| [Zstd decode](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#zstandard-release-comparison-at-8f2aa0c) | Linux | 1,856 | 1,785 | 63 | 8 | +4.01% |
| [Zstd decode](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#macos) | macOS | 928 | 154 | 774 | 0 | +4.97% |

All measured rscodec calls in this table used zero heap after setup.
The [decode comparison](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#deflate-decode-comparison-at-621b206) of raw DEFLATE, gzip, and zlib timed 1,044 cases for each host and build. No case exceeded the limit, and the largest gap was +3.92%.
The [encode comparison](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#deflate-encode-comparison-at-19fa367) timed 1,044 cases at levels 1, 6, and 9 for each host and build. No case exceeded the limit, and the largest gap was +3.92%.

### Base64, Hex, and JSON

#### JSON at `48d75bd`

The [Linux comparison](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#json-comparison-at-48d75bd) measured the unreleased reader and writer on Xeon and Graviton4.
rscodec won 108 of 116 cases (93.1%), tied six and lost two. No mean exceeded the fastest rival's mean by more than 5%.

| Operation | Wins | Ties | Losses |
| --- | ---: | ---: | ---: |
| Visit tokens against tree construction | 35 | 3 | 2 |
| Read the same typed fields | 19 | 1 | 0 |
| Write compact JSON | 38 | 2 | 0 |
| Check decoded keys for duplicates | 16 | 0 | 0 |

Both losses were to sonic-rs in native builds. The Cargo sparse-index visit took 3.80% more time on Xeon.
The compiler diagnostics visit took 2.35% more time on Graviton4.
rscodec allocated nothing during either visit. The sonic-rs trees took 3,384 and 1,029 allocations per input class, respectively.

Before [migrating a reader](https://github.com/loadingalias/rscodec/blob/main/docs/content/json.md#migrate-a-json-reader), check how your application handles duplicate keys.
Both profiles reject repeated decoded keys, even in skipped objects. Only the strict comparisons require every rival to do this.
[All 116 time and heap comparisons](https://github.com/loadingalias/rscodec/blob/main/benches/results/json-48d75bd-scores.csv)

#### Results Through 2026-12-15

Through 2026-12-15, rscodec won 284 of 308 comparisons, tied 14 and lost 10.
It won all 96 secret base64 and hex comparisons.

The shipped Xeon hex decoder at `927d7db` won all 12 comparisons on 2026-12-15.
The other base64 and hex results come from `e03f296` (2026-11-27).
The JSON and floating-point results come from `34ec4e1` (2026-12-15).
Each operation used the same input as its fastest measured rival. Secret operations competed against base64ct or base16ct.

Both Linux hosts ran on AWS. The Xeon used `c8i.xlarge`. Graviton4 used `c8g.xlarge`.
“Shipped” uses the default target features. “Native” uses `-C target-cpu=native`.
Each build ran at eight stack addresses with address randomization off. Each entry gives wins–ties–losses.

| Operation                    | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |         Total |
| ---------------------------- | -----------: | ----------: | ----------------: | ---------------: | ------------: |
| base64 encode                |        4–1–1 |       5–0–1 |             6–0–0 |            5–1–0 |        20–2–2 |
| base64 decode                |        6–0–0 |       6–0–0 |             5–0–1 |            4–0–2 |        21–0–3 |
| hex encode                   |        4–1–1 |       5–1–0 |             2–4–0 |            2–2–2 |        13–8–3 |
| hex decode                   |        6–0–0 |       6–0–0 |             6–0–0 |            6–0–0 |        24–0–0 |
| base64 and hex, secret class |       24–0–0 |      24–0–0 |            24–0–0 |           24–0–0 |        96–0–0 |
| JSON read                    |        8–1–1 |       9–0–1 |            10–0–0 |           10–0–0 |        37–1–2 |
| JSON typed read              |        5–0–0 |       5–0–0 |             5–0–0 |            5–0–0 |        20–0–0 |
| JSON write                   |       10–0–0 |      10–0–0 |             9–1–0 |           10–0–0 |        39–1–0 |
| f64 print                    |        1–1–0 |       1–1–0 |             2–0–0 |            2–0–0 |         6–2–0 |
| f64 read                     |        2–0–0 |       2–0–0 |             2–0–0 |            2–0–0 |         8–0–0 |
| **All cells**                |   **70–4–3** |  **73–2–2** |        **71–5–1** |       **70–3–4** | **284–14–10** |

The ratio below is rscodec time divided by rival time. Base64 and hex sizes count decoded bytes.

| Operation and input       | Build             | Fastest rival | Time ratio |
| ------------------------- | ----------------- | ------------- | ---------: |
| hex encode 256            | Graviton4 native  | const-hex     |      1.047 |
| JSON read b1-sparse-index | Xeon native       | sonic-rs      |      1.047 |
| hex encode 16             | Xeon shipped      | const-hex     |      1.036 |
| base64 encode std-65536   | Xeon shipped      | base64-turbo  |      1.021 |
| base64 encode std-65536   | Xeon native       | base64-turbo  |      1.015 |
| base64 decode url-32      | Graviton4 native  | base64-simd   |      1.012 |
| JSON read canada          | Xeon shipped      | sonic-rs      |      1.011 |
| base64 decode url-32      | Graviton4 shipped | base64-simd   |      1.007 |
| base64 decode url-4096    | Graviton4 native  | encodify      |      1.006 |
| hex encode 4096           | Graviton4 native  | faster-hex    |      1.001 |

[Base64 and hex in the November run (CSV)](https://github.com/loadingalias/rscodec/blob/main/benches/results/e03f296.csv) ·
[Xeon hex decode (CSV)](https://github.com/loadingalias/rscodec/blob/main/benches/results/hex-927d7db-scores.csv) ·
[JSON and floats in the December run (CSV)](https://github.com/loadingalias/rscodec/blob/main/benches/results/json-34ec4e1-scores.csv) ·
[Run the benchmarks](https://github.com/loadingalias/rscodec/blob/main/benches/README.md) ·
[Report a vulnerability](https://github.com/loadingalias/rscodec/security/advisories/new) ·
[Apache-2.0 license](https://github.com/loadingalias/rscodec/blob/main/LICENSE)
