# Keep a working set of static search objects in memory

Use a budgeted reader for repeated queries when the whole decoded index would
be expensive to keep resident. Rust and Go share one implementation. The same
v1, v2 or v3 files work with lazy, eager and budgeted readers. For
[paged v4 and v5](static-pages.md), use lazy or budgeted readers. Automatic
retention stays on demand. Page matches are shared within each query. Plan names,
fuzzy matching and ranking rules come from the publication.

## SDK coverage

Rust and Go expose native storage and cache controls. The JavaScript reader
consumes the same publications with its own cache lifecycle. See the
[browser API](browser.md) for reader configuration.

| Capability | Rust and Go through purego | JavaScript |
|---|---|---|
| Static BM25, fields, fuzzy and fusion | Lazy, budgeted, automatic and eager readers | Published plans through `createReader` |
| Static cache management | Inspect charges, trim idle objects and share a pool | Observe cache events, clear, refresh or dispose |
| Mutable scan, terms, trigram, equality and vector search | Primary data stays resident. Optional derived indexes can have a budget. | Host-side operation |

When adding a Rust capability, expose it through Go in the same change.
For published data or query behaviour shared with the browser, update the
JavaScript reader and types, regenerate embedded assets and run the same
fixtures across all applicable SDKs. Keep residency independent of engine
choice. A change of policy must preserve results or report a resource error.

## Choose a reader

| Workload | Go | Rust |
|---|---|---|
| Occasional query | `OpenLazy` | `Reader::open` |
| Repeated queries, enough space for all objects | `OpenWithMode` with `Eager` | `Reader::into_eager` |
| Unknown collection size, allow reads during open | `OpenAuto` or `OpenAutoSource` | `StaticSnapshot::open_auto` then `reader` |
| Repeated queries with limited cache space | `OpenBudgeted` or `OpenBudgetedSource` | `StaticSnapshot::open` then `reader` |

Keep one reader per authorised immutable generation. The manifest stays
compiled. On a miss, the backing store supplies a complete object. The cache
retains decoded postings, fuzzy dictionaries, external metadata columns and
cards. It evicts the least recently used idle objects. An oversized object
or one that cannot fit beside pinned entries is used for the query and
bypasses retention. To bound time spent scanning busy objects under the
cache lock, admission also bypasses retention after encountering 64 pinned
entries. A failed admission leaves idle objects in place. Explicit trimming
still checks the whole cache. Concurrent misses on one snapshot share a successful
decode, even for objects too large to retain. Each caller pays its own query
byte charge. If loading fails, waiting queries retry using their own loader.
Callbacks run outside cache locks. Synchronous nested reads bypass waiting.
Avoid callbacks that wait on other threads querying the same snapshot.

**The byte limit covers estimated retained object charges.** It includes a
payload estimate, path and bookkeeping allowance. The manifest, allocator
overhead, concurrent decoding, query-local data, results and filesystem page
cache are separate. A zero limit keeps only the compiled manifest between
queries. Each snapshot has its own limit. To also cap retention across
snapshots and [resident indexes](benchmarks/resident-memory.md), pass the
same pool to each reader. For example, in Go use
`pool := search.NewMemoryBudget(64 << 20)` and pass
`search.CacheOptions{Limit: 32 << 20, Shared: pool}` to
`search.OpenWithCache` or `search.OpenSourceWithCache`. Rust accepts
`StaticCacheOptions { limit: 32 << 20, shared: Some(pool.clone()), automatic: false }`
in `StaticSnapshot::open_with`, where the pool is an `Arc<MemoryBudget>`.
Readers only evict their own entries. When another reader holds the available
space, queries can bypass retention. Trimming or dropping a snapshot releases
its retained charges. The pool shares accounting only, keeping objects isolated.

A publication larger than the cache can work if its manifest and individual
query working sets still fit. Existing object and query resource limits
continue to apply on hits and misses. An oversized query can return a limit
error. The reader does not truncate candidates to fit the cache.

## Separate retention and static query budgets

Use a shared pool to stop static cache entries from taking the entire
allowance for resident acceleration, or vice versa. The pool below can
retain 96 MiB in total. Each category can use up to 64 MiB. Neither
category can evict the other's objects. A separate 36 MiB workspace admits
four concurrent static queries at 9 MiB apiece, even if retention is full.

```go
pool := search.NewResources(search.ResourceLimits{
    Retained: 96 << 20, StaticCache: 64 << 20, Derived: 64 << 20,
    Queries: &search.StaticQueryLimits{
        Workspace: 36 << 20, Decoded: 8 << 20, Results: 1 << 20,
    },
})
reader, err := search.OpenWithCache(fsys, "manifest.json", search.CacheOptions{
    Limit: 32 << 20, Shared: pool,
})
if err != nil { return err }
defer reader.Close()
usage, err := pool.Usage()
if err != nil { return err }
log.Printf("cache %d, derived %d, reserved %d", usage.StaticCache,
    usage.Derived, usage.Decoded + usage.Results)
```

