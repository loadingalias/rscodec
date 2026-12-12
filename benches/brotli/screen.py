"""Run the Brotli configurations in a comparison list. Write each verified timing to standard output."""

import csv
from pathlib import Path
import subprocess
import sys


def read_plan(path):
    groups = {}
    with path.open(newline="") as source:
        for row in csv.DictReader(source):
            group = (row["operation"], row["input"], row["chunk_bytes"])
            expected = groups.setdefault(group, {})
            for codec, quality, size in [
                ("rscodec", row["quality"], row["rscodec_bytes"]),
                (row["rival"], row["rival_quality"], row["rival_bytes"]),
            ]:
                key = (codec, quality)
                counts = (int(row["chunks"]), int(size))
                if expected.setdefault(key, counts) != counts:
                    raise ValueError(f"conflicting counts for {group} {key}")
    if not groups:
        raise ValueError("the comparison list is empty")
    return groups


def run(executable, plan):
    data = Path(__file__).resolve().parents[1] / "data"
    fixtures = {}
    for manifest in ["corpora.sha256", "silesia.sha256"]:
        for line in (data / manifest).read_text().splitlines():
            _, filename = line.split()
            fixtures[Path(filename).stem] = data / filename

    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["operation", "input", "chunk_bytes", "chunks", "codec", "quality", "output_bytes", "elapsed_ns"])
    for (mode, name, cut), expected in read_plan(plan).items():
        configs = iter(expected)
        codec, quality = next(configs)
        command = [executable, "--once", mode, codec, quality, fixtures[name], cut, "rotation"]
        for codec, quality in configs:
            command.extend(["--vs", codec, quality])
        output = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout
        for line, ((codec, quality), (chunks, size)) in zip(output.splitlines(), expected.items(), strict=True):
            got_mode, got_codec, *fields = line.split()
            values = dict(field.split("=", 1) for field in fields)
            timing = int(values.pop("elapsed_ns"))
            if (got_mode, got_codec) != (mode, codec) or timing <= 0 or values != {
                "quality": quality,
                "offset": "0",
                "input_bytes": str(int(cut) * chunks),
                "output_bytes": str(size),
                "iterations": "1",
                "chunks": str(chunks),
            }:
                raise ValueError(f"unexpected result for {name} {cut} {mode} {codec} {quality}: {line}")
            writer.writerow([mode, name, cut, chunks, codec, quality, size, timing])
        sys.stdout.flush()


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: screen.py BENCH_EXECUTABLE COMPARISON_CSV")
    run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]))
