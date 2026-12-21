"""Compare fresh CLI processes on the same synthetic corpus and result semantics."""
import argparse
import json
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--binary", default="target/release/indicis")
parser.add_argument("--rows", type=int, default=10000)
parser.add_argument("--runs", type=int, default=7)
args = parser.parse_args()


def run(*argv, data=None):
    start = time.perf_counter()
    output = subprocess.check_output([args.binary, *argv], input=data)
    return output, (time.perf_counter() - start) * 1000


def measured(command, query):
    times = []
    for _ in range(args.runs):
        output, elapsed = run(*command, data=query)
        times.append(elapsed)
    result = json.loads(output)
    del result["generation"]
    return result, round(statistics.median(times), 2)


with tempfile.TemporaryDirectory() as root:
    db = Path(root) / "ranked"
    snap = Path(root) / "snapshot"
    records = [
        dict(namespace="test", id=str(i), text=f"git log src/module{i}.rs", time=i)
        for i in range(args.rows)
    ]
    records[-1]["text"] += " unique-canary"
    batch = json.dumps(dict(version=1, records=records)).encode()
    _, build = run("build", snap, data=batch)
    _, initial = run("db", "import", db, snap)
    print("rows", args.rows, "runs", args.runs)
    print("build ms", round(build, 2), "import ms", round(initial, 2))
    print("snapshot bytes", snap.stat().st_size, "store bytes",
          sum(p.stat().st_size for p in db.iterdir()))
    for text in ["unique-canary", "absent", "git log"]:
        q = json.dumps(dict(text=text, limit=10)).encode()
        expected, scan = measured(["query", snap], q)
        actual, ranked = measured(["db", "query", db], q)
        if actual != expected:
            raise RuntimeError("scan mismatch")
        plan = json.loads(run("db", "explain", db, data=q)[0])
        print(text, "median ms scan", scan, "ranked", ranked,
              "blocks", plan["candidates"], "/", plan["blocks"])
    delta = json.dumps(dict(records=[dict(namespace="test", id="0", text="changed")])).encode()
    print("one upsert ms", round(run("db", "commit", db, "1", data=delta)[1], 2))
