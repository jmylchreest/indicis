"""Measure one Linux update_probe process, optionally with competing file syncs."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
import sys
import tempfile
from threading import Event


def compete(done):
    with tempfile.TemporaryFile() as f:
        while not done.wait(0.02):
            f.seek(0)
            f.write(os.urandom(4096))
            f.flush()
            os.fsync(f.fileno())


def measure(args):
    done = Event()
    with ThreadPoolExecutor(max_workers=1) as pool:
        load = pool.submit(compete, done) if args.load else None
        try:
            pid = os.posix_spawn(args.binary, [args.binary, args.mode], os.environ)
            # A shell exec can carry earlier children's peak RSS into this
            # process. Only account for the probe we just launched.
            _, status, usage = os.wait4(pid, 0)
        finally:
            done.set()
        if load:
            load.result()
    if status:
        raise SystemExit(f"update_probe exited with {os.waitstatus_to_exitcode(status)}")
    print("probe peak RSS KiB", usage.ru_maxrss)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("mode", choices=["construction", "workers", "packing", "inline", "inline-large", "adaptive", "adaptive-large", "mixed", "paced"])
    parser.add_argument("--load", action="store_true")
    if sys.platform != "linux":
        parser.error("this benchmark reports Linux wait4 memory units")
    measure(parser.parse_args())
