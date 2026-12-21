"""Exact squared L2 top-ten comparison over deterministic 16-dimensional vectors."""

import argparse
import json
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

import numpy as np
from usearch.index import Index

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--rows", type=int, default=10000)
p.add_argument("--binary", default="target/release/indicis")
p.add_argument("--mode", choices=["resident", "shell", "query"], default="resident")
p.add_argument("--runs", type=int, default=5)
args = p.parse_args()
rng = np.random.default_rng(123)
vectors = rng.random((args.rows, 16), dtype=np.float32)
queries = rng.random((args.runs, 16), dtype=np.float32)
baseline = Index(ndim=16, metric="l2sq", dtype="f32")
baseline.add(np.arange(args.rows), vectors)
times = {"usearch_exact": [], f"indicis_{args.mode}": []}
with tempfile.TemporaryDirectory() as folder:
    path = Path(folder) / "db"
    for start in range(0, args.rows, 50000):
        rows = [
            {
                "namespace": "n",
                "id": str(i),
                "text": "",
                "vectors": {"v": vectors[i].tolist()},
            }
            for i in range(start, min(start + 50000, args.rows))
        ]
        cmd = ["commit", path, str(start // 50000)] if start else ["create", path]
        payload = {"records": rows} if start else {"records": rows, "version": 1}
        subprocess.run(
            [args.binary, "db", *cmd], input=json.dumps(payload).encode(), check=True
        )
    with subprocess.Popen(
        [args.binary, "db", "shell" if args.mode == "query" else args.mode, path],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as proc:
        proc.stdin.write(b'{"text":"warmup","limit":1}\n')
        proc.stdin.flush()
        if "hits" not in json.loads(proc.stdout.readline()):
            raise RuntimeError("warmup failed")
        if args.mode == "query":
            proc.stdin.close()
            proc.wait()
        for q in queries:
            expected = np.argsort(np.sum((vectors - q) ** 2, axis=1))[:10].tolist()
            start = time.perf_counter()
            got = baseline.search(q, count=10, exact=True).keys.tolist()
            times["usearch_exact"].append(1000 * (time.perf_counter() - start))
            req = {
                "limit": 10,
                "vector": {"field": "v", "values": q.tolist(), "metric": "l2"},
            }
            start = time.perf_counter()
            if args.mode == "query":
                raw = subprocess.check_output(
                    [args.binary, "db", "query", path], input=json.dumps(req).encode()
                )
            else:
                proc.stdin.write(json.dumps(req).encode() + b"\n")
                proc.stdin.flush()
                raw = proc.stdout.readline()
            hits = [int(h["id"]) for h in json.loads(raw)["hits"]]
            times[f"indicis_{args.mode}"].append(1000 * (time.perf_counter() - start))
            if hits != expected or got != expected:
                raise RuntimeError("exact result mismatch")
        proc.stdin.close()
print({k: statistics.median(v) for k, v in times.items()})
