# Platform and Feature Support

rscodec 0.1.0 requires Rust 1.101. The tested toolchain is `nightly-2026-11-02`.
The lib uses no unstable Rust features. Before v1.0, minor releases can change (likely, will change) the API.

`base64`, `brotli`, `deflate`, `hex`, and `json` are independent. `gzip` and `zlib` each turn on `deflate`. The default enables only `std`.
With default features disabled, the library uses only `core`. All codecs use caller-owned storage.

| Target        | Run evidence                                                                                                                                                                   |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Linux x86_64  | Xeon 6975P-C ran the portable and supported x86 kernels with and without `std` at `ea85a8e`, including AVX2 and AVX-512. Its default build also passed the secret-path checks. |
| Linux AArch64 | Graviton4 ran base64, hex, and JSON with and without `std` at `ea85a8e`. Its default and native builds also passed the secret-path checks.                                     |
| macOS AArch64 | M1 Pro ran the default and core-only test suites. The JSON reader also had differential fuzz runs on the Neon kernel.                                                          |
| Windows x64   | Native tests at `7074899` passed with and without `std`, including the JSON number-run test and doctests.                                                                      |
| Windows ARM64 | Cobalt 100 ran the tests with and without `std` at `ea85a8e`, with the DIT probe. A Windows CPU without DIT has no run evidence.                                               |
| WebAssembly   | Wasmtime ran the WASI tests with SIMD128 enabled and disabled in [CI at `51b7280`](https://github.com/loadingalias/rscodec/actions/runs/46100650431).                          |

The table lists the targets with run evidence. The `deflate` encoder is portable code. The decoder is portable code apart from two kernels.
An assembly kernel decodes the main loop of each block with a dynamic code on little-endian AArch64, and on x86_64 with BMI2 and SSSE3.
Fixed-code blocks use the portable loop. On x86_64, a CPU with BMI2 runs a copy of the encoder loops compiled for BMI2.
A CPU with BMI2 and SSSE3 also runs the decoder loops in such a copy. Without `std`, the decoder copy and the x86_64 kernel need a build that enables BMI2 and SSSE3.
At `8b31609`, M1 Pro passed the `deflate` and wrapper tests with the AArch64 kernel. Graviton4 decoded the chunks of 13 benchmark rotations with it.
At `80ef37c`, Graviton4 passed all tests with and without `std`. The DEFLATE fuzz target compared the kernel with the checked loops on 3,239,923 inputs, with no failure.
AddressSanitizer does not check the memory accesses inside the kernel, and Miri cannot run it. [Fuzz run](../../fuzz/README.md#raw-deflate)
Before `126784a`, Xeon 6975P-C passed the `deflate` and wrapper tests with the x86_64 kernel, and decoded the chunks of 23 benchmark rotations with it.
That run had a kernel for fixed codes too. `126784a` keeps the same instructions for dynamic codes.
At `7dea0c4`, Xeon 6975P-C passed all tests with and without `std`. The DEFLATE fuzz target compared the x86_64 kernel with the checked loops on 2,620,854 inputs, with no failure.
At `38bc624`, M1 Pro ran the `deflate` tests. Xeon 6975P-C, on the BMI2 copy, and Graviton4 decoded each input of the DEFLATE benchmarks to its bytes, in one call and with `decode_at`.
The Linux hosts last ran the `deflate` tests at `a9c187f`, before the main loop without bounds checks.
At `f90bdad`, Xeon 6975P-C, on the BMI2 copies, and Graviton4 encoded the rotating chunks of the DEFLATE benchmarks at levels 1, 6, and 9, in one call and in 4 KiB pieces, and libdeflate decoded each stream to its input. M1 Pro ran the `deflate` tests at `f90bdad`.
M1 Pro ran the `gzip` and `zlib` tests with rscrypto 0.14.0.
That release is the first with the CRC-32 and Adler-32 changes that the wrapper measurements use.
With `std`, rscrypto selects the kernel for the CPU at run time. Without `std`, it uses the target features of the build.

On Linux x86-64, the experimental DEFLATE decoder matched its checked loops on 630,219 fuzz inputs under AddressSanitizer. Miri also passed the Rust checks of all 18 DEFLATE integration tests on decoder `d339b62`. [Run scope and fuzz seeds](../../fuzz/README.md#raw-deflate)

On the small raw, gzip, and zlib inputs, seven of 18 Xeon cases exceeded 5%. All 18 Graviton4 cases stayed within 5%. [Eight-position comparison](../../benches/README.md#small-deflate-streams-on-linux)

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
