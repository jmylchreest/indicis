"""Run the v4 burst matrix on Linux and emit one JSON object per process."""
import argparse
import json
import os
import subprocess


def sample(binary, kind, count, batch, order):
    with subprocess.Popen([binary, kind, str(count), str(batch), order],
                          stdout=subprocess.PIPE) as child:
        data = child.stdout.read()
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, child.args)
    result = json.loads(data)
    result["rss_kib"] = usage.ru_maxrss
    result["binary"] = binary
    print(json.dumps(result), flush=True)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", nargs="?", default="target/release/examples/burst_probe")
parser.add_argument("--groups", type=int, action="append", choices=(1000, 10000))
parser.add_argument("--kind", action="append",
                    choices=("mixed", "stable", "churn", "delete", "skew"))
parser.add_argument("--batch", type=int, action="append", choices=(512, 4096))
args = parser.parse_args()
for groups in args.groups or (1000, 10000):
    for workload in args.kind or ("mixed", "stable", "churn", "delete", "skew"):
        for size in args.batch or (512, 4096):
            for ordering in ("input", "prefix"):
                if ordering == "prefix" and size >= groups:
                    continue
                sample(args.binary, workload, groups, size, ordering)
