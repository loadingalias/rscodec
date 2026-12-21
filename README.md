# rscodec

**DO NOT USE IN PRODUCTION.** This crate serves the projects of its author, and any release can change its API.

rscodec encodes and decodes data formats in pure Rust, with no C. Each codec writes into a buffer that you lend, and
allocates no memory. A portable reference defines the output and the errors of each codec. Where a codec has SIMD or
assembly kernels for x86-64 and AArch64, they give the same bytes, the same error, and the same error offset.

| Feature        | Operations                                                                                    |
| -------------- | --------------------------------------------------------------------------------------------- |
| `base64`       | Padded base64 and unpadded base64url, with constant-time functions for secret data.           |
| `hex`          | Lowercase hex, with constant-time functions for secret data.                                  |
| `json`         | Read JSON as tokens or typed values, and write compact JSON. Duplicate keys are refused.      |
| `xml`          | Read XML 1.0 with namespaces and internal DTDs in 26 encodings. Write UTF-8.                  |
| `deflate`      | Encode raw DEFLATE at levels 1, 6, and 9, and decode it.                                      |
| `gzip`, `zlib` | The same for gzip and zlib, with their checksums. Each turns on `deflate`.                    |
| `brotli`       | Decode Brotli, and encode it at qualities 4, 5, and 6.                                        |
| `zstd`         | Decode Zstandard frames, also on threads that you start.                                      |
| `xz`           | Decode one XZ stream of LZMA2 blocks. Experimental.                                           |

```rust
use rscodec::base64::Profile;

fn main() -> Result<(), rscodec::base64::Error> {
    let mut bytes = [0; 4];
    assert_eq!(Profile::Url.decode(b"AQID_w", &mut bytes)?, [1, 2, 3, 255]);
    Ok(())
}
```

Each comparison times rscodec and its fastest measured rival in one process, on Xeon 6975P-C and Graviton4, in the
shipped and native builds. The XZ decoder loses none of 936 cases to 7-Zip's assembly loop. Each XML read and write takes
0.14 to 0.84 of the time of its fastest rival. The [benchmarks](https://github.com/loadingalias/rscodec/blob/main/benches/README.md)
give each result, including each loss.

Turn on only the features that you use. The default feature, `std`, detects the CPU at run time. Without it, the crate
uses only `core`. The `gzip`, `zlib`, `xz`, and `zstd` features take their checksums from rscrypto.
The crate needs Rust 1.101, and the repository tests `nightly-2026-11-02`.

[Guides](https://github.com/loadingalias/rscodec/tree/main/docs/content) ·
[Platform support](https://github.com/loadingalias/rscodec/blob/main/docs/content/support.md) ·
[Benchmarks](https://github.com/loadingalias/rscodec/blob/main/benches/README.md) ·
[Examples](https://github.com/loadingalias/rscodec/tree/main/examples) ·
[Report a vulnerability](https://github.com/loadingalias/rscodec/security/advisories/new) ·
[Apache-2.0 license](https://github.com/loadingalias/rscodec/blob/main/LICENSE)
