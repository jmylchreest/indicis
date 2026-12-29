"""Independent wire vectors for the Indicis CLI. Uses only Python 3.9+."""
import gzip
import hashlib
import json
import os
from pathlib import Path
from struct import pack, unpack_from
import subprocess
import sys
import tempfile
import zlib


def u32(n):
    return pack("<I", n)


def blob(data):
    return u32(len(data)) + data


def crc(data):
    return u32(zlib.crc32(data))


def frame(tag, data):
    encoder = zlib.compressobj(wbits=-15)
    body = encoder.compress(data) + encoder.flush()
    head = bytes([tag]) + u32(len(data)) + u32(len(body))
    return head + crc(head + body) + body


def frames(data):
    while data:
        tag, size, length, checksum = unpack_from("<BIII", data)
        body = data[13:13 + length]
        assert len(body) == length and zlib.crc32(data[:9] + body) == checksum
        raw = zlib.decompress(body, -15)
        assert len(raw) == size
        yield tag, raw, 13 + length
        data = data[13 + length:]


def run(*args, value=None, reject=False):
    result = subprocess.run([sys.argv[1], *args], input=json.dumps(value).encode(),
                            capture_output=True, env=dict(os.environ, INDICIS_OPTIONS='{"compression":0}'))
    if reject:
        assert result.returncode != 0
        return
    result.check_returncode()
    return json.loads(result.stdout)


