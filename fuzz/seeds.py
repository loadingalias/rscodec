"""Writes the seeds of each fuzz target to fuzz/corpus. It reads the fetched test data and runs the zstd command."""

import bz2
import itertools
import os
import random
import re
import subprocess
import zlib
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)


def seed(target, name, content):
    path = Path("fuzz/corpus", target, name)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)


def zstd_encode(name, window, piece, output, flags, body):
    # The high bits of the flags select the level: 22 and down. These are the levels 16, 13 to 9, 7 to 1, and -5. The
    # levels between them only have other limits.
    for high in (6, *range(9, 14), *range(15, 22), 26):
        seed("zstd_encode", f"{name}.{high}", bytes([window, piece, output, high << 3 | flags]) + body)
    # A level of each search with long-distance matching.
    for high in (6, 15, 21):
        seed("zstd_encode", f"{name}.{high}.long", bytes([window | 128, piece, output, high << 3 | flags]) + body)
    # A level of each search after a raw dictionary, and after one with tables.
    for high in (6, 9, 15, 19, 21):
        for kind in (5, 9):
            head = bytes([window % 13 + 13 * kind, piece, output, high << 3 | flags])
            seed("zstd_encode", f"{name}.{high}.after.{kind}", head + body)


tests, json = Path("tests/data"), Path("benches/data/json")
for pattern in ("fuzz-seeds/*", "fuzz/*", "JSONTestSuite/test_parsing/*"):
    for path in tests.glob(pattern):
        seed("read", path.name, path.read_bytes())
for path in json.glob("a*/*.json"):
    seed("read", path.name, path.read_bytes())
for path in json.glob("*/*.jsonl"):
    for i, line in enumerate(path.read_bytes().splitlines()):
        seed("read", f"{path.name}-{i}", line)
# Repeated keys after the 16 that the reader compares one by one.
seed("read", "repeated", b"{%s}" % b",".join(b'"k%d":%d' % (i % 20, i) for i in range(40)))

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
    zstd_encode(path.name, i, 37 * i % 256, 61 * i % 256, i % 8, body)
    seed("zstd_frames", path.name, bytes([i, 5 * i + 1]) + body)
    for level in (1, 19):
        command = ["zstd", "-q", f"-{level}", "--check", "-c", str(path)]
        frame = subprocess.run(command, check=True, capture_output=True).stdout
        if len(frame) <= 64 << 10:
            seed("zstd_decode", f"{path.name}.{level}.zst", frame)
# A window of 1 KiB. Each period has a match 6 bytes back and then a match 1,017 bytes back.
ring = b"\x05\x0a" + b"".join(bytes([0xFE, i * 37 & 0xFF]) for i in range(40))
seed("zstd_frames", "window-1024", ring + b"".join(bytes([2, 0x40 + i, 5, 5, 0x61, 0x7F]) for i in range(60)))

noise = random.Random(1).randbytes(160 << 10)
# A repeat 8 bytes past each window, and one that its history just holds. The marks are matches, so the search looks at
# each byte.
marked = b"".join(noise[i : i + 56] + b"the mark" for i in range(0, 160 << 10, 56))
for i in range(8):
    for name, period in ("past", (1 << 10 + i) + 8), ("half", (1 << 9 + i) - 10):
        zstd_encode(f"{name}-{10 + i}", i, 255, 16 * i, 3 * i % 8, (marked[:period] * 400)[: 160 << 10])
# More sequences than a block can hold: a repeat in which each sixth byte differs.
dense = bytearray((noise[:30_000] * 6)[: 160 << 10])
dense[31_000::6] = noise[31_000::6]
zstd_encode("dense", 9, 128, 255, 2, dense)
# The same, with the last four bytes again after each new one. A full block leaves this distance as the last one, and a
# frame starts with it as the one before.
again = bytearray()
while len(again) < 160 << 10:
    again += noise[len(again) :][:1]
    again += again[-4:]
zstd_encode("again", 9, 128, 255, 2, again[: 160 << 10])
# Short repeats of random bytes. The search finds only those of the positions that it visited. A session that flushes
# visits other positions than one call.
sparse = bytearray(noise[:100_000])
for at in range(8192, 99_000, 32):
    sparse[at : at + 16] = sparse[at * 37 % 8000 :][:16]
