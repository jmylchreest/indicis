"""Interleave fresh imports and single-key deletes. Count new immutable block bytes."""

import argparse
import json
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--baseline", required=True)
parser.add_argument("--binary", default="target/release/indicis")
parser.add_argument("--rows", type=int, default=200000)
parser.add_argument("--runs", type=int, default=5)
args = parser.parse_args()
if not 1 <= args.rows <= 400000 or args.runs < 1:
    parser.error("Use 1 to 400000 rows and at least one run")

data = json.dumps({
    "version": 1,
    "records": [
        {"namespace": "test", "id": f"{i:08}", "text": f"git log src/module{i}.rs", "time": i}
        for i in range(args.rows)
    ],
}).encode()
delete = b'{"delete":[{"namespace":"test","id":"00000000"}]}'


def measure(binary):
    with tempfile.TemporaryDirectory() as folder:
        db = Path(folder) / "db"

        def run(cmd, payload, *rest):
            start = time.perf_counter()
            subprocess.check_output([binary, "db", cmd, db, *rest], input=payload)
            return 1000 * (time.perf_counter() - start)

        initial = run("import", data)
        size = sum(p.stat().st_size for p in db.iterdir())
        before = set(db.glob("block-*"))
        elapsed = run("commit", delete, "1")
        changed = set(db.glob("block-*")) - before
        if not changed and args.rows > 131072:
            raise RuntimeError("expected changed blocks")
        run("verify", b"")
        return [initial, size, elapsed, len(changed), sum(p.stat().st_size for p in changed)]


results = {"baseline": [], "binary": []}
for i in range(args.runs):
    for name in (reversed(results) if i % 2 else results):
        results[name].append(measure(getattr(args, name)))
print("median import_ms store_bytes delete_ms new_blocks new_block_bytes")
for name, runs in results.items():
    print(name, *(round(statistics.median(col), 3) for col in zip(*runs)))
