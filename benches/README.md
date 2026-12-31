# Benchmarks

These benchmarks time each rscodec operation against its fastest rivals. The results come from Linux, on an Intel Xeon 6975P-C and an AWS Graviton4.

## Results

A cell is one operation on one input, in one build on one host. The gap compares the time of rscodec with the fastest rival of that cell.
A negative gap means that rscodec took less time. No codec call allocates memory.
Only the Zstandard encoder has cells more than 5% behind, 36 of 12,460. The [losses](#losses) give their inputs.

| Operation and scores | Source | Won / tied / lost | Median gap | Largest gap |
| --- | --- | ---: | ---: | --- |
| [base64](results/base64-hex-e03f296.csv) | `e03f296` | 89 / 2 / 5 | −68% | +2.08%: encode 64 KiB, shipped Xeon |
| [hex](results/base64-hex-e03f296.csv), with [shipped Xeon decode](results/hex-decode-927d7db.csv) | `e03f296`, `927d7db` | 85 / 8 / 3 | −42% | +4.68%: encode 256 B, native Graviton4 |
| [`f64` print and read](results/f64-34ec4e1.csv) | `34ec4e1` | 14 / 2 / 0 | −20% | +2.97%: print random values, shipped Xeon |
| [JSON read](results/json-48d75bd.csv) | `48d75bd` | 70 / 4 / 2 | −24% | +3.80%: visit `b1-sparse-index`, native Xeon |
| [JSON write](results/json-write-43633ff.csv) | `43633ff` | 36 / 3 / 1 | −37% | +2.79%: `canada`, native Graviton4 |
| [JSON string escapes](results/json-write-43633ff.csv) | `43633ff` | 78 / 2 / 0 | −60% | +0.01%: `canada` in one string, native Xeon |
| [DEFLATE, gzip, and zlib decode](results/deflate-decode-621b206.csv) ([near cells](results/deflate-decode-621b206-near.csv)) | `621b206` | 4,122 / 4 / 50 | −9% | +3.92%: 512 B `x-ray`, level 9, native Xeon |
| [DEFLATE, gzip, and zlib encode](results/deflate-encode-19fa367.csv) ([near cells](results/deflate-encode-19fa367-near.csv)) | `19fa367` | 4,093 / 9 / 74 | −19% | +3.92%: 4 KiB `mr`, level 9, shipped Graviton4 |
| [Brotli decode](results/brotli-decode-7b4f47b.csv) | `7b4f47b` | 2,316 / 2 / 2 | −20% | +2.42%: 1 MiB `nci`, quality 11, shipped Xeon |
| [Brotli decode of one repeated stream](results/brotli-decode-7b4f47b.csv) | `7b4f47b` | 1,136 / 21 / 23 | −19% | +4.11%: 512 B `dickens`, quality 0, shipped Xeon |
| [Brotli encode](results/brotli-encode-1333c86.csv) | `1333c86` | 1,382 / 6 / 4 | −90% | +2.64%: 1 MiB `xml`, quality 5, native Xeon |
| [XZ and `.lzma` decode](results/xz-decode-9f28bbd.csv) | `9f28bbd` | 1,128 / 0 / 0 | −10% | −0.71%: 1 MiB `x-ray` as `.lzma`, shipped Xeon |
| [XZ decode with a filter](results/xz-filters-dfe04c4.csv) | `dfe04c4` | 576 / 0 / 0 | −5% | −1.02%: 64 KiB `ooffice` with the SPARC filter, shipped Xeon |
| [bzip2 decode](results/bzip2-decode-c09517a.csv) | `c09517a` | 464 / 0 / 0 | −44% | −0.42%: 1 MiB `webster` in pieces, native Xeon |
| [bzip2 decode of one repeated stream](results/bzip2-decode-c09517a.csv) | `c09517a` | 472 / 0 / 0 | −42% | −1.16%: 1 MiB `citm_catalog` in pieces, native Xeon |
| [bzip2 decode of whole files](results/bzip2-files-c09517a.csv) | `c09517a` | 26 / 0 / 0 | −27% | −8.32%: `dickens`, Xeon |
| [Zstandard decode](results/zstd-decode-8f2aa0c-linux.csv) | `8f2aa0c` | 1,785 / 63 / 8 | −7% | +4.01%: 64 KiB `citm_catalog`, level 1, shipped Graviton4 |
| [Zstandard decode on macOS](results/zstd-decode-8f2aa0c-macos.csv) | `8f2aa0c` | 154 / 774 / 0 | −9% | +4.97%: 512 B `dickens`, level 1, native build |
| [Zstandard decode on 2 and 4 threads](results/zstd-threads-f877418.csv) | `f877418` | 659 / 4 / 9 | −18% | +4.45%: 1 MiB `reymont`, level 9, 2 threads, shipped Graviton4 |
| [Zstandard encode](results/zstd-encode-17b167a.csv) | `17b167a` | 7,104 / 61 / 63 | −40% | +16.20%: 256 KiB `citm_catalog`, level −10, shipped Xeon |
| [Zstandard encode in pieces](results/zstd-encode-17b167a.csv) | `17b167a` | 3,811 / 32 / 25 | −34% | +12.27%: 64 KiB `citm_catalog`, level −10, shipped Xeon |
| [Zstandard encode with a dictionary](results/zstd-encode-17b167a.csv) | `17b167a` | 684 / 0 / 0 | −51% | −5.25%: 64 KiB `samba`, raw dictionary, level −5, shipped Graviton4 |
| [Zstandard encode with `long_distance`](results/zstd-encode-17b167a.csv) | `17b167a` | 150 / 1 / 1 | −46% | +1.60%: `mozilla`, level 1, shipped Graviton4 |
| [Zstandard encode on 2 and 4 threads](results/zstd-encode-17b167a.csv) | `17b167a` | 432 / 0 / 0 | −60% | −11.42%: 16 MiB `samba`, level −5, 2 threads, shipped Graviton4 |
| [Zstandard dictionary training](results/zstd-encode-17b167a.csv) | `17b167a` | 96 / 0 / 0 | −83% | −9.43%: 4 KiB from 1,000 records of `webster`, shipped Xeon |
| [XML read](results/xml-read-77b0f55.csv) | `77b0f55` | 144 / 0 / 0 | −30% | −4.23%: typed page of 100 S3 objects, native Graviton4 |
| [XML read in pieces](results/xml-read-77b0f55.csv) | `77b0f55` | 84 / 0 / 0 | −37% | −15.07%: page of one Azure blob, shipped Xeon |
| [XML write](results/xml-write-77b0f55.csv) | `77b0f55` | 60 / 0 / 0 | −41% | −12.33%: WebDAV listing of 1,000 files, shipped Graviton4 |
| [XML write in pieces](results/xml-write-77b0f55.csv) | `77b0f55` | 12 / 0 / 0 | −77% | −48.08%: S3 request that deletes 1,000 objects, native Graviton4 |
| [Protocol Buffers read](results/protobuf-c927357.csv) | `c927357` | 68 / 0 / 0 | −39% | −4.33%: `analytics-event`, shipped Xeon |
| [Protocol Buffers write](results/protobuf-c927357.csv) | `c927357` | 59 / 5 / 4 | −34% | +4.04%: `media-frame`, shipped Xeon |

The source is the rscodec commit that ran. macOS ran on virtual Apple M1 runners, where the times of rscodec and its rivals overlapped in most cells.
Commit `030407b` holds the [raw medians and heap counts](https://github.com/loadingalias/rscodec/tree/030407b/benches/results) and the [earlier comparisons and experiments](https://github.com/loadingalias/rscodec/blob/030407b/benches/README.md).

## Losses

| Operation | Cells that rscodec lost | Gap | Rival |
| --- | --- | --- | --- |
| base64 encode | 64 KiB standard text on Xeon | +1.5% to +2.1% | base64-turbo |
| base64 decode | URL text on Graviton4: 32 B, and 4 KiB in the native build | +0.6% to +1.2% | base64-simd, encodify |
| hex encode | 16 B on shipped Xeon. 256 B and 4 KiB on native Graviton4 | +0.2% to +4.7% | const-hex, faster-hex |
| JSON token visit | `b1-sparse-index` on native Xeon, `b2-rustc-diagnostics` on native Graviton4 | +2.4% to +3.8% | sonic-rs |
| JSON write | `canada` on native Graviton4 | +2.8% | flexon |
| DEFLATE decode | On Xeon: `mozilla` at level 1, and 512 B of `x-ray` and `sao` | +1.1% to +3.9% | sirocco |
| DEFLATE decode | `citm_catalog`: 64 KiB on native Xeon, 512 B on Graviton4 | +0.5% to +2.6% | libdeflate |
| DEFLATE encode | At level 9: `mr`, `osdb`, `webster`, `nci`, and `dickens`. At level 6: 4 KiB `dickens` on Xeon | +0.7% to +3.9% | sirocco |
| DEFLATE encode | 64 KiB `ooffice` at level 9 on shipped Xeon | +1.1% to +1.2% | zenflate |
| Brotli decode | 1 MiB `nci` at quality 11 on Xeon | +0.9% to +2.4% | mbrotli |
| Brotli encode | 1 MiB `xml` at qualities 4 and 5 on Xeon, in one call | +2.3% to +2.6% | mbrotli |
| Zstandard decode | On Graviton4: 64 KiB `citm_catalog`, and `canada` at 512 B and 4 KiB | +0.4% to +4.0% | zefiro |
| Zstandard decode | 4 KiB `nci` at level 3 on native Xeon | +0.6% | structured-zstd |
| Zstandard decode, 2 threads | On shipped Graviton4: 1 MiB `reymont` and `webster` at level 9, 8 MiB `nci` at level 1 | +1.8% to +4.5% | zefiro |
| Zstandard encode, levels −10 to 3 | 54 of 3,548 cells, 42 of them on Xeon. 28 are more than 5% behind: `citm_catalog` at level −10, and chunks of `canada`, `sao`, `ooffice`, and `mr` | +1.0% to +16.2% | zstd-native, libzstd |
| Zstandard encode, levels 8 to 12 | 256 KiB `osdb` on shipped Xeon | +0.7% to +1.5% | zstd-native |
| Zstandard encode, levels 13 and 16 | 256 KiB `mr` on Xeon | +5.2% to +8.5% | mzstd |
| Zstandard encode in pieces | At negative levels: 4 KiB `canada`, and 64 KiB `reymont`, `xml`, `nci`, and `citm_catalog`. Only `citm_catalog` at level −10 is more than 5% behind | +0.8% to +12.3% | zstd-native, libzstd |
| Zstandard encode with `long_distance` | `mozilla` at level 1 on shipped Graviton4 | +1.6% | libzstd |
| Protocol Buffers write | `media-frame` on native Xeon | +3.8% | buffa |

The table leaves out the repeated Brotli streams, and the cells at most 1% behind that ran at one stack address. The score files name each one.

## Rules

- The shipped build uses the default target features. The native build adds `-C target-cpu=native`.
- Eight processes run in turn on one CPU, with address randomization off. Each one times the rows at another stack address, 512 bytes from the last.
- The gap compares the means of the eight medians. rscodec wins a cell when each of its medians is below each median of every rival.
  It loses the cell when each of its medians is above each median of one rival. Each other cell is a tie.
- DEFLATE, XZ, bzip2, Protocol Buffers, Zstandard encoder, and threaded Zstandard cells run at one address first. Only a near cell, more than 1% behind, runs at eight. Each `.lzma` cell ran at eight.
  The XML cells ran at one address. Their rows at the other addresses compare rscodec only with its earlier commit.
  An XML or Protocol Buffers cell at one address is a win only with separate confidence intervals.
- A bzip2 cell of a whole file compares the user cycles for each output byte on one CPU, in the shipped build. The least of three runs counts.
  ibzip2 2.1.0, built for the CPU, lbzip2 2.5, and 7-Zip 26.00 run as programs. Each rival but mibz2 and ibzip2 takes more than three times the time of rscodec, and ran one time.
- Compression inputs are the chunks of 512 B, 4 KiB, 64 KiB, and 1 MiB of the Silesia files and of three JSON files.
  A row takes the chunks of one file in turn, because a repeated chunk trains the branch predictor.
- An encoder cell compares time at equal size. Its rival is the fastest pure-Rust configuration, at any level, that writes no more bytes.
  If each rival writes more, the one with the fewest bytes competes.
- The rivals of the Zstandard encoder are libzstd 1.6.0, zstd-native 0.2.2, and mzstd 0.2.18, at levels −10 to 19, and to 22 after a dictionary. In 1,248 more cells, no level that ran writes as few bytes. They have no score.
  mzstd does not compete with `long_distance` at levels 1 and 2, because its frames are wrong there. In one call, chunks of 16 KiB and 256 KiB ran too. Inputs above 1 MiB ran only with `long_distance` and on threads.
  The codecs take turns in one process, and a cell compares the least time of each. On Xeon, it compares the core cycles, except for cells of threads.
- The Zstandard decode rows do not have zstd-native and mzstd. One run of 12 cells at level 3 has both: rscodec takes 2% to 4% less time in the mean, and 1 MiB `dickens` on Xeon is the worst, 4.0% behind zstd-native.
- Each row checks its output before the timer starts. An independent decoder reads the output of each compression encoder.

## Run a Benchmark

Fetch the [inputs](data/README.md) first. Check the rows of a bench without timing:

```sh
cargo test --locked --bench xml
```

Time rows with a Criterion filter:

```sh
cargo bench --locked --bench base_n -- 'base64-decode/.*/url-32$'
cargo bench --locked --bench json -- 'json-typed/.*/a2-jose-header$'
cargo bench --locked --bench deflate -- 'deflate-decode-rotation/.*/dickens-65536-6$'
cargo bench --locked --bench brotli -- 'brotli-decode-rotation/.*/dickens-65536-q5-w22$'
cargo bench --locked --bench xz -- 'xz-decode-rotation/.*/dickens-65536-6$'
cargo bench --locked --bench bzip2 -- 'bzip2-decode-rotation/.*/dickens-65536-9$'
cargo bench --locked --bench xml -- 'xml-read/.*/s3-1000$'
cargo bench --locked --bench protobuf -- 'protobuf-read/.*/find-missing-100$'
```

`base_n` needs a CPU that [`with_dit`](../docs/content/base64-and-hex.md) supports. `deflate` runs on Linux and macOS.

To profile one codec, use `--once`. It builds the streams of one file, runs the codec for a number of rounds, and prints the elapsed time.

```sh
cargo bench --locked --bench deflate -- --once decode rscodec 6 benches/data/fetched/silesia/mr 1048576 400
cargo bench --locked --bench brotli -- --once encode rscodec 4 benches/data/fetched/silesia/ooffice 4096 rotation --vs burli 5
cargo bench --locked --bench xz -- --once rscodec dickens 65536 4
cargo bench --locked --bench bzip2 -- --once rscodec dickens 65536 4
```

A wrong argument prints the choices. The Brotli encoder runs one round, and each `--vs` adds a configuration.

### Compare Zstandard

The `zstd` bench writes the scores itself, as CSV. An argument selects the inputs with that text in their `<group>/<input>`. Without one, each input runs.

```sh
cargo bench --locked --bench zstd -- frame/dickens-65536 decode/dickens-65536
```

The bench uses each CPU that it gets, so give it cores without other work with `taskset`.
On x86-64 Linux, it counts cycles. Allow that first with `sudo sysctl kernel.perf_event_paranoid=2`.

### Compare DEFLATE, XZ, or Bzip2

`qualify.py` runs the comparison in batches on a Linux host with at least four CPUs.

```sh
python3 -I benches/qualify.py deflate plan --positions 1
python3 -I benches/qualify.py deflate check decode-01
python3 -I benches/qualify.py deflate measure decode-01 --positions 1 --build native
python3 -I benches/qualify.py deflate score rows.csv > scores.csv
python3 -I benches/qualify.py deflate measure decode --near scores.csv --build native
```

1. `plan` lists the batches with their estimated time.
2. `check` runs each row of a batch one time, without timing. It also runs on macOS.
3. `measure` times a batch and writes `rows.csv` to `benchmark_results/`. It stops at 870 s, and refuses a change to a tracked file.
4. `score` gives the result and the gap of each cell.
5. `measure` with `--near` times the cells more than 1% behind at eight stack addresses.

## Groups

| Bench | Groups | Timed work | Rivals |
| --- | --- | --- | --- |
| `base_n` | `base64-*`, `hex-*` | One input of 16 B to 64 KiB. A `-secret` row runs in a DIT scope. | base64, base64-ng, base64-simd, base64-turbo, base64ct, data-encoding, encodify, simdutf, base16ct, const-hex, faster-hex |
| `json` | `json-read` | The documents of one class. rscodec visits the tokens and decodes each string and number. The rivals build trees. | serde_json, sonic-rs, simd-json, flexon, jiter |
| `json` | `json-typed`, `json-strict`, `json-write` | Read into one application type, check for repeated keys, or write compact JSON. | The same. jiter has only strict rows here. |
| `json` | `json-escape` | The strings of the documents of one class, or each document as one string. Only rscodec writes no quotes. | serde_json, sonic-rs, simd-json, flexon |
| `json` | `f64-print`, `f64-read` | One set of values. | ryu, zmij, `core` |
| `deflate` | `deflate-*`, `gzip-*`, `zlib-*` | Streams of zlib-rs at levels 1, 6, and 9. Encodes at the same levels. | sirocco, zlib-rs, zenflate, miniz_oxide, zune-inflate, and libdeflate for decode |
| `brotli` | `brotli-*` | Streams of mbrotli at qualities 0, 2, 5, 8, and 11. Encodes at qualities 4, 5, and 6. | mbrotli, burli |
| `xz` | `xz-decode*` | Streams of lzma-turbo at preset 6. Also `ooffice` with each branch filter, `x-ray` with delta, and three files as `.lzma`. | lzma-turbo, lzma-rust2 |
| `xz` | `xz-encode-rotation` | Encodes at presets 0 to 6. Row 16 is the extreme form of preset 6. | liblzma, lzma-turbo, lzma-rust2 |
| `bzip2` | `bzip2-decode*` | Streams of bzip2 1.0.8 at level 9. | mibz2, libbz2-rs-sys, bzip2 1.0.8 |
| `zstd` | `decode*` | Frames of libzstd at levels 1, 3, 9, and 19, with a checksum. On 2 and 4 threads, frames of 1 MiB and 8 MiB. | zefiro, structured-zstd, rust-zstd, zstd-native, mzstd. Only zefiro has threads. |
| `zstd` | `frame`, `session` | Encodes the first MiB of a file at levels −10 to 19, in chunks of 512 B to 1 MiB. | libzstd, zstd-native, mzstd |
| `zstd` | `raw`, `trained` | The same for messages of 256 B to 64 KiB, with a raw or a trained dictionary of 110 KiB. | The same |
| `zstd` | `training` | Dictionaries of 4 KiB to 110 KiB from 100 to 100,000 samples. | libzstd |
| `zstd` | `long` | Two versions of 10 MiB in one frame, with long-distance matching at levels 1 to 19. | The same as `frame` |
| `zstd` | `threads2`, `threads4` | One frame of 1 MiB to 16 MiB at levels −10 to 12. | The same as `frame` |
| `xml` | `xml-read`, `xml-typed`, `xml-session` | S3 and Azure list pages, and the documents of Silesia `xml`: each token, a typed page, or pieces of 4 KiB. | quick-xml, roxmltree, aws-smithy-xml |
| `xml` | `xml-ns-read`, `xml-ns-typed` | S3 pages and Atom feeds, with each name as a namespace URI and a local part. | quick-xml, roxmltree |
| `xml` | `xml-write` | S3 and Azure request bodies, Atom feeds, and WebDAV listings. Only rscodec checks names and namespaces. | quick-xml, aws-smithy-xml |
| `xml` | `xml-write-session` | The largest request bodies through a buffer of 4 KiB, with one call for each child of the root element. | quick-xml |
| `protobuf` | `protobuf-read`, `protobuf-write` | Messages of the Remote Execution API, and the data sets of buffa: each value into or from the fastest type of the codec. | buffa, prost, femtopb |
| `protobuf` | `protobuf-session` | The `data` of a `ReadResponse` of 2 MiB in pieces of 16 KiB. | None reads a field in parts. |

In the compression groups, `-rotation` takes the chunks of one file in turn, and `session` moves 4 KiB in each call.
The `zstd` groups always rotate, but `decode-repeated` repeats one frame. Google Brotli and liblzma in the decode groups are reference rows from C libraries.
