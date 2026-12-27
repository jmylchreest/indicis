"""Linux release benchmark for repeated, related and unrelated texts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile
import time


def run(executable, source, count, kind):
    with tempfile.TemporaryDirectory() as tmp:
        db = Path(tmp) / "db"
        source.seek(0)
        start = time.monotonic()
        with subprocess.Popen([executable, "db", "import", db], stdin=source,
                              stdout=subprocess.PIPE) as child:
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            assert child.returncode == 0 and int(child.stdout.read()) == 1
        duration = time.monotonic() - start
        files = {p.name: hashlib.sha256(p.read_bytes()).digest()
                 for p in db.iterdir() if p.is_file()}
        size = sum((db / name).stat().st_size for name in files)
        timings = []
        for _ in range(2):
            start = time.monotonic()
            page = json.loads(subprocess.check_output(
                [executable, "db", "query-paged", db, "67108864"],
                input=b'{"text":"history","limit":2}\n'))
            timings.append(round((time.monotonic() - start) * 1000, 2))
            assert page["total"] == count and page["unique"] == (1 if kind == "hot" else count)
            assert [hit["id"] for hit in page["hits"]] == ["00000000", "00000001"]
        print(Path(executable).name, count, kind, round(duration, 4), "s",
              round(usage.ru_utime, 4), "user-s", round(usage.ru_stime, 4), "sys-s",
              usage.ru_maxrss, "KiB", size, "bytes", len(files), "files", timings, "ms",
              flush=True)
        return files


def measure(n, kind, args):
    rng = random.Random(169)
    with tempfile.TemporaryFile() as source:
        source.write(b'{"version":1,"weights":{},"queries":[],"records":[')
        for i in range(n):
            if i:
                source.write(b',')
            if kind == "diverse":
                text = rng.randbytes(53).hex() + " history"
            else:
                text = "shared history command and arguments " * 3 + (
                    "same" if kind == "hot" else str(i))
            source.write(json.dumps(dict(namespace="n", id=f"{i:08}", text=text)).encode())
        source.write(b']}')
        source.flush()
        expected = None
        for trial in range(args.runs):
            start = (trial // 2) % len(args.binaries)
            order = args.binaries[start:] + args.binaries[:start]
            for exe in order if trial % 2 == 0 else reversed(order):
                files = run(exe, source, n, kind)
                if expected is None:
                    expected = files
                if args.compare_files and files != expected:
                    raise AssertionError(f"stored objects differ for {exe}, {kind}, {n}")


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binaries", nargs="+")
parser.add_argument("--runs", type=int, default=1)
parser.add_argument("--rows", type=int, action="append")
parser.add_argument("--compare-files", action="store_true")
args = parser.parse_args()
if args.runs < 1 or any(n < 2 for n in args.rows or []):
    parser.error("use at least one run and two rows")
for count in args.rows or (20000, 150000):
    for pattern in ("hot", "unique", "diverse"):
        measure(count, pattern, args)
