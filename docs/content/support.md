# Platform and Feature Support

rscodec 0.1.0 requires Rust 1.101. The tested toolchain is `nightly-2026-11-02`.
The lib uses no unstable Rust features. Before v1.0, minor releases can change (likely, will change) the API.

`base64`, `brotli`, `deflate`, `hex`, `json`, and `xz` are independent features. `gzip` and `zlib` each turn on `deflate`. The default enables only `std`.
With default features disabled, the library uses only `core`. All codecs use caller-owned storage.

| Target        | Run evidence                                                                                                                                                                   |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Linux x86_64  | Xeon 6975P-C ran the portable and supported x86 kernels with and without `std` at `ea85a8e`, including AVX2 and AVX-512. Its default build also passed the secret-path checks. |
| Linux AArch64 | Graviton4 ran base64, hex, and JSON with and without `std` at `ea85a8e`. Its default and native builds also passed the secret-path checks.                                     |
| macOS AArch64 | M1 Pro ran the default and core-only test suites. The JSON reader also had differential fuzz runs on the Neon kernel.                                                          |
| Windows x64   | Native tests at `7074899` passed with and without `std`, including the JSON number-run test and doctests.                                                                      |
| Windows ARM64 | Cobalt 100 ran the tests with and without `std` at `ea85a8e`, with the DIT probe. A Windows CPU without DIT has no run evidence.                                               |
| WebAssembly   | Wasmtime ran the WASI tests with SIMD128 enabled and disabled in [CI at `51b7280`](https://github.com/loadingalias/rscodec/actions/runs/46100650431).                          |

The table lists the targets with run evidence. The `deflate` encoder and decoder are portable code with no SIMD kernel.
On x86_64, a CPU with BMI2 runs a copy of their loops compiled for BMI2. Without `std`, only a build that enables BMI2 uses that copy.
At `38bc624`, M1 Pro ran the `deflate` tests. Xeon 6975P-C, on the BMI2 copy, and Graviton4 decoded each input of the DEFLATE benchmarks to its bytes, in one call and with `decode_at`.
The Linux hosts last ran the `deflate` tests at `a9c187f`, before the main loop without bounds checks.
At `f90bdad`, Xeon 6975P-C, on the BMI2 copies, and Graviton4 encoded the rotating chunks of the DEFLATE benchmarks at levels 1, 6, and 9, in one call and in 4 KiB pieces, and libdeflate decoded each stream to its input. M1 Pro ran the `deflate` tests at `f90bdad`.
Only M1 Pro ran the `gzip` and `zlib` tests. Their checksums come from rscrypto 0.13.0. With `std`, rscrypto selects the kernel for the CPU at run time. Without `std`, it uses only the target features of the build.

The JSON reader selects SWAR (word-at-a-time scalar code), AVX2, AVX-512, Neon, Neon w/ polynomial multiply, or SIMD128.
The base64 and hex guide lists the kernels and hardware limits for secret data. [Base64 and hex](base64-and-hex.md#timing-evidence)

## Brotli Decoder

The source checkout provides the `brotli` feature with or without `std`.
The decoder uses portable Rust. On x86-64, a build with `std` selects the BMI2 command loop when the CPU supports it.
Without `std`, the build target selects that loop. [Decoder guide](brotli.md)

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | M1 Pro passed all 18 Brotli tests with and without `std`, including the work limit on a stored stream. |
| macOS x86-64 under Rosetta | At `999711f`, all 135 decodes of the 45 Google vectors matched the expected bytes. Progress matched `d035b60` across 163,695 calls. |
| Linux x86-64 | Xeon 6975P-C matched 37,914 fragmented calls on 45 Google vectors and 6,570 stored-stream boundary checks. At `d311e85`, all 18 Brotli tests passed with and without `std`. |
| Linux AArch64 | At `d311e85`, Graviton4 passed all 18 Brotli tests with and without `std`. |
| Windows x64 | Xeon passed the 14 Brotli tests at `92f4224` and decoded the rotating benchmark streams in one call and in sessions. |

At `d311e85`, the shipped and native Xeon builds won 566 and 567 of the 580 rotating cases. Both Graviton4 builds won 579.
Every rotating mean stayed within the 5% limit. On repeated inputs, six shipped and four native Xeon cases exceeded 5%. Both Graviton4 builds won all 295 repeated cases. [Full comparison and raw measurements](../../benches/README.md#brotli-release-comparison-at-d311e85)

## Brotli Encoder

The encoder uses portable Rust. On x86-64 and AArch64, it prefetches the table rows of its next match search. [Encoder guide](brotli.md#encode-a-stream)

| Target | Encoder evidence |
| --- | --- |
| macOS AArch64 | At `8c78a71`, M1 Pro passed the encoder tests with and without `std`, and two sessions past 4 GiB. |
| WebAssembly | In [CI at `716e524`](https://github.com/loadingalias/rscodec/actions/runs/48845354492), Wasmtime passed the 16 encoder tests on `wasm32-wasip1` with SIMD128 enabled and disabled. |
| Linux x86-64 | At `8c78a71`, Xeon 6975P-C gave each stream of the release comparison its planned size, in the shipped and native builds. In CI at `716e524`, the 17 encoder tests passed with and without `std`. |
| Linux AArch64 | At `8c78a71`, Graviton4 gave each stream of the release comparison its planned size, in the shipped and native builds. At `1ce9557`, it passed the 17 encoder tests with and without `std`. |

At `8c78a71`, the shipped and native builds won 1,318 of 1,392 cases on both hosts. 17 cases took more than 5% longer than their rival. [Encoder comparison](../../benches/README.md#brotli-encoder-release-comparison-at-8c78a71)

## XZ Decoder

The `xz` feature decodes with or without `std`. Its CRC-32, CRC-64/XZ, and SHA-256 checks use rscrypto. [XZ guide](xz.md)
On little-endian AArch64 and on x86-64, an assembly loop decodes the LZMA symbols. The x86-64 loop uses only instructions of the x86-64 baseline.
The portable Rust loop decodes on the other targets, and decodes the last symbols before the end of an input piece. Both loops give the same output, error, and error offset.

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | At `008656c`, M1 Pro passed the 14 XZ tests and the test suites with and without `std`. |
| macOS x86-64 under Rosetta | At `008656c`, the x86-64 loop passed the 14 XZ tests in the test and release builds. |
| Linux x86-64 | At `008656c`, Xeon 6975P-C passed the tests with and without `std`. A differential fuzz run of 600 s compared one call with 1-byte outputs on 3,388,350 inputs. |
| Linux AArch64 | At `008656c`, Graviton4 passed the tests with and without `std`. A differential fuzz run of 600 s compared one call with 1-byte outputs on 3,052,791 inputs. |
| WebAssembly | At `5ea8dee`, before the assembly loops, Wasmtime passed the 13 XZ tests on 32-bit WebAssembly. |

At `008656c`, the release comparison ran 936 cases on Xeon 6975P-C and Graviton4, in the shipped and native builds. rscodec won 631, tied 89, and lost 216.
One case took more than 5% longer than lzma-turbo, a tie at +5.29% with one slow position. No rscodec row allocated memory after setup. [Full comparison and raw measurements](../../benches/README.md#xz-decoder-release-comparison-at-008656c)
