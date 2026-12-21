"""Alternate release builds on separate synthetic stores from compare.py --save-store."""

import argparse
import contextlib
import json
import statistics
import subprocess
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("old_binary")
parser.add_argument("old_db")
parser.add_argument("new_binary")
parser.add_argument("new_db")
parser.add_argument("--runs", type=int, default=9)
args = parser.parse_args()
if args.runs < 1:
    parser.error("expected a positive number of runs")
builds = [(args.old_binary, args.old_db), (args.new_binary, args.new_db)]
results = {}
for op in ("query", "recent", "resident"):
    with contextlib.ExitStack() as stack:
        workers = {}
        for term in ("git", "it", "row9", "row1234", "canary", "absent", "git row"):
            data = (
                json.dumps({"text": term, "order": "recent", "limit": 10}).encode()
                + b"\n"
            )
            times = [[], []]
            reference = None
            for i in range(args.runs + 1):
                for j in (i % 2, 1 - i % 2):
                    binary, db = builds[j]
                    cmd = [binary, "db", op, db]
                    start = time.perf_counter()
                    if op == "resident":
                        if j not in workers:
                            worker = stack.enter_context(
                                subprocess.Popen(
                                    cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE
                                )
                            )
                            stack.callback(worker.stdin.close)
                            workers[j] = worker
                        worker = workers[j]
                        worker.stdin.write(data)
                        worker.stdin.flush()
                        raw = worker.stdout.readline()
                    else:
                        raw = subprocess.check_output(cmd, input=data)
                    times[j].append(1000 * (time.perf_counter() - start))
                    if reference is None:
                        reference = json.loads(raw)
                    if json.loads(raw) != reference:
                        raise RuntimeError(f"responses differ for {op} {term}")
            if op == "resident" and term == "git":
                results["first resident"] = [round(t[0], 4) for t in times]
            results[f"{op} {term}"] = [
                round(statistics.median(t[1:]), 4) for t in times
            ]
print(json.dumps(results))
