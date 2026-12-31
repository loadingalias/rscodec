# rscodec

**Do not use in production.** The API can change before 1.0.

rscodec reads and writes data in caller-owned buffers. It uses pure Rust, with no heap allocation or C dependencies.
The default feature, `std`, enables runtime CPU detection. Disable it for `no_std`.

## Get Started

Use Rust 1.101 or later. Enable only the codecs you need.

```toml
[dependencies]
rscodec = { version = "0.4.2", features = ["base64"] }
```

Decode a public base64url value into a stack buffer.

```rust
use rscodec::base64::Profile;

fn main() -> Result<(), rscodec::base64::Error> {
    let mut bytes = [0; 4];
    assert_eq!(Profile::Url.decode(b"AQID_w", &mut bytes)?, [1, 2, 3, 255]);
    Ok(())
}
```

## Codec Guides

| Feature | Operations |
| --- | --- |
| [`base64`, `hex`](https://github.com/loadingalias/rscodec/blob/main/docs/content/base64-and-hex.md) | Encode and decode public or secret data. |
| [`json`](https://github.com/loadingalias/rscodec/blob/main/docs/content/json.md) | Read tokens or typed values. Write compact JSON. Escape a string. Reject duplicate keys. |
| [`xml`](https://github.com/loadingalias/rscodec/blob/main/docs/content/xml.md) | Read XML 1.0 in 27 encodings, with namespaces, DTDs, and external entities. Write UTF-8. |
| [`protobuf`](https://github.com/loadingalias/rscodec/blob/main/docs/content/protobuf.md) | Read and write Protocol Buffers messages with no code generation. Read long fields in pieces. |
| [`deflate`](https://github.com/loadingalias/rscodec/blob/main/docs/content/deflate.md) | Decode raw DEFLATE. Encode at levels 1, 6, and 9. |
| [`gzip`, `zlib`](https://github.com/loadingalias/rscodec/blob/main/docs/content/gzip-and-zlib.md) | Encode and decode DEFLATE with headers and checksums. |
| [`brotli`](https://github.com/loadingalias/rscodec/blob/main/docs/content/brotli.md) | Decode Brotli. Encode at qualities 4, 5, and 6. |
| [`zstd`](https://github.com/loadingalias/rscodec/blob/main/docs/content/zstd.md) | Decode and encode Zstandard frames on one or more threads. Encode at levels 1 to 22 and the negative levels, with or without a dictionary. Train a dictionary. |
| [`bzip2`](https://github.com/loadingalias/rscodec/blob/main/docs/content/bzip2.md) | Decode `.bz2` files on one or more threads. |
| [`xz`](https://github.com/loadingalias/rscodec/blob/main/docs/content/xz.md) | Decode `.xz` files with each filter of the format, and `.lzma` files. After 0.4.2, encode `.xz` files at presets 0 to 9. Experimental. |

[Platform support](https://github.com/loadingalias/rscodec/blob/main/docs/content/support.md) ·
[Benchmarks](https://github.com/loadingalias/rscodec/blob/main/benches/README.md) ·
[Examples](https://github.com/loadingalias/rscodec/tree/main/examples) ·
[Report a vulnerability](https://github.com/loadingalias/rscodec/security/advisories/new) ·
[Apache-2.0 license](https://github.com/loadingalias/rscodec/blob/main/LICENSE)
