# Indicis search roadmap

The embedded library stays synchronous and usable offline. The [usage guide](usage.md) documents the current API. Hosting is an optional way to store and query infrequently used indexes cheaply.

## Current capability

| Workload | Implemented | Next evidence or work |
| --- | --- | --- |
| Documentation | Lazy v1 reader and static writer, deterministic BM25 and prefix typo fallback | Broader corpus, Unicode version drift, bounded shared cache |
| Command history | Literal fragments, syntax, filters, [compact substring index](segments.md), grouping and deduplication | Measure [recent page](pages.md) performance under writer churn, incremental summary maintenance and encrypted replication |
| Application search | [Field policies, UTF-8 spans, context scoring and ranked cursors](ranked.md) | Labelled relevance trials and optional linguistic processing |
| Replication | Immutable source replacement, revision requirements, cancellation and invalidation | Caller integration, persistent revision floors, partial coverage reporting and purge propagation |
| Resident search | [Immutable authorised views](resident.md), persisted per-block terms, native Go handles | [Time pruning and compact fragment bitmaps](fresh.md) now cover one-shot reads. Measure filtered queries, refresh under churn and high-entropy fragments |
| Vectors | Exact cosine, dot and L2 with weighted rank fusion and a dense resident path for exact vector-only requests | Labelled recall benchmarks before approximate retrieval or reranking |
| Analytics | Counts, distinct text, groups, numeric distributions, facets and nested buckets | Mergeable streaming statistics |
| Developer tools | Local CLI, immutable diagnostic snapshots, paged bases, selective compaction, explicit recovery, Go subprocess and native batches | Cross-platform linking, stability and profiling |
| Privacy | Optional authenticated storage, checked writes, offline detector and [buffer review](privacy.md) | Platform memory lifecycle tests and allocator instrumentation |

## 1. Establish the compatibility boundary

