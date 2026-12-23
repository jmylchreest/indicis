"""Run equivalent Rust and purego cases against the same synthetic records."""

import argparse
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/release"
WORKERS = {"Rust": BIN / "examples/bench_matrix", "Go": BIN / "go_matrix"}
SIZES = {
    "history": [100_000, 1_000_000],
    "symbols": [5_000, 50_000, 500_000],
    "docs": [1_000, 10_000, 100_000],
    "structured": [10_000, 100_000],
    "vector": [1_000, 10_000],
    "mutable": [5_000, 50_000],
}


def record(name, i, edits):
    row = {"id": str(i), "namespace": name}
    if name == "history":
        command = "git status" if i % 10 == 0 else "cargo build"
        row["text"] = f"{command} project-{i % 10000:05}"
    elif name == "symbols":
        row["text"] = f"GetHTTPClient{i:06}"
        row["fields"] = {"signature": f"func lookup{i:06}(ctx Context)"}
    elif name == "docs":
        row["text"] = f"Configure service{i % 101:03} for deployment to cluster {i}."
    elif name == "structured":
        row.update(text="record", time=i, fields={"group": f"team{i % 101}"})
    elif name == "vector":
        row["text"] = "matching" if i % 7 == 0 else "other"
        row["vectors"] = {"v": [((i + 1) * (j + 3) % 10007) / 16384 for j in range(16)]}
    else:
        row["text"] = "updated" if i < edits else "original"
    return row


def queries(name, plan):
    if plan.startswith("literal-"):
        return {"fragment": {"text": "HTTPClient000001"}}
    if name == "history":
        return {"prefix": {"text": "git status"}, "subsequence": {"text": "gst", "subsequence": True}}
    if name == "symbols":
        return {"identifier": {"text": "Client000001"}, "signature": {"text": "lookup000001"}}
    if name == "docs":
        return {"ranking": {"text": "configure service001"}}
    if name == "structured":
        return {"equality": {"filter": {"eq": ["group", "team3"]}},
                "range": {"filter": {"range": ["time", 10, 39]}}}
    if name == "vector":
        vector = {"field": "v", "metric": "l2", "values": record(name, 7, 0)["vectors"]["v"]}
        return {"exact": {"vector": vector}, "hybrid": {"text": "matching", "vector": vector}}
    return {"recovery": {"text": "updated"}}


def plans(name):
    yield "scan", [], ["scan"]
    if name in ("symbols", "docs"):
        yield "terms", ["terms"], ["terms"]
        yield "trigram", ["trigram"], ["trigram"]
        yield "auto", ["trigram", "terms"], []
        if name == "symbols":
            yield "literal-scan", [], ["scan"]
            yield "literal-trigram", ["trigram"], ["trigram"]
    elif name == "history":
        yield "trigram", ["trigram"], ["trigram"]
    elif name == "structured":
        yield "equality", ["equality"], ["equality"]
    elif name == "mutable":
        yield "durable", [], []


def weights(name, plan):
    if name == "symbols":
        fields = {"text": 2, "signature": 1}
        policy = {k: {"kind": "text"} for k in fields}
        if not plan.startswith("literal-"):
            for rule in policy.values():
                rule["analyzer"] = "identifier-1"
        return {"fields": fields, "policy": policy}
    if name == "docs":
        return {"fields": {"text": 1}, "policy": {"text": {"kind": "text", "analyzer": "identifier-1"}}}
    return {}


def run(worker, path, case):
    # One fresh process per plan makes peak RSS attributable to that case.
    with tempfile.TemporaryFile() as src, tempfile.TemporaryFile() as dst:
        src.write(json.dumps(case).encode())
        src.seek(0)
        with subprocess.Popen([worker, path], stdin=src, stdout=dst) as child:
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                raise RuntimeError(f"{worker.name} exited with {child.returncode}")
        dst.seek(0)
        data = json.load(dst)
        data["rss_kib"] = usage.ru_maxrss
        return data


def equal(a, b):
    return (a[:2] == b[:2] and len(a[2]) == len(b[2])
            and all(x[:3] == y[:3] and math.isclose(x[3], y[3], rel_tol=1e-6, abs_tol=1e-8)
                    for x, y in zip(a[2], b[2])))


