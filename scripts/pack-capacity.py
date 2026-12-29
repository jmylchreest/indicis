"""Build, reopen, and exhaustively check disjoint on-disk snapshot packs."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import statistics
import subprocess
from time import monotonic


def run(binary, directory, shards, rows, workers, unique):
    def execute(index):
        start = index * rows
        path = directory / f"{index}.pack"
        output = subprocess.check_output(
            [binary, action, path, str(start), str(rows)] + (["unique"] if unique else []),
            text=True,
        ).split()
        if output[:3] != [action, str(start), str(rows)]:
            raise RuntimeError(f"unexpected shard reply {output}")
        return list(map(int, output[3:]))

    for action in ("build", "check", "audit"):
        begin = monotonic()
        with ThreadPoolExecutor(max_workers=workers) as pool:
            results = list(pool.map(execute, range(shards)))
        print(action, shards * rows, "rows", round(monotonic() - begin, 3),
              "seconds", flush=True)
        if action == "build":
            print(sum(r.pop() for r in results), "packed bytes")
        for times in zip(*results, strict=True):
            print("ms p50", statistics.median(times), "p95",
                  sorted(times)[(95 * shards - 1) // 100], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("directory", type=Path, help="new directory for retained packs")
    parser.add_argument("--shards", type=int, default=100)
    parser.add_argument("--rows", type=int, default=1_000_000)
    parser.add_argument("--workers", type=int, default=6)
    parser.add_argument("--unique", action="store_true")
    args = parser.parse_args()
    if min(args.shards, args.rows, args.workers) < 1:
        parser.error("positive counts required")
    args.directory.mkdir(mode=0o700)
    run(args.binary.resolve(), args.directory, args.shards, args.rows, args.workers, args.unique)
