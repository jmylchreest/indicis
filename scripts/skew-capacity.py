"""Linux release benchmark. Compare clustered and unique payloads by executable."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def run(executable, source, count, skew):
    with tempfile.TemporaryDirectory() as tmp:
        db = Path(tmp) / "db"
        start = time.monotonic()
        source.seek(0)
        child = subprocess.Popen([executable, "db", "import", db], stdin=source,
                                 stdout=subprocess.PIPE)
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
        assert child.returncode == 0 and int(child.stdout.read()) == 1
        duration = time.monotonic()-start
        size = sum(f.stat().st_size for f in db.iterdir() if f.is_file())
        timings = []
        for _ in range(2):
            start = time.monotonic()
            page = json.loads(subprocess.check_output(
                [executable, "db", "query-paged", db, "67108864"],
                input=b'{"text":"history","limit":2}\n'))
            timings.append(round((time.monotonic()-start)*1000, 2))
            assert page["total"] == count and page["unique"] == (1 if skew else count)
            assert [hit["id"] for hit in page["hits"]] == ["00000000", "00000001"]
        print(Path(executable).name, count, "hot" if skew else "unique",
              round(duration, 3), "s", round(usage.ru_utime,3), "user-s", usage.ru_maxrss, "KiB", size,
              "bytes", timings, "ms", flush=True)


for n in (20000, 150000):
    for hot in (True, False):
        with tempfile.NamedTemporaryFile() as f:
            f.write(b'{"version":1,"weights":{},"queries":[],"records":[')
            for i in range(n):
                if i:
                    f.write(b',')
                f.write(json.dumps(dict(namespace="n", id=f"{i:08}",
                    text="shared history command and arguments " * 3 +
                         ("same" if hot else str(i)))).encode())
            f.write(b']}')
            f.flush()
            for exe in sys.argv[1:]:
                run(exe, f, n, hot)
