# Indicis guides

Start with [a search in memory](../README.md#try-it). The [architecture guide](design.md) explains which index to choose and where your data lives.

## Build an application

- [Fusion and federation](composition.md) combines engine rankings within collections and interleaves independent sources.
- [Local search](usage.md) covers literal fragments, filters, vectors and hybrid ranking.
- [Static sites](static.md) shows how to publish in Rust or Go and search in a browser.
- [History indexes](segments.md) covers files, commands, multiple writers and recovery.
- [Ranked search](ranked.md) covers field permissions, highlighting, scoring and pagination.
- [Index-only fields](index-only.md) explains when exact search needs original values.
- [Embedded storage](embedded.md) covers commits, snapshots, encryption and Go bindings.
- [Reader timings](reader-timings.md) separates time spent waiting for a reader from search and byte projection.
- [Range reuse](range-reuse.md) measures checkpoint work for scattered and grouped edits.
- [Snapshot and partition contracts](storage-contracts.md) describe the planned storage interfaces and migration rules.
- [Residency architecture](residency-architecture.md) maps retrieval, storage, residency and mutability capabilities across SDKs.
- [Providers](extraction.md#rust-providers) shows how to plug in application code.
- [Privacy](privacy.md) and [secret scanning](secrets.md) explain what the application must protect.

## Implement a reader

The [binary specification](../SPEC.md) covers local records and the [static v1 specification](static-format.md) covers public search files. Both include interoperability tests.

## Measure performance

Start with [reader and provider benchmarks](benchmarks/provider-benchmarks.md) or [comparisons across engines](benchmarks/comparison.md). For specific workloads, see [fresh processes](benchmarks/fresh.md), [resident queries](resident.md), [page layout](pages.md), [compression](benchmarks/codecs.md) and [CPU profiles](benchmarks/cpu.md). Each report identifies its workload and revision.

## Contribute

Read the [roadmap](roadmap.md), [contributing guide](../CONTRIBUTING.md) and [changelog](../CHANGELOG.md).
