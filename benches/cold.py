"""Measure fresh CLI processes on generated fixtures in a new private directory."""
import argparse
import json
import math
from pathlib import Path
import subprocess
import time


def record(i, kind):
    r = dict(namespace=f"host-{i % 8}", id=str(i), time=i)
    if kind == "history":
        r["text"] = f"kubectl logs service-{i % 12345} --tail=100"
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
    p.add_argument("--kinds", nargs="+", default=["history", "code", "docs", "metadata"])
    args = p.parse_args()
    args.root.mkdir(mode=0o700)
    for kind in args.kinds:
        path = args.root / kind
        def run(action, data):
            start = time.perf_counter_ns()
            output = subprocess.check_output([args.binary, action, path], input=data)
            return (time.perf_counter_ns() - start) / 1e6, json.loads(output)
        rows = (record(i, kind) for i in range(args.rows))
        batch = json.dumps({"records":list(rows)},separators=(",",":")).encode()
        elapsed, _ = run("init", batch)
        del batch
        print(kind, args.rows, "build ms", round(elapsed,2), "bytes", sum(x.stat().st_size for x in path.iterdir()), flush=True)
        common, rare = {"code": ("pub lookup", "lookup_1234("), "docs": ("Guide", "Guide 1234\n\nUse")}.get(kind, ("ctl logs", "service-1234 "))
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
            times=[]
            for _ in range(args.runs):
                elapsed, hits=run("recent",data)
                if hits!=want:
                    raise AssertionError((kind,text,hits,want))
                times.append(elapsed)
            times.sort()
            print(repr(text), "p50/p95/p99 ms", *(round(times[math.ceil(p*len(times))-1],3) for p in (.5,.95,.99)),flush=True)


if __name__ == "__main__":
    main()
