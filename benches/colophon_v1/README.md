# Colophon v1 without CGO

For the integrated readers, see the [subsequent paired measurements](../../docs/benchmarks/provider-benchmarks.md). The publication gaps below describe the earlier revision.

Indicis `287e7d8`, Colophon `24749d2` (search module unchanged from `36b4b17`), Go 1.27.5, Linux amd64. This benchmark uses the bodies of 68 tracked Markdown files under docs and site, with filenames as titles. These are raw inputs, separate from the earlier 123 rendered documents. Only use public, trusted local files.

## Recommendation

Keep the Colophon Go reader in the query process. For a static site, optionally run `indicis publish` once during the build, then use the existing browser reader. For a Go process serving repeated searches, open a trusted local generation once with `search.Open(os.DirFS(dir))` and reuse the result. The Rust binary is only needed to publish. A single-file pure Go tool can retain `search.NewIndex` and emit through Colophon's own writer. Its current lazy trigram map must be initialised safely before concurrent use.

For single CLI queries, profile the content pipeline first. Colophon's `SearchIndexForVersion` gathers documents and loads manuals and can rebuild pages before ranking. Reuse a fresh generation keyed by site, version, inputs and visibility settings, including draft and scheduled-publication changes. Preserve a rebuild path for unpublished local edits. Opening the whole Go index per call costs about as much as building it from already extracted text here. Indicis's lazy v1 CLI reads selected shards and took 1.70 ms including process startup on the existing index.

## What the binding does

- [Client.Search](../../go/client.go) sends a full batch to a new `indicis run` process. [NativeClient.Open](../../go/native.go) sends records once. Resident searches send only query JSON. The [Rust bridge](../../crates/native/src/lib.rs) calls the general resident engine.
- [Resident::primary](../../crates/indicis/src/engine/durable/resident.rs) excludes analysed requests. Empty literal prefilter terms admit all eligible rows. Selection materialises owned records and [the query evaluator](../../crates/indicis/src/engine/query.rs) folds and tokenises the fields again. The general ranking rules also differ from v1 BM25. The IRB5 optimisations for recent history do not address this path.
- [Reader::search](../../crates/indicis/src/reader.rs) implements prefix union, per-token typo fallback and BM25. Its decoded shard cache lasts one query. Exposing this API over CGO alone would still leave repeated decoding.

## Measurements

See [raw runs](runs.txt). Timing varied with load. The two Go readers alternate order over 51 timed pairs per query after warm-up. Compare within a run. The optional native probe uses 31 warm and 11 one-shot samples. Publication, Go construction and reopening use five repetitions. The full search pipeline and browser load were outside these timings.

| Query | Original Go | Go opening Indicis v1 | Original Go in overlay trial | Sorted vocabulary in overlay trial |
| --- | ---: | ---: | ---: | ---: |
| search | 42.00 µs | 42.58 µs | 36.32 µs | 3.55 µs |
| searhc | 58.14 µs | 59.20 µs | 56.64 µs | 20.82 µs |
| site search | 86.11 µs | 87.16 µs | 79.12 µs | 8.39 µs |

The experimental [patch](sorted.patch) changes only the reopened reader. It sorts vocabulary keys once, binary-searches the first possible match and stops at the first non-prefix. It preserves the existing scoring and fuzzy fallback. The unchanged in-memory builder is the oracle. A production change should share this preparation across both constructors and test concurrent fuzzy queries. Extra storage is one string header per term plus the slice.

On `search`, the general Go subprocess took 11.33 ms, native one-shot 8.49 ms, resident literal 188 µs, resident simple-1 6.77 ms and resident simple-1 fuzzy 7.55 ms. The general resident fuzzy top ID matched 0/11 nonempty queries. These timings compare different retrieval semantics. They do not isolate CGO overhead.

The dedicated CLI and reopened Go reader matched all 12 corpus queries and 23 golden queries for ordered top-ten IDs, URLs, titles and scores within 1e-9. The fixture check reads existing publications. The corpus check exercises Rust publication too.

**Publication gaps.** Indicis omitted the extended snippet text on all 68 documents. Colophon collapses whitespace, caps text at 1,500 characters and makes a word-aware excerpt. Indicis takes 200 characters for an excerpt. The observed publication times (43.74 ms Indicis, 118.34 ms Go) cover unequal output. Before switching, support snippet parity, configurable fuzzy emission and the existing deployment-specific manifest names. Keep extended text opt-in for other users because it exposes more content.

## Replay

From the Indicis root with a sibling Colophon checkout, set `TMPDIR` to a fresh private scratch directory. No module changes are needed.

```sh
cargo build --locked --release --workspace
repo="$(cd ../colophon && pwd)"
src="$PWD/benches/colophon_v1"
export GOWORK="$TMPDIR/go.work"
go work init "$PWD/go" "$repo/search"
CGO_ENABLED=0 go build -o "$TMPDIR/pure" "$src/main.go"
"$TMPDIR/pure" "$PWD/target/release/indicis" "$repo"

# Optional diagnostic control
CGO_ENABLED=1 go build -tags indicis_native -o "$TMPDIR/native" "$src"/*.go
"$TMPDIR/native" "$PWD/target/release/indicis" "$repo"

# Experimental reader built from scratch copies
cp "$repo/search/index.go" "$repo/search/format.go" "$TMPDIR/"
patch -d "$TMPDIR" -p1 < "$src/sorted.patch"
python3 - "$repo/search" "$TMPDIR" <<'PY'
import json, pathlib, sys
root, out = map(pathlib.Path, sys.argv[1:])
files = {str(root / name): str(out / name) for name in ("index.go", "format.go")}
(out / "overlay.json").write_text(json.dumps({"Replace": files}))
PY
CGO_ENABLED=0 go build -overlay "$TMPDIR/overlay.json" -o "$TMPDIR/sorted" "$src/main.go"
"$TMPDIR/sorted" "$PWD/target/release/indicis" "$repo"
```
