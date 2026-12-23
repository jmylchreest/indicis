# Residency architecture and capability matrix

Indicis separates four concerns so consumers can change memory budgets or storage backends without changing retrieval engines or query semantics:

| Concern | Choices |
| --- | --- |
| Retrieval | `Scan`, `Trigram`, `Equality`, `Terms`, `BM25`, `BM25F`, fields, literal, vector, fusion |
| Storage | Memory, filesystem (`FileStore`), immutable object loader, host-managed storage |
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

Snapshot of `main` at `7736abd` (with PR #88 addressing PR #87 review findings):

| Surface | Storage | Residency | Mutability | Engines / Plans | Gaps vs. target |
| --- | --- | --- | --- | --- | --- |
| `Index` | Memory | Full | Mutable (copy-on-write snapshot clone) | Full query contract (literal, syntax, analyser, fuzzy, subsequence, filters, facets, aggregate, vector, hybrid, context, explain) | No budgeted residency or derived postings |
| `Resident` | Memory (from `Batch` or `Database`) | Derived budget (`ResidentOptions` + `MemoryBudget.derived`) | Immutable; `edited_until` / `Publish` reuses unchanged chunks | `Scan`, `Trigram`, `Equality`, `Terms`, prepared token caches, syntax/OR, fuzzy, vector | Base primary records remain resident; no disk paging |
| `Database` | `FileStore` / `Storage` (exclusive lease) | `Options::cache_blocks` for raw blocks; resident view materialised for non-direct plans | Mutable (`commit`, `compact`, `recover`, `collect`, `pin`) | Direct literal/vector-only on binary blocks; falls back to full `Index` view otherwise | Loads full view for non-direct plans; full manifest in RAM |
| `PagedReader` | `FileStore` / `Storage` (exclusive lease) | Lazy (`0`), budgeted LRU, shared `MemoryBudget.primary` | Read-only pinned generation | Direct single-text literal (`Relevance`/`Recent`, filters, facets, aggregate, select) and exact vector-only on binary blocks | Rejects `syntax`, `analyser`, `fuzzy`, `subsequence`, `highlight`, `explain`, `context`, `stats`, `group`, multi-field weights, hybrid, legacy JSON blocks; manifest remains resident; partial workspace accounting |
| `StaticSnapshot` | Host object loader / filesystem | Lazy, budgeted, full, automatic (`StaticCacheOptions` + `MemoryBudget.static_cache` + `StaticQueryLimits`) | Immutable | Static `v1`/`v2`/`v3`: BM25, BM25F/fields, `identifier-1`, pre-ranking equality, fuzzy, fusion | Large manifests remain resident; read-only |
| `Segments` | Filesystem (`INDP` v1–v4) | Paged independent chronological base + deltas | Append-only + explicit prune | Strict literal newest-first pages | Separate history contract |
| JS `Reader` | Fetch / caller transport | Browser cache scoped to reader generation | Immutable | Static `v1`/`v2`/`v3` + lazy text tools | Browser-only portable consumer |

## Resource accounting categories

`MemoryBudget` must account separately for each category. A cache byte ceiling alone does not bound process RSS.

| Category | Current `ResourceUsage` field | Status |
| --- | --- | --- |
| Primary records and metadata | `primary` (decoded primary blocks only) | Manifest/directory metadata not yet paged or charged |
| Derived indexes and prepared structures | `derived` | Accounted for `Resident` and in-progress builds |
| Static object cache and pinned entries | `static_cache` | Accounted for `StaticSnapshot`; pinned entries tracked per snapshot |
| Decoding and active query workspace | `decoded` (static reservations only); per-query `workspace` estimate on `PagedReader` | Needs unified cross-reader workspace accounting covering decoding, analytics and broad-query buffers |
| Results and aggregation | `results` (static reservations only) | Needs coverage across paged and mutable readers |

Memory pressure must preserve exact scores, filters, tie ordering, totals and completeness, or return an explicit resource error (`Error::Limit` / `ErrLimit`) with no partial response.

## Target unified contract (illustrative)

Rather than adding a new public reader per engine, converge on a single policy-configured reader in Rust and Go purego:

```go
// Illustrative target API — not yet the current surface.
reader, err := indicis.Open(ctx, storage, indicis.Options{
    Engines:   engines.BM25 | engines.Trigram,
    Residency: residency.Budgeted,
    Budget:    256 << 20,
})
```

Existing entry points (`Index`, `Resident`, `Database`, `PagedReader`, `StaticSnapshot`) remain supported while capabilities migrate behind shared Rust execution paths.

## Remaining increments for #77

1. **Pageable metadata** — Measure manifest and per-block descriptor growth; if justified, introduce a small generation root pointing to immutable verified directory pages with bounded/pinned metadata accounting while keeping `v1`/`v2`/`v3` stores, pruning and rollback readable.
2. **Broaden exact paged execution** — Reuse shared Rust matching, scoring and filtering for equality-filtered terms and trigram candidates, then syntax/OR, fuzzy, compound queries, BM25/BM25F, fields and fusion parity. Never silently materialise a full resident view.
3. **Bounded broad-query execution** — Account separately for decoding, active cross-reader workspace, results and aggregation. Prefer bounded exact streaming; evaluate opt-in private spill with quota, cancellation and cleanup where unavoidable.
4. **Mutable residency and snapshot reuse** — Reuse immutable generations and unchanged pages across commits with explicit reader lifetimes, invalidation, authorisation changes, concurrent load coalescing and compaction under tight shared budgets. Include a host-managed storage example.
5. **Unified reader API and continuous benchmarks** — Consolidate public reader configuration across Rust and Go purego (updating JS/types/embedded assets where portable formats or semantics change). Measure open, first/warm p50/p95/p99, throughput, allocations, peak/steady RSS, reads, hits, evictions, retained/pinned bytes and update costs across budget ratios (`0`, `<1 block`, `>RAM`).