zstd_encode("sparse", 9, 0, 255, 4, sparse)
# A block with a match that does not pay. The next block starts with the distance of that match.
zstd_encode("distance", 0, 255, 255, 2, noise[:40] + noise[:12] + noise[52:512] + noise[472:512] * 38)
# Marks too far apart to pay in each second block. The next block has the same codes.
marks = bytearray(noise[: 128 << 10])
for i, gap in enumerate((460, 330) * 2):
    for at in range(i << 15, (i + 1 << 15) - gap, gap):
        marks[at : at + 8] = b"the mark"
zstd_encode("tables", 6, 255, 255, 2, marks)
# Two halves with literals of their own, so levels 13 to 22 split the block. The marks are too far apart to pay.
halves = bytearray(byte % 250 + 6 * (i >> 16) for i, byte in enumerate(noise[: 128 << 10]))
for at in range(0, 128 << 10, 1 << 10):
    halves[at : at + 8] = b"the mark"
zstd_encode("halves", 7, 255, 255, 2, halves)
# Positions near each other, and far from each other, that start with the same four bytes. The size is not declared, so
# levels 13 to 22 have trees for the whole window, and search them in turns.
runs = b"".join(bytes([byte % 3]) * (1 + (byte >> 5)) for byte in noise)
zstd_encode("runs", 10, 255, 255, 0, runs[: 160 << 10])
# The distance of a near match again, after a far match.
turns = bytearray(noise[:30_000])
while len(turns) < 160 << 10:
    for length, distance in (40, 700), (200, 29_000), (40, 700):
        turns += noise[len(turns) :][:3]
        turns += turns[-distance:][:length]
zstd_encode("turns", 10, 255, 255, 2, turns[: 160 << 10])
# A repeat longer than one sequence, of which the search finds only the end. The sequence then ends at a position that the
# search looked at before: at the first place in the fast levels, and at the second in levels 4 to 12.
for to in 72_461, 72_824:
    late = bytearray(noise)
    late[to : to + 32_775] = noise[(64 << 10) - 32_769 :][:32_775]
    zstd_encode(f"late-{to}", 7, 255, 255, 2, late)
# Raw blocks whose literals almost pay for a tree: each 4 KiB has one symbol more.
zstd_encode("margin", 2, 255, 255, 2, bytes(byte % (198 + (i >> 12)) for i, byte in enumerate(noise)))
# Counts that grow by the golden ratio, which need codewords longer than the limit.
counts = b"".join(bytes([i]) * round(1.618**i) for i in range(23))
zstd_encode("skewed", 7, 64, 64, 3, bytes(random.Random(2).sample(counts, len(counts))))
zstd_encode("run", 9, 64, 64, 3, bytes(160 << 10))

# Real messages, for dictionaries of 512 bytes, 4 KiB, and 64 KiB, at a level of each search.
for path in json.glob("*/*.jsonl"):
    for i, length in enumerate((512, 4 << 10, (64 << 10) - 1)):
        for high in (6, 10, 15, 19, 21, 27):
            head = length.to_bytes(2, "little") + bytes([high])
            seed("zstd_train", f"{path.stem}.{i}.{high}", head + path.read_bytes()[: 64 << 10])

for path in tests.glob("fetched/bzip2-tests/**/*.bz2*"):
    if path.stat().st_size <= 64 << 10:
        seed("bzip2_decode", path.name, path.read_bytes())
# Two blocks at level 1, few and many byte values, long runs, and texts that repeat a part.
for name, body in [("noise", noise[:12_000] * 9), ("few", bytes(byte % 5 for byte in noise[:110_000])),
                   ("runs", runs[:120_000]), ("periods", b"a period of 24 characters" * 3_000 + noise[:7] * 5_000)]:
    seed("bzip2_decode", name, bz2.compress(body, 1))
seed("bzip2_decode", "streams", bz2.compress(b"one", 1) + bz2.compress(b"", 5) + bz2.compress(b"two" * 90, 9))

for path in tests.glob("zstd/*.zst"):
    seed("zstd_decode", path.name, path.read_bytes())
for path in [*tests.glob("xz/*.xz"), *tests.glob("fetched/xz-utils/*")]:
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
