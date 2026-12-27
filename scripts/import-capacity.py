"""Linux release probe for streamed ranked imports. No retained fixtures."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

BIN = sys.argv[1]


def measure(count):
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as src:
        out = Path(tmp) / "index"
        src.write(b"{}\n")
        for i in range(count):
            src.write(b'{"namespace":"n","id":"%d","text":"hot %s"}\n' % (i, b'x' * 132))
        src.write(b"null\n")
        size = src.tell()
        src.seek(0)
        start = time.monotonic()
        with subprocess.Popen([BIN, "db", "import-stream", out, tmp], stdin=src) as child:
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
        print(count, size, "input bytes", round(time.monotonic()-start, 3), "s",
              peak, "KiB RSS", spill, "peak scratch", written, "written",
              sum(files), "stored", len(files), "objects", flush=True)
        with subprocess.Popen([BIN, "db", "query-paged", out, "67108864"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as reader:
            for label in ("cold", "warm"):
                start = time.monotonic()
                reader.stdin.write(b'{"text":"hot","limit":1}\n')
                reader.stdin.flush()
                result = json.loads(reader.stdout.readline())
                assert result["total"] == count, result
                print(label, time.monotonic()-start, result, flush=True)
            reader.stdin.close()
            assert reader.wait() == 0


for n in sys.argv[2:] or (3999999, 4000000, 4000001):
    measure(int(n))
