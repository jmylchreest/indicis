"""Collect Linux gperftools CPU stacks on a private synthetic 1M comparison store."""

import argparse
import collections
import json
import os
import re
import signal
import struct
import subprocess
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("store", type=Path)
parser.add_argument("--binary", type=Path, default=Path("target/release/indicis"))
parser.add_argument("--output", type=Path, default=Path("cpu.html"))
parser.add_argument("--library", type=Path, default=Path("/usr/lib/libprofiler.so"))
args = parser.parse_args()
binary = args.binary.resolve(strict=True)
library = args.library.resolve(strict=True)
# Convert file offsets to ELF virtual addresses for position-independent builds.
segments = []
for line in subprocess.check_output(["readelf", "-lW", binary], text=True).splitlines():
    fields = line.split()
    if fields and fields[0] == "LOAD":
        offset, addr, _, size = [int(x, 16) for x in fields[1:5]]
        segments.append((offset, offset + size, addr - offset))


def read_profile(path):
    data = path.read_bytes()
    if struct.unpack_from("=3Q", data) != (0, 3, 0):
        raise ValueError("expected 64-bit gperftools format")
    pos = 40
    stacks = collections.Counter()
    while True:
        count, depth = struct.unpack_from("=2Q", data, pos)
        pos += 16
        pcs = struct.unpack_from(f"={depth}Q", data, pos)
        pos += depth * 8
        if not count and pcs == (0,):
            break
        stacks[pcs] += count

    mappings = []
    for line in data[pos:].decode(errors="replace").splitlines():
        fields = line.split(maxsplit=5)
        if len(fields) == 6 and "x" in fields[1]:
            lo, hi = (int(v, 16) for v in fields[0].split("-"))
            mappings.append((lo, hi, int(fields[2], 16), fields[-1]))

    def resolve(pc):
        for lo, hi, offset, name in mappings:
            if lo <= pc < hi:
                if name == str(binary):
                    address = pc - lo + offset
                    for start, end, bias in segments:
                        if start <= address < end:
                            return address + bias
                return Path(name).name
        return "external"

    for stack, n in stacks.items():
        yield tuple(resolve(pc - (i > 0)) for i, pc in enumerate(stack)), n


def query(term):
    return json.dumps({"text": term, "order": "recent", "limit": 10}).encode() + b"\n"


def check(data, term):
    result = json.loads(data)
    hits = result if isinstance(result, list) else result["hits"]
    last = 999999 if term != "row1234" else 123499
    if [int(h["id"]) for h in hits] != list(range(last, last - 10, -1)):
        raise RuntimeError("unexpected profile query result")


def collect(folder, op, term, runs, warm):
    env = dict(os.environ, LD_PRELOAD=str(library), CPUPROFILE_FREQUENCY="1000")
    command = [binary, "db", op, args.store]
    if warm:
        env.update(
            CPUPROFILE=str(folder / "warm"), CPUPROFILESIGNAL=str(signal.SIGUSR2)
        )
        with subprocess.Popen(
            command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as proc:

            def request():
                proc.stdin.write(query(term))
                proc.stdin.flush()
                check(proc.stdout.readline(), term)

            request()
            proc.send_signal(signal.SIGUSR2)
            time.sleep(0.05)
            for _ in range(runs):
                request()
            proc.send_signal(signal.SIGUSR2)
            time.sleep(0.05)
            proc.stdin.close()
            if proc.wait() != 0:
                raise RuntimeError("resident profiling failed")
    else:
        for i in range(runs):
            env["CPUPROFILE"] = str(folder / f"cold{i}")
            check(subprocess.check_output(command, input=query(term), env=env), term)
    stacks = collections.Counter()
    for path in folder.iterdir():
        for frames, n in read_profile(path):
            stacks[frames] += n
    if not stacks:
        raise RuntimeError("no CPU samples")
    return stacks


def symbols(addresses):
    keys = sorted(addresses)
    raw = subprocess.check_output(
        ["addr2line", "-a", "-f", "-i", "-C", "-e", binary],
        input="".join(f"{k:x}\n" for k in keys),
        text=True,
    )
    names = {}
    for block in re.split(r"(?m)^0x", raw)[1:]:
        addr, *lines = block.splitlines()
        frames = []
        for label in lines[::2]:
            label = re.sub(r"::h[0-9a-f]{16}$", "", label)
            # Retain Rust type names while collapsing generic parameters.
            label = label.split("::<", 1)[0] if not label.startswith("<") else label
            label = re.sub(
                r"^<([a-zA-Z0-9_:]+)(?:<.*?>)?(?: as [^>]+)?>::([a-zA-Z0-9_]+).*",
                r"\1::\2",
                label,
            )
            for _ in range(12):
                label = re.sub(r"<[^<>]*>", "", label)
            label = label.replace("indicis::engine::durable::", "").strip(":")
            if label.startswith(("std::sys::backtrace", "std::rt::")):
                continue
            if label and label != "??" and (not frames or frames[-1] != label):
                frames.append(label)
        names[int(addr, 16)] = frames or ["unresolved"]
    return names


cases = [
    ("Cold · ranked git", "query", "git", 5, False),
    ("Cold · newest git", "recent", "git", 160, False),
    ("Cold · newest row1234", "recent", "row1234", 45, False),
    ("Resident · lifecycle", "resident", "git", 2, False),
    ("Warm · git", "resident", "git", 14000, True),
    ("Warm · row9", "resident", "row9", 550, True),
]
profiles = {}
for title, op, term, runs, warm in cases:
    with tempfile.TemporaryDirectory() as folder:
        stacks = collect(Path(folder), op, term, runs, warm)
    profiles[title] = stacks
    print(title, sum(stacks.values()), "samples", flush=True)
names = symbols(
    {
        pc
        for p in profiles.values()
        for stack in p
        for pc in stack
        if isinstance(pc, int)
    }
)


def simplify(stack):
    frames = []
    for pc in stack:
        for name in names.get(pc, [pc]):
            if name in ("main", "_start") or (frames and frames[-1] == name):
                continue
            frames.append(name)
    if "indicis::main" in frames:
        frames = frames[: frames.index("indicis::main")]
    return tuple(reversed(frames))


chart = {}
for title, stacks in profiles.items():
    counts = collections.Counter()
    folded = collections.Counter()
    for stack, n in stacks.items():
        key = simplify(stack)
        folded[key] += n
        counts.update({name: n for name in key})
    print(title, counts.most_common(40))
    chart[title] = [[list(stack), n] for stack, n in folded.items()]

template = Path(__file__).with_name("flames.html.in").read_text()
payload = json.dumps(chart, separators=(",", ":")).replace("<", r"\u003c")
args.output.write_text(template.replace("/*STACKS*/{}", payload))
