# Residency architecture and capability matrix

Indicis separates four concerns so consumers can change memory budgets or storage backends without changing retrieval engines or query semantics:

| Concern | Choices |
| --- | --- |
| Retrieval | `Scan`, `Trigram`, `Equality`, `Terms`, `BM25`, `BM25F`, fields, literal, syntax, fuzzy, subsequence, vector, fusion |
| Storage | Memory, filesystem (`FileStore`), immutable object loader, host-managed storage (e.g. Bolt) |
| Residency | Lazy, budgeted, full, automatic |
| Mutability | Immutable snapshots, incremental updates |

## One engine across languages

```mermaid
flowchart TD
    core["Rust core (retrieval, ranking, indexing, resource management)"]
    core --> rust["Rust API"]
    core --> abi["Native ABI (versioned C ABI)"]
    core --> portable["Portable index formats (v1/v2/v3)"]
    abi --> go["Go purego (CGO_ENABLED=0)"]
    portable --> js["JavaScript consumer reader"]
```

- Rust owns retrieval, ranking, indexing, format validation and resource accounting.
- Go exposes the Rust engine through purego with embedded native libraries and no CGO requirement.
- JavaScript reads portable static publications with equivalent ranking and text-tool semantics.
- Project-owned fixtures and benchmarks enforce parity across SDKs.

## Current capability matrix

