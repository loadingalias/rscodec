"""Plan DEFLATE batches, check one without timing, measure one on a Linux benchmark host, or score its rows."""

import argparse
import csv
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

DATA = Path("benches/data")
MANIFESTS = ["silesia.sha256", "corpora.sha256"]
POSITIONS = range(8)
LIMIT_SECONDS = 870
# One input with its check and eight positions took at most this on a loaded M1 Pro at `2f8ea7f`: below 1 MiB, at 1 MiB.
INPUT_SECONDS = {"decode": (180, 255), "repeat": (180, 255), "encode": (160, 300)}
# The estimate of a batch leaves a quarter of the limit for a slower host.
BATCH_SECONDS = 650
LEVELS = (1, 6, 9)
SAMPLES = 10
TIMING = ["--bench", "--sample-size", str(SAMPLES), "--warm-up-time", "0.04",
          "--measurement-time", "0.15", "--nresamples", "1000", "--noplot"]


def plan():
    files = [DATA / line.split()[1] for name in MANIFESTS for line in (DATA / name).read_text().splitlines()]
    for mode, (small, large) in INPUT_SECONDS.items():
        copies = 1 if mode == "repeat" else 2
        batches = [[]]
        for path in files:
            for cut in (512, 4096, 65536, 1 << 20):
                if path.stat().st_size < copies * cut:
                    continue
                seconds = large if cut == 1 << 20 else small
                if sum(s for _, s in batches[-1]) + seconds > BATCH_SECONDS:
                    batches.append([])
                batches[-1].append((f"{path.stem}-{cut}", seconds))
        for number, batch in enumerate(batches, 1):
            yield f"{mode}-{number:02}", (mode, [label for label, _ in batch], sum(s for _, s in batch))


def build(env):
    checksum = ["sha256sum"] if shutil.which("sha256sum") else ["shasum", "-a", "256"]
    subprocess.run([*checksum, "-c", *MANIFESTS], cwd=DATA, check=True, stdout=subprocess.DEVNULL)
    command = ["cargo", "bench", "--locked", "--no-run", "--bench", "deflate",
               "--message-format=json-render-diagnostics"]
    lines = subprocess.check_output(command, env=env, text=True).splitlines()
    binary, = [msg["executable"] for msg in map(json.loads, lines)
               if msg.get("executable") and msg["target"]["name"] == "deflate"]
    return binary


def expected_rows(mode, inputs, sizes):
    # Reconstruct the benchmark's selection from the independent size records.
    rows = set()
    for fmt in ("deflate", "gzip", "zlib"):
        for session in ("", "session-"):
            operation = {"repeat": "decode", "decode": "decode-rotation", "encode": "encode-rotation"}[mode]
            group = f"{fmt}-{session}{operation}"
            codecs = ["rscodec", "sirocco", "zlib-rs"]
            if fmt != "gzip":
                codecs.append("miniz_oxide")
            if not session:
                codecs.extend(["libdeflate", "zenflate"])
            if mode != "encode":
                codecs.append("zenflate" if session else "zune-inflate")
            elif not session:
                codecs.append("zenflate-effort")
            for label in inputs:
                for codec in codecs:
                    prefix = f"{group}/{codec}/{label}-"
                    if mode != "encode" or codec == "rscodec":
                        rows.update(prefix + str(level) for level in LEVELS)
                        continue
                    levels = {int(key.removeprefix(prefix)): size for key, size in sizes.items()
                              if key.startswith(prefix)}
                    if not levels or set(levels) != set(range(max(levels) + 1)):
                        raise ValueError(f"incomplete scan for {prefix}")
                    for level in LEVELS:
                        limit = sizes[f"{group}/rscodec/{label}-{level}"]
                        eligible = [n for n, size in levels.items() if size <= limit]
                        best = min(eligible) if eligible else min(levels, key=lambda n: (levels[n], n))
                        rows.add(prefix + str(best))
    return rows


def median(directory):
    sample = json.loads((directory / "sample.json").read_text())
    values = [t / n for t, n in zip(sample["times"], sample["iters"], strict=True)]
    estimate = json.loads((directory / "estimates.json").read_text())["median"]["point_estimate"]
    if len(values) != SAMPLES or not all(v > 0 and math.isfinite(v) for v in values):
        raise ValueError(f"invalid samples in {directory}")
    if not math.isclose(statistics.median(values), estimate):
        raise ValueError(f"median differs from the samples in {directory}")
    return estimate


