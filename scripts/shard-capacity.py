"""Compare repeated and distributed edits on the same ranked generation."""
import json
import random
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

binary = sys.argv[1]
rows = int(sys.argv[2]) if len(sys.argv) > 2 else 100000
edits = int(sys.argv[3]) if len(sys.argv) > 3 else 80


def record(i, version):
    return dict(namespace="team", id=str(i), text=f"item {i} revision {version}")


def size(root):
    return sum(p.stat().st_size for p in root.iterdir() if p.is_file())


def run(pattern):
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as src:
        root = Path(tmp) / "db"
        src.write(b"{}\n")
        for i in range(rows):
            src.write(json.dumps(record(i, 0)).encode() + b"\n")
        src.write(b"null\n")
        src.seek(0)
        subprocess.check_output([binary, "db", "import-stream", root, tmp], stdin=src)
        before = size(root)
        times = []
        rng = random.Random(169)
        latest = {}
        for n in range(1, edits+1):
            key = 0 if pattern == "hot" else rng.randrange(rows)
            latest[key] = n
            body = json.dumps(dict(records=[record(key, n)], delete=[])).encode()
            start = time.monotonic()
            assert int(subprocess.check_output(
                [binary, "db", "commit-ranges", root, str(n)], input=body)) == n+1
            times.append((time.monotonic()-start)*1000)
        growth = size(root)-before
        start = time.monotonic()
        query = b'{"text":"revision","limit":1}\n'
        result = json.loads(subprocess.check_output(
            [binary, "db", "query-paged", root, "67108864"], input=query))
        elapsed = (time.monotonic()-start)*1000
        if "total" not in result:
            raise RuntimeError(f"broad query failed at {rows} rows with 64 MiB workspace: {result}")
        assert result["total"] == rows and result["generation"] == edits+1
        assert int(json.loads(subprocess.check_output(
            [binary, "db", "query-paged", root, "67108864"],
            input=json.dumps(dict(text=record(key, latest[key])["text"], limit=1)).encode()
        ))["hits"][0]["id"]) == key
        print(pattern, rows, edits, "p50/p95 ms", round(statistics.median(times), 3),
              round(sorted(times)[(len(times)*95-1)//100], 3), "added bytes", growth,
              "broad query ms", round(elapsed, 3), flush=True)


for mode in ("hot", "uniform"):
    run(mode)
