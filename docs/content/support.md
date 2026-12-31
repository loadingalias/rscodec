# Platform and Feature Support

rscodec 0.4.2 requires Rust 1.101 and uses no unstable feature. CI checks it with stable Rust 1.101, and tests it with `nightly-2026-12-19`. The API can change before 1.0.

`base64`, `brotli`, `bzip2`, `deflate`, `hex`, `json`, `protobuf`, `xml`, `xz`, and `zstd` are independent features. `gzip` and `zlib` each turn on `deflate`.
The default enables only `std`. Without it, the library uses only `core`.
The one dependency is rscrypto, for the checksums of `bzip2`, `gzip`, `zlib`, `xz`, and `zstd`.

## Migrate From 0.3.0

1. To read one XZ stream inside another format, add `one_stream()` to the `xz::Decoder`. [Concatenated streams](xz.md#concatenated-streams)
   The decoder now reads the whole file, so other bytes after the stream give `ErrorKind::TrailingData`.
2. Add a wildcard arm to each `match` on `xz::ErrorKind` or `zstd::ErrorKind`. Both are `#[non_exhaustive]` now.
3. Lend at least the bytes that `xz::ErrorKind::Dictionary` gives. It now gives what the block needs, which can be less than its declared dictionary.
4. If your code keeps the size of an encoder buffer as a number, take it from its function again.
   The Brotli encoder needs 15 words and 63 bytes more, and the Zstandard encoder at most 16,404 words more.
   `zstd::Settings::bound` gives 4 bytes more for a short input, and up to 1% more with a small window.

From 0.4.0, do only step 4, and only for a Zstandard encoder at level 3 with `window_bits` of 14 or less. It needs 8,192 words more.
From 0.2.2, first [migrate the XML code](xml.md#migrate-from-022).

## Kernels

Each codec has portable Rust for every target. Protocol Buffers and the XZ filters have only that. These targets have a faster kernel:

| Codec | x86-64 | Little-endian AArch64 | wasm32 with `simd128` |
| --- | --- | --- | --- |
| [base64, hex](base64-and-hex.md#kernels) | SSSE3, AVX2, AVX-512 | Neon | SIMD128 |
| JSON | SSE2, AVX2, AVX-512 | Neon, with or without PMULL | SIMD128 |
| XML | SSE2, AVX2, AVX-512 | Neon | SIMD128 |
| DEFLATE, gzip, zlib | BMI2 and SSSE3 | Assembly decoder | None |
| Zstandard | BMI2, AVX2, and assembly in the encoder | Assembly decoder | None |
| Brotli decoder | BMI2 | None | None |
| bzip2 | AVX2, AVX-512 | Neon | None |
| XZ | Assembly decoder for each CPU, and AVX2 in the encoder | Assembly decoder | None |

With `std`, the crate selects the kernel for the CPU at run time. Without `std`, it uses only the target features of the build.

## Run Evidence

Each push to `main` runs the tests of every codec in CI:

- Linux x86-64 on an AMD EPYC with AVX-512, with and without `std`.
- wasm32 in Wasmtime, with and without SIMD128.

It also builds every codec for Windows x64 and ARM64. A workflow that starts by hand runs the tests there.

The same tests pass on macOS AArch64, on an M1 Pro, before each merge. macOS x86-64 runs only under Rosetta 2.
These hosts last passed the tests at these commits:

| Host | Commit | Codecs |
| --- | --- | --- |
| Linux on Xeon 6975P-C and Graviton4 | `b35deae` | All |
| Windows x64 on AMD Zen 3 | `bdd4fe5` | All |
| Windows ARM64 on Cobalt 100 | `bdd4fe5` | All |
| Windows x64 on Intel Emerald Rapids | `89f0cd0` | All |
| Windows x64 on AMD Zen 4 | `dbddc21` | All |
| Windows ARM64 on Neoverse V3 | `bbeea35` | All but bzip2 |

On a Windows ARM64 CPU without data independent timing (DIT), the probe of `with_dit` faults, and `with_dit` recovers. No such CPU has run the tests.
On Cobalt 100, the tests of base64, hex, and secret JSON strings pass with a probe that faults.
Releases 0.1.0 to 0.2.2 do not recover, and the fault ends the process. Update to 0.3.0 or later.

[Speed against the fastest rivals](../../benches/README.md#results) · [Fuzz campaigns](../../fuzz/README.md#last-campaigns) · [Timing evidence for secrets](base64-and-hex.md#timing-evidence)
