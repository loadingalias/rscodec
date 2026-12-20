# Test Data

The reader tests use unmodified JSONTestSuite and Kuhn UTF-8 fixtures. Their sources and licenses appear below.

`fuzz/` holds minimized inputs. JSONTestSuite-derived inputs retain its MIT license.
`fuzz-seeds/` holds two 4,096-byte number arrays, one valid and one malformed. [Replay the seeds](../../fuzz/README.md#build-and-replay)

Fetch the 14 number fixtures (275 MB) before testing. The 5,299,993 records give expected f16, f32, and f64 bits for decimal input.

```sh
cd tests/data
mkdir -p fetched/numbers
for name in exhaustive-float16 freetype-2-7 google-double-conversion google-wuffs ibm-fpgen \
  lemire-fast-double-parser lemire-fast-float more-test-cases remyoudompheng-fptest-0 \
  remyoudompheng-fptest-1 remyoudompheng-fptest-2 remyoudompheng-fptest-3 tencent-rapidjson \
  ulfjack-ryu; do
  curl -fsSL --compressed -o "fetched/numbers/$name.txt" \
    "https://raw.githubusercontent.com/nigeltao/parse-number-fxx-test-data/55d79b184b7d8fac2e143e89dc19b766ec4e54b8/data/$name.txt"
done
sha256sum -c numbers.sha256    # On macOS: shasum -a 256 -c numbers.sha256
```

Numeric fixtures come from <https://github.com/nigeltao/parse-number-fxx-test-data> at commit
`55d79b184b7d8fac2e143e89dc19b766ec4e54b8` (2022-04-13), under Apache-2.0.

Fetch the Brotli test vectors (3.4 MB) before testing. Each of the 45 streams `X.compressed` and `X.compressed.NN`
decodes to the file `X`. The checksum list names each of the 67 files.

```sh
cd tests/data
mkdir -p fetched/brotli
base=https://raw.githubusercontent.com/google/brotli/db24a98aed38a16de78cc05ca15cdd8dc2a0d92d/tests/testdata
for name in $(sed 's|.*fetched/brotli/||' brotli.sha256); do
  curl -fsSL -o "fetched/brotli/$name" "$base/$name"
done
sha256sum -c brotli.sha256    # On macOS: shasum -a 256 -c brotli.sha256
```

Fetch the W3C XML Conformance Test Suite (641,522 bytes) before testing. The XML tests read its catalogs and documents.

```sh
cd tests/data
mkdir -p fetched
curl -fsSL -o fetched/xmlts20130923.tar.gz https://www.w3.org/XML/Test/xmlts20130923.tar.gz
sha256sum -c xmlconf.sha256    # On macOS: shasum -a 256 -c xmlconf.sha256
tar -xzf fetched/xmlts20130923.tar.gz -C fetched
```

The suite comes from <https://www.w3.org/XML/Test/>, release 2013-09-23. Each part keeps the notice of its contributor,
for example Sun Microsystems and OASIS. The fixture stays outside Git.

Fetch the 24 unicode.org mapping files (280 KB) before testing. The XML tests read the character of each byte of each
single-byte encoding from them.

```sh
cd tests/data
mkdir -p fetched/unicode
for name in $(sed 's|.*fetched/unicode/||' unicode.sha256); do
  case $name in 8859-*) dir=ISO8859 ;; *) dir=VENDORS/MICSFT/WINDOWS ;; esac
  curl -fsSL -o "fetched/unicode/$name" "https://www.unicode.org/Public/MAPPINGS/$dir/$name"
done
sha256sum -c unicode.sha256    # On macOS: shasum -a 256 -c unicode.sha256
```

The files come from `ISO8859/` and `VENDORS/MICSFT/WINDOWS/` of <https://www.unicode.org/Public/MAPPINGS/>, retrieved on
2026-12-20, under the terms of use that each file cites (<http://www.unicode.org/terms_of_use.html>). They stay outside Git.

The Brotli test vectors come from `tests/testdata/` of <https://github.com/google/brotli> at commit
`db24a98aed38a16de78cc05ca15cdd8dc2a0d92d` (v1.2.1, 2026-10-21), under MIT. The list leaves out `bb.binast` and
`random_chunks`, which have no stream.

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
| `filters.xz` | The stored input with `--x86` before `--lzma2=dict=4KiB`. |
| `resets.xz` | Subrosa's `chunks.xz` uses independent XZ Utils 5.8.4 chunks and an 8 MiB dictionary. It exercises every LZMA2 reset mode. |
| `literal-contexts.xz` | liblzma 5.8.5 encoded one CRC-32 block at preset 6 and a 4 KiB dictionary. A sync flush after 256 `A` bytes changed `lc` from 3 to 4. The second chunk repeats the bytes 0, 17, …, 255 sixteen times. |
| `mixed-4k.xz`, `mixed-256k.xz` | lzma-turbo 0.12.2 encoded the 167,539 bytes of `mixed` in the test at preset 6, with `lc=1`, `lp=3`, `pb=1`, CRC-64/XZ, and a dictionary of 4 KiB or 256 KiB. Only the WebAssembly test reads them, because it has no encoder. |

For `resets.xz`, `xz -dc` produced 112,882 bytes. Their SHA-256 is `2a2f127d646be806b7c2e73c8f8e50be31246fe8b9a54342bd79ab48a977fc02`.

## Zstandard Reference Frames

The Zstandard 1.6.0 reference encoder wrote the fixtures in `zstd/`. The expected inputs come from `records` in `tests/zstd.rs`.
Level 7 produced `records.zst`. Level 9 produced the three dictionary frames. The frame `trained-no-id.zst` used `--no-dictID`.
The trainer used 128 sets of records, a 1,024-byte dictionary, and ID 42073. Set `i` starts at record `23 * i` and contains `12 + i % 5` records.
The raw dictionary holds twelve records starting at record 90.
For `window.zst`, the reference encoder used level 7, a 1 KiB window, and a checksum.
It flushed after successive pieces of 327, 613, 881, and 67 bytes. The last piece ended the frame. All 39 blocks decode to 18,335 bytes.
