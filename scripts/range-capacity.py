"""Exercise the ranked root boundary with a disposable Linux fixture."""
import hashlib
import json
import os
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile
import time

BIN = sys.argv[1]
LIMIT = 64 << 20
DEPTH = int(sys.argv[2]) if len(sys.argv) > 2 else 14
assert 6 <= DEPTH <= 14
WIDTH = 1 << DEPTH
BASE = WIDTH - 32


def encode(value):
    return json.dumps(value, separators=(",", ":")).encode()


def digest(data):
    return hashlib.sha256(data).digest()


def run(path, action, *args, body=None, fail=False):
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as data:
        data.write(encode(body))
        data.seek(0)
        start = time.monotonic()
        with subprocess.Popen([BIN, "db", action, path, *map(str, args)],
                              stdin=data, stdout=output) as child:
            # wait4 also counts the Python heap inherited before exec.
            peak = 0
            while child.poll() is None:
                try:
                    for line in Path(f"/proc/{child.pid}/status").read_text().splitlines():
                        if line.startswith("VmHWM:"):
                            peak = max(peak, int(line.split()[1]))
                except (FileNotFoundError, ProcessLookupError):
                    break
                time.sleep(0.002)
            assert (child.wait() != 0) == fail, (action, child.returncode)
        print(action, args, round(time.monotonic() - start, 3), "s",
              peak, "KiB", flush=True)
        if not fail:
            output.seek(0)
            return json.load(output)


def fixture(path):
    # A complete routing map. Each populated leaf holds one real
    # JSON record and one raw IDIR page with a dense trigram summary.
    keys = {}
    i = 0
    while len(keys) < WIDTH:
        key = str(i)
        bits = digest(struct.pack("<Q", 1) + b"n" + key.encode())
        keys[int.from_bytes(bits[:2], "little") % WIDTH] = key
        i += 1
    rng = random.Random(169)
    text = "needle " + "".join(chr(rng.randrange(33, 127)) for _ in range(8192))
    mask = [0] * 256
    for a, b, c in zip(text.encode(), text.encode()[1:], text.encode()[2:]):
        bit = ((a * 257 + b) * 257 + c) % 16384
        mask[bit // 64] |= 1 << (bit % 64)
    directory = {}
    summaries = {}
    root = dict(version=3, generation=1, weights={}, compression=0,
                splits=list(range(BASE)), directory=directory, summaries=summaries)
    size = 32 + len(encode(root))
    for i in range(WIDTH):
        row = dict(namespace="n", id=keys[i], text=text)
        payload = encode([row])
        block = digest(payload)
        page = b"IDIR\x01" + struct.pack("<I32sIB256Q", 1, block, 1, 0, *mask)
        name = "dir-" + digest(page).hex()
        entry = dict(name=name, count=1, rows=1, compressed=False, all_binary=False)
        slot = str(BASE + i)
        size += len(encode({slot: entry})) + len(encode({slot: mask})) - (2 if i else 4)
        if size >= LIMIT or i == WIDTH - 4:
            break
        (path / name).write_bytes(page)
        (path / ("block-" + block.hex())).write_bytes(payload)
        directory[slot] = entry
        summaries[slot] = mask
    assert len(directory) + 4 <= WIDTH
    raw = encode(root)
    print(len(directory), "rows,", len(raw) + 32, "unpadded bytes", flush=True)
    # Legal trailing JSON whitespace isolates the exact object limit.
    for delta in ((-1, 1, 0) if DEPTH == 14 else (0,)):
        data = raw.ljust(LIMIT - 32 + delta) if DEPTH == 14 else raw
        (path / "commit-1").write_bytes(digest(data) + data)
        if delta == 1:
            run(path, "commit-ranges", 1, body={}, fail=True)
            assert not (path / "commit-2").exists()
        elif delta == -1:
            run(path, "verify-snapshot", 1)
    if DEPTH == 14:
        assert len(raw) + 32 + 4 * len(encode(mask)) > LIMIT
    return len(directory), [dict(namespace="n", id=keys[j], text=text)
                             for j in range(len(directory), len(directory) + 4)]


def measure(path):
    count, additions = fixture(path)
    assert run(path, "commit-ranges", 1, body={}) == 2
    assert run(path, "commit-ranges", 2, body={"records": additions}) == 3
    report = run(path, "describe-snapshot", 3, "capacity")
    print(report, flush=True)
    assert report["root_bytes"] < 4096
    if DEPTH == 14:
        assert report["stored_bytes"] > LIMIT
    assert run(path, "verify")["live"] == count + len(additions)
    before = set(os.listdir(path))
    edit = {"records": [dict(additions[0], text="replacement")]}
    assert run(path, "commit-ranges", 3, body=edit) == 4
    added = set(os.listdir(path)) - before
    print("edit", len(encode(edit)), "bytes,", len(added), "files,",
          sum((path / name).stat().st_size for name in added), "stored bytes", flush=True)
    assert len(added) == DEPTH - 1
    for _ in range(2):
        result = run(path, "partition-page", body=dict(generation=4, workers=4,
                     scope="example", decoded_bytes=LIMIT, workspace=LIMIT,
                     query=dict(text="replacement", limit=1)))
        assert result["result"]["total"] == 1
        assert result["result"]["hits"][0]["id"] == additions[0]["id"]
        print(result["stats"], flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        measure(Path(folder))
