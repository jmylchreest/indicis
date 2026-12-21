"""Measure fresh CLI processes on generated fixtures in a new private directory."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
from pathlib import Path
import subprocess
import time


def record(i, kind):
    r = dict(namespace=f"host-{i % 8}", id=str(i), time=i)
    if kind == "history":
        r["text"] = f"kubectl logs service-{i % 12345} --tail=100"
    elif kind == "words":
        r["text"] = "deploy " + ("nightingale" if i % 8192 == 0 else "sparrow") + f" zone-{i}"
    elif kind == "code":
        r["text"] = f"pub fn lookup_{i}(query: &str) -> Result<Record, Error> {{ index.find(query) }}"
        r["fields"] = {"path": f"src/module_{i % 500}.rs", "language": "rust"}
    elif kind == "docs":
        r["text"] = f"# Guide {i}\n\nUse the command line to search records in workspace {i % 211}."
        r["fields"] = {"section": f"guide-{i % 200}", "locale": "en"}
    else:
        r["text"] = f"kubectl logs service-{i} --tail=100"
        r["fields"] = {"path": f"/work/project-{i % 300}", "shell": "zsh", "session": str(i // 50)}
        r["numbers"] = {"exit": i % 4, "duration": i * 37 % 900}
    return r


def main():
    p = argparse.ArgumentParser()
    p.add_argument("binary", type=Path)
    p.add_argument("root", type=Path)
    p.add_argument("--rows", type=int, default=100000)
    p.add_argument("--runs", type=int, default=21)
    p.add_argument("--kinds", nargs="+", choices=["history", "code", "docs", "metadata", "words"],
                   default=["history", "code", "docs", "metadata"])
    p.add_argument("--baseline", type=Path)
    p.add_argument("--workers", type=int, default=1)
    args = p.parse_args()
    if min(args.workers, args.rows, args.runs) < 1:
        p.error("counts must be positive")
    args.root.mkdir(mode=0o700)
    for kind in args.kinds:
        stores = [(args.binary, args.root / kind)]
        if args.baseline:
            stores.append((args.baseline, args.root / (kind + "-baseline")))

        def run(store, action, data):
            binary, path = store
            start = time.perf_counter_ns()
            output = subprocess.check_output([binary, action, path], input=data)
            return (time.perf_counter_ns() - start) / 1e6, json.loads(output)
        rows = (record(i, kind) for i in range(args.rows))
        batch = json.dumps({"records":list(rows)},separators=(",",":")).encode()
        for store in stores:
            elapsed, _ = run(store, "init", batch)
            path = store[1]
            print(path.name, args.rows, "build ms", round(elapsed, 2), "bytes",
                  sum(x.stat().st_size for x in path.iterdir()), flush=True)
        del batch
        common, rare = {
            "words": ("deploy", "nightingale"),
            "code": ("pub lookup", "lookup_1234("),
            "docs": ("Guide", "Guide 1234\n\nUse"),
        }.get(kind, ("ctl logs", "service-1234 "))
        for text in (common, rare, "absent"):
            query = dict(order="recent", text=text, distinct=True)
            if kind == "metadata":
                query["filter"] = {"range":["exit", 0, 2]}
            data = json.dumps(query).encode()
            want, seen = [],set()
            for i in reversed(range(args.rows)):
                r = record(i, kind)
                if kind == "metadata" and i%4 == 3:
                    continue
                if all(t in r["text"] for t in text.split()) and r["text"] not in seen:
                    seen.add(r["text"])
                    want.append({"namespace":r["namespace"],"id":r["id"]})
                    if len(want)==20:
                        break
            times = {store: [] for store in stores}
            with ThreadPoolExecutor(args.workers) as pool:
                for trial in range(args.runs):
                    for store in stores[::1 if trial % 2 else -1]:
                        jobs = [pool.submit(run, store, "recent", data)
                                for _ in range(args.workers)]
                        for job in jobs:
                            elapsed, hits = job.result()
                            if hits != want:
                                raise AssertionError((kind, text, hits, want))
                            times[store].append(elapsed)
            for (_, path), samples in times.items():
                samples.sort()
                print(path.name, repr(text), len(samples), "p50/p95/p99 ms",
                      *(round(samples[math.ceil(p * len(samples)) - 1], 3)
                        for p in (.5, .95, .99)), flush=True)


if __name__ == "__main__":
    main()