def compare(name, size, samples, folder):
    oracle = {}
    path = folder / "rows.json"
    for plan, enabled, selected in plans(name):
        print(name, size, plan, flush=True)
        if plan in ("scan", "durable"):
            edits = samples if name == "mutable" and plan == "scan" else 0
            with path.open("w") as f:
                f.write("[")
                for i in range(size):
                    if i:
                        f.write(",")
                    f.write(json.dumps(record(name, i, edits), separators=(",", ":")))
                f.write("]")
        tests = queries(name, plan)
        if plan == "trigram":
            tests.pop("subsequence", None)
        case = dict(weights=weights(name, plan), samples=samples, durable=plan == "durable",
                    options=dict(engines=enabled, prepare="terms" in enabled, budget=2 << 30),
                    selection=dict(engines=selected),
                    queries=[{"text": "", "limit": 10, **q} for q in tests.values()])
        for lang, worker in WORKERS.items():
            data = run(worker, path, case)
            for label, result in zip(tests, data["results"], strict=True):
                page = result["page"]
                if selected == ["scan"] and lang == "Rust":
                    oracle[label] = page
                if not page[0] or not equal(oracle[label], page):
                    raise ValueError(f"{lang} {name}/{plan}/{label} mismatch: {page} vs {oracle[label]}")
                if not case["durable"] and set(selected or enabled) != set(result["engines"]):
                    raise ValueError(f"{name}/{plan} unexpected fallback: {result['engines']}")
                if len(result["times"]) != samples:
                    raise ValueError("missing timing samples")
            yield dict(corpus=name, size=size, plan=plan, language=lang, labels=list(tests), **data)


def summary(rows):
    yield "## Durable maintenance (ms)"
    yield ""
    yield "| Rows | Language | Commit p50 | Compaction | Reopen |"
    yield "|---:|---|---:|---:|---:|"
    for r in rows:
        if "edits" in r:
            yield (f"| {r['size']} | {r['language']} | {statistics.median(r['edits'])/1e6:.2f} "
                   f"| {r['compact']/1e6:.2f} | {r['reopen']/1e6:.2f} |")
    yield ""
    yield "## Engine matrix"
    yield ""
    yield "Each cell shows Rust / Go. All plans except durable use resident snapshots. Size counts derived bytes or durable directory bytes."
    yield ""
    yield "| Corpus | Rows | Plan | Query | p50 µs | p95 µs | Queries/s | Build ms | RSS MiB | Size B |"
    yield "|---|---:|---|---|---:|---:|---:|---:|---:|---:|"
    for rust, go in zip(rows[::2], rows[1::2], strict=True):
        assert (rust["language"], go["language"]) == ("Rust", "Go")
        for idx, label in enumerate(rust["labels"]):
            values = zip(metrics(rust, idx), metrics(go, idx), strict=True)
            cells = " | ".join(f"{a} / {b}" for a, b in values)
            yield f"| {rust['corpus']} | {rust['size']} | {rust['plan']} | {label} | {cells} |"


def metrics(row, idx):
    times = sorted(row["results"][idx]["times"])
    p95 = times[math.ceil(len(times) * .95) - 1]
    return (f"{statistics.median(times)/1000:.1f}", f"{p95/1000:.1f}",
            f"{1e9/statistics.mean(times):.1f}", f"{row['build']/1e6:.2f}",
            f"{row['rss_kib']/1024:.1f}", row["bytes"])



def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--full", action="store_true")
    args = cli.parse_args()
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "indicis",
                    "--example", "bench_matrix"], cwd=ROOT, check=True)
    subprocess.run(["go", "build", "-o", WORKERS["Go"], "./bench/matrix"], cwd=ROOT/"go",
                   env=dict(os.environ, CGO_ENABLED="0", GOWORK="off"), check=True)
    out = ROOT / "target/matrix"
    out.mkdir(exist_ok=True)
    rows = []
    with tempfile.TemporaryDirectory() as folder:
        for name, sizes in SIZES.items():
            for size in sizes if args.full else sizes[:1]:
                rows.extend(compare(name, size, 21 if args.full else 5, Path(folder)))
    (out/"results.json").write_text(json.dumps(rows, indent=2))
    (out/"summary.md").write_text("\n".join(summary(rows)) + "\n")


if __name__ == "__main__":
    main()
