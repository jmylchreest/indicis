"""Interleave cold CLI reads of multiple encodings of a synthetic full-worker database."""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

try:
    import resource
except ImportError:
    resource = None

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("store", type=Path)
parser.add_argument("--binary", default="target/release/indicis")
parser.add_argument("--runs", type=int, default=11)
parser.add_argument(
    "--codecs", action="store_true", help="Include optional lz4 and zstd codecs"
)
args = parser.parse_args()
levels = [1, 0, "lz4", "zstd"] if args.codecs else [1, 0]
if args.runs < 1:
    parser.error("expected at least one timed iteration")


def command(op, db, *rest, data=None, level=1):
    return subprocess.check_output(
        [args.binary, "db", op, db, *rest],
        input=data,
        env={**os.environ, "INDICIS_OPTIONS": json.dumps({"compression": level})},
    )


def child_ms():
    if resource is None:
        return 0.0
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return 1000 * (usage.ru_utime + usage.ru_stime)


with tempfile.TemporaryDirectory() as folder:
    copies = {}
    compact_ms = {}
    compact_cpu = {}
    for level in levels:
        db = Path(folder) / str(level)
        if any(p.is_symlink() or not p.is_file() for p in args.store.iterdir()):
            raise ValueError("expected synthetic flat store")
        shutil.copytree(args.store, db)
        head = str(json.loads(command("verify", db))["generation"])
        cpu = child_ms()
        start = time.perf_counter()
        new = str(json.loads(command("compact", db, head, level=level)))
        compact_ms[level] = round((time.perf_counter() - start) * 1000, 3)
        compact_cpu[level] = round(child_ms() - cpu, 3)
        command("gc", db, new, "1", "--apply")
        copies[level] = db
    result = {
        level: {
            "compact_ms": compact_ms[level],
            "compact_cpu_ms": compact_cpu[level],
            "cpu_ms": {},
            "p95_ms": {},
            "bytes": sum(p.stat().st_size for p in db.iterdir()),
        }
        for level, db in copies.items()
    }
    for op in ["recent", "query"]:
        for term in ["git", "row9", "row1234", "canary", "absent", "git row"]:
            # The multi-term query exercises full ranking without the single-fragment summary.

            data = json.dumps({"text": term, "order": "recent", "limit": 10}).encode()
            times = {level: [] for level in levels}
            cpu_times = {level: [] for level in levels}
            reference = None
            for i in range(args.runs + 1):
                j = i % len(levels)
                for level in levels[j:] + levels[:j]:
                    cpu = child_ms()
                    start = time.perf_counter()
                    raw = command(op, copies[level], data=data)
                    times[level].append(1000 * (time.perf_counter() - start))
                    cpu_times[level].append(child_ms() - cpu)
                    if reference is None:
                        reference = json.loads(raw)
                    if json.loads(raw) != reference:
                        raise RuntimeError("compression changed search results")
            for level, elapsed in times.items():
                key = f"{op} {term}"
                result[level][key] = round(statistics.median(elapsed[1:]), 4)
                result[level]["cpu_ms"][key] = round(
                    statistics.median(cpu_times[level][1:]), 4
                )
                result[level]["p95_ms"][key] = round(
                    sorted(elapsed[1:])[(95 * args.runs - 1) // 100], 4
                )
    if resource is None:
        for summary in result.values():
            del summary["cpu_ms"], summary["compact_cpu_ms"]
    print(json.dumps(result))
