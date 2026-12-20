# Changelog

## [Unreleased]

### Added

- UTF-8 file input, paged cold search, selective delta compaction, explicit generation recovery, cleanup previews and fresh-process benchmarks.

- Compact timeline segments with indexed literal search, append-only generations, delete keys, compaction and a range probe for misses.

- Colophon v1 reader and conformance fixtures, local timeline search, typed filters, source revisions, exact vector retrieval, rank fusion and statistics.
- Diagnostic CLI, compressed local snapshots, Go batch client and separate offline Kingfisher experiment.

- Optional offline scanner interface with an explicit disabled result from the no-op provider.
- Example history queries and expected ordering for the planned search library.

### Changed

- General ranked queries select the requested prefix before sorting and retain the best occurrence per distinct text.

- The library now lives in `crates/indicis`. Local path dependencies should use that directory.
