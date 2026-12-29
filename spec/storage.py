"""Independently decode a Rust pack, secondary file and coalesced edit log."""
from hashlib import sha256
import json
from pathlib import Path
from struct import pack, unpack_from
import subprocess
import sys
from tempfile import TemporaryDirectory


def digest(data):
    return sha256(data).digest()


def check(root):
    store = root / "db"
    commit = (store / "commit-1").read_bytes()
    data = (root / "data.pack").read_bytes()
    start, magic = unpack_from("<Q8s", data, len(data) - 16)
    assert magic == b"IPACK001" and 0 < start < len(data) - 16
    assert (len(data) - 16 - start) % 80 == 0
    names = {digest(p.name.encode()): p for p in store.iterdir() if p.is_file()}
    last = b""
    intervals = []
    for offset in range(start, len(data) - 16, 80):
        key, pos, size, checksum = unpack_from("<32sQQ32s", data, offset)
        assert last < key and pos + size <= start and size <= 64 << 20
        last = key
        payload = data[pos:pos + size]
        assert digest(payload) == checksum and payload == names[key].read_bytes()
        intervals.append((pos, pos + size))
    cursor = 0
    for begin, end in sorted(intervals):
        assert begin == cursor
        cursor = end
    assert cursor == start and commit in data[:start]
    fields = b'{"keyword":"text","numeric":"line"}'
    entries = (root / "field").read_bytes()
    term = digest(bytes(8) + b"abcd")[:8]
    leaf = digest(pack("<Q", 1) + b"a1")[0] & 31
    assert entries == term + pack("<qQI", -2, leaf, 0)
    assert digest(b"ISEC001" + digest(commit) + fields + entries).hex() == (
        root / "digest").read_text()
    key = digest(pack("<Q", 1) + b"a1")[:8]
    assert (root / "keys").read_bytes() == key + pack("<qQI", 0, leaf, 0)
    cover = (root / "cover").read_bytes()
    payload = b'["abcd",-2,"a","1"]{}'
    assert cover == payload + pack("<QQQQ8s", 0, len(payload) - 2, len(payload),
                                   len(payload), b"ICOV0001")
    fields = b'{"label":"text","number":"line","select":[]}'
    assert digest(b"ICOV0001" + digest(commit) + fields + cover).hex() == (
        root / "cover.sha").read_text()
    wal = root / "wal"
    header = (wal / "pending-edits-v1").read_bytes()
    assert header[:8] == b"IWAL0001" and len(header) == 144
    assert header[8:40] == digest(header[40:])
    assert header[40:72] == digest((wal / "commit-1").read_bytes())
    total = 0
    for i, text in enumerate(["first", "latest"]):
        key = header[80 + i * 32:112 + i * 32]
        batch = (wal / ("wal-" + key.hex())).read_bytes()
        assert digest(batch) == key
        assert json.loads(batch)["records"][0]["text"] == text
        total += len(batch)
    assert header[72:80] == pack("<Q", total)
    log = (store / "pending-edits-v1").read_bytes()
    assert digest(log[32:]) == log[:32]
    base, changes = json.loads(log[32:])
    assert bytes(base) == digest(commit) and changes["delete"] == []
    row, = changes["records"]
    assert (row["namespace"], row["id"], row["text"]) == ("a", "1", "latest")


if __name__ == "__main__":
    with TemporaryDirectory() as directory:
        fixture = Path(directory) / "vector"
        subprocess.run([sys.argv[1], fixture], check=True)
        check(fixture)
        print("Storage vectors passed")
