"""Compare the same two builds on one host. Keep raw samples for investigation."""

import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "target/comparison"
UNITS = {"ns": 1, "µs": 1000, "ms": 1000000, "s": 1000000000}


def parse(text):
    data = {}
    group = None
    for line in text.splitlines():
        go = re.match(r"Benchmark(\S+?)(?:-\d+)?\s+\d+\s+([\d.]+) ns/op", line)
        if go:
            name = "Go/" + go[1]
            data[name] = float(go[2])
            allocs = re.search(r"(\d+) allocs/op", line)
            if allocs:
                data[name + "/allocs"] = int(allocs[1])
            continue
        if "─ " not in line:
            continue
        cells = line.split("─ ", 1)[1].split("│")
        if len(cells) < 3:
            continue
        if not cells[2].strip():
            group = cells[0].strip()
            continue
        median, unit = cells[2].split()
        case = cells[0].rsplit(None, 2)[0]
        data[f"Rust/{group}/{case}"] = float(median) * UNITS[unit]
    for prefix in ("Go/Candidates/1000000/", "Rust/1000000/", "Rust/publication/",
                   "Go/PublicationPurego/"):
        if not any(key.startswith(prefix) for key in data):
            raise ValueError(f"missing benchmark family {prefix}")
    return data


def report(old, new):
    rows = ["| Benchmark | Base | Head | Change |", "|---|---:|---:|---:|"]
    for key in sorted(old.keys() | new.keys()):
        a, b = old.get(key), new.get(key)
        delta = "—"
        if a and b is not None:
            change = 100 * (b / a - 1)
            delta = f"{change:+.1f}%"
            if change >= 10:
                delta += " ⚠"
        elif a == 0 and b:
            delta = "⚠"
        unit = "allocs/op" if key.endswith("/allocs") else "ns/op"
        left, right = ("—" if v is None else f"{v:,.1f}" for v in (a, b))
        rows.append(f"| `{key}` ({unit}) | {left} | {right} | {delta} |")
    return "\n".join(rows)


def run(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def measure(path, runner):
    rust = ["cargo", "bench", "--locked", "-p", "indicis", "--bench", "candidates",
            "--bench", "publication"]
    if (path / "crates/indicis/benches/resident.rs").exists():
        rust.extend(["--bench", "resident"])
    return run(*rust, cwd=path) + "\n" + run(
        "go", "test", "-run", "^$", "-bench",
        "^BenchmarkCandidates$|^BenchmarkResidentPlans$/^weighted$|^BenchmarkPublicationPurego$",
        "-exec", runner, "-benchmem", "-benchtime=250ms", "-count=1", "-p", "1", ".", "./search",
        cwd=path / "go",
    )


def main():
    os.environ.update(CGO_ENABLED="0", GOWORK="off", CARGO_TERM_COLOR="never")
    # Pin benchmark executables only. Keep both compilers parallel.
    cpu = min(os.sched_getaffinity(0))
    runner = f"taskset -c {cpu}"
    target = run("rustc", "--print", "host-tuple").upper().replace("-", "_")
    os.environ[f"CARGO_TARGET_{target}_RUNNER"] = runner
    tags = run("git", "tag", "--merged", "HEAD^", "--sort=-version:refname").splitlines()
    base = next(tag for tag in tags if re.fullmatch(r"v\d+\.\d+\.\d+", tag))
    OUTPUT.mkdir(parents=True, exist_ok=True)
    meta = {"base": base, "base_sha": run("git", "rev-parse", base + "^{}"),
            "head": run("git", "rev-parse", "HEAD"), "cpu": run("lscpu"),
            "rust": run("rustc", "-Vv"), "go": run("go", "version")}
    meta["logical_cpu"] = cpu
    meta["dirty"] = bool(run("git", "status", "--porcelain"))
    samples = {"base": [], "head": []}
    with tempfile.TemporaryDirectory() as directory:
        baseline = Path(directory)
        archive = baseline / "base.tar"
        run("git", "archive", "-o", archive, base)
        run("tar", "-xf", archive, cwd=baseline)
        for side in ("base", "head", "head", "base", "base", "head"):
            text = measure(baseline if side == "base" else ROOT, runner)
            (OUTPUT / f"{side}-{len(samples[side])}.txt").write_text(text)
            samples[side].append(parse(text))
    medians = {}
    for side, runs in samples.items():
        if any(r.keys() != runs[0].keys() for r in runs):
            raise ValueError(f"inconsistent cases on {side}")
        medians[side] = {k: statistics.median(r[k] for r in runs) for k in runs[0]}
    (OUTPUT / "results.json").write_text(json.dumps(
        dict(metadata=meta, samples=samples, medians=medians), indent=2))
    suffix = " (working tree)" if meta["dirty"] else ""
    (OUTPUT / "summary.md").write_text(
        f"## {base} vs {meta['head'][:12]}{suffix}\n\n"
        "Median of three runs per revision on one runner. ⚠ flags increases of 10% "
        "or more for review. A dash indicates unavailable data.\n\n"
        + report(medians["base"], medians["head"]) + "\n")


if __name__ == "__main__":
    main()
