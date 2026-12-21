# Changelog

## [Unreleased]

## [0.0.2] - 2026-12-21

### Added

- Go publishers can embed the matching JavaScript reader with [`browser.Bytes()`](docs/static.md#browser).
- Publish [optional passages](docs/static.md#matches-beyond-the-preview) from Rust or Go for matches beyond the short preview.
- Open independent history blocks with [`Segments::from_disjoint`](docs/segments.md#reopen-independent-blocks).
- Added [Husky hooks](CONTRIBUTING.md#git-hooks) for Aide decisions, secret scanning and Rust checks.
- Grouped benchmark reports under `docs/benchmarks/` and moved raw data and flame graphs to `benches/results/`.

### Fixed

- Browser snippets keep the matching word when a long unbroken suffix leaves no space after it in the preview window.

### Changed

- Browser [ranking and card retrieval](docs/static.md#rank-before-fetching-cards) can run separately. Federated and hybrid readers fetch cards after selection.

- The static browser reader loads up to four independent postings shards together so multi-term searches need fewer network round trips.

## [0.0.1] - 2026-12-21

### Changed

- Rust and Go source APIs now use `Analyser` and `analyser`. Go uses `Analyse` and `SimpleAnalyserID`. JavaScript exports `analyse`. Update source callers when upgrading. Existing `analyzer` and `catalog` wire keys are preserved.

- Ranked indexes now default to LZ4 and [remember compression per generation](docs/pages.md#per-index-configuration). The standard build retains gzip support. Upgrade readers before publishing new manifests. Use `db compression DIR` to inspect the effective writer.

### Added

- A [Rust example](crates/indicis/examples/search.rs), [Go example](go/search/example_test.go) and [guides](docs/README.md). Rust errors now implement `std::error::Error`. The CLI supports `--version` and `db --help`.
- An [MIT licence](LICENSE) for original work and [attribution](NOTICE) for Apache-2.0 components.

- [Optional Rust providers](docs/extraction.md#rust-providers) for ingestion, search, result presentation and object storage. The default provider cache retains nothing. Custom outer codecs use the IPK1 envelope.

- [Binary storage specification](SPEC.md) and independent Python checks for timeline and ranked data interchange.

- [Static v1 search](docs/static.md) in pure Go and JavaScript with sorted prefix lookup, concurrency-safe Go typo lookup and batched browser fetches. Rust publications now include query-aware snippet text by default. The CLI supports named deployments and disabling typo shards.

- [Codec benchmarks](docs/benchmarks/codecs.md) for compression, decompression, allocation traffic and fresh-process CPU time.

- [IRB5 storage](docs/pages.md) with independently compressed recent pages, adaptive prefix postings, generation-wide text frequencies for unrestricted recent queries, and configurable LZ4, gzip and Zstandard. Upgrade readers before writing.
- Resident views precompute bitmap counts and avoid redundant string lookups. A paired benchmark checks complete responses between builds.

- [Cold and resident CPU profiles](docs/benchmarks/cpu.md), interactive flame graphs and a paired block compression benchmark.

- [One-shot newest keys](docs/benchmarks/fresh.md) with time pruning, persistent frequent fragment bitmaps and direct exact vector retrieval. New IRB4 blocks require a current reader.
- Compact per-block resident strings, incremental refresh for Rust database views and four-lane exact vector scoring.

- [Resident ranked search](docs/resident.md) in Rust, the CLI and native Go, with newest-first postings and exact dense vector search.
- IRB3 term postings and binary vectors, block reuse within changed buckets and a write amplification benchmark. Use a current reader before writing or compacting a store.

- Binary ranked blocks, sparse page postings, direct literal ranking, streaming facet counts and lazy projection. Compaction upgrades old stores. Older binaries cannot read upgraded manifests.
- Optional authenticated Rust storage, cancellation for durable and batched searches, parser fuzzing and [comparative benchmarks](docs/benchmarks/comparison.md).

- [Embedded ranked stores](docs/embedded.md) with immutable blocks, atomic generation commits, rollback, recovery, retention, migration and interactive queries.
- Multivalued attributes, null and missing filters, policy-controlled projection, facets, nested grouping and shared batch execution.
- Colophon v1 publication and an optional native Go batch binding.

- Optional strict field policies, per-field analysers, original UTF-8 spans and borrowed highlight slices.
- Global ranked search across compatible indexes, `query-many` diagnostics and snapshot-bound Rust cursors.
- Context bonuses for frequency, age, proximity, sources and predicates, with per-request overrides and numeric explanations. The Go batch wrapper accepts context and highlights.

- `recent-many` and `Segments::recent_many` merge independent paged timelines with global ordering, distinct text and pagination. Use `benches/scale.py --native` to measure a single CLI process across multiple partitions.

- UTF-8 file input, paged cold search, selective delta compaction, explicit generation recovery, cleanup previews and fresh-process benchmarks.

- Compact timeline segments with indexed literal search, append-only generations, delete keys, compaction and a range probe for misses.

- Colophon v1 reader and conformance fixtures, local timeline search, typed filters, source revisions, exact vector retrieval, rank fusion and statistics.
- Diagnostic CLI, compressed local snapshots, Go batch client and separate offline Kingfisher experiment.

- Optional offline scanner interface with an explicit disabled result from the no-op provider.
- Example history queries and expected ordering for the planned search library.

### Changed

- `explain FILE` returns a redacted plan. Use `query FILE` to retrieve hits. Record attributes now reject reserved and duplicate names across types.

- Clear additional query, posting, statistics and subprocess buffers on drop. See [privacy limits](docs/privacy.md).
- Rust callers using exhaustive struct literals or error matches should account for new fields and the `Error::Expired` and `Error::AlreadyExists` variants. Existing JSON queries retain their defaults.

- CLI searches and `Segments::recent_seekable` skip irrelevant v3 and v4 page payloads. Run `check` to verify all frames. Streaming searches retain checksum checks on rejected pages.

- Paged stores now write v4 with grouped directories, newest-time bounds, checked seek distances, per-page fragment filters and a smaller first page. Existing v1 through v3 stores remain readable. Use `vacuum` to upgrade. Older clients cannot read upgraded bases.
- Cold benchmarks now support paired release binaries, concurrent readers and partitioned million-record history fixtures.

- General ranked queries select the requested prefix before sorting and retain the best occurrence per distinct text.

- The library now lives in `crates/indicis`. Local path dependencies should use that directory.
