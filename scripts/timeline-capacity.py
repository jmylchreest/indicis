"""Exercise automatic layer packing and deep federation with few descriptors."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def run(command, *paths, **body):
    return json.loads(subprocess.check_output(
        [sys.argv[1], command, *paths], input=json.dumps(body).encode()))


def record(i, n):
    return dict(namespace=f"s{i:03}", id=f"{n:02}", text=f"item {39*i+n}")


with tempfile.TemporaryDirectory() as root:
    stores = [Path(root)/str(i) for i in range(257)]
    for i, store in enumerate(stores):
        assert run("init", store, records=[record(i, j) for j in range(40)]) == 1
    start = time.monotonic()
    for i in range(260):
        assert run("append", stores[0], records=[record(0, 0)],
                   delete=[dict(namespace="s000", id="01")]) == i+2
    print("260 appends ms", round((time.monotonic()-start)*1000, 2))
    status = run("check", stores[0])
    assert status["live"] == 39 and status["segments"] < 10
    print(status)
    for offset, expected in [(0, ("s000", "00")), (10000, ("s256", "17"))]:
        start = time.monotonic()
        hits = run("recent-many", *stores, text="item", order="recent",
                   distinct=True, offset=offset, limit=1)
        assert hits == [dict(namespace=expected[0], id=expected[1])], hits
        print("257 partitions offset", offset, "ms", round((time.monotonic()-start)*1000, 2))
