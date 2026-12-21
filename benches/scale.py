"""Compare fresh CLI processes on disjoint chronological history partitions."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
from pathlib import Path
import subprocess
import time

from cold import record


def build(binary, root, rows, parts):
    root.mkdir(mode=0o700)
    for part in range(parts):
        path = root / str(part)
        start = part * rows
        for lo in range(start, start + rows, 200_000):
            batch = [record(i, "history") for i in range(lo, min(lo + 200_000, start + rows))]
            subprocess.check_output([binary, "init" if lo == start else "append", path],
                                    input=json.dumps({"records": batch}).encode())
        if rows > 200_000:
            subprocess.check_output([binary, "vacuum", path])
            subprocess.check_output([binary, "prune", path, "--apply"])
        check = json.loads(subprocess.check_output([binary, "check", path]))
        if check["live"] != rows or check["segments"] != 1:
            raise ValueError(check)
        print(path.name, sum(x.stat().st_size for x in path.iterdir()), "bytes", flush=True)


def oracle(rows, text):
    # Text repeats exactly every 12,345 events. Scan the latest complete cycle.
    keys = []
    for i in range(rows - 1, max(-1, rows - 12346), -1):
        r = record(i, "history")
        if all(t in r["text"] for t in text.split()):
            keys.append({"id": r["id"], "namespace": r["namespace"]})
            if len(keys) == 20:
                break
    return keys


def search(binary, root, native, parts, query, expected):
    start = time.perf_counter_ns()
    if native:
        paths = [root / str(part) for part in reversed(range(parts))]
        result = subprocess.check_output([binary, "recent-many", *paths], input=query)
        elapsed = (time.perf_counter_ns() - start) / 1e6
        if json.loads(result) != expected:
            raise AssertionError((result, expected))
        return elapsed
    hits, seen = [], set()
    for part in reversed(range(parts)):
        result = subprocess.check_output([binary, "recent", root / str(part)], input=query)
        for key in json.loads(result):
            value = record(int(key["id"]), "history")["text"]
            if value not in seen:
                hits.append(key)
                seen.add(value)
        if len(hits) >= 20:
            break
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if hits[:20] != expected:
        raise AssertionError((hits, expected))
    return elapsed


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("root", type=Path)
    p.add_argument("--baseline", type=Path, nargs=2, metavar=("BINARY", "ROOT"))
    p.add_argument("--native", action="store_true", help="run recent-many for the candidate")
    p.add_argument("--build-only", action="store_true")
    p.add_argument("--rows", type=int, default=1_000_000)
    p.add_argument("--parts", type=int, default=10)
    p.add_argument("--runs", type=int, default=21)
    p.add_argument("--workers", type=int, default=1)
    args = p.parse_args()
    if min(args.rows, args.parts, args.runs, args.workers) < 1:
        p.error("counts must be positive")
    if args.build_only:
        build(args.binary, args.root, args.rows, args.parts)
        return
    stores = [(args.binary, args.root, args.native)]
    if args.baseline:
        stores.append((*args.baseline, False))
    with ThreadPoolExecutor(args.workers) as pool:
        for parts in sorted({1, args.parts}):
            for text in ("ctl logs", "service-1234", "absent"):
                expected = oracle(parts * args.rows, text)
                query = json.dumps(dict(order="recent", text=text, distinct=True)).encode()
                times = {store: [] for store in stores}
                for trial in range(args.runs):
                    for store in stores[::1 if trial % 2 else -1]:
                        jobs = [pool.submit(search, *store, parts, query, expected)
                                for _ in range(args.workers)]
                        times[store].extend(job.result() for job in jobs)
                for (_, root, native), samples in times.items():
                    samples.sort()
                    print(root.name, "native" if native else "driver", parts * args.rows, text, len(samples), "p50/p95/p99 ms",
                          *(round(samples[math.ceil(p * len(samples)) - 1], 3)
                            for p in (.5, .95, .99)), flush=True)


if __name__ == "__main__":
    main()
