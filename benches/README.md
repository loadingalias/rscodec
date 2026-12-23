# Run the Benchmarks

For Brotli encoder development, run one operation on one file range from the repository root.

```sh
cargo bench --locked --bench brotli -- --once encode rscodec 4 benches/data/fetched/canada.json 4096
```

The command accepts an optional byte offset after the length. The largest chunk is 1 MiB.
Use `encode` for one call or `session` for 4 KiB buffers. Select `rscodec`, `mbrotli`, `burli`, or `google` and a supported quality.

Use `rotation` after the chunk length to measure one complete corpus case.

```sh
cargo bench --locked --bench brotli -- --once session rscodec 5 benches/data/fetched/silesia/mozilla 65536 rotation
```

The rotation uses the corpus chunk count for the selected file and length. The encoder processes each chunk once with window 22.
One timer covers the selected range or rotation. Google decodes each output after the timer stops.
The command prints elapsed nanoseconds, total input and output bytes, and the number of chunks.

Repeat `--vs` to measure several configurations at the same stack position in the same process.
List a rival once when it qualifies against several rscodec qualities.
Each encoder gets one pass over the same chunks. The command touches the output pages before each timer starts.
It also encodes the last chunk once before the timer, so that each encoder starts with its tables, as a retained encoder does. [Retained encoders](#retained-encoders-in-the-single-run-driver)

```sh
cargo bench --locked --bench brotli -- --once encode rscodec 4 benches/data/fetched/silesia/ooffice 4096 rotation --vs rscodec 5 --vs burli 5
```

For XZ decoder development, decode the rotation of one corpus file at one chunk length a number of times.
Select `rscodec`, `session` for 4 KiB pieces, `turbo` for lzma-turbo, or `rust2` for lzma-rust2.
The command checks one rotation against its chunks, then prints the elapsed nanoseconds of the rounds.

```sh
cargo bench --locked --bench xz -- --once rscodec dickens 65536 4
```

For DEFLATE decoder development, decode one raw rotation for a number of rounds with one decoder.

```sh
cargo bench --locked --bench deflate -- --once decode rscodec 6 benches/data/fetched/silesia/mr 1048576 400
```

zlib-rs writes the stream of each chunk at the given level, as for the rotation rows. Each stream must decode to its chunk before the timer starts.
Use `decode` for one call or `session` for 4 KiB pieces. Select `rscodec`, `sirocco`, `zenflate`, or `libdeflate`. libdeflate has no session.
The command prints the elapsed nanoseconds of all rounds. Counters of 0 rounds give the cost of the setup and the check.

For statistical qualification, select the operation, library, and input with a Criterion filter.

```sh
cargo bench --locked --bench base_n -- 'base64-decode/.*/url-32$'
cargo bench --locked --bench json -- 'json-typed/.*/a2-jose-header$'
cargo bench --locked --bench deflate -- 'deflate-decode/.*/dickens-65536-6$'
cargo bench --locked --bench brotli -- 'brotli-decode-rotation/.*/dickens-65536-q5-w22$'
cargo bench --locked --bench xz -- 'xz-decode-rotation/.*/dickens-65536-6$'
cargo bench --locked --bench zstd -- 'zstd-decode/.*/dickens-65536-l3$'
cargo bench --locked --bench zstd -- 'zstd-decode-threads/.*/dickens-8388608-l3$'
cargo bench --locked --bench xml -- 'xml-read/.*/s3-1000$'
```

For the DEFLATE and XZ release comparisons, a driver measures one batch of inputs. Its first argument selects the benchmark.
It stops the benchmark processes of a batch at 870 s.

```sh
python3 -I benches/qualify.py deflate plan
python3 -I benches/qualify.py deflate check decode-01
python3 -I benches/qualify.py xz measure decode-01 --build native
```

`plan` lists each batch with its estimated time and its inputs. A `decode` or `encode` batch has the rotation rows of its inputs. A `repeat` batch has the repeated decode rows.
The plan fills each batch to an estimate of at most 780 s. The estimates come from one loaded M1 Pro, and four batches on the hosts took 93% to 95% of them.
`--positions 1` plans and measures one stack position: 2 decode batches and 3 encode batches hold each DEFLATE input. One batch of each operation holds each XZ input.
`measure <operation> --near <scores file>` measures only the cells of that operation whose gap in the scores file is over 1%. `--over` sets another limit.
In 3,136 saved comparisons, the gap at one position was at most 2.93 points below the gap at eight positions. So one position screens each cell, and eight positions decide each cell over 1%.
A DEFLATE batch holds the one-call and session rows of raw DEFLATE, gzip, and zlib. An XZ batch holds the one-call and session rows of rscodec and the rows of lzma-turbo.
The benchmark builds the streams of the inputs of the batch only.
`check` builds the benchmark and runs each row of one batch one time, without timing. It runs on Linux and macOS.
`measure` needs a Linux host with at least four CPUs and no change to a tracked file. `--build` selects the `shipped` build, which is the default, or the `native` build.
It runs the batch on CPU 3 with address randomization off, at eight stack positions 512 bytes apart. Each row has 10 samples, 40 ms of warm-up, and 150 ms of measurement.
The driver derives the expected rows from the inputs of the batch, and the rows of an encode batch also from the `size` lines of the benchmark.
It refuses a missing row, an unexpected row, a wrong stack position, and heap use by rscodec.
An encode batch scans the levels of each rival one time. Each later position reads the totals of that scan, and each timed row encodes its chunks again and compares the total.
`measure` writes `rows.csv`, `host.txt`, and the output of each position to `benchmark_results/<bench>-<machine>-<build>-<batch>-<positions>/`. It writes the file `complete` only after the last position.
`score` with a rows file prints the rank, the fastest rival, and the gap of each rscodec row of each cell, with the rule of the gate. It reproduces the 176 scores of the [comparison at `a0461e1`](#deflate-direct-reads-at-a0461e1).

For Zstd decoder development, time one decoder on one rotation. Select `rscodec`, `session`, `zefiro`, `structured`, `rust-zstd`, or `libzstd`, then the file, cut, level, and rounds.

```sh
cargo bench --locked --bench zstd -- --once rscodec dickens 65536 3 20
```

Base64 and hex benchmarks require a host that can run `with_dit`. Fetch the three large corpora before running the JSON benchmarks. [Benchmark inputs and checksums](data/README.md)

| Group | One timed operation |
| --- | --- |
| `base64-encode`, `base64-decode`, `hex-encode`, `hex-decode` | Encode or decode one input. Sizes count decoded bytes. Base64 uses unpadded URL text through 4,096 bytes and padded standard text at 65,536 bytes. |
| `json-read` | Read all documents in one input class. rscodec visits tokens, decodes strings, and converts numbers. Tree-based readers construct their trees. |
| `json-typed` | Decode the fields of each document into the same application type. |
| `json-strict` | Check decoded key uniqueness in a flat object of integers. |
| `json-write` | Write each prepared document as compact JSON. |
| `f64-print`, `f64-read` | Print or parse one set of float values. |
| `deflate-encode`, `zlib-encode`, `gzip-encode` | Encode one input in one call at level 1, 6, or 9. Each row prints its stream size. |
| `deflate-decode`, `zlib-decode`, `gzip-decode` | Decode, in one call, the stream that zlib-rs writes at that level. |
| `*-session-decode`, `*-session-encode` | Take the input in 4 KiB pieces, and write each call into a 4 KiB window. |
| `xz-decode`, `xz-decode-rotation` | Decode the stream that lzma-turbo writes at preset 6, in one call and in 4 KiB pieces (`rscodec-session`). The readers of the rivals decode the whole stream. |
| `*-decode-rotation`, `*-session-decode-rotation` | Decode consecutive chunks of one file in turn, up to 1 MiB of input and at least two chunks. These rows set the decode gate. |
| `*-encode-rotation`, `*-session-encode-rotation` | Encode the same chunks in turn, in each format that rscodec writes. These rows set the encode gate. |
| `brotli-decode`, `brotli-decode-rotation`, `brotli-session-decode-rotation` | Decode the stream that `mbrotli` writes at quality 0, 2, 5, 8, or 11 and window 22 or 24. `mbrotli` states that it writes the bytes of Google's encoder. |
| `brotli-encode-rotation`, `brotli-session-encode-rotation` | Encode the chunks in turn at quality 4, 5, or 6 and window 22. Each row prints the sum of its stream sizes. |
| `xml-read` | Read one document. rscodec and quick-xml give each token and decode each text and attribute value. roxmltree builds its tree. |
| `xml-session` | Read one document in pieces of 4 KiB, with the same work for each token. |
| `xml-typed` | Read the fields of each object of one S3 or Azure list page into the same page type. |
| `xml-write` | Write one document from its events. |
| `xml-write-session` | Write one document from its events in pieces of at most 4 KiB. rscodec writes each child of the root in one call. quick-xml writes through a `BufWriter`. |

Base64 and hex rows share 64-byte-aligned buffers. Base64 and hex output must match the reference bytes.
Brotli timings align compressed inputs, output buffers, and the rscodec history and prefix table buffers to 64 bytes.
Each rotating input chunk starts on the same boundary. Both codec benchmarks borrow their plain inputs from one aligned copy of each corpus file.
`rscodec-secret` measures calls within one DIT scope. `rscodec-secret-cold` opens a scope per call.
JSON rows check values against serde_json. The strict rows check the expected result for each generated object.
The harness records allocations and peak heap growth outside the timed loop.
The DEFLATE rows need the [Silesia corpus](data/README.md#silesia-corpus) and run only on Linux and macOS. Before timing, each decoder decodes the stream of each encoder.
libdeflate decodes the output of each encode row. It is a rival of the decode rows and a reference row of the encode gate.
The rival of an encode gate cell is the fastest pure-Rust configuration, at any level, whose stream total is no larger than that of rscodec.
If no configuration is that small, the rival is the configuration with the smallest total. rscodec wins the cell when its time is shorter.
A level number names a different algorithm in each library. For example, zlib-rs level 1 writes only fixed codes. So the gate compares times at one output size.
Before a gate cell registers its rows, it encodes its chunks with each rival at each level, from the lowest level up. The bench prints each total as a `size` line.
For each rscodec level, the bench times the lowest level of each rival whose total is no larger. Each rival documents a higher level as slower.
A rival with no such level is timed at its smallest total. The scan of a rival stops when it has a level for each rscodec level.
The scales are sirocco and zlib-rs 0 to 9, miniz_oxide 0 to 10, and libdeflate 0 to 12.
zenflate has two scales: the levels of libdeflate, whose bytes it writes, and `zenflate-effort` 0 to 30. Efforts above 30 run its Zopfli parser.
A gate session cell compares sessions only. libdeflate has no session. zenflate's incremental encoder takes the whole input so far in one buffer on each call.
A sirocco encoder session copies each piece into one 256 KiB buffer, the size that sirocco specifies for its fastest compression.
The rscodec and sirocco decoders use the caller's output as history for raw DEFLATE, zlib, and gzip.
Their sessions accept 4 KiB of input per piece and return up to 4 KiB of output per call. Both reuse a 256 KiB history buffer.
The Brotli benchmark uses the same command on Linux, Windows, and macOS. Fetch the JSON and Silesia corpora first. [Inputs](data/README.md)
The Brotli rows compare `mbrotli` and `burli`, with Google's C library through `brotlic` as a reference row. [Rivals](../docs/competitors/brotli.md)
Before timing, each Brotli decoder decodes the stream of each encoder at each quality of a cell and each window. Google's decoder decodes the output of each encode row.
A row named `-cold` sets up a new context in each call. Google's one-call API always does, and each Google or `burli` session starts a new state.
`burli` encodes qualities 0 to 5 only. Its encoder session writes to an `io::Write`, so it fills no caller buffer.
The heap columns count only the Rust allocator. Google's C code allocates with `malloc`, so its rows report no heap use.
The C305 screen ran the shipped build at one stack position on Xeon and Graviton4, pinned to one core, with 10 samples of 0.2 s per row. [Brotli screen](results/c305-brotli-screen.csv)
Its `low_ns` and `high_ns` bound Criterion's confidence interval of one run. Its `stream_bytes` is the sum of the stream sizes of an encode row.
A repeated input lets the branch predictor learn it. On a Xeon, zenflate decoded a repeated 64 KiB stream 29% faster than 64 distinct ones. So the decode and encode gates use the rotation rows, and the repeated rows stay for comparison.

The C306 development runs compared eight window-22 inputs in one call and in sessions on Linux Xeon, Linux Graviton4, and Windows Xeon.
Each run used one pinned core and one stack position. Each row used 20 samples, 0.1 s of warm-up, and 0.4 s of measurement.
The `before` rows use `e056aa0`. The `rscodec` rows use `71b5f0b`, `08d4ec8`, and `62575cc` in rounds 1, 2, and 3. [Timings and heap use](results/c306-brotli-focused.csv)

Round 2 includes three controls. `round1` repeats `71b5f0b`. `eager` uses the same source with an unconditional distance refill.
`setup` adds the shared literal root and skips the rewind when the bit buffer holds less than one byte.
Graviton4 also counted instructions, cycles, branches, and branch misses for three inputs at `62575cc`. The counts cover decoding after setup. [Hardware counters](results/c306-brotli-counters.csv)

The match-copy comparison used five rotating inputs at window 22. Each process used one of eight stack positions, 512 bytes apart.
All decoders ran on one pinned core with 64-byte-aligned caller buffers. Each row requested 20 samples, 0.1 s of warm-up, and 0.35 s of measurement.
Each decoder checked every chunk against the corpus. The order of the decoders reversed at alternate positions. [Timings and heap use](results/c306-brotli-match-copy.csv)

The baseline is `62575cc`. The `copy` rows use `dd380aa`. The `copy-frozen` rows use the same decoder built with an explicit `rustc` output path.
The `linear` rows select a command loop at the public entry point. The loop uses the output position to bound history in `decode_at`.
The `linear-copy` rows combine these changes. Ratios compare the means of the eight medians. Overlapping ranges of medians tie.

For one-call `citm_catalog` at 64 KiB and quality 5, the new decoder took 4.31% longer than `mbrotli` on Linux Xeon.
The gap was 2.59% on Graviton4 and 5.15% on Windows Xeon. Sessions on this input beat both rivals on all three hosts.
Across the five inputs and both operations, 13 of 30 cells averaged more than 5% above their fastest rival.

At 64 KiB and quality 5, each Linux host sampled one-call decoding of the same 16 `citm_catalog` chunks.
The profile groups count samples at matched source lines. Samples in libc have their own column. [Profiles](results/c306-brotli-profile.csv) · [Counters](results/c306-brotli-counters.csv)
A separate build counted matches and copied bytes without timing them. The `slack16` column records whether 16 bytes followed the match in the buffer. [Match counts](results/c306-brotli-match-counts.csv)

The bit-reader comparison used the same five inputs and both competitors. The baseline is `dd380aa`.
The four-position screen isolates framing, prefix setup, and distance table selection. The eight-position comparison adds the progress return change in `890462b`.
The suffix `-frozen` marks a control built with an explicit `rustc` output path. The other decoder rows used Cargo.
The three hosts recorded 17 wins, one tie, and 12 losses. Seven mean times exceeded the fastest rival by more than 5%.
All 240 selected decoder rows used zero heap. [Timings and heap use](results/c306-brotli-stages.csv)

On 1 MiB `reymont` at quality 2, all 246,178 hot-loop distance lookups used one table.
Resolving it once per block helped the decoder beat both rivals on all three hosts.
On Graviton4, 696 of 3,890 baseline samples fell in distance lookups, 144 in literal lookups, and 31 in command lookups.
Each 512 B `dickens` chunk at quality 5 still built 12 KiB of root tables. [Operation counts](results/c306-brotli-stage-counts.csv) · [Linux profiles and counters](results/c306-brotli-stage-profile.csv)

The next comparison isolated table widths, block switches, distance contexts, and commands with no extra length bits on ten inputs.
In `e451762`, a meta-block with one block type per category and one tree per map uses a command loop without block-switch checks.
Short meta-blocks can use 8-bit literal and distance roots with a 10-bit command root. Each table still charges its actual size before construction.
A further control wrote dictionary words directly into output. It increased mean time for 1 MiB `dickens` at quality 11 on both Linux hosts.

The eight-position comparison of nine inputs recorded 35 wins, eight ties, and 11 losses across 54 cells. Eleven mean times exceeded the 5% limit.
For 64 KiB `citm_catalog` at quality 5, one-call decoding beat both rivals on the two Linux hosts.
All 432 selected decoder rows recorded zero allocations. [Timings and heap use](results/c306-brotli-layout.csv) · [Linux profiles and counters](results/c306-brotli-layout-counters.csv)

At `8d8572d`, each distance prefix entry holds the extra bit count and either a distance base or an RFC symbol.
This removed a dependent load and the decoder's separate 4,160-byte table. Recent distances and distances with large bases still use their full RFC values.
The eight-position comparison covered ten inputs in one call and in sessions. The control used `e451762`. [Timings and heap use](results/c306-brotli-distance.csv)

| Host | Wins | Ties | Losses | More than 5% slower |
| --- | ---: | ---: | ---: | ---: |
| Linux Graviton4 | 19 | 0 | 1 | 0 |
| Linux Xeon | 11 | 1 | 8 | 2 |
| Windows Xeon | 13 | 0 | 7 | 2 |
| macOS M1 Pro | 17 | 3 | 0 | 0 |

All 640 selected measurements recorded zero heap allocations. macOS used the pinned Rust compiler, cached rival libraries, and the operating system's CPU scheduler.

The wider screen covered 290 inputs per host at window 22. Each cell used one fixed stack position and compared the same rotating chunks across all three decoders.
The 280 additional inputs used ten samples, 0.03 s of warm-up, and 0.12 s of measurement per row.
The other ten inputs reused position zero from the eight-position comparison. A win in this screen requires nonoverlapping confidence intervals against both rivals.
Ratios compare the mean times. The Linux baseline covered the same workloads with different sampling durations. [Earlier screen](results/c306-brotli-gate.csv) · [Current screen](results/c306-brotli-coverage.csv)

At one position, the two Linux hosts went from 333 to 827 wins out of 1,160. Cases over 5% slower fell from 572 to 114.
Windows recorded 319 wins, 69 ties, and 192 losses in 580 cells. The M1 Pro recorded 503 wins, 42 ties, and 35 losses.

For 512 B `citm_catalog` at quality 2, 6,595 of 9,796 Xeon cycle samples fell in prefix table construction.
Of these, 2,634 fell in bit reversal. `burli` spent 740 of 10,399 samples in bit reversal.
On stored 512 B `sao`, rscodec used 539 instructions and 119 cycles per call. `burli` used 582 instructions and 104 cycles.
Branch misses were below 0.002 per call for both. The samples at the return from `decode_at` do not identify the instruction that stalled. [Xeon profiles and counters](results/c306-brotli-coverage-profile.csv)

For 4 KiB `sao` at quality 2, literals produced 91.6% of the output. The 8-bit root needed a second lookup for 25.9% of the literals.
For `x-ray`, the corresponding shares were 99.3% and 31.9%.
On the M1 Pro, 4,108 of 4,987 samples on `sao` fell in the command loop with the 256-entry literal root.
The three starts of the second lookup received 2,663 samples. The fastest rival used a 1,024-entry literal root. [Output and table counts](results/c306-brotli-coverage-counts.csv) · [M1 Pro profiles](results/c306-brotli-literal-profile.csv)

## Brotli Prefix Tables

At `92f4224`, the decoder selects the root width from the output length and the number of extra table entries.
The earlier decision counted each four-byte entry as four writes. The work limit still charges all four bytes before the decoder writes the entry.
On x86, the table builder reverses only the bytes that hold the code. A second-level table reverses only the bits after the root.

For one-call 4 KiB `sao` at quality 2, the previous decoder took 50.2% longer than the fastest rival on Linux Xeon in the same run.
The selected decoder took 5.8% less time. It also took 9.4% less on Graviton4, 6.3% less on Windows Xeon, and 7.4% less on M1 Pro.
All eight medians beat both rivals on every host. Keeping every literal root wide increased setup cost on short inputs. [Width controls and eight-position timings](results/c306-brotli-prefix-roots.csv)

The one-position screen covers all 290 inputs in both operations on Linux and Windows. The M1 Pro screen covers all 75 inputs at 4 KiB.
The eight-position comparison covers ten selected inputs per remote host and six on M1 Pro. Each input ran in one call and in a session.
At one position, the decoder's time interval must fall below both rivals' intervals to win. At eight positions, every decoder median must beat every rival median.
The last column in each group counts mean times more than 5% above the fastest rival. [All one-position comparisons](results/c306-brotli-prefix-coverage.csv)

| Host | One position, wins / ties / losses | Over 5% | Eight positions, wins / ties / losses | Over 5% |
| --- | ---: | ---: | ---: | ---: |
| Linux Xeon | 413 / 50 / 117 | 59 | 14 / 0 / 6 | 3 |
| Linux Graviton4 | 482 / 51 / 47 | 14 | 17 / 0 / 3 | 2 |
| Windows Xeon | 371 / 70 / 139 | 70 | 15 / 1 / 4 | 3 |
| macOS M1 Pro | 148 / 1 / 1 | 0 | 9 / 3 / 0 | 0 |

The Linux one-position win count rose from 333 to 895 out of 1,160. The count over 5% fell from 572 to 73.
On the M1 Pro, the 4 KiB win count rose from 123 to 148 out of 150. Every selected measurement recorded zero heap allocations.
The 512 B inputs account for 31 of the 59 cases over 5% on Linux Xeon and 28 of 70 on Windows Xeon.

On 1 MiB `mozilla` at quality 8, the Xeon decoder retired 18.51 million instructions per call. `mbrotli` retired 13.84 million.
Literal decoding received 5,580 of 9,221 cycle samples. Only 48 of 1,543,050 literal bytes needed a second lookup. [Operation counts](results/c306-brotli-coverage-counts.csv)

On 4 KiB `citm_catalog` at quality 0, table construction received 3,129 of 9,238 samples. Its hottest instructions filled repeated entries at a stride.
Stored 512 B `sao` used 124 cycles per call against 106 for `burli`. The copy of the returned progress on the stack received 3,253 of 9,192 samples.
The cause of the extra cycles on this input remains open. [Xeon counters and sampled instructions](results/c306-brotli-residual-profile.csv)

## Fixed-Width Brotli Literals

On 1 MiB `mozilla` at quality 8, two tables encoded 96.5% of the literals with eight bits per symbol.
When every context in a block uses this code, the decoder can reverse the bits of each byte directly.
The `fixed8` decoder reads up to seven such literals per refill. The baseline uses decoder `92f4224`.

One Linux Xeon 6975P-C core timed both decoders and both rivals in the same process.
Each of eight processes used one fixed stack position, 512 bytes apart. The decoder order reversed at alternate positions.
Compressed inputs and caller output buffers used 64-byte alignment. Sessions used 4 KiB input and output pieces.
Each row took 16 samples with 60 ms of warm-up and 220 ms of measurement.

The table gives the percentage change in elapsed time from the mean of each decoder's eight medians.
Negative values mean a shorter decode time. [All timings and heap measurements](results/c306-brotli-fixed-literals.csv)

| Input at window 22 | One call vs. baseline | Session vs. baseline | Fastest rival | One call vs. rival | Session vs. rival |
| --- | ---: | ---: | --- | ---: | ---: |
| 1 MiB `mozilla`, quality 5 | −71.1% | −68.1% | `mbrotli` | −66.8% | −64.2% |
| 1 MiB `mozilla`, quality 8 | −71.2% | −68.1% | `mbrotli` | −67.0% | −64.2% |
| 1 MiB `mozilla`, quality 11 | +3.9% | +3.7% | `mbrotli` | +2.2% | +3.1% |
| 4 KiB `sao`, quality 2 | +0.2% | +0.2% | `burli` | −6.1% | −9.1% |

The fixed-width decoder won six of eight cells. The baseline won four.
Quality 11 used mixed literal tables. Both operations changed from wins to losses on that input.
Every cell stayed within 5% of its fastest rival or beat it. All 64 fixed-width decoder measurements recorded zero heap allocations after setup.

## Mixed Brotli Literal Tables

On two 1 MiB `mozilla` chunks at quality 11, the new decoder read 1,394,799 of 1,516,664 literals directly.
It reverses the bits of three prospective bytes and checks their three RFC contexts before it consumes any bits.
If any context uses a variable-length code, the decoder reads all three through the usual tables.

One Xeon 6975P-C core compared three decoder builds with `mbrotli` and `burli`.
`baseline` is `c6c6acf`. `mixed` adds the context check. The selected build, `quarters`, also fills four quarters of a prefix table together.
All five ran in one process at each of eight stack positions, 512 bytes apart. Their order reversed at alternate positions.
Buffers used 64-byte alignment. Sessions used 4 KiB input and output pieces. Each row took 16 samples after 60 ms of warm-up, with 220 ms of measurement.

The table compares the selected build with the baseline and the fastest rival for each operation.
Percentages compare the means of eight medians. A negative value means less elapsed time. [All 640 timings and heap measurements](results/c306-brotli-mixed-tables.csv)

| Input at window 22 | One call vs. baseline | Session vs. baseline | One call vs. fastest rival | Session vs. fastest rival |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB `mozilla`, quality 5 | −3.3% | −3.1% | −68.0% | −65.4% |
| 1 MiB `mozilla`, quality 8 | −3.0% | −3.1% | −67.9% | −65.4% |
| 1 MiB `mozilla`, quality 11 | −62.7% | −59.6% | −61.8% | −58.4% |
| 1 MiB `dickens`, quality 11 | +3.6% | +3.8% | +6.4% | +4.9% |
| 4 KiB `sao`, quality 2 | +2.4% | +2.4% | −5.2% | −7.5% |
| 4 KiB `citm_catalog`, quality 0 | −10.0% | −9.3% | +5.5% | +1.3% |
| 512 B `citm_catalog`, quality 0 | −8.2% | −7.8% | +7.3% | +3.8% |
| 512 B `sao`, quality 0 | +0.1% | −0.1% | +6.7% | −45.9% |

The selected build won nine of 16 cells, up from seven. Four losses exceeded 5%, down from five.
Filling the table quarters cut `citm_catalog` time at all eight positions for both sizes and both operations.
The `dickens` control used no fixed-width literal tables, and its one-call loss crossed 5%.
The stored `sao` control built no tables. Its one-call time varied from 25.3 to 30.7 ns across the three builds.
The cause of that variation remains open. All 128 selected measurements recorded zero heap allocations after setup.

On 512 B `citm_catalog`, an eight-bit command root would add a second lookup to 2,521 of 52,823 commands and save 1,531,904 table entries.
On 4 KiB `sao` at quality 2, it would add a second lookup to 15,344 of 16,590 commands.
These counts come from decoding each stream to its original bytes. [Command widths and table sizes](results/c306-brotli-command-widths.csv)

## Brotli Command Table Width

For a single command code, the decoder estimates how often a wider root saves a second lookup.
It counts two wide-root slots for each nine-bit code and one for each ten-bit code.
It weights that share by the meta-block output size and compares it with the cost of 768 more root entries.

On Linux Xeon, the previous build was `c6c6acf` and the baseline was `771deab`.
The two builds, the new decoder, `mbrotli`, and `burli` ran in the same process at each of eight stack positions.
The run used the mixed-table comparison's buffer alignment, decoder order, and sample settings. Each decoder had line tables for instruction sampling.
A win requires all eight medians to beat every rival median. Overlapping ranges tie. The 5% check compares the means of the eight medians.

| Xeon results for 12 inputs and two operations | Wins | Ties | Losses | Over 5% slower |
| --- | ---: | ---: | ---: | ---: |
| Previous | 9 | 2 | 13 | 9 |
| Baseline | 11 | 2 | 11 | 7 |
| New command width | 12 | 3 | 9 | 3 |

| One call, window 22 | Fastest rival | Baseline vs. rival | New width vs. rival |
| --- | --- | ---: | ---: |
| 512 B `citm_catalog`, quality 0 | `burli` | +7.35% | +2.94% |
| 4 KiB `citm_catalog`, quality 0 | `mbrotli` | +5.40% | +3.28% |
| 512 B `dickens`, quality 5 | `burli` | +5.28% | +4.73% |
| 512 B `dickens`, quality 8 | `burli` | +5.37% | +4.75% |
| 512 B `mozilla`, quality 0 | `burli` | +9.35% | +5.69% |
| 64 KiB `dickens`, quality 11 | `mbrotli` | +5.89% | +6.16% |
| 1 MiB `dickens`, quality 11 | `mbrotli` | +6.73% | +5.89% |

The 4 KiB `citm_catalog` session changed from a loss to a win. The 512 B session changed from a loss to a tie.
All six 1 MiB `mozilla` cells still won. Qualities 5 and 8 took 1.1% to 1.3% longer than the baseline.
All 192 new-decoder measurements recorded zero heap allocations after setup. [All 960 timing and heap rows](results/c306-brotli-command-root-timings.csv)

At quality 0, all 2,048 of the 512 B `sao` streams used stored blocks. On `mozilla`, 1,249 were stored and 799 used prefix tables.
On `citm_catalog`, all 2,048 used prefix tables. The narrower command roots saved 1,531,904 entries. [Counts by input](results/c306-brotli-command-root-counts.csv)

On 512 B `citm_catalog`, prefix setup received 6,359 of 9,534 new-decoder cycle samples. Cycles per decode fell from 9,492 to 9,093.
On 1 MiB `dickens`, the new decoder used 7.92 million cycles and 24.45 million instructions. `mbrotli` used 7.46 million cycles and 18.91 million instructions.
In both builds, the most sampled address was the store of a 16-byte history copy. Samples there do not isolate the cause of the gap.
Across two chunks, 181,350 disjoint matches were 16 bytes or shorter. [Hardware counters and sampled instructions](results/c306-brotli-command-root-profile.csv) · [History copies by length](results/c306-brotli-short-copy-counts.csv)

## Brotli Command Lengths

Each command prefix entry carries the RFC symbol, its prefix length, the copy length base, and the number of extra copy bits.
For insert lengths zero through five, the decoder can read the command and its copy bits together.
On two 1 MiB `dickens` chunks at quality 11, this applied to 201,644 of 203,846 fast commands. Only three of these needed more buffered bits. [Counts by input](results/c306-brotli-command-leaf-counts.csv)

The Linux Xeon run measured 20 inputs in one call and in sessions. It used the eight stack positions, sample settings, and ranking rules of the command-width comparison.
The baseline was `19c8ef8`. The prototype added a separate table. The selected decoder, `compact`, keeps the prefix payload in the existing 704-entry command table.

| Xeon results | Wins | Ties | Losses | Over 5% slower |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 18 | 2 | 20 | 15 |
| Prototype | 21 | 3 | 16 | 10 |
| Selected decoder | 23 | 3 | 14 | 10 |

| Input at window 22 | Baseline one call vs. rival | Selected one call vs. rival | Baseline session vs. rival | Selected session vs. rival |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB `dickens`, quality 11 | +7.29% | −2.20% | +5.50% | −2.61% |
| 64 KiB `dickens`, quality 11 | +5.68% | −0.23% (tie) | +3.07% | −2.68% |
| 64 KiB `webster`, quality 11 | +5.49% | +0.62% | +2.72% | −1.86% |
| 64 KiB `mr`, quality 11 | +12.42% | +10.85% | +11.12% | +9.61% |
| 512 B `dickens`, quality 5 | +4.89% | +6.05% | −7.35% | −6.30% |
| 512 B `citm_catalog`, quality 5 | +12.20% | +12.27% | −6.58% | −6.71% |

The other means over 5% were both 64 KiB `citm_catalog` operations at quality 11 and four one-call decodes.
These four were 1 MiB `mr` at quality 11, 512 B `dickens` at quality 8, and 512 B `mozilla` and `sao` at quality 0.
Stored `sao` had overlapping timing ranges. All 320 selected decoder rows used zero heap after setup. [All 1,600 timing and heap rows](results/c306-brotli-command-leaf-timings.csv)

On 1 MiB `dickens`, cycles per decode fell from 7.95 million to 7.31 million. `mbrotli` used 7.48 million.
The selected decoder retired 24.57 million instructions, against 24.45 million for the baseline. Branches fell from 4.13 million to 4.03 million.
On stored 512 B `sao`, both rscodec builds retired 548 instructions per decode. They used about 115 cycles. `burli` used 107. [Counters and sampled instructions](results/c306-brotli-command-leaf-profile.csv)

## Brotli Prefix Table Construction

The table builder visits the symbols of each code length in descending order. Each symbol run has an exclusive end.
A link outside the 704-symbol alphabet marks the end of a list. The builder can follow each link without counting the remaining symbols.

The M1 Pro comparison used `bca82e9` as its baseline. Each row used consecutive chunks from the start of the input and `mbrotli` streams at window 22.
Both builds decoded each chunk to the original bytes. The process instruction counter covered four one-call decodes per chunk after setup.
The middle percentage column gives the change with an exclusive end alone. The last column also includes the end-of-list link.

| Input | Size | Quality | Chunks | Baseline instructions per call¹ | Exclusive end | Exclusive end and link |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `citm_catalog` | 512 B | 5 | 256 | 23,580 | −4.31% | −7.01% |
| `dickens` | 512 B | 5 | 256 | 34,763 | −3.85% | −6.42% |
| `dickens` | 512 B | 8 | 128 | 34,706 | −4.04% | −6.47% |
| `mozilla` | 512 B | 0 | 128 | 34,333 | −4.92% | −8.57% |
| `citm_catalog` | 4 KiB | 0 | 64 | 49,003 | −3.77% | −6.87% |
| `mr` | 64 KiB | 11 | 4 | 1,589,571 | −0.58% | −1.02% |
| `dickens` | 1 MiB | 11 | 2 | 19,725,914 | −0.15% | −0.24% |

¹ The counts come from the baseline paired with the end-of-list change. Each percentage uses its own paired baseline.

## Short Brotli Literal Runs

At quality 11, 32,078 of 77,676 fast commands inserted one literal on the first 16 consecutive 64 KiB chunks of `mr`.
The decoder now takes three output slots while three remain. One refill supplies enough bits for both final literals.

On M1 Pro, each decoder made 512 one-call decodes of this rotation at window 22. All four decoded each chunk to its source bytes.
Four batches of 128 calls rotated decoder order at one stack position. The table gives the mean per call after workspace setup.

| Decoder | Time (µs) | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Baseline (`1278abc`) | 179.31 | 1,709,975 | 562,422 |
| Short literal runs | 176.05 | 1,682,343 | 552,058 |
| `mbrotli` | 190.89 | 1,419,055 | 600,345 |
| `burli` | 208.31 | 1,705,838 | 654,796 |

The x86-64 build ran under Rosetta to count successful eight-byte refills. On the same `mr` rotation, refills fell from 269,343 to 260,614.
On two 1 MiB `dickens` chunks, they fell from 478,907 to 462,171. The native M1 Pro build used the same refill counts as its baseline.
The Xeon comparison includes the short-literal change in the six decoder changes through `d035b60`. [Xeon timings](#brotli-decoder-timings-on-xeon)

## Stored Brotli Blocks

The bit reader can read past the start of a stored block. It returns whole payload bytes to the current input for a single copy.
Stored payloads start on a byte boundary. When all buffered bytes came from this call, the decoder can clear the bit buffer.
Bytes from an earlier call stay in the buffer until the decoder consumes them.

The M1 Pro comparison used the first 2,048 consecutive 512 B chunks of `sao`. Each chunk used `mbrotli` quality 0 and window 22.
All four decoders reproduced the source bytes. Each decoder made 65,536 one-call decodes after workspace setup.
Four batches rotated the decoder order at one stack position. The table gives the mean per call.

| Decoder | Time (ns) | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Baseline (`9e9025a`) | 64.6 | 556.3 | 185.9 |
| Byte-aligned rewind | 52.3 | 529.3 | 150.3 |
| `mbrotli` | 84.8 | 1,053.8 | 245.1 |
| `burli` | 62.6 | 630.6 | 181.6 |

On the Xeon at `bca82e9`, the eight-position means were 30.20 ns for rscodec and 28.17 ns for `burli`.
The later Xeon comparison includes the byte-aligned rewind. [Earlier timings](results/c306-brotli-command-leaf-timings.csv) · [Later timings](#brotli-decoder-timings-on-xeon)

## Brotli Tables With Short Codes

The first 16 consecutive 64 KiB chunks of `citm_catalog` at quality 11 used 89 literal tables. In 87 tables, every code fit in eight bits.
The builder now skips subtable sizing when every code fits in the root. It also writes one or two entries directly when the stride permits.
On these chunks, 3,780 of 4,963 symbol fills wrote one or two entries. On the first 128 chunks at 512 B and quality 5, 14,376 of 17,580 fills did so.

On M1 Pro, each decoder made 512 one-call decodes of the 64 KiB rotation at window 22. All four reproduced the original bytes.
Four batches rotated the decoder order at one stack position. The table gives the mean after workspace setup. The batch times of rscodec and `mbrotli` overlapped.

| Decoder | Time (µs) | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Baseline (`9c01189`) | 11.827 | 118,034 | 36,114 |
| Short-code table changes | 11.400 | 116,352 | 35,341 |
| `mbrotli` | 11.673 | 113,572 | 36,973 |
| `burli` | 13.952 | 137,839 | 43,828 |

On 2,048 consecutive 512 B chunks at quality 5, each decoder made 65,536 calls in the same four-batch comparison.
The new decoder averaged 1,365.9 ns, against 1,391.1 ns for the baseline, 1,648.2 ns for `burli`, and 1,796.0 ns for `mbrotli`.

On Xeon at `bca82e9`, the 64 KiB input took 6.03% longer than the fastest rival in one call and 6.24% longer in sessions.
The 512 B input took 12.27% longer in one call.
The later Xeon comparison includes both table changes. [Earlier timings](results/c306-brotli-command-leaf-timings.csv) · [Later timings](#brotli-decoder-timings-on-xeon)

All 2,048 command tables for 512 B `dickens` at quality 5 fit in their eight-bit roots.
At `999711f`, sizing each table checked the seven length counts above eight. Building the table checked those counts again.
The reader now records the longest code length. Both operations use that length. [Command root widths](results/c306-brotli-command-root-counts.csv) · [Entry counts](results/c306-brotli-command-widths.csv)

For this case, the Linux x86-64 assembly path through `Code::size` fell from 58 instructions to 18.
The Linux AArch64 path fell from 41 to 14. These counts cover one call from function entry through return.
Both targets used `nightly-2026-11-02`, optimization level 3, 16 codegen units, and overflow checks.
The decoder with a borrowed arena and window occupied 39,320 bytes in all four builds. [Complete decode timings on Xeon](#brotli-decoder-timings-on-xeon)

## Short Brotli Headers

Each of 2,048 consecutive 512 B chunks of `citm_catalog` at quality 5 used one block type per category and one tree per context map.
The same held for `dickens`. Every block-type count and tree count already had at least 11 bits in the reader.
A prototype read these consecutive header fields in one loop. It kept the original input boundaries and work charges.

On M1 Pro, four batches rotated the decoder order at one stack position.
Each decoder made 65,536 one-call decodes per input at window 22. All four reproduced the source bytes.
The table gives the means. Each trial used its own baseline at `879d529`. Both rscodec builds allocated zero bytes after setup.

| Trial | Input | Baseline (ns) | Change (ns) | `mbrotli` (ns) | `burli` (ns) |
| --- | --- | ---: | ---: | ---: | ---: |
| Header loop | `citm_catalog` | 1,367.0 | 1,383.8 | 2,011.2 | 1,670.1 |
| Header loop | `dickens` | 3,167.6 | 3,177.4 | 4,197.5 | 3,700.8 |
| Error offsets | `citm_catalog` | 1,371.5 | 1,394.7 | 2,094.7 | 1,671.4 |
| Error offsets | `dickens` | 3,147.7 | 3,143.2 | 4,196.0 | 3,731.1 |

The header loop saved 453 instructions per call on `citm_catalog` and 444 on `dickens`. Both mean times increased, so the decoder kept its existing loop.
The error-offset change identifies the failing field in a split header. The two rscodec batch ranges overlapped on both inputs in both trials.
Xeon performance of these builds remains unverified. [Batch times, counters, and heap use](results/c306-brotli-header-m1.csv)

## Brotli Code Length Repeats

In the 512 B quality-5 rotations, zeros accounted for 68,441 of 72,915 prefix repeats on `citm_catalog` and 57,104 of 83,844 on `dickens`.
Three prototypes changed how the decoder reads repeated code lengths. The first used saturating subtraction to calculate the repeat count.
The second also tracked the previous repeat symbol. The third combined the prefix width and extra-bit width in the lookup table.
Only the first reduced instructions on all four sampled inputs.

The full comparison used `cfa7187`, the first prototype, and both rivals at one M1 Pro stack position.
Four batches rotated the decoder order. Each row covers 65,536 one-call decodes at 512 B or 512 decodes at 64 KiB.
All four decoders reproduced every source chunk. Both rscodec builds used zero heap after setup.

| Input | Size | Quality | Baseline (µs) | Prototype (µs) | Fastest rival (µs) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `citm_catalog` | 512 B | 5 | 1.389 | 1.397 | 1.684 (`burli`) |
| `dickens` | 512 B | 5 | 3.221 | 3.196 | 3.772 (`burli`) |
| `citm_catalog` | 64 KiB | 11 | 11.378 | 11.626 | 13.144 (`mbrotli`) |
| `mr` | 64 KiB | 11 | 179.420 | 180.777 | 196.098 (`mbrotli`) |

Only the `dickens` mean fell. The two rscodec batch ranges overlapped on each input. The decoder kept the existing repeat calculation.
[Batch times, counters, and heap use](results/c306-brotli-length-repeats-m1.csv)

## Brotli Literal Block Switches

On the first two 1 MiB `x-ray` chunks at quality 11 and window 22, `cfa7187` switched literal blocks 7,943 times.
The chunks used 41 and 25 literal block types. Each switch resolved 64 context roots and checked for fixed eight-bit literal codes.
All 712,273 fast-loop literals used variable widths. Only 5,886 literals needed a second lookup.

At `c6c6acf`, one decode retired 46.17 million M1 Pro instructions. At `771deab`, which added the mixed-context check, it retired 49.66 million.
The decoder can identify a fixed-width literal tree as soon as it reads 256 code lengths of eight.
It now skips the context scan when the meta-block contains no such tree.

Two other prototypes changed how a switch resolves its context roots. Reading offsets from the context map increased elapsed time on the `reymont` and `dickens` controls.
Resolving each root during literal decoding also slowed the `mozilla` control. Both prototypes stayed out.

One four-input comparison overlapped other Rust builds on the Mac. The four `x-ray` batch means for the candidate ranged from 8.65 to 11.38 ms.
The CSV identifies these rows as `concurrent-builds`. They do not establish the performance of either decoder on a quiet host. [All measurements](results/c306-brotli-literal-blocks-m1.csv)

## Brotli Literal Contexts

Brotli selects a literal table from the two preceding output bytes. Their roles can differ within the same context mode.
At `999711f`, the decoder stored both contributions in one 16-bit entry per byte. It kept the older contribution for the next literal.
The four context modes occupied 2,048 bytes. The next change put these contributions in the [literal prefix entries](#brotli-literal-contexts-in-prefix-entries).

At `d035b60`, two 1 MiB `x-ray` chunks used 261,388 runs with different tables for different contexts.
The fast loop looked up 712,260 literals in these runs, using the UTF8 or Signed mode.
Reading both contributions separately requires 1,424,520 classifications. Carrying the older contribution requires 973,648 for these runs.
On two `mozilla` chunks the decoder also handled 464,933 groups of three literals with fixed eight-bit codes. [Counts by input and context mode](results/c306-brotli-context-classes.csv)

At quality 11 and window 22, the candidate matched `d035b60` on 4,414,666 fragmented calls across the five sampled inputs.
M1 Pro and x86-64 under Rosetta each decoded all 45 Google vectors through both public entry points.
The Xeon comparison measures elapsed time for this decoder and its predecessor. [Xeon timings](#brotli-decoder-timings-on-xeon)

## Brotli Decoder Timings on Xeon

On 30 selected cases, five moved within 5% of the fastest rival between `bca82e9` and `1e7fcbc`. Four remained over the limit.
All four decoder revisions reproduced the original bytes and allocated zero bytes after setup. The Xeon passed all 17 Brotli tests at `1e7fcbc`.

One Linux Xeon 6975P-C core decoded 15 inputs at window 22, in one call and in sessions.
Each process timed four decoder revisions, `mbrotli`, and `burli` on the same rotating chunks. Eight processes used distinct stack positions.
A win requires all eight decoder medians to beat every rival median. The 5% limit compares the means of the eight medians.
The 1,440 timing rows took 593.91 seconds. [Timings and heap measurements](results/c306-brotli-prefix-lengths.csv)

| Decoder revision | Wins | Ties | Losses | Over 5% slower |
| --- | ---: | ---: | ---: | ---: |
| Earlier decoder (`bca82e9`) | 15 | 2 | 13 | 9 |
| Six decoder changes through `d035b60` | 16 | 3 | 11 | 3 |
| Reuse the previous literal context contribution (`999711f`) | 15 | 4 | 11 | 4 |
| Keep the longest code length (`1e7fcbc`) | 16 | 4 | 10 | 4 |

These nine cases exceeded the 5% limit in at least one revision. Each percentage gives the extra decode time against the fastest rival in the same run.

| Input | Size | Quality | Operation | `bca82e9` | `d035b60` | `999711f` | `1e7fcbc` |
| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| `mr` | 64 KiB | 11 | One call | 10.70% | 8.32% | 9.59% | 9.28% |
| `mr` | 64 KiB | 11 | Session | 10.20% | 7.62% | 8.88% | 8.37% |
| `citm_catalog` | 512 B | 5 | One call | 12.01% | 8.28% | 9.11% | 8.21% |
| `mr` | 1 MiB | 11 | One call | 5.45% | 4.87% | 5.60% | 5.21% |
| `mr` | 1 MiB | 11 | Session | 5.12% | 3.95% | 4.70% | 4.83% |
| `x-ray` | 1 MiB | 11 | One call | 7.06% | 3.63% | 4.76% | 4.67% |
| `x-ray` | 1 MiB | 11 | Session | 6.64% | 3.05% | 4.23% | 4.24% |
| `citm_catalog` | 64 KiB | 11 | Session | 6.55% | 1.48% | 0.70% | 1.07% |
| `dickens` | 512 B | 8 | One call | 5.09% | 1.70% | 1.68% | 1.26% |

The earlier 40-case comparison recorded ten cases over 5%. The new run included all ten.
Six met the limit at `1e7fcbc`. Four of those six also met it at `bca82e9` in the new run. [Earlier comparison](#brotli-command-lengths)

A second Xeon run sampled one-call decoding. On 64 KiB `mr`, `1e7fcbc` retired 2,086,887 instructions per call. `mbrotli` retired 1,550,529.
The prefix table root lookup and the line that reads its code length received 1,854 of 6,413 rscodec cycle samples.
On 512 B `citm_catalog`, counting the 18 code length symbols before building the short table received 302 of 6,973 samples. [Hardware counters and source line counts](results/c306-brotli-prefix-lengths-profile.csv)

## Brotli Code Length Symbols

The decoder now groups the 18 code length symbols by length as it reads them. It builds the short prefix table directly from those groups.
On 512 B `citm_catalog` at quality 5, one-call time fell from 1,705.10 ns to 1,620.83 ns. The gap to `burli` fell below 5%.

One Xeon 6975P-C core timed six inputs at window 22, in one call and in sessions.
The run compared the parent (`1e7fcbc`), the changed decoder, `mbrotli`, and `burli` at eight stack positions.
All four decoders reproduced the original uncompressed bytes. Both rscodec builds allocated zero bytes after setup. The 384 timing rows took 153.63 seconds. [All timing and heap measurements](results/c306-brotli-short-alphabet.csv)

| Decoder | Wins | Ties | Losses | Over 5% slower |
| --- | ---: | ---: | ---: | ---: |
| Parent | 4 | 2 | 6 | 4 |
| Grouped symbols | 6 | 0 | 6 | 3 |

The percentages compare each decoder's mean of eight medians with the fastest rival in the same run. A negative value means less decode time.

| Input | Size | Quality | Operation | Fastest rival | Parent | Grouped symbols |
| --- | ---: | ---: | --- | --- | ---: | ---: |
| `citm_catalog` | 512 B | 5 | One call | `burli` | +7.08% | +1.79% |
| `citm_catalog` | 512 B | 5 | Session | `burli` | −9.62% | −13.95% |
| `dickens` | 512 B | 5 | One call | `burli` | −0.31% | −3.88% |
| `mozilla` | 512 B | 0 | One call | `burli` | +1.40% | −3.20% |
| `mr` | 64 KiB | 11 | One call | `mbrotli` | +9.92% | +9.29% |
| `mr` | 64 KiB | 11 | Session | `mbrotli` | +8.04% | +7.32% |
| `mr` | 1 MiB | 11 | One call | `mbrotli` | +5.93% | +5.97% |

Nine cases ran faster than the parent at all eight stack positions. The other three had overlapping ranges.
The two new wins were one-call `dickens` and `mozilla`. Three quality-11 `mr` cases still exceeded the 5% limit.

On M1 Pro, both public entry points matched the parent's bytes, status, and input and output counts across 259,872 calls on 45 Google vectors.
The decoder with a borrowed window and table arena occupied 39,320 bytes in both builds.

## Brotli Literal Contexts in Prefix Entries

Brotli uses the previous two output bytes to choose a literal tree.
Each leaf of a context-dependent tree now holds the literal and its contributions to the next context.
The decoder can choose the next tree without another table lookup. The four context modes share a 1,024-byte table for starting or resuming a run.

One Linux core per host decoded eight rotating inputs at window 22. Each input ran in one call and in sessions at eight stack positions.
Both rivals and both rscodec builds reproduced the original bytes. Both rscodec builds allocated zero bytes after setup.
Each host produced 512 timing rows. Xeon took 270.39 seconds. Graviton4 took 286.85 seconds. [All timing and heap measurements](results/c306-brotli-literal-classes.csv)

| Host | Decoder | Wins | Ties | Losses | Over 5% slower |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | Parent (`c0fd06d`) | 9 | 0 | 7 | 3 |
| Xeon 6975P-C | Context in leaf | 15 | 0 | 1 | 0 |
| Graviton4 | Parent | 14 | 0 | 2 | 0 |
| Graviton4 | Context in leaf | 15 | 1 | 0 | 0 |

On quality-11 `mr`, `mbrotli` was the fastest rival. The percentages compare the mean of eight rscodec medians with its mean in the same run.
A negative value means less decode time.

| Input size | Operation | Xeon parent | Xeon context in leaf | Graviton4 parent | Graviton4 context in leaf |
| --- | --- | ---: | ---: | ---: | ---: |
| 64 KiB | One call | +9.02% | −2.97% | +0.43% | −3.45% |
| 64 KiB | Session | +8.09% | −3.28% | −3.04% | −6.44% |
| 1 MiB | One call | +5.37% | −1.60% | −2.87% | −2.52% |
| 1 MiB | Session | +4.50% | −1.86% | −8.37% | −7.77% |

The remaining Xeon loss was one-call 512 B `citm_catalog` at quality 5, 2.14% slower than `burli`.
On Graviton4, one-call 1 MiB `x-ray` at quality 11 tied `mbrotli`.

On 1 MiB `mozilla` at quality 11, one-call and session times rose 2.91% and 2.67% against the parent on Xeon.
They rose 14.53% and 13.57% on Graviton4. The decoder still took at least 56% less time than the fastest rival in all four cases.

On M1 Pro, both public entry points matched the parent across 37,914 calls on 45 Google vectors.
The final output matched each expected file. All 262,144 combinations of context mode and previous bytes matched the independent context table.

## Brotli Decoder Across the Full Corpus

The decoder at `6eb227e` ran the shipped build on 290 rotating window-22 inputs.
Each host timed one-call and session decoding at one stack position. All three decoders reproduced each original chunk.
Every rscodec row used zero heap after setup. These runs aligned the compressed inputs and output buffers. The allocator chose the addresses of the decoder tables and history.
The 1,740 timing rows took 389.76 seconds on Xeon and 387.15 seconds on Graviton4. [Timing and heap measurements](results/c306-brotli-literal-context-breadth.csv)

The fastest rival had the lower mean of `mbrotli` and `burli` in that case.
A win placed the rscodec confidence interval below both rivals. A loss placed it above either rival. Other intervals gave a tie.
The release comparison uses the full range of eight position medians.

| Host | Cases | Wins | Ties | Losses | Mean more than 5% slower |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | 580 | 546 | 25 | 9 | 0 |
| Graviton4 | 580 | 576 | 4 | 0 | 0 |

On Xeon, one-call 1 MiB `mozilla` at quality 2 took 4.72% longer than `mbrotli`. The same stream in a session took 2.69% longer.
On Graviton4, the closest case was one-call 1 MiB `x-ray` at quality 11. Its mean was 1.40% below the fastest rival.
At the earlier revision, 59 Xeon cases and 14 Graviton4 cases exceeded 5% at one position. [Previous full comparison](results/c306-brotli-prefix-coverage.csv)

## Stored Blocks and Single-Tree Brotli Literals

On Xeon, qualities 0 and 2 produced identical streams for all 2,048 stored 512 B `sao` chunks.
The isolated trace used 112.30 cycles per rscodec decode and 111.59 cycles per `burli` decode.
The instruction that copied returned progress received 32.66% of rscodec's cycle samples.
On 1 MiB quality-2 `mozilla`, two literal lookup lines in the main single-tree loop received 56.64% of its samples. [Hardware counters](results/c306-brotli-stored-literal-counters-xeon.csv)

| One-call Xeon case | Parent | Return counts separately | Use the literal entry as the shift count |
| --- | ---: | ---: | ---: |
| 512 B `sao`, quality 0, against `burli` | +5.84% | +3.40% | +5.81% |
| 512 B `sao`, quality 2, against `burli` | +7.68% | +4.74% | +7.61% |
| 1 MiB `mozilla`, quality 2, against `mbrotli` | +4.03% | +3.71% | −1.64% |

The percentages compare the mean of eight position medians with the fastest rival. A lower time is better.
The shift change also won the `mozilla` session by 3.01%. Its one-call `dickens` control took 2.08% longer than the parent and still beat both rivals.
Both trials matched all 37,914 fragmented progress reports and the expected bytes of 45 Google vectors. Each rscodec row used zero heap after setup.
[All 480 timing and heap rows](results/c306-brotli-stored-literal-times-xeon.csv)

A second Xeon run combined the literal shift with two changes to the call path.
The normal Cargo build entered the framing loop before the command dispatcher. It trailed `burli` by 22.46% on stored quality-0 `sao` and 20.35% at quality 2.
The parent trailed by 9.77% and 7.95%. Returning counts separately with the shift also missed both limits, at 10.92% and 9.14%.
All three modified decoders stayed within 1.26% of `mbrotli` on one-call quality-2 1 MiB `mozilla`. The parent trailed by 5.55%.

The CSV labels the normal build `rscodec`, the parent `before`, the separate counts with the shift `returns`, and all three changes `combined`.
All three modified decoders reproduced 37,914 progress reports on the 45 Google vectors. [All 768 timing and heap rows](results/c306-brotli-framing-xeon.csv)

## Brotli Cases Closest to the Fastest Rival

A second eight-position run tested the closest rotating inputs from the full-corpus screen.
It included a Xeon input when either operation took at least 99% of the fastest rival's mean time.
The Graviton4 cutoff was 90%. Inputs with existing eight-position results kept their earlier measurements.

Each new input ran in one call and in sessions. The order of the three decoders reversed at alternate stack positions.
Each rscodec output matched the source, and every rscodec row allocated zero bytes after setup.
Xeon took 302.37 seconds for 960 timing rows. Graviton4 took 301.55 seconds for 864. [All 1,824 timing and heap rows](results/c306-brotli-close-cases.csv)

| Host | New cases | Wins | Ties | Losses | Mean more than 5% slower |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | 40 | 23 | 10 | 7 | 0 |
| Graviton4 | 36 | 36 | 0 | 0 | 0 |

On Xeon, quality-2 `mozilla` at 1 MiB took 4.82% longer than `mbrotli` in one call and 2.95% longer in a session.
On Graviton4, the new case with the smallest lead was one-call 512 B `mozilla` at quality 5. It took 3.99% less time than `burli`.
Together with the previous 16 cases per host, Xeon won 38 of 56 and Graviton4 won 51 of 52. [Earlier eight-position measurements](#brotli-literal-contexts-in-prefix-entries)

These timings used the same caller-buffer layout as the one-position screen.
The benchmark at `487550e` also aligns the decoder tables and history. Its M1 Pro cross-checks passed.
The repeated, rotating, and session rows for quality-2 `mozilla` at 1 MiB matched their expected output and used zero heap.

## Published Linux Comparison

The Linux comparison pinned one process to a core and varied the stack address eight times per build.
It used 0.1 seconds of warm-up and 0.3 seconds of measurement per row. Published results include every loss.
The CSV gives each library's mean, minimum, and maximum across the eight medians, in nanoseconds per operation.
The rival had the lowest mean among eligible libraries. A win required all eight rscodec medians to beat all eight rival medians.
[All 308 comparisons](results/e03f296.csv)

## Check the JSON Comparisons

Fetch and [verify the three large documents](data/README.md#fetched-files). Run the correctness checks without timing.

```sh
cargo test --locked --bench json -- '^json-'
```

At `48d75bd`, all 159 rows passed on macOS AArch64 and in each of the four Linux builds.
The [benchmark](json.rs) uses 760 documents in ten classes and four generated objects.

| Operation | Cases per build and host | Rows | What the harness checks |
| --- | ---: | ---: | --- |
| Token visit and tree reads | 10 | 60 | rscodec visits tokens. The harness reconstructs the tree outside the timer and compares each library's result with serde_json. |
| Typed read | 5 | 25 | Each library returns the same [application fields](typed/mod.rs) for the 22 authentication documents. |
| Write | 10 | 50 | Each writer starts with a prepared tree. serde_json reads the compact output and checks its value. |
| Strict keys | 4 | 24 | All six readers accept three objects with unique keys. In [`repeat`](typed/strict.rs), a literal key repeats an escaped key. rscodec reports `Duplicate` at byte 272,385. |

## JSON Comparison at `48d75bd`

rscodec won 108 of 116 cases (93.1%) on 2026-12-16. The target was at least 105 wins.
The largest time gap was +3.80%, within the 5% limit. The [earlier reader](#json-comparison-at-4fdac36) won 94 cases and exceeded the limit in 14.

[All 116 scores with heap comparisons](results/json-48d75bd-scores.csv) · [All 5,088 medians and heap measurements](results/json-48d75bd-rows.csv) · [Reader migration](../docs/content/json.md#migrate-a-json-reader)

| Wins–ties–losses | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Token visit against tree reads | 9–1–0 | 9–0–1 | 8–2–0 | 9–0–1 | 35–3–2 |
| Typed read | 5–0–0 | 5–0–0 | 5–0–0 | 4–1–0 | 19–1–0 |
| Write | 9–1–0 | 10–0–0 | 10–0–0 | 9–1–0 | 38–2–0 |
| Strict keys | 4–0–0 | 4–0–0 | 4–0–0 | 4–0–0 | 16–0–0 |
| All JSON | 27–2–0 | 28–0–1 | 27–2–0 | 26–2–1 | 108–6–2 |

### Losses and Ties

Each time is the mean of eight medians for one input class. The fastest eligible rival has the lowest mean in that case.
The time ratio divides the rscodec mean by the rival mean. The gap is the percentage change from the rival mean.
A positive gap means rscodec took more time.
A win requires the highest rscodec median to beat the lowest rival median. Overlapping ranges tie.

| Result | Linux build | Operation and input | rscodec | Fastest rival | Rival time | Gap |
| --- | --- | --- | ---: | --- | ---: | ---: |
| Loss | Xeon native | Visit `b1-sparse-index` | 1,096.40 µs | sonic-rs tree | 1,056.30 µs | +3.80% |
| Loss | Graviton4 native | Visit `b2-rustc-diagnostics` | 401.77 µs | sonic-rs tree | 392.54 µs | +2.35% |
| Tie | Graviton4 shipped | Visit `b2-rustc-diagnostics` | 395.50 µs | sonic-rs tree | 392.08 µs | +0.87% |
| Tie | Xeon shipped | Visit `canada` | 2,162.82 µs | sonic-rs tree | 2,153.14 µs | +0.45% |
| Tie | Xeon shipped | Write `citm_catalog` | 483.77 µs | flexon | 483.17 µs | +0.13% |
| Tie | Graviton4 native | Write `canada` | 2,533.58 µs | flexon | 2,567.46 µs | −1.32% |
| Tie | Graviton4 shipped | Visit `citm_catalog` | 846.95 µs | sonic-rs tree | 859.27 µs | −1.43% |
| Tie | Graviton4 native | Typed `a2-jose-header` | 893.69 ns | flexon | 1,017.47 ns | −12.17% |

The native Graviton4 JOSE read took 1,063.94 ns at stack offset 2,560 and 868.79–870.49 ns at the other seven positions.
The flexon range was 1,016.03–1,020.48 ns. All positions count, including the slowest.
The [two earlier native cases](#json-small-objects) used a separate run. No case ran again to change its score.

### Storage and Work

The [heap counter](common/mod.rs) measures one call after setup. It excludes retained buffers and prepared trees.
rscodec used fewer allocations than the fastest rival in 62 cases and less peak heap in 58. Each other comparison was equal for that measure.

| Operation | Caller storage for rscodec | rscodec allocations / peak bytes | Fastest rival allocations / peak bytes |
| --- | --- | ---: | ---: |
| Token visit against tree reads | 4,096 slots and 1 MiB for strings | 0 / 0 | 12–3,384 / 819–24,453,219 |
| Typed read | 64 slots | 0–57 / 0–2,880 | 0–61 / 0–51,810 |
| Write | Output slice per class | 0 / 0 | 0 / 0 |
| Strict keys | 1,026 slots (16,416 bytes) | 0 / 0 | 1–2,049 / 51,208–831,252 |

The token visitor decodes strings and converts numbers. Its rivals build trees. Only typed reads compare the same application fields.
Typed results include application allocations for lists and owned strings. The codec itself uses caller storage.
The strict checks use the [same four objects and rival implementations](#json-comparison-at-4fdac36) as the earlier comparison.
Each strict rival builds a `HashSet` per call. rscodec checks decoded keys in the caller's slots.
On the three long-key inputs, the mean time ratios ranged from 0.474 to 0.633. The [comparison bound](../docs/content/json.md#set-the-limits) still applies.

### Linux Measurement Method

Each build used [the locked dependencies](../Cargo.lock) and `nightly-2026-11-02`. The shipped build used default target features.
The native build added `-C target-cpu=native`. Each ran on CPU 3 of a separate Xeon 6975P-C (`c8i.xlarge`) or Graviton4 (`c8g.xlarge`).
Each host verified the [input hashes](data/corpora.sha256) and ran the [correctness checks](#check-the-json-comparisons) before timing.

rscodec used `Rfc8259` for all reads. The rivals were serde_json 1.0.154, sonic-rs 0.5.11, simd-json 0.19.0 and flexon 0.4.9.
jiter 0.19.0 also competed in tree reads and strict checks. The simd-json reads include copying input into a reusable buffer.

Each of eight processes ran all 159 rows with address randomization off. Environment padding moved the initial stack address by 512 bytes per process.
The rows record that address modulo 4,096. Each process used a separate Criterion output directory.
The [JSON benchmark](json.rs) used the filter `^json-` and `--sample-size 10 --warm-up-time 0.1 --measurement-time 0.3 --nresamples 1000 --noplot`.
The ten samples reproduced each recorded median. The comparison excludes the separate floating-point groups.

### Native Xeon Sparse Index Profile

The [3.80% loss](#losses-and-ties) stands. In a separate profile, rscodec executed 8.07% more instructions than sonic-rs and used 2.93% more cycles.
It retired more instructions per cycle and missed fewer branches. One rotation covers all 533 [Cargo records](data/json/b1-sparse-index), or 1,703,649 bytes.

| Operation per rotation | Cycles | Instructions | Instructions per cycle | Branch misses | Allocations |
| --- | ---: | ---: | ---: | ---: | ---: |
| rscodec token visit | 4,284,504 | 22,334,866 | 5.21 | 5,158 | 0 |
| sonic-rs tree read | 4,162,445 | 20,666,389 | 4.96 | 7,288 | 3,384 |

The [key reader](../src/json/reader.rs#L540) accounted for 14,658 of 40,720 rscodec cycle samples (36.00%).
Of these, 4,661 mapped to selecting, testing and setting the [filter bit](../src/json/scratch.rs#L100). That is 11.45% of all visit samples.
Only 12 mapped to the loop that checks earlier fingerprints. Of 86,029 keys, 182 hit a set bit. No two fingerprints matched within an object.
The largest object had 11 keys. None needed the large-object check.

One path handled 45,781 keys after the first key of an object. Each had 4 to 12 bytes, with both quotes and the colon in one 64-byte block.
The compiled path from the member limit check through the colon check had 85 instructions. Of these, 25 accessed the stack.
This count describes the instructions in that build. It does not measure cache misses.

The sonic-rs `parse_key_scalar` function accounted for 10,250 of 39,074 cycle samples (26.23%).
The two key readers do different work. The samples locate costs but cannot attribute the full gap to one instruction or check.

The [counters and sample counts](results/json-c2afe92-sparse-profile.csv) come from one native Xeon 6975P-C at `c2afe92` with line tables.
The [benchmark](json.rs) used the same reader code and inputs as `48d75bd`.
After the value and heap checks, a temporary outer loop ran each row 2,048 times on CPU 3 at one fixed stack position.
Linux `perf stat` counted user-mode events throughout each loop. The CSV gives totals for time and counters, and heap use per rotation.
The kernel reduced the sampling rate during profiling. Neither recording lost samples.
Each key count includes all cycle samples with the named function in the inline stack. The filter and probe counts are parts of that count.
The profiled times include instrumentation overhead. Use the [eight-position comparison](#losses-and-ties) for timing.

### Plain Keys on M1 Pro

The [key reader](../src/json/reader.rs#L540) now saves the fingerprint before testing the filter.
The search ends before the new slot. Only an exact match with an earlier decoded key gives `Duplicate`.
The reader checks the length of a plain string directly. Only the fallback needs an absolute byte limit.

| Reader | M1 Pro instructions per process | M1 Pro ns per rotation | x86 instructions on the common path | Of these, stack accesses |
| --- | ---: | ---: | ---: | ---: |
| `8789374` | 3,213,920,580 | 1,234,777 | 88 | 23 |
| Pass the validated string to the key constructor and defer the absolute limit | 3,161,620,153 | 1,164,255 | 79 | 25 |
| Also save the slot and update the filter before the search | 3,087,152,279 | 1,166,216 | 79 | 22 |

One process per reader visited all 533 [Cargo documents](data/json/b1-sparse-index) in input order with the [benchmark callback](json.rs).
Each process warmed up for 64 rotations and timed the next 64. The last reader retired 3.94% fewer instructions than the first.
The counts from `/usr/bin/time -l` include setup and warm-up. One batch gives only a direction for time.
All builds used one code generation unit, optimization level 3, overflow checks and line tables.
The Mac used `target-cpu=native`. The x86 columns count assembly instructions for `target-cpu=graniterapids` without running the code.
They cover the path from the member limit through the colon for a plain key of 4 to 12 bytes with a clear filter bit.
These builds use a smaller driver than the Linux profile. The [Linux results](#json-comparison-at-48d75bd) still describe the earlier reader.

## JSON Small Objects

For keys of up to 12 decoded bytes, the reader samples the last four bytes or the whole key if shorter.
The sample can rule out a duplicate. Only exact comparison can confirm one.
A typed read checks the requested type directly when it expects a value.
The AVX-512 reader masks only the load of a partial block.

Each row below gives the mean and range of eight medians. The time ratio divides the rscodec mean by the fastest rival mean.
A win requires every rscodec median to beat every median of that rival. Overlapping ranges tie.
The sparse-index visit decodes each token. The rival builds a tree. Both typed readers return the same JOSE fields.

| Native Linux operation | rscodec | Fastest rival | Rival time | Ratio | Result |
| --- | ---: | --- | ---: | ---: | --- |
| Xeon 6975P-C, `b1-sparse-index` | 1,052.2 (1,046.2–1,057.5) µs | sonic-rs | 1,044.3 (1,038.4–1,054.6) µs | 1.008 | Tie |
| Graviton4, `a2-jose-header` | 869.8 (868.7–873.1) ns | flexon | 1,014.1 (1,010.6–1,015.5) ns | 0.858 | Win |

The Xeon visit made no heap allocations. The sonic-rs tree reads allocated 8,093,313 bytes in 3,384 allocations per pass.
Both typed decoders allocated 192 bytes for the application in two allocations, with 96 bytes live at peak.
A [single-position check](results/json-c230-wide.csv) also measured `wide`, the [1,024 numbered keys](typed/strict.rs).
rscodec took 24.54 µs against 33.78 µs for sonic-rs on Xeon and 30.97 µs against 37.53 µs for flexon on Graviton4.

The 2026-12-16 run used CPU 3 on `c8i.xlarge` and `c8g.xlarge` with `-C target-cpu=native`.
Both [operations in the table](json.rs) ran at eight stack addresses 512 bytes apart with address randomization off.
Each position used 10 samples, 0.1 seconds of warm-up and 0.3 seconds of measurement per library.
The [paired comparison](results/json-c230-paired.csv) measured `4614f31` and this reader separately in one batch per input and revision.
It used `std,json` at optimization level 3 with overflow checks. Each process warmed one batch before timing.
The [88 measurements](results/json-c230-focused.csv) include all rivals and heap counts for these two operations.
The [earlier matrix](#json-comparison-at-4fdac36) covers a different reader.

## JSON Keys After the Last Escape

The reader at `4614f31` used the remaining decoded length to stop searching for escapes.
After the last escape, direct comparison checks the remaining slices.
In a collision group, the reader compares four literal bytes from each end in one step.
It checks the last eight or fewer bytes together. Every step consumes different bytes.
The reader keeps the [same comparison bound and scratch requirement](../docs/content/json.md#set-the-limits).

On 2026-12-16, each Linux host ran one focused check on CPU 3 with `-C target-cpu=native` and address randomization off.
The Xeon 6975P-C used `c8i.xlarge` and Graviton4 used `c8g.xlarge`.
These measurements give direction at one stack position. The [eight-position results below](#json-comparison-at-4fdac36) apply to the earlier reader.

Speedup divides the time at `846b525` by the new time. The paired driver used `std,json`, optimization level 3 and overflow checks.
It warmed each reader once and timed one batch per input. The paired CSV gives the iterations and nanoseconds per operation.
The time ratio divides the new Criterion median by the fastest rival median. Smaller ratios are better.
The [JSON benchmark](json.rs) used 10 samples, 0.1 seconds of warm-up and 0.3 seconds of measurement per row.
The [strict checks](typed/strict.rs) compare decoded keys on the [same four objects](#json-comparison-at-4fdac36).

| Input | Xeon speedup | Graviton4 speedup | Xeon time ratio | Graviton4 time ratio |
| --- | ---: | ---: | ---: | ---: |
| `wide` | 1.01× | 1.01× | 0.737 (flexon) | 0.840 (flexon) |
| `early` | 1.96× | 1.97× | 0.620 (simd-json) | 0.581 (simd-json) |
| `late` | 5.78× | 6.53× | 0.667 (simd-json) | 0.603 (simd-json) |
| `repeat` | 5.76× | 6.49× | 0.668 (simd-json) | 0.602 (simd-json) |
| `b1-sparse-index` | 1.00× | 1.01× | 1.080 (sonic-rs) | 0.968 (sonic-rs) |
| `a2-jose-header` | 1.00× | 1.00× | 0.888 (flexon) | 1.030 (flexon) |

The new reader took less time in all eight strict comparisons, with zero allocations and the same 16,416 bytes of scratch.
The two additional controls in the paired CSV use the [literal and fully escaped prefixes](#json-duplicate-key-checks).
Literal keys improved by 2.24× on Xeon and 2.21× on Graviton4. Fully escaped prefixes still need scalar checks.

The sparse-index operation visits tokens in rscodec and builds a tree in sonic-rs. The typed JOSE operation returns the same application values.
All 86,029 sparse-index keys and all 25 JOSE keys were literal. The largest objects had 11 and five keys, respectively.
Both workloads stay on the direct path for the first 16 keys.
Neither operation changed by more than 1% in the paired run. The Xeon sparse-index time still exceeded the fastest rival's time by 8.0%.
The Graviton4 JOSE time exceeded it by 3.0%. See the [later results for both inputs](#json-small-objects).

[Paired reader times](results/json-c229-paired.csv) · [All 70 Criterion medians and heap measurements](results/json-c229-focused.csv)

## JSON Comparison at `4fdac36`

rscodec won 90 of the 100 repeated cases, tied five and lost five. Two losses exceeded 5%.
With the new strict checks, it won 94 of 116 cases (81.0%), below the 90% target.
In 14 cases the mean time exceeded the fastest rival's mean by more than 5%.

The 2026-12-16 run used the library at `4fdac36` and the [strict benchmark](typed/strict.rs).
It repeated the 100 JSON cases from `34ec4e1` and added 16 duplicate checks. It excluded the 16 float cases.
The rivals were serde_json 1.0.154, sonic-rs 0.5.11, simd-json 0.19.0, flexon 0.4.9 and jiter 0.19.0.
The general read compares a token visit with tree construction. Typed reads return the same application values. Writes start with prepared trees.

Each Linux build ran 159 rows at eight fixed stack positions on CPU 3. The hosts used Xeon 6975P-C and Graviton4.
The default build used the shipped target features. The native build added `-C target-cpu=native`.
The harness recorded a local variable's address modulo 4,096 before each run. The positions were 512 bytes apart.
Each row used 10 samples, 0.1 seconds of warm-up and 0.3 seconds of measurement.
The fastest rival had the lowest mean of eight medians. A win requires all eight rscodec medians to beat all eight rival medians.
Overlapping ranges tie.

| Wins–ties–losses | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Token visit against tree reads | 8–1–1 | 9–0–1 | 9–0–1 | 8–1–1 | 34–2–4 |
| Typed read | 5–0–0 | 4–1–0 | 5–0–0 | 4–0–1 | 18–1–1 |
| Write | 10–0–0 | 9–1–0 | 10–0–0 | 9–1–0 | 38–2–0 |
| Strict keys | 1–0–3 | 1–1–2 | 1–0–3 | 1–0–3 | 4–1–11 |
| All JSON | 24–1–4 | 23–3–3 | 25–0–4 | 22–2–5 | 94–6–16 |

The strict ratios below divide mean rscodec time by the fastest rival mean. A value above 1 means more time.

| Strict input | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | ---: | ---: | ---: | ---: |
| `wide` | 0.957 (flexon) | 0.741 (flexon) | 0.835 (flexon) | 0.863 (flexon) |
| `early` | 1.214 (jiter) | 1.232 (simd-json) | 1.124 (simd-json) | 1.216 (simd-json) |
| `late` | 3.922 (jiter) | 4.099 (simd-json) | 3.892 (simd-json) | 3.859 (simd-json) |
| `repeat` | 3.921 (jiter) | 4.088 (simd-json) | 3.828 (simd-json) | 3.904 (simd-json) |

Run `cargo test --locked --bench json -- 'json-strict/'` to check all 24 strict rows without timing.
The strict benchmark checks one flat object per call. Each reader accepts distinct keys and rejects the same decoded key with a different spelling.
`wide` has 1,024 keys from `key0000` to `key03ff`. The other cases use the [long keys below](#json-duplicate-key-checks).
This run uses `Rfc8259`. The benchmark also checks that rscodec reports `Duplicate` at byte 272,385 in `repeat`.

The four Serde readers check keys with the same visitor. jiter copies keys from its parser.
Each rival builds a `HashSet` with capacity for 1,025 keys per call. These results apply to those implementations.
The simd-json time includes copying the input into a reusable buffer. The allocation counts exclude all buffers set up before the call.

rscodec reused 1,026 slots (16,416 bytes) for strict reads. It made no heap allocations in strict reads, token visits or writes.
The fastest strict rivals used 51,208 to 831,252 bytes of peak heap per call.
The token visitor reserved 4,096 slots and a 1 MiB string buffer. The typed reader reserved 64 slots.
Typed application values made 0 to 57 allocations per input class, with a peak of 2,880 bytes.

The long keys in `late` share 248 decoded bytes before the four digits. They also have identical samples.
At `4fdac36`, the collision handler advanced one character per pass if any key in the group contained an escape.
On native Xeon, moving the digits from the start to the end raised the mean from 187 to 623 µs.
The simd-json mean stayed near 152 µs. Its range overlapped rscodec on `early`, so that case tied despite the difference in means.

The other losses were to sonic-rs on the sparse index in both Xeon builds, shipped Graviton4 diagnostics and native Graviton4 `canada`.
flexon won the native Graviton4 typed JOSE read.
The other ties were shipped Xeon `canada` and native Graviton4 diagnostics on read, and native Xeon typed client data.
Writes tied on native Xeon `citm_catalog` and native Graviton4 `canada`.

[All 116 comparisons](results/json-4fdac36-scores.csv) · [All 5,088 medians and heap measurements](results/json-4fdac36-rows.csv)

## JSON Duplicate Key Checks

The 2026-12-16 [focused measurements](results/json-duplicate-keys.csv) compare `8043130` with the [bounded reader](../src/json/scratch.rs).
Each row used `json::visit`, 4,096 slots, one warm-up pass and one timed batch of at least 12 MiB.
The builds used `nightly-2026-11-02`, `std,json`, optimization level 3 and overflow checks.
Separate Linux instances of each type pinned the process to CPU 3. These single samples give direction only.

| Input | Decoded bytes compared before | After | Xeon throughput ratio | Graviton4 throughput ratio |
| --- | ---: | ---: | ---: | ---: |
| Early difference | 57,620 | 5,240 | 3.69× | 5.70× |
| Late difference | 5,957,874 | 318,170 | 11.63× | 17.48× |
| Late difference with duplicate | 7,046,252 | 318,430 | 13.53× | 20.17× |

These compact `IJson` objects contain 1,024 distinct keys with value `0`.
Each key starts with `\u0061` and ends with `tail`. The middle contains 247 copies of `a` and four lowercase hexadecimal digits.
The digits encode `(509 × i) mod 1024` for zero-based index `i`. They precede the run in `early` and follow it in `late`.
`repeat` appends key 510 with literal `a` instead of the escape. Both readers report `Duplicate` at byte 272,385.
Separate LLVM coverage runs counted bytes on both sides of comparisons and decoded digits, excluding fingerprint sampling.

`plain` and `dense` use the late order with all 248 prefix bytes literal or escaped, respectively.
`twins` uses `aaaaNNNNaaaaMMMMaaaa` with four decimal digits each for `i` and `7i mod 10000`.
`shuffled` uses the same permutation as `late`. `wide` uses `key` and four hexadecimal digits for `i`.
`small` uses `key0` through `key15`. `escaped` spells the `e` as `\u0065`.
Only `sparse` uses `Rfc8259` and the [sparse index](data/json/b1-sparse-index). Throughput there fell 0.4% on Xeon and 1.8% on Graviton4.

## JSON and Floating-Point Comparison at `34ec4e1`

The 2026-12-15 comparison covers all 116 JSON and floating-point cases from the November run.
It uses the same Linux hosts, builds, stack steps, and timing rules. Each position ran 147 rows.
The harness recorded the position of a local variable before it called the benchmark.
Each build used eight distinct addresses modulo 4,096. The addresses differ by steps of 512 bytes.

Rscodec won 110 comparisons, tied four, and lost two. No mean exceeded the fastest rival's mean by more than 5%.
The JSON reader and writer and the float conversions allocated nothing.
The four typed outputs with vectors made 2, 10, 57, and 6 allocations for the application values.

| Time divided by rival time | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | ---: | ---: | ---: | ---: |
| Read `canada.json` against sonic-rs | 1.011 | 0.982 | 0.979 | 0.970 |
| Print random `f64` values against zmij | 1.030 | 1.014 | 0.881 | 0.882 |

[All 116 comparisons](results/json-34ec4e1-scores.csv) · [All 4,704 medians and allocation counts](results/json-34ec4e1-rows.csv)

## Shipped Xeon Hex Decode at `927d7db`

The 2026-12-15 run used all six lengths and both classes from the November comparison.
The driver recorded the stack address in the benchmark entry point. It measured 60 rows at each of eight positions.
All 12 comparisons were wins. All rscodec rows had zero allocations.
At 32 decoded bytes, the public call went from 11.35% slower than faster-hex to 9.17% faster.
At 64 bytes it took 6.30% less time than faster-hex.

The Xeon used the hex code at `927d7db` with the rest of `df43117` and the Brotli prefix table change (Git blob `9975e4b`).
The timing tool at `df43117` accepted only its four default lengths.
It checked 16, 32, and 64 bytes, including rejection of an invalid digit at 64 bytes.
The tool at `b72897b` checked the remaining lengths on the same host.
The first command returned an error for five unsupported lengths. The second command supplied those missing measurements and the 4,096-byte result.

[All 12 comparisons](results/hex-927d7db-scores.csv) · [All 480 medians and allocation counts](results/hex-927d7db-rows.csv) · [Timing checks](../docs/content/base64-and-hex.md#timing-evidence)

## Measured Losses

| Owner | What the measurements show |
| --- | --- |
| JSON reader | [Two native token visits](#json-comparison-at-48d75bd) took longer than sonic-rs tree reads. The [Xeon sparse index profile](#native-xeon-sparse-index-profile) found extra instructions and few filter collisions after a 3.80% loss. The 2.35% Graviton4 diagnostics gap remains unexplained. |
| Hex kernels | The shipped Xeon decoder now wins all 12 cases. The 16-byte encoder still trails const-hex. On Graviton4, 256-byte encode used the same loop instructions in both builds. The cycle difference remains unexplained. |
| Base64 kernels | The Xeon bulk encoder uses full vector loads until the tail. The Arm 32-byte URL decode lost across builds. The 4 KiB URL decode changed rank between earlier runs. These observations do not establish the remaining causes. |
| Float writer | The random `f64` print times overlapped those of zmij on both Xeon builds at `34ec4e1`. The native time ratio fell from 1.054 to 1.014. |

## DEFLATE Encode Comparison at `19fa367`

On 2026-12-17, Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`) ran the encode cells of the shipped and native builds in two steps with the [driver](#run-the-benchmarks).
Step 1 timed each of the 1,044 encode rotation cells of each host and build at one stack position, in 3 batches.
Step 2 timed each cell whose gap in step 1 was over 1% at eight stack positions, 512 bytes apart. Its filter also took the other two levels of each of these cells.
Each batch ran alone on CPU 3 of its own host. Each rscodec row used zero heap after setup.
A cell holds one input at one level in one format, in one call or in sessions. The 5% check compares the means of the eight medians.
A rival competes in a cell when it writes no more bytes than rscodec. If no rival does, the rival with the fewest bytes competes.

| Host | Build | Cells | At most 1% in step 1 | Over 1% in step 1 | Step 2 | Over 5% | Largest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Xeon | Shipped | 1,044 | 1,037 | 7 | 21 | 0 | +1.46% |
| Xeon | Native | 1,044 | 1,018 | 26 | 78 | 0 | +3.62% |
| Graviton4 | Shipped | 1,044 | 1,036 | 8 | 24 | 0 | +3.92% |
| Graviton4 | Native | 1,044 | 1,038 | 6 | 18 | 0 | +3.33% |

No encode cell is over 5%. In step 1, the rscodec median was below each rival median in 1,026 shipped and 1,017 native cells on Xeon, and in 1,020 shipped and 1,038 native cells on Graviton4.
Step 2 gave 86 wins, 46 losses, and nine ties. A loss needs each of the eight rscodec medians above each median of one rival.

| Host | Build | Input and level | Cells | Gap | Fastest rival |
| --- | --- | --- | ---: | --- | --- |
| Xeon | Shipped | `webster` 4 KiB, level 9, in gzip and zlib sessions | 2 | +1.33% and +1.46% | sirocco 9 |
| Xeon | Shipped | `ooffice` 64 KiB, level 9, in one call | 3 | +1.06% to +1.22% | zenflate effort 11 |
| Xeon | Shipped | `dickens` 4 KiB, level 6, gzip in one call and zlib in sessions | 2 | +0.93% and +0.95% | sirocco 7 |
| Xeon | Native | `dickens` 4 KiB, level 6, in one call and in sessions | 6 | +3.29% to +3.62% | sirocco 7 |
| Xeon | Native | `mr` 4 KiB, level 9, in one call and in sessions | 6 | +1.94% to +2.49% | sirocco 9 |
| Xeon | Native | `osdb` 1 MiB, level 9, in sessions | 3 | +2.23% to +2.30% | sirocco 9 |
| Xeon | Native | `nci` 512 B, level 9, in one call and in raw and zlib sessions | 5 | +0.43% to +2.14%, one tie | sirocco 6 |
| Xeon | Native | `webster` 4 KiB, level 9, in sessions | 3 | +1.79% to +2.12% | sirocco 9 |
| Xeon | Native | `osdb` 64 KiB, level 9, in sessions | 3 | +1.32% to +1.93% | sirocco 9 |
| Xeon | Native | `webster` 4 KiB, level 6, in sessions | 3 | −0.38% to +0.22%, all ties | sirocco 7 |
| Xeon | Native | `mr` 4 KiB, level 6, raw in one call, and in raw and zlib sessions | 3 | −1.92% to −1.44%, all ties | sirocco 7 |
| Graviton4 | Shipped | `mr` 4 KiB, level 9, in one call and in sessions | 6 | +2.80% to +3.92% | sirocco 9 |
| Graviton4 | Shipped | `webster` 64 KiB, level 9, raw in one call | 1 | +0.74% | sirocco 9 |
| Graviton4 | Shipped | `dickens` 1 MiB, level 9, gzip in one call | 1 | +0.72% | sirocco 9 |
| Graviton4 | Shipped | `mr` 4 KiB, level 6, raw and zlib in one call | 2 | −0.20% and +0.01%, both ties | sirocco 7 |
| Graviton4 | Native | `mr` 4 KiB, level 9, in one call and in sessions | 6 | +2.86% to +3.33% | sirocco 9 |

In step 1 of each build, each of the 44 cells that were over 5% at [`9a697fc`](#deflate-release-comparison-at-9a697fc) took less time than its fastest rival.

| Host | Input and level | Cells | Gap at `9a697fc` | Shipped gap at `19fa367` | Native gap at `19fa367` |
| --- | --- | ---: | --- | --- | --- |
| Xeon | `mozilla` 1 MiB, levels 6 and 9 | 12 | +8.53% to +10.89% | −4.22% to −1.81% | −4.58% to −3.17% |
| Xeon | `mozilla` 64 KiB, level 9 | 4 | +6.89% to +8.02% | −12.73% to −1.80% | −17.18% to −1.74% |
| Xeon | `samba` 64 KiB, level 9 | 3 | +6.66% to +8.55% | −28.43% to −28.18% | −28.20% to −27.23% |
| Graviton4 | `mozilla` 1 MiB, levels 6 and 9 | 12 | +17.53% to +20.95% | −7.00% to −4.07% | −6.71% to −3.34% |
| Graviton4 | `mozilla` 64 KiB, levels 6 and 9 | 10 | +16.82% to +24.27% | −20.83% to −1.47% | −21.00% to −1.03% |
| Graviton4 | `samba` 64 KiB, level 9 | 3 | +12.61% to +14.32% | −32.86% to −31.16% | −33.86% to −33.56% |

The [parser selection](#deflate-compact-index-only-for-three-byte-repeats) gives the cause. These streams now use the wide index.
At level 9 in one call, rscodec writes 23 bytes fewer than sirocco 9 on 64 KiB `samba`, and two bytes fewer on 64 KiB `mozilla`.
So sirocco 9 does not compete in these six cells of each host, and zenflate is the fastest rival that writes no more bytes.
There, sirocco 9 took 1.002 to 1.032 of the rscodec time in step 1.
Step 1 rows: [Xeon shipped](results/c322-deflate-19fa367-xeon-shipped-screen.csv) · [Xeon native](results/c322-deflate-19fa367-xeon-native-screen.csv) · [Graviton4 shipped](results/c322-deflate-19fa367-graviton4-shipped-screen.csv) · [Graviton4 native](results/c322-deflate-19fa367-graviton4-native-screen.csv) · [Scores](results/c322-deflate-19fa367-screen-scores.csv)
Step 2 rows: [Xeon shipped](results/c322-deflate-19fa367-xeon-shipped-near.csv) · [Xeon native](results/c322-deflate-19fa367-xeon-native-near.csv) · [Graviton4 shipped](results/c322-deflate-19fa367-graviton4-shipped-near.csv) · [Graviton4 native](results/c322-deflate-19fa367-graviton4-native-near.csv) · [Scores](results/c322-deflate-19fa367-near-scores.csv)

## DEFLATE Compact Index Only for Three-Byte Repeats

The compact index finds matches of three bytes, and the wide index finds matches of four bytes or more.
At `621b206`, a stream of 8 KiB or more took the compact index when 162 byte values each occurred three times or more in a 4 KiB sample.
Parts of `mozilla` and `samba` pass this rule and have few three-byte matches. There the compact index costs time and saves no bytes.

On December 17, 2026, M1 Pro encoded each chunk of the 64 KiB and 1 MiB rotations at level 6 with each index.
It also counted the positions of the first 4 KiB that repeat the three bytes of an earlier position and have another fourth byte.
The first 4 KiB held 162 or more byte values in 96 of these 259 chunks, and `621b206` gave the compact index to 59 of them.

| Chunks | Files | Positions that repeat three bytes | Bytes with the compact index against the wide index |
| ---: | --- | --- | --- |
| 14 | `mozilla`, `samba` | 0 to 79 | −0.558% to +1.257%, 875 bytes more in total |
| 45 | `ooffice`, `sao`, `x-ray` | 537 to 1,351 | −7.218% to −0.190%, 142,163 bytes fewer in total |

At `19fa367`, such a stream takes the compact index only if 256 positions of the sample repeat three bytes in this way.
The count used a table of 65,536 entries. The encoder uses 4,096 entries, so it can count fewer positions.

M1 Pro then timed the selection of `621b206`, the selection of `19fa367`, and each index alone on 86 raw rotation cells at levels 6 and 9.
The encoders of one binary took turns on each cell, as the decoders did in the [kernel runs](#deflate-kernels-that-read-both-next-entries). libdeflate decoded each stream to its input.
`19fa367` changed the bytes of six cells, to the bytes of the wide index.

| Cell | Bytes against `621b206` | Time against `621b206` |
| --- | --- | ---: |
| `mozilla` 64 KiB, level 6 | +34 (+0.005%) | 0.804 |
| `mozilla` 64 KiB, level 9 | −25 (−0.004%) | 0.795 |
| `mozilla` 1 MiB, level 6 | −399 (−0.025%) | 0.782 |
| `mozilla` 1 MiB, level 9 | −478 (−0.030%) | 0.794 |
| `samba` 64 KiB, level 6 | −510 (−0.151%) | 0.926 |
| `samba` 64 KiB, level 9 | −527 (−0.157%) | 0.971 |

The other 80 cells kept their bytes. Their time ratios were 0.933 to 1.006 with a median of 0.971, so a ratio near 0.97 shows no change.
The wide index alone wrote 1.247% to 4.157% more bytes on the 18 cells of `ooffice`, `sao`, and `x-ray` at 64 KiB and 1 MiB. So the compact index stays for these inputs.
The [encode comparison](#deflate-encode-comparison-at-19fa367) gives the times on Xeon and Graviton4.
[Parser rows](results/c322-deflate-parser-selection-m1.csv) · [Chunk rows](results/c322-deflate-triple-repeats.csv)

## DEFLATE Decode Comparison at `621b206`

On 2026-12-17, Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`) ran the decode cells of the shipped and native builds in two steps with the [driver](#run-the-benchmarks).
Step 1 timed each of the 1,044 decode rotation cells of each host and build at one stack position, in 2 batches.
Step 2 timed each cell whose gap in step 1 was over 1% at eight stack positions, 512 bytes apart.
Each build ran alone on CPU 3 of its own host. Each rscodec row used zero heap after setup.
A cell holds one input at one level in one format, in one call or in sessions. The 5% check compares the means of the eight medians.

| Host | Build | Cells | At most 1% in step 1 | Step 2 | Over 5% | Largest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Xeon | Shipped | 1,044 | 1,032 | 12 | 0 | +2.72% |
| Xeon | Native | 1,044 | 1,028 | 16 | 0 | +3.92% |
| Graviton4 | Shipped | 1,044 | 1,041 | 3 | 0 | +1.73% |
| Graviton4 | Native | 1,044 | 1,043 | 1 | 0 | +0.54% |

No decode cell is over 5%. In step 1, the rscodec median was below each rival median in 1,026 shipped and 1,020 native cells on Xeon, and in 1,038 cells of each build on Graviton4.
Step 2 gave 28 losses and four ties. A loss needs each of the eight rscodec medians above each median of one rival.

| Host | Build | Input and level | Cells | Gap | Fastest rival |
| --- | --- | --- | ---: | --- | --- |
| Xeon | Shipped | `mozilla` 1 MiB, level 1, in one call and in zlib sessions | 4 | +2.62% to +2.72% | sirocco |
| Xeon | Shipped | `mozilla` 64 KiB, level 1, in one call | 3 | +1.12% to +1.48% | sirocco |
| Xeon | Shipped | `x-ray` 512 B, level 9, in one call | 3 | +1.24% to +2.42%, one tie | sirocco |
| Xeon | Shipped | `citm_catalog` 64 KiB, levels 6 and 9, raw in one call | 2 | −0.27% and +0.30%, both ties | libdeflate |
| Xeon | Native | `x-ray` 512 B, level 9, in one call | 3 | +1.94% to +3.92% | sirocco |
| Xeon | Native | `mozilla` 1 MiB, level 1, in one call and in zlib sessions | 4 | +1.31% to +2.73% | sirocco |
| Xeon | Native | `citm_catalog` 64 KiB, level 6, in one call | 3 | +2.09% to +2.64% | libdeflate |
| Xeon | Native | `sao` 512 B, levels 1 and 6, in gzip and zlib sessions | 3 | +1.39% to +1.84% | sirocco |
| Xeon | Native | `mozilla` 64 KiB, level 1, in one call | 3 | +1.06% to +1.57% | sirocco |
| Graviton4 | Shipped | `citm_catalog` 512 B, level 1, gzip and zlib in one call | 2 | +1.27% and +1.73% | libdeflate |
| Graviton4 | Shipped | `x-ray` 512 B, level 6, in zlib sessions | 1 | −1.47%, a tie | sirocco |
| Graviton4 | Native | `citm_catalog` 512 B, level 1, gzip in one call | 1 | +0.54% | libdeflate |

In step 1 of each build, the 25 cells that were over 5% at [`9a697fc`](#deflate-release-comparison-at-9a697fc) were 4.2% or more ahead of their fastest rival. The [kernels](#deflate-kernels-that-read-both-next-entries) give the cause.
At `621b206`, each host also passed 196 tests, 188 tests without `std`, and 11 doctests, and ran the [fuzz target](../fuzz/README.md#raw-deflate) for 600 s.
Step 1 rows: [Xeon shipped](results/c321-deflate-621b206-xeon-shipped-screen.csv) · [Xeon native](results/c321-deflate-621b206-xeon-native-screen.csv) · [Graviton4 shipped](results/c321-deflate-621b206-graviton4-shipped-screen.csv) · [Graviton4 native](results/c321-deflate-621b206-graviton4-native-screen.csv) · [Scores](results/c321-deflate-621b206-screen-scores.csv)
Step 2 rows: [Xeon shipped](results/c321-deflate-621b206-xeon-shipped-near.csv) · [Xeon native](results/c321-deflate-621b206-xeon-native-near.csv) · [Graviton4 shipped](results/c321-deflate-621b206-graviton4-shipped-near.csv) · [Graviton4 native](results/c321-deflate-621b206-graviton4-native-near.csv) · [Scores](results/c321-deflate-621b206-near-scores.csv)

## DEFLATE Kernels That Read Both Next Entries

On December 17, 2026, four development runs compared decoder variants on Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`).
Each run linked the variants, libdeflate, and sirocco into one binary. The decoders took turns on the raw rotation of each cell, on CPU 3.
Each turn had one pass without a timer and three timed passes. A ratio compares the medians of 90 or 120 passes, and a ratio below 1 means less time.
These times decide between variants on one host. They are not the release comparison.

Run 1 compared `main` at `09f2433` with the Rust loop that each kernel replaced.

| Host | Cells | Rust loop against the kernel |
| --- | --- | --- |
| Xeon | `ooffice` at 64 KiB and 1 MiB, levels 6 and 9 | 0.971 to 0.979 |
| Xeon | 1 MiB `dickens` and `x-ray` at level 9, `mr` and `canada` at level 6 | 1.028 to 1.066 |
| Graviton4 | 16 dynamic cells at 64 KiB and 1 MiB | 1.004 to 1.081 |

On these `ooffice` cells the kernel took 1.049 to 1.058 of the time of libdeflate.
On 1 MiB `ooffice` at level 6, each decoder mispredicted 0.11 branches for each decoded byte.
The kernel ran 1.87 branches for each byte, against 1.75 in the Rust loop and 1.62 in libdeflate. It jumped after one or two literals.
On Graviton4, level-1 `reymont` and `canada` took 1.030 to 1.050 of the time of sirocco.
zlib-rs writes these streams with fixed codes, which the Rust loop decoded. 74% to 78% of their matches follow no literal.
An unchanged copy of `main` took 0.996 to 1.011 of `main` on Graviton4. On Xeon it took 0.997 to 1.015 on 35 of 37 cells, and 0.961 and 0.982 on `citm_catalog` at level 1.

Run 2 tested a new block order of each kernel. Each change between literals and matches takes at most one taken branch, and a match has about five fewer instructions.

- On Xeon the new order took 0.936 to 0.998 of `main` on 57 cells, and 0.936 to 0.942 on the `ooffice` cells.
  A copy in 8-byte moves took a median 1.007 of the 16-byte copy, and at most 1.040.
- On Graviton4 a fixed-code form of the kernel took 0.923 to 0.934 of `main` on level-1 `reymont` and `canada`, and 0.897 to 0.992 on 30 level-1 cells.
  The new order took a median 1.005 of the old order on 27 dynamic cells, and at most 1.018.
  Without the four-literal group, ten level-1 cells of 512 B and 4 KiB took 1.023 to 1.347.

Run 3 tested the kernels that `f59be1c` holds. A step consumes an entry before the branch on its kind.
Before that branch, it reads the next literal or length entry and the distance entry. After a wrong prediction, the entry of the right path is there.

| Host | Cells | Against `main` | Against the kernel of run 2 |
| --- | --- | --- | --- |
| Xeon | 57 | 0.787 to 0.994, median 0.907 | 0.801 to 1.000, median 0.944 |
| Xeon | `ooffice` at 64 KiB and 1 MiB, levels 6 and 9 | 0.821 to 0.839 | 0.878 to 0.893 |
| Graviton4 | 57 | 0.874 to 0.998, median 0.937 | 0.918 to 1.019, median 0.960 |

On Graviton4, two copies of this kernel differed by 0.986 to 1.009.
On Xeon, the x86-64 kernel without its skip counter for the four-literal group took 0.832 and 0.854 on `osdb` at level 1, and 0.940 on `twitter`.
1 MiB `citm_catalog`, `sao`, and `mozilla` at level 1 took 1.007 to 1.014. The kernel has no skip counter.

Run 4 compared `f59be1c` with `main` on each file at 64 KiB and 1 MiB at each level, and at 512 B and 4 KiB at levels 1 and 6.
The sessions used input pieces and output windows of 4 KiB, as the session rows of the benches do.

| Host | Mode | Cells | `f59be1c` against `main`, median and range | Over 5% behind a rival: `main`, `f59be1c` | Largest ratio to a rival |
| --- | --- | ---: | --- | --- | --- |
| Xeon | One call | 144 | 0.914, 0.693 to 1.005 | 3, 0 | 1.023: 1 MiB `mozilla`, level 1, sirocco |
| Xeon | Raw sessions | 48 | 0.925, 0.813 to 0.989 | 0, 0 | 0.987 |
| Xeon | gzip sessions | 48 | 0.926, 0.814 to 0.988 | 0, 0 | 0.993 |
| Graviton4 | One call | 144 | 0.951, 0.876 to 1.000 | 1, 0 | 0.984 |
| Graviton4 | Raw sessions | 48 | 0.951, 0.895 to 0.997 | 0, 0 | 0.989 |
| Graviton4 | gzip sessions | 48 | 0.952, 0.894 to 0.997 | 0, 0 | 0.996 |

This harness gave `main` a gap of 3.9% on the gzip session of 64 KiB `citm_catalog` at level 1 on Graviton4, where the release bench gave 9.11%. So it does not replace the release bench for a session cell.
The CRC-32 did not cause that gap. In pieces of 512 B to 64 KiB, the rscrypto CRC-32 of 64 KiB took 0.57 to 0.97 of the time of crc32fast on Xeon and 0.83 to 0.99 on Graviton4.
[Paired rows](results/c321-deflate-kernel-paired.csv) · [Counters](results/c321-deflate-kernel-counters.csv) · [CRC-32 rows](results/c321-crc32-pieces.csv)

The release bench then timed the 66 decode cells that were over 3% on either host at `9a697fc`. It used `f59be1c`, the shipped build, and two stack positions.

| Host | Cells | Over 5% | Over 1% | Largest gap |
| --- | ---: | ---: | ---: | --- |
| Xeon | 66 | 0 | 3 | +2.61%: gzip 1 MiB `mozilla`, level 1, in one call, against sirocco |
| Graviton4 | 66 | 0 | 2 | +1.98%: gzip 512 B `citm_catalog`, level 1, in one call, against libdeflate |

Each of the 25 cells that were over 5% at `9a697fc` took less time than its fastest rival.
The Xeon `ooffice` cells were 10.15% to 13.04% ahead of libdeflate, and 1 MiB `reymont` at level 9 was 9.15% to 9.75% ahead.
The Graviton4 level-1 cells of `reymont` and `canada` were 7.55% to 10.16% ahead of sirocco, and the gzip session of `citm_catalog` was 6.64% ahead.
[Xeon rows](results/c321-deflate-f59be1c-xeon-shipped-near.csv) · [Graviton4 rows](results/c321-deflate-f59be1c-graviton4-shipped-near.csv) · [Scores](results/c321-deflate-f59be1c-near-scores.csv)

## DEFLATE Release Comparison at `9a697fc`

On 2026-12-17, Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`) ran the shipped build in two steps with the [driver](#run-the-benchmarks).
Step 1 timed each of the 2,088 decode and encode rotation cells of each host at one stack position, in 5 batches for each host.
Step 2 timed each cell whose gap in step 1 was over 1% at eight stack positions, 512 bytes apart: 210 cells on Xeon and 104 on Graviton4.
Each batch ran alone on CPU 3 of its own host. The hosts used three Linux images. Each rscodec row used zero heap after setup.
A cell holds one input at one level in one format, in one call or in sessions. The 5% check compares the means of the eight medians.

| Host | Operation | Cells | At most 1% in step 1 | Step 2 | Over 5% | Largest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Xeon | Decode | 1,044 | 873 | 171 | 15 | +6.86% |
| Xeon | Encode | 1,044 | 1,005 | 39 | 19 | +10.89% |
| Graviton4 | Decode | 1,044 | 987 | 57 | 10 | +9.11% |
| Graviton4 | Encode | 1,044 | 997 | 47 | 25 | +24.27% |

The decoder is over 5% in 25 cells. The encoder is over 5% in 44 cells.

| Host | Operation | Input and level | Cells | Gap | Fastest rival |
| --- | --- | --- | ---: | --- | --- |
| Xeon | Decode in one call | `ooffice` 64 KiB, levels 6 and 9 | 6 | +6.27% to +6.86% | libdeflate |
| Xeon | Decode in one call | `ooffice` 1 MiB, levels 6 and 9 | 6 | +5.66% to +6.71% | libdeflate |
| Xeon | Decode in one call | `reymont` 1 MiB, level 9 | 3 | +5.08% to +5.78% | libdeflate |
| Graviton4 | Decode in one call | `reymont` 1 MiB, level 1 | 3 | +6.69% to +7.29% | sirocco |
| Graviton4 | Decode in one call | `canada` 1 MiB, level 1 | 3 | +6.01% to +6.54% | sirocco |
| Graviton4 | Decode in one call | `reymont` and `canada` 64 KiB, level 1 | 3 | +5.04% to +5.34% | sirocco |
| Graviton4 | Decode in gzip sessions | `citm_catalog` 64 KiB, level 1 | 1 | +9.11% | sirocco |
| Xeon | Encode | `mozilla` 1 MiB, levels 6 and 9 | 12 | +8.53% to +10.89% | sirocco 6 and 8 |
| Xeon | Encode | `mozilla` 64 KiB, level 9 | 4 | +6.89% to +8.02% | sirocco 9 |
| Xeon | Encode | `samba` 64 KiB, level 9 | 3 | +6.66% to +8.55% | sirocco 8 |
| Graviton4 | Encode | `mozilla` 1 MiB, levels 6 and 9 | 12 | +17.53% to +20.95% | sirocco 6 and 8 |
| Graviton4 | Encode | `mozilla` 64 KiB, levels 6 and 9 | 10 | +16.82% to +24.27% | sirocco 7 and 9 |
| Graviton4 | Encode | `samba` 64 KiB, level 9 | 3 | +12.61% to +14.32% | sirocco 8 |

On Xeon, raw `ooffice` in one call took 2.5% to 3.6% longer than in the [screen at `23d885f`](#raw-deflate-decode-screen-at-23d885f), and libdeflate kept its time. The x86-64 kernel of dynamic codes is the probable cause. No paired run tested it on `ooffice`.
On Graviton4, level-1 streams have fixed codes, which use the Rust loop. The 1 MiB text cells were 4.8% and 5.3% behind sirocco at `23d885f`, at one position.
The [comparison at `a0461e1`](#deflate-direct-reads-at-a0461e1) did not time `mozilla` or `samba`. The encoder sources are the same as at `a0461e1`.

In step 2, the gap at one position was at most 3.31 points below the gap at eight positions. So a cell at most 1% behind in step 1 stays below 5%.
The 20 runs took 20,977 instance seconds. Eight positions for each cell need 38 batches for each host, each about 10 minutes.
[Step 1 rows of Xeon](results/c311-deflate-9a697fc-xeon-shipped-screen.csv) · [Step 1 rows of Graviton4](results/c311-deflate-9a697fc-graviton4-shipped-screen.csv) · [Step 1 scores](results/c311-deflate-9a697fc-screen-scores.csv)
[Step 2 rows of Xeon](results/c311-deflate-9a697fc-xeon-shipped-near.csv) · [Step 2 rows of Graviton4](results/c311-deflate-9a697fc-graviton4-shipped-near.csv) · [Step 2 scores](results/c311-deflate-9a697fc-near-scores.csv)

## First Batches of the DEFLATE Release Comparison at `e1ee3f4`

On 2026-12-17, Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`) each ran the batches `encode-02` and `decode-02` of the [driver](#run-the-benchmarks) in the shipped build.
Each batch has 1 MiB `dickens`, 512 B `mozilla`, and 4 KiB `mozilla` at levels 1, 6, and 9, in one call and in sessions, for raw DEFLATE, gzip, and zlib.
Each batch ran on CPU 3 at eight stack positions 512 bytes apart. Each rscodec row used zero heap after setup.
A win requires all eight medians to beat every rival median. Overlapping ranges tie. The 5% check compares the means of the eight medians.

| Host | Batch | Cells | Wins | Ties | Losses | Over 5% | Largest gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| Xeon | `encode-02` | 54 | 54 | 0 | 0 | 0 | None |
| Xeon | `decode-02` | 54 | 39 | 12 | 3 | 0 | +1.42%: 4 KiB `mozilla`, level 1, zlib session, against sirocco |
| Graviton4 | `encode-02` | 54 | 51 | 0 | 3 | 0 | +1.62%: 1 MiB `dickens`, level 9, zlib in one call, against sirocco 9 |
| Graviton4 | `decode-02` | 54 | 49 | 2 | 3 | 0 | +3.54%: 1 MiB `dickens`, level 1, raw in one call, against sirocco |

On Graviton4, the six losses are 1 MiB `dickens` in one call, in each format: level 9 for encode and level 1 for decode.
On Xeon, the three losses are level-1 `mozilla` streams of 512 B and 4 KiB in gzip and zlib, at +0.44% to +1.42%.
[Xeon rows](results/c311-deflate-e1ee3f4-xeon-shipped.csv) · [Graviton4 rows](results/c311-deflate-e1ee3f4-graviton4-shipped.csv) · [Scores](results/c311-deflate-e1ee3f4-scores.csv)

The benchmark processes of each batch took 579 s to 591 s, against estimates of 615 s and 620 s.
These batches hold 6 of the 175 inputs of one build. The release comparison needs each batch in both builds on both hosts.

## Raw DEFLATE Decode Screen at `23d885f`

On December 9, 2026 UTC, each host timed raw decode in one call and in sessions for all 58 inputs at levels 1, 6, and 9.
The rows covered rscodec, sirocco, zenflate, zlib-rs, and libdeflate. Libdeflate has no session row.
This development screen used the shipped build on CPU 0 at one stack position, with 10 samples, 0.05 s of warm-up, and 0.2 s of measurement.
The ratio divides the rscodec mean by the lowest rival mean of the case. Each host recorded 1,566 rows in less than 750 seconds.

| Host | Calling mode | Cases | Rscodec faster | More than 5% slower | Geometric mean ratio |
| --- | --- | ---: | ---: | ---: | ---: |
| Graviton4 | One call | 174 | 96 | 12 | 0.964 |
| Graviton4 | Session | 174 | 146 | 3 | 0.956 |
| Xeon 6975P-C | One call | 174 | 76 | 18 | 0.983 |
| Xeon 6975P-C | Session | 174 | 154 | 14 | 0.957 |

On Graviton4, eight of the 15 cases over 5% used 1 MiB chunks. The session on 64 KiB `osdb` at level 6 gave 1.698 and needs a second measurement.
The host has one vCPU, so system work shares the measured core.
On Xeon, 30 of the 32 cases over 5% used level 1, and 27 of those used `mozilla`, `ooffice`, `sao`, `x-ray`, `samba`, `osdb`, or `mr`.
The largest was one-call 1 MiB `mozilla` at 1.136 against sirocco. Zlib-rs writes fixed codes at level 1.
Against the screen at `f9dbd9c`, the Xeon time relative to sirocco rose by a median 2% to 3% at level 1 for 64 KiB and 1 MiB, and by 1% to 2.5% at levels 6 and 9.
On Graviton4 the same comparison fell by 4% to 24% at level 1 and by up to 1.6% at levels 6 and 9.
The four-literal path of `22a4348` is the probable cause on Xeon. A paired comparison of both decoders on that host must confirm it.
Every rscodec row used zero heap after setup. [Graviton4 rows](results/c311-deflate-screen-23d885f-graviton4.csv) · [Xeon rows](results/c311-deflate-screen-23d885f-xeon.csv)

## Test Four Fixed Literals Before Reversing Their Bits

The four-literal path of `22a4348` reversed the bits of four codewords and then tested their range.
x86-64 has no bit-reversal instruction, so each refused group cost a byte swap and three mask stages. Binary input refuses most groups.
The decoder now tests the range on the bits as they arrive and reverses only an accepted group.
A scratch program compared both tests on all 4,294,967,296 words. They agreed on each word and accepted the same 429,981,696.

Each host timed the 116 level-1 cases again with the settings of the screen above. The table compares the two runs, each at one stack position.
The binary inputs are `mozilla`, `ooffice`, `sao`, `x-ray`, `samba`, `osdb`, and `mr`.

| Level-1 cases | Median ratio to the fastest rival | Cases over 5% | Median change against sirocco |
| --- | --- | --- | ---: |
| Xeon, 56 binary cases | 1.045 to 0.980 | 27 to 10 | −4.3% |
| Xeon, 60 other cases | 0.960 to 0.934 | 3 to 1 | −2.7% |
| Graviton4, 56 binary cases | 0.953 to 0.954 | 0 to 0 | 0.0% |
| Graviton4, 60 other cases | 0.947 to 0.944 | 2 to 1 | +0.2% |

The largest remaining Xeon binary gaps were one-call `ooffice` at 1 MiB and 64 KiB with 8.6% and 8.3%, and one-call 1 MiB `mozilla` with 7.0%.
The 64 KiB `twitter` session gave 21.6% on Xeon, and one-call 1 MiB `webster` gave 18.2% on Graviton4. Both need a second measurement.
Each of the 522 rows on each host decoded its chunks. [Xeon rows](results/c311-deflate-fixed-test-xeon.csv) · [Graviton4 rows](results/c311-deflate-fixed-test-graviton4.csv)

A further trial skipped the test after a refusal: one group after the first refusal, and up to fifteen after refusals in a row. It stayed out of the decoder.
On Graviton4, the time relative to sirocco rose by a median 4% to 8% at each chunk size, and the cases over 5% went from one to nine.
On Xeon, binary input at 64 KiB and 1 MiB gained 0.5% to 1.1%, and the 512 B and 4 KiB cases lost 1.8% to 6.3%.
[Xeon rows of the trial](results/c311-deflate-fixed-wait-xeon.csv) · [Graviton4 rows of the trial](results/c311-deflate-fixed-wait-graviton4.csv)

## Counters of the DEFLATE Main Loop at `3a13ebc`

On December 11, 2026, each host ran `deflate --once` on six one-call cells, with rscodec, sirocco, and libdeflate on CPU 0.
The counters of 0 rounds were subtracted from those of 300 to 600 rounds, so the setup and the check drop out. Each value is for one decoded byte.

| Host | Cell | Cycles: rscodec, sirocco, libdeflate | Instructions: rscodec, sirocco, libdeflate | IPC: rscodec, sirocco |
| --- | --- | --- | --- | --- |
| Graviton4 | `dickens` 1 MiB, level 9 | 2.979, 2.877, 3.034 | 9.35, 10.59, 8.80 | 3.14, 3.68 |
| Graviton4 | `reymont` 1 MiB, level 6 | 2.190, 2.090, 2.206 | 6.93, 7.80, 6.48 | 3.17, 3.73 |
| Graviton4 | `mozilla` 1 MiB, level 1 | 4.628, 4.767, 4.870 | 10.26, 9.87, 9.67 | 2.22, 2.07 |
| Xeon 6975P-C | `dickens` 1 MiB, level 9 | 4.090, 4.024, 3.887 | 11.48, 13.03, 10.38 | 2.81, 3.24 |
| Xeon 6975P-C | `mozilla` 1 MiB, level 1 | 6.106, 5.698, 5.769 | 13.33, 12.35, 11.85 | 2.18, 2.17 |
| Xeon 6975P-C | `ooffice` 1 MiB, level 1 | 7.278, 6.837, 6.828 | 13.66, 14.61, 12.49 | 1.88, 2.14 |

On level-6 and level-9 text, rscodec retires fewer instructions than sirocco on both hosts and still uses more cycles.
On Graviton4 `dickens`, rscodec had 0.076 more backend stall cycles per byte than sirocco, of a 0.102 difference. The guests have no precise sampling.
On Xeon level-1 binary input, rscodec mispredicted 0.020 to 0.025 more branches per byte than both rivals. [All 36 rows](results/c311-deflate-loop-counters.csv)

Two trials ran against a frozen copy of `3a13ebc` in one binary, with 100 alternating rounds for each cell. Neither stayed in the decoder.

- A copy of 8-byte words for distances of 16 or more, as sirocco copies, in place of 16-byte pairs.
  On the six level-6 and level-9 1 MiB targets it took 0.980 to 1.004 of the time on Graviton4 and 0.983 to 1.001 on Xeon.
  On Xeon, level-1 `webster` at 1 MiB took 1.032 and the 512 B controls up to 1.016. [Paired rows](results/c311-deflate-copy-paired.csv)
- Two forms of the four-literal group on 49 cells, mostly level 1. Without the group in the x86-64 loop, Xeon `mozilla`, `ooffice`, and `sao` took 0.964 to 0.983.
  The same form took 1.17 to 1.40 on `osdb` and a median 1.09 on text at 512 B and 4 KiB.
  A group selected without a branch took a median 1.04 to 1.06 on binary input on both hosts, and up to 1.17. [Paired rows](results/c311-deflate-group-paired.csv)

The first form changes no code on Graviton4. There, all 49 of its cells took 0.994 to 1.011 of the time of the frozen copy, which bounds the noise of the pairing.

A development screen then timed 18 open cells at the eight stack positions of qualification, with `deflate --once` and 80 rounds for each run.
At each position, the decoders ran in turn as separate processes of one binary. It is not the release comparison, which uses Criterion.

| Host | Cells | Wins | Ties | Losses | Over 5% |
| --- | ---: | ---: | ---: | ---: | --- |
| Graviton4 | 18 | 3 | 4 | 11 | One call at 1 MiB: `reymont` level 6 at 1.064, `canada` level 6 at 1.062, and `dickens` level 9 at 1.057, each against sirocco |
| Xeon 6975P-C | 18 | 2 | 2 | 14 | Level 1 at 64 KiB and 1 MiB: `mozilla` 1.054 to 1.060, `ooffice` 1.059 to 1.060, `sao` 1.054 to 1.056. `x-ray` level 9 at 1.057 to 1.058 |

The Graviton4 gaps were larger than the cycle counts above gave: 5.7% against 3.5% on `dickens`. [All 1,104 runs](results/c311-deflate-screen8.csv)

## AArch64 Kernel of the DEFLATE Main Loop

At `8b31609`, an assembly kernel decodes each dynamic-code block on AArch64. It keeps the steps and the refill points of the Rust loop.
Graviton4 ran it against the Rust loop of `3a13ebc` in one binary, with 100 alternating rounds for each of 13 cells. A ratio below 1 means less time.

| Cells | Kernel against the Rust loop |
| --- | --- |
| One call at 1 MiB, levels 6 and 9: `dickens`, `reymont`, `canada`, `mr`, `x-ray` | 0.935 to 0.958 |
| `x-ray` at 64 KiB, level 9, and `dickens` at 4 KiB, level 6 | 0.943 and 0.975 |
| Five controls at 512 B, 64 KiB, and 1 MiB: sessions and binary input | 0.985 to 0.999 |

A form with an unscaled register offset for each table read gave the same times, so the kernel keeps the scaled form.
On M1 Pro, nine of these cells took 0.997 to 1.027 of the time of the Rust loop. Only the bench hosts decide this kernel. [Paired rows](results/c311-deflate-kernel-paired.csv)

The screen of the 18 open cells then ran again on Graviton4 at `33add72`, with the same method.
It recorded 9 wins, 6 ties, and 3 losses, and no cell over 5%. Before the kernel it recorded 3 wins, 4 ties, and 11 losses.
One call at 1 MiB against sirocco: `dickens` level 9 at 0.994, `reymont` level 6 at 0.997, and `canada` level 6 at 0.987.
The losses were `sao` at level 1, at 1.007 and 1.015, and the `sao` session at 512 B, level 9, at 1.009.
One of the eight `x-ray` level-9 runs at 1 MiB took 5.2 ms against about 3.7 ms for the others, so its mean ratio of 1.035 is a tie. [All 552 runs](results/c311-deflate-screen8-kernel.csv)

## Xeon Level 1 without the Four-Literal Group

Xeon then counted the level-1 cells of `3a13ebc` without the four-literal group in the x86-64 main loop, with the method of the counters above.
The rscodec mispredictions per byte fell to those of the rivals: 0.0092 against 0.0345 on 1 MiB `mozilla`. rscodec then retired fewer instructions than sirocco.
It still used 2.1% to 4.1% more cycles than the fastest rival at a lower IPC: 1.84 against 2.17 on `mozilla`. That is the pattern that the AArch64 kernel removed on Graviton4.
On level-9 `x-ray` at 1 MiB, rscodec used 4.1% more cycles than libdeflate and retired 8.4% more instructions. [All 21 rows](results/c311-deflate-loop-counters-nogroup-xeon.csv)


## x86-64 Kernel of the DEFLATE Main Loop

At `126784a`, a CPU with BMI2 and SSSE3 decodes each dynamic-code block with an assembly kernel. It has the steps of the AArch64 kernel.
Xeon ran a version of the kernel that also had a fixed-code form, against the Rust loop of `3a13ebc`, with the paired method above. `126784a` keeps its dynamic form.

| Cells | Kernel against the Rust loop |
| --- | --- |
| Dynamic codes at 1 MiB and 64 KiB: `x-ray` level 9, `dickens` level 9, `reymont`, `mr`, and `canada` level 6 | 0.942 to 0.966 |
| Fixed codes on binary input: `mozilla`, `ooffice`, and `sao` at level 1 | 0.991 to 1.012 |
| Fixed codes on text, 512 B cuts, and sessions | 0.982 to 1.012 |

Against the screen at eight positions, the two `x-ray` cells project to 0.999 and 1.005 of libdeflate. The level-1 binary cells project to 1.049 to 1.073.
The fixed-code form gained nothing, so fixed-code blocks keep the Rust loop. [Paired rows](results/c311-deflate-x86-kernel-paired.csv)

## Skip of the Four-Literal Group on Binary Input

At `13d59c3`, the x86-64 kernel also decodes fixed-code blocks. A group that fails because its first codeword starts with 11, a literal from 144, skips the group for the next 128 literal pairs of the block.
Binary input refuses most groups, and text accepts most of them. Only the first byte is a reliable signal: after a 7-bit length code, the later bytes are not at codeword boundaries.
Xeon compared four forms with the Rust fixed loop of `3a13ebc` on 47 level-1 cells, paired as above. The last column projects each form against the level-1 screen of `70fb79c`.

| Signal, skip | Binary at 64 KiB and 1 MiB, median and worst | Text at 64 KiB and 1 MiB, median | Text at 512 B and 4 KiB, median | Cells over 5% |
| --- | --- | --- | --- | ---: |
| Rust loop, no skip | — | — | — | 10 of 47 |
| Any byte, 8 | 0.990, 1.112 | 1.011 | 1.026 | 6 |
| Any byte, 32 | 0.969, 1.153 | 0.994 | 1.047 | 1 |
| First byte, 32 | 0.982, 1.150 | 0.961 | 0.991 | 4 |
| First byte, 128 | 0.967, 1.166 | 0.960 | 0.994 | 0 |

The worst binary cells are `osdb`, which gave up its lead: its projected ratio went from 0.86 to 0.89 to about 1.00. With the first byte and 128, `mozilla`, `ooffice`, and `sao` at 64 KiB and 1 MiB took 0.963 to 0.968. [All rows](results/c311-deflate-group-skip-paired.csv)

The screen of the 18 open cells then ran on Xeon at `13d59c3`, with both kernels and the method above.
It recorded 5 wins, 4 ties, and 9 losses, and no cell over 5%. Before the kernels it recorded 2 wins, 2 ties, and 14 losses, with 8 cells over 5%.
The closest cells were level-1 `ooffice` against libdeflate, at 1.048 for 1 MiB and 1.045 for 64 KiB. [All 552 runs](results/c311-deflate-screen8-kernels-xeon.csv)
## DEFLATE Buffer Alignment

The DEFLATE benchmarks align caller inputs, outputs, and retained history to 64 bytes.
Each file has one aligned copy. The repeated and rotating inputs borrow slices of that copy.
The four chunk sizes are multiples of 64, so every rotating chunk starts at the same alignment.
The harness also aligns the compressed inputs and the buffers for each session before timing.
A codec that allocates its own output retains control of that allocation.

## Small DEFLATE Streams on Linux

The shipped build at `8365be2` decoded three level-6 rotations with 64-byte-aligned caller buffers.
One call and sessions ran at eight stack positions for raw DEFLATE, gzip, and zlib.
The 102 decoder rows per host verified each output. Each rscodec row allocated zero bytes after setup.

Xeon took 231.42 seconds and Graviton4 took 226.60 seconds for 816 timing rows each.
A win requires all eight rscodec medians to beat all eight medians of the fastest rival. Percentages compare their means. [All 1,632 timing and heap rows](results/c311-deflate-small-linux.csv)

| Host | Cases | Wins | Ties | Losses | More than 5% slower |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | 18 | 2 | 1 | 15 | 7 |
| Graviton4 | 18 | 6 | 0 | 12 | 0 |

The table gives raw DEFLATE. A positive value means that rscodec took longer than the fastest rival.

| Rotating input | Xeon one call | Xeon session | Graviton4 one call | Graviton4 session |
| --- | ---: | ---: | ---: | ---: |
| 512 B `dickens` | −2.27% | +5.95% | −6.26% | +3.15% |
| 512 B `ooffice` | +4.72% | +9.25% | −1.33% | +1.63% |
| 4 KiB `mr` | +2.29% | +2.04% | +2.70% | +2.53% |

All nine sessions lost on each host. The largest gap was the Xeon zlib session on 512 B `ooffice`, 10.39% behind sirocco.
On Graviton4, each one-call 512 B case won in all three formats.
The largest gap there was the zlib session on `dickens`, 3.99% behind sirocco.

## DEFLATE Prefix Table Width on Short Streams

A 512-byte stream gets more output space in a session than in one call. The decoder uses spare output space to decide when to expand a prefix table.
On 2,048 level-6 `dickens` streams, all sessions expanded a table. On `ooffice`, 1,961 did. Neither file needed an expansion with an exact output buffer.

Two trials required 512 remaining compressed bytes before expanding the table. The second also let the main loop use the smaller table directly.
Both matched every byte, status, and byte count across 131,502 calls on M1 Pro. These included 5,976 completed streams and 1,080 truncated streams.

Both hosts timed six level-6 rotations in one call and in sessions, at eight stack positions. All decoder rows verified their output.
The production benchmark used its format-aware adapter. The trials used raw DEFLATE adapters with the same caller buffers.
Every rscodec variant used zero heap after setup. Xeon took 217.07 seconds and Graviton4 took 214.39 seconds. [All 1,536 timing and heap rows](results/c311-deflate-table-width-linux.csv)

| Host | Table rule | Wins | Ties | Losses | More than 5% slower |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | Production | 5 | 0 | 7 | 2 |
| Xeon 6975P-C | Delay expansion | 5 | 0 | 7 | 1 |
| Xeon 6975P-C | Delay expansion and use the smaller table in the main loop | 5 | 0 | 7 | 1 |
| Graviton4 | Production | 4 | 0 | 8 | 0 |
| Graviton4 | Delay expansion | 3 | 2 | 7 | 0 |
| Graviton4 | Delay expansion and use the smaller table in the main loop | 5 | 1 | 6 | 0 |

On Xeon, delaying expansion cut the 512 B `dickens` session gap from 5.98% to 3.67%. The `ooffice` gap fell from 9.15% to 8.07%.
With the smaller table in the main loop, the two gaps were 4.39% and 8.40%.
On Graviton4, that loop turned both 512 B session losses into wins. The 64 KiB `mr` session changed from a win to a tie.

## Building DEFLATE Tables on Xeon

For 2,048 level-6 `ooffice` streams of 512 bytes, 1,961 dynamic blocks supplied 5,883 prefix alphabets.
Building those tables in isolation took 1,054 ns per stream. The full decoder took 3,000 ns per stream in a separate run.
On `dickens`, the corresponding times were 533 ns and 2,111 ns. The 64 KiB `mr` rotation used 1,399 ns and 61,659 ns.
[Table timings and block counts](results/c311-deflate-header-build-xeon.csv)

One trial counted the occupied prefix space in a single sum. A second also sized its symbol list separately for each alphabet.
Both reproduced every table entry on the four rotations. They also matched 1,164 valid and 2,314 refused generated alphabets.

In eight-position session timing on 512 B `ooffice`, the production raw adapter trailed sirocco by 9.18%.
The two trials trailed by 9.32% and 8.93%. All three used the same raw adapter and allocated zero bytes after setup.
The format-aware production adapter trailed by 8.55%. [All 416 timing and heap rows](results/c311-deflate-header-times-xeon.csv)

## Nonzero DEFLATE Code Lengths

On Xeon, 60,328 of 64,595 eight-byte groups in the 512 B `ooffice` literal and length alphabets held both zero and nonzero lengths.
A trial found the nonzero lengths with a bit mask and visited only their symbols.
It also filled four table entries together and used the smaller literal table directly on short streams.

| 512 B `ooffice` on Xeon | Table construction per stream | Session time against sirocco |
| --- | ---: | ---: |
| Production raw adapter | 1,059 ns | +9.62% |
| Four entries and the smaller table | 1,009 ns | +6.12% |
| Both changes with the code-length mask | 702 ns | −5.24% |

Each builder reproduced every table entry on four rotations. Each also matched 1,164 valid and 2,314 refused generated alphabets.
The mask won seven of eight raw cases across all eight stack positions.
One-call 64 KiB `mr` took 1.70% longer than libdeflate. The production decoder and both trials allocated zero bytes after setup.

The branch now visits nonzero lengths with the mask. On Linux x86-64, all 1,164 valid and 2,314 malformed alphabets matched the previous builder.
All 256 eight-byte masks at each of eight prefix lengths produced identical tables.
Both decoders matched across 131,502 calls. Independent zlib verified the 4,896 source streams and their exact boundaries.
[Table construction](results/c311-deflate-code-length-build-xeon.csv) · [All 416 timing and heap rows](results/c311-deflate-code-length-times-xeon.csv)

An earlier run isolated the cost of putting each code in bit-reversed order.
A byte lookup reduced the 512 B `ooffice` session gap from 9.35% to 7.48%. Placing four codes together reduced it to 6.94%.
The production raw adapter and both trials used the same streams and eight positions.
[Earlier table construction](results/c311-deflate-code-order-build-xeon.csv) · [Earlier 416 timing and heap rows](results/c311-deflate-code-order-times-xeon.csv)

## Raw DEFLATE, Gzip, And Zlib With The Smaller Table

The decoder used the code-length mask and the smaller prefix table through all three public format adapters.
Each host tested five level-6 inputs in one call and in sessions at eight stack positions.
The 512 B inputs were `dickens` and `ooffice`. The 4 KiB input was `mr`. The 64 KiB controls were `dickens` and `mr`.

| Host | Wins | Ties | Losses | Largest gap to the fastest rival |
| --- | ---: | ---: | ---: | --- |
| Xeon | 17 | 7 | 6 | +1.88%, one-call gzip on 64 KiB `mr`, against libdeflate |
| Graviton4 | 18 | 0 | 12 | +3.82%, one-call raw DEFLATE on 64 KiB `dickens`, against sirocco |

A win requires all eight rscodec medians to beat every rival at every position. The gap compares the means of the eight medians.
Each rscodec row used zero heap after setup. On each host, all 7,056 traces reproduced the production status, counts, error offsets, and output.
They included 1,080 truncated traces and 131,502 calls in total. [Xeon measurements](results/c311-deflate-combined-xeon.csv) · [Graviton4 measurements](results/c311-deflate-combined-graviton4.csv)

## Raw DEFLATE Across The Full Corpus

Each host measured all 58 input and chunk-size pairs at levels 1, 6, and 9. Each pair ran in one call and in sessions.
This development screen used the shipped build at one stack position. A win here requires the full 95% interval of the mean to beat every rival's interval.

| Host | Cases | Wins | Ties | Losses | More than 5% slower | Largest gap |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Xeon 6975P-C | 348 | 219 | 19 | 110 | 1 | +15.30% |
| Graviton4 | 348 | 128 | 37 | 183 | 52 | +29.04% |

Both largest gaps were against libdeflate on one-call 512 B `citm_catalog` at level 1.
On Graviton4, 27 one-call cases at 64 KiB and 1 MiB also exceeded 5%. All sessions at those sizes stayed within 5%.
Every rscodec row used zero heap after setup. Each host recorded 2,108 rows, including ten pairs that isolated the code-length mask.
The release comparison requires eight stack positions for each build. [Xeon timings](results/c311-deflate-corpus-xeon.csv) · [Graviton4 timings](results/c311-deflate-corpus-graviton4.csv)

## Large DEFLATE Matches On Graviton4

For level-6 `reymont`, two 1 MiB chunks rotated through 1,024 decodes. Each decoder finished each stream in one public call.
In sirocco 0.4.1, changing the end-of-input flag from true to false changed retired instructions by +0.007% and cycles by −0.056%.
Decoder `2cd9175` retired 10.80% fewer instructions than sirocco with the flag set and used 5.62% more cycles.
[Instruction and cycle counts](results/c311-deflate-complete-input-graviton4.csv)

Of 224,770 matches in the two streams, 208,943 had a distance of at least 48 bytes.
One trial copied 48 bytes at once for those matches. The existing loop uses three 16-byte copies.
The trial retired 1.29% fewer instructions and used 1.55% more cycles. The decoder keeps the existing loop.
Both versions agreed on 2,340 output checks from 156 streams near copy boundaries. They also agreed on all 131,502 calls in 7,056 streaming traces.
[Matched copy measurements](results/c311-deflate-disjoint-copy-graviton4.csv)

## Four Fixed Literals In Short DEFLATE Streams

RFC 1951 assigns eight-bit codes 48 through 191 to literal bytes 0 through 143.
After two consecutive literals start a run, the decoder checks whether four codes from the second literal have that width.
A match, an end code, or a nine-bit literal takes the existing symbol path.

One M1 Pro run compared the previous decoder with three ways to enter the four-literal path.
Each executable decoded one rotation in one call per chunk. zlib-rs 0.6.8 supplied the streams.
Libdeflate 1.26.1 and rscodec both reproduced every source chunk. Eight input and output splits also reproduced all 2,624 streams.

| Input | Chunk | Level | Chunks | Previous cycles | Final cycles | Libdeflate cycles in final run |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| citm_catalog | 512 B | 1 | 2,048 | 2,520,738 | 2,096,144 | 2,297,612 |
| ooffice | 512 B | 1 | 256 | 875,316 | 860,285 | 952,405 |
| dickens | 512 B | 6 | 256 | 1,574,416 | 1,595,431 | 2,387,198 |
| mr | 4 KiB | 6 | 64 | 1,178,682 | 1,188,902 | 1,406,200 |

The compiler selects the fixed or dynamic loop at block entry. Testing each first literal used 959,235 cycles on the mixed office streams.
Waiting for a second literal reduced that cost. The dynamic controls used 1.33% and 0.87% more cycles than the previous decoder.
A Codex process was active during the previous `citm_catalog` run. The other runs reported no competing process.
These single-position Mac measurements leave the Xeon and Graviton4 release gates open. [Raw counts and elapsed times](results/c311-deflate-fixed-literals-m1.csv)

### Decode the Same Payload Through All Three Formats

The current decoder at `22a4348` decoded sixteen 64 KiB `mr` chunks in one call per stream on the M1 Pro.
Zlib-rs level 6 produced identical DEFLATE payloads in all three formats. Each decoder reproduced all 1,048,576 source bytes per rotation.

| Format | Compressed bytes | rscodec (ms) | Fastest rival (ms) | Difference in time |
| --- | ---: | ---: | ---: | ---: |
| Raw DEFLATE | 349,491 | 1.106 | sirocco · 1.038 | +6.48% |
| gzip | 349,779 | 1.075 | sirocco · 1.018 | +5.59% |
| zlib | 349,587 | 0.967 | sirocco · 0.960 | +0.76% |

Each format used one rotation at one stack position. Six decoders supported gzip. Seven supported raw DEFLATE and zlib.
Libdeflate was the fastest rival on this input in the earlier Xeon comparison. Sirocco led on Graviton4 and in these three Mac comparisons.
Raw DEFLATE and gzip both exceeded 5% in this Mac comparison. [All decoder sizes, times, and counters](results/c311-deflate-wrapper-rivals-m1.csv)


## Fixed DEFLATE Codes Across Eight Positions

All 2,048 level-1 `citm_catalog` streams at 512 B started with fixed Huffman codes. The two decoder trials kept the literal table at its original width.
One also selected a separate fixed-code loop at the start of each block. Both matched the earlier decoder on 131,502 calls per host.

| Host | Largest mean gap, previous decoder | Smaller tables | Separate fixed-code loop |
| --- | ---: | ---: | ---: |
| Xeon 6975P-C | +16.08% | +15.38% | +14.58% |
| Graviton4 | +25.75% | +26.55% | +29.79% |

Each largest gap was the one-call decode of 512 B `citm_catalog` against libdeflate.
Across 16 focused cases, the fixed-code loop exceeded 5% on three Xeon cases and eight Graviton4 cases. The previous decoder had the same counts.
All three rscodec variants allocated zero bytes after setup.
[576 Xeon timing rows](results/c311-deflate-fixed-xeon.csv) · [576 Graviton4 timing rows](results/c311-deflate-fixed-graviton4.csv) · [Separate hardware-counter measurements](results/c311-deflate-fixed-counters.csv)

## Short DEFLATE Streams After The Main Loop

Input and output space decrease within a decode call. Once the two fast loops exhaust their room, the checked loop can finish the call.
The `once` trial made this change. A second trial, `rscodec` in the CSV, also used a separate copy for distance one.

| Host | One-call 512 B `citm_catalog` against libdeflate | `once` | With distance-one copy |
| --- | ---: | ---: | ---: |
| Xeon 6975P-C | +14.56% | +6.11% | +7.45% |
| Graviton4 | +26.46% | +15.44% | +18.79% |

Each value compares the means of eight stack-position medians. For `once`, two of 16 Xeon cases and five of 16 Graviton4 cases exceeded 5%.
The previous decoder had two and nine. Both trials matched 131,502 reference calls per host, including 1,080 truncated traces. All rscodec rows used zero heap.
[576 Xeon timing rows](results/c311-deflate-tail-xeon.csv) · [576 Graviton4 timing rows](results/c311-deflate-tail-graviton4.csv)

In 32 level-1 `citm_catalog` chunks, 602 of 794 matches at distances of at least 16 bytes needed at most 16 bytes.
A one-position comparison tested smaller copies in the two fast loops. The table gives mean time against libdeflate for the 512 B input.

| Host | Previous 48-byte copy | One 16-byte copy for short matches | Separate 8-byte and 16-byte copies |
| --- | ---: | ---: | ---: |
| Xeon 6975P-C | +4.92% | +6.79% | +7.85% |
| Graviton4 | +15.10% | +13.09% | +13.71% |

Both variants reproduced the same 131,502 reference calls on each host. Each rscodec row used zero heap after setup.
[Five Xeon rows](results/c311-deflate-copy-xeon.csv) · [Five Graviton4 rows](results/c311-deflate-copy-graviton4.csv)

## Small Dynamic DEFLATE Blocks

All 2,048 chunks of the 512 B `dickens` rotation used a dynamic block at zlib-rs level 6.
Of 543,845 literal and length code lengths, 348,624 belonged to aligned groups of eight zeros.
The table builder now skips consecutive zeros and groups symbols by length in one backward scan.

The M1 Pro screen used the one-call rotation adapters at one stack position. Each adapter checked every decoded chunk against its source.
Each Criterion row used ten samples, 0.05 s of warm-up, 0.2 s of measurement, and 1,000 resamples.
The bounds give the 95% confidence interval for the median. Heap counts cover one decode after workspace setup. [All seven rows](results/c311-deflate-dickens-m1.csv)

| Decoder | Median (ns) | Lower (ns) | Upper (ns) | Allocations | Peak heap bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| rscodec | 1,957 | 1,954 | 2,052 | 0 | 0 |
| sirocco | 2,128 | 2,124 | 2,143 | 0 | 0 |
| libdeflate | 2,818 | 2,809 | 2,897 | 0 | 0 |
| zenflate | 3,062 | 3,059 | 3,169 | 0 | 0 |
| zlib-rs | 3,577 | 3,559 | 3,645 | 0 | 0 |
| zune-inflate | 4,314 | 4,301 | 4,375 | 1 | 37,000 |
| miniz_oxide | 4,656 | 4,617 | 4,773 | 0 | 0 |

In a separate paired run, the mean fell from 2,241 ns at `00c1f34` to 1,948 ns with the new builder.
Each decoder made 16,384 calls over the same rotation. Skipping zeros alone took 2,150 ns in the earlier prototype run.

| Level-6 input | Size | Chunks | Change in M1 Pro instructions per call |
| --- | ---: | ---: | ---: |
| `dickens` | 512 B | 2,048 | −20.10% |
| `mozilla` | 512 B | 2,048 | −20.23% |
| `citm_catalog` | 512 B | 2,048 | −11.81% |
| `sao` | 512 B | 2,048 | −0.06% |
| `mr` | 4 KiB | 256 | −7.30% |
| `mozilla` | 64 KiB | 16 | −1.78% |

The eight-position comparisons on Linux Xeon and Graviton4 remain open.

## Reading Dynamic DEFLATE Headers

All 256 chunks of the 4 KiB `mr` rotation used dynamic headers at zlib-rs level 6.
Of 41,646 entries in those headers, 39,044 gave one code length.
The decoder now reads each complete entry from the buffered bits. It refills only when fewer than 14 bits remain.

Compared with `a98a214`, the change cut M1 Pro instructions per one-call decode by 5.97% on 4 KiB `mr`.
It also cut instructions by 8.41% on 512 B `dickens`, 6.34% on 512 B `citm_catalog`, and 1.11% on 64 KiB `mozilla`.
On 512 B `sao`, only three of 2,048 streams used dynamic headers. Instructions fell by 0.53%.

The one-call screen on 4 KiB `mr` rotated the decoder order over four batches of 2,048 calls each.
The output buffer had 64 spare bytes. Each decoder checked all 256 chunks against the original bytes before timing.

| One-Call Decoder | Mean (ns) | Fastest Batch (ns) | Slowest Batch (ns) |
| --- | ---: | ---: | ---: |
| rscodec at `a98a214` | 6,661.2 | 6,279 | 7,702 |
| rscodec with buffered header reads | 6,363.8 | 6,202 | 6,776 |
| sirocco | 6,348.7 | 6,293 | 6,458 |
| libdeflate | 6,936.2 | 6,914 | 6,973 |

The session screen used the same 256 chunks and gave each call up to 4 KiB of new output.
At one M1 Pro stack position, rscodec had the lowest median of five decoders at 6,270.60 ns. The next decoder, sirocco, took 6,344.54 ns.
The session screen used the Criterion settings from the 512 B screen above.
Both rscodec operations allocated zero bytes after setup. [Session medians, confidence intervals, and allocations](results/c311-deflate-mr-session-m1.csv)

## Direct Copy Of Stored Brotli Streams

A single `decode_at` call can validate a complete stored meta-block, copy the payload, and consume the empty final header.
For a compressed block with one literal tree, the table entry supplies the shift count directly.

The shipped build ran eight input cases in one call and in sessions at eight stack positions on Xeon.
The table compares mean time with the fastest of `burli` and `mbrotli`. A negative value means less time.

| One-call input | Previous decoder | Direct copy alone | Direct copy and literal shift |
| --- | ---: | ---: | ---: |
| 512 B `sao`, quality 0 | +8.21% | −39.30% | −39.24% |
| 512 B `sao`, quality 2 | +6.72% | −40.14% | −40.09% |
| 1 MiB `mozilla`, quality 2 | +4.07% | +3.96% | +0.30% |

The combined changes won 13 of the 16 focused cases. Three ranges overlapped. The largest mean gap was 1.83%.
All rscodec rows used zero heap after setup. Each trial matched 37,914 calls across 45 published vectors and 6,570 calls on stored-stream boundaries.
[All 640 timing rows](results/c306-brotli-direct-xeon.csv)

The same combined decoder won all 16 focused Graviton4 cases. The two stored one-call inputs took 45.24% and 45.29% less time than `burli`.
The closest case was one-call 1 MiB `x-ray` at quality 11, 0.73% faster than `mbrotli`. All rscodec rows used zero heap after setup.
The 18 Brotli tests passed with and without `std`. The decoder matched the 37,914 fragmented calls and all 6,570 stored-stream boundary checks.
[All 512 Graviton4 timing rows](results/c306-brotli-direct-graviton4.csv)

## Native Xeon Brotli Decode Of Short JSON Chunks

On one native Xeon stack position, the corrected decoder took 3,155.88 ns per 512 B `citm_catalog` chunk at quality 2.
The fastest rival, `burli`, took 3,006.86 ns. The difference between medians was 4.96%.
Each decoder reproduced all 2,048 chunks. The rscodec row allocated zero bytes. The release result requires eight stack positions.
[All three timing and heap rows](results/c306-brotli-citm-native-xeon.csv)

In a separate native profile, the command-table builder accounted for 4,253 samples and 57.30% of sampled cycles.
The decoder retired 62,707 instructions per call against 52,807 for `burli`. Each trace rotated the same inputs through 2,097,152 calls.

Selecting the root width at the call site increased instructions by 6.13% and cycles by 5.31% against the existing builder.
A compile-time width reduced instructions by 2.16% and increased cycles by 5.88%. The measured prefix builder functions grew from 11,132 to 23,246 bytes.
Both trials reproduced 37,914 progress reports and all output bytes on 45 Google vectors. Those vectors exercised 28 eight-bit and 32 ten-bit command tables.
A third trial checked the bounds once per subtable. It retired 1.56% more instructions and used 6.02% more cycles.
It reproduced 440 complete tables, including the untouched arena entries. All 153,560 symbol lookups matched the expected canonical codes.
These three trials stopped. [Hardware counters for each decoder and trial](results/c306-brotli-citm-native-counters-xeon.csv)

All 2,048 chunks used one command table with an eight-bit root. The first 448 symbols used nine bits. The next 256 used eleven.
This gives 224 subtables with two entries and 32 with eight. The decoder writes 960 entries per command table, including its root.

At `13d4870`, all 2,048 quality-2 `mr` chunks at 512 B built the same command table as `citm_catalog`.
Of 2,048 `mozilla` chunks, 1,242 used the direct stored copy and 806 built that table. All 2,048 `sao` chunks used the direct copy.
The production decoder and the build that counted each path both reproduced all 8,192 inputs.
[Decoder paths for four short rotations](results/c306-brotli-short-structure-xeon.csv)

On M1 Pro, the decoder and a build that counted symbol runs reproduced the same 8,192 inputs with equal progress.
The reader recorded eleven runs of consecutive symbols for each of the 4,902 command tables.
In each table, 251 of 256 subtables fit entirely within one recorded run. These subtables held 676 of the 704 command symbols.
The other five subtables crossed a run boundary.

## Brotli Command Subtables on Xeon

The decoder writes a complete command subtable directly when one run of consecutive symbols covers it. The remaining entries use the existing replication step.
The native Xeon 6975P-C compared the builder with its parent at `47e8e21`, `mbrotli`, and `burli` at eight stack positions.
Both rscodec libraries used `-C target-cpu=native`, optimization level 3, overflow checks, and 16 code generation units.
Times below are the means of eight medians for one-call decode at quality 2 and window 22.

| Rotating 512 B input | Parent (ns) | New builder (ns) | Fastest rival, `burli` (ns) | Time saved against parent |
| --- | ---: | ---: | ---: | ---: |
| `citm_catalog` | 3,274.78 | 2,235.32 | 3,052.67 | 31.74% |
| `mr` | 4,396.57 | 3,334.49 | 4,326.29 | 24.16% |
| `mozilla` | 1,467.71 | 1,059.99 | 1,427.24 | 27.78% |

Across 12 rotating cases, the parent won six, tied one, and lost five. The new builder won eleven and tied one.
The tie was the 1 MiB quality-2 `mozilla` session. Its mean took 0.42% longer than `mbrotli`.
The 512 B `dickens` controls took 0.43–0.56% longer than the parent. The stored `sao` controls took 0.01–0.33% longer.
Each rscodec row recorded zero heap allocations after setup. Criterion took ten samples per row with a 50 ms warm-up and a 200 ms measurement target. [All 424 timing and heap rows](results/c306-brotli-command-runs-xeon.csv)

Over 2,097,152 one-call `citm_catalog` decodes per version, cycles per chunk fell from 12,631 to 8,631. Instructions fell from 66,428 to 42,637.
The Xeon spent 133.91 seconds on timing and counters. [Hardware counters](results/c306-brotli-command-runs-counters-xeon.csv)

On M1 Pro and Xeon, 2,200 command-table builds matched the parent across two root widths and five ways to split symbol runs.
All 767,800 canonical symbol lookups matched their expected symbols and lengths. Both public entry points matched the expected bytes and progress on 37,914 calls across 45 Google vectors.

## Brotli Release Comparison At `487550e`

Each build measured 290 rotating inputs in one call and in sessions. It also measured 295 repeated inputs.
The shipped build used the repository’s bench profile. The native build added `-C target-cpu=native`.
The runner moved the stack by 512 bytes and reversed decoder order at each successive position.
Criterion took ten samples per row, with a 100 ms warm-up and a 300 ms measurement target.
Each raw file contains 21,000 timing and heap rows from eight stack positions. Each decoder reproduced the expected output.
Every rscodec row recorded zero heap allocations after setup.

| Host | Build | Rotating wins / ties / losses | Rotating gaps over 5% | Repeated wins / ties / losses |
| --- | --- | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c306-brotli-release-parent-xeon-shipped.csv) | 559 / 15 / 6 | 3 | 238 / 13 / 44 |
| Xeon 6975P-C | [native](results/c306-brotli-release-parent-xeon-native.csv) | 553 / 14 / 13 | 7 | 238 / 13 / 44 |
| Graviton4 | [shipped](results/c306-brotli-release-parent-graviton4-shipped.csv) | 579 / 1 / 0 | 0 | 279 / 2 / 14 |
| Graviton4 | [native](results/c306-brotli-release-parent-graviton4-native.csv) | 580 / 0 / 0 | 0 | 279 / 1 / 15 |

The release target requires wins on at least 90% of rotating cases. Each rotating mean must stay within 5% of the fastest rival.
A win requires all eight rscodec medians to beat all eight medians of each rival. Time gaps compare the means of those medians.
[All 3,500 case scores](results/c306-brotli-release-parent-scores.csv)

On repeated inputs, 26 shipped and 27 native Xeon cases exceeded 5%. Each Graviton4 build had 13.
The largest repeated-input gap on every build was 4 KiB `ooffice` at quality 8.
Against `burli`, the shipped and native gaps were 180.31% and 169.13% on Xeon. They were 193.71% and 192.18% on Graviton4.
The one-call rotation for this input beat `burli` by 9.90–16.19% across the four comparisons.

Across the four comparisons, 10 of 2,320 rotating cases exceeded the 5% limit.

| Host | Build | Operation | Input | Fastest rival | Time gap |
| --- | --- | --- | --- | --- | ---: |
| Xeon 6975P-C | shipped | one-call | `sao-512-q2-w22` | `burli` | +7.91% |
| Xeon 6975P-C | shipped | one-call | `sao-512-q0-w22` | `burli` | +6.36% |
| Xeon 6975P-C | shipped | one-call | `mozilla-1048576-q2-w22` | `mbrotli` | +5.94% |
| Xeon 6975P-C | native | one-call | `sao-512-q2-w22` | `burli` | +9.81% |
| Xeon 6975P-C | native | one-call | `sao-512-q0-w22` | `burli` | +9.00% |
| Xeon 6975P-C | native | one-call | `citm_catalog-512-q2-w22` | `burli` | +7.09% |
| Xeon 6975P-C | native | session | `mozilla-1048576-q2-w22` | `mbrotli` | +6.28% |
| Xeon 6975P-C | native | one-call | `mozilla-1048576-q2-w22` | `mbrotli` | +5.82% |
| Xeon 6975P-C | native | one-call | `mr-512-q2-w22` | `burli` | +5.37% |
| Xeon 6975P-C | native | one-call | `mozilla-512-q2-w22` | `burli` | +5.21% |

## Brotli Copies at the End of the Output

The repeated 4 KiB `ooffice` case decodes the first chunk at quality 8 and window 22. Its 391-byte stream ends with a match at output offset 741. That match repeats the preceding byte 3,355 times.

At `13d4870`, the 16-byte copy loop needed 16 spare bytes after the match. An exact-size output sent the entire match through the byte loop. Only four of the 256 rotating chunks reached that loop. Together they copied 3,426 bytes there. The decoder and the build that counted copies reproduced every chunk with identical input and output counts.

The decoder now fills the destination from the preceding byte when a distance-one match has fewer than 16 spare bytes. On M1 Pro, both decoders matched the expected output and progress on 37,914 fragmented calls across 45 Google vectors. Another 286 calls checked output limits, split input, work limits, and trailing bytes on the repeated chunk. [Earlier Linux comparison](#brotli-release-comparison-at-487550e)

On the native Xeon, the decoder before the fill at `5c57af1` took 6,964.80 ns on the repeated chunk. The fill at `47e8e21` took 2,564.41 ns, a 63.18% reduction.
The new command builder took 2,617.89 ns. This was 2.09% longer than the fill alone and 0.52% longer than `burli`. Their eight-position ranges overlapped.
The full comparison below measures the combined decoder on both hosts. [Native Xeon timings for the individual changes](results/c306-brotli-command-runs-xeon.csv)

## Brotli Release Comparison at `d311e85`

The corrected decoder passed on Xeon 6975P-C and Graviton4. Each build decoded 290 rotating inputs in one call and in sessions.
The release requires at least 522 wins in these 580 cases. No mean may exceed the fastest rival by more than 5%.
A win requires all eight rscodec medians to beat all eight medians of both rivals, `mbrotli` and `burli`.
The gap compares the mean of the eight medians with the lower rival mean. A negative gap means less time.

| Host | Build and raw timings | Rotating wins / ties / losses | Largest rotating gap | Repeated wins / ties / losses | Repeated gaps over 5% |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c306-brotli-release-d311e85-xeon-shipped.csv) | 566 / 11 / 3 | +3.36% | 246 / 22 / 27 | 6 |
| Xeon 6975P-C | [native](results/c306-brotli-release-d311e85-xeon-native.csv) | 567 / 10 / 3 | +2.59% | 265 / 10 / 20 | 4 |
| Graviton4 | [shipped](results/c306-brotli-release-d311e85-graviton4-shipped.csv) | 579 / 1 / 0 | −0.68% | 295 / 0 / 0 | 0 |
| Graviton4 | [native](results/c306-brotli-release-d311e85-graviton4-native.csv) | 579 / 1 / 0 | −0.05% | 295 / 0 / 0 | 0 |

The same inputs, stack offsets, decoder order, and Criterion settings ran at both revisions. The shipped build used the repository bench profile.
The native build added `-C target-cpu=native`. Each decoder reproduced the expected bytes. All 28,000 rscodec rows recorded zero heap allocations after setup. [All 3,500 case scores](results/c306-brotli-release-d311e85-scores.csv)

All ten Xeon cases that exceeded 5% at `487550e` met the limit at `d311e85`. Shipped one-call 512 B `sao` beat the fastest rival by 38.61% at quality 0 and 38.76% at quality 2.
The native 1 MiB quality-2 `mozilla` session went from 6.28% slower to 0.45% slower. [Earlier release comparison](#brotli-release-comparison-at-487550e)

The 295 repeated-input cases per build measure the same chunk on every call. The largest remaining Xeon gaps were 8.99% on shipped 512 B `samba` and 8.36% on native 512 B `webster`.
For repeated 4 KiB `ooffice` at quality 8, the shipped and native Xeon builds took 1.56% and 0.91% longer than `burli`.
The Graviton4 builds took 8.23% and 9.08% less time than `burli`. The earlier shipped Graviton4 decoder took 2.94 times as long. [Distance-one match at the output limit](#brotli-copies-at-the-end-of-the-output)

## Brotli Decoder With Inlined Table Writes

On 2026-12-15, the decoder won 2,316 of 2,320 rotating cases, tied two, and lost two.
It won all 1,160 sessions. Both losses came from one-call 1 MiB `nci` at quality 11 on Xeon.
All 1,180 repeated inputs also met the 5% limit. Ten exceeded it in the [previous comparison](#brotli-release-comparison-at-d311e85).

| Host | Build and raw timings | Rotating wins / ties / losses | Largest rotating gap | Repeated wins / ties / losses | Largest repeated gap |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c306-brotli-release-20261215-xeon-shipped.csv) | 578 / 1 / 1 | +2.42% | 268 / 14 / 13 | +4.11% |
| Xeon 6975P-C | [native](results/c306-brotli-release-20261215-xeon-native.csv) | 579 / 0 / 1 | +0.94% | 278 / 7 / 10 | +3.55% |
| Graviton4 | [shipped](results/c306-brotli-release-20261215-graviton4-shipped.csv) | 580 / 0 / 0 | −1.10% | 295 / 0 / 0 | −2.47% |
| Graviton4 | [native](results/c306-brotli-release-20261215-graviton4-native.csv) | 579 / 1 / 0 | −0.75% | 295 / 0 / 0 | −2.18% |

The runs used `df43117` with one source change in [prefix.rs](../src/brotli/prefix.rs) (Git blob `9975e4be17188f0eef5275417483f3bf6583207d`).
The decoder takes the root table slice once, visits symbol runs directly, and inlines the function that fills the entries.
Each build ran rscodec, `mbrotli`, and `burli` on the same streams at eight stack positions. The order reversed at alternate positions.
The gap compares the mean of eight medians with the lower rival mean. All 28,000 rscodec rows recorded zero allocations after setup.
[All 3,500 case scores](results/c306-brotli-release-20261215-scores.csv)

## Brotli Encoder Release Comparison at `1333c86`

On 2026-12-15 the encoder won 1,382 of 1,392 cases, tied six, and lost four.
No case took more than 5% longer than its rival. The four losses were one-call 1 MiB `xml` at qualities 4 and 5 on Xeon.
The largest gap was 2.64% against mbrotli quality 6.

Each of the 174 input and quality combinations ran in one call and in sessions at eight stack positions.
The comparison used the fastest measured Rust rival that wrote no more bytes.
At 512 B on `citm_catalog` and `ooffice`, every rival wrote more. These cases used the rival with the smallest output.
A win required all eight medians to beat all eight rival medians. The percentage compares the two means.

| Host | Build and raw timings | Wins / ties / losses in one call | Wins / ties / losses in sessions | Largest gap |
| --- | --- | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c317-brotli-release-1333c86-xeon-shipped.csv) | 172 / 0 / 2 | 174 / 0 / 0 | +2.38% |
| Xeon 6975P-C | [native](results/c317-brotli-release-1333c86-xeon-native.csv) | 171 / 1 / 2 | 174 / 0 / 0 | +2.64% |
| Graviton4 | [shipped](results/c317-brotli-release-1333c86-graviton4-shipped.csv) | 170 / 4 / 0 | 173 / 1 / 0 | +0.14% |
| Graviton4 | [native](results/c317-brotli-release-1333c86-graviton4-native.csv) | 174 / 0 / 0 | 174 / 0 / 0 | −2.66% |

All 11,136 rscodec rows recorded zero allocations after setup.
Of 101,706 streams, 11,073 changed. Rscodec, Google Brotli, mbrotli, and burli recovered every input.
Fragmented encoding with a 63-byte output buffer gave the bytes of one call.
Quality 4 gave the bytes of quality 5. All 174 totals stayed at or below the Google limits.
Compared with `8c78a71`, 96 totals fell, 27 rose, and 51 stayed the same. The sum fell by 59,003 bytes.

Smaller output changed the eligible rivals on `mozilla` and `sao`.
For example, 1 MiB `mozilla` at quality 5 fell from 1,595,745 to 1,595,204 bytes.
The mbrotli quality-6 session wrote 1,595,219 bytes. Its quality-7 session became the rival.
No size change admitted a faster rival in the [screen of all qualities](results/c307-brotli-all-qualities-962a134.csv).

Rscodec's own time increased by more than 5% in 104 comparisons with `8c78a71`, all on shipped Graviton4.
The largest increase was 38.36% on 1 MiB `mozilla` sessions at quality 6.
A separate check on that host alternated the old and new encoders in one process for nine rounds.
The median time fell by 4.95% on that case and by 4.46% on one-call 1 MiB `sao` at quality 6.
The cause of the difference between runs remains open. The release scores use the original eight positions.

[All 1,392 case scores](results/c317-brotli-release-1333c86-scores.csv) · [Sizes and stream counts](results/c317-brotli-release-1333c86-sizes.csv) · [Previous release comparison](#brotli-encoder-release-comparison-at-8c78a71)

## Brotli Encoder Release Comparison at `8c78a71`

The encoder ran the release method on Xeon 6975P-C and Graviton4, in the shipped build and with `-C target-cpu=native`.
Each build encoded the C305 cells of qualities 4 to 6 in one call and in sessions, with each rival and runner-up of the plans, at eight stack positions.
A win requires all eight rscodec medians to beat all eight medians of the fastest rival that writes no more bytes. The gap compares the means of the eight medians.
Quality 4 writes the stream of quality 5 and faces its rivals.

| Host | Build and raw timings | One call: wins / ties / losses | Over 5% | Sessions: wins / ties / losses | Over 5% |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c307-brotli-release-8c78a71-xeon-shipped.csv) | 157 / 13 / 4 | 4 | 164 / 4 / 6 | 4 |
| Xeon 6975P-C | [native](results/c307-brotli-release-8c78a71-xeon-native.csv) | 161 / 4 / 9 | 3 | 163 / 5 / 6 | 4 |
| Graviton4 | [shipped](results/c307-brotli-release-8c78a71-graviton4-shipped.csv) | 170 / 3 / 1 | 0 | 170 / 2 / 2 | 1 |
| Graviton4 | [native](results/c307-brotli-release-8c78a71-graviton4-native.csv) | 166 / 7 / 1 | 0 | 167 / 3 / 4 | 1 |

Across the 1,392 cases, rscodec won 1,318 (94.7%), tied 41, and lost 33. Each rscodec stream had its planned bytes. All 11,136 rscodec rows recorded zero heap allocations after setup.
[All 1,392 case scores](results/c307-brotli-release-8c78a71-scores.csv)

The cases over 5% on one host or build, and the same cases elsewhere. Each rival is mbrotli:

| Case | Rival | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 MiB `mozilla` session, quality 6 | quality 6 | +46.36% | +43.64% | +10.98% | +51.95% |
| 1 MiB `mozilla` session, quality 5 | quality 6 | +23.95% | +21.87% | −3.56% | +1.79% |
| 1 MiB `mozilla` session, quality 4 | quality 6 | +24.05% | +21.92% | −3.71% | +1.49% |
| One-call 1 MiB `mozilla`, quality 5 | quality 6 | +7.98% | +6.44% | −9.79% | −6.83% |
| One-call 1 MiB `mozilla`, quality 4 | quality 6 | +7.88% | +6.44% | −9.77% | −6.71% |
| One-call 1 MiB `xml`, quality 4 | quality 6 | +6.25% | +3.75% | +0.23% | +2.14% |
| One-call 1 MiB `xml`, quality 5 | quality 6 | +5.54% | +3.74% | +0.31% | +2.24% |
| 4 KiB `sao` session, quality 6 | quality 9 | +6.14% | +6.91% | +2.09% | +3.18% |
| One-call 4 KiB `sao`, quality 6 | quality 9 | +2.00% | +13.82% | +1.88% | +2.81% |

The ranges are tight apart from two medians. One-call 1 MiB `mozilla` at quality 5 took 7.43 to 7.59 ms on Xeon, against 6.92 to 7.00 ms for mbrotli quality 6.
That cell writes 16 bytes more than mbrotli quality 6, which makes the faster rival eligible. 4 KiB `sao` at quality 6 took about 140 µs on Xeon against about 132 µs in each build and mode.
Its +13.82% holds one native median of 215.0 µs, against 138 µs at the seven other positions. Its +2.00% holds one mbrotli median of 176.1 µs, against 131 to 133 µs.
The single-run screen gave smaller Xeon ratios for two of these cases: 1.044 for one-call `mozilla` and 1.022 for the `sao` session. [Screen](#host-screen-at-8c78a71)

The encoder of rscodec 0.1 publishes the 17 cases over 5% in this table as losses: 15 on Xeon and two `mozilla` sessions on Graviton4.
Each other case took at most 5% longer than its rival.

## Brotli Encoder Comparison at `8bb7278`

The development comparison covered nine of the 58 file and cut pairs on each host.
A reused encoder changed the output size on the next pair. Both runs stopped at that check.
The table gives all completed configurations. Each host used the shipped build at one stack position. [Rotation samples](results/c307-brotli-all-qualities-8bb7278.csv)

Each rotation encoded distinct chunks with aligned buffers and a 22-bit window. Session input and output buffers held 4 KiB.
The first pass measured each encode and checked every stream with Google's decoder outside the timer.
It covered mbrotli 0 through 11 and burli 0 through 5. Each operation used its own stream totals.

For each rscodec quality, eligible rivals wrote at most the same total bytes. If none qualified, the smallest total set the limit.
Rivals within twice the fastest eligible first-pass time entered three further rotations. Each rscodec quality entered all three.
The rows show elapsed nanoseconds per complete rotation. Empty sample fields identify configurations that ended after the first pass.
The comparison used the median of the three rotations. This screen cannot establish the eight-position release result.

| Host | One-call wins | Session wins | One-call losses over 5% | Session losses over 5% |
| --- | ---: | ---: | ---: | ---: |
| Xeon | 13/27 | 18/27 | 11 | 9 |
| Graviton4 | 16/27 | 18/27 | 11 | 8 |

On `x-ray` at 64 KiB, mbrotli qualities 10 and 11 qualified. On `sao` at 1 MiB, mbrotli quality 2 qualified against rscodec quality 4.
The earlier quality-4-to-8 comparison omitted these configurations. The size screen compares each rscodec cell with Google at the same quality. [Size totals](results/c307-brotli-size-screen.csv)

## Brotli Quality 4 on Binary Input

On the M1 Pro, the revised encoder wrote 1,628,599 bytes for two distinct 1 MiB chunks of `sao`.
Google quality 4 wrote 1,660,124 bytes. In one call, burli quality 5 wrote 1,630,411 bytes.
The fastest eligible encoder in this screen was mbrotli quality 2. It wrote 1,609,955 bytes in both operations.
The table gives median milliseconds per two-chunk rotation in the shipped build, at one stack position. [Rotation samples](results/c307-brotli-sao-m1.csv)

| Operation | rscodec quality 4 | mbrotli quality 2 | Time saved |
| --- | ---: | ---: | ---: |
| One call | 11.363 ms | 14.014 ms | 18.9% |
| 4 KiB session | 12.168 ms | 14.755 ms | 17.5% |

## Brotli Session History at `962a134`

The M1 Pro encoded 4,260,159 copies of the byte `Z` at quality 5 with a 22-bit window.
Each following call supplied one more byte, zero output space, and `Flush::None`.
Every call read its byte and wrote zero bytes. The table gives the difference between process instruction counts before and after each call.

| Input offset | Sliding history at `fe6c106` | Circular history at `962a134` |
| ---: | ---: | ---: |
| 4,260,159 | 6,334 | 9,520 |
| 4,260,160 | 792,783 | 9,750 |
| 4,260,161 | 6,332 | 6,355 |
| 4,260,162 | 6,332 | 6,408 |

The circular history writes new input into available slots. The caller supplies the same number of workspace bytes at both revisions.
On the Mac, Google's decoder checked every byte of a 4 GiB plus 8 MiB stream at each of qualities 4, 5, and 6.
Select the changed quality when you check the position wrap. This command checks quality 4 once.

```sh
cargo test --locked --release --test brotli_encoder a_session_past_four_gibibytes_preserves_every_byte_at_quality_4 -- --ignored
```

## Brotli Encoder Comparison at `962a134`

Xeon and Graviton4 completed all 174 cells in both operations. Xeon used 614 seconds of benchmark time and Graviton4 used 654 seconds.
Both hosts used the shipped build at one stack position. The release gate also requires the native build and eight stack positions.
The screen used all supported rival qualities. Each median covers three rotations of distinct chunks. [Method](#brotli-encoder-comparison-at-8bb7278) · [All 4,872 timing rows](results/c307-brotli-all-qualities-962a134.csv)

| Host | Operation | Faster than eligible rival | Losses over 5% | Median time / rival time |
| --- | --- | ---: | ---: | ---: |
| Xeon 6975P-C | One call | 85/174 | 85 | 1.019 |
| Xeon 6975P-C | 4 KiB session | 88/174 | 79 | 0.994 |
| Graviton4 | One call | 86/174 | 78 | 1.004 |
| Graviton4 | 4 KiB session | 95/174 | 71 | 0.961 |

Quality 4 won 16 of its 58 one-call cells on Xeon and 14 on Graviton4. It won 23 session cells on each.
At 1 MiB on `ooffice`, quality 4 took 65.71 ms per two-chunk Xeon rotation and wrote 1,208,148 bytes.
Burli quality 2 took 16.72 ms and wrote 1,182,934 bytes. On Graviton4, rscodec took 4.05 times the eligible rival time in this cell.
Quality 4 on 1 MiB `sao` beat mbrotli quality 2 in all four comparisons. Its one-call ratios were 0.844 on Xeon and 0.867 on Graviton4.

## Short Copies in `ooffice`

Both encoders received the same two 1 MiB chunks as the host comparison. Google's decoder reproduced each chunk.
A separate decoder counted literal symbols, commands, distances, and their bits. The remaining bits cover framing, tree descriptions, block switches, and padding.
The copy lengths count decoded bytes, including the result of a dictionary transformation. [Counts for each chunk](results/c307-brotli-ooffice-commands.csv)

| Two-chunk total | rscodec quality 4 | burli quality 2 |
| --- | ---: | ---: |
| Bytes written | 1,208,148 | 1,182,934 |
| Bytes encoded as literals | 1,086,720 | 857,041 |
| Bits per literal | 6.734 | 7.006 |
| Backward copies of at most five bytes | 9,809 | 75,416 |
| Bytes in those short copies | 45,306 | 373,037 |

Burli used 1,313,655 fewer literal bits. It spent 1,104,349 more bits on commands and distances, and 7,594 more on structure and padding.
This accounts for the 25,214-byte difference.

After 64 KiB, quality 4 at `962a134` indexed a string by its first seven bytes. Burli quality 2 hashes its first five bytes.
Burli made 71,579 short copies after that switch. In each one, the source and destination gave different seven-byte hash keys in rscodec.
Rscodec emitted 221,134 literal bytes at those positions. A five-byte index is a candidate for this workload. Its effect on speed remains unmeasured.
[rscodec finder](../src/brotli/encode.rs) · [burli finder](https://github.com/paddor/burli/blob/5f4526a714f7a7e5d8e432526aa581875f864c74/crates/encode/src/encode/q2.rs)

### Price Five-Byte Copies

One five-byte lookup on large inputs reduced the first 1 MiB `ooffice` stream from 611,420 to 568,603 bytes.
The same change wrote 326,313 bytes across the two `xml` chunks. Google's limit was 287,111 bytes.
Keeping the seven-byte search and probing for five bytes on a miss passed `xml`. It exceeded Google's `canada` limit by 12,528 bytes.

The retained encoder uses the short table after a miss when five literals cost more than a command and an explicit distance.
It estimates those costs from the preceding parse at existing 64 KiB decision points.
All thirteen affected size cases passed. Seven totals fell and six held their previous sizes.
The other 161 cases use the previous search at their quality and input size. [One-pass size results](results/c307-brotli-q4-short-copy-sizes.csv)

The two `ooffice` streams total 1,136,119 bytes. Burli quality 2 wrote 1,182,934 bytes.
Google's decoder reproduced the first chunk. It contained 39,909 backward copies of at most five bytes, up from 4,763.
A session with 4 KiB input and 63-byte output buffers produced the same 576,023 encoded bytes in 9,399 calls.
These measurements establish output size. The recorded host timings apply to the earlier encoder.

### Reset Between Small Bodies

At 4 KiB, each host lost 26 of 45 one-call comparisons at `962a134`. On `canada`, all three qualities lost in both operations on both hosts.
These columns include the reset of a reused encoder. [Host measurements](results/c307-brotli-all-qualities-962a134.csv)

The M1 Pro release build at `5ace241` copied an empty 4,264-byte block builder and then replaced it during reset.
Initializing it once still left a 10,480-byte copy of stream state. The retained encoder keeps the closed block and its output cursor across calls.
Each block sets both before it writes compressed data. The output loop now borrows both directly.
In the release disassembly, fixed-size `memcpy` calls in the reset path outside `Builder::new` fell from 17,704 to 5,312 bytes.
After cancelling a body, a separate Cargo caller reproduced the first `ooffice` chunk's encoded bytes in 9,399 calls.
The 576,023 bytes had SHA-256 `d37cc06e5365798ce2cf6329a0b04acb005c8015da6235c3ff6110fa6176ee63` at both revisions.

### Four Recent Positions per Hash at Quality 4

On the first 4 KiB of `canada`, 938 of 1,736 searches at `53e4be9` found no live position in any of their four slots.
The new finder stores four positions together in insertion order. A search stops at the first position outside the window.
After 64 KiB, the five-byte fallback uses two further hash bits to address every slot separately. Both tables keep their previous workspace sizes.

The M1 Pro counted instructions in one encode per version. Each used release overflow checks, aligned buffers, a reset, and window 22.
The counters include the work of reading them. Distance selection runs inside block closing.
The new parse tried eight distance settings on this input. The previous parse tried six, so it needed fewer counter reads.
[Apple's CPU accounting](https://github.com/apple-oss-distributions/xnu/blob/main/doc/observability/recount.md)

| First 4 KiB of `canada` | Previous finder | Recent positions | Recent positions and reused distance counts |
| --- | ---: | ---: | ---: |
| Match search, instructions | 1,744,444 | 1,671,424 | 1,645,074 |
| Distance selection, instructions | 282,356 | 360,268 | 349,824 |
| Header and prefix codes, instructions | 130,001 | 127,829 | 127,829 |
| Whole instrumented encode, instructions | 2,690,042 | 2,689,211 | 2,652,343 |
| Encoded bytes | 1,303 | 1,284 | 1,284 |

For fewer than 512 explicit distances, each running distance splitter still has a single histogram.
Reusing its counts and extra bits saved 10,444 instructions in distance selection with the same eight settings.
The encoder produced identical bytes before and after count reuse at all three qualities on 512 B, 4 KiB, and 64 KiB of `canada`.

A trial that reused the first eight bytes of each comparison saved 0.6% of total instructions and gave the previous stream.
Using only the first slot for the late five-byte lookup grew the two `ooffice` streams to 1,141,372 bytes.
Using all four slots independently reduced their total to 1,128,057 bytes. The previous encoder wrote 1,136,119 bytes.

Of the 58 quality-4 size totals, 54 fell and four stayed equal. Google's decoder reproduced all 33,902 inputs.
On the first 1 MiB of `ooffice`, one call and 9,328 calls with split buffers produced the same 572,381 bytes.
The 4 KiB `canada` rotation fell from 311,239 to 305,936 bytes. Burli quality 3 wrote 311,048 bytes.
Burli quality 5 was the fastest remaining eligible rival in the saved first-pass times on both hosts. Host timings for the new encoder remain open.
[All 58 size totals](results/c307-brotli-q4-recent-sizes.csv) · [Saved host measurements](results/c307-brotli-all-qualities-962a134.csv)

## Brotli Literal Models on Binary Input

The M1 Pro encoded 16 distinct 64 KiB chunks of `mozilla`. At `962a134`, rscodec quality 5 took 200.22 instructions per input byte.
The eligible mbrotli quality 6 took 91.37. The two encoders wrote 658,793 and 658,665 bytes per rotation. Google quality 5 wrote 658,797 bytes.
In a separate run, samply attributed 40.9% of weighted samples to match parsing and 37.3% to feeding the block splitters. Closing the block accounted for 15.3%.

With one literal model for every input, rscodec wrote the same number of bytes on `mozilla` and used 114.41 instructions per byte.
Fourteen other cells exceeded Google's size. Choosing the richer model from the first 512 bytes reduced that count to two.
The first 512 bytes of the `xml` file contain a header and padding. Text accounts for 16% of that sample and 90% of its first 4 KiB.
Eight 64-byte samples across that prefix passed all 174 size limits. The candidate used 121.29 instructions per byte on `mozilla` in the paired driver.
Six cells grew. At 1 MiB, the two `ooffice` rotations grew by 15,237 bytes at quality 5 and 14,701 bytes at quality 6.
This admitted mbrotli quality 6 in both session comparisons. On the M1 Pro, the time ratios went from 0.681 to 1.106 and from 0.888 to 1.389.
The encoder keeps the existing model selection. [Paired `ooffice` timing samples](results/c307-brotli-context-ooffice-m1.csv)

A separate experiment moved the existing cost estimate to the 4 KiB decision point.
It passed all 174 size limits and kept the smaller `ooffice` output. It took 204.48 instructions per byte on `mozilla`.

### Quality-5 Splitter Trials on One Stream

The M1 Pro encoded the first 64 KiB of `mozilla` once per version. Each instruction count covers reset and encode.
The release caller used 64-byte-aligned buffers and window 22. Google's decoder reproduced the input for all three streams.

| Splitter | Instructions | Encoded bytes |
| --- | ---: | ---: |
| At `64244d9` | 15,826,523 | 13,657 |
| Check the active literal models once per run | 15,792,691 | 13,657 |
| Price a merge once while only one block type exists | 15,806,267 | 13,657 |

The output bytes matched in all three cases. Moving the model check saved 0.21% and required a second input pass when two models ran.
Skipping the duplicate merge estimate saved 0.13% and added a branch to the symbol loop. The encoder keeps the original splitter.


### Quality-5 Splitter Cost Across the Rotation

The M1 Pro encoded the 16 distinct 64 KiB chunks of Silesia `mozilla` once per release build.
Each encoder reused its workspace and received 64-byte-aligned buffers and window 22. Google reproduced each input outside the timer.
The rscodec builds used release overflow checks. The mbrotli build used the repository's rival profile.

| One-call rotation | Bytes | Elapsed ms | Retired instructions |
| --- | ---: | ---: | ---: |
| rscodec quality 5 at `ee2e9f3` | 658,793 | 15.98 | 211,356,274 |
| rscodec quality 5 at `c2a4295` | 658,793 | 11.74 | 158,070,984 |
| mbrotli 0.5.23 quality 6 | 658,665 | 9.45 | 98,436,738 |

Rscodec saved 25.2% of the instructions and 26.5% of the elapsed time. It still took 24.3% longer than the eligible rival in this single rotation.
The previous and revised encoders produced identical streams on all 16 chunks. Google quality 5 wrote 658,797 bytes.

A separate trace counted 140,653 match searches for rscodec and 140,560 for mbrotli.
The encoders extended 34,119 and 34,003 matches at recent distances. Rscodec fed its splitters while parsing. Mbrotli fed them when closing a block.
Rscodec spent 98.51 million instrumented instructions feeding splitters. The first chunk accounted for 2.53 million. Nine later chunks each exceeded 8 million.
Fifteen rscodec streams used a single literal context. One stored the input as a raw block. A single context can still use several block types.
[Counts for each chunk](results/c307-brotli-mozilla-splitters.csv) · [mbrotli's greedy encoder](https://m-compressors.github.io/mbrotli/architecture/greedy-encoder.html)

After 4 KiB, the encoder can skip the 13-context model when the plain model leads and the sample has few equal byte pairs.
Each splitter also counts a run up to its next split position. Together these changes reduced splitter feeding to 51.52 million instrumented instructions.
Mbrotli used 6.86 million for this step. The trace adds counter reads and event counts inside the encoder. The table measures the release code without these probes.
[Literal contexts in RFC 7932](https://www.rfc-editor.org/rfc/rfc7932.html#section-7.1) · [Paninski on testing uniformity with equal pairs](https://sites.stat.columbia.edu/liam/research/pubs/sparse-unif-test.pdf)

The model selection preserved the previous size totals in all 56 affected corpus cases. Google decoded all 518 streams.
Both 1 MiB `ooffice` chunks matched the previous encoder byte for byte at all three qualities after both changes.
The 4 KiB quality-4 `canada` control also matched. It used 1,168,670 instructions, against 1,170,941 before.

Two alternatives cost compression. Increasing the minimum literal block length for all inputs added 5,243 bytes to the quality-5 `ooffice` rotation.
This admitted a faster rival. Starting new blocks on changes in both directions exceeded Google's quality-5 size by 181 bytes on 1 MiB `mozilla`.

Chunks 3, 4, 5, and 11 still used 29.66 million instructions to feed their splitters. Each ultimately selected one literal context.
An offline check read the literals from their saved streams. It fitted plain and 13-context Huffman codes to literals in the first 2 KiB.
Each symbol started with a count of one. The check priced the literals in the next 2 KiB with both sets of codes.
The 13-context codes saved 27 bits on chunk 3. They added 2, 33, and 5 bits on the other three, before their tree headers.


### Price Literal Contexts on Unseen Bytes

The encoder fits a plain model and a 13-context model on literals from the first 2 KiB of input.
It prices literals in the next 2 KiB with those counts. When neither model beats eight bits per literal, it keeps the plain splitter.
A later window starts a new block only when its sample predicts enough savings to pay for the context map.

| M1 Pro, one 16-chunk `mozilla` rotation | Bytes | Elapsed ms | Retired instructions |
| --- | ---: | ---: | ---: |
| rscodec quality 5 at `ee2e9f3` | 658,793 | 15.98 | 211,356,274 |
| rscodec quality 5 with the sample of parsed literals | 658,793 | 9.26 | 128,403,798 |
| mbrotli 0.5.23 quality 6 | 658,665 | 9.45 | 98,436,738 |

Each row took one rotation at a single stack position with the same release caller. The final rscodec build ran separately.
All 16 rscodec streams matched the original bytes. The final build used 39.2% fewer instructions than `ee2e9f3`.
The 2.0% time difference between rscodec and mbrotli measures this Mac only. [Previous release-host results](results/c307-brotli-all-qualities-962a134.csv)

Google decoded 518 streams in the 56 affected size cases. Two totals changed. Each stayed below Google and kept the same eligible rivals in both calling modes.

| Two 1 MiB `mozilla` chunks | Previous bytes | Final bytes | Google bytes |
| --- | ---: | ---: | ---: |
| Quality 5 | 1,595,946 | 1,595,953 | 1,596,100 |
| Quality 6 | 1,595,639 | 1,595,655 | 1,595,729 |

Reopening the block on any departure from uniformity wrote 1,595,800 bytes at quality 6. Holding the same model for the entire block restored 1,595,639 bytes.
A second input joined chunk 7 of `mozilla` to the first 960 KiB of `dickens`. The fixed model wrote 388,683 bytes.
Reopening on predicted savings restored the earlier 384,914 bytes. Google wrote 392,405 bytes at quality 5.

### One Quality-5 Rotation on Xeon and Graviton4

At `3839c2e`, rscodec quality 5 took 22.0% longer on Xeon and 12.2% longer on Graviton4 than mbrotli 0.5.23 quality 6.
Each encoder processed the first sixteen 64 KiB chunks of Silesia `mozilla` once. On each host, rscodec wrote 658,793 bytes and mbrotli wrote 658,665 bytes.
In the saved host comparison, mbrotli quality 6 was the fastest configuration that wrote at most 658,793 bytes. [Rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

| Host | rscodec time (ns) | mbrotli time (ns) | rscodec / mbrotli |
| --- | ---: | ---: | ---: |
| Xeon 6975P-C | 10,644,957 | 8,727,398 | 1.220 |
| Graviton4 | 11,117,612 | 9,905,080 | 1.122 |

Each host used the shipped build, one process pinned to CPU 1, and one stack position. The rscodec encoder ran first.
The caller reused each encoder with window 22 and touched the aligned output buffers before timing.
Google decoded all 32 streams per host outside the timers. This one-call comparison covers one of the 174 cases.

The chunks at offsets 64 KiB and 128 KiB accounted for 126 of the 128 extra bytes in the full rotation.
A local build of the rscodec decoder counted bits by field. All four streams decoded to the original 65,536-byte chunks. The table gives rscodec bits minus mbrotli bits.
Command bits include insert and copy lengths. Distance bits include the extra distance bits. The last column includes framing, context maps, block switches, and padding.

| Input offset | Literal bits | Command bits | Distance bits | Literal tree bits | Command tree bits | Distance tree bits | Other bits |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 KiB | +285 | +132 | +70 | −107 | −32 | +245 | −17 |
| 128 KiB | −84 | +161 | +408 | −24 | −22 | −10 | +3 |

Across both chunks, rscodec used 49 more commands and 53 more explicit distances to encode 85 fewer literal bytes.
The command and distance fields cost 771 of the 1,008 extra bits.

### Two Missed Copies in the Quality-5 Rotation

At these two positions, each encoder started a copy at the same input byte. The original input confirmed each match length and distance.
All offsets start at zero. Each distance counts bytes back from the start of the copy.

| Chunk offset | Byte in chunk | rscodec length | rscodec distance | mbrotli length | mbrotli distance |
| --- | ---: | ---: | ---: | ---: | ---: |
| 64 KiB | 64,039 | 54 | 8,185 | 103 | 8,704 |
| 128 KiB | 2,202 | 392 | 1,536 | 397 | 512 |

At byte 64,039, the rscodec hash table had indexed the source of the 103-byte match. Sixteen more recent positions filled its row and displaced that source.
At byte 2,202, the source 512 bytes back was the second byte of an earlier 393-byte copy. The long-copy path resumed indexing at the third byte.

An untimed trial indexed the second byte of long copies. It recovered the 397-byte match and reduced that chunk from 39,253 to 39,252 bytes.
The chunk at offset 64 KiB grew from 7,054 to 7,055 bytes. The other fourteen kept their sizes. The total stayed at 658,793 bytes.
Mbrotli decoded all sixteen trial streams. The trial stayed out of the encoder. [Match search](../src/brotli/encode/parse.rs)

### Which Positions a Full Quality-5 Row Keeps

At byte 64,039 in the second `mozilla` chunk, all sixteen recent positions matched at least 38 bytes. The desired source and the input each had 60 repeated bytes after the first byte.
WebP's lossless encoder uses the length of a repeated pixel run in its hash. This suggested checking whether repeated byte lengths distinguish older Brotli matches. [WebP match finder](https://chromium.googlesource.com/webm/libwebp/+/b569988d3f631a01546c35a80d549f362792b605/src/enc/backward_references_enc.c#303)

| Positions kept in the 16 slots | Copy length at byte 64,039 | Size across sixteen chunks | Difference from the encoder |
| --- | ---: | ---: | ---: |
| Sixteen most recent positions | 54 | 658,793 B | 0 B |
| Newest position and spaced older positions in crowded rows | 103 | 659,098 B | +305 B |
| Fifteen newest positions and an older position with a longer run | 61 | 658,787 B | −6 B |
| Prefer distinct run lengths when replacing a position | 103 | 658,798 B | +5 B |

Google quality 5 wrote 658,797 bytes. The six-byte saving still admitted mbrotli quality 6 at 658,665 bytes.
Each trial encoded the sixteen chunks once. Google decoded all 48 trial streams to their inputs. The encoder keeps the sixteen most recent positions.

### Search the Existing Tag Row

The encoder compares sixteen one-byte tags at a time. Each matching bit identifies a position for the parser to check.
Repeating the bit mask before shifting preserves the order across the end of the row. Both qualities use the same helper, with two groups at quality 6.

| M1 Pro, one quality-5 `mozilla` rotation per build | Retired instructions | Cycles | Elapsed time |
| --- | ---: | ---: | ---: |
| Previous row search | 127,479,945 | 29,304,702 | 9.598 ms |
| Tag comparison inlined in the finder | 134,132,161 | 30,105,059 | 9.405 ms |
| Tag comparison in a separate function | 125,131,842 | 28,771,398 | 9.388 ms |

The previous and inlined builds ran in one process. The separate-function build used the same caller and the saved baseline.
Each build enabled release overflow checks. The caller touched aligned buffers before timing and retained one encoder across the sixteen chunks.
All three builds produced identical bytes. Google reproduced all input bytes from the saved streams.

Inlining led to sixteen individual byte loads on Arm. The separate function compiled to one vector comparison per sixteen slots on Arm and x86-64.
The M1 Pro used 1.84% fewer instructions and 1.82% fewer cycles than the previous search. The release-host measurements above apply to the previous search.

### Four-Byte Word Matches at Quality 4

Burli quality 1 wrote 13,525 fewer bytes than rscodec quality 4 on the first 256 four-KiB chunks of `ooffice`.
A decoder counted the fields of all 512 streams and recovered their inputs. The previous rscodec search keyed positions on five bytes.

| Wire field across the rotation | rscodec | burli |
| --- | ---: | ---: |
| Four-byte backward copies | 1,890 | 33,518 |
| Literal bytes | 727,481 | 619,958 |
| Literal bits | 4,792,960 | 4,143,647 |
| Command bits | 339,177 | 480,881 |
| Distance bits | 316,536 | 627,569 |

In each chunk, a scan counted four-byte words whose fifth byte differed from the last occurrence.
Of 108,454 such positions in `ooffice`, 99,625 had a high bit set in the four-byte word. In `citm_catalog`, three of 96,042 did.
Using four-byte keys everywhere reduced `ooffice` to 682,713 bytes. It also exceeded Google's 4 KiB `citm_catalog` limit by 134 bytes.

The initial quality-4 search now uses four bytes when any of those bytes has its high bit set. Other words use five bytes.
After 64 KiB, the fallback for a seven-byte miss still uses five bytes. The caller supplies the same workspace.

| Input and chunk size | Previous bytes | Revised bytes | Google quality 4 bytes |
| --- | ---: | ---: | ---: |
| `ooffice`, 4 KiB | 714,941 | 685,190 | 716,491 |
| `sao`, 4 KiB | 950,832 | 876,268 | 953,065 |
| `sao`, 1 MiB | 1,627,782 | 1,537,983 | 1,660,124 |
| `citm_catalog`, 4 KiB | 75,406 | 75,406 | 75,577 |

Google decoded all 33,902 revised streams. All 58 size limits passed. Twenty-three totals fell, 32 stayed equal, and three grew by 1 to 46 bytes. [All quality-4 sizes](results/c307-brotli-q4-word-sizes.csv)
On the first 1 MiB of `sao`, one call and 12,794 calls with fragmented buffers gave the same 773,809 bytes.
On chunk 253 of 4 KiB `ooffice`, 52 fragmented calls matched the one-call stream of 3,118 bytes. Google reproduced both bodies.

Four cases changed the fastest eligible rival on both hosts and in both calling modes.
They were `ooffice` at 512 B and 4 KiB, and `sao` at 4 KiB and 1 MiB.
At 4 KiB on `ooffice`, burli quality 1 wrote 701,416 bytes. Burli quality 5 wrote 677,078 bytes and became the fastest eligible rival.
Its saved one-call time was 3.48 times the quality-1 time on Xeon and 3.43 times on Graviton4. [Rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

### What a Hash Tag Can Reject at Quality 4

Ye and colleagues found that extra hash bits can reject many history reads in LZ4 and Zstandard. [DCC 2025 paper](https://doi.org/10.1109/DCC62719.2025.00021)
On the first 4 KiB of `canada`, 1,720 rscodec searches read 2,337 live positions from the quality-4 table.
Only 58 positions had different key bytes. Even a perfect check of those bytes could skip at most 2.5% of these reads.
Testing one byte at the current best match length rejected 1,717 positions. Google decoded the 1,284-byte stream to the input.

### One Quality-4 Rotation on Xeon and Graviton4

At `da34ba8`, rscodec quality 4 took 6.96% longer on Xeon and 15.89% longer on Graviton4 than burli 0.3.8 quality 5.
Each encoder processed the first 256 four-KiB chunks of Silesia `ooffice` once.
Rscodec wrote 685,190 bytes. Burli wrote 677,078 bytes and was the fastest eligible rival in the saved comparison. [Rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

| Host | rscodec time (ns) | burli time (ns) | rscodec / burli |
| --- | ---: | ---: | ---: |
| Xeon 6975P-C | 26,287,598 | 24,577,730 | 1.070 |
| Graviton4 | 26,898,367 | 23,210,635 | 1.159 |

The shipped build ran both encoders in one process on CPU 1 at one stack position. Rscodec ran first.
Both used window 22 and retained the encoder between chunks. The caller touched the aligned output buffers before each timer started.
Google decoded all 512 streams to their inputs on each host. Timed encoding took less than 51 ms per host.

### Reuse the Brotli Command Length Fields

The block builder and the output writer read the insert and copy length fields from the decoder's existing command table.
The previous encoder calculated both length codes again at each stage. A comparison of the packed commands covered all 704 symbols in 5,568 cases.
It checked both ends of the length ranges, commands ending in literals, and shortened dictionary words.

| M1 Pro, quality 4, one `ooffice` rotation per build | Retired instructions | Cycles |
| --- | ---: | ---: |
| Previous length calculations | 283,240,125 | 76,199,026 |
| Shared command table | 280,338,768 | 73,547,763 |

The two builds ran in one process. Each encoded the same 256 four-KiB chunks in order. Each build ran first in two of the four groups of 64 chunks.
The shared table saved 1.02% of instructions and 3.48% of cycles. All 256 output streams matched byte for byte and Google decoded each one.
An earlier check of chunk 253 alone gave a 13% instruction saving with the previous build first. The full rotation measures the change across the file.

### Short Copies at the Last Distance

On the same 4 KiB `ooffice` rotation, burli quality 5 emitted 6,943 two-byte copies and 5,646 three-byte copies.
Of these 12,589 copies, 10,238 reused the immediately preceding distance. The quality-4 finder checked that distance but required a four-byte match.
The two encoders wrote 685,190 and 677,078 bytes before the change. A decoder recovered the input from all 512 streams while counting their copies.

The initial quality-4 finder now accepts a two- or three-byte match at the last distance. This uses the history read that it already makes.
The rotation fell by 8,825 bytes to 676,365. All 58 quality-4 cases passed Google's size limits. Google decoded all 33,902 streams.
Across those cases, 33 totals fell, three stayed equal, and 22 grew. The largest increase was 2,997 bytes on 512 B `mr`. [All size totals](results/c307-brotli-q4-last-distance-sizes.csv)

Only 4 KiB `ooffice` changed its fastest eligible rival in the saved host results. Both calling modes admit mbrotli quality 6 on Xeon and quality 5 on Graviton4.
The rivals wrote 672,433 and 672,584 bytes, respectively. [Rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)
On an M1 Pro, one rotation took 24,582,666 ns for rscodec quality 4 and 27,800,875 ns for mbrotli quality 5.
The release-host times above cover the previous encoder and its eligible rival.

Rscodec, mbrotli, and burli decoded all 256 revised `ooffice` streams and a 1 MiB `sao` stream.
On `ooffice` chunk 253, 51 calls with fragmented buffers matched the 3,070 one-call bytes.
On `sao`, 12,797 calls matched the 773,960 one-call bytes. Each run used a 63-byte output buffer and input pieces of 1, 4,094, 1, and 4,097 bytes in turn.

### Short Explicit Copies on Text

On the first 4 KiB of `canada`, burli quality 5 used its second or third most recent distance for 17 two- or three-byte copies.
These copies covered 43 bytes. At `caafaeb`, rscodec quality 4 used neither distance for a copy of those lengths.
Both streams decoded to the same 4,096 input bytes.

| Encoded field | rscodec bits | burli bits | Trial bits |
| --- | ---: | ---: | ---: |
| Command symbols | 2,222 | 2,417 | 2,366 |
| Length extra bits | 100 | 93 | 94 |
| Literals | 3,865 | 3,229 | 3,643 |
| Explicit distances, including extra bits | 3,364 | 3,562 | 3,492 |
| Headers, code descriptions, switches, and padding | 681 | 851 | 669 |
| **Total bytes** | **1,279** | **1,269** | **1,283** |

The trial checked the two older distances after the initial search found no copy. It skipped the check when the search started at three or more bytes.
The extra copies saved 222 literal bits. The command and distance fields grew by 272 bits.
Across the 256 chunks, the trial grew `canada` from 305,834 to 307,699 bytes. It reduced `citm_catalog` from 75,517 to 75,501 and `ooffice` from 676,365 to 675,580.
Google decoded all 768 trial streams. The production finder keeps its single last-distance check.

Burli also made 33 four-byte backward copies outside its four recent distances on the first `canada` chunk.
In all 33, the fifth input byte differed from the fifth source byte. The five-byte text keys therefore differed.
At 11 of those positions, rscodec wrote all four bytes as literals. Those 44 literals cost 199 bits.
The matching burli command symbols cost 59 bits, their lengths took four extra bits, and their distances cost 117 bits.
Only five of the 11 copies individually cost less than the four rscodec literals. Each comparison uses the codes of its own stream.
Brotli's commands combine the preceding literal count with the copy length. A different copy can also change the following command. [RFC 7932, Section 5](https://www.rfc-editor.org/rfc/rfc7932.html#section-5)
Using four-byte keys on every input previously exceeded Google's 4 KiB `citm_catalog` limit. [Earlier key-width trial](#four-byte-word-matches-at-quality-4)

### Four-Byte Rows and Literal History on Text

A trial indexed four bytes and divided each row into two pairs of positions. One bit from the fifth byte selected the pair for insertion.
A search checked that pair first. It could use the other pair for a four-byte match. The caller supplied the same workspace.

| Quality 4, 256 four-KiB chunks | At `caafaeb` | Two pairs per row | Google limit |
| --- | ---: | ---: | ---: |
| `canada` | 305,834 | 313,341 | 311,594 |
| `citm_catalog` | 75,517 | 76,202 | 75,577 |
| `ooffice` | 676,365 | 675,768 | 716,491 |

Google decoded all 768 trial streams. Two size limits failed, so the trial ended before timing.
On the first `canada` chunk, the trial made 42 four-byte backward copies. The production encoder made zero.
Coverage by backward copies of five or more bytes fell from 3,088 bytes to 3,014. The trial saved 366 literal bits and added 538 command and distance bits.

A separate writer trial skipped the two history-byte reads after a copy in a block with one literal context.
Its plain literal runs also skipped the context update. Both writers kept the same 305,834 bytes on the full `canada` rotation.
Google decoded all 256 streams. Each build ran first for half of the rotation. [Counter method](#reuse-the-brotli-command-length-fields)

| M1 Pro, one rotation per build | Retired instructions | Cycles |
| --- | ---: | ---: |
| Writer at `caafaeb` | 268,530,168 | 83,957,717 |
| Writer with conditional history reads | 265,226,815 | 84,795,968 |

The trial used 1.23% fewer instructions and 1.00% more cycles. The production writer keeps its previous loop.

### Quality 4 `ooffice` on Smaller Hosts

At `caafaeb`, rscodec took 9.91% less time than mbrotli on Xeon and 13.19% less on Graviton4.
Each encoder processed the first 256 four-KiB chunks of Silesia `ooffice` once at window 22.
The shipped build ran both encoders in one process on CPU 1 at one stack position. Rscodec ran first.
Google decoded all 512 streams on each host. [Rival selection](#short-copies-at-the-last-distance)

| Host | mbrotli quality | rscodec bytes | mbrotli bytes | rscodec time (ns) | mbrotli time (ns) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C, `c8i.large` | 6 | 676,365 | 672,433 | 26,473,082 | 29,384,634 |
| Graviton4, `c8g.large` | 5 | 676,365 | 672,584 | 27,132,650 | 31,255,423 |

On 2026-12-08 in Ohio, both hosts had two vCPUs and 4 GiB of memory. Each cost half the hourly price of its four-vCPU default.
Xeon ran for 272 seconds at $0.09371/hour. Graviton4 ran for 211 seconds at $0.07948/hour.
Estimated compute cost was $0.0117 for both runs together, before disk and network charges. Both instances and their volumes were removed. [AWS EC2 on-demand pricing](https://aws.amazon.com/ec2/pricing/on-demand/)

### Recent Distances for Existing Copies

On 4 KiB `canada`, an offline trial priced two-, three-, and four-byte copies with the original block's prefix codes.
It included the following command's literal count and recalculated subsequent distance codes until the four recent distances matched the original state.
On 256 chunks, 510 new copies saved 379 bytes. The total was 305,455 bytes. Burli quality 5 wrote 304,820.

A second trial kept existing copies and checked whether a recent distance could encode the same bytes. It also tried extending a copy backwards by up to four bytes.
The distance changes saved 9,912 bits on `canada`. The extensions saved 298 bits. Of 2,568 accepted distance changes, 2,214 used an exact older distance.
The trial wrote 304,551 bytes on `canada` and 75,358 on `citm_catalog`. Four decoders recovered every input from both trials.

The quality-4 encoder now checks the three older distances when a chosen backward copy needs a full distance code.
It uses the first source that matches the entire copy. Long copies that continue across a search boundary keep their existing search.
Across 58 cases, 49 totals fell, five stayed equal, and four grew by 1 to 33 bytes. All 174 size limits passed. [All quality-4 sizes](results/c307-brotli-q4-reused-distance-sizes.csv)

| Input | Chunk | Previous bytes | Revised bytes | burli Q5 bytes | mbrotli Q5 bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| `canada` | 4 KiB | 305,834 | 304,423 | 304,820 | 302,399 |
| `canada` | 64 KiB | 282,505 | 281,713 | 282,472 | 277,901 |
| `nci` | 4 KiB | 158,899 | 158,202 | 158,730 | 157,465 |
| `nci` | 64 KiB | 101,245 | 99,822 | 99,909 | 96,538 |

In the saved host comparison, mbrotli quality 5 became the fastest eligible rival for these four cases on both hosts and in both calling modes.
The revised 4 KiB `ooffice` total is 676,247 bytes. The host times above measure the earlier 676,365-byte encoder. [Saved rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

The decoder check covered all 33,902 quality-4 streams and 518 streams at qualities 5 and 6 with 64 KiB and 1 MiB chunks.
For all 34,420 streams, sessions with 4 KiB input and output buffers gave the one-call bytes. Rscodec, mbrotli, burli, and Google each recovered the original input.

### Quality 4 on One Graviton4 Core

At `52b522b`, all five one-call rotations beat mbrotli quality 5. Three of five sessions beat it.
Each encoder ran once per case at one stack position. The shipped build used CPU 0. Each session used 4 KiB input pieces and output buffers.
Negative percentages mean rscodec took less time. [Times, sizes, and chunk counts](results/c307-brotli-q4-52b522b-graviton4.csv)

| Input | Chunk | One-call time difference | Session time difference |
| --- | ---: | ---: | ---: |
| `canada` | 4 KiB | −13.11% | −14.26% |
| `canada` | 64 KiB | −14.92% | +18.96% |
| `nci` | 4 KiB | −11.09% | −7.06% |
| `nci` | 64 KiB | −9.64% | +18.15% |
| `ooffice` | 4 KiB | −12.70% | −12.90% |

Google decoded all 3,200 streams outside the timers. Total timed encoding took 0.443 seconds.
The single-job build finished in 3 minutes 52 seconds on a one-vCPU, 2 GiB `c8g.medium`.
The instance ran for 341 seconds at $0.03974/hour in Ohio. Estimated compute cost was $0.0038. The instance and its volume were removed. [AWS EC2 on-demand pricing](https://aws.amazon.com/ec2/pricing/on-demand/)

### Copy Distances and the Final Command at Higher Qualities

Two local trials used the sixteen 64 KiB `mozilla` chunks to check whether smaller streams changed the eligible rival.
The first checked the six offsets of each of the two most recent distances when a backward copy needed a full distance code.
The second gave the final literal run an existing command symbol with the same insert length code and zero copy length extra bits.
When the literals finish a meta-block, the decoder skips the copy. [RFC 7932, Section 5](https://www.rfc-editor.org/rfc/rfc7932.html#section-5)

| Encoder | Quality 5 bytes | Quality 6 bytes |
| --- | ---: | ---: |
| `52b522b` | 658,793 | 658,651 |
| Nearby distances | 658,761 | 658,617 |
| Final command | 658,788 | 658,645 |
| Both changes | 658,756 | 658,611 |

The combined quality-6 stream was one byte below mbrotli quality 7. Quality 5 still admitted mbrotli quality 6 at 658,665 bytes.
All four decoders recovered all 96 trial streams. The two changes remain experimental. [Rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

### When a Quality-4 Session Fills the Long Match Table

The two 64 KiB session losses above share work that the one-call encoder can skip.
At `52b522b`, a session started populating the long match table after 32 KiB, at two positions per new byte.
By the end of each 64 KiB chunk, it had indexed 65,529 positions. All searches in that stream used the short table.
The sixteen chunks of each rotation therefore required 1,048,464 extra table updates. [Measured one-call and session times](#quality-4-on-one-graviton4-core)

One trial indexed every fourth position in the prefix. Twelve of the thirteen 1 MiB totals grew.
A second trial kept all positions and moved the quality-4 switch to 128 KiB. Table updates now start after 64 KiB.
The second trial saved 4,937 bytes across all thirteen totals. Seven fell, one stayed equal, and five grew.
The largest increase was 1,577 bytes for `reymont`. Its session total of 556,620 bytes admits mbrotli quality 6 at 556,162 bytes.
Both trials met every size limit. Only the `reymont` session changed its fastest eligible rival on either host. [Thirteen size comparisons](results/c307-brotli-q4-long-table-sizes.csv)

The revised encoder gave identical one-call and session bytes on all 26 one-MiB chunks and 32 additional 64 KiB chunks of `canada` and `nci`.
All four decoders recovered all 58 inputs. The quality-5 and quality-6 finders still switch at 64 KiB.
Counters in two local builds recorded 1,048,464 prefix table updates per 64 KiB rotation at `52b522b` and zero at `ca6ff8f`.
Both builds wrote 281,713 bytes on `canada` and 99,822 on `nci`.

### Quality-4 Sessions After the Table Change

At `ca6ff8f`, rscodec won all three selected Graviton4 sessions against the mbrotli quality from the earlier rival comparison.
The shipped build ran one rotation per encoder at one stack position on CPU 0. Each session used 4 KiB input pieces and output buffers.
The times cover one rotation of distinct chunks. [Times, sizes, and chunk counts](results/c307-brotli-q4-ca6ff8f-graviton4-sessions.csv)

| Input | Chunk | mbrotli quality | rscodec time | mbrotli time | Less time with rscodec |
| --- | ---: | ---: | ---: | ---: | ---: |
| `canada` | 64 KiB | 5 | 18.546 ms | 20.771 ms | 10.71% |
| `nci` | 64 KiB | 5 | 8.925 ms | 10.037 ms | 11.08% |
| `reymont` | 1 MiB | 6 | 32.996 ms | 51.487 ms | 35.91% |

In the earlier run, `canada` took 18.96% more time than mbrotli and `nci` took 18.15% more. Both revisions wrote the same bytes for these rotations. [Earlier sessions](#quality-4-on-one-graviton4-core)
Google decoded all 68 streams outside the timers. Encoding took 0.143 seconds in total under a 60-second limit.
The single-job build took 3 minutes 18 seconds. The one-vCPU `c8g.medium` ran for 362 seconds at $0.03974 per hour in Ohio.
Estimated compute cost was $0.0040. The instance and its volume were removed. [AWS EC2 pricing](https://aws.amazon.com/ec2/pricing/on-demand/)

### Repeated Keys in Quality-4 Copies

On 256 four-KiB `citm_catalog` chunks, match search used 56,099,426 M1 Pro instructions at `ca6ff8f`. Closing the blocks used 28,946,250.
The counters include the instructions that read them. Of 15,751 full comparisons from a hash row, only 14 checked a source twice within one search.
The encoder also inserted 971,070 positions into its hash tables outside its 70,826 searches.

One trial checked the bounds once per copied range. A second trial also combined writes to the same four-position row.
Eight equal bytes give four identical five-byte keys. During a copy, the encoder can write the last four positions directly.
Each pair below encoded 256 distinct chunks once per build. The builds alternated order after each group of 16 chunks. [Instructions, cycles, and sizes](results/c307-brotli-q4-matched-range-m1.csv)

| Input | Change | Instructions versus `ca6ff8f` | Cycles versus `ca6ff8f` |
| --- | --- | ---: | ---: |
| `citm_catalog` | Check the range once | −13.66% | +2.74% |
| `citm_catalog` | Also combine repeated keys | −17.77% | −10.35% |
| `ooffice` | Also combine repeated keys | −0.36% | +0.41% |

Both builds produced identical bytes for each timed input. Google decoded all 512 distinct streams.
The production change applies this optimization to contiguous copied ranges in the short quality-4 table.
Across all 174 size comparisons, its one-call and session outputs matched `ca6ff8f` byte for byte on 101,706 chunks.
Every total met its Google size limit. [Sizes and counts for all three qualities](results/c307-brotli-matched-range-sizes.csv)

On the same `citm_catalog` rotation, rscodec combined 554,517 position inserts into 30,470 writes. This saved 524,047 table updates.
Rscodec made 517,119 updates in total. Burli quality 5 made 1,047,808. Google recovered all 256 burli streams. [Searches, copies, literals, and sizes](results/c307-brotli-q4-citm-match-counts.csv)

Burli made 1,414 more copy commands and encoded 7,714 fewer input bytes as literals. Its output totaled 73,583 bytes against rscodec's 75,426.
A saving of 1,844 bytes would put rscodec below burli quality 5 on this input.
At that size, the earlier timings select mbrotli quality 5 on Xeon and quality 7 on Graviton4 for both operations. [Rival sizes and timings](results/c307-brotli-all-qualities-962a134.csv)

### What a Short Copy and the Following Command Cost

The decoder read the saved `citm_catalog` streams one compressed byte at a time. It recorded the input bit and output byte at each command start.
Burli copied 8,441 bytes that rscodec emitted as literals. Rscodec copied 727 bytes that burli emitted as literals.
Of 1,510 burli copies wholly inside rscodec literal runs, 760 copied four bytes and 636 copied five.

The comparison selected 709 disjoint ranges where burli inserted a two- to seven-byte copy and both encoders resumed copying at the same output byte.
Each range includes the following command. Both encoders inserted and copied the same lengths in that command.
The decoder counted the bits between the shared output boundaries in each actual stream. [Offsets and encoded costs for each range](results/c307-brotli-q4-citm-command-bits.csv)

Burli used 68,563 bits across the ranges. Rscodec used 80,332. Burli used fewer bits in 697 ranges, more in seven, and the same in five.
The 11,769-bit difference uses each stream's own prefix codes. A change to rscodec's parse must rebuild those codes to establish the resulting size.

### Short Dictionary Words at Quality 4

At `3e24f46`, rscodec searched each of the 709 copy positions above and returned no match there.
Burli took 441 copies from the static Brotli dictionary. Each dictionary word had four to seven bytes.
Of the 268 backward copies, 82 used an older distance in rscodec's cache.
The other 186 had different five-byte hash keys at their source and destination. [Sources and bit differences for all 709 ranges](results/c307-brotli-q4-citm-copy-sources.csv)

| Burli copy source | Ranges | Bits saved by burli, including the following command |
| --- | ---: | ---: |
| Static dictionary | 441 | 8,791 |
| Backward copy outside the cache, with different keys | 186 | 2,601 |
| Second, third, or fourth distance in rscodec's cache | 82 | 377 |

The short quality-4 finder previously checked only the dictionary slot for words of eight bytes or more.
The first trial also checked the short-word slot. On `canada`, 862 of its 865 copies from that slot encoded four decimal digits.
The second trial required five copied bytes in the short slot. The third accepted four-byte copies there unless all four bytes were decimal digits.
All three trials rebuilt the prefix codes. Four decoders recovered all 768 inputs from each trial.

| Quality 4, 256 four-KiB chunks | At `3e24f46` | Both slots | Five-byte minimum in the short slot | Exclude four decimal digits in the short slot | Burli quality 5 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `citm_catalog` | 75,426 | 73,265 | 73,972 | 73,165 | 73,583 |
| `canada` | 304,423 | 305,814 | 304,423 | 304,416 | 304,820 |
| `ooffice` | 676,247 | 676,237 | 676,241 | 676,237 | 677,078 |

The encoder takes the third rule. Across 58 quality-4 cases, 46 totals fell, nine stayed equal, and three grew by at most 201 bytes.
All 58 passed their Google size limits. Rscodec, Google, mbrotli, and burli decoded all 33,902 streams to their inputs. [All quality-4 sizes](results/c307-brotli-q4-short-dictionary-sizes.csv)
With 4 KiB input pieces and output buffers, each session produced the bytes of its one-call stream.

On each release host, the sizes change the fastest eligible rival in 12 one-call cases and 11 session cases in the saved first-pass times.
For four-KiB `citm_catalog`, that rival becomes mbrotli quality 5 on Xeon and quality 7 on Graviton4 in both calling modes. [Saved rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

On the M1 Pro, the shipped build encoded that rotation in 8,698,000 ns at quality 4. Mbrotli quality 5 took 11,710,584 ns and wrote 71,527 bytes.
Rscodec took 25.73% less time. Each encoder ran once in the same process. Google decoded all 512 streams outside the timers.

### Graviton4 Comparison List for `4ff8229`

The list covers all 174 one-call cases and three quality-4 sessions. Each row gives the expected stream totals for both encoders.
Each rival had the fastest saved first-pass time among the configurations eligible at the current rscodec size.
Where every rival produced more bytes, the comparison uses the smallest rival size. [Comparison list](results/c307-brotli-4ff8229-graviton4-screen-plan.csv) · [Saved host timings](results/c307-brotli-all-qualities-962a134.csv)

For each input and chunk size, run the distinct configurations in one process with repeated `--vs` options.
The one-call cases share 124 rival rotations across the 174 rscodec rotations. The three sessions add six rotations.
The 304 rotations took 31.88 seconds in total at the earlier revision. This estimates encoding time for one pass.
Release qualification requires eight stack positions in the shipped and native builds on both hosts.

Build the executable with `cargo bench --locked --bench brotli --no-run`. Set `bench` to the executable path that Cargo prints.
The runner checks each output size against the comparison list and writes the verified timings to standard output.

```sh
python3 -I benches/brotli/screen.py "$bench" benches/results/c307-brotli-4ff8229-graviton4-screen-plan.csv
```

### Graviton4 Results for `4ff8229`

On December 9, 2026 UTC, the shipped build ran once at one stack position on a one-core `c8g.medium`.
Rscodec took less time in 117 of 174 one-call cases. In 41 cases it took more than 5% longer than the selected rival.
Quality 4 won 41 of 58 cases, quality 5 won 36, and quality 6 won 40. [Paired sizes and times](results/c307-brotli-4ff8229-graviton4-screen.csv)

| One-call chunk size | Cases | Rscodec faster | Rscodec more than 5% slower |
| --- | ---: | ---: | ---: |
| 512 B | 45 | 43 | 2 |
| 4 KiB | 45 | 30 | 9 |
| 64 KiB | 45 | 28 | 12 |
| 1 MiB | 39 | 16 | 18 |

| Quality-4 session | Mbrotli quality | Rscodec time (ms) | Mbrotli time (ms) |
| --- | ---: | ---: | ---: |
| `citm_catalog`, 4 KiB | 7 | 8.294 | 10.806 |
| `canada`, 4 KiB | 5 | 27.808 | 32.603 |
| `webster`, 64 KiB | 5 | 20.324 | 19.417 |

At quality 4, the two 1 MiB `sao` chunks took 77.680 ms against 51.060 ms for mbrotli quality 5.
The two `ooffice` chunks took 65.697 ms against 44.316 ms for the same rival. These rotations had the two largest time losses.

All 304 timed rotations matched their expected output sizes. Google decoded all 159,956 streams to their inputs outside the timers.
Encoding took 31.07 seconds. The full screen took 33.20 seconds of the 60-second allowance.
The host ran for 340 seconds at $0.03974 per hour in Ohio. Estimated compute cost was $0.0038. The instance terminated and AWS deleted its disk.

### Quality 4 on Large Binary Inputs

A trace compared the two 1 MiB `sao` chunks before and after the four-byte key entered the initial match table.
At `0db1257`, both chunks switched to literal-only coding after 64 KiB. Their parsed prefixes used 7,307 commands in total.
At `92285bd`, the extra four-byte matches made the parse cheaper in estimated bits. Both chunks kept the parse to the end.
At `4ff8229`, they used 132,527 commands. The output fell from 1,627,782 bytes at `0db1257` to 1,535,519 bytes.
The two `ooffice` chunks used copies throughout at all three revisions.

Two trials tested the literal-only decision. Removing the cost comparison at 64 KiB changed only the two `sao` streams among 26 large streams.
Their total rose to 1,622,643 bytes. One M1 Pro rotation took 17.808 ms against 14.560 ms for the newly eligible mbrotli quality 2.
Applying the original cost comparison after 4 KiB exceeded three Google limits. They were 64 KiB `sao` and both large `osdb` cases. [Trial sizes and limits](results/c307-brotli-q4-binary-trials.csv)

A third trial kept the copies. It used the high six bits of the preceding byte to select a code for each remaining literal.
The encoder collected these counts as input arrived. The total fell to 1,508,351 bytes.
A four-byte fallback lookup on binary words reduced the total to 1,496,348 bytes. These words have a high bit set in the first four bytes.
The fallback still considered a fifth byte when it matched. Two of thirteen large size totals grew. The `mr` total grew by 335 bytes and `osdb` by 108.
All thirteen passed their limits. Rscodec, Google, mbrotli, and burli recovered each of the twelve changed streams.
Fragmented input and 63-byte output buffers gave the one-call bytes. [All trial sizes](results/c307-brotli-q4-binary-trials.csv)

Each entry below gives milliseconds for one M1 Pro rotation of the two 1 MiB `sao` chunks.
The comparison uses the fastest eligible rival from the saved Graviton4 first pass at each trial size.
The first row gives the encoder's own time with the shipped settings. The trials use the same benchmark and settings.

| Quality-4 encoder | Output bytes | One call (ms) | One-call rival (ms) | Session (ms) | Session rival (ms) |
| --- | ---: | ---: | --- | ---: | --- |
| `4ff8229` | 1,535,519 | 73.990 | — | 70.513 | — |
| Copies with high-bit literal contexts | 1,508,351 | 69.384 | mbrotli Q10 · 1,187.717 | 68.079 | mbrotli Q6 · 57.001 |
| High-bit literal contexts and four-byte fallback | 1,496,348 | 81.364 | mbrotli Q10 · 1,184.112 | 78.388 | mbrotli Q7 · 103.737 |

The combined trial took less time than both eligible rivals. Its own time increased by 9.97% in one call and 11.17% in a session.
On the `ooffice` control, the combined trial took 65.292 ms against 38.997 ms for mbrotli quality 5. The current encoder took 58.642 ms.
The trials changed development builds only. An overlapping test suite prevented a timing conclusion for the four-byte primary-key trial.

### Compare the Five-Byte Key in One Word

The quality-4 parser checks a five-byte key after some misses in the long match table.
On the two 1 MiB `sao` chunks, 79,805 of 1,210,061 such lookups supplied a copy candidate.
On `ooffice`, 90,924 of 849,433 supplied a candidate. Both positions have eight readable bytes when the finder runs.
The encoder compares the low five bytes of two words. The lookup already needs the current word to calculate the hash.

| Two 1 MiB chunks on M1 Pro | Instructions saved | Cycles saved | Previous time (ms) | Revised time (ms) |
| --- | ---: | ---: | ---: | ---: |
| `sao` | 4.85% | 10.88% | 64.949 | 57.688 |
| `ooffice` | 3.80% | 4.80% | 56.135 | 53.437 |

Each encoder ran one one-call rotation per input in the same process. The order reversed for `ooffice`.
Both used the same compiler, overflow checks, 64-byte buffer alignment, and initial output fill. [Counters and times](results/c307-brotli-q4-probe-word-m1.csv)
All 26 one-MiB streams at quality 4 matched `4ff8229` byte for byte. The other 161 size cases use a different search or finish before the long table starts.
Input pieces of 1, 4,094, 1, and 4,097 bytes with 63-byte output buffers reproduced all 26 streams.
Rscodec, Google, mbrotli, and burli decoded each stream to its input.

### Quality 5 on 64 KiB Binary Inputs

The two largest quality-5 one-call losses on Graviton4 were `osdb` and `ooffice`.
Each rotation used a retained encoder and the first sixteen 64 KiB chunks of the file.
At the same output-size limit, mbrotli quality 6 took 17.119 ms on `osdb` and 25.324 ms on `ooffice`.
Rscodec took 24.733 ms and 36.297 ms. [Graviton4 measurements](results/c307-brotli-4ff8229-graviton4-screen.csv)

A separate pass counted the work at `4d35e0c`. A recent distance is one of the four copy distances that the encoder remembers.
A tag identifies a possible match in a hash row. The search stops when it reaches a position from an earlier stream.

| Count per rotation | `ooffice` | `osdb` |
| --- | ---: | ---: |
| Match searches | 596,855 | 416,223 |
| Recent distances in reach | 2,386,686 | 1,664,175 |
| Recent distances tested before any match | 2,220,525 | 1,557,259 |
| Tagged searches that reached an earlier stream | 221,792 | 185,867 |
| Histogram updates with a new count below 512 | 973,579 of 973,910 | 815,187 of 815,261 |

At `4d35e0c`, C306, Google, mbrotli, and burli each recovered all 67,804 quality-5 and quality-6 inputs in the 116 size cases.
Each case reproduced its saved size and passed its Google limit. [Corpus cases and sizes](results/c307-brotli-4ff8229-graviton4-screen-plan.csv) · [Google limits](results/c307-brotli-matched-range-sizes.csv)

### First Block of the 13-Context Literal Model

All 32 quality-5 `ooffice` and `osdb` chunks at 64 KiB built the plain and 13-context models. Every chunk selected the plain model.
Both 1 MiB chunks of each file selected 13 contexts. For each file, the first short and long chunks start with the same 4 KiB.
All sixteen 64 KiB `dickens` chunks selected 13 contexts.

The original splitter starts with 512 literals. A trial raised the minimum to 6,656 literals for every block of the 13-context model.
This added 5,243 bytes to the two 1 MiB `ooffice` streams at quality 5. A second trial used 6,656 literals only for the first block.
Each later block used the original split rule. This reduced the increase on `ooffice` to 309 bytes.

| Quality-5 rotation | Previous bytes | Larger blocks throughout | Larger first block |
| --- | ---: | ---: | ---: |
| `ooffice`, 64 KiB | 583,847 | 583,847 | 583,847 |
| `osdb`, 64 KiB | 418,120 | 418,120 | 418,120 |
| `dickens`, 64 KiB | 393,962 | 393,740 | 393,740 |
| `ooffice`, 1 MiB | 1,054,371 | 1,059,614 | 1,054,680 |
| `osdb`, 1 MiB | 679,833 | 682,987 | 679,915 |
| `xml`, 1 MiB | 257,096 | 257,024 | 257,146 |

The larger first block changed 24 of the 56 size totals that use this model. All 56 passed their Google limits.
The other 118 cases either use quality 4 or end before the 13-context model starts. Across all three qualities, all 174 limits passed.
In the saved Xeon and Graviton4 comparisons, three cases selected a slower eligible rival in both calling modes. All other rival selections stayed the same.

Of 518 streams that could change, 35 changed at each quality. C306, Google, mbrotli, and burli recovered every input.
Input pieces of 1, 4,094, 1, and 4,097 bytes with 63-byte output buffers reproduced all 518 one-call streams. [Size limits and changed stream counts](results/c307-brotli-first-context-block-sizes.csv)

### Combined Quality-5 Results on M1 Pro

The encoder compares four bytes at each recent distance and rejects a mismatch in the first two.
After an input of at least 64 KiB, reset clears the counts of the short hash rows at qualities 5 and 6.
This removed all 221,792 searches that reached an earlier stream on `ooffice` and all 185,867 on `osdb`.
The third change gives the 13-context literal model a larger first block. Both calling modes reproduced the expected bytes for all 101,706 corpus streams.

| One-call change from `4d35e0c` | `ooffice` time saved | `osdb` time saved |
| --- | ---: | ---: |
| Compare the prefix at recent distances | 6.17% | 3.32% |
| Clear the short row counts after a large input | 10.08% | 5.27% |
| Enlarge the first block of the 13-context model | 2.93% | 4.10% |
| All three changes | 16.01% | 11.47% |

Each comparison encoded sixteen 64 KiB chunks once per build. The order reversed after each group of four chunks. All target streams matched byte for byte.
The combined encoder also used 3.46% fewer instructions on `ooffice` and 5.18% fewer on `osdb`.
The process monitor observed other Codex activity during the combined comparison. It observed no concurrent build or test during its samples.

Precomputed histogram weights increased instructions by 1.33% and 1.56%. The encoder keeps the original calculation.
In a diagnostic build, omitting the unused 13-context model saved 17.18% and 19.05% of one-call time at the two target sizes.
The two 1 MiB controls from each file use that model. Across parsing, splitter feeding, block closing, and emission, parsing accounted for 61% and 63% of instructions.

| Calling mode | Input | Combined Q5 (ms) | mbrotli Q6 (ms) | Extra time |
| --- | --- | ---: | ---: | ---: |
| One call | `ooffice` | 29.457 | 24.547 | 20.0% |
| One call | `osdb` | 19.733 | 15.633 | 26.2% |
| Session | `ooffice` | 32.563 | 24.261 | 34.2% |
| Session | `osdb` | 24.505 | 16.826 | 45.6% |

The repository benchmark ran each pair in one process at one stack position. Google recovered every input.
A compiler appeared immediately after the `ooffice` session comparison. The release gate still requires both builds on Xeon and Graviton4 at eight stack positions. [Local counters, sizes, and times](results/c307-brotli-q5-binary-m1.csv)

### When Quality 5 Starts Its Long Match Table

At `2c5fc76`, a 64 KiB quality-5 session filled part of the long match table. Every search in that session used the short table.
Quality 5 now starts filling the long table at 64 KiB and switches to it at 128 KiB. Each input split makes the same switch.
The same change at quality 6 exceeded two Google size limits. The `reymont` rotation exceeded its limit by 63 bytes and `xml` by 29 bytes.
Quality 6 keeps its 64 KiB switch. [Size totals for both trials](results/c307-brotli-128k-switch-sizes.csv)

At quality 5, 24 of the 26 one-MiB streams changed. C306, Google, mbrotli, and burli recovered all 26 inputs.
Input pieces of 1, 4,094, 1, and 4,097 bytes with 63-byte output buffers reproduced each one-call stream.
The other 33,876 quality-5 streams matched `2c5fc76` in both calling modes. With the existing quality-4 and quality-6 results, all 174 size limits passed.

On M1 Pro, the two builds alternated after each group of four chunks. Each session used 4 KiB input and output pieces.

| 64 KiB input, 16 chunks | Session at `2c5fc76` | Session with 128 KiB switch | Time saved | Instructions saved |
| --- | ---: | ---: | ---: | ---: |
| `ooffice` | 33.151 ms | 29.861 ms | 9.93% | 6.56% |
| `osdb` | 22.976 ms | 19.667 ms | 14.41% | 8.82% |

The repository benchmark then compared the new encoder directly with mbrotli. Each pair ran once in the same process at one stack position.
On 1 MiB `dickens`, the new size made mbrotli quality 7 eligible. The rscodec session took 13.99% less time.
Both 64 KiB cases still exceeded the 5% limit. [Paired session times and counters](results/c307-brotli-q5-session-table-m1.csv)

| Session input | rscodec Q5 | Eligible mbrotli | rscodec time change from mbrotli |
| --- | ---: | ---: | ---: |
| `ooffice`, 64 KiB | 31.488 ms | 25.967 ms (Q6) | +21.26% |
| `osdb`, 64 KiB | 25.573 ms | 16.174 ms (Q6) | +58.11% |
| `dickens`, 1 MiB | 56.702 ms | 65.923 ms (Q7) | −13.99% |

### Bounded Replay of the Literal Model

At `232e2c0`, each of the 32 quality-5 `ooffice` and `osdb` chunks at 64 KiB selected the plain literal model.
Each had a byte in its first 4 KiB that cannot occur in UTF-8. None of the short chunks that selected 13 contexts met both conditions.
When the initial test would start 13 contexts on such a prefix, the encoder defers that work. A longer block can use both models.

The first trial waited for 65,536 literals and commands. It then applied the first-window cost prediction after replay caught up.
At quality 5, this discarded the 13-context model on both 1 MiB rotations. `ooffice` grew by 14,575 bytes and `osdb` by 15,072 bytes.
The final schedule starts replay after the first 64 KiB window. A model that catches up competes on the cost of the whole block.
Both large rotations reproduced their previous streams. At 1 MiB, one `mr` stream shrank at each quality. The rotations saved 879 bytes at quality 5 and 682 at quality 6.
The saved Xeon and Graviton4 times still select mbrotli quality 10 for `mr` in both calling modes. [Previous, trial, final, and Google sizes](results/c307-brotli-deferred-model-sizes.csv)

All 174 size limits passed. Of the 777 streams at 64 KiB and 1 MiB, 775 matched `232e2c0` byte for byte.
C306, Google, mbrotli, and burli recovered both changed inputs. Input pieces of 1, 4,094, 1, and 4,097 bytes reproduced all 777 streams with 63-byte outputs.
The other 90 cases end by 4 KiB, before either the model decision or the new read-ahead limit.

The cursor spends one unit to count a literal or cross a command. Each new parsed literal or completed command pays for at most two such units.
Finishing a block uses only complete models. In a trace of 368,108 public calls, a 96 KiB binary block finished during replay and decoded correctly.
An explicit flush at 96 KiB also completed during replay. Both 1 MiB `ooffice` and `osdb` inputs completed replay and selected 13 contexts.

With 3 MiB of input and a 63-byte output, the first prototype could read several blocks ahead. One later call read zero bytes and replayed 69,857 items.
The session now admits at most 4,417 bytes ahead of the parser. In the same run, calls that read zero bytes replayed zero items.
A one-byte input call can release earlier lookahead. The largest such call in the binary-record trace replayed 408 items.
The binary records use the input generator of `a_full_output_leaves_later_blocks_with_the_caller`.
That test failed at `232e2c0` and passed with the cap. [Work per call and model choices](results/c307-brotli-replay-work.csv)

On M1 Pro, the encoder retired 12.32% fewer instructions on 64 KiB `ooffice` and 13.78% fewer on `osdb` in one call.
In sessions it retired 12.33% and 13.64% fewer instructions. The `ooffice` session took 28.682 ms against 33.745 ms at `232e2c0`.
Each pair alternated after four chunks and verified equal output. The monitor saw system scanning, rustdoc, or a compiler during the other three comparisons.
Their elapsed times are provisional. [Paired counters and timing conditions](results/c307-brotli-replay-m1.csv)

### Deeper Short Match Rows at Quality 5

Quality 5 previously kept 16 positions in each of 16,384 short hash rows. It now keeps 32 in each of 8,192 rows.
This keeps 262,144 positions and saves 32 KiB of row counts. The caller lends 2,283,800 words, down from 2,291,992.
Buffers sized for the previous encoder also produced the same streams at windows 10, 22, and 24.

Across the 58 quality-5 rotations, 47 totals fell, eight stayed equal, and three rose. All 58 met Google's size limit.
The other 116 size limits also passed. Of 33,902 quality-5 streams, 4,236 changed from the encoder with bounded replay.
C306, Google, mbrotli, and burli recovered every changed input. Sessions with fragmented input and 63-byte outputs reproduced all 33,902 one-call streams. [Sizes and changed streams](results/c307-brotli-q5-deeper-rows.csv)

| 64 KiB input, 16 chunks | Previous Q5 bytes | Current Q5 bytes | mbrotli Q6 bytes | Fastest eligible mbrotli in saved host times |
| --- | ---: | ---: | ---: | --- |
| `ooffice` | 583,847 | 583,244 | 583,250 | Q7 on Graviton4, Q8 on Xeon |
| `osdb` | 418,120 | 417,771 | 418,004 | Q9 on both hosts |

At these sizes, mbrotli quality 6 exceeds both output totals. Each host and calling mode selects its fastest eligible rival from 18 saved configurations.
On Graviton4, the selection changed in 12 one-call cases and 13 sessions at quality 5. On Xeon it changed in 13 and 14. [Saved rival sizes and times](results/c307-brotli-all-qualities-962a134.csv)

On M1 Pro, each input and calling mode ran once in one process at one stack position. Google decoded each output outside the timer.
The table shows the time against the rival selected by the Graviton4 measurements.

| 64 KiB input | Calling mode | rscodec Q5 | mbrotli | Rscodec time change |
| --- | --- | ---: | ---: | ---: |
| `ooffice` | One call | 25.895 ms | 31.887 ms (Q7) | −18.79% |
| `ooffice` | Session | 25.860 ms | 31.110 ms (Q7) | −16.88% |
| `osdb` | One call | 16.500 ms | 27.145 ms (Q9) | −39.22% |
| `osdb` | Session | 27.312 ms | 26.658 ms (Q9) | +2.45% |

Another process ran during the one-call `ooffice` comparison. Its elapsed times are provisional. The monitor saw no competing work during the other three comparisons.
Against the Xeon-selected mbrotli quality 8, the Mac `ooffice` session took 24.43% less time.
A 512-byte `reymont` rotation took 2.62% longer than mbrotli quality 7 in one call. A compiler overlapped the 1 MiB `ooffice` control. [Raw times and observed processes](results/c307-brotli-q5-deeper-m1.csv)

The Graviton4 comparison list covers all 174 one-call cases and the two 64 KiB quality-5 sessions.
It requires 291 distinct rotations. Earlier host times put encoding at about 31.45 seconds for one pass.
Release qualification requires eight stack positions per host and build. [Comparison list](results/c307-brotli-q5-deeper-graviton4-plan.csv)

### Graviton4 Results for `854e4ed`

On December 9, 2026 UTC, the shipped build ran once at one stack position on a one-core `c8g.medium` in Ohio.
It won 123 of 174 one-call cases. In 45 cases, it took more than 5% longer than the selected rival.
Quality 4 won 36 of 58, quality 5 won 44, and quality 6 won 43. [All paired results](results/c307-brotli-854e4ed-graviton4-screen.csv)

| One-call chunk size | Cases | Rscodec faster | Rscodec more than 5% slower |
| --- | ---: | ---: | ---: |
| 512 B | 45 | 42 | 2 |
| 4 KiB | 45 | 32 | 9 |
| 64 KiB | 45 | 37 | 7 |
| 1 MiB | 39 | 12 | 27 |

| Quality-5 session, 64 KiB | rscodec | Eligible mbrotli | Rscodec time saved |
| --- | ---: | ---: | ---: |
| `ooffice` | 30.523 ms | 37.213 ms (Q7) | 17.98% |
| `osdb` | 19.868 ms | 26.020 ms (Q9) | 23.65% |

Both binary cases also won in one call. The largest losses came at quality 4 with 1 MiB chunks.
The two `sao` chunks took 118.269 ms against 51.956 ms for mbrotli quality 5. The two `ooffice` chunks took 100.967 ms against 46.004 ms.

All 291 timed rotations matched the planned sizes. Google recovered all 158,308 streams. Encoding took 32.72 seconds. The screen finished in 34.87 seconds.
The single-job build took 3 minutes 49 seconds. AWS recorded 359 seconds from launch to shutdown at $0.03974 per hour.
Estimated compute cost was $0.00396. The runner confirmed removal of the instance and its disk.

### One Match Table at Quality 4

Quality 4 uses one tagged table with 32,768 rows and 16 positions per row. A search checks the last distance before the table.
A block over 64 KiB can use the existing 13-context literal model. New input pays for replay of the earlier commands and literals.
The word workspace fell from 1,942,294 to 1,519,383 words. At window 22, both builds use 4,592,696 workspace bytes in the separate byte buffer.

Qualities 5 and 6 use six-byte long keys on prefixes of printable ASCII where letters and spaces outnumber digits.
Other prefixes use five-byte long keys. Both qualities keep four-digit dictionary words as literals on printable prefixes.
All 174 size limits passed. The total fell by 432,573 bytes across 101,706 streams from the same inputs at `854e4ed`.
C306, Google, mbrotli, and burli recovered all 33,292 changed streams. Input pieces of 1, 4,094, 1, and 4,097 bytes with 63-byte output buffers reproduced them. [Size limits and changed stream counts](results/c307-brotli-tagged-table-sizes.csv)

The M1 Pro ran one rotation per encoder in each pair at one stack position. Google decoded each stream outside the timer.
The rivals come from the saved Graviton4 comparison at the revised sizes. Sessions used 4 KiB input and output buffers.

| Operation | Input | Chunk | Quality | rscodec | Rival | Rival time |
| --- | --- | ---: | ---: | ---: | --- | ---: |
| Session | `osdb` | 1 MiB | 4 | 37.816 ms | mbrotli 7 | 51.918 ms |
| Session | `sao` | 1 MiB | 4 | 56.268 ms | mbrotli 9 | 154.130 ms |
| Session | `ooffice` | 1 MiB | 4 | 65.997 ms | mbrotli 7 | 91.414 ms |
| One call | `twitter` | 4 KiB | 4 | 15.474 ms | mbrotli 7 | 15.492 ms |
| One call | `dickens` | 1 MiB | 5 | 52.301 ms | mbrotli 7 | 57.120 ms |
| One call | `reymont` | 1 MiB | 4 | 48.214 ms | burli 5 | 30.831 ms |

The monitor observed Python activity in four pairs. The `twitter` times differed by 0.12%.
On `reymont`, burli wrote 561,690 bytes and rscodec wrote 562,567. The release comparison remains open on Xeon and Graviton4. [Times and output sizes](results/c307-brotli-tagged-table-m1.csv)

### Long Keys in Printable Text

Quality 4 can use six-byte keys after 128 KiB. It reads the preceding 512 bytes once. Qualities 5 and 6 use their initial sample.
A printable sample keeps the shorter key when digits equal or outnumber letters and spaces, and five consecutive digits occur.
This distinguishes decimal runs from adjacent short coordinates in `reymont`.

All 174 size limits passed. Eight totals fell by 64,234 bytes altogether against `ebda500`. The other 166 totals and all their streams matched.
At quality 4, two 1 MiB `reymont` chunks fell from 562,567 to 536,789 bytes. Mbrotli quality 6 wrote 530,756 bytes.
C306, Google, mbrotli, and burli recovered all 13 changed streams. Fragmented input and 63-byte output reproduced all 101,706 one-call streams. [Changed cases](results/c307-brotli-long-text.csv)

Five streaming tests passed on 32-bit Wasmtime. Google recovered three streams longer than 4 GiB, one per quality.
In a separate build, the match finder admitted copies beyond the declared window. Google rejected the quality-4 text stream with a 10-bit window.

### Brotli Match Ranges and Tree Weights

The match finder checks the end of a copied range once. Hash widths stay constant or increase as the stream advances.
The Huffman builder keeps its two queues. A 32-bit sort key holds a frequency and a ten-bit symbol.
A meta-block holds at most 1 MiB. Even 704 leaves raised to that weight have a sum below the queue sentinel.

On the M1 Pro, an encoder that owns two vectors fell from 33,824 to 28,192 bytes, excluding their buffers.
All 101,706 one-call streams and their fragmented encodes matched `0270357`. All 174 size limits passed.

Across two 1 MiB chunks, moving the range check reduced retired instructions by 2.48% on quality-4 `mozilla` and 8.76% on quality-5 `xml`.
With the smaller tree weights, quality-4 `canada` used 0.57% fewer cycles at 4 KiB. Quality-5 `xml` used 1.45% fewer at 1 MiB.
Quality-5 `dickens` used 0.19% more at 512 B. Each pair ran once. The CSV identifies other processes observed during each pair.

Three trials shared DEFLATE's in-place Huffman builder. Each reproduced every stream. Sorting small weights into buckets and directly sizing four-symbol trees gave separate controls.
All three increased cycles on 512 B `dickens` by at least 2%. The encoder keeps the two-queue builder.

On 4 KiB `canada`, 189,369 of 414,130 searches found only positions from a previous stream. Clearing the rows saved 3.99% of cycles there.
The same trial increased cycles by 4.74% on 64 KiB `osdb`. A stream number in each row increased cycles by 19.74% on 1 MiB `mozilla`.
The encoder keeps its existing reset policy. [Paired counters, sizes, and elapsed times](results/c307-brotli-match-and-tree-m1.csv)

Four quality-4 one-call comparisons used the new encoder on M1 Pro. Each ran one rotation at one stack position. Google decoded each stream.
On two 1 MiB chunks, `reymont` took 43.329 ms against mbrotli's 42.833 ms. The difference was 1.16%.
The larger losses were `dickens` at 51.006 ms against 39.073 ms, and `mozilla` at 26.031 ms against 14.039 ms.
On 256 chunks of 4 KiB, `canada` took 46.558 ms against burli's 19.764 ms. The process monitor recorded no competing work in these four pairs. [Times and encoded sizes](results/c307-brotli-compact-tree-rivals-m1.csv)

### Five-Byte Keys in Decimal Brotli Input

Quality 4 hashes the first 512 bytes with four-byte keys. A decimal sample selects five-byte keys for later positions.
Other inputs can select six-byte keys at 128 KiB. Early classification of all printable text increased the 1 MiB XML total by 4,221 bytes.

| Input | Chunk size | Bytes at `fb2136a` | Revised bytes | Changed streams |
| --- | ---: | ---: | ---: | ---: |
| `canada` | 4 KiB | 307,298 | 304,271 | 256 |
| `canada` | 64 KiB | 281,905 | 278,597 | 16 |
| `canada` | 1 MiB | 492,223 | 492,002 | 2 |
| `samba` | 4 KiB | 381,533 | 381,459 | 5 |

All 174 size limits passed. Fragmented sessions reproduced all 101,706 one-call streams.
The C306 decoder, Google, mbrotli, and burli recovered the original bytes from all 279 changed streams.

At 4 KiB, burli quality 5 wrote 304,820 bytes. Only mbrotli quality 5 of the two measured rivals met the revised size.
One M1 Pro rotation took 45.954 ms in one call and 47.474 ms in sessions. Mbrotli took 28.263 ms and 28.467 ms.
The process monitor observed another process during both 4 KiB comparisons.
At 64 KiB, one call took 27.271 ms against mbrotli's 19.786 ms, with no competing process observed. [Times and encoded sizes](results/c307-brotli-decimal-key-m1.csv)

### Remaining Graviton4 Comparisons at `f48c737`

The last Graviton4 screen at `854e4ed` had 45 one-call cases more than 5% slower than their rivals.
At the revised sizes, 23 retain the same rival. The selection used the first saved rotation of all 18 rival configurations for each input and operation.
The other 22 need a different rival. Each current host result remains open.

The comparison list starts with the largest previous loss among the 23. It runs 44 distinct configurations in 13 input groups.
Their recorded encoding times totaled 1.59 seconds on one Graviton4 core. Building, decoding the output, and process startup take additional time.
The list works with `benches/brotli/screen.py`. Its timing columns refer to `854e4ed`. [Comparison list](results/c307-brotli-f48c737-graviton4-prior-losses.csv)

The first case compares two 1 MiB `mozilla` chunks at quality 4 with mbrotli quality 5.
A single M1 Pro profile recorded 191 rscodec encoder samples. Match parsing accounted for 74, block splitting for 42, and prefix codes for 23.
Literal and command emission accounted for 20. Samply also recorded 152 mbrotli encoder samples. Other processes ran during profiling.

One trial visited histogram counts directly. On `mozilla`, it saved 6.40% of the instructions but used 3.38% more cycles.
It also used 2.35% more cycles on 512-byte `dickens`. The encoder keeps the existing bit mask. [Paired counters](results/c307-brotli-histogram-visit-m1.csv)

Doubling the minimum block length for the 13-context literal model left `mozilla` unchanged and added 1,213 bytes on `ooffice`.
Doubling it for the one-context literal model added 123 bytes on `mozilla`. Both comparisons used two 1 MiB chunks at quality 4.

### Smaller Brotli Encoder Workspace

Each parsed command uses three words. Its literal count and command symbol share one word. Each match table row uses a one-byte insertion cursor.
The two changes reduce the workspace of every encoder at the same quality and window size.

| Quality | Previous `u32` words | Current `u32` words | Bytes saved per encoder |
| --- | ---: | ---: | ---: |
| 4 | 1,519,383 | 1,363,735 | 608 KiB |
| 5 | 2,283,800 | 2,097,432 | 728 KiB |
| 6 | 3,602,712 | 3,410,200 | 752 KiB |

All 174 Google size limits passed. All 101,706 one-call streams matched `f48c737` byte for byte. Fragmented input and 63-byte output buffers reproduced every stream.
Google also recovered more than 4 GiB at each quality. All 15 encoder tests passed on 32-bit Wasmtime.

On the M1 Pro, one paired rotation measured each change against its immediate predecessor.
Byte cursors used 4.35% fewer cycles on 1 MiB quality-6 `xml` and 1.23% more on 64 KiB quality-5 `mozilla`.
Writing plain literals in pairs used 2.58% fewer cycles on 1 MiB quality-4 `mozilla` and 0.52% fewer on 4 KiB `canada`. [Paired CPU counters](results/c307-brotli-workspace-m1.csv)

Quality 4 took 22.277 ms on two 1 MiB `mozilla` chunks. Mbrotli quality 5 took 14.610 ms.
On `canada`, the respective gaps were 13.48% for 4 KiB in one call, 14.03% for 4 KiB sessions, and 8.40% for 64 KiB in one call.
Spotlight was active during these four comparisons. Each timing covers one rotation at one stack position. [Both encoders’ sizes and times](results/c307-brotli-workspace-rivals-m1.csv)

An earlier trial skipped more hash positions after 1,024 bytes without a match. It exceeded two Google size limits on `mozilla`.
The excess was 6,575 bytes at 1 MiB quality 6 and 1,669 bytes at 64 KiB quality 5. The encoder keeps the previous search stride.

### Decimal Match Costs at Quality 4

Three trials used the same `canada` rotations. The third priced decimal literals at 3.5 bits each. The mean input entropy across the 4 KiB chunks was 3.50 bits per byte.

| Decimal match rule | 512 B output | 4 KiB output | 64 KiB output | 1 MiB output |
| --- | ---: | ---: | ---: | ---: |
| `f3bfd2f`, five-byte keys after byte 512 | 369,810 | 304,271 | 278,597 | 492,002 |
| Six-byte keys after byte 512 | — | 307,705 | 278,170 | — |
| Five-byte keys from the start | 372,630 | 303,076 | 278,169 | 491,869 |
| Five-byte keys from the start and 3.5-bit literal cost | 373,185 | 302,765 | 278,482 | 486,901 |

At 4 KiB, the third trial still wrote 366 bytes more than mbrotli quality 5. At 1 MiB, mbrotli quality 6 became the fastest eligible session rival in both saved host comparisons.
The trial passed all 58 quality-4 size limits and reproduced the one-call streams with fragmented input and 63-byte output buffers.
Rscodec, Google, mbrotli, and burli decoded all 2,243 changed streams to their original 5,220,352 bytes.

On the M1 Pro, the 1 MiB session beat mbrotli quality 6 by 14.61%. The 4 KiB one-call rotation still took 9.20% longer than mbrotli quality 5.
The trial also admitted faster rivals on 512-byte `reymont`. Against `f3bfd2f`, its one-call time grew by 9.72% and its session time by 11.09%.
The production candidate keeps its existing match keys and copy score. [Times for both encoders and the rivals](results/c307-brotli-decimal-cost-m1.csv)

### Stop Counting Brotli Repeats at the Model Limit

At quality 4, the repeat counter accounted for 29 of 158 encoder samples on 256 four-KiB `canada` chunks.
It checked all 1,047,296 six-byte positions. Every chunk had enough repeats to reject the signal model within its first 363 positions.
Checking the limit every 32 positions reduced the total to 70,528. This also lets the high-bit model stop at its own repeat limit.

| Quality-4 M1 Pro rotation | rscodec (ms) | mbrotli quality 5 (ms) | Difference in time |
| --- | ---: | ---: | ---: |
| 4 KiB `canada`, one call | 27.180 | 28.121 | −3.35% |
| 4 KiB `canada`, session | 27.537 | 28.714 | −4.10% |
| 64 KiB `canada`, one call | 21.199 | 18.737 | +13.14% |
| 1 MiB `mozilla`, one call | 21.900 | 13.107 | +67.08% |

Each result covers one rotation at one stack position. The process monitor recorded background CPU activity at the end. [Both trials and rival times](results/c307-brotli-repeat-rivals-m1.csv)

Against `f3bfd2f`, the grouped scan used 16.97% fewer cycles on 4 KiB `canada` and 11.05% fewer on 1 MiB `mozilla`.
The first trial checked after every match. It reduced cycles on `canada` by 14.74% and increased them on `mozilla` by 10.42%.
All 174 Google size limits passed with the grouped scan. All 101,706 one-call and fragmented streams matched `f3bfd2f`. [Paired CPU counters](results/c307-brotli-repeat-counters-m1.csv)

A separate size trial used one sync flush in each 1 MiB chunk. It chose the four-KiB boundary with the greatest reduction in estimated byte entropy.
Both sides had at least 64 KiB. Splitting saved 438 bytes on `mozilla`, leaving 793 bytes above mbrotli quality 5. It added 4,585 bytes on `ooffice`.
Google decoded all eight original and split streams. Continuous encoding across the same offsets reproduced the original bytes.
The encoder keeps its existing block boundaries. [Split positions and encoded sizes](results/c307-brotli-split-costs-m1.csv)

### Host Screen at `6aa423f`

On December 9, 2026 UTC, one `c8g.medium` and one `c8i.large` each ran all 174 cases in one call and in sessions.
The screen used the shipped build on CPU 0 at one stack position, and each configuration encoded its rotation once.
Each list selects the rival with the fastest saved first pass among the configurations eligible at the current rscodec size.
It also times a second eligible rival within 15% of the first, and mbrotli at the quality of rscodec.
Each of the 868 Graviton4 rows and 865 Xeon rows matched its expected output size. The screen took 78 seconds on each host.

| Host | Calling mode | Cases | Rscodec faster | More than 5% slower |
| --- | --- | ---: | ---: | ---: |
| Graviton4 | One call | 174 | 134 | 34 |
| Graviton4 | Session | 174 | 137 | 29 |
| Xeon 6975P-C | One call | 174 | 131 | 38 |
| Xeon 6975P-C | Session | 174 | 135 | 33 |

Of the 134 cases over 5%, quality 4 at 64 KiB held 45, one call at 1 MiB held 36, and quality-6 sessions at 64 KiB held 14.
At 64 KiB and 1 MiB, rscodec took a median 1.2 to 2.1 times the time of mbrotli at the same quality.
[Graviton4 list](results/c307-brotli-6aa423f-graviton4-screen-plan.csv) · [Graviton4 times](results/c307-brotli-6aa423f-graviton4-screen.csv) · [Xeon list](results/c307-brotli-6aa423f-xeon-screen-plan.csv) · [Xeon times](results/c307-brotli-6aa423f-xeon-screen.csv)

`perf stat` then counted one process for each encoder on eight cases. Each count includes the benchmark's output check.
The Graviton4 guest counted each event for 24% to 38% of the run, so its counts are estimates. The Xeon guest counted each event for the whole run.

| 1 MiB `dickens` on Xeon | Instructions per byte | Cycles per byte | Branch misses per KiB | L1 data misses per KiB |
| --- | ---: | ---: | ---: | ---: |
| rscodec quality 5 | 326.9 | 123.5 | 941.5 | 2,960.0 |
| mbrotli quality 5 | 256.1 | 89.6 | 871.1 | 2,933.9 |

Both encoders miss about the same number of branches, so branch misses do not explain the gap.
`perf record` gave the long `Tagged::find` 44% of the rscodec cycles on Graviton4 and 45% on Xeon for this case.
On Graviton4, 42% of the samples of `find` were at the instruction after the load of the position row, and 18% after the first candidate load.
In `tag_matches`, 98% of the samples were at the instruction after the load of the tag row. The Xeon shares in `find` were 19% and 27%.
Each search waits for three loads in a chain: the tag row, the position row, and the candidate bytes.
The quality-5 tables hold 5 MiB after 128 KiB of input, and each host core has a 2 MiB second-level cache. [Counters for all eight cases](results/c307-brotli-6aa423f-counters.csv)

### Prefetch the Hash Row of the Next Search

The parse loop now starts the loads of the tag row and the position row one search early.
Before each search it names the row of the next byte. When it takes a copy, it names the row at the end of the copy before it stores the copy's positions.
The change keeps each stream byte. On both hosts, all 174 one-call totals and stream hashes matched `6aa423f`. On the Mac, fragmented sessions with 63-byte output also matched.

One process linked the baseline and each changed build. Each build encoded the rotation of a cell in turn for nine rounds, with the order rotated.
The ratio divides the shortest round of the changed build by the shortest round of the baseline. Both hosts ran two trials on new instances.

| Row prefetch against `6aa423f`, median ratio | Graviton4 trial 1 | Graviton4 trial 2 | Xeon trial 1 | Xeon trial 2 |
| --- | ---: | ---: | ---: | ---: |
| 512 B, qualities 4, 5, 6 | 0.994, 1.002, 0.998 | 1.010, 1.005, 1.001 | 0.997, 1.000, 0.993 | 1.003, 1.005, 0.995 |
| 4 KiB, qualities 4, 5, 6 | 0.976, 0.999, 0.981 | 0.998, 1.000, 0.992 | 0.987, 0.988, 0.979 | 0.989, 0.993, 0.987 |
| 64 KiB, qualities 4, 5, 6 | 0.942, 0.981, 0.965 | 0.979, 0.988, 0.979 | 0.947, 0.982, 0.959 | 0.940, 0.977, 0.961 |
| 1 MiB, qualities 4, 5, 6 | 0.933, 0.881, 0.860 | 0.968, 0.914, 0.912 | 0.941, 0.913, 0.891 | 0.943, 0.898, 0.900 |

In trial 1, the four text inputs at 1 MiB and qualities 5 and 6 gave 0.805 to 0.860 on Graviton4 and 0.837 to 0.880 on Xeon.
On Graviton4, trial 1 had no cell above 1.017. Trial 2 had three above 1.03, and the largest was 64 KiB `sao` at quality 4 with 1.129.
On Xeon, 64 KiB `citm_catalog` at quality 6 gave 2.370 in trial 1 at both the shortest and the median round. The same cell gave 0.982 in trial 2.
The cause of that one result is unknown. The next largest Xeon ratios were 1.009 and 1.036.
On encoder-only counters for 1 MiB `dickens` at quality 5, the row prefetch used 18.4% fewer cycles on Graviton4 and 15.1% fewer on Xeon.
It retired 3.1% and 3.8% more instructions. [Paired times](results/c307-brotli-row-prefetch-paired.csv) · [Encoder counters](results/c307-brotli-row-prefetch-counters.csv)

Two further steps stayed out of the encoder. A prefetch of the two newest candidates took a median 2.7% longer than the row prefetch on Graviton4 and 2.0% longer on Xeon.
Naming the row at the end of a copy before the lazy step gave 0.995 on Graviton4 and 1.000 on Xeon, and 1.037 on Xeon at 1 MiB and quality 4.

Each screen ratio, multiplied by the trial 1 one-call ratio of its cell, gives a projection. It leaves about 100 of the 134 cases over 5%.
Quality 4 holds 61 of them. At 64 KiB, quality 5 took a median 9% to 11% longer than quality 4 and wrote 1.0% fewer bytes.
On 64 KiB `dickens` on Graviton4, quality 4 wrote 397,077 bytes in 32.5 ms. Mbrotli quality 6 wrote 397,051 bytes in 27.3 ms, so it is the rival.
Quality 5 wrote 390,935 bytes in 34.8 ms, which no mbrotli quality below 10 reaches. A projection is not a measurement: the next screen gives the counts.

### Host Screen at `d1e0455`

Both hosts ran the lists of the screen at `6aa423f` again with the row prefetch. Each stream has the same bytes, so each case kept its rival.
The screen used new instances, the shipped build, CPU 0, and one stack position.

| Host | Calling mode | Rscodec faster, before and after | More than 5% slower, before and after |
| --- | --- | --- | --- |
| Graviton4 | One call | 134 and 144 | 34 and 19 |
| Graviton4 | Session | 137 and 143 | 29 and 20 |
| Xeon 6975P-C | One call | 131 and 136 | 38 and 34 |
| Xeon 6975P-C | Session | 135 and 141 | 33 and 32 |
| Both | Both | 537 and 564 of 696 | 134 and 105 |

| Cases more than 5% slower at `d1e0455` | 4 KiB | 64 KiB | 1 MiB | All |
| --- | ---: | ---: | ---: | ---: |
| Quality 4 | 4 | 40 | 17 | 61 |
| Quality 5 | 6 | 4 | 11 | 21 |
| Quality 6 | 7 | 11 | 5 | 23 |

No 512 B case is over 5%. All 11 quality-6 cases at 64 KiB are sessions. `mozilla` holds 15 of the 105 cases, and `samba` and `osdb` hold 11 each.
[Graviton4 times](results/c307-brotli-d1e0455-graviton4-screen.csv) · [Xeon times](results/c307-brotli-d1e0455-xeon-screen.csv)

### Quality 6 Changes Tables at 128 KiB

Quality 6 changed from its short match table to its long one at 64 KiB. A session fills the long table from halfway to the switch.
So a 64 KiB session stored each of its positions in a table that it never searched. Quality 6 now changes tables at 128 KiB, as quality 5 does.

The change moves the bytes of the twelve quality-6 cells at 1 MiB that use the match search. Their total fell from 8,551,757 to 8,549,730 bytes.
`reymont` grew the most, by 0.297%. `sao` fell the most, by 0.183%. Each cell stays at or below its Google total, and the other 162 cells keep their hashes.
Fragmented sessions with 63-byte output gave the one-call bytes for all 174 cells. Rscodec, Google, mbrotli, and burli recovered all 26 quality-6 streams at 1 MiB.
The quality-6 session past 4 GiB passed in 19.9 seconds on the Mac.

One process on each host linked the baseline `d1e0455`, an identical control build, and the change. Each ran seven rounds in one call and in 4 KiB sessions.
The control gave a median ratio of 1.002 on Graviton4 and 1.000 on Xeon. Ninety percent of its 348 ratios were between 0.992 and 1.010.

| Quality 6 against `d1e0455`, median ratio and range | Graviton4 | Xeon |
| --- | --- | --- |
| Sessions at 64 KiB, 15 cells | 0.859, from 0.533 to 0.896 | 0.790, from 0.428 to 0.870 |
| One call at 1 MiB, 13 cells | 1.012, from 0.995 to 1.026 | 1.012, from 0.996 to 1.038 |
| Sessions at 1 MiB, 13 cells | 1.013, from 0.992 to 1.051 | 1.017, from 0.998 to 1.097 |
| One call and sessions at 4 KiB, and one call at 64 KiB | 1.000 to 1.002 | 1.002 to 1.005 |

The new sizes changed the fastest eligible rival of some 1 MiB sessions, so the next screen uses new lists.
[Paired times](results/c307-brotli-q6-switch-paired.csv) · [Graviton4 list](results/c307-brotli-q6-switch-graviton4-screen-plan.csv) · [Xeon list](results/c307-brotli-q6-switch-xeon-screen-plan.csv)

### Host Screen at `cb2bb20`

Both hosts ran the new lists once more at one stack position with the shipped build.

| Host | Calling mode | Rscodec faster | More than 5% slower at `d1e0455` and at `cb2bb20` |
| --- | --- | ---: | --- |
| Graviton4 | One call | 136 | 19 and 28 |
| Graviton4 | Session | 148 | 20 and 20 |
| Xeon 6975P-C | One call | 136 | 34 and 34 |
| Xeon 6975P-C | Session | 149 | 32 and 25 |
| Both | Both | 569 of 696 | 105 and 107 |

No quality-6 case at 64 KiB is over 5%. At `d1e0455`, eleven sessions were. Quality 6 at 1 MiB went from five cases to ten.
Quality 4 holds 65 of the 107 cases, quality 5 holds 22, and quality 6 holds 20.
The code of qualities 4 and 5 is the same in both screens. On Xeon, their count went from 51 to 50. On the one-vCPU Graviton4, it went from 31 to 37.
So one pass at one stack position on Graviton4 does not resolve cases within a few percent of the limit. The paired runs resolve about 1%.
[Graviton4 times](results/c307-brotli-cb2bb20-graviton4-screen.csv) · [Xeon times](results/c307-brotli-cb2bb20-xeon-screen.csv)

### Quality 4 With Fewer Candidates

Quality 4 holds 65 of the 107 cases over 5% at `cb2bb20`. Quality 5 takes a median 9% to 15% more time than quality 4 and writes up to 1.3% fewer bytes.
A probe tested whether a lighter search moves it below the rival curve. Each search compared only the 8 or the 4 newest tagged positions of its row.
The probe did not enter the encoder.

| Quality 4 probe, median of the one-call cells | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| 8 newest: bytes against `cb2bb20` | +0.01% | +0.16% | +0.70% | +1.40% |
| 8 newest: time on Graviton4, on Xeon | −0.5%, 0.0% | −1.6%, −1.2% | −5.6%, −5.8% | −7.4%, −8.3% |
| 4 newest: bytes against `cb2bb20` | +0.04% | +0.58% | +1.63% | +3.61% |
| 4 newest: time on Graviton4, on Xeon | −1.6%, 0.0% | −4.3%, −3.0% | −11.1%, −10.8% | −12.4%, −14.1% |

With 8 candidates, 1 MiB `canada` passed its Google total by 0.07%. With 4, 1 MiB `dickens` and `canada` passed theirs.
A projection multiplied each quality-4 time of the screen at `cb2bb20` by its paired ratio. It selected the fastest eligible rival at the new size from the saved first passes at `962a134`.
The saved rival times come from another run, so the counts compare the four options with each other and not with the screen.

| Quality-4 cases over 5% in the projection, of 58 | Graviton4 one call | Graviton4 session | Xeon one call | Xeon session |
| --- | ---: | ---: | ---: | ---: |
| Quality 4 at `cb2bb20` | 20 | 15 | 20 | 17 |
| 8 newest candidates | 20 | 17 | 23 | 20 |
| 4 newest candidates | 22 | 17 | 26 | 21 |
| The quality 5 parse | 9 | 5 | 8 | 5 |

A lighter candidate search loses more cases than it wins: the candidates are not the main cost of a search.
The quality 5 parse wins the most cases, because its bytes pass the range that mbrotli qualities 5 to 9 cover. [Paired times](results/c307-brotli-q4-candidates-paired.csv)

### Quality 4 With a Bucket Finder

A Mac profile at `a4a3724` put about 73% of quality-4 time in the match search. Most samples followed window loads of key matches that did not extend the best copy.
A trial finder stored each position with its eight data bytes, in buckets. A candidate loaded the window only when all eight bytes matched. The trial did not enter the encoder.

| Bucket finder at quality 4 | Cells over the Google limit, of 58 |
| --- | ---: |
| One entry for each hash, 2^17 or 2^18 entries | 20 |
| Two entries, 2^16 or 2^17 buckets | 16 |
| Four entries, 2^15 or 2^16 buckets, the oldest replaced | 2 |
| Eight entries, 2^15 buckets, the oldest replaced | 1 |

Paired runs compared the 1.5 MiB and 3 MiB four-entry tables with `a4a3724`. Each cell ran nine rounds in one process.

| Quality 4, against `a4a3724` | Graviton4 | Xeon |
| --- | ---: | ---: |
| Median time, 1.5 MiB table | 0.988 | 1.022 |
| Median time, 3 MiB table | 0.994 | 1.040 |
| Projected one-call cases over 5%, `a4a3724` and 1.5 MiB table | 14 and 28 | 22 and 30 |
| Projected session cases over 5% | 11 and 23 | 17 and 29 |

The search took about the same time. The 1.5 MiB table wrote a median 1.7% more bytes at 64 KiB and 4.2% more at 1 MiB, so a faster rival became eligible.
The projection multiplies each screen time at `a4a3724` by its paired ratio. It compares the result with the saved first-pass rival times at `962a134`. [Paired times](results/c307-brotli-q4-bucket-paired.csv)

### Batched Stores at Qualities 5 and 6

At `ea491de`, quality 4 writes the stream of quality 5. A Mac profile of 1 MiB `mozilla` at quality 5 put 26% of the samples in the parse loop, mostly after the stores of copied and skipped positions.
A trial hashed up to eight positions, prefetched their rows, and then stored them in the same order. It kept every byte. The trial did not enter the encoder.
A paired run compared it with `ea491de` and with an identical control build, nine rounds for each cell at qualities 5 and 6.

| Against `ea491de`, median | Control | Batched stores | Largest batched ratio |
| --- | ---: | ---: | --- |
| Graviton4 | 1.001 | 1.039 | 1.199, 1 MiB `nci` session at quality 5 |
| Xeon | 0.999 | 1.020 | 1.103, 64 KiB `citm_catalog` session at quality 6 |

No case moved below 5% on either host. The hosts do not wait on these stores as the Mac profile suggested, so the extra hash and prefetch work is a net cost.
[Paired times](results/c307-brotli-batched-stores-paired.csv)

### Host Profiles of 1 MiB `mozilla`

`perf` on both hosts measured one rotation of 1 MiB `mozilla` at qualities 5 and 6 against mbrotli qualities 5 to 7. Each count includes the decode that checks the stream.

| 1 MiB `mozilla` | Graviton4 time | Xeon time | Xeon instructions for each byte | Xeon cycles for each byte |
| --- | ---: | ---: | ---: | ---: |
| rscodec quality 5 | 19.8 ms | 20.5 ms | 144 | 48.9 |
| mbrotli quality 6, the eligible rival | 20.3 ms | 16.7 ms | 114 | 37.7 |

On Xeon both encoders retire about three instructions for each cycle, and their branch and L1 misses are close. So the Xeon gap is more work for each byte, not a stall.
Half of the cycle samples of the long `find` fell on one load after the call to the dictionary search. A trial inlined that search. It kept every byte.

| Inlined dictionary search, against `ea491de`, median | Control | Inlined |
| --- | ---: | ---: |
| Graviton4 | 1.001 | 0.987 |
| Xeon | 0.996 | 0.995 |

The encoder keeps the inlined search. The Xeon samples showed skid after the return, not a stall. [Paired times](results/c307-brotli-inline-search-paired.csv)

A second Xeon profile sampled 20 rotations of each encoder, once for each 100,003 instructions and once for each 100,003 cycles. The table groups the samples by stage, for each input byte.

| 1 MiB `mozilla` on Xeon, cycles for each byte | rscodec quality 5 | mbrotli quality 6 |
| --- | ---: | ---: |
| Match search | 22.1 | 18.0 |
| Literal splitters and the choice of context model | 6.6 | 1.5 |
| Emit, write, and prefix codes | 4.3 | 6.1 |
| Encoder total, without the decode check | 38.3 | 29.4 |

The literal splitters hold 5.1 of the 8.9 extra cycles, and `Splitter::finish_block` holds the largest part of them. The match search holds 4.1. [Stage costs](results/c307-brotli-mozilla-xeon-stages.csv)

### Replay the 13-Context Model Only Where It Pays

On binary input the 13-context model waits for the first 64 KiB window, then replays the whole block. On the first 1 MiB chunk of `mozilla` at quality 5, it counted 101,888 literals.
It finished 91 blocks and visited 57,172 symbols, against 65 blocks and 15,050 symbols for the plain splitter of 609,150 literals. It did not win.
At `8056ecc` plus this change, the replay starts only where the 4 KiB before the window predict that 13 contexts pay, by the test of later windows.

| 1 MiB cells, new against `8056ecc` | Graviton4 | Xeon | Bytes |
| --- | --- | --- | ---: |
| `mozilla`, qualities 5 and 6 | 0.942 to 0.958 | 0.944 to 0.970 | −0.007% |
| `mr`, qualities 5 and 6 | 0.958 to 0.964 | 0.965 to 0.970 | +0.18% |
| Median of all cells, control and new | 0.998 and 0.997 | 1.000 and 0.999 | |

The other 168 cells keep their bytes. Each changed cell stays under its Google limit, and four decoders recover the changed streams. [Paired times](results/c307-brotli-deferred-replay-paired.csv)

### One Word Load for Each Candidate

Each candidate of a row search compares the 4 bytes that end one past the best length. The search loaded those bytes at the current position for each candidate.
They change only with the best copy, as mbrotli's search keeps them. At `8a28ac3` plus this change, the search loads them once for each best copy. All 174 cells keep their bytes.

| Against `8a28ac3`, median | Control | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon | 0.997 | 0.997 | 0.986 | 0.958 | 0.949 |
| Graviton4 | 0.998 | 1.004 | 1.005 | 0.993 | 0.981 |

On Xeon, 64 KiB `reymont` and `mr` took 9% less time. [Paired times](results/c307-brotli-candidate-word-paired.csv)

### Host Screen at `b1fcde4`

One stack position, shipped build, qualities 5 and 6 against the eligible rivals of the screen at `a4a3724`. Quality 4 writes the stream of quality 5, so it counts each quality-5 case again.

| Cases more than 5% behind | Graviton4 one call | Graviton4 sessions | Xeon one call | Xeon sessions | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| `a4a3724`, qualities 4 to 6 | 18 | 13 | 33 | 24 | 88 |
| `b1fcde4`, qualities 4 to 6 | 9 | 6 | 14 | 10 | 39 |

On Graviton4, one-call 4 KiB `reymont` at quality 6 took 48.6 ms against 34.4 ms in sessions, while mbrotli quality 5 took 68.9 ms in the same cell. That case is host noise, so 38 cases remain.
The largest: Xeon sessions of 1 MiB `mozilla` (1.31 and 1.44, against 1.11 and 1.09 in one call), 64 KiB `canada` at quality 5 (1.12 to 1.16), and 4 KiB `sao` (1.06 to 1.13).
[Xeon](results/c307-brotli-b1fcde4-xeon-screen.csv) · [Graviton4](results/c307-brotli-b1fcde4-graviton4-screen.csv)

### A Candidate Measured Out of Line

mbrotli measures a candidate in a function that the candidate loop calls, and returns the result by value. A trial applied this to the row search at `b1fcde4`. It kept every byte.
Paired medians against `b1fcde4`: Graviton4 0.997 against a control of 0.999, and Xeon 1.003 against 0.998. No case moved, so the encoder keeps the inlined measurement.
[Paired times](results/c307-brotli-measure-out-of-line-paired.csv)

### Count Short Distance Codes Once

A Xeon profile at `a7bf8e2` compared 4 KiB `sao` at quality 5 with mbrotli quality 9. The rscodec search took 63.9 cycles for each byte against 91.2.
The splitters, meta-blocks, and codes took the rest, and the distance walk held 6.7% of the cycles. That walk prices up to 20 parameter sets.
For each set it mapped every distance code, and each code below 16 added to one counter after another. Such a code takes its own symbol for each set.

| Version, against `a7bf8e2`, paired medians | 4 KiB `sao` | 4 KiB `reymont` | 512 B, control and new |
| --- | --- | --- | --- |
| 1: sort the codes, keep runs in a 4 KiB array | 0.950 to 0.966 | up to 1.036 slower | 1.008 to 1.011 against 1.000 |
| 2: sort only for a walk | 0.952 to 0.977 | 1.04 to 1.05 on Xeon | 0.998 to 1.002 |
| 3: count the short codes in one pass, no sort | 0.956 to 0.973 | 0.990 to 1.007 | 0.994 to 1.000 |

The encoder keeps version 3. Text gives few equal long codes, so a sort costs more than it saves. All 174 cells keep their bytes in each version.
[Paired times](results/c307-brotli-distance-walk-paired.csv)

### Estimate the Distance Parameters

At `e1d8db0` the distance walk built a prefix code for each parameter set to price it exactly. Now it prices each set with the estimate of the splitters, as Google's encoder estimates a population cost.
63 of 174 cells change, by −0.019% to +0.018%. Each stays at or below its Google limit, four decoders recover each changed stream, and sessions give the one-call bytes.

| Against `e1d8db0`, paired medians | Control | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon | 0.996 | 0.994 | 0.936 | 0.999 | 0.995 |
| Graviton4 | 1.000 | 1.001 | 0.954 | 1.000 | 1.002 |

4 KiB `reymont` took about 6% less time and `sao` about 5% less on Xeon. [Paired times](results/c307-brotli-estimated-walk-paired.csv)

### Five-Byte Short Keys for Decimal Data

On 64 KiB `canada`, 60% of the samples were in the search of the short table. Its four-byte keys filled each row of 32 positions with short copies of digits.
A decimal prefix now gives the short table five-byte keys, as the long table and Google's hasher for these qualities use. 21 cells change, each under its Google limit.

| `canada`, against `192a92c` | Bytes | Graviton4 time | Xeon time |
| --- | ---: | --- | --- |
| 512 B | +0.63% | 1.005 to 1.037 | 1.004 to 1.016 |
| 4 KiB | −1.15% | 0.969 to 1.009 | 0.978 to 0.995 |
| 64 KiB | −1.33% | 0.935 to 0.988 | 0.951 to 0.972 |
| 1 MiB | −0.08% | 0.973 to 1.009 | 0.983 to 0.994 |

At 64 KiB, quality 5 now writes fewer bytes than mbrotli qualities 6 to 9. Nine `reymont` and `samba` cells change by at most 0.006%. [Paired times](results/c307-brotli-decimal-short-key-paired.csv)

### Host Screen at `5512eb3`

One stack position, shipped build, qualities 5 and 6 against plans built from the bytes of `5512eb3` and the saved rivals of `962a134`. Quality 4 counts each quality-5 case again.

| Cases more than 5% behind | Graviton4 one call | Graviton4 sessions | Xeon one call | Xeon sessions | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| `a4a3724` | 18 | 13 | 33 | 24 | 88 |
| `b1fcde4` | 9 | 6 | 14 | 10 | 39 |
| `5512eb3` | 5 | 1 | 7 | 6 | 19 |

The cases left: 1 MiB `xml` (1.10 to 1.13) and `samba` at quality 5 (1.07 to 1.09) on both hosts, 4 KiB `sao` at quality 6 on Xeon (1.05), and the 1 MiB `mozilla` sessions.
mbrotli's sessions on `mozilla` write 510 fewer bytes than its one-call streams, which puts mbrotli quality 6 142 bytes under rscodec. Those sessions take 1.16 to 1.46 times its time.
[Xeon](results/c307-brotli-5512eb3-xeon-screen.csv) · [Graviton4](results/c307-brotli-5512eb3-graviton4-screen.csv) · [Plans](results/c307-brotli-5512eb3-xeon-screen-plan.csv)

### Match Length in 16-Byte Steps

A trial compared 16 bytes for each step of the match length, over chunks without bounds checks, in place of 8 bytes with them. It kept every byte.
Paired medians against `d2df54b`: Graviton4 1.006 against a control of 0.999, and Xeon 1.005 against 0.999, with 1.014 at 1 MiB. Most copies end in their first 8 bytes, so the wider step adds work.
The encoder keeps the 8-byte step. [Paired times](results/c307-brotli-match-length-16-paired.csv)

### A Hash Cache for the Row Search

The parse hashes each search position for the prefetch of its row, then again for the search. A trial kept the key and tag of the last prefetch for the search at the same position. It kept every byte.
Paired medians against `3362625`: Graviton4 1.004 against a control of 0.998, and Xeon 1.008 at 1 MiB against 0.994. The state that the cache carries costs more than the hash it saves.
The encoder keeps both hashes. [Paired times](results/c307-brotli-hash-cache-paired.csv)

### One Loop for the Stores of a Copy

On 1 MiB text the parse stores about 0.9 positions for each input byte. Each store took 33 instructions on x86-64 and 25 on AArch64.
Its 8-byte load had two bounds checks, its hash shifted by the key width, and its position and its tag each computed a row address.
`Tagged::store_each` now stores a range in one loop out of line. It loads from windows of 8 contiguous bytes, which need no bounds check.
One multiplier holds the hash constant and the shift of the key width, for keys of 4, 5, and 6 bytes. One index serves the position table and the tag table.
The loop takes 19 instructions on x86-64 and 16 on AArch64. The switch to the long table stores its first 128 KiB through the same loop. All 174 cells keep their bytes in both calling modes.

| Against `5dcc164`, median | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon | 0.997 | 0.988 | 0.975 | 0.982 |
| Graviton4 | 1.000 | 0.994 | 0.992 | 0.978 |

Each median covers the 232 rows of cells with two or more chunks. On Xeon, 64 KiB `citm_catalog` took 0.77 to 0.80 and 64 KiB `twitter` 0.87 to 0.93. 1 MiB `xml` took 0.95 to 0.96 on both hosts.
On the M1 Pro, 1 MiB `xml` retired 11% to 12% fewer instructions. Xeon gained 5%: its profile puts 45% of the cycles of the loop on the two table stores, which wait on memory.
On Graviton4, 64 KiB `twitter` took 1.00 to 1.08 in two paired runs. It was 7% to 11% ahead of its rival. [Paired times](results/c307-brotli-store-loop-paired.csv)

### One Bounds Check for Each Candidate

A row search compares 4 bytes of each candidate before it measures the copy. That load gave zeros past the end of the data, which costs two comparisons and a select.
On Xeon the loop took 28 instructions for each candidate. On 1 MiB `xml` at quality 5 it held 45% of the instructions of the long search.
The search now cuts a window that ends with the compared word at the current position. The word of a candidate ends its distance before the end of that window.
One comparison with the length of the window bounds the load. The loop takes 20 instructions on x86-64 and 17 on AArch64. All 174 cells keep their bytes.

| Against `5dcc164`, median | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon, store loop | 0.997 | 0.988 | 0.975 | 0.982 |
| Xeon, with the window | 1.000 | 0.986 | 0.954 | 0.965 |
| Graviton4, store loop | 1.000 | 0.994 | 0.992 | 0.978 |
| Graviton4, with the window | 1.004 | 0.995 | 0.983 | 0.969 |

Two other forms lost on the M1 Pro and did not go to the hosts. A window cut on both sides tests the distance and the bounds in one comparison.
With it, the 512 B and 4 KiB cells retired 3% to 4% more instructions, from the work before the loop.
The same window for the four last distances retired 0.2% to 0.7% more instructions at each size. [Paired times](results/c307-brotli-store-loop-paired.csv)

### A Search Result in Two Words

After both changes, a Xeon profile of 1 MiB `xml` at quality 5 put 15.8% of the cycles of the long search on one instruction. That is 4.5% of all cycles.
The instruction loads 16 bytes of the result at the end of the search, after two 8-byte stores of its fields. The processor cannot forward two stores to one wider load, so the load waits for them.
The result had four words and returned through memory. The dictionary search took it by reference, which kept it in memory for the whole search.
It now has two words: both lengths in one, and the distance and the score in the other. It stays in registers and returns in them, and the dictionary search takes and returns it by value.
The four probes of the last distances are written out. As a loop they took 6% more instructions on the M1 Pro after this change. All 174 cells keep their bytes.

| Against `5dcc164`, median | 512 B | 4 KiB | 64 KiB | 1 MiB | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon, before | 1.000 | 0.983 | 0.955 | 0.967 | 0.975 |
| Xeon, with the two-word result | 0.983 | 0.955 | 0.924 | 0.929 | 0.946 |
| Graviton4, before | 1.007 | 1.001 | 0.989 | 0.970 | 0.996 |
| Graviton4, with the two-word result | 0.997 | 0.992 | 0.983 | 0.967 | 0.988 |

The M1 Pro retired the same instructions within 1%, so the gain is the stall and not work.
With all three changes on Xeon, 1 MiB `xml` took 0.91 to 0.92, 1 MiB `samba` 0.92 to 0.94, and 4 KiB `sao` at quality 6 took 0.97.
On Graviton4, 1 MiB `xml` took 0.94 and 1 MiB `samba` 0.94 to 0.97. [Paired times](results/c307-brotli-search-result-paired.csv)

### Both Cache Lines of a 32-Slot Row

The parse prefetches the tag row and the position row of the next search. A row of 32 positions holds two cache lines, and the prefetch named only the first.
A Graviton4 profile of 1 MiB `xml` at `b200381` put 36% of the cycles of quality 6 in the long search. The prefetch now names each line of the row. All 174 cells keep their bytes.

| Against `b200381`, median | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon, quality 5 | 1.009 | 1.009 | 1.008 | 1.000 |
| Xeon, quality 6 | 0.989 | 0.982 | 0.973 | 0.948 |
| Graviton4, quality 5 | 1.000 | 0.999 | 0.991 | 0.990 |
| Graviton4, quality 6 | 0.996 | 0.989 | 0.981 | 0.931 |

Quality 6 has rows of 32 positions in both tables. Quality 5 has them only in its short table, which holds 1 MiB and stays in the near caches.
There the second prefetch is only work: quality 5 took 0.9% more below 128 KiB on Xeon. The inlined steps below return more than that.
On Graviton4, 1 MiB `sao`, `ooffice`, and `dickens` at quality 6 took 0.89 to 0.91. [Paired times](results/c307-brotli-row-lines-paired.csv)

### Inlined Output Steps

A trial inlined the three steps that write a command: its symbol, its literals, and its distance. It kept every byte.
Two identical builds gave a control of 1.001 on Xeon and 1.000 on Graviton4. The three inlined steps gave a median of 0.989 on Xeon and 0.995 on Graviton4.
But `x-ray` at 64 KiB and 1 MiB took 1.24 to 1.28 on Graviton4 and 1.06 to 1.18 on Xeon. Its literal loop compiled worse inside the larger function. [Paired times](results/c307-brotli-output-steps-paired.csv)

The encoder now inlines the symbol step and the distance step, and keeps the literal step out of line.

| Against the build with both lines prefetched, median | 512 B | 4 KiB | 64 KiB | 1 MiB | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| Xeon | 0.990 | 0.983 | 0.979 | 0.987 | 0.985 |
| Graviton4 | 0.998 | 0.993 | 0.995 | 0.994 | 0.995 |

`x-ray` took 0.99 to 1.00 on Graviton4. On Xeon it took up to 1.7% more at 4 KiB.
On Xeon, one-call 1 MiB `x-ray` took 9% more with the prefetch alone at quality 6, and with both changes at quality 5. That effect does not follow the change.
With the prefetch and the two steps, the median of all cells against `b200381` is 0.978 on Xeon and 0.987 on Graviton4. [Paired times](results/c307-brotli-row-lines-paired.csv)

### Host Screens at `b200381` and `b2b1a4c`

One stack position, shipped build, qualities 5 and 6 against the plans of `5512eb3`: the encoder writes the same bytes. Quality 4 counts each quality-5 case again.

| Cases more than 5% behind, one pass | Graviton4 one call | Graviton4 sessions | Xeon one call | Xeon sessions | All |
| --- | ---: | ---: | ---: | ---: | ---: |
| `5512eb3` | 5 | 1 | 7 | 6 | 19 |
| `b200381` | 4 | 3 | 0 | 3 | 10 |
| `b2b1a4c` | 2 | 1 | 2 | 3 | 8 |

These screens gave each encoder new tables at the start of each rotation, which favored rscodec at 1 MiB by about 4% to 7%. [Retained encoders](#retained-encoders-in-the-single-run-driver)
One pass does not resolve a case near the limit. At `b200381` on Graviton4, each codec took 1.2 to 2.2 times its earlier time in two processes: 64 KiB `xml` and a 512 B `reymont` session. They give 3 of the 10 cases.
At `b2b1a4c`, one-call 1 MiB `nci` at quality 5 gives 4 of the 8 cases: 1.25 on Xeon and 1.09 on Graviton4 in the one pass.
So the run at `b2b1a4c` then timed seven passes of the 16 groups with a case at 0.93 or more at `b200381`. The table gives the median time of rscodec over that of its fastest eligible rival.

| Seven passes at `b2b1a4c` | Xeon | Graviton4 |
| --- | ---: | ---: |
| 1 MiB `mozilla` session, quality 6 | 1.35 | 1.24 |
| 1 MiB `mozilla` session, quality 5 | 1.21 | 1.05 |
| 1 MiB `xml`, quality 5 | 1.03 | 1.05 |
| 1 MiB `xml`, quality 6 | 0.99 | 1.03 |
| 1 MiB `samba`, quality 5 | 1.02 | 1.01 |
| 1 MiB `nci`, quality 5 | 0.93 | 1.02 |
| 4 KiB `sao`, quality 6 | 1.02 | 0.99 |

Each other case of the 32 is at 1.01 or less. By these medians, the cases over 5% are the `mozilla` sessions on both hosts and 1 MiB `xml` at quality 5 on Graviton4, which is at the limit: 1.051 by the median and 1.043 by the mean.
The `mozilla` sessions face mbrotli quality 6, whose sessions write 142 bytes fewer than rscodec quality 6 and 411 fewer than quality 5. That byte step is 0.009% and 0.026%.
On the Graviton4 host of this run, the 1 MiB cells of each codec took 3% to 18% more than on the host of the screen before. Compare times only inside one run.
[Xeon](results/c307-brotli-b2b1a4c-xeon-screen.csv) · [Graviton4](results/c307-brotli-b2b1a4c-graviton4-screen.csv) · [Seven passes, Xeon](results/c307-brotli-b2b1a4c-xeon-near.csv) · [Seven passes, Graviton4](results/c307-brotli-b2b1a4c-graviton4-near.csv) · [Their plan](results/c307-brotli-b2b1a4c-xeon-near-plan.csv) · [`b200381`, Xeon](results/c307-brotli-b200381-xeon-screen.csv) · [`b200381`, Graviton4](results/c307-brotli-b200381-graviton4-screen.csv)

### Retained Encoders in the Single-Run Driver

The single-run driver made a new encoder for each rotation. A 1 MiB rotation has two chunks, so the first chunk paid for the setup of each encoder.
mbrotli builds its tables at its first call, inside the timer. rscodec clears its lent tables before the timer, and a new rscodec encoder has no entries from an earlier stream.
A server retains its encoder: its tables exist, and they hold the entries of the previous stream. The driver now encodes the last chunk once before the timer.

| M1 Pro, 1 MiB, minimum of 3 to 6 runs | mbrotli quality 6 | mbrotli quality 7 | rscodec quality 5 | rscodec quality 6 |
| --- | ---: | ---: | ---: | ---: |
| `xml`, retained over new | 0.968 | 0.953 | 1.001 | 1.030 |
| `samba`, retained over new | 0.964 | 0.961 | 1.020 | 1.021 |

A retained rscodec encoder takes more time, because a search rejects the entries of the previous stream. So the screens put rscodec about 4% to 7% ahead of a server at 1 MiB. The bias is smaller than 0.5% at 64 KiB, where a rotation has 16 chunks.
Seven warm passes at `b2b1a4c` confirmed it on both hosts. One-call 1 MiB `xml` at quality 5 took 1.095 of mbrotli quality 6 on Xeon and 1.092 on Graviton4, against 1.03 and 1.05 in the screens before.
`samba` at quality 5 took 1.087 and 1.054. [M1 Pro runs](results/c307-brotli-warm-start-m1.csv) · [Warm Xeon screen](results/c307-brotli-b2b1a4c-xeon-warm-screen.csv) · [Warm Graviton4 screen](results/c307-brotli-b2b1a4c-graviton4-warm-screen.csv) · [Seven passes, Xeon](results/c307-brotli-b2b1a4c-xeon-warm-near.csv) · [Seven passes, Graviton4](results/c307-brotli-b2b1a4c-graviton4-warm-near.csv)

### A Lazy Sample for Stored Meta-Blocks

Google's test for a meta-block stored as it is reads one byte in 13 of the block, but only when its literals pass 99% of its bytes and it has few commands.
The block builder took that sample during the parse, for every block. The close now takes it only when the test reads it. The block keeps its bytes in the history until it closes. All 174 cells keep their bytes.

| Against `b2b1a4c`, median | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon | 0.995 | 0.992 | 0.991 | 0.996 |
| Graviton4 | 0.990 | 0.990 | 0.989 | 0.989 |

The M1 Pro retired 1.5% fewer instructions at 1 MiB. [Paired times](results/c307-brotli-half-table-paired.csv)

### Half the Long Rows for Text and Binary Data

A Graviton4 profile of 1 MiB `xml` put the search of rscodec quality 6 at 33.3 cycles for each byte, against 29.5 for mbrotli quality 6 at the same depth.
The tag compare there runs at 1.9 instructions for each cycle: it waits on memory. The long table had 65,536 rows. Google's encoder, and mbrotli with it, uses 32,768 for an input of 1 MiB.
A long table of 32,768 rows gained at 1 MiB on both hosts. But 1 MiB `canada` then wrote 0.02% to 0.05% more than Google's encoder.
So a mask now keeps the keys of text and binary data in the first 32,768 rows, and decimal data uses all of them. The workspace does not change.

| Against the lazy sample, median at 1 MiB | Quality 5 | Quality 6 | Other sizes |
| --- | ---: | ---: | ---: |
| Xeon | 0.953 | 0.957 | 0.982 to 1.003 |
| Graviton4 | 0.969 | 0.966 | 0.998 to 1.005 |

1 MiB `mozilla` took 0.89 to 0.96, `sao` 0.92 to 0.95, and `xml` 0.96 to 0.98. 22 cells grow by 0.003% to 0.6%, each under its Google limit, and four decoders recover the streams of each quality at 1 MiB.
Nine cells get a faster eligible rival. One-call `mozilla` at quality 5 now writes 1,595,745 bytes, 16 more than mbrotli quality 6. With mbrotli quality 6 as its rival, it projects to 1.08 on Xeon.
[Paired times](results/c307-brotli-row-mask-paired.csv) · [Table of 32,768 rows](results/c307-brotli-half-table-paired.csv)

Two distance candidates were tested and rejected:

- A second set of 2 postfix bits in place of 1 kept every cell under its limit. It saved 1.1% on `sao` and 0.5% on `osdb`, and `mozilla` came back under mbrotli quality 6.
  Its larger alphabet took 1.5% more time at 1 MiB and 1% more at 64 KiB on both hosts.
- One candidate with no postfix bits grew `mr` by 2.2% and `sao` by 1.1%, and passed two Google limits at 64 KiB.

### Resident Memory of Short Bodies

`Encoder::new` cleared the whole hash workspace, so each page of the long match table was resident from the start. Only a stream past 64 KiB uses that table.
The encoder now clears the long table when the data of a call first passes 64 KiB, before any store. A test lends the buffers of an earlier encoder to a new one: a copy without that clear failed it with an overflow.
All 174 cells keep their bytes in both calling modes.

| M1 Pro, one retained encoder at window 22, 1,000 bodies | Before | After |
| --- | ---: | ---: |
| Peak resident memory, quality 5, 4 KiB and 64 KiB bodies | 9.7 MiB | 4.7 MiB |
| Peak resident memory, quality 6, 4 KiB and 64 KiB bodies | 15.9 MiB | 5.9 MiB |
| Peak resident memory, 1 MiB bodies, quality 5 and 6 | 15.0 and 21.1 MiB | 15.0 and 21.1 MiB |
| A new encoder with fresh zeroed buffers and one 4 KiB body, quality 5 | 274 µs | 200 µs |
| The same at quality 6 | 393 µs | 264 µs |

The process holds its 0.6 MiB input file and its output buffer. The buffers come from `vec![0; n]`, which the system maps at the first write. [Brotli guide](../docs/content/brotli.md#encode-a-stream)

### A Branch-Free Bit Writer

The bit writer branched each time 32 bits filled. That branch follows the code lengths. A trial stored 8 bytes at each write, as Google's encoder and mbrotli do, with 8 bytes of slack after each buffer and a step of 32 bytes.
A second trial also took the insert and copy length codes of the lengths below 134 from tables. Both kept every byte, and the M1 Pro retired 1.1% more instructions.

| Against `e6ba586` | Xeon median | Graviton4 median | Worst cells |
| --- | ---: | ---: | --- |
| Branch-free writer | 0.988 | 0.993 | Xeon 1 MiB `canada`, `osdb`, and `mr` at quality 6: 1.05 to 1.07 |
| Writer and length tables | 0.983 | 0.992 | 64 KiB `x-ray`: 1.09 to 1.10 on Xeon and 1.05 to 1.06 on Graviton4 |

One-call 1 MiB `mozilla` at quality 5 took 1.02 on Graviton4 with both. The cells that lost differ between two builds of the same writer, so code placement sets part of the result. The encoder keeps its writer. [Paired times](results/c307-brotli-branch-free-writer-paired.csv)

### Depth of Quality 6 for Quality 5 Above 128 KiB

A prototype gave quality 5 a long table of 32,768 rows of 32 positions, with the same workspace as 65,536 rows of 16.
At 1 MiB quality 5 then writes fewer bytes than mbrotli quality 6, and its rival is mbrotli quality 7, as for quality 6. Each cell stays under its Google limit.
On text and binary data above 128 KiB, quality 5 then writes the bytes of quality 6 with other hash bits. The prototype is not in the encoder: the user decides it.

| Seven warm passes of the prototype | Xeon | Graviton4 |
| --- | ---: | ---: |
| 1 MiB `mozilla` sessions, qualities 5 and 6, against mbrotli quality 6 | 1.41 | 1.09 |
| 1 MiB `canada`, quality 5, against mbrotli quality 6 | 1.013 | 1.028 |
| 1 MiB `xml`, quality 5, against mbrotli quality 7 | 1.005 | 0.973 |
| 4 KiB `sao`, quality 6, one call and session, against mbrotli quality 9 | 1.015 and 1.018 | 0.971 and 0.977 |

Each other case of the 76 is at 1.00 or less. [Xeon screen](results/c307-brotli-q5-depth-xeon-screen.csv) · [Graviton4 screen](results/c307-brotli-q5-depth-graviton4-screen.csv) · [Seven passes, Xeon](results/c307-brotli-q5-depth-xeon-near.csv) · [Seven passes, Graviton4](results/c307-brotli-q5-depth-graviton4-near.csv) · [Plans](results/c307-brotli-q5-depth-xeon-screen-plan.csv)

### Race the Two Distance Candidates

The meta-block builder counts each distance for two parameter sets, and its close keeps the set of fewer estimated bits.
At each 64 KiB window, the set that is behind now stops when it cannot win the meta-block at its rate since the last window. The literal race uses the same rule.
The race waits for 512 distances, because the close of a shorter meta-block walks the parameters.
A command with no literals also no longer calls the literal steps of the builder and the output. Each call stored and loaded the state of the builder.
All 174 cells keep their bytes in one call and in sessions, on the M1 Pro and on both hosts.

| Against `6afcfc3`, median | All cells | 64 KiB | 1 MiB, quality 5 | 1 MiB, quality 6 |
| --- | ---: | ---: | ---: | ---: |
| Xeon, no call for empty literals | 0.997 | 0.990 | 0.988 | 1.039 |
| Xeon, with the race | 0.992 | 0.990 | 0.978 | 0.979 |
| Graviton4, no call for empty literals | 0.998 | 1.000 | 0.996 | 0.997 |
| Graviton4, with the race | 0.998 | 1.000 | 0.983 | 0.987 |

With the race, 1 MiB `samba` at quality 5 took 0.966 to 0.968 on both hosts. One-call 1 MiB `xml` at quality 5 took 0.976 on Xeon and 0.981 on Graviton4.
One-call 1 MiB `mozilla` at quality 5 took 0.983 on Xeon and 0.998 on Graviton4. The M1 Pro retired 3.2% fewer instructions on 1 MiB `xml`, 4.6% on `samba`, and 1% on `mozilla`.
On Graviton4, 64 KiB and 1 MiB `x-ray` took 1.033 to 1.044 with the race. On Xeon they took 0.958 to 0.980.
On the M1 Pro both builds retire the same instructions on `x-ray` within 0.5%: its meta-blocks hold literals. Code placement is a possible cause, not a proved one.
That loss does not change a result: `x-ray` writes 6% to 7% fewer bytes than mbrotli qualities 5 and 6, and its rival is mbrotli quality 10. [Paired times](results/c307-brotli-distance-race-paired.csv)

### Host Screen at `8c78a71`

One stack position, shipped build, retained encoders, qualities 5 and 6. The plans take the bytes of `8c78a71`, which are those of `e6ba586`.
One-call 1 MiB `mozilla` at quality 5 writes 16 bytes more than mbrotli quality 6, so mbrotli quality 6 is its rival.

| Cases more than 5% behind, one pass | One call | Sessions |
| --- | ---: | ---: |
| Xeon | 0 | 2 |
| Graviton4 | 0 | 1 |

Then seven passes timed the 38 groups near the limit. The table gives the median time of rscodec over that of its fastest eligible rival.

| Seven passes at `8c78a71` | Xeon | Graviton4 |
| --- | ---: | ---: |
| 1 MiB `mozilla` session, quality 6 | 1.394 | 1.075 |
| 1 MiB `mozilla` session, quality 5 | 1.218 | 0.968 |
| 1 MiB `xml`, quality 5 | 1.053 | 1.000 |
| 4 KiB `sao` session, quality 6 | 1.022 | 0.981 |
| 4 KiB `sao`, quality 6 | 1.013 | 0.983 |
| 1 MiB `samba`, quality 5 | 1.006 | 0.959 |

Each other group is at 1.00 or less. The `mozilla` sessions are accepted losses. So one case is over 5%: one-call 1 MiB `xml` at quality 5 on Xeon, with a minimum of 1.051 in the seven passes.
The near plan did not hold one-call 1 MiB `mozilla`, because its rival was slower in the plans before. Its one pass gave 1.044 on Xeon and 0.914 on Graviton4.
[Xeon](results/c307-brotli-8c78a71-xeon-screen.csv) · [Graviton4](results/c307-brotli-8c78a71-graviton4-screen.csv) · [Seven passes, Xeon](results/c307-brotli-8c78a71-xeon-near.csv) · [Seven passes, Graviton4](results/c307-brotli-8c78a71-graviton4-near.csv) · [Plans, Xeon](results/c307-brotli-8c78a71-xeon-screen-plan.csv) · [Plans, Graviton4](results/c307-brotli-8c78a71-graviton4-screen-plan.csv) · [Near plan, Xeon](results/c307-brotli-8c78a71-xeon-near-plan.csv) · [Near plan, Graviton4](results/c307-brotli-8c78a71-graviton4-near-plan.csv)

### Stop Literal Models That Cannot Win

The encoder ran two literal models over the same literals and kept one at the close. Counters on the Mac gave the size of the lost work.
At 1 MiB and quality 4, the 13-context model counted each literal of the 15 inputs, and the close kept it for 39% of them. It lost on all of `mozilla` and `sao`.
At 512 B and 4 KiB, qualities 5 and 6 ran the 2-context model on each literal, and the close kept it for 4% to 5% of them.

Two changes reduce that work. The first compares both models at each 64 KiB window. It stops the 13-context model when that model is behind and cannot win the longest meta-block at its rate since the last window.
The comparisons end when the 13-context model takes the lead. All 174 cells keep their bytes with this change.
A first form stopped the model on the rate alone and enlarged 1 MiB `samba` past its Google total at quality 6. An estimate in one pass enlarged 1 MiB `osdb` by 2.4%.

The second starts the 2-context model only when a literal selects its second context. Until then its splitter repeats the plain model, and the close prefers the shorter map.
The second context follows a byte of a UTF-8 sequence or a control byte. A control byte, or a byte that UTF-8 never holds, rules the model out for the meta-block.
This changes nine cells, all of `mr` and `x-ray`: from 0.13% fewer bytes at 512 B to 0.60% more on 64 KiB `mr`. Each stays below 98% of its Google total.
Sessions give the one-call bytes for all 174 cells. Rscodec, Google, mbrotli, and burli recovered all 12,080 streams of `mr`, `x-ray`, and `twitter` at qualities 5 and 6.

One process on each host linked `be0c70b`, the race alone, and both changes. Each ran seven rounds in one call and in 4 KiB sessions.

| Ratio to `be0c70b` | Graviton4 | Xeon |
| --- | --- | --- |
| Race, 1 MiB `mozilla`, quality 4, one call and session | 0.868 and 0.867 | 0.871 and 0.875 |
| Race, 1 MiB `mozilla`, qualities 5 and 6 | 0.950 to 0.962 | 0.937 to 0.957 |
| Race, 1 MiB `sao`, qualities 4 to 6 | 0.946 to 0.972 | 0.947 to 0.989 |
| Race, 1 MiB `osdb` and `ooffice`, qualities 4 to 6 | 0.999 to 1.023 | 1.006 to 1.028 |
| Both changes, 512 B, qualities 5 and 6, median of 60 cells | 0.975 | 0.976 |
| Both changes, 4 KiB, qualities 5 and 6, median of 60 cells | 0.983 | 0.985 |
| Both changes, 4 KiB, qualities 5 and 6, best cell | 0.925 on `mozilla` | 0.919 on `mozilla` |

The race reads each histogram at a comparison, which costs up to 2.8% where the 13-context model runs on.
In the measured build, quality 4 took a median 0.7% longer on Graviton4 and 0.4% longer on Xeon, because each command called the new test.
The committed code tests a flag before that call. On the Mac, quality 4 then retired 0.2% to 0.4% more instructions on three cells. The next host screen measures the committed code.
On Xeon, one-call 64 KiB `citm_catalog` at quality 6 gave 0.409 and 0.439: the baseline took 2.4 times as long as both changed builds in that process.
This is the cell that gave 2.370 for one build in the row prefetch trial. The cause is unknown, and it is not a result of these changes.
[Paired times](results/c307-brotli-literal-models-paired.csv) · [Graviton4 list](results/c307-brotli-literal-models-graviton4-screen-plan.csv) · [Xeon list](results/c307-brotli-literal-models-xeon-screen-plan.csv)

### Host Screen at `a4a3724`

Both hosts ran the lists of the literal-model change at one stack position with the shipped build. This screen measures the committed code.

| Host | Calling mode | Rscodec faster | More than 5% slower at `cb2bb20` and at `a4a3724` |
| --- | --- | ---: | --- |
| Graviton4 | One call | 146 | 28 and 18 |
| Graviton4 | Session | 153 | 20 and 13 |
| Xeon 6975P-C | One call | 138 | 34 and 33 |
| Xeon 6975P-C | Session | 148 | 25 and 24 |
| Both | Both | 585 of 696 | 107 and 88 |

| Cases more than 5% slower at `a4a3724` | 4 KiB | 64 KiB | 1 MiB | All |
| --- | ---: | ---: | ---: | ---: |
| Quality 4 | 4 | 38 | 16 | 58 |
| Quality 5 | 4 | 4 | 10 | 18 |
| Quality 6 | 4 | 1 | 7 | 12 |

Xeon holds 57 of the 88 cases. Mbrotli selects an AVX-512 build of its search at run time on that host, and the rscodec encoder has one build for the x86-64 baseline.
[Graviton4 times](results/c307-brotli-a4a3724-graviton4-screen.csv) · [Xeon times](results/c307-brotli-a4a3724-xeon-screen.csv)

### Shipped and Host-CPU Builds of the Encoder

Xeon holds 57 of the 88 cases over 5% at `a4a3724`. One possible cause was the x86-64 baseline of the shipped build.
On each host, one harness built `a4a3724` two times: with the shipped flags, and with `-C target-cpu=native`. Each build ran 129 one-call cells for seven rounds in its own process.
Both builds gave the same bytes for all 174 cells.

| Time of the host-CPU build against the shipped build, median | 4 KiB | 64 KiB | 1 MiB |
| --- | --- | --- | --- |
| Xeon 6975P-C, qualities 4, 5, 6 | 1.006, 1.018, 1.022 | 0.998, 1.005, 1.009 | 0.999, 1.065, 0.999 |
| Graviton4, qualities 4, 5, 6 | 1.006, 0.996, 0.995 | 1.005, 0.996, 1.004 | 0.998, 1.003, 1.003 |

The host-CPU build is not faster on either host. The Xeon build had AVX-512, AVX2, BMI1, BMI2, LZCNT, and POPCNT.
So a second copy of the present code for a newer x86-64 level gives no gain. The gap to mbrotli on Xeon is in its explicit vector kernels, not in compiler flags.
The two builds ran in separate processes at one stack position. [Times of both builds](results/c307-brotli-shipped-native.csv)

## XZ Decoder Comparison at `7c70c7c`

`benches/qualify.py xz` timed the 936 cases of C303 on Xeon 6975P-C (`c8i.xlarge`) and Graviton4 (`c8g.xlarge`), with the bench on CPU 3.
Each build timed each case at one stack position, then each case behind lzma-turbo at eight positions. At `cf674bb`, only the cases over 1% behind ran at eight positions.
lzma-turbo 0.12.2 was the rival: it was the fastest rival in each case of C303. Each repeated case also gates C501 (the user, 2026-12-19).

| Commit | Kernel change |
| --- | --- |
| `e9a22dd` | The kernels of C303. |
| `6fb4328` | The address of the next probability before each branch on a decoded bit. A table gives the value of a reverse tree on x86-64. Each copy takes one branch for two bytes. |
| `cf674bb` | Alternate registers for the x86-64 trees, and the byte before the output in a register. |
| `e26b111` | The probabilities of the literal after a plain literal after its fourth bit. LZMA2 limits a literal context to four bits. Before, they waited for its last bit. |
| `7c70c7c` | The same after a literal after a match. The bit of a match has one copy after a literal and one after a match, as in 7-Zip's loop, so no branch on the state selects the kind of a literal. |

| Host | Build | One position at `e9a22dd` | One position at `cf674bb` | One position at `e26b111` | One position at `7c70c7c` | Eight positions at `7c70c7c` |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | shipped | 150 / 0 / 84 | 205 / 0 / 29 | 225 / 0 / 9 | 230 / 0 / 4 | 1 / 5 / 0 |
| Xeon 6975P-C | native | 146 / 0 / 88 | 193 / 0 / 41 | 225 / 0 / 9 | 232 / 0 / 2 | 0 / 4 / 0 |
| Graviton4 | shipped | 193 / 0 / 41 | 230 / 0 / 4 | 234 / 0 / 0 | 234 / 0 / 0 | No case behind |
| Graviton4 | native | 191 / 0 / 43 | 229 / 0 / 5 | 234 / 0 / 0 | 234 / 0 / 0 | No case behind |

Each cell gives wins / ties / losses. At eight positions, each input behind at one position ran in that build and operation.
At `7c70c7c`, no case loses: the 6 Xeon cases behind at one position, 64 KiB `reymont` and `webster`, tie or win at eight positions. C501 is complete.
No case that won at C303, `e9a22dd`, `cf674bb`, or `e26b111` loses at `7c70c7c`. At eight positions, `cf674bb` lost 20 Xeon cases and `e26b111` 5 native Xeon cases.
[Rows](results/c501-xz-7c70c7c-rows.csv) and [scores](results/c501-xz-7c70c7c-scores.csv) at one position · [rows](results/c501-xz-7c70c7c-near-rows.csv) and [scores](results/c501-xz-7c70c7c-near-scores.csv) at eight positions ·
[rows](results/c501-xz-e26b111-rows.csv) and [scores](results/c501-xz-e26b111-scores.csv) at `e26b111`, and [at eight positions](results/c501-xz-e26b111-near-scores.csv) ·
[rows](results/c501-xz-cf674bb-rows.csv) and [scores](results/c501-xz-cf674bb-scores.csv) at `cf674bb`, and [at eight positions](results/c501-xz-cf674bb-near-scores.csv) ·
[scores at `e9a22dd`](results/c501-xz-e9a22dd-scores.csv) · [scores at `6fb4328`](results/c501-xz-6fb4328-scores.csv) and [at eight positions](results/c501-xz-6fb4328-near-scores.csv)

A paired harness linked copies of `src` as separate crates, with lzma-turbo in the same process. On Graviton4, two identical copies gave 0.998 to 1.000.
On Xeon, two identical copies gave 0.976 on `mozilla` in one build and 1.000 in another. Six copies of `cf674bb` at six code alignments gave `mozilla` 1.007 to 1.009 of lzma-turbo, with one outlier at 1.032.
A merge of the input byte into the low byte of the code, as 7-Zip does, cost Xeon up to 1.3%.
Against three copies of `cf674bb` in the shipped build, three copies of `e26b111` took this part of the time:

| Host | `mozilla` 64 KiB | `mozilla` 1 MiB | `mozilla` 1 MiB, repeated | `sao` 64 KiB | `sao` 1 MiB | `osdb` 64 KiB | 11 other cases |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | 0.941 | 0.929 | 0.941 | 0.979 | 0.972 | 0.977 | 0.995 to 1.010 |
| Graviton4 | 0.929 | 0.925 | 0.930 | 0.971 | 0.971 | 0.971 | 0.984 to 1.001 |

The case at 1.010 is repeated 64 KiB `reymont` on Xeon. Against lzma-turbo, the copies of `e26b111` gave 1.002 to 1.026, and those of `cf674bb` 1.000 to 1.002.

On Xeon at `e26b111`, the native build had 4.3% more branches than lzma-turbo on 64 KiB `reymont`, and 4.5% more branch misses: 0.562 against 0.538 for each output byte.
Against three copies of `e26b111`, in 14 cases and both builds, three copies of `7c70c7c` took 0.985 to 1.000 of the time on Xeon and 0.988 to 1.002 on Graviton4.
In the native build on Xeon, they took 0.993 on 64 KiB `reymont` and 0.991 on `webster`.
The literal after a match alone, with the branch on the state, took 0.989 to 1.007 of the time of `e26b111` in the shipped build and 1.004 to 1.008 in the native build on Xeon. It did not ship alone.

## XZ Decoder Release Comparison at `008656c`

The decoder ran the release method on Xeon 6975P-C and Graviton4, in the shipped build and with `-C target-cpu=native`.
An assembly loop decoded the LZMA symbols: the x86-64 loop on Xeon and the AArch64 loop on Graviton4. [Bench](xz.rs)
A rotating cell decodes the chunks of one file of the compression profile in turn. A repeated cell decodes the stream of the first chunk again.
lzma-turbo 0.12.2 wrote each stream at preset 6, with CRC-64/XZ, one block, and a dictionary of the cut, at least 4 KiB.
rscodec decoded each stream in one call and in a session of 4 KiB input and output pieces.
The rivals were lzma-turbo 0.12.2 with 7-Zip's assembly loop and lzma-rust2 0.26.0. A rival reader decoded one stream.

Each destination had one byte more than its chunk. With an exact destination, lzma-rust2 0.26.0 reports a block check error on 6 of the 16 `dickens` chunks of 64 KiB. XZ Utils accepts those streams.
Each build ran at eight stack positions on CPU 0, with 10 samples, 0.1 s of warm-up, and 0.3 s of measurement.
A win requires all eight rscodec medians to beat all eight medians of the fastest rival. The gap compares the means of the eight medians.

| Host | Build and raw timings | Rotating, one call | Rotating, sessions | Repeated, one call | Repeated, sessions |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | [shipped](results/c303-xz-release-008656c-xeon-shipped.csv) | 32 / 8 / 18 | 31 / 8 / 19 | 37 / 5 / 17 | 38 / 3 / 18 |
| Xeon 6975P-C | [native](results/c303-xz-release-008656c-xeon-native.csv) | 33 / 5 / 20 | 34 / 4 / 20 | 36 / 5 / 18 | 38 / 3 / 18 |
| Graviton4 | [shipped](results/c303-xz-release-008656c-graviton4-shipped.csv) | 45 / 5 / 8 | 43 / 7 / 8 | 42 / 10 / 7 | 48 / 4 / 7 |
| Graviton4 | [native](results/c303-xz-release-008656c-graviton4-native.csv) | 46 / 3 / 9 | 42 / 6 / 10 | 45 / 3 / 11 | 41 / 10 / 8 |

Each column gives wins / ties / losses. Across the 936 cases, rscodec won 631 (67.4%), tied 89, and lost 216.
All 7,488 rscodec rows recorded zero heap allocations after setup. [All 936 case scores](results/c303-xz-release-008656c-scores.csv)

One case took more than 5% longer than its rival: shipped on Graviton4, the repeated 64 KiB `twitter` stream in one call, at +5.29% and a tie.
At seven positions rscodec took 243.6 to 245.1 µs, against 245.6 to 246.9 µs for lzma-turbo. At the stack offset of 1,024 bytes it took 363.4 µs.
The largest other gap was +4.75%: native on Xeon, the repeated 1 MiB `ooffice` stream in one call.
On Xeon, each rotating loss of more than 2% was at 64 KiB or 1 MiB, of up to 4.2%. The largest were `canada`, `reymont`, `webster`, and `dickens`.

## Restricted XZ Decoder on M1 Pro

The local comparison used the first two 64 KiB chunks of Silesia `mozilla`. XZ Utils 5.8.5 compressed each chunk with CRC-64/XZ and a 64 KiB dictionary.
The command `xz -T1 --stdout --check=crc64 --lzma2=preset=6,dict=64KiB` produced streams of 12,084 and 6,460 bytes.
Each decoder alternated the two streams 33 times, producing 4,325,376 bytes. Both reproduced the original chunks and consumed both streams through their footers.
The Rust release build enabled overflow checks. The rscodec decoder reused its workspace. liblzma 5.8.5 used its one-call buffer API.

| Probability tree | Copy baseline instructions | rscodec instructions | liblzma instructions | rscodec instructions/output byte | liblzma instructions/output byte |
| --- | ---: | ---: | ---: | ---: | ---: |
| Depth at run time | 19,900,354 | 238,854,238 | 198,923,731 | 50.62 | 41.39 |
| Fixed-size tree | 20,057,892 | 199,678,561 | 198,722,800 | 41.53 | 41.31 |

`/usr/bin/time -l` counted retired instructions for each process. The last two columns subtract the copy baseline and divide by expanded bytes.
The measured decoder and dictionary occupied 95,456 bytes. The Rust allocator recorded zero calls during decoding after setup.
The two streams establish the effect of the tree change on M1 Pro. Release qualification measures elapsed time on Xeon and Graviton4.

## Restricted XZ Comparison at `7d91c1c`

On M1 Pro, `lzma-turbo` used the fewest cycles in all eight workloads. The final rscodec decoder used 22.5% to 29.0% more cycles.
It used fewer cycles than `lzma-rust2` in all eight and fewer than liblzma in six. The table gives cycles per expanded byte.
Each Rust rival column takes the lower count of its two entry points. [Counters and heap measurements](results/c303-xz-m1.csv)

| Silesia input and check | Mode | rscodec | lzma-turbo | lzma-rust2 | liblzma |
| --- | --- | ---: | ---: | ---: | ---: |
| `dickens`, CRC-32 | One call | 44.30 | 34.33 | 55.10 | 42.91 |
| `dickens`, CRC-32 | 4 KiB session | 44.40 | 34.69 | 55.34 | 43.09 |
| `mozilla`, CRC-64/XZ | One call | 54.91 | 44.82 | 77.91 | 61.45 |
| `mozilla`, CRC-64/XZ | 4 KiB session | 55.42 | 45.17 | 78.30 | 61.66 |
| `ooffice`, SHA-256 | One call | 66.69 | 52.08 | 72.90 | 73.11 |
| `ooffice`, SHA-256 | 4 KiB session | 67.22 | 52.92 | 73.01 | 73.71 |
| `mozilla`, no block check | One call | 54.79 | 44.40 | 69.90 | 58.09 |
| `mozilla`, no block check | 4 KiB session | 55.25 | 44.93 | 70.66 | 60.37 |

**Inputs and builds.** XZ Utils 5.8.5 encoded the first sixteen consecutive 64 KiB chunks of each file.
The command used `-T1 --lzma2=preset=6,dict=64KiB` and the specified check. Each stream has one block.
The unchecked and CRC-64/XZ rows use the same `mozilla` input. Every decoder verified the checks present, consumed the whole stream, and reproduced the input.
The cross-check covered all 768 combinations of stream, entry point, and calling mode. [Silesia inputs](data/README.md#silesia-corpus)

The comparison used the repository toolchain and its benchmark overflow settings. `lzma-turbo` 0.12.1 enabled `std,asm,xz,native-crypto`.
`lzma-rust2` 0.26.0 enabled `std,optimization,xz`. Both used one thread. The liblzma reference used the installed XZ Utils 5.8.5 library.
Rscodec reset its supplied decoder between streams. Each rival opened one stream at a time. Session input and output pieces had a 4 KiB limit.
The rivals were dependencies of an isolated measurement program. [lzma-turbo features](https://github.com/scryer-media/lzma-turbo/blob/v0.12.1/README.md#features) · [lzma-rust2 release](https://crates.io/crates/lzma-rust2/0.26.0)

**Counters and memory.** Each row decoded 128 streams in eight rotations, for 8 MiB of output. Inputs, destinations, and the rscodec dictionary were 64-byte aligned.
`/usr/bin/time -l` counted each process. The calculation subtracted a process that loaded the same corpus and copied the original bytes.
Separate calls measured maximum allocations and peak heap across all sixteen streams. These counts exclude the caller's input and destination.
The rscodec decoder occupied 29,912 bytes plus 65,536 borrowed dictionary bytes. It made zero allocations during decoding.
`lzma-rust2::XzStream` occupied 4,440 bytes and used 78,920 peak heap bytes. Its total was 83,360 bytes against 95,448 for rscodec.
These totals exclude temporary stack frames and allocator metadata.

With eight caller-supplied literal contexts, the decoder occupies 5,360 bytes on the M1 Pro.
The 65,536-byte dictionary and 12,288 literal bytes bring its total to 83,184 bytes. The sixteen-context default totals 95,456 bytes.
One caller decoded the first CRC-64/XZ `mozilla` chunk and compared all 65,536 output bytes with the original.
These figures use Rust object sizes with the same workspace accounting as the comparison above. [Workspace options](../docs/content/xz.md#set-a-literal-workspace-limit)

**Cost of a split.** After an input split, the original decoder continued to copy new input through its 21-byte buffer.
Returning unused lookahead to the caller's slice cut CRC-64/XZ `mozilla` sessions from 288.98 to 119.43 instructions per byte.
Selecting the range and probability for each bit reduced the one-call cost from 75.94 to 55.58 cycles per byte.
A single-target probability formula reduced instructions but increased cycles on all eight workloads. The decoder kept the two probability updates.
The bounded input index brought the final one-call cost to 54.91 cycles per byte. The final literal tree held 570 of 769 CPU samples on this input.

### Range State Across a Probability Tree

On the M1 Pro, a local copy of the range state reduced cursor stores from eight to one in the eight-bit tree.
The function went from 31 compare instructions to 18. Inlining the tree also removed the call from the symbol loop.
The loop grew from 1,300 to 1,547 machine instructions. No workspace or output bytes changed.

Each pair decoded the first two 64 KiB chunks under the XZ Utils settings above. Each decoder ran one rotation.
The session used 4 KiB pieces. The rival was the approved lzma-turbo 0.12.1 `XzReader` with its assembly enabled.
The table gives process cycles. Destination setup and byte comparison ran outside the counter interval.

| Input and mode | Original | Inlined tree | lzma-turbo with the inlined build | Change from original |
| --- | ---: | ---: | ---: | ---: |
| `mozilla`, one call | 3,081,931 | 2,861,351 | 2,573,607 | −7.16% |
| `dickens`, one call | 5,971,700 | 5,604,102 | 4,783,083 | −6.16% |
| `ooffice`, session | 8,098,666 | 7,735,689 | 6,572,689 | −4.48% |

A separate ARM64 literal kernel beat the inlined tree by 1.36% on `mozilla` and used 0.84% more cycles on `ooffice`.
The decoder keeps the portable tree. The process monitor recorded no competing work in these pairs. [Counters and elapsed times](results/c303-xz-range-tree-m1.csv)

A later trial kept the range state local while decoding a literal after a match. It cleared the match context when the predicted and decoded bits differed.
All six independently encoded XZ frames reproduced their source bytes. The trial retired more instructions on all three inputs.
Cycles rose by 0.64% on `mozilla` and 0.96% on the `ooffice` session. They fell by 0.16% on `dickens`.
Lzma-turbo 0.12.1 finished first in each comparison. The decoder keeps its existing matched-literal path. [Matched-literal timings and counters](results/c303-xz-matched-literal-m1.csv)

## Zstandard Archive Decoder

On M1 Pro, the archive decoder and session recovered 82 reference frames. They covered fourteen text, JSON, and binary inputs, plus raw and trained dictionaries.
The reference encoder used five settings from `--fast=3` to level 13. The session used 73-byte input and 89-byte output pieces.
A separate 1 KiB window fixture crossed its history boundary through 39 uneven blocks. Six archive tests also passed in 32-bit Wasmtime.

One timing used the first 275,000 bytes of Silesia `dickens`. Zstandard 1.6.0 compressed standard input with `--single-thread -3` and a checksum.
The 103,007-byte frame has SHA-256 `5db08e77105880a8bf3a5c71f755756a78b1de1306c7ea35dd760f8b66f01d94`.
The shipped Rust release build used a reusable decoder of 9,248 bytes. Both decoders received caller-owned destinations. Setup and output comparison ran outside the timer.

| Operation | rscodec | libzstd 1.6.0 |
| --- | ---: | ---: |
| One call | 2.039 ms | 0.931 ms |
| Session with 4 KiB input and output | 1.936 ms | 0.554 ms |

Each pair ran once. The process monitor reported no competing work.
In an earlier build, 380 of 943 samples were in byte copies from literals and matches.
The decoder now copies short ranges in fixed widths and charges each complete sequence before writing it.
This first check compared one file with the reference decoder. [Archive decoder](../docs/content/zstd.md) · [Release comparison](#zstandard-release-comparison-at-8f2aa0c)

### Four Huffman Streams in Zstandard Blocks

The 82 reference frames contained 1,585,370 literals in four-stream Huffman sections and 109 in single-stream sections.
The decoder now reads one literal from each independent stream before advancing to the next group.
Each stream checks its own end bit. The reusable decoder occupies 9,248 bytes on the M1 Pro.

Against `afa7c83`, one-call decode took 3.40% fewer cycles on 275,000 bytes of `dickens` and 5.20% fewer on `mozilla`.
The `dickens` session with 4 KiB buffers used 2.91% fewer cycles. One call on 4,096 bytes of `ooffice` used 1.46% fewer.
All four cases retired more instructions. A separate trial grouped the sequence fields. It reduced instructions but raised cycles on two controls.
Each pair ran once. The process monitor observed no competing work. [Paired cycles, instructions, and times](results/c304-zstd-four-huffman-streams-m1.csv)

The same 103,007-byte checksummed `dickens` frame supplied the comparison with ruzstd 0.9.0.
Both decoders reused state, wrote into caller-owned destinations, and verified the checksum. The session used 4 KiB input and output.

| Operation | rscodec | ruzstd 0.9.0 |
| --- | ---: | ---: |
| One call | 1.033 ms | 1.144 ms |
| Session | 1.099 ms | 1.136 ms |

Both comparisons used one M1 Pro stack position. The release comparison uses eight positions and three Rust decoders on the same frames.
One candidate publishes AVX2 results for Silesia frames produced by its encoder. [zstd-codec measurements](https://docs.rs/crate/zstd-codec/0.10.1)

### Zstandard Tables and Session Workspace

The caller’s output limit and the frame’s declared size now bound the space for a block that crosses the history window.
On the 275,000-byte `dickens` input, the session needs 537,144 bytes of workspace. It previously needed 668,216 bytes.
The 39-block fixture still needs 4,096 bytes to decode 18,335 bytes through a 1 KiB window.

The decoder reads each standard sequence table from a constant and reads normalized counts from the input for custom tables.
Using the constants cut retired instructions by 41.13% and cycles by 28.89% on the 39-block fixture.
Decoding pairs of Huffman literals then reduced cycles on four inputs or calling modes. The 39-block control used 4.18% more cycles in this last step.

| M1 Pro input | Calling mode | Frames | rscodec ms | ruzstd 0.9.0 ms |
| --- | --- | ---: | ---: | ---: |
| `dickens`, 275,000 bytes | One call | 1 | 1.481 | 1.811 |
| `dickens`, 275,000 bytes | 4 KiB session | 1 | 1.020 | 1.044 |
| `mozilla`, 64 KiB | One call | 1 | 0.192 | 0.260 |
| `ooffice`, 4 KiB | One call | 16 | 0.266 | 0.449 |
| 1 KiB window fixture | 4 KiB session | 1 | 0.032 | 0.046 |

Each decoder reused its state and checked the frame checksum. The Silesia frames used Zstandard 1.6.0 at level 3 with one thread.
Each version decoded each measured frame once at one stack position. Setup and output comparison ran outside the timer.
Ruzstd used fewer cycles on both `dickens` runs. Rscodec used 2.97% more in one call and 4.22% more in the session. [All times and CPU counters](results/c304-zstd-tables-and-workspace-m1.csv)

Both rscodec operations recovered 20,847,000 bytes from 80 independent frames. These included raw and trained dictionary fixtures.
The other 75 frames used the first 275,000 bytes of each corpus file at `--fast=3` and levels 1, 3, 9, and 13.
Sessions used 73-byte input and 89-byte output buffers. All 341,716 calls preserved the expected bytes and final frame boundaries.

### Zstandard Rival Screen at `9b84cff`

The C304 decoder lost all 236 one-call cells to the fastest one-thread rival on the M1 Pro. The gap was the same at each level.
A scratch harness decoded the rotations of the 15 corpus files at 512 B, 4 KiB, 64 KiB, and 1 MiB, with up to 256 frames and 4 MiB per cell.
libzstd 1.6.0 wrote each frame at levels 1, 3, 9, and 19 with a checksum. Each decoder reused its state and recovered each frame before the timing.
Each value is the minimum of seven rounds. The decoders took turns in each round. The load average of the Mac was about 8, so the ratios give direction only.

| Time against rscodec, geometric mean | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| zefiro 1.1.0 | 0.451 | 0.362 | 0.313 | 0.301 |
| structured-zstd 0.4.4 | 0.502 | 0.391 | 0.340 | 0.328 |
| zrip 0.8.35 | 0.529 | 0.421 | 0.374 | 0.359 |
| rust-zstd 0.4.2, one thread | 0.480 | 0.414 | 0.373 | 0.365 |
| mzstd 0.2.17 | 0.692 | 0.465 | 0.362 | 0.350 |
| yolowzstd 0.3.1 | 0.681 | 0.556 | 0.464 | 0.451 |
| ruzstd 0.9.1 | 1.515 | 1.412 | 1.266 | 1.171 |
| libzstd 1.6.0 | 0.569 | 0.421 | 0.362 | 0.350 |
| zefiro 1.1.0, four threads | 0.452 | 0.367 | 0.314 | 0.206 |

Zefiro was the fastest one-thread rival in 232 cells, and structured-zstd in four. Rscodec took 1.45 to 6.59 times as long as zefiro.
At 1 MiB, the median speed was 358 MiB/s for rscodec, 1,200 MiB/s for libzstd, and 1,431 MiB/s for zefiro. [All 2,596 rows](results/c304-zstd-rival-screen-9b84cff-m1.csv)

Three frame forms of the same level-3 parse separate the costs: with a checksum, without one, and without one and with raw literals.
The raw-literal frames leave the sequences, copies, and headers. They took 3.48 ns per byte on 1 MiB `dickens` against 0.75 for zefiro, and 2.72 against 0.60 on 1 MiB `canada`.
Huffman literals took 1.56 ns per byte on 64 KiB `x-ray` against 0.74, and 1.02 against 0.47 on 4 KiB `dickens`. The checksum took 0.05 to 0.16 ns per byte, near zefiro.
[Cost of each part](results/c304-zstd-cost-split-9b84cff-m1.csv)

### Zstandard Host Screen at `781f8af`

Both bench hosts timed the 1,392 rotating rows once at one stack position, in the shipped build, with quick Criterion settings.
Each decoder first recovered every frame of the 232 cells. The Xeon cross-check ran the BMI2 copy of the block decoder. Every row recorded zero heap after setup.

| Time against the fastest one-thread rival, geometric mean of medians | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C, one call | 1.433 | 1.334 | 1.275 | 1.289 |
| Xeon 6975P-C, 4 KiB session | 1.503 | 1.384 | 1.335 | 1.378 |
| Graviton4, one call | 1.341 | 1.293 | 1.303 | 1.306 |
| Graviton4, 4 KiB session | 1.463 | 1.333 | 1.379 | 1.430 |

All 232 cells took more than 5% longer than the fastest rival on both hosts. Level 1 had the largest gaps, from 1.35 to 1.59.
On Xeon, rust-zstd was the fastest rival in 145 cells, structured-zstd in 65, and zefiro in 22. On Graviton4, zefiro led 218, rust-zstd 11, and structured-zstd 3.
libzstd 1.6.0 took 0.77 to 0.82 of the rscodec time on Xeon and 0.82 to 0.87 on Graviton4.
On the one-vCPU Graviton4, a few session cells took 2 to 2.8 times as long. A single pass there can take 1.2 to 2.2 times its usual time.
[Xeon rows](results/c304-zstd-screen-781f8af-xeon.csv) · [Graviton4 rows](results/c304-zstd-screen-781f8af-graviton4.csv)

### Zstandard Host Screen at `51761bd`

The second screen timed 1,856 rotating rows on each host: rscodec in one call and in 4 KiB sessions, and zefiro, structured-zstd, and rust-zstd in one call and in streams of the same 4 KiB pieces.
A session row compares with the fastest rival stream (the user, 2026-12-12). The libzstd rows stay in the release comparison and set no gate.

| Time against the fastest rival, geometric mean of medians | 512 B | 4 KiB | 64 KiB | 1 MiB |
| --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C, one call | 1.369 | 1.226 | 1.183 | 1.217 |
| Xeon 6975P-C, session against rival streams | 1.409 | 1.226 | 1.172 | 1.195 |
| Graviton4, one call | 1.279 | 1.214 | 1.252 | 1.259 |
| Graviton4, session against rival streams | 1.324 | 1.225 | 1.246 | 1.245 |

Every cell still took more than 5% longer than its fastest rival. The 512 B cells and level 1 had the largest gaps.
On Xeon, rust-zstd led 154 one-call cells. On Graviton4, zefiro led 211. Only the structured-zstd stream rows allocated after setup: 4,096 allocations for each rotation.
[Xeon rows](results/c304-zstd-screen-51761bd-xeon.csv) · [Graviton4 rows](results/c304-zstd-screen-51761bd-graviton4.csv)

### Zstandard Session Costs at Eight Stack Positions

One rotating session exceeded the 5% limit at each of two revisions. Both losses occurred in the shipped build.
The table gives the mean of eight medians in microseconds per rotation. A positive gap means rscodec took more time.

| Input and host | Fastest stream | `ca26f8f` rscodec / rival | Gap | `c856b0f` rscodec / rival | Gap |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 MiB `nci`, level 9, Xeon | structured-zstd | 916.38 / 862.50 | +6.25% | 856.13 / 864.04 | −0.91% |
| 512 B `sao`, level 1, Graviton4 | rust-zstd | 326.42 / 314.14 | +3.91% | 334.87 / 314.11 | +6.61% |

At `ca26f8f`, the session computed the checksum of a whole block before it copied 4 KiB pieces to the caller.
At `c856b0f`, it read each piece for the checksum just before its copy.
The Xeon session then tied the fastest stream on `nci`. On Graviton4, all eight session medians on `sao` exceeded all eight rust-zstd medians.
The `sao` rotation covers 2,048 frames. The difference between revisions was about 4.1 ns per frame on that host.

The comparison used one thread on CPU 3 of a four-vCPU Xeon 6975P-C (`c8i.xlarge`) or Graviton4 (`c8g.xlarge`).
Each build ran 232 rotating inputs per operation. Each process added 0 to 3,584 bytes of environment padding in 512-byte steps.
Criterion used 10 samples, 100 ms of warm-up, 300 ms of measurement, and 1,000 resamples per row.
The fastest rival had the lowest mean of medians across all eight positions. Overlapping ranges count as ties.
The 5% limit applies to the rotating inputs. The repeated inputs at `ca26f8f` exclude Xeon native because that group did not run.
No measured rscodec row allocated after setup.
[Scores at `ca26f8f`](results/c304-zstd-scores-ca26f8f.csv) · [Scores at `c856b0f`](results/c304-zstd-scores-c856b0f.csv)

### Direct Delivery of the Last Raw Zstandard Block

No later match reads the last block. At `8f2aa0c`, a session can copy that block directly from the input to the caller.
The block must be raw, complete the declared size, and fit both slices. Other blocks keep the history path.
Both paths compute the checksum of each piece before its copy and charge the same work.

One Graviton4 host (`c8g.xlarge`, CPU 3) ran the shipped benchmark with each revision of `src/zstd/session.rs`.
The `--once` command checked the decoded bytes before timing. Each row gives the mean time per rotation for 1,600 rotations of 512 B `sao` at level 1.

| Session | rscodec | rust-zstd stream | Gap |
| --- | ---: | ---: | ---: |
| Checksum per block, `ca26f8f` | 323.19 µs | 312.45 µs | +3.44% |
| Checksum per piece, `c856b0f` | 329.44 µs | 311.04 µs | +5.92% |
| Direct delivery, `8f2aa0c` | 228.78 µs | 315.24 µs | −27.43% |

The change to a checksum per piece added 3.1 ns per frame in this comparison. The run did not isolate the cost of each instruction.
Direct delivery saved 49.2 ns per frame. On 400 rotations of compressed 64 KiB `citm_catalog` at level 1, the session went from 182.43 to 182.74 µs.
This check used one stack position. [Elapsed times and byte counts](results/c304-zstd-direct-8f2aa0c-graviton4.csv)

### Zstandard Release Comparison at `8f2aa0c`

The [benchmark](zstd/mod.rs) decoded 232 rotating inputs in one call and in sessions with 4 KiB input and output pieces.
The [15 files](data/README.md#fetched-files) supplied chunks of 512 B, 4 KiB, 64 KiB, and 1 MiB where at least two chunks fit.
libzstd 1.6.0 wrote each frame with a checksum at levels 1, 3, 9, and 19. Its decode times give a reference.
The three Rust rivals were zefiro 1.1.0, structured-zstd 0.4.4, and rust-zstd 0.4.2. Each used one thread.
The benchmark checked the decoded bytes against the input and used aligned buffers. The native build added `-C target-cpu=native`.

Each cell compares the mean of eight rscodec medians with the lowest rival mean for that operation.
The limit is +5% per cell. A win requires all eight medians to beat every median of every rival.
A loss requires all eight medians to trail every median of one rival. The other cells tie.
The table gives wins / ties / losses and the largest gap. A negative maximum means every rscodec mean beat the fastest rival mean.

#### Linux

Both builds met the limit in all 1,856 cells. Rscodec won 1,785 (96.17%), tied 63, and lost eight.
All 14,848 rscodec rows recorded zero allocations and zero peak heap bytes after setup.
Each run used CPU 3 on a four-vCPU host. The [eight positions and Criterion settings](#zstandard-session-costs-at-eight-stack-positions) stayed the same.

| Host | Build and rows | One call | Worst gap | Over 5% | Session | Worst gap | Over 5% |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Graviton4 | [native](results/c304-zstd-release-8f2aa0c-graviton4-native.csv) | 230 / 0 / 2 | +1.73% | 0 | 232 / 0 / 0 | −1.25% | 0 |
| Graviton4 | [shipped](results/c304-zstd-release-8f2aa0c-graviton4-shipped.csv) | 210 / 18 / 4 | +4.01% | 0 | 212 / 19 / 1 | +1.22% | 0 |
| Xeon 6975P-C | [native](results/c304-zstd-release-8f2aa0c-xeon-native.csv) | 221 / 10 / 1 | +0.59% | 0 | 227 / 5 / 0 | −0.09% | 0 |
| Xeon 6975P-C | [shipped](results/c304-zstd-release-8f2aa0c-xeon-shipped.csv) | 227 / 5 / 0 | +0.78% | 0 | 226 / 6 / 0 | +0.48% | 0 |

Seven losses were to zefiro on Graviton4. The native build lost in one call on 512 B `canada` at levels 9 and 19.
The shipped build lost both operations on 4 KiB `canada` at level 19.
It also lost in one call on 64 KiB `citm_catalog` at levels 1, 3, and 9.
On Xeon, the native build lost one call on 4 KiB `nci` at level 3 to structured-zstd.
[All Linux scores](results/c304-zstd-release-8f2aa0c-linux-scores.csv)

Both shipped sessions that exceeded 5% in earlier comparisons won.
On Graviton4, 512 B `sao` at level 1 took 227.39 µs per rotation against 314.34 µs for rust-zstd (−27.66%).
On Xeon, 1 MiB `nci` at level 9 took 835.36 µs against 860.79 µs for structured-zstd (−2.95%).

#### macOS

Two GitHub Actions runners used macOS 15.8.3 on virtual Apple M1 processors with three logical CPUs.
Each build passed 19 Zstd tests and decoded the same 232 inputs in both call modes.
The runners varied the stack offset by 512 bytes between positions. Idle CPU time before each position ranged from 85.77% to 98.23%.
One earlier shipped job stopped at the 80% idle check before it timed any case.
The next shipped job allowed more time for that check. It used the same limit.

Both builds met the 5% limit in all 928 cells. Rscodec won 154 and tied 774.
The eight medians overlapped a rival's range in most cases. The largest gap was 4.97% on native one-call 512 B `dickens` at level 1.
All 7,424 rscodec rows recorded zero allocations and zero peak heap bytes after setup.

| Host | Build and rows | One call | Worst gap | Over 5% | Session | Worst gap | Over 5% |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| GitHub Mac | [native](results/c304-zstd-release-8f2aa0c-github-mac-native.csv) | 16 / 216 / 0 | +4.97% | 0 | 20 / 212 / 0 | +4.37% | 0 |
| GitHub Mac | [shipped](results/c304-zstd-release-8f2aa0c-github-mac-shipped.csv) | 62 / 170 / 0 | +4.66% | 0 | 56 / 176 / 0 | +4.75% | 0 |

[All macOS scores](results/c304-zstd-release-8f2aa0c-macos-scores.csv) · [Native job](https://github.com/loadingalias/rscodec/actions/runs/49468290661/job/152282027297) · [Shipped job](https://github.com/loadingalias/rscodec/actions/runs/49475978029/job/152307539510)

### Zstandard Frames on Several Threads at `f0a8356`

On 2026-12-17, Xeon 6975P-C (`c8i.2xlarge`) and Graviton4 (`c8g.2xlarge`) ran the `zstd-decode-threads` rows of the shipped build, at one stack position.
A filter that names this group selects these rows and no other row. Each host has 8 vCPUs. The rows ran on one CPU of each of four cores.
A cell is a rotation of 1 MiB chunks, or the first 8 MiB of a file as one frame, at levels 1, 3, 9, and 19: 84 cells in all.
rscodec ran the pool of the [`zstd_threads` example](../examples/zstd_threads/pool.rs), whose threads the row starts. zefiro 1.1.0 ran with the same count of threads.
Each row checked its output against the input before the timer. A ratio compares two medians, and a ratio below 1 means less time for rscodec.

| Host | Threads | Cells over 5% | Median ratio | Largest ratio |
| --- | ---: | ---: | ---: | --- |
| Xeon | 1 | 0 | 0.878 | 0.943: 1 MiB `nci`, level 1 |
| Xeon | 2 | 0 | 0.841 | 0.950: 1 MiB `mozilla`, level 9 |
| Xeon | 4 | 3 | 0.740 | 1.233: 8 MiB `mozilla`, level 1 |
| Graviton4 | 1 | 0 | 0.968 | 1.024: 8 MiB `osdb`, level 19 |
| Graviton4 | 2 | 1 | 0.961 | 1.077: 1 MiB `mozilla`, level 9 |
| Graviton4 | 4 | 34 | 1.029 | 1.421: 8 MiB `nci`, level 19 |

On Xeon, the three cells over 5% are 8 MiB `mozilla`, `samba`, and `nci` at level 1. On Graviton4, 24 of the 34 cells are 8 MiB frames.
On the 8 MiB frames, 4 threads took 0.26 to 0.56 of the one-thread time of rscodec on Graviton4, and zefiro took 0.26 to 0.50.
This comparison does not meet the 5% limit. One position also does not qualify a cell.
[Xeon rows](results/c319-zstd-threads-f0a8356-xeon-shipped-screen.csv) · [Graviton4 rows](results/c319-zstd-threads-f0a8356-graviton4-shipped-screen.csv)

### Zstandard Frames on Several Threads at `5ed06d7`

On 2026-12-17, Xeon 6975P-C (`c8i.2xlarge`) and Graviton4 (`c8g.2xlarge`) ran the `zstd-decode-threads` rows of the shipped and the native build.
The rows ran on one CPU of each of four cores. Each row ran at one stack position, and each cell over 1% then ran at eight positions 512 bytes apart.
A gap compares the mean of the eight medians of rscodec with that of zefiro. A positive gap means more time for rscodec.
The pool of the [`zstd_threads` example](../examples/zstd_threads/pool.rs) lends each frame a `Check`. From 4 threads, its workers hash the output before they decode a block.
With 2 threads, a worker hashes only when no block waits, and the caller hashes the output more than 512 KiB behind stage 3.

| Host | Build | Threads | Cells over 1% at one position | Largest gap at eight positions |
| --- | --- | ---: | ---: | --- |
| Xeon | shipped | 2 | 4 | +4.76%: 1 MiB `dickens`, level 9 |
| Xeon | shipped | 4 | 0 | — |
| Xeon | native | 2 | 3 | +7.86%: 1 MiB `dickens`, level 3 |
| Xeon | native | 4 | 0 | — |
| Graviton4 | shipped | 2 | 6 | +2.32%: 8 MiB `nci`, level 1 |
| Graviton4 | shipped | 4 | 9 | +4.51%: 1 MiB `mozilla`, level 19 |
| Graviton4 | native | 2 | 0 | — |
| Graviton4 | native | 4 | 2 | +3.00%: 8 MiB `x-ray`, level 19 |

With 4 threads, each cell meets the 5% limit on both hosts and in both builds. With 2 threads, two Xeon cells of the native build do not: 1 MiB `dickens` at level 3 (+7.86%) and at level 9 (+6.98%).
Each of the eight positions of these cells lost. In one Xeon run at `5d35aa9`, the pool without a `Check` took 0.969 and 0.934 of the time of zefiro on these cells, and the pool with it 1.031 and 1.038.
On Graviton4 with 2 threads, the pool without a `Check` took 1.045 to 1.090 of the time of zefiro on 1 MiB `mozilla` at level 9 in three runs. The pool with it took 0.848 to 0.868 in four runs.
One position does not qualify a 4-thread cell on Graviton4. On 8 MiB `dickens` at level 19, the pool of `b3edd7c` gave 0.791 at one position on one host and +10.15% at eight positions on another.
[Xeon shipped](results/c323-zstd-threads-5ed06d7-xeon-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-5ed06d7-xeon-shipped-near.csv)) ·
[Xeon native](results/c323-zstd-threads-5ed06d7-xeon-native-screen.csv) ([eight positions](results/c323-zstd-threads-5ed06d7-xeon-native-near.csv)) ·
[Graviton4 shipped](results/c323-zstd-threads-5ed06d7-graviton4-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-5ed06d7-graviton4-shipped-near.csv)) ·
[Graviton4 native](results/c323-zstd-threads-5ed06d7-graviton4-native-screen.csv) ([eight positions](results/c323-zstd-threads-5ed06d7-graviton4-native-near.csv))

#### The Hash Rules of the Pool

Three screens set the rules, each with zefiro in the same process. Each screen ran each row at one stack position.

1. At `5d35aa9`, an idle thread took the lock of `Check` on each turn, also with nothing to hash. On Graviton4 with 4 threads, 82 of 84 cells were over 5%, and 1 MiB `mozilla` at level 19 took 4.541 of the time of zefiro.
   At `0cbbd7b`, an idle thread reads first, and the same pool had 1 cell over 5% at 4 threads. [Lock at `5d35aa9`](results/c323-zstd-threads-5d35aa9-graviton4-hash-rules.csv) · [Read first at `0cbbd7b`](results/c323-zstd-threads-0cbbd7b-graviton4-hash-rules.csv)
2. At `0cbbd7b`, threads that hashed only while they waited lost 10 cells at 4 threads, and a fixed lag of 2 MiB lost 24. The caller hashing after each block, as in the rule for 2 threads, lost 1.
3. A `perf` profile at `b3edd7c` on Graviton4 with 4 threads split the samples by thread. On 8 MiB `nci` at level 1, the caller of rscodec gave the hash 5.4% of all samples and its copies 18.9%. zefiro's caller gave the hash none, and its workers hash before they decode.
   With that order, 4 threads had 1 cell over 5% in the shipped build, 0 in the native build, and 0 on Xeon. With 2 threads, the same order put 6 Xeon cells over 5%, so it starts at 4 threads.
   [Graviton4 shipped](results/c323-zstd-threads-b3edd7c-graviton4-shipped-hash-first.csv) · [Graviton4 native](results/c323-zstd-threads-b3edd7c-graviton4-native-hash-first.csv) · [Xeon shipped](results/c323-zstd-threads-b3edd7c-xeon-shipped-hash-first.csv)

### Zstandard Frames on Several Threads at `8cf1049`

On 2026-12-17, the hosts and the method of the comparison at `5ed06d7` ran `8cf1049`.
Below 4 threads, its pool lends a frame a `Check` only on AArch64. On x86-64, stage 3 hashes each block after its copies, as at `7414aa7`.

| Host | Build | Threads | Cells over 1% at one position | Largest gap at eight positions |
| --- | --- | --- | ---: | --- |
| Xeon | shipped | 2 | 0 | — |
| Xeon | shipped | 4 | 0 | — |
| Xeon | native | 2 | 0 | — |
| Xeon | native | 4 | 0 | — |
| Graviton4 | shipped | 2 | 3 | +4.31%: 1 MiB `reymont`, level 9 |
| Graviton4 | shipped | 4 | 4 | +6.27%: 1 MiB `mr`, level 19 |
| Graviton4 | native | 2 | 0 | — |
| Graviton4 | native | 4 | 2 | +1.92%: 8 MiB `x-ray`, level 19 |

One cell does not meet the 5% limit: 1 MiB `mr` at level 19 with 4 threads in the shipped build on Graviton4. Each of its eight positions took more time than zefiro.
Its 4-thread pool is the pool of `848cad2` and `5ed06d7`, where other Graviton4 hosts gave +4.41% and +0.93%.
[Xeon shipped](results/c323-zstd-threads-8cf1049-xeon-shipped-screen.csv) · [Xeon native](results/c323-zstd-threads-8cf1049-xeon-native-screen.csv) ·
[Graviton4 shipped](results/c323-zstd-threads-8cf1049-graviton4-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-8cf1049-graviton4-shipped-near.csv)) ·
[Graviton4 native](results/c323-zstd-threads-8cf1049-graviton4-native-screen.csv) ([eight positions](results/c323-zstd-threads-8cf1049-graviton4-native-near.csv))

#### The Hash with 2 Threads on Each Host

At `5ed06d7`, one process on each host timed pools with 2 threads against zefiro, at eight stack positions. Xeon ran the native build, and Graviton4 the shipped build.
With the shared hash, a worker hashes when no block waits, and the caller hashes the output more than 512 KiB behind stage 3. Without it, stage 3 hashes each block.

| Cell | Xeon, shared hash | Xeon, stage 3 | Graviton4, shared hash | Graviton4, stage 3 |
| --- | ---: | ---: | ---: | ---: |
| 1 MiB `dickens`, level 3 | +6.68% | −7.48% | −8.70% | −0.97% |
| 1 MiB `dickens`, level 9 | +5.34% | −8.49% | −4.73% | +0.96% |
| 1 MiB `reymont`, level 3 | +3.17% | −9.57% | −6.86% | +0.25% |
| 1 MiB `mozilla`, level 9 | −21.12% | −5.17% | −13.92% | +5.66% |
| Largest of 8 cells | +6.68% | −5.17% | +2.36% | +5.66% |

A worker lag of 256 KiB or 512 KiB helped neither host. Their largest gaps were +8.05% and +4.49% on Xeon, and +8.31% and +6.88% on Graviton4.
A profile of 1 MiB `dickens` at level 3 on Xeon found the cost in stage 3. With the shared hash, its copies took about 40% more time for each frame.
[Xeon](results/c323-zstd-threads-5ed06d7-xeon-native-2-thread-lags.csv) · [Graviton4](results/c323-zstd-threads-5ed06d7-graviton4-shipped-2-thread-lags.csv) ·
[Xeon, first run](results/c323-zstd-threads-5ed06d7-xeon-native-2-threads.csv) · [Graviton4, first run](results/c323-zstd-threads-5ed06d7-graviton4-shipped-2-threads.csv)

#### A Wake after Each Block at `d8fcf28`

On 2026-12-18, the method of `5ed06d7` ran `d8fcf28`. After the last plan of a frame, its caller woke a sleeping thread after each block of stage 3.
`d14564a` reverts it. Xeon had no cell over 1% in either build. Graviton4 had these cells over 5% at eight positions:

| Build | Threads | Cell | Gap |
| --- | ---: | --- | ---: |
| native | 4 | 1 MiB `dickens`, level 3 | +12.80% |
| native | 4 | 1 MiB `canada`, level 1 | +8.48% |
| native | 4 | 1 MiB `osdb`, level 3 | +6.00% |
| shipped | 4 | 1 MiB `mozilla`, level 19 | +5.25% |

In the same process, the shipped build on Graviton4 also ran the pool of `8cf1049`, at eight positions:

| Cell | Threads | `d8fcf28` | `8cf1049` |
| --- | ---: | ---: | ---: |
| 1 MiB `mr`, level 19 | 4 | +1.77% | +4.66% |
| 1 MiB `mozilla`, level 19 | 4 | +2.87% | +1.42% |
| 1 MiB `dickens`, level 19 | 4 | −3.83% | −5.86% |
| 1 MiB `reymont`, level 9 | 4 | −9.23% | −20.27% |

With 2 threads, the two pools differed by at most 1.3% on these cells. A `perf` profile of 1 MiB `mr` gave `Check::digest` on the caller 1.0% of the samples with both pools.
So the wake did not move the hash off the caller. The probable cause of the gain is threads that stayed awake. Each wake cost the caller a system call.
[Graviton4 shipped](results/c323-zstd-threads-d8fcf28-graviton4-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-d8fcf28-graviton4-shipped-near.csv), [two pools](results/c323-zstd-threads-d8fcf28-graviton4-shipped-ab.csv)) ·
[Graviton4 native](results/c323-zstd-threads-d8fcf28-graviton4-native-screen.csv) ([eight positions](results/c323-zstd-threads-d8fcf28-graviton4-native-near.csv)) ·
[Xeon shipped](results/c323-zstd-threads-d8fcf28-xeon-shipped-screen.csv) · [Xeon native](results/c323-zstd-threads-d8fcf28-xeon-native-screen.csv)

#### A Spin of 500 µs at `56a59d9`

On 2026-12-18, the same method ran `56a59d9`, which no branch keeps. A thread with no work spun for 500 µs before it slept, in place of 4096 turns.
Xeon had no cell over 1% in either build. On Graviton4, seven cases lost more than 5% at eight positions, all on 4 threads:

| Build | Cell | Gap |
| --- | --- | ---: |
| native | 1 MiB `canada`, level 1 | +11.24% |
| native | 1 MiB `reymont`, level 3 | +8.25% |
| native | 1 MiB `osdb`, level 3 | +5.96% |
| shipped | 1 MiB `osdb`, level 3 | +8.32% |
| shipped | 1 MiB `canada`, level 1 | +7.27% |
| shipped | 1 MiB `mozilla`, level 19 | +6.75% |
| shipped | 1 MiB `reymont`, level 3 | +6.18% |

1 MiB `mr` at level 19 gave +4.58% in the shipped build. On Graviton4, threads that spin longer cost the short frames more than threads that sleep.
[Graviton4 shipped](results/c323-zstd-threads-56a59d9-graviton4-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-56a59d9-graviton4-shipped-near.csv)) ·
[Graviton4 native](results/c323-zstd-threads-56a59d9-graviton4-native-screen.csv) ([eight positions](results/c323-zstd-threads-56a59d9-graviton4-native-near.csv)) ·
[Xeon shipped](results/c323-zstd-threads-56a59d9-xeon-shipped-screen.csv) · [Xeon native](results/c323-zstd-threads-56a59d9-xeon-native-screen.csv)

### Zstandard Frames on Several Threads at `f877418`

On 2026-12-18, the hosts and the method of the comparison at `5ed06d7` ran `f877418`. Each threaded case met the 5% limit on both hosts and in both builds.
With one block left in a frame, the pool now lets its threads hash all the output before that block. `finish` then hashes only the last block.

| Host | Build | Threads | Cells over 1% at one position | Largest gap at eight positions |
| --- | --- | --- | ---: | --- |
| Xeon | shipped | 2 | 0 | — |
| Xeon | shipped | 4 | 0 | — |
| Xeon | native | 2 | 0 | — |
| Xeon | native | 4 | 0 | — |
| Graviton4 | shipped | 2 | 4 | +4.45%: 1 MiB `reymont`, level 9 |
| Graviton4 | shipped | 4 | 2 | +3.39%: 1 MiB `mr`, level 19 |
| Graviton4 | native | 2 | 0 | — |
| Graviton4 | native | 4 | 1 | +3.52%: 8 MiB `x-ray`, level 19 |

A profile of the pool of `8cf1049` found the cause. On 1 MiB `mr` at level 19, the hash took 5.6% of the samples of the caller, and zefiro's caller 0.3%.
With a lag of one block there, `finish` waited for a thread that hashed the block before the last one, then hashed the last block.
In one process on each Graviton4 host, both pools ran at eight positions on 4 threads. Each gap compares the pool with zefiro:

| Build | Cell | `f877418` | `8cf1049` |
| --- | --- | ---: | ---: |
| shipped | 1 MiB `mr`, level 19 | +1.12% | +4.96% |
| shipped | 1 MiB `mozilla`, level 19 | +1.33% | +4.87% |
| shipped | 1 MiB `dickens`, level 19 | −6.39% | −4.89% |
| native | 1 MiB `canada`, level 1 | −10.92% | −7.82% |
| native | 1 MiB `dickens`, level 3 | −9.39% | −7.89% |
| native | 1 MiB `osdb`, level 3 | −7.30% | −5.01% |
| native | 1 MiB `reymont`, level 3 | −5.98% | −4.34% |

A third pool, whose caller did not hash while it waited, was within 1.8% of `f877418` in each cell.
[Xeon shipped](results/c323-zstd-threads-f877418-xeon-shipped-screen.csv) · [Xeon native](results/c323-zstd-threads-f877418-xeon-native-screen.csv) ·
[Graviton4 shipped](results/c323-zstd-threads-f877418-graviton4-shipped-screen.csv) ([eight positions](results/c323-zstd-threads-f877418-graviton4-shipped-near.csv), [two pools](results/c323-zstd-threads-f877418-graviton4-shipped-ab.csv)) ·
[Graviton4 native](results/c323-zstd-threads-f877418-graviton4-native-screen.csv) ([eight positions](results/c323-zstd-threads-f877418-graviton4-native-near.csv), [two pools](results/c323-zstd-threads-f877418-graviton4-native-ab.csv))

## DEFLATE Final Block Checks

Levels 6 and 9 keep a block open within 5,000 bytes of a known end unless the sequence buffer fills.
The parser now resets the symbol counter when a check reaches that region.
Each count below is a call in that region that kept the block open. Each input is the first 64 KiB of a Silesia file.

| Input | Level 6 at `883d935` | Level 6 with reset | Level 9 at `883d935` | Level 9 with reset |
| --- | ---: | ---: | ---: | ---: |
| `ooffice` | 1,823 | 4 | 1,941 | 4 |
| `sao` | 2,818 | 6 | 2,772 | 6 |
| `x-ray` | 2,858 | 6 | 2,858 | 6 |
| `osdb` | 1,082 | 3 | 1,049 | 3 |
| `mr` | 238 | 1 | 454 | 2 |
| `dickens` | 788 | 2 | 628 | 2 |

Both encoders returned identical progress and bytes on 219,284 calls across 252 streams. zlib decoded every stream to its source.
The comparison covered one call, 4 KiB input pieces, short output, sync flushes, and finish at both levels.
The 64 KiB level-6 `x-ray` stream occupied 50,722 bytes. libdeflate level 2 wrote 47,556 bytes.

## DEFLATE Three-Byte Matches

The comparison used the first 64 KiB of each file at level 6 on M1 Pro.
Each instruction count covers 12 one-call encodes of the same chunk after setup.
The historical parser uses the three-byte matches of `6ca8b42` with the final-block change from `9dfb200`.
zlib decoded each prototype's output to the original bytes on six files at levels 6 and 9.

| Parser | `x-ray` bytes | Instructions (millions) | `ooffice` bytes | Instructions (millions) |
| --- | ---: | ---: | ---: | ---: |
| Branch (`9dfb200`) | 50,722 | 6.70 | 33,007 | 5.46 |
| Historical three-byte matches | 47,454 | 10.11 | 32,146 | 7.00 |
| Take three-byte matches immediately | 47,454 | 9.59 | 32,380 | 6.98 |
| Compare symbol probabilities by multiplication | 47,413 | 9.26 | 32,147 | 6.76 |
| Same cost, search only the newest four-byte candidate¹ | 47,448 | 8.92 | 32,975 | 5.89 |
| libdeflate level 2 | 47,556 | — | 32,731 | — |

¹ The restricted search applied only where the historical parser accepted three-byte matches.

Looking one byte ahead improved 30 of 9,431 three-byte matches on `x-ray` and 585 of 2,746 on `ooffice`.
With the probability comparison, deeper searches improved 420 of 48,357 four-byte searches on `x-ray` and 1,470 of 31,345 on `ooffice`.
Restricting the search then exceeded the libdeflate size on `ooffice` by 244 bytes.

A separate build counted instructions around the parser and the block writer on eight encodes.
On `x-ray`, the probability comparison added 2.21 million parser instructions and 0.28 million block-writer instructions per stream against `9dfb200`.
On `ooffice`, it added 1.16 million and 0.14 million. All three prototypes also increased the level-6 `dickens` size and instruction count.

## DEFLATE Match Costs Across Rotations

The size rule compares the total bytes across all chunks of a rotation. The 64 KiB `x-ray` and `ooffice` rotations each have 16 chunks.
The historical three-byte parser used the block-split counter to estimate the cost of a match.
With the final-block change from `9dfb200`, that counter omitted earlier symbols after each reset within 5,000 bytes of a known end.
On level-6 `x-ray`, 8,166 of 147,058 price checks received a wrong total. The actual symbol counts changed 470 decisions at those positions.
Preserving the total removed every count mismatch. The 16 streams then used 717,091 bytes, down from 717,214.

The first `dickens` chunk contained 81 distinct bytes in its first 4 KiB. Only 58 occurred more than four times.
A prototype used the parser's existing frequency cutoff at block start to decide whether to search for three-byte matches.
It kept all 16 `dickens` streams byte-identical to `9dfb200` at both levels.
With a price calculation for each match, level 6 took 20.6% longer than size-eligible zenflate on `x-ray` and 12.9% less time on `ooffice`.

A second prototype started each block with fixed DEFLATE prices. When it checked block statistics, it estimated prices from the literal, length, and distance counts.
The table gives one-call means for level 6 at one M1 Pro stack position. Each encoder ran four batches of two rotations.
The benchmark adapters selected the first level on each rival scale whose output fit the size rule. The CSV also includes the smallest output of each remaining rival.

| Input | Prototype Bytes | Prototype Mean (µs) | Fastest Eligible Pure Rust Rival | Rival Bytes | Rival Mean (µs) |
| --- | ---: | ---: | --- | ---: | ---: |
| `x-ray` | 714,946 | 875.1 | zenflate effort 18 | 713,819 | 861.6 |
| `ooffice` | 589,370 | 934.8 | zenflate effort 13 | 589,248 | 1,033.7 |

Separate paired runs compared that prototype with `9dfb200`. On 64 KiB `twitter`, mean time rose from 281.5 to 321.0 µs and instructions rose by 19.3%.
On 64 KiB `mr`, mean time rose from 679.3 to 806.4 µs. The extra 882 bytes also made libdeflate level 6 eligible in place of level 7.
The timing ranges overlapped in both controls. The increase in text instructions and mean time kept the prototype out of the encoder. [All timing batches, sizes, and instruction counts](results/c312-deflate-price-times-m1.csv)

The size check covered 50 input and level combinations. Libdeflate decoded all 16,446 prototype streams and all 16,446 baseline streams to the source bytes.
Both levels reduced the total bytes of the `x-ray`, `ooffice`, and `sao` rotations at 4 KiB, 64 KiB, and 1 MiB.
Both levels grew on each `mr` rotation and on 1 MiB `osdb`. [All size totals and byte-identical stream counts](results/c312-deflate-price-sizes-m1.csv)

## Three-Byte Matches Within DEFLATE Literal Runs

Three diagnostic parsers kept every block boundary and every match of four or more bytes from `9dfb200`.
Only a run of three or more consecutive literals could supply a new match. Every source stayed in the 32 KiB DEFLATE window.
The first parser searched the nearest occurrence at any earlier byte position.
The other two indexed only triples wholly inside literal runs. One cleared its index at each block. The other kept it until the stream ended.

A first pass chose the earliest available triple in each literal run to estimate the code lengths for that block.
A backward pass chose the lower estimated bit count at each byte, including the distance extra bits.
The production block writer then counted and emitted each block with its actual codes. Python's zlib decoded all 242 streams from each prototype to the source bytes.

| Level 6, 64 KiB rotations | Baseline bytes | Any source position | Literal index per block | Literal index per stream | libdeflate level 2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `x-ray` | 741,728 | 710,639 | 730,173 | 719,222 | 720,943 |
| `ooffice` | 604,460 | 588,090 | 596,672 | 596,251 | 600,362 |
| `sao` | 799,848 | 784,877 | 786,314 | 786,314 | 795,358 |
| `mr` | 351,035 | 352,226 | 354,089 | 354,106 | 359,937 |
| `dickens` | 409,668 | 409,508 | 409,987 | 410,084 | 424,436 |

The 16 `x-ray` chunks contained 109 blocks and 569,555 eligible triple starts. Keeping the index across blocks raised matching starts from 134,292 to 218,141.
That change saved 10,951 bytes across the rotation. Against the baseline, the per-stream index grew 15 of 16 `mr` chunks and all 16 `dickens` chunks.
The experiments used an exact temporary index and allocated scratch storage. The production encoder still needs a bounded index and timing against size-eligible rivals.
[All sizes and match counts at levels 6 and 9](results/c312-deflate-literal-spans.csv)

## Bounded DEFLATE Match Index

A direct index used 64 KiB throughout each 64 KiB rotation. Each entry named the most recent position with its hash.
The parser checked all three source bytes and required a distance below 32 KiB.
With 16,384 four-byte positions, it found 194,704 matching starts on level-6 `x-ray`. It wrote 723,032 bytes.
Packing 32,768 two-byte positions into the same space recovered 14,495 starts. It wrote 720,659 bytes. Libdeflate level 2 wrote 720,943.

The parser also compared the original and proposed block costs. It counted the dynamic header, symbol bits, extra bits, and stored-block alignment.
It kept the original parse on a tie. Across both levels, none of the 242 streams grew against `9dfb200`.
On level-6 `mr`, this reduced the rotation from 354,121 proposed bytes to 350,973. The original wrote 351,035.
On `dickens`, 15 of 16 chunks kept their original bytes at each level. Python's zlib verified all 242 streams for each of the three trials.
[All rotation sizes and match counts](results/c312-deflate-literal-spans.csv)

The 1 MiB trial verified each source triple after wrapping the 16-bit position. It compared one call with 4 KiB input pieces and 509-byte outputs.
The production session can drop history that a second pass over an open block needs. Seven of eight 1 MiB sessions then differed from one call.
Keeping the 32 KiB before the open block in the existing window restored identical output in all eight cases.
The same check passed for all eight 64 KiB sessions. Python's zlib decoded the one-call and fragmented streams from both window policies.

| 1 MiB input | Level | One-call bytes | Old session bytes | First differing byte¹ | Bytes moved by old slides | Bytes moved retaining block history |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `x-ray` | 6 | 715,927 | 715,936 | 146,411 | 462,716 | 580,171 |
| `x-ray` | 9 | 715,927 | 715,936 | 146,411 | 462,716 | 580,171 |
| `sao` | 6 | 778,809 | 778,969 | 50,352 | 917,482 | 1,015,786 |
| `sao` | 9 | 776,003 | 776,162 | 50,222 | 917,482 | 1,015,786 |
| `mr` | 6 | 344,497 | 344,497 | Equal | 598,342 | 910,192 |
| `mr` | 9 | 340,245 | 340,245 | 321,860 | 731,974 | 895,814 |
| `dickens` | 6 | 394,173 | 394,181 | 80,584 | 879,558 | 912,326 |
| `dickens` | 9 | 389,321 | 389,322 | 103,822 | 757,980 | 1,043,415 |

¹ Output offsets start at zero. The level-9 `mr` streams had equal lengths and different bytes.

Only the source index had fixed storage. The temporary parser still allocated its price and match arrays and planned both block costs.
The size results leave the production workspace, text speed, and timing against the fastest eligible rival open.

## DEFLATE Matches Within the Encoder Workspace

A prototype used half the existing 65,536-entry match table for four-byte hashes at levels 6 and 9. The other half indexed three-byte hashes.
The pending-output buffer held candidate positions and distances until the block writer needed it. A backward pass chose between overlapping matches.
The parser expanded the sequence list in place. It compared the original and proposed block costs before writing.
The prototype and the production encoder each occupied 670,008 bytes on M1 Pro.

The bounded parser gave the same bytes as the allocating parser with the same match table on all 512 checked streams.
The checks covered 242 inputs at 64 KiB and 14 inputs at 1 MiB, each in one call and in a session.
Each session used 4 KiB input pieces and 509-byte output buffers. Python's zlib verified every stream.
All 32,578 bounded encode calls used zero heap allocations after setup. Every candidate list fit in the pending-output buffer.

| Level 6, rotating 64 KiB inputs | Original bytes | Bounded parser bytes | libdeflate level 2 bytes |
| --- | ---: | ---: | ---: |
| `x-ray` | 741,728 | 720,660 | 720,943 |
| `ooffice` | 604,460 | 596,585 | 600,362 |
| `sao` | 799,848 | 786,572 | 795,358 |
| `osdb` | 437,862 | 437,893 | 454,269 |
| `mr` | 351,035 | 350,983 | 359,937 |
| `dickens` | 409,668 | 409,748 | 424,436 |

The smaller four-byte index changed some original matches. The level-6 `dickens` rotation grew by 80 bytes. [All 16 size rows](results/c312-deflate-bounded-matches.csv)

At these sizes, raw DEFLATE level-6 timing must include zlib-rs level 9, zenflate level 5, and zenflate effort 11 on both binary rotations.
Miniz_oxide qualifies at level 3 on `x-ray` and level 4 on `ooffice`. The native libdeflate comparison qualifies at level 5 on both.
Libdeflate decoded all 1,568 rival streams to their source bytes. The [Linux timing comparison](#deflate-bounded-parser-timings) records text speed and the result against the eligible rivals.

## DEFLATE Bounded Parser Timings

The production encoder kept its single parse. A second pass found shorter streams on some binary inputs. It slowed every text control at both levels on both hosts.

Each Linux host timed eight 64 KiB rotations at levels 6 and 9, in one call at eight stack positions.
The size scan used the production benchmark's level selection for each parser. The comparison used the fastest measured pure-Rust configuration that wrote no more bytes.
The harness also timed libdeflate as a reference. The caller buffers used the allocation policy of the benchmark at `28a2e72`.

Each host timed 137 encoder, input, and level combinations at each position. Libdeflate decoded every stream back to its input.
Both rscodec encoders allocated zero bytes after setup. The 1,096 timing rows took 341.09 seconds on Xeon and 341.86 seconds on Graviton4. [All timing, size, and heap rows](results/c312-deflate-bounded-timings.csv)

| Host | Encoder | Wins | Ties | Losses | Over 5% slower |
| --- | --- | ---: | ---: | ---: | ---: |
| Xeon 6975P-C | Production | 10 | 0 | 6 | 6 |
| Xeon 6975P-C | Two passes | 3 | 1 | 12 | 10 |
| Graviton4 | Production | 12 | 2 | 2 | 2 |
| Graviton4 | Two passes | 4 | 0 | 12 | 10 |

At level 6, the second pass reduced `x-ray` from 741,728 to 720,660 bytes.
It took 93.94% longer on Xeon and 107.89% longer on Graviton4 than production.
It trailed the size-eligible zenflate effort 11 by 80.20% and 67.02%, respectively.
Across `dickens`, `twitter`, and `citm_catalog`, encode time rose by 8.61–33.73% on Xeon and 8.99–28.72% on Graviton4.
Even the fastest stack position for the prototype took longer than the slowest production position in every text comparison. [Original size results](results/c312-deflate-bounded-matches.csv)

## DEFLATE Match Search Instructions

The level-6 and level-9 match search checks a four-byte prefix and four bytes near the longest known match.
Three trials changed these checks without changing the parse.
Each trial reproduced the production encoder's bytes on 4,160 streams at 4 KiB, 64 KiB, and 1 MiB. Python's zlib decoded each stream to its input.

On M1 Pro, each process encoded eight rotations of 64 KiB chunks from one file. The count includes process setup.
Each trial had its own production comparison. The percentages give the change in retired instructions across 16 file and level combinations. [All 48 comparisons](results/c312-deflate-match-search.csv)

| Search change | Cases with more instructions | Range |
| --- | ---: | ---: |
| Compare an eight-byte prefix | 15 of 16 | −0.05% to +23.62% |
| Skip the second check when the addresses match | 5 of 16 | −1.42% to +1.74% |
| Combine the two comparisons in one branch | 14 of 16 | −1.02% to +6.25% |

Skipping the duplicate check saved 1.42% on level-9 `x-ray`. It added 1.74% on level-9 `twitter` and 1.72% on level-6 `citm_catalog`.
Combining the comparisons added 4.13% on level-6 `mr` and 6.25% on level 9. These trials gave no basis for a new timing run.

## Four Recent DEFLATE Match Positions

A prototype stored the four newest positions of each four-byte hash together. At levels 6 and 9 it searched those positions in order.
The encoder workspace fell from 670,008 to 604,472 bytes. The prototype wrote larger streams in all 44 file, size, and level comparisons.

On Graviton4, libdeflate decoded 4,158 streams from each encoder to the original bytes. All 176 fragmented encodes matched the prototype's one-call output.
For ten of 30 binary comparisons its output fit within the libdeflate level-2 size. All 14 text comparisons met that size.
[All size totals](results/c312-deflate-four-positions-sizes.csv)

At 64 KiB, the level-6 `x-ray` rotation grew from 741,728 to 742,902 bytes. Libdeflate level 2 wrote 720,943 bytes.
The prototype took 45.13% longer than the production encoder. Level-9 `mr` took 48.25% less time, but grew from 348,123 to 358,842 bytes.
On `citm_catalog`, level 6 took 32.53% longer and level 9 took 9.86% longer. Both text comparisons lost at all eight stack positions.
The run took 73.61 seconds for 256 timings. Both encoders used zero heap after setup. [Graviton4 timings](results/c312-deflate-four-positions-times.csv)

## Three-Byte Match Searches

Two Graviton4 trials used the first input bytes to select a match finder at levels 6 and 9.
The first searched two recent positions per three-byte prefix. The second kept the longer search and consulted a separate index after a miss.
Libdeflate checked 4,158 streams per encoder in each trial. All 176 fragmented encodes in each trial matched one call.

| Finder | Binary totals within libdeflate level 2 | Level-6 `x-ray` bytes at 64 KiB | Time change from production |
| --- | ---: | ---: | ---: |
| Production | 13 of 30 | 741,728 | Reference |
| Two recent positions | 13 of 30 | 742,635 | +27.07% |
| Separate three-byte index | 20 of 30 | 734,683 | +53.46% |
| libdeflate level 2 | 30 of 30 | 720,943 | — |

At level 6, the separate index wrote 598,510 bytes on `ooffice` and 788,300 bytes on `sao` at 64 KiB.
Both fit within the libdeflate level-2 totals. Encoding took 29.83% and 38.78% longer than production.
[Two-position sizes](results/c312-deflate-two-positions-sizes.csv) · [Separate-index sizes](results/c312-deflate-separate-index-sizes.csv)

Both trials reproduced all 1,418 production text streams. The `dickens` timings still rose at both levels over eight stack positions.
The increases were 0.59–0.83% with two positions and 1.00–1.20% with the separate index.
Each encoder allocated zero bytes after setup. [Two-position timings](results/c312-deflate-two-positions-times.csv) · [Separate-index timings](results/c312-deflate-separate-index-times.csv)

At 64 KiB, the first rule selected all 16 `x-ray` chunks and none of the 16 `ooffice` chunks.
The second selected all 16 on `x-ray` and 15 on `ooffice`.
The first `x-ray` stream with the separate index contained 3,216 three-byte matches. It used six blocks against nine in production.
[Two-position selections](results/c312-deflate-two-positions-selection.csv) · [Separate-index selections](results/c312-deflate-separate-index-selection.csv)

## Greedy DEFLATE Parsing on Binary Input

Three parsers chose matches immediately on streams with a large sampled alphabet. The text controls used the production lazy parse.
Each parser used 670,008 bytes of workspace. Libdeflate verified all 4,158 streams per encoder. Each of 176 fragmented encodes matched one call. [Selected chunks](results/c312-deflate-separate-index-selection.csv)

| Parser | Binary totals within libdeflate level 2 | Level-6 `x-ray` bytes at 64 KiB | Level-6 `x-ray` time against production |
| --- | ---: | ---: | ---: |
| One three-byte chain | 15 of 30 | 723,375 | −1.43% |
| Separate three-byte and four-byte indexes | 24 of 30 | 718,419 | +23.73% |
| Read both indexes one position ahead | 27 of 30 | 718,419 | +14.44% |

The last trial also gave each index twice as many slots on short streams. The three remaining size losses were all at level 6.
At 4 KiB and 64 KiB, `sao` exceeded libdeflate level 2 by 98 and 1,364 bytes. At 1 MiB, `ooffice` exceeded it by 254 bytes.
All 1,418 text streams matched production byte for byte in every trial. On Graviton4, both `dickens` controls took longer at every position.
Each trial kept the production encoder on the same host and measured eight stack positions. Every timed encoder used zero heap after setup.

The single chain led production in nine of ten timed binary cases. Reading ahead beat the separate-index parser in all ten.
On the first 64 KiB of `x-ray`, an independent replay matched all 36,099 token decisions. Older chain entries supplied 734 matches the newest entry missed.
[Chain search counts](results/c312-deflate-greedy-chain-census.csv)

| Trial | Bytes and independently checked streams | Eight-position timings |
| --- | --- | --- |
| One chain | [Size totals](results/c312-deflate-greedy-sizes-graviton4.csv) | [256 rows](results/c312-deflate-greedy-times-graviton4.csv) |
| Separate indexes | [Size totals](results/c312-deflate-twoindex-sizes-graviton4.csv) | [256 rows](results/c312-deflate-twoindex-times-graviton4.csv) |
| Read ahead | [Size totals](results/c312-deflate-ahead-sizes-graviton4.csv) | [384 rows](results/c312-deflate-ahead-times-graviton4.csv) |

## Bounded Lookahead For Three-Byte DEFLATE Matches

For wide binary alphabets, levels 6 and 9 look for matches of three and four bytes in separate indexes.
Before taking a three-byte match, the parser checks for a longer match at the next byte.
Both matches must start inside the current stream's 32 KiB history. Each match checks the source bytes.
The indexes share the existing workspace. Compact positions wrap every 64 KiB. Reset initializes no table and the next stream initializes only the range it uses.

The encoder occupied 670,008 bytes on M1 Pro. It met libdeflate level-2 size on all 30 binary rotations.
All 1,418 text streams matched the previous production encoder. Libdeflate decoded all 4,158 outputs.
Encoding in 4,093-byte input pieces and 257-byte output buffers gave the same bytes as one call on every stream.
The interval-based index and wrapping index produced identical bytes on 2,736 of 2,740 binary streams.
A later change to index initialization kept all 4,158 outputs byte-identical. [All 44 size rows](results/c312-deflate-bounded-lookahead-sizes-m1.csv)

| Earlier level-6 loss | Chunk | Previous compact bytes | Lookahead bytes | libdeflate level 2 |
| --- | ---: | ---: | ---: | ---: |
| sao | 4 KiB | 851,258 | 848,321 | 851,160 |
| sao | 64 KiB | 796,600 | 792,635 | 795,358 |
| ooffice | 1 MiB | 1,170,442 | 1,168,448 | 1,170,364 |

One Mac process encoded 16 distinct 64 KiB chunks per input at level 6. Each chunk changed the order of the encoders.
The screen selected the first size-eligible level on each Rust rival's scale. It also measured the smallest output on scales with no qualifying level.
Libdeflate decoded each rival stream and supplied a C reference time.

| Input | rscodec | Fastest measured size-eligible Rust encoder | Rival time | Difference |
| --- | ---: | --- | ---: | ---: |
| x-ray | 10.713 ms | zenflate effort 11 | 10.706 ms | +0.07% |
| sao | 11.754 ms | zenflate level 4 | 12.275 ms | −4.25% |
| dickens | 11.047 ms | sirocco level 7 | 12.088 ms | −8.61% |

The timings cover one stack position. The monitor observed other processes during the `sao` and `dickens` runs.
The Xeon and Graviton4 release comparisons remain open. [All timings, sizes, and counters](results/c312-deflate-bounded-lookahead-times-m1.csv)

### Lookups for the Next DEFLATE Match

At level 9, the current encoder took 11.763 ms for sixteen 64 KiB `x-ray` chunks on M1 Pro. Zenflate effort 11 took 11.586 ms.
The outputs totaled 718,702 and 715,547 bytes. The two-byte difference from rscodec level 6 kept the same eligible rival configurations.
Libdeflate decoded every output from each encoder to its original input. The run used one stack position. [All encoder times and sizes](results/c312-deflate-next-position-times-m1.csv)

The existing parser loads both hash entries for the next position before it searches for the current match.
Looking up the next position on demand reduced instructions on `x-ray` by about 8% at both levels. Each level used more than 6% more cycles.
Loading only the four-byte entry early also used more cycles at both levels. Both trials reproduced the existing encoder’s bytes on the binary and text controls.
The production parser keeps both early loads. [Paired counters against the existing parser](results/c312-deflate-next-position-counters-m1.csv)

## Reuse Of DEFLATE Match Searches

The compact parser uses a fixed hash width for each index size. It loads the next entries after a literal or a copy.
In the first 32 KiB, an empty three-byte entry rules out a four-byte match. Later, zero can name a real position.
When the next match wins, the parser keeps its full length and distance for the next iteration.
A parser call can end between those positions. The next call then searches again.

The Mac compared each stream with `8dde2b9`. All 4,158 streams kept their bytes, including with fragmented input and output.
Libdeflate decoded each one to the original input. All 44 size totals met the libdeflate level 2 limit.
Another 114 cases covered index sizes, window boundaries, and sync flushes. The encoder still occupied 670,008 bytes.

LLVM source counters gave the following work per level 9 rotation on the Mac.
A visit checks one candidate in reach. Byte pairs include the four-byte tests, overlapping comparisons, and the last mismatching word.
The two values in each column give `8dde2b9` and the candidate. These averages do not change the worst-case search limits.

| Input | Chain searches | Candidate visits | Byte pairs per input byte |
| --- | ---: | ---: | ---: |
| `sao` 4 KiB | 847,462 → 267,779 | 458,496 → 359,125 | 3.22 → 2.71 |
| `sao` 64 KiB | 772,564 → 556,190 | 3,017,279 → 2,734,825 | 14.81 → 13.26 |
| `ooffice` 1 MiB | 1,125,161 → 1,094,124 | 3,717,396 → 3,544,907 | 9.63 → 9.09 |

The [focused Linux comparison](results/c312-deflate-search-reuse.csv) used one process per input, one stack position, and 4,096-byte buffer alignment.
Each encoder ran one warm rotation and one timed rotation on CPU 3. The times include every chunk in the rotation.
The build used the pinned nightly at optimization level 3 with overflow checks and the default target CPU.
The reference was `8dde2b9`. The binary cases used the zenflate 0.4.1 effort from the earlier size-qualified comparison.
The text control compared only the two rscodec revisions.

On Xeon 6975P-C and Graviton4, the candidate took 9.9% to 15.3% less time than the reference on 4 KiB `osdb` and `x-ray`.
On 1 MiB `ooffice`, it still took 12.16% and 5.38% more time than zenflate effort 11, respectively.
This development check does not establish a result across eight stack positions.

## DEFLATE Levels 6 and 9 on Linux

Each comparison used 30 binary rotations and 14 text controls in one call on Xeon 6975P-C and Graviton4.
Each host ran the shipped and native builds at eight distinct stack addresses modulo 4,096.
The [raw DEFLATE benchmark](deflate/mod.rs) selected rival levels by output size.
For each input, the comparison uses the fastest measured Rust rival that wrote no more bytes.
If all rivals wrote more, it uses the smallest output. Libdeflate level 2 sets a separate size limit.

| Parser and scores | Wins / ties / losses | Over 5% | Largest gap | Xeon | Graviton4 |
| --- | ---: | ---: | ---: | --- | --- |
| [Bounded lookahead](results/c312-deflate-encode-982f2b6-scores.csv) | 99 / 18 / 59 | 40 | +85.48% | [shipped](results/c312-deflate-encode-982f2b6-xeon-shipped.csv) · [native](results/c312-deflate-encode-982f2b6-xeon-native.csv) | [shipped](results/c312-deflate-encode-982f2b6-graviton4-shipped.csv) · [native](results/c312-deflate-encode-982f2b6-graviton4-native.csv) |
| [Second chain search](results/c312-deflate-encode-4a9cf15-scores.csv) | 74 / 5 / 97 | 56 | +43.49% | [shipped](results/c312-deflate-encode-4a9cf15-xeon-shipped.csv) · [native](results/c312-deflate-encode-4a9cf15-xeon-native.csv) | [shipped](results/c312-deflate-encode-4a9cf15-graviton4-shipped.csv) · [native](results/c312-deflate-encode-4a9cf15-graviton4-native.csv) |
| [Prefix window check](results/c312-deflate-encode-52fea41-scores.csv) | 163 / 4 / 9 | 1 | +8.91% | [shipped](results/c312-deflate-encode-52fea41-xeon-shipped.csv) · [native](results/c312-deflate-encode-52fea41-xeon-native.csv) | [shipped](results/c312-deflate-encode-52fea41-graviton4-shipped.csv) · [native](results/c312-deflate-encode-52fea41-graviton4-native.csv) |
| [Direct reads](results/c312-deflate-encode-a0461e1-scores.csv) | 164 / 4 / 8 | 0 | +3.54% | [shipped](results/c312-deflate-encode-a0461e1-xeon-shipped.csv) · [native](results/c312-deflate-encode-a0461e1-xeon-native.csv) | [shipped](results/c312-deflate-encode-a0461e1-graviton4-shipped.csv) · [native](results/c312-deflate-encode-a0461e1-graviton4-native.csv) |

The first native Xeon run at `982f2b6` repeated a stack address at position five. The check stopped the run before it saved that position.
The first four positions kept their results. A second Xeon ran the missing four with address randomization disabled.
All 5,632 rscodec rows across the four comparisons had zero allocations after setup.

At `4a9cf15` a second search checked for a better match one byte later.
The parser also counted each byte in the initial sample to identify inputs with one frequent byte.
The 30 binary totals fell by 180,742 bytes in all. Every total met the level-2 size limit.
Libdeflate recovered all 4,158 inputs. Fragmented calls matched one call. The 1,418 text streams kept their bytes.
The median change in binary time was +12.83%. The number of binary cases over 5% rose from 39 to 51.
The frequency count also increased time on 4 KiB `citm_catalog` at level 6. Both parsers missed the speed limit.

### DEFLATE Prefix Window Check

At `52fea41` both searches check the three-byte prefix against the same history window, including after a sync flush.
A longer copy one byte later wins over a three-byte copy. A narrow header can trigger one more 4 KiB sample.
The two compact indexes share the same 670,008-byte encoder on M1 Pro. Each index uses up to 65,536 slots.

The [44 size totals](results/c312-deflate-encode-52fea41-sizes-m1.csv) met the libdeflate level 2 limit.
Against `833fe0e`, 1,312 binary streams changed and saved 33,816 bytes in total. All 1,418 text streams kept their bytes.
Libdeflate decoded all 4,158 streams. Fragmented calls matched one call.
The level 9 work counts use the [same comparison method](#reuse-of-deflate-match-searches) as at `833fe0e`.

| Input | Chain searches | Candidate visits | Depth stops | Byte pairs per input byte |
| --- | ---: | ---: | ---: | ---: |
| `sao` 4 KiB | 240,913 | 356,446 | 8,150 | 2.70 |
| `sao` 64 KiB | 494,118 | 2,600,216 | 149,356 | 11.57 |
| `ooffice` 1 MiB | 837,530 | 3,201,341 | 132,217 | 8.06 |

On 2026-12-16 each build used CPU 3 and eight stack positions 512 bytes apart.
Criterion used 10 samples, 40 ms of warm-up, and 150 ms of measurement per row.
The driver reused each build's size scan. The benchmark checked the encoded totals at each position.

All 120 binary cases stayed within the 5% limit, with 111 wins, three ties, and six losses.
The largest binary loss was 3.75% on shipped Graviton4, 64 KiB `mr`, level 9.
The 56 text cases gave 52 wins, one tie, and three losses.
Only native Graviton4, 64 KiB `citm_catalog` at level 6, missed the limit.
Its mean was 110.24 µs against 101.22 µs for sirocco level 7, a gap of 8.91%.
The two encoders wrote 32,151 and 31,787 bytes across 16 chunks, respectively.

### DEFLATE Wide Index Updates on Graviton4

The wide parser reads four overlapping words from seven bytes inside a match.
The direct version reads offsets 0, 1, 2, and 3 explicitly. It writes in position order to preserve the chain when hashes collide.
The fixed version uses the same constant shift for the full table and reads one position at a time.

On 2026-12-16 each version ran once at one stack position on CPU 3 of a separate Graviton4 `c8g.xlarge`.
Each native build used the same Criterion settings as the prefix window check.
The [42 rows](results/c312-deflate-wide-graviton4-native.csv) cover sixteen 64 KiB `citm_catalog` chunks.
Each gap compares the median time per chunk with the fastest eligible Rust rival in the same process.

| Version | Level 6 | Gap to sirocco 7 | Level 9 | Gap to zlib-rs 6 |
| --- | ---: | ---: | ---: | ---: |
| Array at `f6ff792` | 164.12 µs | +62.56% | 185.06 µs | +25.62% |
| Fixed shift | 103.02 µs | +2.01% | 125.20 µs | −14.79% |
| Direct reads | 92.06 µs | −8.83% | 113.79 µs | −22.73% |

Every version wrote 32,151 bytes at level 6 and 28,385 at level 9. Each used zero heap after setup.
Sirocco 7 wrote 31,787 bytes. Sirocco 9 wrote 11 bytes more than rscodec level 9, so it did not qualify.
The [eight-position comparison](#deflate-direct-reads-at-a0461e1) covers the direct reads on both hosts.

On M1 Pro, both alternatives reproduced all 4,158 raw streams from `f6ff792`. Libdeflate decoded each stream. Fragmented calls matched one call.
Each version passed 300 boundary checks on `sao` after a narrow header and on `citm_catalog`.
The gzip and zlib payloads matched raw DEFLATE at both levels, including across sync flushes.

### DEFLATE Direct Reads at `a0461e1`

On 2026-12-16 each of the four builds used the [prefix window settings](#deflate-prefix-window-check) at eight stack positions.
All [44 size totals](results/c312-deflate-encode-52fea41-sizes-m1.csv) stayed unchanged. Libdeflate decoded all 4,158 rscodec streams per build.
All 1,408 timed rscodec rows used zero heap after setup.

The 120 binary cases gave 111 wins, four ties, and five losses. Text kept all 52 prior wins and added one.
On native Graviton4, level 6 took 92.02 µs per 64 KiB `citm_catalog` chunk against 101.00 µs for sirocco 7.
The gap changed from +8.91% at `52fea41` to −8.89%. The two encoders wrote 32,151 and 31,787 bytes across 16 chunks.
On shipped Xeon, 4 KiB `dickens` at level 6 moved from a tie to a loss.
On native Xeon, 64 KiB `ooffice` at level 9 moved from a win to a tie.

| Host | Build | Input | Chunk | Level | Fastest eligible rival | Gap |
| --- | --- | --- | ---: | ---: | --- | ---: |
| Graviton4 | shipped | `mr` | 4 KiB | 9 | sirocco 9 | +3.54% |
| Graviton4 | shipped | `mr` | 64 KiB | 9 | sirocco 9 | +3.13% |
| Xeon | native | `dickens` | 4 KiB | 6 | sirocco 7 | +3.10% |
| Graviton4 | native | `mr` | 4 KiB | 9 | sirocco 9 | +2.93% |
| Xeon | native | `mr` | 4 KiB | 9 | sirocco 9 | +2.25% |
| Graviton4 | shipped | `dickens` | 1 MiB | 9 | sirocco 9 | +0.94% |
| Graviton4 | shipped | `sao` | 4 KiB | 9 | zenflate-effort 11 | +0.84% |
| Xeon | shipped | `dickens` | 4 KiB | 6 | sirocco 7 | +0.76% |

## Compact DEFLATE Match Positions

The prototype stores binary match positions in 16 bits. Each 32 KiB of input updates the active positions.
This gave the four-byte prefix table 65,536 entries in the same 670,008-byte encoder. Every timing row allocated zero bytes after setup.

On Graviton4, 27 of 30 binary size totals met libdeflate level 2. The three larger totals were level-6 `ooffice` at 1 MiB and `sao` at 4 KiB and 64 KiB.
They exceeded level 2 by 78, 98, and 1,242 bytes, respectively.
At 64 KiB, level-6 `x-ray` took 0.92% less time than the previous greedy parser and 15.15% more than production.
The level-6 and level-9 `dickens` controls took 0.59% and 0.42% more time than production. Both ranges exceeded production across all eight positions.
On Graviton4, the wide index and the compact index produced the same five instructions to exchange a full-width position.
Both used one 32-bit load and one 32-bit store. The compiler also used full-width accesses at the compact helper’s source lines in the library.
The cause of the text timing gap remains open.

The public round-trip test uses binary records with a shared three-byte prefix. The 4 KiB input selects the compact parser.
At levels 6 and 9, its first match starts at output byte four, has length three, and reaches four bytes back.
Both levels produced 415 bytes. In one scratch build, adding one to the distance made libdeflate return `BadData`.

All 4,158 streams matched a separate encoder with full-width positions and decoded to their input with libdeflate.
All 1,418 text streams matched production bytes. Another 126 boundary checks covered 32 KiB crossings, encoder reuse, and fragmented calls.
[Size totals](results/c312-deflate-compact-sizes-graviton4.csv) · [Timing and heap](results/c312-deflate-compact-times-graviton4.csv) · [Parser selection](results/c312-deflate-compact-selection-graviton4.csv)

Changing the greedy loop to update its position table once per 32 KiB interval kept all 4,158 streams byte-identical.
All 176 fragmented encodes and 126 boundary comparisons also matched. Python zlib decoded every stream, including the 63 distinct boundary streams.
Both encoders occupied 670,008 bytes.

On Graviton4, 4,096 level-6 encodes of rotating 64 KiB `x-ray` chunks retired 0.086% fewer instructions with the interval update.
Cycles fell 0.73% in the same count. Both encoders wrote 718,420 bytes per rotation of 16 chunks.
[Instruction and cycle counts](results/c312-deflate-compact-interval-graviton4.csv)

## Bit Costs Of The Remaining DEFLATE Size Losses

Three level-6 compact rotations exceeded libdeflate level-2 size. Libdeflate and Python zlib decoded all 548 streams to their source chunks.
An independent reader reconstructed the output and accounted for every encoded bit. All six byte totals matched the earlier size screen.

| Rotation | Extra bytes | Header, end, and padding bits | Literal bits | Match length bits | Match distance bits |
| --- | ---: | ---: | ---: | ---: | ---: |
| 4 KiB `sao` | +98 | +235 | +5,864 | −358 | −4,957 |
| 64 KiB `sao` | +1,242 | +146 | −37,365 | +5,554 | +41,601 |
| 1 MiB `ooffice` | +78 | +11,441 | +472,665 | −105,286 | −378,196 |

Each signed bit count subtracts libdeflate from the compact encoder. Each stream used dynamic blocks. Length and distance costs include their extra bits.
At 4 KiB, compact `sao` used 543 fewer three-byte matches. At 64 KiB it used 3,859 more, and each of the 16 chunks grew.
Compact `ooffice` used 41 blocks against 29 for libdeflate. Its payload saved 10,817 bits. The first chunk grew by 1,637 bytes and the second shrank by 1,559.
[Bit counts and stream hashes for all 548 outputs](results/c312-deflate-compact-bit-costs-graviton4.csv)

Using the actual Huffman lengths, replacing a costly three-byte match with its three literals would save only 13, 2, and 6 bytes across the three rotations.
Adding profitable reference matches where compact emitted three adjacent literals would give projected sizes of 850,823, 796,469, and 1,170,228 bytes, respectively.
The 64 KiB `sao` projection still exceeds libdeflate level 2 by 1,111 bytes. Compact used 1,154 fewer matches of four or more bytes on that rotation.
The calculation keeps each original block and code table. It includes padding separately for each stream. It uses libdeflate matches only where the compact table has both codes.
[Per-chunk price calculations](results/c312-deflate-three-byte-prices-graviton4.csv)

## Check the XML Comparisons

Fetch and [verify the Silesia corpus](data/README.md#silesia-corpus). Run the correctness checks without timing.

```sh
cargo test --locked --bench xml
```

The [benchmark](xml.rs) generates the list pages and the request bodies. It also reads each document of Silesia `xml` that rscodec admits.
The rivals are quick-xml 0.42.0, roxmltree 0.21.3, and aws-smithy-xml 0.64.3. None has native code, and none enters the library.

| Operation | Cells | Rows | What the harness checks |
| --- | ---: | ---: | --- |
| Token visit and tree read | 24 | 66 | Each row gives the events of rscodec: the names, the decoded text, and the decoded attribute values. |
| Session visit | 24 | 45 | Each row gives the events of the token visit. |
| Typed read | 6 | 24 | Each reader gives the page of the generator: the key, time, ETag, size, and class of each object, and the next marker. |
| Write | 15 | 45 | Each writer writes the same events. rscodec reads each output back to them. |
| Namespace visit and tree read | 6 | 18 | Each row gives the events of rscodec, with each element and attribute name as its namespace URI and local name. |
| Namespace typed read | 3 | 9 | Each reader gives the page of the generator, and takes each element by its namespace URI and local name. |

The list pages have the form that the services write. An S3 `ListObjectsV2` page holds 1, 100, or 1,000 objects. An Azure `List Blobs` page holds 1, 100, or 5,000 blobs.
One key in 16 holds `&`, and one key in 64 is not ASCII. Each S3 ETag is in `&quot;`. So each reader decodes part of the text.
The request bodies are S3 `CompleteMultipartUpload` with 1, 100, and 10,000 parts, S3 `DeleteObjects` with 1, 100, and 1,000 keys, and Azure `Put Block List` with 1, 100, and 50,000 blocks.
The write cells with namespaces are the Atom feeds below and WebDAV listings of 1, 100, and 1,000 files ([generator](xml/bodies.rs)). Each name of a listing has one of three prefixes.
The namespace cells read the three S3 pages, whose elements are in a default namespace, and Atom feeds of 1, 100, and 1,000 entries ([generator](xml/namespaces.rs)).
Each entry has a link whose attribute `thr:count` comes before its declaration, a `media:thumbnail`, and XHTML content that declares another default namespace.
One entry in eight declares `dc`. The namespace typed read takes the three S3 pages.

Silesia `xml` holds 21 documents. rscodec reads 18, including `play1` to `play3` and `stats2` with a DOCTYPE.
The five `w3c` documents declare ISO-8859-1. The benchmark lends storage for conversion.
`w3c1` and `w3c2` need entities from an external DTD. `w3c3` to `w3c5` have only a rscodec row.
Both rival adapters take UTF-8. Even where the bytes fit ASCII, their events differ.
For example, roxmltree includes a comment from the DTD of `w3c4` and `w3c5`. Its tree also omits repeated namespace declarations on `w3c5`.
The prefix `CLF` in `weblog` has no declaration. Both rscodec and roxmltree refuse it.

- The harness joins adjacent text and CDATA, sorts the attributes of each tag, and drops whitespace outside the root element.
  The timed visit and the checked visit run the same function with another sink. So a row cannot pass its check with less work than it times.
- The roxmltree visit row times the build of its tree with `allow_dtd` enabled. The tree resolves each name. Its check walks the tree, and gives each declaration of an element as an attribute.
- A namespace row of quick-xml uses its `NsReader`, and resolves each element and attribute name. quick-xml gives `xmlns` no namespace, so the row gives it the namespace of `xmlns:p`, as rscodec does.
- The URIs of the namespace inputs have no reference. quick-xml compares a URI as written.
- Each rival reads bytes, as rscodec does. Its timed operation includes `core::str::from_utf8`.
- quick-xml uses its defaults, which check end tags and repeated attributes. Its row resolves each reference event and normalizes each attribute value.
  A copy of the row without that decoding failed its check on `s3-1`.
- A session row takes the document in pieces of 4 KiB, and starts each document with the storage of the last one.
  The rscodec session has a buffer of 64 KiB. quick-xml reads each piece from a `BufRead` that copies nothing.
- xmlparser has no row. It gives raw text and decodes no reference, and the decoder of aws-smithy-xml 0.64.3 is private.
- Each typed reader writes the text of a page to one reused `String`, and each object to one reused `Vec`. So a typed row measures the reader, not the allocator.
- aws-smithy-xml reads and writes with the scoped decoder and the writer of the AWS SDK for Rust. Its writer writes into a `String`.
- No rscodec row allocates. The rival rows record their allocations and their peak heap.

## XML Comparison at `9da7bc0`

The first comparison measured the portable reference of `9da7bc0` with the benchmark of C403 on 2026-12-18. rscodec lost all 132 cells.
quick-xml was the fastest rival in 119 cells, and roxmltree in 13 Silesia reads on Xeon. No rscodec row allocated memory.
[All 132 scores](results/c403-xml-scores.csv) · [All 416 medians and heap measurements](results/c403-xml-rows.csv) · [Profiles of the slowest cells](results/c403-xml-profile.csv)

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 18 cells | 1.60 (1.35–2.04) | 1.49 (1.24–1.89) | 1.87 (1.66–2.45) | 1.91 (1.71–2.59) |
| Typed read, 6 cells | 2.29 (2.10–2.49) | 1.94 (1.83–2.06) | 2.91 (2.67–3.18) | 3.09 (2.77–3.36) |
| Write, 9 cells | 1.42 (1.27–2.39) | 1.35 (1.22–2.12) | 1.41 (1.11–2.30) | 1.41 (1.14–2.25) |

Each host ran each build at one stack position, on CPU 3 of a Xeon 6975P-C (`c8i.xlarge`) or a Graviton4 (`c8g.xlarge`), with address randomization off.
Each row used 10 samples, 0.1 s of warm-up, and 0.3 s of measurement. The native build added `-C target-cpu=native`.
A cell is a loss when the confidence interval of the rscodec median is above that of the fastest rival.
All 132 cells were losses. Each run took about 10 minutes from the start to the deletion of its host.

Among the rivals, quick-xml led each typed read and each write. In the shipped build, aws-smithy-xml read the pages in 1.33 to 3.05 times the time of quick-xml.
It wrote the bodies in 1.24 to 3.83 times that time. roxmltree built its tree in 0.90 to 1.87 times the time of the quick-xml visit.

### Profile of the Slowest Cells

On each host, `perf stat` and `perf record` measured the two cells of each group with the highest ratio, in the shipped build.
Each profile sampled 4 s of one row at 10 kHz, after a delay of 1.5 s. The time per byte multiplies the median by the measured clock rate.

| Cell | Host | rscodec cycles per byte | quick-xml cycles per byte | Names | `Char` check | Scans | Tokens and walk |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Visit `azure-100` | Xeon | 13.31 | 6.79 | 28.1% | 18.7% | 5.2% | 40.6% |
| Visit `silesia-weblog` | Xeon | 13.74 | 6.73 | 21.1% | 23.2% | 7.6% | 39.6% |
| Typed `azure-5000` | Xeon | 15.49 | 6.20 | 26.7% | 16.5% | 4.2% | 43.4% |
| Visit `azure-100` | Graviton4 | 12.82 | 5.22 | 37.5% | 18.4% | 4.6% | 32.2% |
| Visit `azure-5000` | Graviton4 | 12.89 | 5.27 | 37.5% | 19.4% | 4.1% | 31.9% |
| Typed `azure-5000` | Graviton4 | 14.94 | 4.71 | 35.6% | 16.5% | 4.3% | 37.7% |

- Names are `name_len`, which decodes each character and tests it against the `NameStartChar` and `NameChar` ranges.
- The `Char` check is the pass of `Reader::new` that tests each character of the input. UTF-8 validation took less than 1% of the samples.
- Tokens and walk are `Reader::next`, `markup`, the visit callback, and the typed walk.
  In the Graviton4 visit of `azure-100`, 12.4% of the samples were at the `?` operator of `Result` in core (`result.rs:2183`).
- Both readers retired 4.6 to 5.6 instructions per cycle. So rscodec lost by its instruction count: 66 to 76 instructions per byte against 26 to 33 for quick-xml.
- The writer spent 18% to 36% of its samples in `name_len` and 24% to 31% in `Writer::escape`. quick-xml checks no name.

### The Bound of C404

If the name check, the `Char` check, and the scans cost nothing, the rest of the visit takes 6.39 to 6.61 cycles per byte on Xeon. On Graviton4 it takes 5.03 to 5.06.
quick-xml takes 6.73 to 6.79 and 5.22 to 5.27. So to stay within 5% of quick-xml, the classification kernels of C404 have at most 0.46 cycles per byte on Xeon and 0.42 on Graviton4.
The typed read cannot reach the limit with kernels alone. Without classification, its tokens and walk take 8.15 cycles per byte on Xeon and 6.51 on Graviton4.
quick-xml takes 6.20 and 4.71. So the token path and the walk must also give at least 1.64 and 1.57 cycles per byte, plus the cost of the kernels.

## XML Read Kernels of C404

On 2026-12-18 the reader of C404 read the 24 cells of C403 on Xeon and Graviton4, in both builds, at one stack position. rscodec won all 96 cells.
No rscodec row allocated memory. The hosts measured the source of the C404 commit. Each other setting is that of the [C403 comparison](#xml-comparison-at-9da7bc0).
[All 96 scores](results/c404-xml-scores.csv) · [All 308 medians and heap measurements](results/c404-xml-rows.csv)

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 18 cells | 0.54 (0.44–0.67) | 0.56 (0.45–0.69) | 0.57 (0.54–0.67) | 0.58 (0.55–0.69) |
| Typed read, 6 cells | 0.61 (0.59–0.62) | 0.64 (0.63–0.66) | 0.82 (0.77–0.84) | 0.85 (0.81–0.86) |

- The reader chooses AVX-512 BW on Xeon and Neon on Graviton4. Each XML test passed on both hosts, also the comparison of each kernel of the CPU with the portable kernel.
- One kernel pass before the parse finds each block of 64 bytes with a control byte or the byte 0xef. Only such a block goes to the scalar `Char` check.
- A scan classifies each block once into three masks: text, attribute value, and name end. A name of ASCII bytes ends at the first set bit, with no loop for each byte.
- On the M1 Pro, the kernels and the changes to the token path took a list-page visit from about 70 to 19 or 20 instructions for each byte. quick-xml retired 29 to 30.
- The first run of the kernels lost each typed read on Graviton4 by 1.02 to 1.17. A token, the masks, and an element passed through the stack in pieces of other widths, so each load after them waited.
  One step of the reader inlined into each loop, masks that the kernel stores in place, and an element of two words gave the results above.
- The write cells are the task of C406. C405 times the cells at eight positions.

## XML Writer Scans of C406

On 2026-12-18 the writer of C406 and the reader of C404 ran all 33 cells of C403 on Xeon and Graviton4, in both builds, at one stack position.
rscodec won all 132 cells. No rscodec row allocated memory. The hosts measured the source of the C406 commit.
[All 132 scores](results/c406-xml-scores.csv) · [All 416 medians and heap measurements](results/c406-xml-rows.csv)

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 18 cells | 0.54 (0.45–0.67) | 0.56 (0.46–0.71) | 0.57 (0.55–0.67) | 0.58 (0.56–0.69) |
| Typed read, 6 cells | 0.60 (0.59–0.61) | 0.66 (0.63–0.68) | 0.82 (0.78–0.86) | 0.84 (0.81–0.86) |
| Write, 9 cells | 0.41 (0.15–0.67) | 0.40 (0.14–0.64) | 0.41 (0.19–0.66) | 0.42 (0.20–0.68) |

- quick-xml was the fastest rival of each write cell. In C403 rscodec took 1.11 to 2.39 times its time.
- The writer finds each byte to escape or to check with a scan of 16 bytes: SSE2 on Xeon and Neon on Graviton4. The writer of C403 decoded each character and tested `Char`.
- A name of ASCII bytes passes in blocks of 16. A short text goes into the output with two moves of a fixed size, not a call of `memcpy`.
- On the M1 Pro, the copy saved 8% to 15% of the cycles of the large bodies. With the scan, the name test, and one call for each piece of a tag, `delete-1000` went from 5.94 to 1.94 cycles for each byte.
- The ratio of each read cell moved by at most 0.031 from the run of C404. C406 did not change the reader.
- C405 qualifies XML with this run. Each cell is more than 1% ahead of its fastest rival, so no cell needs the step at eight positions.
  So no cell is more than 5% behind, on either host or in either build. The [fuzz run](../fuzz/README.md#xml-reader) of C405 had no failure.

## XML Cells after the Encodings of C701

On 2026-12-20 the reader of C701 ran the 33 cells of C406 on Xeon and Graviton4, in both builds, at one stack position. rscodec won all 132 cells.
No rscodec row allocated memory. The settings are those of [C406](#xml-writer-scans-of-c406), on `c8i.xlarge` and `c8g.xlarge`.
[All 132 scores](results/c701-xml-scores.csv) · [All 416 medians and heap measurements](results/c701-xml-rows.csv) · [The 24 typed scores of the final code](results/c701-xml-typed-scores.csv)

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 18 cells | 0.54 (0.45–0.64) | 0.55 (0.44–0.68) | 0.58 (0.54–0.67) | 0.58 (0.56–0.70) |
| Typed read, 6 cells, final code | 0.60 (0.58–0.62) | 0.66 (0.63–0.69) | 0.84 (0.78–0.87) | 0.81 (0.80–0.87) |
| Write, 9 cells | 0.42 (0.15–0.63) | 0.40 (0.14–0.64) | 0.42 (0.19–0.66) | 0.40 (0.19–0.67) |

- A UTF-8 document takes the loops of C406. `visit` has a second loop for a converted document, which maps each offset.
- In the first run, `Element::offset` was a call that called `Reader::input`, for each field of a typed read.
  The rscodec time of the typed cells on Graviton4 was 1.018 and 1.024 times that of C406, where the writer moved by less than 1%.
- An inlined test of `Reader::input` for a converted text restored one load: the second run of the typed cells gave Graviton4 0.988 and 0.992 times the first.
  Against C406, the rscodec time of each typed cell was 0.981 to 1.032, and the rival time 0.988 to 1.009 in medians.
- The visit and the writer have no code of the second run, so the first run gives their cells.

## XML Namespaces of C702

On 2026-12-20 the reader of C702, which resolves namespaces, ran the 41 cells on Xeon and Graviton4, in both builds, at one stack position.
rscodec won all 164 cells, and no cell was within 1% of its fastest rival. No rscodec row allocated memory.
The settings are those of [C406](#xml-writer-scans-of-c406), on `c8i.xlarge` and `c8g.xlarge`. The XML tests passed on both hosts first.
[All 164 scores](results/c702-xml-scores.csv) · [All 516 medians and heap measurements](results/c702-xml-rows.csv)

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 17 cells | 0.63 (0.51–0.73) | 0.65 (0.53–0.76) | 0.65 (0.61–0.73) | 0.64 (0.61–0.75) |
| Typed read, 6 cells | 0.63 (0.61–0.66) | 0.65 (0.61–0.68) | 0.81 (0.76–0.83) | 0.82 (0.77–0.84) |
| Write, 9 cells | 0.47 (0.16–0.68) | 0.37 (0.14–0.57) | 0.41 (0.19–0.64) | 0.41 (0.19–0.67) |
| Namespace visit, 6 cells | 0.65 (0.60–0.81) | 0.64 (0.60–0.76) | 0.72 (0.62–0.75) | 0.75 (0.65–0.77) |
| Namespace typed read, 3 cells | 0.48 (0.46–0.49) | 0.53 (0.50–0.54) | 0.67 (0.58–0.67) | 0.68 (0.59–0.68) |

- The reader reads each start tag to its end before its first token, because a declaration binds the attributes before it.
  Against the run of C701, the ratio of each of the 32 earlier cells is a median of 1.09 times its ratio there.
- The first runs of the namespace cells lost the Atom feeds of 100 and 1,000 entries to roxmltree, by up to 17% on Graviton4.
  Three changes removed the losses. A name of the form `p:local` resolves in the scan, with no second pass.
  The first eight attributes of a tag stay in input order with a scan for a repeated name, with no move and no sort.
  The attribute token is built in the token loop: a function that returned it through the stack made each Atom visit on Graviton4 wait.
- rscodec refuses Silesia `weblog`, whose prefix `CLF` has no declaration, so the token visit has 17 cells.

## XML Internal DTDs of C706

On 2026-12-21, the reader passed all 34 XML tests on Xeon 6975P-C and Graviton4 before timing.
Each host ran the shipped build and a build with `-C target-cpu=native` on CPU 3 with address randomization off.
Criterion used 10 samples, 0.1 s of warm-up, and 0.3 s of measurement per row.
The 41 earlier cells ran at one position. The four new cells ran at eight stack positions, 512 bytes apart.
The three ISO-8859-1 rows without a rival have no score.
[All 292 scores](results/c706-xml-scores.csv) · [All 912 medians and heap measurements](results/c706-xml-rows.csv)

rscodec won every comparison. Its median confidence interval ended below that of the fastest rival. No rscodec row allocated memory.
quick-xml was the fastest rival in each new cell. Each row of roxmltree enabled DTD parsing.

| rscodec time divided by the fastest rival time, range over eight positions | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| `play1` | 0.640–0.644 | 0.609–0.612 | 0.724–0.726 | 0.598–0.725 |
| `play2` | 0.666–0.676 | 0.636–0.638 | 0.750–0.754 | 0.612–0.751 |
| `play3` | 0.646–0.651 | 0.617–0.619 | 0.729–0.733 | 0.598–0.731 |
| `stats2` | 0.615–0.619 | 0.580–0.583 | 0.740–0.745 | 0.623–0.752 |

The three plays name an external DTD and need no data from it. `stats2` has local element declarations.
These cells measure reading a DOCTYPE. They give no timing for an expansion or a default attribute.

The reader checks entity boundaries at end tags and looks for applicable defaults before it gives a start tag.
Against [C702](#xml-namespaces-of-c702), earlier token visits took a median of 5% longer on Xeon and 10% longer on Graviton4 across both builds.
The largest increase was 25.5% on Graviton4 native for `treebank`. Typed reads took 8% and 9% longer.
Namespace visits took 6% and 9% less time. The measurements compare separate runs at one position and do not isolate the cost of each check.

## XML External Entities of C707

On 2026-12-21, the reader of `6779d60` passed all 38 XML tests on Xeon 6975P-C and Graviton4 before timing.
The settings are those of [C706](#xml-internal-dtds-of-c706), on `c8i.xlarge` and `c8g.xlarge`. Each cell ran at one stack position.
[All 180 scores, and 12 rows without a rival](results/c707-xml-scores.csv) · [All 1,152 medians and heap measurements](results/c707-xml-rows.csv)

rscodec won all 180 comparisons: 45 cells on two hosts in two builds. Its median confidence interval ended below that of the fastest rival.
No cell was within 1% of its fastest rival, so no cell needed eight positions. No rscodec row allocated memory.

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 21 cells | 0.67 (0.58–0.76) | 0.66 (0.57–0.76) | 0.73 (0.65–0.84) | 0.74 (0.68–0.84) |
| Typed read, 6 cells | 0.72 (0.69–0.75) | 0.71 (0.69–0.74) | 0.88 (0.84–0.90) | 0.88 (0.84–0.91) |
| Write, 9 cells | 0.46 (0.16–0.66) | 0.43 (0.15–0.66) | 0.39 (0.19–0.64) | 0.41 (0.19–0.67) |
| Namespace visit, 6 cells | 0.64 (0.55–0.75) | 0.62 (0.57–0.76) | 0.64 (0.58–0.70) | 0.64 (0.58–0.68) |
| Namespace typed read, 3 cells | 0.60 (0.55–0.60) | 0.55 (0.51–0.55) | 0.70 (0.61–0.71) | 0.72 (0.62–0.73) |

The cells read no external entity: each passes `None` for the callback. They measure the cost of C707 for a document without the feature.
Each host also built the benchmark of C706 at `777fb3f` and ran it after each run of C707, at the same stack offset.
The rival code is the same in both binaries, so the rival rows show how much two builds differ with no change.

| Time in the C707 binary against the C706 binary, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| rscodec read rows, 39 | 1.000 (0.927–1.031) | 0.990 (0.938–1.014) | 0.999 (0.917–1.017) | 0.996 (0.928–1.018) |
| Rival read rows, 78 | 1.005 (0.960–1.062) | 0.988 (0.949–1.024) | 1.000 (0.967–1.020) | 1.002 (0.962–1.023) |
| rscodec write rows, 9 | 1.040 (1.005–1.072) | 1.023 (1.008–1.066) | 1.003 (0.963–1.010) | 1.012 (1.000–1.046) |
| Rival write rows, 18 | 0.977 (0.900–1.005) | 0.976 (0.852–1.039) | 0.993 (0.969–1.020) | 1.003 (0.981–1.038) |

- The read rows of rscodec moved as the rival rows did. The measurement shows no cost of C707 for a document without an external entity.
- `w3c5` took 0.92 to 0.96 of its C706 time. A default attribute now compares the element name with a stored length, with no scan of the name.
- The writer source is the same in both commits. Its rows took 2% to 4% longer on Xeon, and the rival writers took 2% less time there.
  So a difference of this size between two builds is not a change of the code.
- On the M1 Pro, one probe binary for each version counted the instructions of one call for 33 read cells.
  The median count was 0.999 times that of C706, from 0.914 for `w3c5` to 1.009. [Counts](results/c707-xml-instructions-m1.csv)
  The first count gave the typed reads 1.2% more instructions: LLVM had put the DOCTYPE and the end of an entity into the walk loops.
  Both are calls again, and the typed reads take 0.2% to 0.9% more.
- `w3c1` and `w3c2` still have no cell. Silesia does not hold the DTD that declares their entities.

## XML Writer Namespaces of C703

On 2026-12-22, the writer of `6d5eabc` passed all 40 XML tests on Xeon 6975P-C and Graviton4 before timing.
The settings are those of [C706](#xml-internal-dtds-of-c706), on `c8i.xlarge` and `c8g.xlarge`. Each of the 15 write cells ran at one stack position.
[All 60 scores](results/c703-xml-scores.csv) · [All 360 medians and heap measurements](results/c703-xml-rows.csv)

rscodec won all 60 comparisons. Its median confidence interval ended below that of quick-xml, the fastest rival in each cell.
No cell was within 1% of its fastest rival, so no cell needed eight positions. No rscodec row allocated memory.
rscodec checks each name and its namespace. quick-xml and aws-smithy-xml check neither.

| rscodec time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Request bodies, 9 cells | 0.43 (0.15–0.62) | 0.40 (0.15–0.56) | 0.41 (0.19–0.73) | 0.40 (0.18–0.73) |
| Atom feeds, 3 cells | 0.60 (0.60–0.61) | 0.59 (0.58–0.60) | 0.60 (0.58–0.60) | 0.59 (0.58–0.60) |
| WebDAV listings, 3 cells | 0.77 (0.72–0.79) | 0.71 (0.64–0.73) | 0.81 (0.80–0.83) | 0.81 (0.81–0.83) |

Each host also built the writer of `2a0310b`, which checks no namespace. It ran after the C703 writer of the same build, at the same stack offset.

| Time of the C703 writer against that writer, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Request bodies, 9 cells | 0.935 (0.878–0.971) | 0.915 (0.880–1.055) | 0.964 (0.854–1.095) | 0.950 (0.871–1.028) |
| Atom feeds, 3 cells | 0.903 (0.888–0.915) | 0.932 (0.930–0.992) | 0.957 (0.946–1.012) | 0.983 (0.980–1.030) |
| WebDAV listings, 3 cells | 0.856 (0.851–0.872) | 0.870 (0.870–0.900) | 0.856 (0.854–0.882) | 0.897 (0.882–0.903) |
| Rival rows, 30 | 1.006 (0.795–1.137) | 1.008 (0.981–1.170) | 1.002 (0.834–1.030) | 0.995 (0.940–1.021) |

- The C703 writer took less time in 52 of the 60 cells, with a median of 0.923. The code of the rivals is the same in both binaries, so their rows show the noise of one row.
- One write puts a name and the marks around it into the output, with one bounds check. A text of 4 to 15 bytes takes one block of 16, with no loop over its bytes.
- A table in each start tag gives the first attribute that can repeat a name or declare a prefix. Most names need no scan of the tag.
- On Graviton4, an earlier form took 1.02 to 1.03 times the time of quick-xml on `files-1`. The root of a listing declares the prefix of its own name, so the end of that tag looked up each name again.
  A first attribute that declares the prefix of its element now makes that step unnecessary. `files-1` then took 0.81 to 0.83.
- A recursive caller takes 336 bytes of stack for each open element on x86-64, and 352 on AArch64. Before C703 it took 128. The start tag of each open element and its table are there.
- The reader and the writer now share the rule for reserved prefixes. On the M1 Pro, reads took 0.1% to 0.8% more instructions than in C707.

## XML Sessions of C704

On 2026-12-22, the reader of `90c12da` passed all 46 XML tests on Xeon 6975P-C and Graviton4 before timing.
The hosts are `c8i.xlarge` and `c8g.xlarge`. Each row took 10 samples after 40 ms of warm-up, with 150 ms of measurement, on one pinned core with address randomization off.
Each session cell ran at eight stack positions, 512 bytes apart. Each one-call cell ran at one position.
[All 816 scores, and 108 rows without a rival](results/c704-xml-scores.csv) · [All 2,208 medians and heap measurements](results/c704-xml-rows.csv)

rscodec won all 816 comparisons: 21 session cells at eight positions and 36 one-call cells, on two hosts in two builds.
Its median confidence interval ended below that of the fastest rival in each one. The slowest session took 0.86 of the time of quick-xml. No rscodec row allocated memory.

| Session time against quick-xml at all positions, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| S3 pages, 3 cells | 0.65 (0.64–0.81) | 0.61 (0.60–0.79) | 0.61 (0.60–0.77) | 0.60 (0.60–0.75) |
| Azure pages, 3 cells | 0.65 (0.64–0.86) | 0.61 (0.60–0.83) | 0.61 (0.60–0.79) | 0.61 (0.59–0.76) |
| Silesia documents, 15 cells | 0.65 (0.59–0.82) | 0.62 (0.57–0.79) | 0.60 (0.57–0.71) | 0.61 (0.57–0.75) |

| One-call time against the fastest rival, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| Token visit, 21 cells | 0.67 (0.57–0.79) | 0.67 (0.58–0.77) | 0.75 (0.68–0.83) | 0.75 (0.70–0.83) |
| Typed read, 6 cells | 0.70 (0.65–0.72) | 0.69 (0.68–0.74) | 0.92 (0.88–0.95) | 0.92 (0.91–0.98) |
| Namespace visit, 6 cells | 0.62 (0.56–0.79) | 0.62 (0.57–0.75) | 0.67 (0.59–0.70) | 0.67 (0.60–0.68) |
| Namespace typed read, 3 cells | 0.57 (0.52–0.57) | 0.56 (0.52–0.56) | 0.73 (0.61–0.73) | 0.74 (0.62–0.74) |

Each host also built the reader of `ff69503`, the last commit without sessions. It ran after the C704 reader of the same build, at the same stack offset.
The code of quick-xml is the same in both binaries, so its rows show how much two builds differ with no change.

| Time in the C704 binary against that binary, median (range) | Xeon shipped | Xeon native | Graviton4 shipped | Graviton4 native |
| --- | --- | --- | --- | --- |
| rscodec read rows, 39 | 1.012 (0.972–1.069) | 1.003 (0.970–1.032) | 1.013 (0.977–1.029) | 1.016 (0.973–1.037) |
| quick-xml read rows, 36 | 0.986 (0.953–1.064) | 0.964 (0.931–1.036) | 0.983 (0.950–1.013) | 0.978 (0.961–1.009) |

The one-call code is the same in the three runs of C704, but a new binary can place it at other addresses. On Graviton4 native, the visit of `s3-1000` took 1.161, 1.123, and 1.024 of its time at `ff69503`.

- A session took a median of 1.09 to 1.13 times the time of one `visit` call on the same document. It copies each piece, and it finds the end of the last token before the reader runs.
- The pages with one object gave the highest ratios, 0.75 to 0.86.
- quick-xml held at most 3,136 bytes in 4 to 10,288 allocations for each document. The rscodec session used 64 KiB of buffer and 768 slots of the caller, for all documents.
- The first run measured `bac36c9`, and rscodec won the same 816 comparisons. The session rows of the last run took a median of 1.002 of their time in the first run, and those of quick-xml 0.990.
- After the first run, a sweep over 29 forms of a document found that each token paid for the length of the DOCTYPE and of the open names. The table below gives the cost before and after its correction.
- The second run measured this correction at `987d89a`, which passed the callback on as an `impl FnMut`. LLVM did not inline the forwarding function of `core`, and each token called it.
  The sessions took a median of 1.21 times the time of the first run on Xeon and 1.31 times on Graviton4. 13 of the 672 session cells were slower than quick-xml.
  In `90c12da`, `visit` and `finish` take a `&mut impl FnMut`, and the call is direct.

The table gives the time of a session against one call on the M1 Pro. Each number is the least of at least 7 runs.

| Kept text, then the rest of the document | Piece | `bac36c9` | `90c12da` |
| --- | ---: | ---: | ---: |
| DOCTYPE of 1 MiB, 10,000 instructions | 64 KiB | 813 | 1.2 |
| DOCTYPE of 1 MiB, 1 MiB of elements | 64 B | 118 | 1.3 |
| DOCTYPE of 1 MiB, 1 MiB of elements | 1,460 B | 6.3 | 1.2 |
| 250 open names of 1,000 bytes, 1 MiB of elements | 64 B | 32 | 1.3 |
| DOCTYPE of 16 KiB, 1 MiB of elements | 64 B | 3.6 | 3.5 |
| None, 1 MiB of elements | 64 B | 1.6 | 1.5 |
| None, 1 MiB of elements | 4 KiB | 1.1 | 1.0 |
