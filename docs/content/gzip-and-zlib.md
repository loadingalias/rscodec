# Encode and Decode gzip and zlib

The `gzip` and `zlib` features are on the Git `main` branch. Release 0.1.0 does not have them.

```toml
[dependencies]
rscodec = { git = "https://github.com/loadingalias/rscodec", features = ["gzip", "zlib"] }
```

gzip ([RFC 1952](https://www.rfc-editor.org/rfc/rfc1952.html)) and zlib ([RFC 1950](https://www.rfc-editor.org/rfc/rfc1950.html)) put a header and a checksum around a raw DEFLATE stream.
Each feature turns on `deflate` and the one checksum of rscrypto that its format uses. Enable only the formats that you read or write.
With the default feature, `std`, rscrypto selects the fastest checksum kernel for the CPU at run time. Without `std`, it uses only the target features of the build.

| Feature | Module          | HTTP `Content-Encoding` | Checksum                                         |
| ------- | --------------- | ----------------------- | ------------------------------------------------ |
| `gzip`  | `rscodec::gzip` | `gzip`, `x-gzip`        | CRC-32 and the length of the data of each member |
| `zlib`  | `rscodec::zlib` | `deflate`               | Adler-32                                         |

HTTP `deflate` is zlib, not raw DEFLATE. The zlib decoder refuses a raw DEFLATE stream with `ErrorKind::Header`.

Each encoder holds about 650 KiB. With `std`, pass `Box::new_uninit()` to `Encoder::in_box` to construct it directly in your allocation.
This fits a 2 MiB worker stack. `Box::new(Encoder::new(level))` can first build the encoder on the stack.
If you use `Encoder::new`, allow space for the encoder and temporary values in your build. Each decoder holds about 44 KiB.
Neither type allocates. Each call returns the `Progress` and the `Status` of `rscodec::stream`, so the loops of the [DEFLATE guide](deflate.md) also drive gzip and zlib.
Both formats have public-data timing. The DEFLATE guide tells what that means for a body that mixes a secret with data that an attacker controls.

## Encode in One Call

An encoder upgrade can change the bytes of a gzip member or zlib stream at levels 6 and 9.
See [Reproduce Compressed Bytes](deflate.md#reproduce-compressed-bytes).

Give the whole input, `Flush::Finish`, and an output of `Encoder::bound(input.len())` bytes. One call then returns `Status::Done`.

```rust
use rscodec::{
    deflate::{Flush, Level},
    stream::Status,
};
use rscodec::{gzip, zlib};

fn main() {
    let input = b"hello hello hello hello";
    let mut encoder = gzip::Encoder::in_box(Box::new_uninit(), Level::L6);
    let mut body = vec![0; gzip::Encoder::bound(input.len())];
    let progress = encoder.encode(input, &mut body, Flush::Finish);
    assert_eq!((progress.read, progress.status), (input.len(), Status::Done));
    body.truncate(progress.written);
    // A gzip member starts with ID1 and ID2.
    assert_eq!(body[..2], [0x1f, 0x8b]);

    let mut encoder = zlib::Encoder::in_box(Box::new_uninit(), Level::L6);
    let mut body = vec![0; zlib::Encoder::bound(input.len())];
    let progress = encoder.encode(input, &mut body, Flush::Finish);
    assert_eq!(progress.status, Status::Done);
    // The zlib header of level 6.
    assert_eq!(body[..2], [0x78, 0x9c]);
}
```

The gzip encoder writes one member with a 10-byte header: no file name or other optional field, MTIME 0, and OS 255. The zlib encoder never sets FDICT, the flag of a preset dictionary.
XFL and FLEVEL follow the compression level, as in zlib and libdeflate.
For a fixed encoder revision, equal input, level, and flush points give equal bytes.

To encode in pieces or into a short output, use the loop of [Encode a Body in Pieces](deflate.md#encode-a-body-in-pieces). An output of 1 byte also works: the encoder keeps the rest of its header and trailer for the next call.
`Status::Done` means that the output so far holds the whole stream, with its trailer. To encode the next stream, call `reset` with its level.

## Decode a Body in Pieces

Give each piece of the body to `decode`, and keep the status of the last call. The status tells whether the body is complete when it ends:

| Status   | Meaning                                                                                       | Next call                                                                   |
| -------- | --------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| `Input`  | The call read all of its input, and the stream continues.                                      | Give the next piece. If the body ended, it is truncated.                    |
| `Output` | The output is full.                                                                           | Give the unread input and an output again.                                  |
| `Done`   | The call read all of its input, and the input ended at the end of a gzip member or zlib stream. | If the body continues, give the next piece. It must start another gzip member. |

A call reads on through each gzip member that ends in its input. So `Done` never leaves bytes after a member to you: the decoder reads them as the start of the next member, or refuses them.
A zlib stream ends at its trailer, and the decoder refuses each later byte with `ErrorKind::TrailingData`.

The decoded bytes of a member are provisional until its trailer passes. If you must not act on data that is not verified, keep the output until the last call gives `Done`.
The decoder does not limit the decoded size of a body. Count the bytes that each call writes, and stop at your limit.

The [gzip body example](../../examples/gzip_body.rs) decodes a body in pieces of 16 bytes through a 256-byte output. It refuses a body that decodes to more than its limit or that ends inside a member.

```sh
cargo run --locked --example gzip_body --features gzip
```

### gzip Members

A gzip body is a series of members. `gzip::Decoder::new` takes the most members that a body can hold, as a `NonZero<u32>`. The body of one encoder usually holds one member, so `NonZero::<u32>::MIN` admits it.
Each member passes its own CRC-32 and length checks, and its header CRC when FHCRC is set. One decoder decodes each member in turn, and `reset` keeps the limit.

The decoder reads the optional header fields FEXTRA, FNAME, and FCOMMENT, and keeps none of their bytes. Their bytes count as input, so your limit of compressed bytes also bounds them.

## Decode into One Buffer

`decode_at` and `slide` work as in [Decode into One Buffer](deflate.md#decode-into-one-buffer). Each call computes the checksum over the bytes that it writes.
A gzip member starts its history where the last member ended. So `slide` moves only the last 32 KiB of the member that is open. Between two members, `slide` moves nothing and returns 0.

## Handle a Refusal

A call that finds a stream that breaks a rule returns an `Error`. `kind()` gives the cause, and `offset()` gives the byte with the cause, from the start of the gzip or zlib stream.
For a check, the offset is the first byte of its field. For `Deflate`, it is the byte of the DEFLATE unit with the cause, as in [Handle a Refusal](deflate.md#handle-a-refusal).

| `gzip::ErrorKind` | Cause                                                                                    |
| ----------------- | ---------------------------------------------------------------------------------------- |
| `Header`          | A member header has a CM other than 8 or a reserved bit of FLG, or the first member has a wrong ID1 or ID2. |
| `Deflate(kind)`   | The DEFLATE stream of a member breaks RFC 1951. `kind` is the `deflate::ErrorKind`.     |
| `Checksum`        | The CRC-32 of a member, or its header CRC, does not match its bytes.                    |
| `Length`          | ISIZE is not the length of the data of the member modulo 2³².                           |
| `TrailingData`    | The bytes after a member do not start another member, for example zero padding.        |
| `Members`         | Another member starts after the limit of `Decoder::new`.                                |
| `Buffer`          | `at` is not where the last call of `decode_at` left the stream, or the stream started with `decode`. |

| `zlib::ErrorKind` | Cause                                                                                      |
| ----------------- | ------------------------------------------------------------------------------------------ |
| `Header`          | CM is not 8, CINFO is above 7, or FCHECK is wrong. A raw DEFLATE stream gives this kind.  |
| `Dictionary`      | The header sets FDICT. The decoder takes no preset dictionary and reads no DEFLATE byte.  |
| `Deflate(kind)`   | The DEFLATE stream breaks RFC 1951. `kind` is the `deflate::ErrorKind`.                   |
| `Checksum`        | The Adler-32 does not match the data.                                                     |
| `TrailingData`    | A byte follows the trailer.                                                               |
| `Buffer`          | As for gzip.                                                                              |

`Checksum` and `Length` are integrity failures: the stream is well formed, but its data does not match its checks. A body that ends before `Done` is truncated. The other kinds are format failures.

```rust
use rscodec::stream::Status;
use rscodec::zlib::{Decoder, ErrorKind};

fn main() {
    // `zlib.compress(b"a")` of Python.
    let stream = [0x78, 0x9c, 0x4b, 0x04, 0x00, 0x00, 0x62, 0x00, 0x62];
    let mut decoder = Box::new(Decoder::new());
    let mut out = [0; 16];
    let progress = decoder.decode(&stream, &mut out);
    assert_eq!(progress.map(|p| (p.written, p.status)), Ok((1, Status::Done)));

    // The raw DEFLATE stream inside it is not HTTP `deflate`.
    decoder.reset();
    let error = decoder.decode(&stream[2..7], &mut out).unwrap_err();
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Header, 0));

    // A wrong Adler-32 fails at the first byte of the trailer.
    decoder.reset();
    let mut bad = stream;
    bad[8] ^= 1;
    let error = decoder.decode(&bad, &mut out).unwrap_err();
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Checksum, 5));
}
```

After a refusal, each call returns the same error until `reset`. `Buffer` is the exception: the call changes nothing, so a call with the right `at` continues the stream.
