# Platform and Feature Support

rscodec 0.2.2 requires Rust 1.101 and uses no unstable feature. The tested toolchain is `nightly-2026-11-02`. The API can change before 1.0.

`base64`, `brotli`, `deflate`, `hex`, `json`, `xml`, `xz`, and `zstd` are independent features. `gzip` and `zlib` each turn on `deflate`.
The default enables only `std`. Without it, the library uses only `core`.
The one dependency is rscrypto, for the checksums of `gzip`, `zlib`, `xz`, and `zstd`.

XML [sessions](xml.md#read-a-document-in-pieces), [namespaces](xml.md#resolve-namespaces), [DTDs](xml.md#read-an-internal-dtd), and [external entities](xml.md#read-external-entities) require `main`. [Migrate from 0.2.2](xml.md#migrate-from-022)

## Kernels

Each codec has portable Rust for every target. These targets have a faster kernel:

| Codec | x86-64 | Little-endian AArch64 | wasm32 with `simd128` |
| --- | --- | --- | --- |
| [base64, hex](base64-and-hex.md#kernels) | SSSE3, AVX2, AVX-512 | Neon | SIMD128 |
| JSON | SSE2, AVX2, AVX-512 | Neon, with or without PMULL | SIMD128 |
| XML | SSE2, AVX2, AVX-512 | Neon | SIMD128 |
| DEFLATE, gzip, zlib | BMI2 and SSSE3 | Assembly decoder | None |
| Zstandard | BMI2 | Assembly | None |
| Brotli decoder | BMI2 | None | None |
| XZ | Assembly for each CPU | Assembly | None |

With `std`, the crate selects the kernel for the CPU at run time. Without `std`, it uses only the target features of the build.

## Run Evidence

Each push to `main` runs the tests of every codec in CI:

- Linux x86-64 on an AMD EPYC with AVX-512, with and without `std`.
- wasm32 in Wasmtime, with and without SIMD128.

The same tests pass on macOS AArch64, on an M1 Pro, before each merge. macOS x86-64 runs only under Rosetta 2.
These hosts last passed the tests at these commits:

| Codec | Linux on Xeon 6975P-C and Graviton4 | Windows x64 | Windows ARM64 on Cobalt 100 |
| --- | --- | --- | --- |
| base64, hex, JSON | `96a5749` | `7074899` | `ea85a8e` |
| DEFLATE, gzip, zlib | `621b206` | None | None |
| Brotli | `96a5749` | `92f4224`, decoder | None |
| Zstandard | `5ed06d7` | None | None |
| XZ | `7c70c7c` | None | None |
| XML | `77b0f55` | None | None |

No Windows CPU without data independent timing (DIT) has run the tests.

[Speed against the fastest rivals](../../benches/README.md#results) · [Fuzz campaigns](../../fuzz/README.md#last-campaigns) · [Timing evidence for secrets](base64-and-hex.md#timing-evidence)