Pin the [Colophon v1 specification](https://github.com/jmylchreest/colophon/blob/79fcf7898e835f05fc757132856c03b04095d375/search/SPEC.md) and the corresponding reference fixture revision. Keep the Apache-2.0 licence with the upstream fixtures. Keep the [reader design](design.md) and its file-access limits. CI runs the local expanded fixture with 16 analyser cases and 23 ranked queries. Require identical result order, scores within 1e-9, correct ties and lazy reads. Include invalid manifests, corrupt gzip, unknown analysers and path traversal cases.

### Historical divergence in the pinned release

Both the [Go analyser](https://github.com/jmylchreest/colophon/blob/79fcf7898e835f05fc757132856c03b04095d375/search/analyzer.go) and the [JavaScript analyser](https://github.com/jmylchreest/colophon/blob/79fcf7898e835f05fc757132856c03b04095d375/search/search.js) passed all eight published vectors. Additional probes using Go 1.27.5 and Node 26.15.1 gave the following results.

| Input | Go | JavaScript |
| --- | --- | --- |
| `İstanbul` | `["istanbul"]` | `["i", "stanbul"]` |
| `ΟΣ` | `["οσ"]` (ordinary sigma) | `["ος"]` (final sigma) |
| `--context=Prod` | `["context", "prod"]` | `["context", "prod"]` |
| `foo_bar` | `["foo", "bar"]` | `["foo", "bar"]` |

JavaScript expands dotted capital I to i plus a combining dot, which becomes a separator. It also handles final sigma contextually. Go uses single-code-point mappings here. In a Go-built single-document index containing ΟΣ, querying ΟΣ returned one Go hit and zero browser hits. The ΟΣΑ control and İstanbul returned one hit in both. The extra i prefix can broaden the latter query. See [Colophon issue #50](https://github.com/jmylchreest/colophon/issues/50).

The Rust reader follows the Go builder and the expanded casing fixtures. Test dotted I, contextual sigma, decomposed accents, Unicode numbers and version-dependent Unicode tables. Keep original `simple-1` semantics for existing data. Version any incompatible tokenisation change and require a rebuild. Never silently normalise or stem v1 inputs.

## 2. Deliver embedded search

The proposed first release supports two workloads. A documentation reader can open a published index offline. A local application can find the newest eligible records across collections. Both use the same Rust library with explicit matching and ordering policies.

The ranked API now supports strict client policies, independent analysers, global multi-index scoring, contextual bonuses and in-process cursors. See [ranked search](ranked.md) for supported options and [privacy limits](privacy.md). The [embedded store](embedded.md) supports versioned commits, rollback, recovery, multivalued attributes, explicit nulls, projections, nested summaries, batched searches and query plans. Portable cursors, concurrent access and lower-memory broad queries remain open. The [comparison results](comparison.md) cover binary blocks, exact counts and key-only pages.

### Query contract

- Give each field a type, an optional versioned analyser and explicit capabilities for filtering, sorting, searching and retrieval. Define missing values, nulls, timestamps, ranges and multivalued fields. Reject incompatible queries with typed errors.
- Keep the v1 reader unchanged. Use original bytes for strict literal search. Require every fragment in any order. Preserve punctuation and expose case handling explicitly. Add exact phrases, exclusions, alternatives and anchors through an opt-in parser. Treat input as data.
- Apply access constraints and typed filters before selecting results. Support stable ordering by score, time or an attribute, with deterministic ID ties. Deduplicate after eligibility. Fetch additional candidates across partitions until K distinct results or exhaustion. Use shared statistics or explicit rank fusion for cross-index relevance.
- Return selected fields, match spans in the original input and a snapshot-bound cursor. Avoid exposing restricted fields in snippets, counts, explanations or debug logs. Reject expired cursors explicitly.

### Index lifecycle

Start with an exact scan as a correctness oracle. Add an in-memory builder, batch upserts, deletes and immutable query snapshots. Publish updates atomically and specify when a successful write becomes visible. Use caller-supplied storage interfaces for persistent segments. Keep a portable reader available without a writer dependency.

Test retries, interrupted rebuilds, incompatible schemas, stale snapshots, compaction and bounded memory. Revocation and purge must invalidate outstanding results even when an older snapshot is still readable. Use cancellation and query budgets for interactive workloads. Define ownership and clearing of sensitive buffers before adding caches. See the [scanner contract](secrets.md).

### Release gates

1. Run the Colophon conformance suite and all history cases in CI. Add generated comparisons against the scan oracle for order, filters, ties, duplicates, pagination and multi-index results.
2. Provide a diagnostic CLI example for building, inspecting, querying, explaining and verifying an index. Supply synthetic inputs, expected output and a single documented smoke test. Keep explanations free of raw sensitive text by default.
3. Test an end-to-end documentation search and an interactive history workload. Include one-character queries, no matches, common words, rare identifiers, punctuation, typos and repeated commands across writers.
4. Report cold startup, warm p50/p95/p99, time to first result, peak memory, binary size, build and update throughput, bytes read and index size. Establish regression budgets on fixed hardware at 100k and 1M records. Never infer large-scale performance from toy fixtures.

### Performance checkpoint

The [grouped reader and native partition merge](segments.md#grouped-pages-and-native-search) cover strict recent queries on independent stores. Measure further changes against matching scan results, resource use and p95/p99 latency. Revisit performance when application traces identify a bottleneck.

- Profile process launch and directory checks for short queries across many stores.
- Reproduce tail timings with controlled concurrent writes, storage pressure and uncached files before defining latency budgets.
- Assess whether large delta chains justify lazy loading while preserving shadowing and cancellation.

## 3. Extend search quality and analytics

Prioritise features using labelled queries from intended users. The first two experiments address identifier-heavy search and filtering across many independent collections.

| Capability | Experiment | Acceptance criterion |
| --- | --- | --- |
| Field-aware ranking | Evaluate field boosts, proximity and original-byte highlights on labelled identifier and documentation fixtures. | Improve first-correct rank without breaking exact identifiers or v1 results. |
| Multi-index search | Evaluate opt-in partial coverage beyond strict timeline merging and global in-memory ranking. | Match a combined reference scan. Report incomplete results and avoid unauthorised reads. |
| Facets and aggregates | Count, group, sum and compute distributions over eligible records. Distinguish execution counts from distinct commands. | Counts remain correct across page sizes, duplicate documents and deletions. |
| Context ranking | Tune existing frequency, recency, workspace and success bonuses on labelled histories. | Explain score contributions. Strict newest-first order stays independent. |
| Batched queries | Share a snapshot and eligible candidate sets across several requests. | Results equal independent queries at the same snapshot with lower measured overhead. |
| Vector and hybrid retrieval | Accept caller-supplied embeddings. Establish exact nearest-neighbour results before testing approximate indexes, filtered retrieval, rank fusion and optional reranking. | Measure recall at K, ranking quality, latency and memory against lexical and exact baselines. Keep model inference optional. |

## 4. Validate a managed service separately

Test demand for searchable private collections with intermittent traffic. Compare a documentation catalogue, an application with many small tenant indexes and one large active collection. Use synthetic or explicitly approved data. Recursh archives stay client-controlled.

| Service capability | Evidence needed before offering it |
| --- | --- |
| Versioned API and SDKs | Stable schema, typed errors, pagination, bulk operations, idempotent writes and migration examples |
| Tenant isolation | Scoped credentials, per-tenant authorisation, quotas and tests for cross-tenant reads, metadata leakage and resource starvation |
| Object-backed persistence | Durable write log, immutable segments, bounded local caches, prewarming and tested recovery from interrupted writes |
| Consistency and freshness | Read-your-writes by default, explicit stale-read policy, reported snapshot age and measurable time to visibility |
| Snapshots and branching | Copy-on-write experiments for staging, reproducible evaluations and rollback, including retention and purge behaviour across branches |
| Operations and trust | Restore drills, deletion guarantees, residency, key custody, redacted telemetry, latency objectives, incident handling and export |
| Sustainable pricing | Cost per thousand queries and per idle or active tenant, including storage requests, compute, compaction, egress and support |

Keep networking, credentials, billing and storage-provider dependencies outside the core crate. Measure cold and warm workloads separately, including uneven traffic. Require demonstrated customer demand and viable unit economics before operating a service. Decide explicitly which party can decrypt searchable content before accepting customer data.
