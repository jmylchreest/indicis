"""Compare sorted cover encodings in separate Linux processes, outside the engine.

Both inputs start after sorting. The candidate specialises in four required
strings. Neither encoding produced here should be attached to a collection.
"""
import argparse
import bisect
import hashlib
import json
import mmap
import os
import random
import resource
import struct
import tempfile
import time
from functools import lru_cache

ROWS = 65536
PAGE = 128
OFFSET = struct.Struct("<Q")
ENTRY = struct.Struct("<QQQ")
NAMES = ("path", "kind", "lang", "context")


def row(i, unique):
    group = i if unique else i // 2048
    label = f"src/library/{group:08}/index.rs"
    key = (label, (i % 2048) // 3 - 100, "symbols", f"{i:08}")
    return key, dict(zip(NAMES, (label, "reference", "rust", f"δ/{group:08}")))


def encode(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode()


def integer(n):
    data = bytearray()
    while n >= 128:
        data.append((n & 127) | 128)
        n >>= 7
    data.append(n)
    return data


def compact(rows):
    strings = {}
    keys, values = bytearray(), bytearray()

    def token(text):
        return integer(strings.setdefault(text, len(strings)))

    last = 0
    for (label, order, ns, ident), fields in rows:
        delta = order - last
        last = order
        keys.extend(token(label) + integer(2 * delta if delta >= 0 else -2 * delta - 1))
        keys.extend(token(ns) + token(ident))
        for field in NAMES:
            values.extend(token(fields[field]))
    table = integer(len(strings))
    for text in strings:
        data = text.encode()
        table.extend(integer(len(data)))
        table.extend(data)
    return table, keys, values


def expand(data):
    pos = 0

    def number():
        nonlocal pos
        n = 0
        for shift in range(0, 70, 7):
            v = data[pos]
            pos += 1
            n |= (v & 127) << shift
            if v < 128:
                return n
        raise ValueError("oversized integer")

    table = []
    for _ in range(number()):
        size = number()
        table.append(data[pos:pos + size].decode())
        pos += size
    keys = []
    order = 0
    for _ in range(PAGE):
        label = table[number()]
        d = number()
        order += (d >> 1) ^ -(d & 1)
        keys.append((label, order, table[number()], table[number()]))
    result = [(key, {name: table[number()] for name in NAMES}) for key in keys]
    if pos != len(data):
        raise ValueError("unexpected page length")
    return result


def build(file, unique, packed, anchored):
    anchors = []
    index = bytearray()
    table = keys = values = 0
    step = PAGE if packed else 1
    for i in range(0, ROWS, step):
        start = file.tell()
        if packed:
            t, k, v = compact(row(j, unique) for j in range(i, i + PAGE))
            index.extend(OFFSET.pack(start))
            if anchored:
                anchors.append(row(i, unique)[0])
            table += len(t)
            file.write(t)
        else:
            key, fields = row(i, unique)
            k, v = encode(key), encode(fields)
            index.extend(ENTRY.pack(start, start + len(k), start + len(k) + len(v)))
        file.write(k)
        file.write(v)
        keys += len(k)
        values += len(v)
    base = file.tell()
    if anchored:
        index.extend(OFFSET.pack(base))
        index.extend(encode(anchors))
    file.write(index)
    file.write(OFFSET.pack(base))
    file.write(b"PROBE002" if packed else b"ICOV0001")
    file.flush()
    os.fsync(file.fileno())
    return base, (table, keys, values, len(index) + 16)


def verify(data, digest):
    if hashlib.sha256(data).digest() != digest:
        raise ValueError("changed cover")


def probe(file, unique, packed, anchored):
    start = time.perf_counter()
    base, split = build(file, unique, packed, anchored)
    with mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_COPY) as data:
        digest = hashlib.sha256(data).digest()
        built = time.perf_counter() - start
        assert sum(split) == len(data)
        verify(data, digest)

        if anchored:
            begin = base + 8 * (ROWS // PAGE + 1)
            anchors = [tuple(key) for key in json.loads(data[begin:-16])]

        @lru_cache(maxsize=1)
        def page(n):
            a, b = struct.unpack_from("<QQ", data, base + 8 * n)
            return expand(data[a:b])

        def read(i, key_only=False):
            if packed:
                item = page(i // PAGE)[i % PAGE]
                return item[0] if key_only else item
            a, b, c = ENTRY.unpack_from(data, base + i * ENTRY.size)
            key = tuple(json.loads(data[a:b]))
            return key if key_only else (key, json.loads(data[b:c]))

        rng = random.Random(854)
        targets = [row(rng.randrange(ROWS), unique) for _ in range(256)]
        start = time.perf_counter()
        for expected in targets:
            lo, hi = 0, ROWS
            if anchored:
                lo = (bisect.bisect_right(anchors, expected[0]) - 1) * PAGE
                hi = lo + PAGE
            while lo < hi:
                mid = (lo + hi) // 2
                if read(mid, True) < expected[0]:
                    lo = mid + 1
                else:
                    hi = mid
            assert read(lo) == expected
        seeks = time.perf_counter() - start
        start = time.perf_counter()
        listing = [read(i) for i in range(7799)]
        elapsed = time.perf_counter() - start
        assert listing == [row(i, unique) for i in range(7799)]
        del listing
        # Deliberately cross both page and equal-order boundaries.
        for cursor in range(0, ROWS, 97):
            for i in range(cursor, min(cursor + 97, ROWS)):
                assert read(i) == row(i, unique)
        for pos in (0, base, len(data) - 1):
            data[pos] ^= 1
            try:
                verify(data, digest)
            except ValueError:
                data[pos] ^= 1
            else:
                raise AssertionError("accepted corruption")
        print(unique, packed, anchored, len(data), split, f"{built:.3f}s",
              f"{1000*seeks/len(targets):.3f}ms/seek", f"{elapsed*1000:.2f}ms/list",
              resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, "KiB peak")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--unique", action="store_true")
    parser.add_argument("--compact", action="store_true")
    parser.add_argument("--anchors", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryFile() as output:
        probe(output, args.unique, args.compact or args.anchors, args.anchors)