def execute(out, binary, env, measure):
    deadline = time.monotonic() + LIMIT_SECONDS
    mode, *inputs = env["RSCODEC_DEFLATE_BATCH"].split()
    prefix = ["taskset", "-c", "3", "setarch", platform.machine(), "-R"] if measure else []

    def invoke(tag, position, flags):
        home = out / tag
        run_env = dict(env, CRITERION_HOME=str(home.resolve()), STACK_PAD="x" * (512 * position))
        log = out / f"{tag}.txt"
        with log.open("x") as output:
            subprocess.run([*prefix, binary, *flags], check=True, env=run_env, stdout=output,
                           timeout=max(0, deadline - time.monotonic()))
        text = log.read_text()
        entries = re.findall(r"^heap (\S+) allocations=(\d+) bytes=(\d+) peak_bytes=(-?\d+)$", text, re.M)
        heap = {key: (int(a), int(b), int(p)) for key, a, b, p in entries}
        if not entries or len(heap) != len(entries):
            raise ValueError(f"missing or duplicate heap rows in {log}")
        for key, counts in heap.items():
            if "/rscodec/" in key and any(counts):
                raise ValueError(f"rscodec used heap in {key}")
        stack = int(re.search(r"^stack (\d+)$", text, re.M)[1])
        elapsed = round(time.monotonic() - deadline + LIMIT_SECONDS)
        print(tag, len(heap), "rows at stack offset", stack, "after", elapsed, "s", flush=True)
        return heap, stack

    checked, _ = invoke("check", 0, ["--test"])
    scan = out / "check.txt"
    sizes = {key: int(size) for key, size in re.findall(r"^size (\S+) bytes=(\d+)$", scan.read_text(), re.M)}
    expected = expected_rows(mode, inputs, sizes)
    if checked.keys() != expected:
        raise ValueError(f"unexpected or missing rows: {checked.keys() ^ expected}")
    if mode == "encode":
        env["RSCODEC_DEFLATE_SCAN"] = str(scan.resolve())
    if not measure:
        if mode == "encode" and invoke("reuse", 1, ["--test"])[0].keys() != expected:
            raise ValueError("the saved scan changed the encoder rows")
        return
    with (out / "rows.csv").open("x", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["group", "codec", "input", "stack_offset", "stack_residue", "median_ns",
                         "encoded_bytes", "allocations", "allocated_bytes", "peak_bytes"])
        for position in POSITIONS:
            tag = str(position)
            heap, stack = invoke(tag, position, TIMING)
            if position == 0:
                initial = stack
            if stack != (initial - 512 * position) % 4096 or heap.keys() != expected:
                raise ValueError(f"wrong stack position or row set at {position}")
            for key in sorted(heap):
                ns = median(out / tag / key / "new")
                writer.writerow([*key.split("/"), position * 512, stack, ns, sizes.get(key, ""), *heap[key]])
            stream.flush()
    (out / "complete").write_text(f"{len(expected) * len(POSITIONS)} rows\n")


def score(path):
    cells = {}
    with open(path, newline="") as stream:
        for row in csv.DictReader(stream):
            label, level = row["input"].rsplit("-", 1)
            cell = cells.setdefault((row.get("host", ""), row.get("build", ""), row["group"], label), {})
            medians, sizes = cell.setdefault((row["codec"], int(level)), ([], []))
            medians.append(float(row["median_ns"]))
            sizes.append(int(row["encoded_bytes"] or 0))
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["host", "build", "group", "input", "rank", "fastest_rival", "gap_pct"])
    for (host, build, group, label), rows in sorted(cells.items()):
        for (codec, level), (ours, sizes) in sorted(rows.items()):
            if codec != "rscodec":
                continue
            if "encode" in group:
                # libdeflate is a reference row. A rival competes at no larger a total, or at the smallest total.
                rivals = {key: row for key, row in rows.items() if key[0] not in ("rscodec", "libdeflate")}
                limit = max(sizes[0], min(row[1][0] for row in rivals.values()))
                rivals = {key: row for key, row in rivals.items() if row[1][0] <= limit}
            else:
                rivals = {key: row for key, row in rows.items() if key[0] != "rscodec" and key[1] == level}
            if any(len(medians) != len(POSITIONS) for medians in (ours, *(row[0] for row in rivals.values()))):
                raise ValueError(f"{group}/{label}-{level} lacks a position")
            fastest = min(rivals, key=lambda key: statistics.mean(rivals[key][0]))
            # A win needs each of our medians below each median of each rival. Ranges that overlap tie.
            if max(ours) < min(median for row in rivals.values() for median in row[0]):
                rank = "win"
            else:
                rank = "loss" if any(max(row[0]) < min(ours) for row in rivals.values()) else "tie"
            gap = 100 * (statistics.mean(ours) / statistics.mean(rivals[fastest][0]) - 1)
            writer.writerow([host, build, group, f"{label}-{level}", rank, f"{fastest[0]}-{fastest[1]}", f"{gap:.2f}"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("plan", "check", "measure", "score"))
    parser.add_argument("batch", nargs="?", help="a batch of the plan, or the rows file to score")
    parser.add_argument("--build", choices=("shipped", "native"), default="shipped")
    args = parser.parse_args()
    if args.action == "score":
        score(args.batch)
        return
    batches = dict(plan())
    if args.action == "plan":
        for name, (_, inputs, seconds) in batches.items():
            print(name, f"~{seconds}s", *inputs)
        return
    if args.batch not in batches:
        parser.error("select one batch from plan")
    mode, inputs, seconds = batches[args.batch]
    print(args.build, mode, *inputs, f"estimated {seconds}s for measurement", flush=True)
    env = dict(os.environ, RUSTUP_AUTO_INSTALL="0", RSCODEC_DEFLATE_BATCH=" ".join([mode, *inputs]),
               RUSTFLAGS="-C target-cpu=native" if args.build == "native" else "")
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env.pop("RSCODEC_DEFLATE_SCAN", None)
    if args.action == "check":
        with tempfile.TemporaryDirectory() as directory:
            execute(Path(directory), build(env), env, False)
        return
    if platform.system() != "Linux":
        parser.error("measure requires a Linux benchmark host")
    subprocess.run(["git", "diff", "--quiet", "HEAD", "--"], check=True)
    out = Path("benchmark_results") / f"deflate-{platform.machine()}-{args.build}-{args.batch}"
    out.mkdir(parents=True)
    with (out / "host.txt").open("x") as meta:
        print(args.build, mode, *inputs, file=meta, flush=True)
        for command in (["git", "rev-parse", "HEAD"], ["rustc", "-vV"], ["lscpu"]):
            subprocess.run(command, check=True, stdout=meta, env=env)
    execute(out, build(env), env, True)


if __name__ == "__main__":
    main()
