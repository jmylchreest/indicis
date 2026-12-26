# Indicis

Indicis is an embeddable, multi-language search engine built to run inside your application with no search service to operate. A single Rust core owns indexing, retrieval, ranking and resource accounting, exposed natively to Rust, to Go via `purego` without CGO, and to JavaScript through portable static publications. Storage, mutability and per-index residency are independent choices, so you can tune memory budgets or swap backends without changing query semantics or silently losing accuracy.

## Engines, ranking and residency

- **Modular engines:** enable only what you need across `scan`, `trigram`, `equality`, `terms`, `bm25`, `bm25f`/fields, literal, syntax/OR, fuzzy, subsequence and exact vector search. Stable identifiers and versioned formats keep publications compatible while sharing documents, metadata and tokenisation wherever possible.
- **Ranking, fusion and custom providers:** configure field weights, boosts, recency and metric ordering, combine rankings on one collection with fusion (`rrf-v1`, `weighted-rrf-v1`, `sum-v1`, `max-v1`), or plug in application-defined Rust [extractors, rerankers and snippet providers](docs/extraction.md#rust-providers).
- **Federated search:** interleave results across independent collections while keeping scoring collection-local and authorisation caller-owned.
- **Optional per-index residency:** run each collection as `lazy`, `budgeted`, `full` or `automatic` under a shared `MemoryBudget` that tracks primary pages, derived indexes, static caches, workspace and results separately. Under memory pressure Indicis pages, evicts, streams or returns an explicit resource error instead of altering accuracy.
- **Mutable stores and online compaction:** commit incremental updates with copy-on-write generations, refresh readers while reusing unchanged content-addressed pages, and compact fragmented buckets without blocking active snapshots.
- **Flexible storage:** keep indexes in memory, on a local filesystem, behind an immutable object loader, or inside host-managed storage such as Bolt.

## Try it

From a checkout with Rust 1.89 or newer, run the [search example](crates/indicis/examples/search.rs).

```sh
cargo run --locked -p indicis --example search
```

It prints `deploy`. The query `prod ctl` matches `kubectl logs -n production` because both fragments occur in the command, in either order. Literal searches are case-sensitive.

## Use it in Rust

Add Indicis to your application's `Cargo.toml`.

```toml
[dependencies]
indicis = "0.2.0"
```

```rust
use indicis::{Index, Record, Request};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut index = Index::default();
    index.upsert(Record::new("work", "deploy", "kubectl logs -n production"))?;

    let query = Request::literal("prod ctl");
    let results = index.search(&query, |source, _| source == "work")?;
    for hit in results.hits {
        println!("{}", hit.id);
    }
    Ok(())
}
```

The callback decides which records the caller may search. Use the returned IDs to fetch the original content.

For durable collections with selectable residency (`Lazy`, `Budgeted`, `Full` or `Automatic`), use `CollectionReader::open` in Rust or `indicis.Open` in Go. See the [residency architecture](docs/residency-architecture.md) for the capability matrix across readers.

## Publish a static index in Go

Static site search uses the same engine core as live local indexes. Build portable publications with BM25, weighted fields, equality filters, typo-tolerant trigrams, fusion plans and optional passages, then serve the generated files alongside your site. The browser reader fetches only the shards needed as you type.

Use `go/search` for the [embedded Rust engine](docs/embedded.md#embedded-rust-with-cgo-disabled)
and the [separate Go asset module](docs/browser.md#embed-in-a-publisher) for
browser files. The example uses the unreleased module split. See the
[local module replacements](examples/static/go/go.mod) to try it from a checkout.

```go
package main

import (
    "log"

    assets "github.com/jmylchreest/indicis/embed/go"
    "github.com/jmylchreest/indicis/embed/go/engines"
    "github.com/jmylchreest/indicis/go/search"
)

func main() {
    docs := []search.Doc{
        {ID: "deploy", URL: "/deploy/", Title: "Deployment guide", Body: "Rollback a release"},
    }
    dst := search.DirWriter("public/search")
    opts := search.BuildOptions{AnalyserID: search.Simple2ID}
    manifest, err := search.Build(docs, dst, opts)
    if err != nil {
        log.Fatal(err)
    }
    files, err := assets.FromManifests(engines.All, manifest)
    if err != nil {
        log.Fatal(err)
    }
    for name, data := range files {
        if err := dst.Put(name, []byte(data)); err != nil {
            log.Fatal(err)
        }
    }
}
```

Serve the returned files together under a versioned directory in production.
For a single script, use `assets.Standalone()` and import `search.js` instead.

Only publish public content. Distribute the [browser licence](embed/go/LICENSE) with the module. Go can also [query the index](docs/static.md#loading-shards) with `search.OpenLazy` or `search.Open`.

### Read the index in Rust

Run this from the directory containing `public/`. The reader opens the manifest and fetches the files it needs for the prefix `roll`.

```rust
use indicis::Reader;
use std::{fs::File, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new("public/search");
    let reader = Reader::open(|file| File::open(root.join(file)))?;
    for hit in reader.search("roll", 5, false)? {
        println!("{}", hit.card.title);
    }
    Ok(())
}
```

### Search in JavaScript

Serve `public/` as your site root. Run this in a browser module. Both readers print `Deployment guide`.

```js
import { createReader } from '/search/reader.js';

const reader = createReader({ base: '/search/' });
for (const hit of await reader.query('roll', 5)) {
  console.log(hit.title);
}
```

Try the [multi-engine example](examples/static/README.md) to compare BM25, weighted fields and reciprocal rank fusion. The [modular browser reader](docs/browser.md) loads only the selected engines.

## How does this compare?

| Solution | Deployment model | Languages | Primary strength | Where Indicis differs |
| --- | --- | --- | --- | --- |
| **SQLite FTS5** | Embedded C library | Many (via C/CGO bindings) | Mature full-text inside an existing SQLite DB | One Rust core with no CGO in Go, exact budgeted residency, vector/fusion composition and portable browser static indexes |
| **Tantivy** | Embedded Rust library | Rust (Python/etc. bindings) | High-throughput inverted full-text search | Adds Go `purego` (no CGO), portable JS static publications, caller-owned per-record auth callbacks and selectable residency |
| **Bleve** | Embedded Go library | Go | Full-featured Go text indexing | Shares one exact Rust engine across Rust, Go and JS with strict memory budgets, copy-on-write generations and built-in fusion |
| **Meilisearch** | Standalone server (HTTP) | Any over HTTP | Turnkey hosted or self-hosted search API | Runs in-process with no daemon, network hop or separate sync pipeline, and supports static-file hosting |
| **Pagefind / Lunr** | Build-time static JS | JS / browser | Easy client-side website search | Uses the same engine as live local/server indexes, adding BM25F, equality filters, fusion and typed query plans |
| **Elasticsearch / OpenSearch** | Distributed cluster | Any over HTTP | Multi-node sharding, replication and petabyte analytics | Different category: use those for distributed clusters; use Indicis for embedded, single-process or static search |

## Benchmarks

The [engine matrix](docs/benchmarks/regression.md#engine-matrix) compares Rust and Go across six synthetic corpora. The [paired benchmark workflow](.github/workflows/benchmarks.yml) compares `main` and release tags against the most recent preceding stable release on the same Linux runner.

### Containerised apples-for-apples: Indicis vs Tantivy (Rust)

Each mode ran inside a fresh, equal-sized Podman container (`--cpus=2 --memory=1g --memory-swap=1g --network=none`, `debian:trixie-slim`) at commit `4087c2a` on 5,000 rows with 100 labelled queries and exact parity checks. Full reproduction steps and raw JSONL: [docs/benchmarks/comparison.md](docs/benchmarks/comparison.md) and [benches/results/container-tantivy.jsonl](benches/results/container-tantivy.jsonl).

| Mode | Build (ms) | Reopen (ms) | Edit (ms) | Compact (ms) | Disk (B) | Warm p50 (µs) | Warm p95 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Indicis (`scan`) | 19.88 | 3.04 | 2.31 | 21.03 | 210,726 | 22.5 | 34.9 |
| Indicis (`trigram`) | 21.98 | 8.74 | 1.87 | 35.02 | 210,726 | 12.6 | 14.0 |
| Indicis (`identifier` prepared) | 13.82 | 11.42 | 1.83 | 31.21 | 211,203 | 23.5 | 27.7 |
| Tantivy 0.27.0 | 13.85 | 0.32 | 4.22 | 7.26 | 111,449 | 1.1 | 3.6 |

### Resident retrieval (exact parity verified against scan)

From [docs/benchmarks/resident.md](docs/benchmarks/resident.md) (5,164 records, Linux amd64, p50 / p95 in microseconds, 51 samples per cell).

| Language | Profile | Query | Scan (µs) | Automatic (µs) |
| --- | --- | --- | ---: | ---: |
| Rust | Weighted | Selective | 1,226.2 / 1,484.5 | 11.9 / 12.7 |
| Rust | Weighted | Miss | 937.9 / 1,045.6 | 7.6 / 8.1 |
| Rust | Analysed | Selective | 11,326.9 / 12,261.0 | 31.6 / 33.1 |
| Go (`purego`, no CGO) | Weighted | Selective | 1,190.7 / 1,288.3 | 17.3 / 22.1 |
| Go (`purego`, no CGO) | Weighted | Miss | 980.1 / 1,085.7 | 12.3 / 15.4 |
| Go (`purego`, no CGO) | Analysed | Selective | 10,437.0 / 11,720.6 | 38.6 / 73.5 |

### Local search comparison (1M records)

From [docs/benchmarks/comparison.md](docs/benchmarks/comparison.md) (Linux amd64 session medians; note that the interfaces and storage contracts differ, and containerised apples-for-apples reruns are tracked separately).

| Engine and interface | Common (ms) | Rare (ms) | Missing (ms) | Directory (MB) | Build (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Indicis ranked binary CLI | 645.42 | 0.59 | 0.026 | 10.60 | 18.46 |
| Indicis paged timeline (fresh CLI) | 5.60 | 9.07 | 5.40 | 6.07 | n/a |
| SQLite FTS5 in process | 0.32 | 0.04 | 0.033 | 44.52 | 5.89 |
| Tantivy in process | 18.88 | 0.10 | 0.097 | 15.44 | 3.70 |
| Meilisearch loopback | 3.04 | 1.50 | 1.532 | 467.43 | 19.69 |

### Static reader (1,000 pages)

The [Go benchmark](go/search/reader_test.go) searches 1,000 synthetic pages for `roll` and returns five hits with both readers using the same files in memory.

| Go static reader | Open and search | Search again |
| --- | ---: | ---: |
| Lazy | 3.96 ms | 2.80 ms |
| Eager | 15.80 ms | 0.64 ms |

These historical measurements predate the migration to Rust. See the [reproduction steps](docs/benchmarks/provider-benchmarks.md#go-reader-modes) and [browser measurements](docs/benchmarks/provider-benchmarks.md#static-readers).

### All benchmark reports

- [Local search comparison](docs/benchmarks/comparison.md)
- [Resident retrieval](docs/benchmarks/resident.md) and [resident memory](docs/benchmarks/resident-memory.md)
- [Adaptive resident](docs/benchmarks/adaptive-resident.md) and [restart reuse](docs/benchmarks/resident-restarts.md)
- [CPU profiles](docs/benchmarks/cpu.md), [codecs](docs/benchmarks/codecs.md) and [fresh processes](docs/benchmarks/fresh.md)
- [Mutable stores](docs/benchmarks/mutable.md), [maintenance](docs/benchmarks/maintenance.md) and [soak](docs/benchmarks/soak.md)
- [Regression matrix](docs/benchmarks/regression.md) and [provider benchmarks](docs/benchmarks/provider-benchmarks.md)

## Used by

- **[Colophon](https://colophon.blog)** (static site generator and portable website search)
- **[Recursh](https://github.com/jmylchreest/recursh)** (local command and history search)
- **[Aide](https://jmylchreest.github.io/aide/)** (planned: code, memory and findings search)

## Choose a guide

| I want to... | Start here |
| --- | --- |
| Search a website with Go or JavaScript | [Static search](docs/static.md) |
| Fuse engine rankings or federate collections | [Fusion and federation](docs/composition.md) |
| Filter records or combine text and vectors | [Local search](docs/usage.md) |
| Find the newest matching commands | [History indexes](docs/segments.md) |
| Save an index and update it over time | [Embedded storage](docs/embedded.md) |
| Understand residency and unified readers | [Residency architecture](docs/residency-architecture.md) |
| Add an extractor, reranker or snippet provider | [Rust providers](docs/extraction.md#rust-providers) |

**Before indexing sensitive data**, read the [privacy guide](docs/privacy.md). The CLI writes unencrypted files and does no automatic secret scanning. Anyone who can fetch a static index can read its published content.

Indicis is experimental. See the [documentation](docs/README.md), [changelog](CHANGELOG.md) and [contributing guide](CONTRIBUTING.md).

### Disk-backed weighted literal search

Call `Database::publish_postings` (Go `PublishPostings`) to opt in. For a
multi-field collection, IMFP v1 stores a sorted dictionary of three-byte
windows and delta-coded, one-based row numbers per bucket. A row occurs
once per window even if several weighted fields contain it. Intersecting up
to twelve short lists rejects impossible blocks. The normal verifier still
checks field boundaries, permissions, filters, complete terms and ranking.
Terms shorter than three bytes contribute no windows. Requests without a
usable window, analysed fields, syntax, vector and subsequence plans fall
back to normal paged execution.

The primary text format remains IPST. Existing primary-only segments in
multi-field stores are ignored until republished. Mutations invalidate
changed buckets. One bucket must fit the storage object limit. The cache
budget bounds retained segments, not transient decoding or process RSS.
Older paged readers ignore postings for multi-field queries.

The uncompressed IMFP v1 payload starts with ASCII `IMFP`, byte 1, then
the row and dictionary counts as little-endian u32 values. Each dictionary
entry contains three raw bytes in ascending lexicographic order and a
little-endian u32 absolute end offset. Lists start after the dictionary
and end exactly at the payload boundary. Each list encodes increasing
one-based row numbers as unsigned LEB128 deltas from zero. The existing
posting compression flag and 64 MiB object limit apply.

### Selective reads for weighted postings

When a bucket's posting lists exceed 128 KiB, publication writes IMFP v2.
The root holds a sorted dictionary and the hashes of independent 128 KiB
pages of delta-coded row IDs. Each page uses the collection codec. Readers
check the root digest, skip missing grams without touching list pages, and
fetch and verify only the required pages starting with short lists. Sparse
candidates can go directly to exact verification. The posting cache retains
dictionaries, while list buffers are transient. Retention follows the live
and leased roots. Collection removes retired `plist-` objects.

Readers still accept inline v1. Explicit publication upgrades large inline
segments. Upgrade readers before publishing v2. Earlier experimental readers
that only understand IMFP v1 cannot decode v2.

The v2 directory uses the same offsets into the logical uncompressed
stream. Replace the inline lists with one 32-byte SHA-256 digest per
128 KiB list page, in page order. Each digest covers the stored page
bytes and gives its lowercase hexadecimal name after the `plist-` prefix.
Only the final page may be shorter. The root compression flag covers
both the directory and its pages.

### Observing a search

Use `CollectionReader::search_with_diagnostics` or Go
`CollectionReader.SearchWithDiagnostics` with the matching native build.
The call runs the query once. Full mode returns resident engine selection,
fallback and execution counters. Paged modes report the effective residency,
published segments, posting object reads (including list pages) and dictionary cache hits, buckets restricted
or rejected, blocks visited or skipped, primary page activity and retained
bytes. Empty fallback means the plan permits posting lookups. Check `used`
for actual restrictions, especially on partially indexed generations.

Keep counters within a trusted administrative boundary. They omit input
values but pre-verification candidates can include inaccessible records.
Existing search calls keep their original wire format.

## Licence

Original Indicis work uses the [MIT licence](LICENSE). The Colophon-derived components retain [Apache-2.0](go/search/LICENSE). See [NOTICE](NOTICE) for the file list.