row = dict(namespace="a", id="1", text="abcd", time=-2)
ns, key, text = map(blob, (b"a", b"1", b"abcd"))
time = pack("<q", -2)
grams = b"abcbcd"
mask = bytearray(2048)
index = 10000 + (((97 * 11 + 98) * 11 + 99) * 11 + 100) % 6384
mask[index // 8] |= 1 << (index % 8)
header = b"INDP" + u32(4) + time + crc(time)
attrs = time + ns + key + blob(b"")
pair = frame(5, text) + frame(6, attrs)
base = header + frame(0, grams) + frame(4, u32(1)) + frame(8, mask + u32(1) + u32(len(pair))) + pair
delta = [(0, grams), (1, u32(1) + ns + u32(1) + text),
         (2, u32(1) + u32(0) + time + u32(0) * 2 + key + blob(b"")),
         (3, b"".join(g + u32(1) + blob(b"") for g in (b"abc", b"bcd")))]
terms = pack("<IHH", 0, 1, 0)
page = b"IRB5" + u32(1) + ns + key + text + time + u32(0) * 2 + blob(terms) + u32(0) * 4


def timeline(root):
    run("init", root, value={"records": [row]})
    run("append", root, value={"records": [row]})
    path = root / "manifest-2"
    data = path.read_bytes()
    assert data[:5] == b"INDM\x01" and crc(data[:-4]) == data[-4:]
    manifest = json.loads(data[5:-4])
    assert manifest["generation"] == 2 and manifest["paged"]
    first, second = (root / name for name in manifest["files"])
    data = first.read_bytes()
    assert data.startswith(header)
    blocks = list(frames(data[len(header):]))
    span = blocks[3][2] + blocks[4][2]
    assert [(tag, raw) for tag, raw, _ in blocks] == [
        (0, grams), (4, u32(1)), (8, mask + u32(1) + u32(span)), (5, text), (6, attrs)]
    data = second.read_bytes()
    assert data[:8] == b"INDS" + u32(1)
    assert [(tag, raw) for tag, raw, _ in frames(data[8:])] == delta
    first.write_bytes(base)
    second.write_bytes(b"INDS" + u32(1) + b"".join(frame(*item) for item in delta))
    assert run("check", root)["live"] == 1
    first.write_bytes(base[:16] + bytes(4) + base[20:])
    run("check", root, reject=True)


def ranked(root):
    spec = (Path(__file__).resolve().parents[1] / "SPEC.md").read_text(encoding="utf-8")
    assert page.hex() in spec and hashlib.sha256(page).hexdigest() in spec
    run("db", "create", root, value={"version": 1, "records": [row]})
    path = root / "commit-1"
    data = path.read_bytes()
    assert hashlib.sha256(data[32:]).digest() == data[:32]
    manifest = json.loads(data[32:])
    block, = manifest["blocks"]["28"]
    assert block["name"] == "block-" + hashlib.sha256(page).hexdigest()
    assert (root / block["name"]).read_bytes() == page
    bits = [0] * 256
    for a, b, c in (b"abc", b"bcd"):
        bit = ((a * 257 + b) * 257 + c) % 16384
        bits[bit // 64] |= 1 << (bit % 64)
    assert block["grams"] == bits
    packed = gzip.compress(page, mtime=0)
    name = "block-" + hashlib.sha256(packed).hexdigest()
    (root / name).write_bytes(packed)
    block.update(name=name, compressed=True, codec=1)
    manifest["compression"] = 1
    encoded = json.dumps(manifest).encode()
    path.write_bytes(hashlib.sha256(encoded).digest() + encoded)
    assert run("db", "verify", root)["live"] == 1
    path.write_bytes(bytes(32) + encoded)
    run("db", "verify", root, reject=True)


def bitmaps(root):
    # One bucket, two 64-row groups. Only the last row contains xyz.
    ids = []
    for i in range(10000):
        key_bytes = str(i).encode()
        if hashlib.sha256(pack("<Q", 1) + b"a" + key_bytes).digest()[0] & 31 == 0:
            ids.append(key_bytes)
            if len(ids) == 65:
                break
    assert len(ids) == 65
    records = [dict(row, id=k.decode(), time=65-i, text="abcd" if i < 64 else "xyz")
               for i, k in enumerate(ids)]
    run("db", "create", root, value={"version": 1, "records": records})
    manifest = json.loads((root / "commit-1").read_bytes()[32:])
    block, = manifest["blocks"]["0"]
    postings = sorted(( ((a * 257 + b) * 257 + c) % 16384, bits)
                      for (a, b, c), bits in [(b"abc", 1), (b"bcd", 1), (b"xyz", 2)])
    keys = sorted(int.from_bytes(b"\x01" + b"abcd"[i:j], "big")
                  for i in range(4) for j in range(i + 1, 5))
    fragments = b"".join(pack("<QQQ", k, (1 << 64) - 1, 0) for k in keys)
    dictionary = pack("<IHH", 0, 64, 0) + pack("<H", 1) * 63 + pack("<IHH", 0, 1, 1)
    expected = (b"IRB5" + u32(65) + ns * 65 + b"".join(map(blob, ids)) +
                text * 64 + blob(b"xyz") + b"".join(pack("<q", n) for n in range(65, 0, -1)) +
                u32(3) + b"".join(pack("<HQ", *v) for v in postings) +
                blob(fragments) + blob(dictionary) +
                u32(0) * (3 + 65))
    assert (root / block["name"]).read_bytes() == expected


def compact(root):
    # Independent IRB7 vector. Single bucket, constant namespace and text,
    # fixed-width IDs, a dictionary, a sparse present-empty field and runs.
    ids = []
    for i in range(10000):
        key_bytes = f"{i:08}".encode()
        if hashlib.sha256(pack("<Q", 1) + b"a" + key_bytes).digest()[0] & 31 == 0:
            ids.append(key_bytes)
            if len(ids) == 8:
                break
    run("db", "create", root, value={"version": 1, "records": []})
    (root / "string-columns-v1").write_bytes(b"\x01")
    labels = [b"function", b"variable"]
    records = []
    for i, key_bytes in enumerate(ids):
        fields = dict(kind=labels[i % 2].decode(), path="abc" if i < 4 else "def")
        if i % 2 == 0:
            fields["optional"] = ""
        records.append(dict(row, id=key_bytes.decode(), time=8-i, text="", fields=fields))
    run("db", "commit", root, "1", value={"records": records})
    manifest = json.loads((root / "commit-2").read_bytes()[32:])
    block, = manifest["blocks"]["0"]
    expanded = 8 * (12 + 1 + 8 + 8 + 4 + 8 + 8 + 4 + 3) + 4 * (8 + 8)
    expected = (b"IRB7" + u32(8) + u32(expanded) +
                b"\x02\x01a\x01\x08" + b"".join(ids) + b"\x02\x00" +
                b"".join(pack("<q", n) for n in range(8, 0, -1)) + u32(0) * 3 +
                u32(3) + blob(b"kind") + u32(8) +
                b"\x04\x02\x08function\x08variable" + b"\x00\x01" * 4 +
                blob(b"optional") + u32(4) + b"\x01\x55\x02\x00" +
                blob(b"path") + u32(8) + b"\x03\x04\x03abc\x04\x03def" +
                u32(0) * (2 + 8 + 1))
    assert (root / block["name"]).read_bytes() == expected
    assert run("db", "verify", root)["live"] == 8


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Assertions must be enabled")
    with tempfile.TemporaryDirectory() as directory:
        timeline(Path(directory) / "timeline")
        ranked(Path(directory) / "ranked")
        bitmaps(Path(directory) / "bitmaps")
        compact(Path(directory) / "compact")
    print("Timeline and ranked vectors passed")
