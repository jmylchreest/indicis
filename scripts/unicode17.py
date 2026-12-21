"""Build shared Unicode 17 tables from a local copy of the official UCD."""
import base64
import hashlib
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
ucd = Path(sys.argv[1])
digests = {
    "CaseFolding": "ff8d8fefbf123574205085d6714c36149eb946d717a0c585c27f0f4ef58c4183",
    "DerivedNormalizationProps": "71fd6a206a2c0cdd41feb6b7f656aa31091db45e9cedc926985d718397f9e488",
    "UnicodeData": "2e1efc1dcb59c575eedf5ccae60f95229f706ee6d031835247d843c11d96470c",
}


def rows(name):
    data = (ucd / (name + ".txt")).read_bytes()
    if hashlib.sha256(data).hexdigest() != digests[name]:
        raise ValueError("unexpected Unicode 17.0.0 input: " + name)
    for line in data.decode().splitlines():
        line = line.partition("#")[0].strip()
        if line:
            yield [field.strip() for field in line.split(";")]


def points(text):
    return [int(x, 16) for x in text.split()]


excluded = set()
for span, prop, *_ in rows("DerivedNormalizationProps"):
    if prop == "Full_Composition_Exclusion":
        ends = span.split("..")
        excluded.update(range(int(ends[0], 16), int(ends[-1], 16) + 1))

ranges, classes, decompositions = [], {}, {}
for code, name, category, ccc, _, mapping, *_ in rows("UnicodeData"):
    end = int(code, 16)
    if name.endswith("First>"):
        start = end
        continue
    if not name.endswith("Last>"):
        start = end
    if category[0] in "LNM":
        mark = category[0] == "M"
        if ranges and ranges[-1][1] + 1 == start and ranges[-1][2] == mark:
            ranges[-1][1] = end
        else:
            ranges.append([start, end, mark])
    if int(ccc):
        classes[end] = [int(ccc)]
    if mapping and not mapping.startswith("<"):
        parts = points(mapping)
        compose = len(parts) == 2 and end not in excluded
        decompositions[end] = [2 * len(parts) + compose, *parts]

simple, full = {}, {}
for code, status, mapping, *_ in rows("CaseFolding"):
    if status in ("C", "S"):
        simple[int(code, 16)] = points(mapping)
    elif status == "F":
        full[int(code, 16)] = [len(points(mapping)), *points(mapping)]

# Unsigned LEB128. Each section starts with a count and has delta-coded keys.
data = bytearray()


def put(number):
    while number >= 128:
        data.append((number & 127) | 128)
        number >>= 7
    data.append(number)


for section in ({a: [2 * (b - a) + m] for a, b, m in ranges}, simple, full, classes, decompositions):
    put(len(section))
    previous = 0
    for key, values in sorted(section.items()):
        put(key - previous)
        previous = key
        for value in values:
            put(value)

(root / "go/search/unicode17.bin").write_bytes(data)
(root / "crates/indicis/src/unicode17.bin").write_bytes(data)
module = root / "js/search.js"
before, marker, after = module.read_text().partition("// BEGIN Unicode 17 data")
if not marker:
    raise ValueError("missing Unicode table marker")
after = after.split("// END Unicode 17 data", 1)[1]
licence = (root / "go/search/UNICODE-LICENSE").read_text().strip()
encoded = base64.b64encode(data).decode("ascii")
module.write_text(f"{before}{marker}\n/*\n{licence}\n*/\nconst unicodeData = '{encoded}';\n// END Unicode 17 data{after}")
(root / "go/search/browser/search.js").write_bytes(module.read_bytes())
print(len(data), "bytes")
