# Test Data

The reader tests use unmodified JSONTestSuite and Kuhn UTF-8 fixtures. Their sources and licenses appear below.

`fuzz/` holds minimized inputs. JSONTestSuite-derived inputs retain its MIT license.
`fuzz-seeds/` holds two 4,096-byte number arrays, one valid and one malformed. [Replay the seeds](../../fuzz/README.md#build-and-replay)

Git does not hold the largest inputs. Fetch them before testing:

```sh
tests/data/fetch.sh
```

The script checks each file against its checksum list. It fetches nothing when the files are correct.

| Files in `fetched/` | Content | Source and license |
| --- | --- | --- |
| `numbers/`, 14 files, 275 MB | 5,299,993 decimal inputs with their f16, f32, and f64 bits | <https://github.com/nigeltao/parse-number-fxx-test-data> at `55d79b184b7d8fac2e143e89dc19b766ec4e54b8` (2022-04-13), Apache-2.0 |
| `brotli/`, 67 files, 3.4 MB | Each of the 45 streams `X.compressed` and `X.compressed.NN` decodes to the file `X`. | `tests/testdata/` of <https://github.com/google/brotli> at `db24a98aed38a16de78cc05ca15cdd8dc2a0d92d` (v1.2.1, 2026-10-21), MIT. `bb.binast` and `random_chunks` have no stream, so the list leaves them out. |
| `bzip2-tests/`, 45 files, 1.1 MB | Streams of several bzip2 writers. Each file named `*.bad` refuses. | <https://gitlab.com/bzip2/bzip2-testfiles> at `35405e1f88802c5c0169c8a61a2ca2881897eecc`. Each directory names its license, for example GPL-3.0 for `lbzip2/`. The list leaves out `zip64support.tar.bz2`, because of its long output. |
| `xz-utils/`, 80 files, 61 KB | Each file named `good-*` decodes. Each other one refuses. Its `README` gives the cause. | `tests/files/` of <https://github.com/tukaani-project/xz> at `4ff438ec456af147cd881dc2e168c7d555ef5b51` (v5.8.5), 0BSD. The list leaves out the `.lz` files. |
| `xmlconf/`, from an archive of 641,522 bytes | The catalogs and documents of the W3C XML Conformance Test Suite | <https://www.w3.org/XML/Test/>, release 2013-09-23. Each part keeps the notice of its contributor, for example Sun Microsystems and OASIS. |
| `unicode/`, 24 files, 280 KB | The character of each byte of each single-byte encoding | `ISO8859/` and `VENDORS/MICSFT/WINDOWS/` of <https://www.unicode.org/Public/MAPPINGS/>, retrieved on 2026-12-20, under the [terms of use](http://www.unicode.org/terms_of_use.html) that each file cites |

The script also fetches the [JSON and Protocol Buffers benchmark data](../../benches/data/README.md#fetched-files).

| Directory | Upstream | Version | License |
| --- | --- | --- | --- |
| `JSONTestSuite/` | `test_parsing/` and `LICENSE` of <https://github.com/nst/JSONTestSuite> | commit `1ef36fa01286573e846ac449e8683f8833c5b26a` (2024-11-22) | MIT, in `JSONTestSuite/LICENSE` |
| `kuhn/` | `UTF-8-test.txt` of Markus Kuhn, <https://www.cl.cam.ac.uk/~mgk25/ucs/examples/UTF-8-test.txt> | the file of 2015-08-28, retrieved on 2026-11-19 | CC BY 4.0, in `kuhn/LICENSE` (<https://creativecommons.org/licenses/by/4.0/legalcode.txt>) |

The SHA-256 of each download, on 2026-11-19:

| Download | SHA-256 |
| --- | --- |
| `https://codeload.github.com/nst/JSONTestSuite/tar.gz/1ef36fa01286573e846ac449e8683f8833c5b26a` | `32ab2fb37cc26679dbd9164dbb7053bcef10134643d53cb0cef45de7680dcdcc` |
| `UTF-8-test.txt` | `b51cfe9a8d2689c90b10a13a3624092d546e0837c6ff835b6e5d713c5749c8c6` |
| `legalcode.txt` (`kuhn/LICENSE`) | `9ba9550ad48438d0836ddab3da480b3b69ffa0aac7b7878b5a0039e7ab429411` |

Kuhn's file has no version control, so its date and its SHA-256 identify it.

## XZ Fixtures

XZ Utils 5.8.5 encoded the fixtures in `xz/` with a 4 KiB LZMA2 dictionary, unless the table names another source. The test constructs the original bytes. [XZ tests](../xz.rs)

| Fixture | XZ Utils options or source |
| --- | --- |
| `crc32.xz` | `-T2 --block-size=4KiB --check=crc32`. Each of four blocks declares both sizes. |
| `crc64.xz`, `sha256.xz`, `none.xz` | `-T1` with the check named by the file. All three contain the same 15,523 bytes. |
| `stored.xz` | `-T1 --check=crc32` on the bytes 0 through 72. |
| `empty.xz` | `--check=crc64` on zero input bytes. The stream has no blocks. |
| `filters.xz` | `-T1 --check=none` on the 5,120 bytes of `code` in the test. Each block of 512 bytes has its own `--filters`: `x86`, `powerpc`, `ia64`, `arm`, `armthumb`, `sparc`, `arm64`, `riscv`, `delta=dist=1 delta=dist=2 delta=dist=3`, and `delta=dist=4 delta=dist=6 delta=dist=8`. |
| `filters-start.xz` | The same with `start=4294967040` in each branch filter. The last two chains are `delta=dist=256 x86=start=4294967040` and `riscv=start=4294967040 ia64=start=4294967040 x86`. |
| `resets.xz` | Subrosa's `chunks.xz` uses independent XZ Utils 5.8.4 chunks and an 8 MiB dictionary. It exercises every LZMA2 reset mode. |
| `literal-contexts.xz` | liblzma 5.8.5 encoded one CRC-32 block at preset 6 and a 4 KiB dictionary. A sync flush after 256 `A` bytes changed `lc` from 3 to 4. The second chunk repeats the bytes 0, 17, …, 255 sixteen times. |
| `mixed-4k.xz`, `mixed-256k.xz` | lzma-turbo 0.12.2 encoded the 167,539 bytes of `mixed` in the test at preset 6, with `lc=1`, `lp=3`, `pb=1`, CRC-64/XZ, and a dictionary of 4 KiB or 256 KiB. Only the WebAssembly test reads them, because it has no encoder. |

For `resets.xz`, `xz -dc` produced 112,882 bytes. Their SHA-256 is `2a2f127d646be806b7c2e73c8f8e50be31246fe8b9a54342bd79ab48a977fc02`.

## Protocol Buffers Fixtures

`protobuf/fixtures.proto` has one field for each request and response that a client of the Remote Execution API, ByteStream, and the gRPC interoperability cases exchanges.
`fixtures.txtpb` sets each field of these messages. `protoc` 37.0 wrote the other two files from it:

```sh
protoc -I <protos> -I tests/data/protobuf --deterministic_output --encode=rscodec.Fixtures fixtures.proto \
  < tests/data/protobuf/fixtures.txtpb > tests/data/protobuf/fixtures.binpb
protoc -I <protos> -I tests/data/protobuf --descriptor_set_out=tests/data/protobuf/fixtures.desc fixtures.proto \
  build/bazel/remote/execution/v2/remote_execution.proto build/bazel/semver/semver.proto \
  google/bytestream/bytestream.proto google/rpc/status.proto src/proto/grpc/testing/messages.proto \
  google/protobuf/{any,duration,timestamp,wrappers}.proto
```

`<protos>` holds the `.proto` files of these repositories, all Apache-2.0. Git holds none of them:

| Repository | Commit |
| --- | --- |
| <https://github.com/bazelbuild/remote-apis> | `034bc9824afeab094f450f8696e9fb133881f918` |
| <https://github.com/googleapis/googleapis> | `172e6463a2dfae51c381cbeff940454b04f62bff` |
| <https://github.com/grpc/grpc> | `90197fab37330fb3d67e16abccb52d69b801cc63` |

The values in [the tests](../protobuf.rs) come from `conformance/binary_json_conformance_suite.cc` of <https://github.com/protocolbuffers/protobuf> at `ea5de4fb8e11b872a1e35099a3fbf970af40149b` (v37.0), BSD-3-Clause.

## Zstandard Reference Frames

The Zstandard 1.6.0 reference encoder wrote the fixtures in `zstd/`. The expected inputs come from `records` in `tests/zstd.rs`.
Level 7 produced `records.zst`. Level 9 produced the three dictionary frames. The frame `trained-no-id.zst` used `--no-dictID`.
The trainer used 128 sets of records, a 1,024-byte dictionary, and ID 42073. Set `i` starts at record `23 * i` and contains `12 + i % 5` records.
The raw dictionary holds twelve records starting at record 90.
For `window.zst`, the reference encoder used level 7, a 1 KiB window, and a checksum.
It flushed after successive pieces of 327, 613, 881, and 67 bytes. The last piece ended the frame. All 39 blocks decode to 18,335 bytes.
