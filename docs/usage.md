# Using Indicis locally

See [embedded ranked stores](embedded.md) for the database CLI and native Go binding. See [ranked application search](ranked.md) for strict field policies, highlighting, context, multi-index search and cursors. Review [privacy limits](privacy.md) before indexing sensitive records.

## Run a hybrid search

Supply already authorised records and embeddings. The engine performs no model downloads or network calls. This example gives the title extra weight and searches two records in one process.

```sh
cargo build --release -p indicis-cli
target/release/indicis run <<'JSON'
{
  "version": 1,
  "weights": {"fields":{"text":1,"title":3},"lexical":2,"vector":1},
  "records": [
    {"namespace":"docs","id":"a","text":"rotate credentials","fields":{"title":"key rotation"},"vectors":{"v":[1,0]}},
    {"namespace":"docs","id":"b","text":"key bindings","vectors":{"v":[0,1]}}
  ],
  "queries":[
    {"text":"key","vector":{"field":"v","metric":"cosine","values":[1,0]}},
    {"text":"bind","namespaces":["docs"]}
  ]
}
JSON
```

Expect the IDs `a,b` for the first query and `b` for the second. Each response includes counts and per-hit score components. The first query uses weighted reciprocal rank fusion. For each available rank starting at one, add the corresponding weight divided by `fusion + rank`. The default constant is 60. Text-only scores use the best matching field per fragment plus exact and prefix bonuses. Only fields named in `weights.fields` are searched. Use `text` for the primary content. The separate Colophon reader always follows v1 BM25.

Exact vector search accepts `cosine`, `dot` and `l2`. Higher scores win, so L2 distances are negated. Missing vectors contribute no rank. Dimension mismatches, nonfinite values and undefined cosine scores fail. Hybrid results include lexical-only and vector-only matches. Put mandatory constraints in `filter`. A negative text expression with vectors is rejected.

## Local application API

For immutable newest-first data, see [compact history indexes](segments.md). The mutable API below remains the general-purpose search path.

```rust
use indicis::{Index, Order, Record, Request};
let mut db = Index::default();
let mut event = Record::new("writer-1", "e1", "kubectl logs -n production");
event.time = 100;
db.upsert(event)?;
let mut request = Request::literal("prod ctl");
request.order = Order::Recent;
request.distinct = true;
let page = db.recent(&request, |source, _| source == "writer-1", || false)?;
assert_eq!(page[0].id, "e1");
Ok::<(), indicis::Error>(())
```

