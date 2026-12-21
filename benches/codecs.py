"""Linux production codec timings and optional glibc allocation counts on synthetic IRB5 pages."""

import argparse
import json
import os
import re
import statistics
import subprocess
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("store", type=Path)
parser.add_argument("--binary", default="target/release/examples/codec_probe")
parser.add_argument("--runs", type=int, default=7)
parser.add_argument(
    "--allocations",
    action="store_true",
    help="Use system libmemusage.so in separate processes",
)
args = parser.parse_args()
if args.runs < 1:
    parser.error("expected positive runs")
head = max(args.store.glob("commit-*"), key=lambda p: int(p.name.split("-")[1]))
blocks = json.loads(head.read_bytes()[32:])["blocks"]
levels = {"gzip": 1, "lz4": 10, "zstd": 11}


def measure(op, name, paths, rounds, alloc=False):
    run = subprocess.run(
        [args.binary, op, str(levels[name]), str(rounds), *paths],
        env={**os.environ, "LD_PRELOAD": "libmemusage.so"} if alloc else None,
        capture_output=True,
        check=True,
        text=True,
    )
    if alloc:
        data = re.sub(r"\x1b\[[0-9;]*m", "", run.stderr)
        counts = re.findall(r"\b(?:malloc|realloc|calloc)\|\s*(\d+)", data)
        if len(counts) != 3:
            raise RuntimeError("libmemusage.so unavailable")
        return sum(map(int, counts)), int(data.split("heap total: ")[1].split(",")[0])
    size, wall, cpu = map(int, run.stdout.split())
    return [size * rounds * 1e9 / (ns * 1048576) for ns in (wall, cpu)]


result = {}
for rows, rounds in [(64, 128), (4096, 4)]:
    names = sorted(
        b["name"] for group in blocks.values() for b in group if b["count"] == rows
    )
    paths = [
        args.store / name
        for name in names[:12]
        if re.fullmatch("block-[a-f0-9]{64}", name)
    ]
    if len(paths) != 12:
        raise ValueError("use synthetic million-row compressed store")
    for op in ["encode", "decode"]:
        timings = {name: [] for name in levels}
        for i in range(args.runs):
            order = list(levels)
            j = i % len(order)
            for name in order[j:] + order[:j]:
                timings[name].append(measure(op, name, paths, rounds))
        for name, times in timings.items():
            entry = dict(
                zip(
                    ["wall_mib_s", "cpu_mib_s"],
                    [round(statistics.median(col), 2) for col in zip(*times)],
                )
            )
            if args.allocations:
                trial = measure(op, name, paths, rounds, True)
                control = measure(op + "-control", name, paths, rounds, True)
                entry["calls_per_page"], entry["heap_bytes_per_page"] = [
                    round((a - b) / (rounds * len(paths)), 2)
                    for a, b in zip(trial, control)
                ]
            result[f"{rows} {op} {name}"] = entry
print(json.dumps(result))