Pass the same pool to `indicis.ResidentOptions.Shared` for a resident
index or host view. In Rust, pass clones of this pool to
`StaticCacheOptions.shared` and `Resident::with_budget`.

```rust
use indicis::{MemoryBudget, ResourceLimits, StaticQueryLimits};
use std::sync::Arc;

let pool = Arc::new(MemoryBudget::with_limits(ResourceLimits {
    retained: 96 << 20, static_cache: 64 << 20, derived: 64 << 20,
    queries: Some(StaticQueryLimits {
        workspace: 36 << 20, decoded: 8 << 20, results: 1 << 20,
    }),
}));
assert_eq!(pool.usage().static_cache, 0);
```

- A zero retention ceiling disables that category. Objects can bypass the
  cache and automatic resident plans can scan without derived indexes.
- Omit `Queries` (`None` in Rust) to keep the existing query limits. When
  configured, both per-query amounts must be positive and fit together in
  the remaining workspace. Admission is immediate. Insufficient space
  returns `search.ErrLimit` or `Error::Limit` without a partial page.
- Decoded bytes include cache hits and are capped at the existing 64 MiB
  input limit. Fusion branches share one reservation. Result charges include
  the native match structure, ID bytes and estimated card payload.
- `Used` counts retention and builds. `Usage` also reports active query
  reservations. Reservations end when native query execution returns,
  including on failure. Caller-owned results are outside the pool.

These are logical byte limits. They exclude manifest loading, automatic
preload workspace, resident base records, resident query execution, score
accumulators, allocator overhead and host or ABI copies. They cannot guarantee
an RSS ceiling. The JavaScript reader has its own cache lifecycle.

## Let the reader choose retention

Supply a cache budget in bytes. Automatic mode never guesses how much RAM
the host can spare. It reports its effective selection through `stats().mode`
in Rust and `CacheStats().Mode` in Go (check the error first).

| Mode | What happens at open |
|---|---|
| `lazy` | Zero budget compiles only the manifest. |
| `budgeted` | A small budget skips preload or keeps a partial working set. Further queries populate the cache on demand. |
| `full` | All query objects fit. Queries reuse the decoded data without backing reads until a trim. |

The reader skips speculative loads when 192 bytes per document (the cache
entry bookkeeping allowance) would exceed the budget. Otherwise it loads
projection lengths, postings, fuzzy dictionaries, fragment routes and cards.
It stops before evicting an earlier entry. The final object may be decoded
and discarded. The 256 MiB logical preload ceiling also selects budgeted
mode if exceeded. Ordinary per-query limits still apply. Missing or malformed
objects found during preload can fail open. Use explicit budgeted mode for a
remote store when startup requests are expensive.

Keep the loader available. Trimming a full snapshot can switch it to budgeted
mode. Automatic preload covers search objects only. Use the explicit eager
reader for detached operation or validation of separate passage objects.

```go
r, err := search.OpenAutoSource(get, "manifest.json", 8<<20)
if err != nil { return err }
defer r.Close()
stats, err := r.CacheStats()
if err != nil { return err }
fmt.Println(stats.Mode, stats.Used, stats.Pinned, stats.Decoded)
```

```rust
let snapshot = indicis::StaticSnapshot::open_auto(|p| site.open(p), "manifest.json", 8 << 20)?;
let reader = snapshot.reader(|p| site.open(p));
let hits = reader.query("rust", 10, "default")?;
println!("{:?} {} hits", snapshot.stats().mode, hits.len());
```

Pinned bytes are a subset of used charges held by active references.
Reading stats scans the retained entries. Decoded bytes count successful
object loads, including preloads and bypasses, excluding cache hits and
the manifest. Compressed transfer sizes and process RSS are separate.

## Try the same site with Go and Rust

From the repository root, use a fresh destination. The demo has a plan named
`combined`. Use `default` for a single-engine v1 site.

```sh
bun run smoke --compact --out target/budget-site
printf '["rust","rust","browser"]' | cargo run --quiet --release -p static-example --example reader_modes -- target/budget-site budget-65536 1
(cd examples/static/go && printf '["rust","rust","browser"]' | CGO_ENABLED=0 go run ./cmd/reader-modes ../../../target/budget-site budget-65536 1)
```

The example workers use the default plan and return JSON with timings in
nanoseconds, result pages and cache counters. Compare with `lazy` and `eager`.
For a long-running Go service, retain the reader across requests.

```go
func querySite(root string) error {
    r, err := search.OpenBudgeted(os.DirFS(root), "manifest.json", 64<<20)
    if err != nil { return err }
    defer r.Close()
    for _, q := range []string{"rust", "rust", "browser"} {
        hits, err := r.Query(q, 10, "combined")
        if err != nil { return err }
        fmt.Println(q, len(hits))
    }
    stats, err := r.CacheStats()
    if err != nil { return err }
    fmt.Println(stats.Used, stats.Limit, stats.Hits, stats.Misses)
    _, err = r.TrimCache()
    return err
}
```

