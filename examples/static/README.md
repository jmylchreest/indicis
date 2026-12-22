# One static site, six search plans

Run from the repository root with Bun 1.4.5 and the Rust and Go toolchains.
The example uses local module replacements. No package publishing or CGO is needed.

```sh
bun install --frozen-lockfile --ignore-scripts
bun run demo
```

Open [the demo](http://127.0.0.1:8000/). Search for `browser`. BM25 favours the
page with repeated body matches. Switching to **Best field** puts the title
match first. **Reciprocal rank fusion** combines both lists. Use a fresh
directory with `bun run demo --out target/demo` to keep an export. Without `--out` the runner cleans up its sites.

- [Go](go/main.go) calls `search.BuildCollection` once for three
  projections, selects assets from the returned manifest and measures native
  lazy queries. The full, title and body indexes share one set of cards.
- [Rust](main.rs) checks its embedded files against Go, then queries each named plan.
  The runner also exercises `indicis colophon` on the combined plan.
- [JavaScript](check.mjs) checks both builds against Rust for every plan and
  query with a score tolerance of 1e-9. [The page](index.html) uses only the
  modular reader. No application-side ranking is necessary.

Run `bun run demo --compact` for [v3 shared projections](../../docs/static-v3.md). The smoke test compares both layouts. By default the readers use the same experimental [v2 manifest](../../docs/composition.md#query-a-published-plan).
Alongside BM25, best field and RRF, try weighted RRF, weighted sum and
weighted maximum. These three assign twice the weight to the field ranking.
Go delegates validation and execution to Rust through purego.

## Tests and measurements

```sh
bun run smoke
bun run bench
```

`--bench` repeats the eight queries 100 times per analyser. Go and Rust timings
include lazy file access for each plan. JS reports warm queries after all
plans have been checked. These costs differ, so compare changes within a row.
`--docs` evaluates the repository's top-level Markdown guides with ten
[hand-labelled queries](judgments.json). The labels are binary and deliberately
small. Review them when changing the corpus. `python3 benches/matrix.py` separately runs the
native engine matrix across six corpora and writes `target/matrix/summary.md`.
Resident scan, trigram, terms, equality and vector queries use native storage.
The browser reads only the static formats described [here](../../docs/browser.md).

For Chromium use the same pinned tools as the engine benchmark workflow.
Set `CHROME` to your local Chrome or Chromium executable. The browser harness
serves a nested path over loopback and checks cold and warm module and card
requests. All JavaScript dependencies here are build or test tools.

```sh
export CHROME="$(command -v google-chrome)"
export INDICIS_BIN="$PWD/target/release/indicis"
bun run build
bun run bench --browser
bun run test
# Optional compatibility check with Node 22+
node --test js/*.test.mjs
git show v0.0.9:js/search.js > target/v0.0.9.js
bun benches/browser.mjs target/v0.0.9.js js/search.js js/dist/reader.js
```

`bun run test` checks generated files without rewriting them, runs Oxlint and TypeScript, then runs the reader suite in Bun. Set `INDICIS_BIN` as above to include the native publisher cases. The benchmark script enables both `--bench` and `--docs`.

## Browser baseline

Measured at `7678006` with local Linux Chromium over HTTP, 1,000 synthetic documents, `simple-1`, query
`project17`, five cards. Each of three runs used nine fresh pages per build.
The table shows medians of the three run medians. Cold time includes import
and first query. Warm time averages 25 repeats per page with zero extra requests.
Bytes include gzipped JavaScript and index responses, excluding HTTP headers.

| Reader | Cold ms | Warm ms | Requests | Bytes |
|---|---:|---:|---:|---:|
| v0.0.9 | 23.7 | 0.024 | 8 | 140,895 |
| Standalone | 22.3 | 0.024 | 8 | 138,109 |
| Modular | 22.4 | 0.024 | 10 | 121,900 |

The modular reader saved 18,995 bytes with two additional requests. Cold
medians for v0.0.9 ranged from 23.0 to 27.2 ms. Timings this close are noisy
and depend on network latency. These figures describe v1 compatibility.
V2 inline projections increase manifest size and require separate measurements.

## Compare native reader modes

Run `bun run bench:publication` from the repository root. The [Rust worker](examples/reader_modes.rs)
and [Go worker](go/cmd/reader-modes/main.go) query the same published files.
See [measurement definitions and output paths](../../docs/static-v3.md#measuring-reader-modes-and-storage).