Snapshot of `main` at `66cc75d` (after PRs #88–#101):

| Surface | Storage | Residency | Mutability | Engines / Plans | Notes |
| --- | --- | --- | --- | --- | --- |
| `CollectionReader` / Go `indicis.Open` | `FileStore` / `Storage` | `Lazy`, `Budgeted`, `Full`, `Automatic` | Mutable via `refresh()` (reuses unchanged pages/chunks) | Unified entry point over `PagedReader` and `Database` + `Resident` | Go wired via native `open_unified` (#101); `Automatic` keeps version 2 and 3 roots paged |
| `Index` | Memory | Full | Mutable (copy-on-write snapshot clone) | Full query contract (literal, syntax, analyser, fuzzy, subsequence, filters, facets, aggregate, vector, hybrid, context, explain) | No budgeted residency or derived postings |
| `Resident` | Memory (from `Batch` or `Database`) | Derived budget (`ResidentOptions::all` / `with_engines` + `MemoryBudget.derived`) | Immutable; `edited_until` / `Publish` reuses unchanged chunks | `Scan`, `Trigram`, `Equality`, `Terms`, prepared token caches, syntax/OR, fuzzy, vector | Base primary records remain resident; no disk paging |
| `Database` | `FileStore` / `Storage` (exclusive lease) | `Options::cache_blocks` for raw blocks; `resident_with` for budgeted/configured views | Mutable (`commit`, `publish_directory`, `compact`, `recover`, `collect`, `pin`) | Direct literal/vector-only on binary blocks with version 2 and 3 `IDIR` v1 directory pages (#90, #93, #95) | `reload()` hydrates directory pages when refreshing `Full` views |
| `PagedReader` | `FileStore` / `Storage` (exclusive lease) | Lazy (`0`), budgeted LRU, shared `MemoryBudget.primary`, combined `dir_bytes` cap | Refreshable via `refresh()` (#96, Go parity) | Direct single-text, syntax, analyser, fuzzy, subsequence, multi-field weights, highlight spans, filters, facets, aggregate, select, vector-only (#92), [global ranking and explanations](ranked-batch.md) | Workspace bounds analytics, projection and spans (#94); `v2` refresh skips reading `dir-*` |
| `StaticSnapshot` | Host object loader / filesystem | Lazy, budgeted, full, automatic (`StaticCacheOptions` + `MemoryBudget.static_cache` + `StaticQueryLimits`) | Immutable | Static `v1`/`v2`/`v3`: BM25, BM25F/fields, `identifier-1`, pre-ranking equality, fuzzy, fusion | Large manifests remain resident; read-only |
| `Segments` | Filesystem (`INDP` v1–v4) | Paged independent chronological base + deltas | Append-only + explicit prune | Strict literal newest-first pages | Separate history contract |
| JS `Reader` | Fetch / caller transport | Browser cache scoped to reader generation | Immutable | Static `v1`/`v2`/`v3` + lazy text tools | Browser-only portable consumer |

## Resource accounting categories

`MemoryBudget` accounts separately for each category. A cache byte ceiling alone does not bound process RSS.

| Category | `ResourceUsage` field | Status |
| --- | --- | --- |
| Primary records and metadata | `primary` (decoded primary blocks); `dir_bytes` bounded within `PageOptions.cache` | Landed across #88, #96, #100 |
| Derived indexes and prepared structures | `derived` | Accounted for `Resident` and in-progress builds |
| Static object cache and pinned entries | `static_cache` | Accounted for `StaticSnapshot`; pinned entries tracked per snapshot |
| Decoding and active query workspace | `decoded` + per-query `workspace` | Covers analytics, projection and highlight spans (#94) |
| Results and aggregation | `results` | Accounted for static reservations and paged workspace |

Memory pressure preserves exact scores, filters, tie ordering, totals and completeness, or returns an explicit resource error (`Error::Limit` / `ErrLimit`) with no partial response.

## Unified reader contract

Both Rust (`CollectionReader::open`) and Go purego (`indicis.Open`) expose the same policy-configured surface:

```go
reader, err := indicis.Open(ctx, path, indicis.OpenOptions{
    Residency: indicis.ResidencyBudgeted,
    Engines:   indicis.AllResidentEngines(),
    Budget:    256 << 20,
    Workspace: 4 << 20,
})
```

Existing entry points (`Index`, `Resident`, `Database`, `PagedReader`, `StaticSnapshot`) remain supported behind the shared Rust execution paths.

## Completed increments for #77

1. **Pageable metadata** — `IDIR` v1 directory pages and `commit` v2 roots (#90), lazy per-bucket streaming in `PagedReader` (#93), Go `PublishDirectory` (#95), combined `dir_bytes` cache budget (#100).
2. **Broaden exact paged execution** — Shared `Plan::evaluate()` per decoded binary block for syntax, analyser, fuzzy, subsequence, multi-field weights, highlight spans and filtered/projected vector-only queries (#92).
3. **Bounded broad-query execution** — Workspace charging for analytics (`Accumulator::add_charged`), projection and highlight spans (#94).
4. **Mutable residency and snapshot reuse** — `PagedReader::refresh()` reusing unchanged `dir-*` and `block-*` pages with corrupt-commit preservation and Go parity (#96); `ResidentOptions::all`/`with_engines`, `Database::resident_with` and Go helpers (#97). Host-managed storage example in `examples/bolt/`.
5. **Unified reader API** — `Residency`, `OpenOptions` and `CollectionReader` in Rust and Go (#100), wired through native `open_unified` (#101).

## Budget-ratio measurements (`CollectionReader`)

Run on 2026-12-24 at `66cc75d` using [`residency_ratios.rs`](../crates/indicis/examples/residency_ratios.rs) inside a Podman container (`--cpus=2 --memory=1g --memory-swap=1g --network=none`, `docker.io/library/debian:trixie-slim`, 5,000 rows published as `version: 2` `IDIR`, 51 warm samples, exact parity verified across all modes). Raw data: [`benches/results/residency-ratios.jsonl`](../benches/results/residency-ratios.jsonl).

| Mode | Budget (B) | Open (µs) | First (µs) | Warm p50 (µs) | Warm p95 (µs) | Warm p99 (µs) | Refresh (µs) | Pool live (B) | Pool after drop |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `lazy` | 0 | 182 | 1,385 | 1,295 | 1,587 | 2,277 | 29 | 0 | 0 |
| `sub-block` | 4,096 | 68 | 1,659 | 1,310 | 1,837 | 2,374 | 27 | 0 | 0 |
| `budgeted-large` | 16,777,216 | 76 | 1,308 | 181 | 188 | 210 | 23 | 506,358 | 0 |
| `full-all-engines` | 16,777,216 | 12,557 | 71 | 27 | 30 | 33 | 24 | 1,749,673 | 0 |

Reproduce:

```sh
cargo build --release --locked -p indicis --example residency_ratios
podman run --rm --cpus=2 --memory=1g --memory-swap=1g --network=none \
  -v "$PWD/target/release/examples/residency_ratios:/bench:ro" \
  docker.io/library/debian:trixie-slim /bench
```
