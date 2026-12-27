"""Linux release probe for partition ranking and legacy metrics. No retained fixtures."""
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
            src.write(b'{"namespace":"n","id":"%08d","text":"hot","time":%d}\n' % (i, i % 10))
        src.write(b"null\n")
        size = src.tell()
        src.seek(0)
        subprocess.run([BIN, "db", "import-stream", out, tmp], stdin=src, check=True)
        request = dict(generation=1, scope="bench", workers=4, workspace=32 << 20,
                       decoded_bytes=1 << 32,
                       query=dict(text="hot", limit=2, stats="time", width=5))
        start = time.monotonic()
        with subprocess.Popen([BIN, "db", "partition-page", out], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE) as child:
            child.stdin.write(json.dumps(request).encode())
            child.stdin.close()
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
            page = json.loads(child.stdout.read())
        files = [p.stat().st_size for p in out.rglob("*") if p.is_file()]
        print(count, size, "input bytes", round(time.monotonic()-start, 3), "s",
              peak, "KiB RSS", spill, "peak scratch", written, "written",
              sum(files), "stored", len(files), "objects", flush=True)
        result = page["result"]
        assert result["total"] == result["summary"]["count"] == count
        assert result["unique"] == 1 and result["summary"]["p95"] == 9
        assert result["summary"]["sum"] == count // 10 * 45 + sum(range(count % 10))
        assert [h["id"] for h in result["hits"]] == ["00000009", "00000019"]
        print(page["stats"], flush=True)
        start = time.monotonic()
        repeat = subprocess.check_output(
            [BIN, "db", "partition-page", out], input=json.dumps(request).encode())
        assert json.loads(repeat)["result"] == result
        print("repeat", round(time.monotonic() - start, 3), "s", flush=True)


for n in sys.argv[2:] or (3999999, 4000000, 4000001):
    measure(int(n))
