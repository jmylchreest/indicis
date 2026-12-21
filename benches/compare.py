"""Synthetic top-ten comparison. Each worker gets a private disposable directory."""

import argparse
import json
import math
import os
import resource
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from contextlib import ExitStack
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--rows", type=int, default=10000)
parser.add_argument("--runs", type=int, default=7)
parser.add_argument("--binary", default="target/release/indicis")
parser.add_argument("--baseline")
parser.add_argument("--meili")
parser.add_argument("--engines", default="indicis,sqlite,tantivy,atuin")
parser.add_argument("--worker")
parser.add_argument(
    "--save-store",
    type=Path,
    help="Keep the synthetic full worker store at a new path on the same filesystem",
)
args = parser.parse_args()
n = args.rows
if not 10 <= n <= 1000000 or args.runs < 1:
    parser.error("Use 10 to 1000000 rows and at least one timed run")
if not args.worker:
    for engine in args.engines.split(","):
        subprocess.run([sys.executable, *sys.argv, "--worker", engine], check=True)
    sys.exit()

engine = args.worker
binary = Path(args.baseline if engine == "baseline" else args.binary).resolve()
queries = {"git": list(range(n - 1, n - 11, -1)), "canary": [n - 1], "absent": []}
clock = time.perf_counter


def dumps(x):
    return json.dumps(x, separators=(",", ":")).encode()


def text(i):
    return f"git row{i}" + (" canary" if i == n - 1 else "")


def record(i):
    return {"namespace": "a", "id": str(i), "text": text(i), "time": i}


def run(cmd, data=None, env=None):
    return subprocess.check_output(cmd, input=data, env=env, cwd=root)


