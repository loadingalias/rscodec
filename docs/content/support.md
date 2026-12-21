# Platform and Feature Support

rscodec 0.2.2 requires Rust 1.101. The tested toolchain is `nightly-2026-11-02`.
The library uses no unstable Rust features. Before 1.0, each minor release can change the API.

`base64`, `brotli`, `deflate`, `hex`, `json`, `xml`, `xz`, and `zstd` are independent codec features. `gzip` and `zlib` each turn on `deflate`. The default enables only `std`.
With default features disabled, the library uses only `core`. All codecs use caller-owned storage.

| Target        | Run evidence                                                                                                                                                                                                                                                    |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux x86_64  | Xeon 6975P-C ran the portable and supported x86 kernels with and without `std` at `ea85a8e`, including AVX2 and AVX-512. Its default build also passed the secret-path checks. At `c4a07d2`, the JSON reader had a differential fuzz run on the AVX-512 kernel. |
| Linux AArch64 | Graviton4 ran base64, hex, and JSON with and without `std` at `ea85a8e`. Its default and native builds also passed the secret-path checks. At `c4a07d2`, the JSON reader had a differential fuzz run on the Neon kernel with polynomial multiply.               |
| macOS AArch64 | M1 Pro ran the default and core-only test suites. The JSON reader also had differential fuzz runs on the Neon kernel.                                                                                                                                           |
| Windows x64   | Native tests at `7074899` passed with and without `std`, including the JSON number-run test and doctests.                                                                                                                                                       |
| Windows ARM64 | Cobalt 100 ran the tests with and without `std` at `ea85a8e`, with the DIT probe. A Windows CPU without DIT has no run evidence.                                                                                                                                |
| WebAssembly   | Wasmtime ran the WASI tests with SIMD128 enabled and disabled in [CI at `51b7280`](https://github.com/loadingalias/rscodec/actions/runs/46100650431).                                                                                                           |

The JSON reader selects SWAR (word-at-a-time scalar code), AVX2, AVX-512, Neon, Neon w/ polynomial multiply, or SIMD128.
The base64 and hex guide lists the kernels and hardware limits for secret data. [Base64 and hex](base64-and-hex.md#timing-evidence)

## DEFLATE, gzip, and zlib

The decoder uses an assembly loop on little-endian AArch64, and on x86-64 with BMI2 and SSSE3.
Each loop decodes fixed and dynamic codes. Other targets use the Rust loop.
The encoder uses Rust and selects a BMI2 loop on x86-64 CPUs with BMI2.
Without `std`, the x86-64 loops require the corresponding target features at build time.

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | At `621b206`, M1 Pro passed the DEFLATE and wrapper tests with the assembly loop. |
| macOS x86-64 under Rosetta | At `621b206`, the 34 DEFLATE and wrapper tests passed with and without `ROSETTA_ADVERTISE_AVX=1`. With the variable, Rosetta reports BMI2 and the decoder uses its assembly loop. These runs check correctness only. |
| Linux AArch64 | At `621b206`, Graviton4 passed the tests with and without `std`. The fuzz target compared 4,962,599 inputs with the checked loops. |
| Linux x86-64 | At `621b206`, Xeon 6975P-C passed the tests with and without `std`. The fuzz target compared 3,774,085 inputs with the checked loops. |

Neither fuzz run found a difference. AddressSanitizer cannot check memory accesses inside the assembly loops. Miri cannot run these loops.
At `d339b62`, Miri passed the Rust checks of all 18 DEFLATE integration tests on Linux x86-64.
The earlier Rust decoder matched its checked loops on 630,219 fuzz inputs. [Run scope and seeds](../../fuzz/README.md#raw-deflate)

One test decodes two literals and a match in one pass of the main loop.
The pass reads 63 bits through the main distance table, or 70 bits through a distance link.
At `621b206`, each assembly loop without the refill before the distance fails this test, on AArch64 and on x86-64.
At `621b206`, each host ran the [decode comparison](../../benches/README.md#deflate-decode-comparison-at-621b206) of the shipped and native builds on 1,044 decode cells.
No decode cell is more than 5% behind the fastest rival. The largest gap is 3.92%, on Xeon in the native build.
At `19fa367`, each host ran the [encode comparison](../../benches/README.md#deflate-encode-comparison-at-19fa367) of the shipped and native builds on 1,044 encode cells.
No encode cell is more than 5% behind the fastest rival. The largest gap is 3.92%, on Graviton4 in the shipped build. libdeflate decoded each stream of that comparison to its input.

At `8365be2`, seven of 18 small raw, gzip, and zlib cases exceeded the 5% limit on Xeon.
All 18 met the limit on Graviton4. These results precede both assembly loops. [Eight-position comparison](../../benches/README.md#small-deflate-streams-on-linux)

At `f90bdad`, Xeon and Graviton4 encoded rotating chunks at levels 1, 6, and 9 in one call and in 4 KiB pieces.
Libdeflate decoded every stream to its input. M1 Pro passed the DEFLATE tests.
At `a0461e1`, Xeon and Graviton4 each ran the [level 6 and 9 comparison](../../benches/README.md#deflate-direct-reads-at-a0461e1) in both builds.
Libdeflate decoded all 4,158 one-call raw streams per build. M1 Pro also checked fragmented calls and sync flushes.

M1 Pro ran the `gzip` and `zlib` tests with and without `std`.
The x86-64 tests passed under Rosetta with and without AVX2 and BMI2.
Wasmtime 51.0.0 ran seven [wrapper tests](../../tests/wrappers.rs) on `wasm32-wasip1` with and without SIMD128.
Both WebAssembly builds passed these tests with and without `std`.
The split test constructs each encoder by value on a 1 MiB WebAssembly stack. Stack use depends on the build.

With `std`, use [direct construction in a box](gzip-and-zlib.md#encode-in-one-call) to keep the workspace off the stack.
The lockfile selects rscrypto 0.15.0. The `gzip` feature uses CRC-32 and `zlib` uses Adler-32.
With `std`, rscrypto selects the kernel for the CPU at run time. Without `std`, it uses only the target features of the build.

## Zstandard Archive Decoder

The `zstd` leaf uses rscrypto's `xxh64` leaf for its checksum. It works with or without `std`. [Archive guide](zstd.md)
The decoder is portable Rust with assembly kernels for its sequence loop and its four-stream Huffman loops.
The kernels run on AArch64 and on x86-64 CPUs with BMI2. Without `std`, an x86-64 build uses them only when it enables BMI2.

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | At `8f2aa0c`, M1 Pro passed all 19 Zstd tests with and without `std`. They cover both dictionary formats, one-byte buffers, and work limits for raw blocks and checksums. |
| macOS x86-64 under Rosetta | At `8f2aa0c`, all 19 Zstd tests passed with and without `ROSETTA_ADVERTISE_AVX=1`. These runs check correctness only. |
| Linux x86-64 | At `8f2aa0c`, Xeon 6975P-C passed all 19 tests on the BMI2 kernels and, without `std`, on the portable code. Two fuzz targets compared 5,951,567 frames and 82,695 generated bodies with libzstd 1.6.0. |
| Linux AArch64 | At `8f2aa0c`, Graviton4 passed all 19 tests with and without `std`. The same fuzz targets checked 7,150,034 frames and 212,826 generated bodies. |

On Linux, both builds met the 5% limit against the fastest Rust rival in all 1,856 cells.
On macOS 15.8.3, both virtual Apple M1 runners passed the 19 tests and met the same limit in all 928 cells.
The archive decoder used no heap after setup in all 22,272 measured rscodec rows. The crate has no Zstandard encoder. [Zstandard release comparison](../../benches/README.md#zstandard-release-comparison-at-8f2aa0c)

The [stages of a frame](zstd.md#decode-one-frame-on-several-threads) decode one frame on the threads of the caller. They use the two halves of the same sequence kernels.
At `5ed06d7`, M1 Pro passed the 29 Zstd tests. They compare the stages with one call on reference frames, damaged frames, sequence headers, work limits, small workspaces, dictionaries, and a job of another frame.
They also compare the stages with a checksum on a second thread. The same tests passed under Rosetta with and without `ROSETTA_ADVERTISE_AVX=1`, and on Xeon 6975P-C and Graviton4 under Linux.
For 614 s on each host, the `zstd_decode` fuzz target compared the stages, with and without a `Check`, with one call, a session, and libzstd. No input failed. [Fuzz runs](../../fuzz/README.md#zstandard)
At `f877418`, both hosts decoded each frame of the [thread comparison](../../benches/README.md#zstandard-frames-on-several-threads-at-f877418) to its input, on 2 and 4 threads.
None of its 672 cases was more than 5% behind zefiro. The largest gap was 4.45%: 1 MiB `reymont` at level 9 on 2 threads, shipped on Graviton4.

## Brotli Decoder

The `brotli` feature works with or without `std`.
The decoder uses portable Rust. On x86-64, a build with `std` selects the BMI2 command loop when the CPU supports it.
Without `std`, the build target selects that loop. [Decoder guide](brotli.md)

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | M1 Pro passed all 19 Brotli tests with and without `std`, including the work limit on a stored stream and `window_bytes` at window bits 10 to 24. |
| macOS x86-64 under Rosetta | At `999711f`, all 135 decodes of the 45 Google vectors matched the expected bytes. Progress matched `d035b60` across 163,695 calls. |
| Linux x86-64 | Xeon 6975P-C matched 37,914 fragmented calls on 45 Google vectors and 6,570 stored-stream boundary checks. On 2026-12-15, all 18 Brotli tests passed with and without `std`. |
| Linux AArch64 | On 2026-12-15, Graviton4 passed all 18 Brotli tests with and without `std`. |
| Windows x64 | Xeon passed the 14 Brotli tests at `92f4224` and decoded the rotating benchmark streams in one call and in sessions. |

On 2026-12-15, the decoder won 2,316 of 2,320 rotating cases, including all 1,160 sessions.
All 2,320 rotating cases and 1,180 repeated inputs met the 5% limit. [Full comparison and raw measurements](../../benches/README.md#brotli-decoder-with-inlined-table-writes)

## Brotli Encoder

The encoder uses portable Rust. On x86-64 and AArch64, it prefetches the table rows of its next match search. [Encoder guide](brotli.md#encode-a-stream)

| Target | Encoder evidence |
| --- | --- |
| macOS AArch64 | At `1333c86`, M1 Pro passed the encoder tests with and without `std`, and two sessions past 4 GiB. |
| WebAssembly | In [CI at `716e524`](https://github.com/loadingalias/rscodec/actions/runs/48845354492), Wasmtime passed the 16 encoder tests on `wasm32-wasip1` with SIMD128 enabled and disabled. |
| Linux x86-64 | At `1333c86`, Xeon 6975P-C gave each stream of the release comparison its planned size, in the shipped and native builds. In CI at `716e524`, the 17 encoder tests passed with and without `std`. |
| Linux AArch64 | At `1333c86`, Graviton4 gave each stream of the release comparison its planned size, in the shipped and native builds. At `1ce9557`, it passed the 17 encoder tests with and without `std`. |

At `1333c86`, the shipped and native builds won 1,382 of 1,392 cases. No gap exceeded 5%. [Encoder comparison](../../benches/README.md#brotli-encoder-release-comparison-at-1333c86)

## XZ Decoder

The `xz` feature decodes with or without `std`. Its CRC-32, CRC-64/XZ, and SHA-256 checks use rscrypto. [XZ guide](xz.md)
On little-endian AArch64 and on x86-64, an assembly loop decodes the LZMA symbols. The x86-64 loop uses only instructions of the x86-64 baseline.
The portable Rust loop decodes on the other targets, and decodes the last symbols of each LZMA2 chunk. Both loops give the same output, error, and error offset.
A unit test gives 16,000 generated decoder states to each assembly loop and to the portable loop. It compares the result, the window, the probabilities, and the saved state.

| Target | Decoder evidence |
| --- | --- |
| macOS AArch64 | At `7c70c7c`, M1 Pro passed the 14 XZ tests and the comparison with the portable loop, and replayed the 11 seeds of `xz_decode`. At `96a5749`, it passed the test suites with and without `std`. |
| macOS x86-64 under Rosetta | At `7c70c7c`, the x86-64 loop passed the 14 XZ tests and the comparison with the portable loop, with and without `ROSETTA_ADVERTISE_AVX=1`. At `6fb4328`, it replayed the 11 seeds. |
| Linux x86-64 | At `7c70c7c`, Xeon 6975P-C passed the 14 XZ tests and the comparison with the portable loop, and replayed the 11 seeds. At `96a5749`, it passed the tests with and without `std`, and a fuzz run of 600 s compared one call with a session of 1-byte outputs on 2,353,497 inputs. |
| Linux AArch64 | At `7c70c7c`, Graviton4 passed the 14 XZ tests and the comparison with the portable loop, and replayed the 11 seeds. At `96a5749`, it passed the tests with and without `std`, and a fuzz run of 600 s compared one call with a session of 1-byte outputs on 2,488,397 inputs. |
| WebAssembly | At `96a5749`, Wasmtime passed the 14 XZ tests on 32-bit WebAssembly, with the portable loop. |

Both ways of each fuzz run use the assembly loop, so those runs do not compare it with the portable loop. The unit test does. The fuzz runs precede the assembly loops of `6fb4328`.
The 11 seeds are the files of `tests/data/xz`.

At `7c70c7c`, the comparison with lzma-turbo timed 936 cases on Xeon 6975P-C and Graviton4, in the shipped and native builds, at one stack position. rscodec won 930 and lost 6, all on Xeon. No rscodec row allocated memory after setup.
At eight positions, each of those 6 cases ties or wins: 64 KiB `reymont` and `webster`. No XZ decode case loses. [Comparison and raw measurements](../../benches/README.md#xz-decoder-comparison-at-7c70c7c)

## XML Reader and Writer

The `xml` feature reads and writes one document. The reader selects one kernel for each document: AVX-512 BW, AVX2, Neon, SIMD128, or the portable reference.
The AVX-512 kernel also needs VBMI2, which marks the CPUs that keep their clock with AVX-512. Without `std`, an x86-64 build uses only the kernels of its target features.
Each kernel gives the tokens, the errors, and the offsets of the portable reference.
The writer scans its text in blocks of 16 bytes with the vector unit of the build: SSE2 on x86-64, Neon, or SIMD128. Other targets use scalar code. [Guide](xml.md)
The reader converts UTF-16 and the 24 single-byte encodings to UTF-8 with portable code, and then reads the UTF-8 text with the same kernel.
On 2026-12-20, the M1 Pro passed the 25 XML tests with and without `std`, among them 71,578 encoded documents from the W3C suite and each byte of each single-byte table.
Wasmtime passed the 20 XML tests that read no file, among them the refusals of each encoding. [Guide](xml.md#read-other-encodings)
The reader resolves namespaces with portable code, and each kernel ends a name at its colon. Namespaces are on `main` and are not in a release yet.
On 2026-12-20, the M1 Pro passed the 1,965 tests of the W3C suite that apply, with the 48 namespace tests. Under Rosetta 2, the 25 XML tests passed with the portable kernel and with AVX2. [Guide](xml.md#resolve-namespaces)

At `d1c6558`, rscodec took 0.14 to 0.86 times the time of the fastest rival in each of the 33 cells of the comparison, at one stack position.
No cell was within 1% of its rival, so no cell needed the step at eight stack positions.
The cells ran on Xeon and Graviton4, in the shipped and native builds: 18 token visits, 6 typed reads, and 9 writes. [Comparison](../../benches/README.md#xml-writer-scans-of-c406)
On 2026-12-20, after the encodings of C701, the same 33 cells gave 0.14 to 0.87 on both hosts and builds. [Comparison](../../benches/README.md#xml-cells-after-the-encodings-of-c701)
On 2026-12-20, with namespaces (C702), the 41 cells gave 0.14 to 0.84 on both hosts and builds: 32 earlier cells, 6 namespace visits, and 3 namespace typed reads.
Xeon 6975P-C and Graviton4 passed the 25 XML tests first, with the AVX-512 and the Neon kernel. Silesia `weblog` left the cells: its prefix `CLF` has no declaration. [Comparison](../../benches/README.md#xml-namespaces-of-c702)

| Target | Run evidence |
| --- | --- |
| Linux x86-64 | On 2026-12-18, Xeon 6975P-C passed the 19 XML tests with `std`. Three of them compare the AVX-512 and AVX2 kernels with the portable kernel, and two check the SSE2 scans of the writer. At `d1c6558`, a fuzz run of 600 s with AddressSanitizer ran 39,232,178 inputs on the AVX-512 kernel with no failure. [Fuzz run](../../fuzz/README.md#xml-reader) |
| Linux AArch64 | On 2026-12-18, Graviton4 passed the 19 XML tests with `std`. Three of them compare the Neon kernel with the portable kernel, and two check the Neon scans of the writer. |
| macOS AArch64 | On 2026-12-18, M1 Pro passed the 19 XML tests with and without `std`, with Neon. They include the 1,926 tests of the W3C suite that apply to the reader, and the rewrite of its 555 accepted documents. Before the kernels, each of the 3,078 suite documents ran through the `xml_read` fuzz target with no failure. |
| macOS x86-64 | On 2026-12-18, the M1 Pro passed the 19 XML tests under Rosetta 2, which has SSE2 and no AVX2. So the reader used the portable kernel, and the writer used its SSE2 scans. |
| WebAssembly | On 2026-12-18, Wasmtime passed 16 XML tests with SIMD128 enabled and disabled. With SIMD128, two of them compare the SIMD128 kernel with the portable kernel, and two check the SIMD128 scans of the writer. The three tests of the W3C suite read files, so they do not run there. |
