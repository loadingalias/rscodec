# Benchmark Inputs

Each directory in `json/` is one input class for the JSON benchmarks. Each JSON Lines record is one document.

## Included Inputs

Synthetic identifiers, keys, and accounts use fixed test values. The generated inputs use the repository's Apache-2.0 license.

| Class | Files | Bytes for each document | Source of the shape |
| --- | --- | --- | --- |
| `a1-client-data` | 4 | 132–244 | WebAuthn Level 3 §5.8.1. Creation, authentication, cross-origin requests, and `topOrigin`. |
| `a2-jose-header` | 8 | 15–195 | JOSE headers from RFCs 7515, 7516, 7518, and 7797. Two retain their original CRLF breaks. |
| `a3-claims` | 3 | 300–1,518 | JWT and OIDC claims with nested addresses, language tags, and groups. |
| `a4-oidc-discovery` | 4 | 2,184–6,997 | Provider metadata from OpenID Connect Discovery §4.2 and RFC 8414 §2. |
| `a5-jwks` | 3 | 758–4,750 | JWK sets from RFCs 7517, 7518, and 8037, including certificate chains. |
| `b1-sparse-index` | 11 | 303–4,626 | Cargo registry index format. Each file holds 1–200 version records. |
| `b2-rustc-diagnostics` | 1 | 42–3,853 | Clippy JSON Lines output from Rust 1.101.0-nightly (`3e92e1a2d`), including 200 diagnostics. |

## Fetched Files

[`tests/data/fetch.sh`](../../tests/data/fetch.sh) fetches the pinned files for the tests, and for the JSON and Protocol Buffers benchmarks.
The upstream JSON corpora have no stated license:

| File | Bytes | Content | Source |
| --- | --- | --- | --- |
| `twitter.json` | 631,515 | Search results of the Twitter API: strings, CJK text, and integers | simdjson-data, from nativejson-benchmark |
| `citm_catalog.json` | 1,727,204 | A catalog with many keys, integers, and indentation | simdjson-data, from nativejson-benchmark |
| `canada.json` | 2,251,051 | The outline of Canada as GeoJSON: floating-point numbers | simdjson-data, from nativejson-benchmark |

The nine Protocol Buffers files come from `benchmarks/datasets/` of <https://github.com/anthropics/buffa> at `1f5d80e2c8d31c147742d8ec826a3219c4fcd4a7` (v0.9.2, 2026-09-03), Apache-2.0.
Each file is one message whose field 3 holds the messages of the benchmark:

| File | Messages | Bytes of the messages | Content |
| --- | ---: | ---: | --- |
| `api_response.pb` | 50 | 6,445 | Short strings and numbers |
| `log_record.pb` | 50 | 31,859 | Strings, a map, and a nested message |
| `analytics_event.pb` | 50 | 157,787 | Messages in messages, and strings |
| `google_message1_proto3.pb` | 1 | 228 | A message of the protobuf benchmarks: many numbers |
| `media_frame.pb` | 50 | 557,928 | Byte fields of up to 16 KiB |
| `packed_tile.pb` | 50 | 301,394 | Packed `uint32`, `uint64`, `float`, and `double` |
| `packed_signed.pb` | 50 | 75,880 | Packed `int32` and `int64`, also negative |
| `column_batch.pb` | 50 | 1,142,975 | Long packed columns and a list of strings |
| `mesh.pb` | 50 | 896,000 | Small nested messages of three `float` fields |

## Silesia Corpus

The compression benchmarks read the 12 files of the Silesia corpus and the three fetched JSON files, cut at 512 B, 4 KiB, 64 KiB, and 1 MiB.
The XML benchmark reads the 21 documents of `xml`, a tar archive.
Fetch the archive, extract it with Python, and check each file.

```sh
cd benches/data
mkdir -p fetched/silesia
curl -fsSL -o fetched/silesia.zip https://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip
python3 -I -m zipfile -e fetched/silesia.zip fetched/silesia
rm fetched/silesia.zip
sha256sum -c silesia.sha256
```

The archive has 68,182,744 bytes and SHA-256 `0626e25f45c0ffb5dc801f13b7c82a3b75743ba07e3a71835a41e3d9f63c77af`. [Silesia corpus](https://sun.aei.polsl.pl/~sdeor/index.php?page=silesia)