def store():
    for start in range(0, n, 400000):
        rows = [record(i) for i in range(start, min(n, start + 400000))]
        if not start:
            run([binary, "db", "import", "db"], dumps({"version": 1, "records": rows}))
        else:
            run(
                [binary, "db", "commit", "db", str(start // 400000)],
                dumps({"records": rows}),
            )
    if n > 400000:
        run([binary, "db", "gc", "db", str(math.ceil(n / 400000)), "1", "--apply"])

    def request(term):
        return dumps({"text": term, "order": "recent", "limit": 10})

    def ids(raw):
        return [int(hit["id"]) for hit in json.loads(raw)["hits"]]

    def cold(term):
        return ids(run([binary, "db", "query", "db"], request(term)))

    proc = None
    current = None

    def warm(term, mode="shell"):
        nonlocal proc, current
        if current != mode:
            if proc is not None:
                proc.stdin.close()
                if proc.wait() != 0:
                    raise RuntimeError("worker failure")
            current = mode
            proc = stack.enter_context(
                subprocess.Popen(
                    [binary, "db", "resident" if mode == "resident" else "shell", "db"],
                    env={
                        **os.environ,
                        "INDICIS_OPTIONS": json.dumps(
                            {"cache_blocks": 1024 if mode == "cache" else 0}
                        ),
                    },
                    cwd=root,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                )
            )
            stack.callback(proc.stdin.close)
        proc.stdin.write(request(term) + b"\n")
        proc.stdin.flush()
        output = ids(proc.stdout.readline())
        if mode == "resident" and "resident_rss_kib" not in result:
            status = Path(f"/proc/{proc.pid}/status")
            if status.exists():
                result["resident_rss_kib"] = int(
                    status.read_text().split("VmRSS:")[1].split()[0]
                )
        return output

    modes = {
        "process": cold,
        "session": warm,
        "cache": lambda term: warm(term, "cache"),
    }
    if engine in ("fresh", "previous", "full"):

        def recent(term):
            raw = run([binary, "db", "recent", "db"], request(term))
            return [int(hit["id"]) for hit in json.loads(raw)]

        if engine == "full":
            return {
                "process": cold,
                "keys": recent,
                "resident": lambda term: warm(term, "resident"),
            }
        return (
            {"process": cold, "keys": recent}
            if engine == "fresh"
            else {"process": cold}
        )
    if engine == "resident":
        return {"resident": lambda term: warm(term, "resident")}
    if engine == "indicis":
        modes["resident"] = lambda term: warm(term, "resident")
    return modes


def timeline():
    paths = []
    for start in range(0, n, 400000):
        path = str(start)
        paths.append(path)
        run(
            [binary, "init", path],
            dumps(
                {"records": [record(i) for i in range(start, min(n, start + 400000))]}
            ),
        )

    def query(term):
        data = dumps({"text": term, "order": "recent", "limit": 10})
        hits = json.loads(run([binary, "recent-many", *paths], data))
        return [int(hit["id"]) for hit in hits]

    return {"process": query}


def sqlite():
    db = sqlite3.connect(root / "fts.db")
    stack.callback(db.close)
    db.execute("create virtual table docs using fts5(body)")
    db.executemany(
        "insert into docs(rowid,body) values(?,?)", ((i, text(i)) for i in range(n))
    )
    db.commit()

    def query(term):
        return [
            v[0]
            for v in db.execute(
                "select rowid from docs where docs match ? order by rowid desc limit 10",
                (term,),
            )
        ]

    def cold(term):
        if term not in {"git", "canary", "absent"}:
            raise ValueError("expected a fixed benchmark token")
        sql = f"select rowid from docs where docs match '{term}' order by rowid desc limit 10"
        output = run(
            ["sqlite3", "-batch", "-init", os.devnull, "-readonly", "fts.db", sql]
        )
        return [int(row) for row in output.splitlines()]

    if engine == "sqlite-cli":
        return {"process": cold}
    return {"session": query}


def tantivy():
    import tantivy as t

    builder = t.SchemaBuilder()
    builder.add_text_field("body")
    builder.add_unsigned_field("seq", fast=True)
    schema = builder.build()
    index = t.Index(schema, path=str(root))
    writer = index.writer()
    for i in range(n):
        writer.add_document(t.Document.from_dict({"body": text(i), "seq": i}, schema))
    writer.commit()
    writer.wait_merging_threads()
    index.reload()
    reader = index.searcher()

    def query(term):
        result = reader.search(
            index.parse_query(term, ["body"]), limit=10, order_by_field="seq"
        )
        return [v for v, _ in result.hits]

    return {"session": query}


def atuin():
    env = {
        "ATUIN_SESSION": "00000000000000000000000000000001",
        "PATH": os.environ["PATH"],
        "HOME": str(root),
        "TMPDIR": str(root),
        "LANG": "C.UTF-8",
        "HISTFILE": str(root / ".zsh_history"),
        "ATUIN_CONFIG_DIR": str(root),
    }
    for name in ["DATA", "CONFIG", "STATE", "CACHE"]:
        env[f"XDG_{name}_HOME"] = str(root / name)
    (root / "config.toml").write_text(
        "auto_sync=false\nupdate_check=false\nlocal_timeout=60\n"
    )
    with (root / ".zsh_history").open("w") as file:
        for i in range(n):
            print(f": {1600000000 + i}:0;{text(i)}", file=file)
    run(["atuin", "import", "zsh"], env=env)
    (root / ".zsh_history").unlink()

    def query(term):
        answer = subprocess.run(
            [
                "atuin",
                "search",
                "--cmd-only",
                "--search-mode",
                "fulltext",
                "--limit",
                "10",
                term,
            ],
            env=env,
            cwd=root,
            check=False,
            capture_output=True,
        )
        if answer.returncode and not (
            term == "absent"
            and answer.returncode == 1
            and b"ERROR" not in answer.stderr
            and b"Error:" not in answer.stderr
        ):
            print(answer.stderr.decode()[:500], file=sys.stderr)
            answer.check_returncode()
        lines = answer.stdout.decode().splitlines()
        return [
            int(line.split()[1][3:])
            for line in reversed(lines)
            if line.startswith("git row")
        ]

    return {"process": query}


def meili():
    import secrets

    key = secrets.token_hex(24)
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        addr = f"127.0.0.1:{s.getsockname()[1]}"
    proc = stack.enter_context(
        subprocess.Popen(
            [Path(args.meili).resolve(), "--http-addr", addr, "--no-analytics"],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env={"HOME": str(root), "TMPDIR": str(root), "MEILI_MASTER_KEY": key},
        )
    )
    stack.callback(proc.terminate)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def api(path, data=None, method=None):
        req = urllib.request.Request(
            "http://" + addr + "/" + path,
            None if data is None else dumps(data),
            {"Authorization": "Bearer " + key, "Content-Type": "application/json"},
            method=method,
        )
        with opener.open(req, timeout=120) as resp:
            return json.load(resp)

    deadline = clock() + 30
    while True:
        try:
            api("health")
            break
        except OSError:
            if proc.poll() is not None or clock() > deadline:
                raise
            time.sleep(0.05)

    def wait(task):
        deadline = clock() + 300
        while clock() < deadline:
            result = api("tasks/" + str(task["taskUid"]))
            if result["status"] == "succeeded":
                return
            if result["status"] == "failed":
                raise RuntimeError(result["error"]["code"])
            time.sleep(0.025)
        raise TimeoutError

    wait(api("indexes", {"uid": "docs", "primaryKey": "id"}))
    wait(
        api(
            "indexes/docs/settings",
            {
                "searchableAttributes": ["body"],
                "sortableAttributes": ["id"],
                "rankingRules": ["sort"],
                "typoTolerance": {"enabled": False},
            },
            "PATCH",
        )
    )
    for start in range(0, n, 100000):
        wait(
            api(
                "indexes/docs/documents",
                [
                    {"id": i, "body": text(i)}
                    for i in range(start, min(n, start + 100000))
                ],
            )
        )

    def query(term):
        return [
            v["id"]
            for v in api(
                "indexes/docs/search", {"q": term, "sort": ["id:desc"], "limit": 10}
            )["hits"]
        ]

    return {"loopback": query}


with ExitStack() as stack:
    root = Path(stack.enter_context(tempfile.TemporaryDirectory())).resolve()
    build = clock()
    modes = {
        "timeline": timeline,
        "baseline": store,
        "indicis": store,
        "resident": store,
        "fresh": store,
        "full": store,
        "previous": store,
        "sqlite": sqlite,
        "sqlite-cli": sqlite,
        "tantivy": tantivy,
        "atuin": atuin,
        "meili": meili,
    }[engine]()
    result = {
        "engine": engine,
        "n": n,
        "build_ms": round((clock() - build) * 1000, 2),
        "bytes": sum(p.stat().st_size for p in root.rglob("*") if p.is_file()),
    }
    for name, search in modes.items():
        if engine in ("fresh", "previous", "full") and name == "process":
            for fragment in ("row9", "it", "row1234"):
                queries[fragment] = [
                    i for i in reversed(range(n)) if fragment in text(i)
                ][:10]
        if name == "resident":
            queries.update(
                {
                    "row": queries["git"],
                    "git canary": queries["canary"],
                    "git row": queries["git"],
                }
            )
            if engine == "resident":
                for fragment in ("row9", "it", "row1234"):
                    queries[fragment] = [
                        i for i in reversed(range(n)) if fragment in text(i)
                    ][:10]
        result[name] = {}
        for term, expected in queries.items():
            times = []
            for _ in range(args.runs + 1):
                start = clock()
                actual = search(term)
                times.append(1000 * (clock() - start))
                if actual != expected:
                    raise RuntimeError((engine, term, actual, expected))
            if term == "git":
                result[name + "_first_ms"] = round(times[0], 4)
            times = sorted(times[1:])
            result[name][term] = [
                round(statistics.median(times), 4),
                round(times[math.ceil(0.95 * len(times)) - 1], 4),
            ]
    if engine == "full" and args.save_store:
        args.save_store.mkdir(mode=0o700)
        (root / "db").rename(args.save_store / "db")
result["peak_kib_linux"] = max(
    resource.getrusage(kind).ru_maxrss
    for kind in [resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN]
)
print(json.dumps(result), flush=True)
