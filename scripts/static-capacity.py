"""Linux release probe for paged static publication. No retained fixtures."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

BIN = sys.argv[1]


def document(index, text):
    return dict(id=str(index), title="", url="/", body=text)


def rows(size):
    # Simultaneously approach four million tokens and four million padded
    # trigram positions in the distinct vocabulary. "hot" accounts for three.
    for i in range(20):
        words = [f"term{j:016d}" for j in range(i*10000, (i+1)*10000)]
        if i == 19:
            words[-1] = words[-1][:17+size]
        yield document(i, " ".join(words))
    for i in range(20):
        yield document(20+i, "hot " * (190000 + (size if i == 19 else 0)))


def padded(size):
    # Match the original source accounting (URL, ID, body and 128 per row).
    for i in range(64):
        yield document(i, " " * ((1 << 20) - 129 - len(str(i)) + (size if i == 63 else 0)))


def measure(label, docs):
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as src:
        out = Path(tmp) / "index"
        for doc in docs:
            src.write(json.dumps(doc).encode() + b"\n")
        src.seek(0)
        start = time.monotonic()
        with subprocess.Popen([BIN, "publish", out, "--paged"], stdin=src) as child:
            peak = written = spill = 0
            proc = Path(f"/proc/{child.pid}")
            while child.poll() is None:
                try:
                    for line in (proc / "status").read_text().splitlines():
                        if line.startswith("VmHWM:"):
                            peak = max(peak, int(line.split()[1]))
                    for line in (proc / "io").read_text().splitlines():
                        if line.startswith("wchar:"):
                            written = max(written, int(line.split()[1]))
                    scratch = [f for f in (proc / "fd").iterdir()
                               if f.name != "0" and str(f.readlink()).endswith(" (deleted)")]
                    spill = max(spill, sum(f.stat().st_size for f in scratch))
                except (FileNotFoundError, ProcessLookupError):
                    pass
                time.sleep(.01)
            assert child.wait() == 0
        files = [p.stat().st_size for p in out.rglob("*") if p.is_file()]
        print(label, round(time.monotonic()-start, 3), "s", peak, "KiB RSS",
              spill, "peak scratch", written, "written", sum(files), "stored",
              len(files), "objects", (out/"manifest.json").stat().st_size, "root", flush=True)
        assert max(files) <= 16 << 20
        if label.startswith("bytes"):
            return
        for _ in range(2):
            start = time.monotonic()
            hits = json.loads(subprocess.check_output([BIN, "colophon", out],
                              input=b'{"text":"hot","limit":3}'))
            assert len(hits) == 3
            print(round((time.monotonic()-start)*1000, 2), "ms", flush=True)


for delta in [-1, 0, 1]:
    measure(f"bytes {delta}", padded(delta))
    measure(f"terms {delta}", rows(delta))
measure("hot list", (document(f"{i:090d}", "hot") for i in range(180000)))
