# Platform and Feature Support

rscodec 0.1.0 requires Rust 1.101. The tested toolchain is `nightly-2026-11-02`.
The lib uses no unstable Rust features. Before v1.0, minor releases can change (likely, will change) the API.

`base64`, `deflate`, `hex`, and `json` are independent. `gzip` and `zlib` each turn on `deflate`. The default enables only `std`.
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

## Experimental Brotli Decoder

The independent `brotli` feature runs with or without `std` on the local development branch.
The decoder uses portable Rust. On x86-64, a build with `std` selects the BMI2 command loop when the CPU supports it.
Without `std`, the build target selects that loop. [Decoder guide](brotli.md)

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | M1 Pro passed all 18 Brotli tests with and without `std`, including the work limit on a stored stream. |
| macOS x86-64 under Rosetta | At `999711f`, all 135 decodes of the 45 Google vectors matched the expected bytes. Progress matched `d035b60` across 163,695 calls. |
| Linux x86-64 | Xeon 6975P-C matched 37,914 fragmented calls on 45 Google vectors and 6,570 stored-stream boundary checks. The corrected decoder won 13 of 16 focused cases. Three tied. |
| Linux AArch64 | Graviton4 passed all 18 Brotli tests with and without `std`. It won all 16 focused cases at eight stack positions. |
| Windows x64 | Xeon passed the 14 Brotli tests at `92f4224` and decoded the rotating benchmark streams in one call and in sessions. |

At `487550e`, the shipped Xeon decoder exceeded the 5% limit on 3 of 580 rotating cases. The native build exceeded it on 7.
Both Graviton4 builds met the speed requirement. [Eight-position release comparison](../../benches/README.md#brotli-release-comparison-at-487550e)

The decoder with the direct copy still needs the full release comparison. [Direct copy measurements on both hosts](../../benches/README.md#direct-copy-of-stored-brotli-streams) · [Comparison by host](../../benches/README.md#brotli-prefix-tables) · [30 selected Xeon cases](../../benches/README.md#brotli-decoder-timings-on-xeon) · [Literal context measurements on Xeon and Graviton4](../../benches/README.md#brotli-literal-contexts-in-prefix-entries) · [All 1,160 Linux cases at one stack position](../../benches/README.md#brotli-decoder-across-the-full-corpus) · [Closest cases at eight positions](../../benches/README.md#brotli-cases-closest-to-the-fastest-rival)