- Use `Index::new(weights)` to configure ranking. Use `Index::recent` for interactive pages and `Index::search` for counts, vectors or other ranking. The first stops once it has enough eligible matches. The second scans all eligible records. Frequency counts identical primary strings. Frecency sums half-life decay relative to the supplied time in seconds. The default half-life is seven days.
- Literal mode requires every whitespace-separated fragment, case sensitively and in any order. `Request::parse` or JSON `"syntax":true` enables quoted phrases, backslash escapes, leading minus, `|`, `^` and `$`. Use literal mode for raw commands. No shell parser or command runs.
- Optional analysers include `simple-1`, `identifier-1`, `keyword-1`, `whitespace-1`, `path-1`, `shell-1`, `{"ngram-1":3}` and `{"edge-1":4}`. These use simple lowercase mapping. The additional [Unicode 17 profiles](static.md#unicode-matching) `simple-2` and `simple-2-full` use NFC and case folding. Native plain queries and fields use the selected analyser. Explicit syntax preserves each parsed fragment. Native fuzzy matching is opt-in prefix edit distance. V1 uses a separate trigram-gated fallback. Shell analysis preserves whitespace-delimited arguments and their components without evaluating quoting or expansion.
- Use `{"filter":{"all":[{"eq":["shell","zsh"]},{"range":["exit",0,0]},{"not":{"exists":"private"}}]}}` for typed constraints. Numeric ranges include both endpoints. Labels live in `fields`, integers in `numbers`. A missing field fails a positive test. Use `any` to combine alternatives.
- Set `group` to a **public** string attribute, `stats` to a numeric field and `width` to a positive bucket size. Groups contain actual values. Counts, distinct text, min, max, sum, mean, nearest-rank p50 and p95 and bucket counts cover matching occurrences before deduplication or pagination. Use `{"order":{"desc":"duration"}}` for numeric ordering.
- A request permits up to 4096 UTF-8 bytes of text, 64 terms, 128 filter nodes at depth up to 16 and 10,000 hits. These are local resource limits. Expensive tokenisation and exact retrieval still need workload-specific controls.

## Source ownership and freshness

Use one namespace per stable writer identity. A display hostname, shell executable and directory belong in attributes. A history client should verify the writer, check the manifest and key slots, unwrap locally and authenticate and screen records before calling `Index::install`. Pass a trusted allowlist schema and monotonic revision. A replacement validates completely before publication. Locked or unauthorised sources should never reach this step. A code search tool can use repository identities and a site generator can open a single static publication through a confined object reader.

Select sources using `namespaces` and demand specific minimums with `minimum_revisions`. The caller must only request metadata for sources it may access. A missing or stale required source fails the whole request. A read-only source changes through replacement or lock. Purge replicated data at the producer and install a newer snapshot. The engine remembers revisions in memory. Persist trusted revision floors and manifest identities outside sync storage. After locking, an equal revision can be reinstalled. Key rotation, access decisions and durable rollback protection stay with the caller.

Clone an index for a concurrent read. Writes invalidate older clones, and the next write with a shared view copies the maps. Check `Index::current` on the same index lineage before displaying a response. Cancel outstanding work and drop old snapshots at lock. Retained clones keep records allocated. Cancellation is cooperative between records. The library clears owned record contents, numeric attributes, embeddings, text requests, filter equality values and token strings on drop. It cannot guarantee erasure of allocator copies, parser buffers, caller data, scanner internals, old snapshots, swap or saved files. Keep identifiers and field names non-secret.

## Diagnostics and Go

- `indicis colophon DIR` reads a JSON lookup containing `text`, `limit` and optional `fuzzy` from stdin. Treat returned URLs and snippets as untrusted. Library callbacks must confine all reads. The CLI uses a directory capability. The reader caps a decoded object at 16 MiB and decoded query reads at 64 MiB.
- `indicis build FILE` reads a version 1 batch without queries. `inspect FILE` and `verify FILE` decode it, validate records and report input and live counts. `query FILE` returns scored JSON. `explain FILE` prints a redacted plan. `compact IN OUT` keeps the last occurrence per namespace and ID. Both writers require a fresh destination. Old files remain until the caller removes them.
- Files contain **compressed plaintext**. These diagnostic snapshots rebuild the in-memory index on open. They offer no authentication or secure deletion. Use a private directory and synthetic data. Do not use these files for encrypted history replication. Never put real queries in command arguments or shell literals.
- The [Go client](../go/client.go) launches one trusted binary per batch with stdin and context cancellation. It shares the Rust engine and a subset of the JSON contract. Use an absolute executable path. The CLI accepts up to 64 MiB per input, 128 requests, 10,000 requested hits combined and one analytics request per batch. Go and JSON may retain copies.

```sh
(cd go && INDICIS_BIN="$PWD/../target/release/indicis" go test -count=1 ./...)
cargo run --release -p indicis --example history
```

The synthetic history example measures warm pages over 100,000 records across eight sources, excluding disk, decryption, scanning, terminal rendering and process launch. Report misses separately from common queries.

### Mutable timeline measurement sample

A Linux release run on 20 December 2026 measured 101 queries per case. Reproduce the larger workload with `cargo run --release -p indicis --example history -- --million`. Each request asks for 20 distinct commands. All sources are allowed. These numbers are observations from a shared machine, with no regression threshold.

| Events | Build | Common page p50 / p95 | Rare query p50 / p95 | Miss p50 / p95 |
| --- | --- | --- | --- | --- |
| 100,000 | 62 ms | 1.76 / 3.58 µs | 13.5 / 17.3 ms | 8.43 / 15.0 ms |
| 1,000,000 | 585 ms | 2.21 / 2.88 µs | 82.9 / 140 ms | 125 / 173 ms |

The common fragments match every record, so only 20 need checking. The rare fragment matches fewer than 20 distinct strings. Both rare and missing fragments require a full traversal. The million-event process reached about 417 MiB peak RSS. Measure the cost of substring postings against this baseline before making them a default.
