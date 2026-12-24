# Fuzz the Codecs

Eleven targets compare each codec with an independent library, with another path of the crate, or with both.

| Target | Input | Check |
| --- | --- | --- |
| `read` | JSON text | Token visits, typed reads, and skips give the same values and the same first error, in both profiles. serde_json and simdjson 5.2.0 agree. |
| `deflate` | Raw DEFLATE stream | One call and the checked loops give the same bytes, status, and error. |
| `brotli_decode` | Brotli stream | One call, a session, and `decode_at` give the same bytes and the same end. Google's decoder agrees. |
| `brotli_encode` | Four parameter bytes and a body | A session without a sync flush gives the bytes of one call. This crate and Google's decoder decode each stream to the body. |
| `zstd_decode` | Zstandard frame | One call, a session, and the [stages](../docs/content/zstd.md#decode-one-frame-on-several-threads), with and without a `Check`, give the same bytes and the same end. libzstd 1.6.0 agrees. |
| `zstd_frames` | Two parameter bytes and a program that builds a body | One call and a session decode the frame of libzstd to the body. |
| `xz_decode` | XZ stream | One call and a session give the same bytes and the same end. |
| `xml_read` | Six parameter bytes, an XML document, and its external entities | The token visit, the typed walk, and a session accept the document, or refuse it at the same offset. The session reads the document in pieces, and gives the tokens of the visit. Each decoded text fits its raw length. |
| `xml_write` | Four parameter bytes and a list of events | One call and a session with a short buffer take the same events, refuse the others at the same offsets, and give the same bytes. The reader gives the accepted events back. |
| `protobuf_read` | Two parameter bytes and a Protocol Buffers message | One call, a session, and a walk that skips each value give the same fields and the same refusal. prost gives the same fields. Each byte field also reads as a string, as lists, and as a message. |
| `protobuf_write` | Two parameter bytes and a program of calls | Each accepted call adds the bytes of the encoder of prost. Each other call gives its refusal at its offset, and adds nothing. |

No target compares a SIMD or assembly kernel with the portable code. The kernel tests in `src/` do.
AddressSanitizer does not check the instructions of the assembly kernels.

## Build and Replay

Only `read` uses simdjson. Fetch it and verify both files:

```sh
cd fuzz
mkdir -p simdjson
for name in simdjson.h simdjson.cpp; do
  curl -fsSL -o "simdjson/$name" "https://github.com/simdjson/simdjson/releases/download/v5.2.0/$name"
done
sha256sum -c simdjson.sha256    # On macOS: shasum -a 256 -c simdjson.sha256
```

Fetch the [test data](../tests/data/README.md) and install the `zstd` command. From the repository root, write the seeds:

```sh
python3 - <<'PY'
import itertools
import re
import subprocess
import zlib
from pathlib import Path


def seed(target, name, content):
    path = Path("fuzz/corpus", target, name)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)


tests, json = Path("tests/data"), Path("benches/data/json")
for pattern in ("fuzz-seeds/*", "fuzz/*", "JSONTestSuite/test_parsing/*"):
    for path in tests.glob(pattern):
        seed("read", path.name, path.read_bytes())
for path in json.glob("a*/*.json"):
    seed("read", path.name, path.read_bytes())
for path in json.glob("*/*.jsonl"):
    for i, line in enumerate(path.read_bytes().splitlines()):
        seed("read", f"{path.name}-{i}", line)

data = (bytes(range(256)) + b"The decoder retains its history.\n" * 11) * 75
for name, level, strategy in [("stored", 0, 0), ("fixed", 6, zlib.Z_FIXED), ("dynamic", 6, 0)]:
    encoder = zlib.compressobj(level, zlib.DEFLATED, -15, 8, strategy)
    seed("deflate", name, encoder.compress(data) + encoder.flush())

vectors = sorted((tests / "fetched/brotli").iterdir())
for path in vectors:
    if ".compressed" in path.name:
        seed("brotli_decode", path.name, path.read_bytes())
bodies = [p for p in vectors if ".compressed" not in p.name and p.stat().st_size <= 160 << 10]
for i, path in enumerate(bodies):
    body = path.read_bytes()
    # Each seed takes other parameters. Every fourth Brotli body adds sync flushes.
    seed("brotli_encode", path.name, bytes([i % 3, i, 3 * i + 2, (7 * i + 13) % 64 | (i % 4 == 3) << 7]) + body)
    seed("zstd_frames", path.name, bytes([i, 5 * i + 1]) + body)
    for level in (1, 19):
        command = ["zstd", "-q", f"-{level}", "--check", "-c", str(path)]
        frame = subprocess.run(command, check=True, capture_output=True).stdout
        if len(frame) <= 64 << 10:
            seed("zstd_decode", f"{path.name}.{level}.zst", frame)
# A window of 1 KiB. Each period has a match 6 bytes back and then a match 1,017 bytes back.
ring = b"\x05\x0a" + b"".join(bytes([0xFE, i * 37 & 0xFF]) for i in range(40))
seed("zstd_frames", "window-1024", ring + b"".join(bytes([2, 0x40 + i, 5, 5, 0x61, 0x7F]) for i in range(60)))

for path in tests.glob("zstd/*.zst"):
    seed("zstd_decode", path.name, path.read_bytes())
for path in tests.glob("xz/*.xz"):
    seed("xz_decode", path.name, path.read_bytes())


def entities(path, found):
    # The files that the external identifiers of a document name, and those of each entity.
    for name in re.findall(rb"""(?:SYSTEM|PUBLIC\s+(?:"[^"]*"|'[^']*'))\s+["']([^"']+)""", path.read_bytes()):
        file = path.parent / name.decode("latin-1")
        if name not in found and file.is_file():
            found[name] = file.read_bytes()
            entities(file, found)
    return found


for i, path in enumerate(sorted(tests.glob("fetched/xmlconf/**/*.xml"))):
    # Each fourth document takes one small limit or a long DOCTYPE, and each eighth one takes few slots.
    head = bytes([1 << i // 4 % 8 if i % 4 == 0 else 0, 12 if i % 8 == 2 else 0, i % 5, i % 7, i % 256, 0])
    files = b"".join(b"\f" + name + b"\n" + text for name, text in entities(path, {}).items())
    seed("xml_read", "-".join(path.parts[4:]), head + path.read_bytes() + files)
# 360 declarations. Each name is the start of others.
names = ["".join(name) for count in (1, 2, 3, 4) for name in itertools.product("df\u00e9", repeat=count)]
for order in (1, -1):
    dtd = "".join(f"<!ENTITY {n} '{i}'><!ATTLIST {n} {n} NMTOKENS ' {i}  x '>" for i, n in enumerate(names[::order]))
    uses = "".join(f"&{name};<{name}/>" for name in names)
    seed("xml_read", f"names{order}", b"\0\0\1\5\t\0" + f"<!DOCTYPE r [{dtd}]><r>{uses}</r>".encode())
# Each kind of entity and of default attribute, at each limit and with short steps of the buffer.
form = (
    "<!DOCTYPE r PUBLIC 'p' 's' [<!ENTITY % l SYSTEM 'l'>%l;<!ENTITY e \"<b c='&#38;d;'>\r\n&d;</b>\">"
    "<!ENTITY d '\u00e9'><!ATTLIST r xmlns:q CDATA 'urn:&d;' k NMTOKENS ' 1  2 '>]>"
    "<r q:z='&d;&lt;'>1&e;<q:s a=' &d;\t'/>&x;&x;</r>"
    "\fs\n<![INCLUDE[<!ATTLIST q:s d CDATA 'D'>]]>\fl\n<!ENTITY x SYSTEM 'x'><!ENTITY i 'I'>"
    "\fx\n<?xml encoding='UTF-8'?><y>\r\n&i;<z/></y>"
)
for i in range(72):
    seed("xml_read", f"form{i}", bytes([1 << i % 9 & 0xFF, 0, i % 4, (0, 1, 7)[i // 24], 3 * i, 0]) + form.encode())
# The value needs more room than its tag, so the session reads the tag and the entity again.
seed("xml_read", "again", b"\x20\0\1\0\0\0<!DOCTYPE r [<!ENTITY e '" + b"x" * 30 + b"'>]><r a='&e;'/>")

part = ["<Part", "<PartNumber", "1", ">", "<ETag", '"a<&>\r\n\t"', ">", ">"]
prefixes = [f"@xmlns:p{i}={i}" for i in range(70)] + [f"@p{i}:x=\u20ac" for i in range(70)]
programs = [
    ["?", "<CompleteMultipartUpload", "@xmlns=http://s3.amazonaws.com/doc/2006-03-01/", *part * 3],
    ["<a:r", "@xmlns:a=1", "@xmlns:i=2", "<e", "@xmlns:i=1", '@i:x=<"', "t&", "<a:e", "@xmlns:a=3", ">", "\u00e9", ">",
     "<i:e", "@a:x=", "@i:x="],
    ["<r", "@xmlns:a=1", "@xmlns:b=1", "<e", "@a:x=", "@b:x="],
    ["<r", "@xmlns:p=u", "@xmlns:p=v", "@xmlns:xml=u", "@1a=", "@b=\x01", "@b=1", "@b=2", "\uffff", "@c=1", "?", "<p:e",
     ">", "<q:e"],
    ["<r", *prefixes, *["<p1:d"] * 40, "x", *[">", "y"] * 40],
]
for i, program in enumerate(programs * 16):
    head = bytes([(0, 1, 2, 255)[i // 4 % 4], i // 16, 1 + i % 3, 37 * i % 256])
    seed("xml_write", str(i), head + "\0".join(program).encode())


def contents(message):
    # The content of each field of a message that has only byte fields.
    while message:
        head = re.match(rb"[\x80-\xff]*[\0-\x7f]([\x80-\xff]*[\0-\x7f])", message)
        end = head.end() + sum((byte & 127) << 7 * i for i, byte in enumerate(head[1]))
        yield message[head.end() : end]
        message = message[end:]


for path in [tests / "protobuf/fixtures.binpb", *Path("benches/data/fetched").glob("*.pb")]:
    for i, message in enumerate(itertools.islice(contents(path.read_bytes()), 40)):
        seed("protobuf_read", f"{path.stem}-{i}", bytes([31 * i % 256, i]) + message)
nested = b""
for depth in range(1, 103):
    nested = b"\x0a" + bytes([len(nested) & 127 | 128, len(nested) >> 7]) + nested
    if depth in (1, 100, 101, 102):
        seed("protobuf_read", f"messages-{depth}", b"\1\2" + nested)
        seed("protobuf_read", f"groups-{depth}", b"\1\2" + b"\x0b" * depth + b"\x0c" * depth)
# Each call at several depths and buffer lengths. A program refuses its last message.
for i, (depth, half) in enumerate(itertools.product((0, 1, 3, 100, 101), (30, 300, 8_300, 65_535))):
    calls = b"".join(bytes([call | i % 4 << 6, 8, *range(56, 64)][: 10 if call > 5 else 2]) for call in range(9))
    program = b"\x0b\0" * depth + calls + b"\5\x7f\5\x01\x09\0" + calls + b"\x0b\0" + calls + b"\x0a\0" + calls
    seed("protobuf_write", str(i), half.to_bytes(2, "little") + program)
PY
```

Build the targets and replay each seed once:

```sh
cargo build --locked --release --manifest-path fuzz/Cargo.toml
for target in read deflate brotli_decode brotli_encode zstd_decode zstd_frames xz_decode xml_read xml_write \
  protobuf_read protobuf_write; do
  ./fuzz/target/release/$target -runs=0 "fuzz/corpus/$target" || break
done
```

Without simdjson, add `--no-default-features` to the build, and leave out `read`.
After a change to `read.rs`, test its comparison: `cargo test --locked --manifest-path fuzz/Cargo.toml --bin read`.

## Run a Campaign

From the repository root, run one target for ten minutes:

```sh
cargo fuzz run --no-default-features --debug-assertions --target "$(rustc --print host-tuple)" deflate -- \
  -fork=4 -max_total_time=600 -timeout=60 -max_len=65536
```

For `read`, leave out `--no-default-features` and add `-dict=fuzz/json.dict`. Set `-max_len` for the target:

| Target | `-max_len` |
| --- | ---: |
| `read`, `xml_write`, `protobuf_read`, `protobuf_write` | 4,096 |
| `xml_read` | 16,384 |
| `deflate`, `brotli_decode`, `zstd_decode`, `xz_decode` | 65,536 |
| `zstd_frames` | 163,842 |
| `brotli_encode` | 163,844 |

A failure saves its input under `fuzz/artifacts/`. To stop a campaign early, send SIGTERM to the parent process.

## Accepted Differences

`read` accepts a difference from a rival parser only with its evidence:

| Difference | Evidence |
| --- | --- |
| Duplicate key | The error points to a repeated decoded key of the same object. |
| Depth | Only simdjson accepts an empty 128th container, above the limit of 127. |
| Numeric overflow | With zero in place of each overflow, the parsers agree on the whole document. |
| Byte order mark | simdjson agrees with rscodec on the document after the mark. |

Google's decoder decodes ahead of its output. So one Brotli decoder can stop at an error that the other has not reached.
When neither reports an error, the shorter output must start the longer one.

`zstd_decode` accepts a refusal by rscodec of a frame that libzstd accepts only with one of these causes:

| Cause | Why libzstd accepts the frame |
| --- | --- |
| `Data` | libzstd 1.6.0 accepts a first Huffman stream that does not end at its first bit. RFC 8878 section 4.2.2 forbids it. |
| `Window` | libzstd admits a window above 8 MiB. |
| `Dictionary` | libzstd decodes a frame that names a dictionary with none. |
| `Output` | libzstd reads a declared size of 2^64 − 1 as no declared size. |

## Last Campaigns

These campaigns ran with AddressSanitizer on Linux. No input failed, ran out of memory, or timed out.

| Target | Commit | Xeon 6975P-C runs | Graviton4 runs | Later changes of the tested code |
| --- | --- | ---: | ---: | --- |
| `read` | `c4a07d2` | 2,613,958 | 5,004,698 | None |
| `deflate` | `621b206` | 3,774,085 | 4,962,599 | None |
| `brotli_decode` | `f6c426e` | 87,670 | 121,858 | The prefix table writes |
| `brotli_encode` | `f6c426e` | 17,722 | 18,514 | The match search and the block types |
| `zstd_decode` | `5ed06d7` | 2,402,413 | 3,442,209 | None |
| `zstd_frames` | `8f2aa0c` | 82,695 | 212,826 | The split of the sequence kernel in two halves |
| `xz_decode` | `96a5749` | 2,353,497 | 2,488,397 | Edits of the assembly loops |
| `xml_read` | `77b0f55` | 1,904,408 | 4,292,508 | None |
| `xml_write` | `77b0f55` | 470,416 | 897,485 | The copy of short values |
| `protobuf_read` | `c927357` | 1,863,511 | 3,848,167 | None |
| `protobuf_write` | `c927357` | 1,770,769 | 3,291,571 | None |
