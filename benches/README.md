# Run the Benchmarks

Run these commands from the repository root. The last argument selects the operation, library, and input.

```sh
cargo bench --locked --bench base_n -- 'base64-decode/.*/url-32$'
cargo bench --locked --bench json -- 'json-typed/.*/a2-jose-header$'
cargo bench --locked --bench deflate -- 'deflate-decode/.*/dickens-65536-6$'
cargo bench --locked --bench brotli -- 'brotli-decode-rotation/.*/dickens-65536-q5-w22$'
```

Base64 and hex benchmarks require a host that can run `with_dit`. Fetch the three large corpora before running the JSON benchmarks. [Benchmark inputs and checksums](data/README.md)

| Group | One timed operation |
| --- | --- |
| `base64-encode`, `base64-decode`, `hex-encode`, `hex-decode` | Encode or decode one input. Sizes count decoded bytes. Base64 uses unpadded URL text through 4,096 bytes and padded standard text at 65,536 bytes. |
| `json-read` | Read all documents in one input class. rscodec visits tokens, decodes strings, and converts numbers. Tree-based readers construct their trees. |
| `json-typed` | Decode the fields of each document into the same application type. |
| `json-write` | Write each prepared document as compact JSON. |
| `f64-print`, `f64-read` | Print or parse one set of float values. |
| `deflate-encode`, `zlib-encode`, `gzip-encode` | Encode one input in one call at level 1, 6, or 9. Each row prints its stream size. |
| `deflate-decode`, `zlib-decode`, `gzip-decode` | Decode, in one call, the stream that zlib-rs writes at that level. |
| `*-session-decode`, `*-session-encode` | Take the input in 4 KiB pieces, and write each call into a 4 KiB window. |
| `*-decode-rotation`, `*-session-decode-rotation` | Decode consecutive chunks of one file in turn, up to 1 MiB of input and at least two chunks. These rows set the decode gate. |
| `*-encode-rotation`, `*-session-encode-rotation` | Encode the same chunks in turn, in each format that rscodec writes. These rows set the encode gate. |
| `brotli-decode`, `brotli-decode-rotation`, `brotli-session-decode-rotation` | Decode the stream that `mbrotli` writes at quality 0, 2, 5, 8, or 11 and window 22 or 24. `mbrotli` states that it writes the bytes of Google's encoder. |
| `brotli-encode-rotation`, `brotli-session-encode-rotation` | Encode the chunks in turn at quality 4, 5, or 6 and window 22. Each row prints the sum of its stream sizes. |

Base64 and hex rows share 64-byte-aligned buffers. Base64 and hex output must match the reference bytes.
`rscodec-secret` measures calls within one DIT scope. `rscodec-secret-cold` opens a scope per call.
JSON rows check values against serde_json. The harness records allocations and peak heap growth outside the timed loop.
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
The Brotli rows compare `mbrotli` and `burli`, with Google's C library through `brotlic` as a reference row. [Rivals](../docs/competitors/brotli.md)
Before timing, each Brotli decoder decodes the stream of each encoder at each quality of a cell and each window. Google's decoder decodes the output of each encode row.
A row named `-cold` sets up a new context in each call. Google's one-call API always does, and each Google or `burli` session starts a new state.
`burli` encodes qualities 0 to 5 only. Its encoder session writes to an `io::Write`, so it fills no caller buffer.
The heap columns count only the Rust allocator. Google's C code allocates with `malloc`, so its rows report no heap use.
The C305 screen ran the shipped build at one stack position on Xeon and Graviton4, pinned to one core, with 10 samples of 0.2 s per row. [Brotli screen](results/c305-brotli-screen.csv)
Its `low_ns` and `high_ns` bound Criterion's confidence interval of one run. Its `stream_bytes` is the sum of the stream sizes of an encode row.
A repeated input lets the branch predictor learn it. On a Xeon, zenflate decoded a repeated 64 KiB stream 29% faster than 64 distinct ones. So the decode and encode gates use the rotation rows, and the repeated rows stay for comparison.

The Linux comparison pinned one process to a core and varied the stack address eight times per build.
It used 0.1 seconds of warm-up and 0.3 seconds of measurement per row. Published results include every loss.
The CSV gives each library's mean, minimum, and maximum across the eight medians, in nanoseconds per operation.
The rival had the lowest mean among eligible libraries. [All 308 comparisons](results/e03f296.csv) · [Results and hosts](../README.md#benchmarks)

## Measured Losses

| Owner | What the measurements show |
| --- | --- |
| JSON reader | On Canada, a faster digit scan cut 8.7 cycles per float in isolation and about 3.5 in the full read on M1 Pro. No measured cause accounts for the entire gap to sonic-rs. On Xeon, emitting each scalar directly reduced the sparse-index gap. |
| Hex kernels | On Xeon, the 32-byte decode kernel beat faster-hex in an earlier run. The public call lost. AVX-512 warm-up and power state remain unconfirmed explanations. On Graviton4, 256-byte encode used the same loop instructions in both builds. The cycle difference remains unexplained. |
| Base64 kernels | The Xeon bulk encoder uses full vector loads until the tail. The Arm 32-byte URL decode lost across builds. The 4 KiB URL decode changed rank between earlier runs. These observations do not establish the remaining causes. |
| Float writer | Removing the second rounding path reduced random float print time in all four builds. On native Xeon, printing random values took 1.054 times as long as zmij. The remaining cause is unknown. |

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
