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
A sirocco session copies each piece into one 256 KiB buffer, the size that sirocco names as fastest.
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

## Measured Losses

| Owner | What the measurements show |
| --- | --- |
| JSON reader | On Canada, a faster digit scan cut 8.7 cycles per float in isolation and about 3.5 in the full read on M1 Pro. No measured cause accounts for the entire gap to sonic-rs. On Xeon, emitting each scalar directly reduced the sparse-index gap. |
| Hex kernels | On Xeon, the 32-byte decode kernel beat faster-hex in an earlier run. The public call lost. AVX-512 warm-up and power state remain unconfirmed explanations. On Graviton4, 256-byte encode used the same loop instructions in both builds. The cycle difference remains unexplained. |
| Base64 kernels | The Xeon bulk encoder uses full vector loads until the tail. The Arm 32-byte URL decode lost across builds. The 4 KiB URL decode changed rank between earlier runs. These observations do not establish the remaining causes. |
| Float writer | Removing the second rounding path reduced random float print time in all four builds. On native Xeon, printing random values took 1.054 times as long as zmij. The remaining cause is unknown. |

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

## DEFLATE Levels 6 and 9 on Linux

On 2026-12-15 each encoder ran 30 binary rotations and 14 text controls in one call on Xeon 6975P-C and Graviton4.
Each host ran the shipped and native builds at eight distinct stack addresses modulo 4,096.
The [raw DEFLATE benchmark](deflate/mod.rs) selected rival levels by output size.
For each input, the comparison uses the fastest measured Rust rival that wrote no more bytes.
If all rivals wrote more, it uses the smallest output. Libdeflate level 2 sets a separate size limit.

| Parser and scores | Wins / ties / losses | Over 5% | Largest gap | Xeon | Graviton4 |
| --- | ---: | ---: | ---: | --- | --- |
| [Bounded lookahead](results/c312-deflate-encode-982f2b6-scores.csv) | 99 / 18 / 59 | 40 | +85.48% | [shipped](results/c312-deflate-encode-982f2b6-xeon-shipped.csv) · [native](results/c312-deflate-encode-982f2b6-xeon-native.csv) | [shipped](results/c312-deflate-encode-982f2b6-graviton4-shipped.csv) · [native](results/c312-deflate-encode-982f2b6-graviton4-native.csv) |
| [Second chain search](results/c312-deflate-encode-4a9cf15-scores.csv) | 74 / 5 / 97 | 56 | +43.49% | [shipped](results/c312-deflate-encode-4a9cf15-xeon-shipped.csv) · [native](results/c312-deflate-encode-4a9cf15-xeon-native.csv) | [shipped](results/c312-deflate-encode-4a9cf15-graviton4-shipped.csv) · [native](results/c312-deflate-encode-4a9cf15-graviton4-native.csv) |

The first native Xeon run at `982f2b6` repeated a stack address at position five. The check stopped the run before it saved that position.
The first four positions kept their results. A second Xeon ran the missing four with address randomization disabled.
All 2,816 rscodec rows across the two comparisons had zero allocations after setup.

At `4a9cf15` a second search checked for a better match one byte later.
The parser also counted each byte in the initial sample to identify inputs with one frequent byte.
The 30 binary totals fell by 180,742 bytes in all. Every total met the level-2 size limit.
Libdeflate recovered all 4,158 inputs. Fragmented calls matched one call. The 1,418 text streams kept their bytes.
The median change in binary time was +12.83%. The number of binary cases over 5% rose from 39 to 51.
The frequency count also increased time on 4 KiB `citm_catalog` at level 6. Both parsers missed the speed limit.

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