Import `fmt`, `os` and `github.com/jmylchreest/indicis/go/search`. Use
`os.DirFS` only with trusted roots and symlinks. The
[Rust worker](../examples/static/examples/reader_modes.rs) confines reads
with a capability directory.

```rust
use cap_std::fs::Dir;
use indicis::StaticSnapshot;

fn query_site(site: &Dir) -> Result<(), indicis::Error> {
    let snapshot = StaticSnapshot::open(|p| site.open(p), "manifest.json", 64 << 20)?;
    let reader = snapshot.reader(|p| site.open(p));
    for query in ["rust", "rust", "browser"] {
        let hits = reader.query(query, 10, "combined")?;
        println!("{query} {}", hits.len());
    }
    let stats = snapshot.stats();
    println!("{} / {} bytes", stats.used, stats.limit);
    snapshot.trim();
    Ok(())
}
```

Both Rust callbacks must resolve the same immutable root. Rebinding to a
different user or generation would mix cached data and new reads. Trimming
releases idle entries. Active queries can retain data or admit new entries.

## Back the index with Bolt

Run the [complete bbolt example](../examples/bolt/main.go) with Go 1.26 or
later. Its dependencies are isolated in the example module.

```sh
(cd examples/bolt && CGO_ENABLED=0 go run .)
```

The example writes two generations, opens a reader on each, then makes the
first query on both after switching the active pointer. The old reader still
finds document a and the new one finds b. Each second query reuses the cache.

A host that already has a Bolt bucket per generation can start with this
adapter. Here `generation` names a top-level bucket. The runnable example
uses nested buckets below `search`.

```go
func openGeneration(db *bolt.DB, generation string) (*search.Reader, error) {
    get := func(path string) ([]byte, error) {
        var data []byte
        err := db.View(func(tx *bolt.Tx) error {
            bucket := tx.Bucket([]byte(generation))
            if bucket == nil { return fs.ErrNotExist }
            v := bucket.Get([]byte(path))
            if v == nil { return fs.ErrNotExist }
            data = bytes.Clone(v)
            return nil
        })
        return data, err
    }
    return search.OpenBudgetedSource(get, "manifest.json", 8<<20)
}
```

The loader must support concurrent calls. Copy borrowed values inside the
transaction. Never look up the active generation on each miss. Use a new
bucket for each publication and store complete Indicis objects under their
original relative paths. For large builds, write batches to a staging bucket
and publish the active pointer only after the manifest is committed and the
new reader has been validated. Drain old requests before reclaiming buckets
or closing Bolt. When permissions change, stop serving the old scope immediately.

An existing application can keep its primary records in separate buckets.
The object loader reads index objects, not arbitrary application records.
Rebuilding a generation remains necessary for edits. Published fields and
metadata are visible to readers. Do not use post-ranking filtering as an
authorisation boundary.

## Measure the trade-off

`bun run bench:publication` compares eager, lazy, budgeted and automatic readers.
Both cache policies run at 16 KiB and 256 KiB. An 8 MiB automatic run checks
full retention on the supplied corpora.
For the 4,096-document v3 publication with external metadata, the benchmark
also runs at 1%, 5%, 10%, 25%, 50% and 100% of the charge observed after
automatic full retention and six queries. Each budgeted reader starts empty.
The denominator includes preloaded objects that the queries may never request.
A 100% budget therefore need not fill the cache. The benchmark checks that
Rust and CGO-disabled Go agree on cache statistics for every native mode.

The modular JavaScript reader runs the same v2 and v3 queries under Bun with
local file responses. It reports requests, object bytes and cache events.
The harness compares IDs, order, scores (within 1e-9), titles and URLs with
Rust lazy v2. JavaScript timing includes manifest description during open.
Run `bun run bench:publication --full` for repeat p99. Raw observations are
in `target/matrix/reader-modes.json`. These timings exclude network latency.

The report includes a broad query alongside selective queries.
Check bypasses and evictions when latency rises. Frequent bypasses suggest
that objects exceed the budget or that concurrent readers pin available space.
Observe process RSS separately before setting a production budget.

To exercise contention, run the following from the repository root.

```sh
cargo test --release -p indicis --lib pinned_contention -- --ignored --nocapture
```

Four workers issue 2,000 misses in total while 1,024 entries stay pinned.
The test reports elapsed time and checks that every miss bypassed retention.
Compare repeated runs on the same machine.

## Broad queries

A limited single-stage BM25 query with up to 256 expanded terms and strictly
ID-sorted posting lists merges in ID order. It keeps one cursor per term and
at most twice the requested number of completed scores. It still checks each
posting and applies predicates before selection. Decoded objects, metadata
and returned cards have separate costs. Unsorted historical lists, wider
expansion, unlimited queries and fusion use exhaustive accumulation.
