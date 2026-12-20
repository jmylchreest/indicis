# Changelog

## [Unreleased]

### Added

- Colophon v1 reader and conformance fixtures, local timeline search, typed filters, source revisions, exact vector retrieval, rank fusion and statistics.
- Diagnostic CLI, compressed local snapshots, Go batch client and separate offline Kingfisher experiment.

- Optional offline scanner interface with an explicit disabled result from the no-op provider.
- Example history queries and expected ordering for the planned search library.

### Changed

- The library now lives in `crates/indicis`. Local path dependencies should use that directory.
