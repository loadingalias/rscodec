# rscodec

**DO NOT USE IN PRODUCTION.** This crate serves the projects of its author, and any release can change its API.

rscodec encodes and decodes data formats in pure Rust, with no C. Each codec writes into a buffer that you lend, and
allocates no memory.

| Feature        | Operations                                                                                    |
| -------------- | --------------------------------------------------------------------------------------------- |
| `base64`       | Padded base64 and unpadded base64url, with constant-time functions for secret data.           |
| `hex`          | Lowercase hex, with constant-time functions for secret data.                                  |
| `json`         | Read JSON as tokens or typed values, and write compact JSON. Duplicate keys are refused.      |
| `xml`          | Read XML 1.0 in UTF-8 as tokens or a typed walk, and write compact XML. A DTD is refused.     |
| `deflate`      | Encode raw DEFLATE at levels 1, 6, and 9, and decode it.                                      |
| `gzip`, `zlib` | The same for gzip and zlib, with their checksums. Each turns on `deflate`.                    |
| `brotli`       | Decode Brotli, and encode it at qualities 4, 5, and 6.                                        |
| `zstd`         | Decode Zstandard frames, also on threads that you start.                                      |
| `xz`           | Decode XZ streams of LZMA2 blocks.                                                            |

```rust
use rscodec::base64::Profile;

fn main() -> Result<(), rscodec::base64::Error> {
    let mut bytes = [0; 4];
    assert_eq!(Profile::Url.decode(b"AQID_w", &mut bytes)?, [1, 2, 3, 255]);
    Ok(())
}
```

Turn on only the features that you use. The default feature, `std`, detects the CPU at run time. Without it, the crate
uses only `core`. The `gzip`, `zlib`, `xz`, and `zstd` features take their checksums from rscrypto.
The crate needs Rust 1.101, and the repository tests `nightly-2026-11-02`.

[Guides](https://github.com/loadingalias/rscodec/tree/main/docs/content) ·
[Platform support](https://github.com/loadingalias/rscodec/blob/main/docs/content/support.md) ·
[Benchmarks](https://github.com/loadingalias/rscodec/blob/main/benches/README.md) ·
[Examples](https://github.com/loadingalias/rscodec/tree/main/examples) ·
[Report a vulnerability](https://github.com/loadingalias/rscodec/security/advisories/new) ·
[Apache-2.0 license](https://github.com/loadingalias/rscodec/blob/main/LICENSE)
