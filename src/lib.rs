//! Allocation-free codecs for caller-owned buffers.
//!
//! Enable `base64` for padded base64 and unpadded base64url, `hex` for lowercase hex,
//! `json` for the JSON reader and writer, `xml` for the XML reader and writer, `protobuf` for the Protocol Buffers reader and writer,
//! or `deflate` for the raw DEFLATE encoder and decoder.
//! `gzip` and `zlib` add the gzip and zlib wrappers of DEFLATE, with their checksums from rscrypto.
//! `brotli` decodes and encodes Brotli streams. `zstd` decodes and encodes Zstandard frames with the rscrypto XXH64 checksum.
//! `bzip2` decodes bzip2 files and verifies their checksums through rscrypto.
//! `xz` decodes `.xz` files with each filter of the format, and `.lzma` files. It encodes `.xz` files. rscrypto supplies the checks.
//! The default feature, `std`, enables runtime CPU detection. Without it, the crate uses only
//! `core` and build-time target features.
//!
//! Base64 and hex provide separate functions for public and secret data. The JSON and XML readers can take a secret text.
//! [Guides, examples, and platform support](https://github.com/loadingalias/rscodec#rscodec)

#![no_std]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "std")]
extern crate std;

#[cfg(any(feature = "brotli", feature = "bzip2", feature = "xz", feature = "zstd"))]
mod cache;
#[cfg(any(feature = "protobuf", feature = "xml"))]
mod copy;
#[cfg(any(
    feature = "base64",
    all(feature = "bzip2", target_arch = "x86_64"),
    feature = "hex",
    feature = "json",
    feature = "xml"
))]
#[cfg_attr(
    not(any(feature = "base64", feature = "hex", feature = "json", feature = "xml")),
    expect(
        dead_code,
        unused_imports,
        unused_macros,
        reason = "the bzip2 decoder reads only the features of the CPU"
    )
)]
mod cpu;
#[cfg(any(feature = "base64", feature = "hex"))]
mod ct;
#[cfg(all(
    any(feature = "base64", feature = "hex"),
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )
))]
mod simd;
#[cfg(any(
    all(feature = "bzip2", any(target_arch = "x86_64", target_arch = "aarch64")),
    all(
        any(feature = "base64", feature = "hex", feature = "json", feature = "xml"),
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            all(target_arch = "wasm32", target_feature = "simd128")
        )
    )
))]
mod vector;

#[cfg(any(feature = "base64", feature = "hex", feature = "xml"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "base64", feature = "hex", feature = "xml"))))]
pub use cpu::{Dit, DitUnknown, with_dit};

#[cfg(any(feature = "xz", feature = "zstd"))]
mod finder;
#[cfg(any(feature = "deflate", feature = "zstd"))]
mod huffman;
#[cfg(any(feature = "xz", feature = "zstd"))]
mod load;
#[cfg(any(feature = "xz", feature = "zstd"))]
mod price;
#[cfg(any(feature = "xz", feature = "zstd"))]
mod rows;
#[cfg(any(feature = "xz", feature = "zstd"))]
mod store;
#[cfg(any(feature = "gzip", feature = "zlib"))]
mod wrapper;

#[cfg(any(
    feature = "brotli",
    feature = "bzip2",
    feature = "deflate",
    feature = "json",
    feature = "xz",
    feature = "zstd"
))]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "brotli",
        feature = "bzip2",
        feature = "deflate",
        feature = "json",
        feature = "xz",
        feature = "zstd"
    )))
)]
pub mod stream;

#[cfg(feature = "base64")]
pub mod base64;
#[cfg(feature = "brotli")]
pub mod brotli;
#[cfg(feature = "bzip2")]
pub mod bzip2;
#[cfg(feature = "deflate")]
pub mod deflate;
#[cfg(feature = "gzip")]
pub mod gzip;
#[cfg(feature = "hex")]
pub mod hex;
#[cfg(feature = "json")]
pub mod json;
#[cfg(feature = "protobuf")]
pub mod protobuf;
#[cfg(feature = "xml")]
pub mod xml;
#[cfg(feature = "xz")]
pub mod xz;
#[cfg(feature = "zlib")]
pub mod zlib;
#[cfg(feature = "zstd")]
pub mod zstd;
