# Indicis

Indicis is an experimental synchronous Rust search library for Colophon indexes and local records. It includes a diagnostic CLI and a [Go batch client](go/client.go). [Start here](docs/usage.md) for query examples, scoring, storage and security boundaries.

```sh
cargo build --release -p indicis-cli
echo '{"text":"wiik","limit":3,"fuzzy":true}' | target/release/indicis colophon crates/indicis/tests/colophon/fixture
```

Use synthetic or already authorised data. Native CLI snapshots contain compressed plaintext. Only the optional checked ingestion path requires a clean scanner verdict.

Index one screened UTF-8 file with `indicis init library --text README.md < README.md`. Use `append` for subsequent files. See [compact history indexes](docs/segments.md) for persistent segments, incremental writes, compaction, CLI examples and measured performance.

See [IRB5 storage, codecs and measurements](docs/pages.md) for the current format. For one-shot history lookups, [db recent](docs/fresh.md) returns the newest keys and exits. For repeated queries, [resident search](docs/resident.md) keeps one authorised generation in memory in Rust, Go or the CLI. See [embedded ranked search](docs/embedded.md) for durable commits, analytics, native Go bindings, migration and optional authenticated storage. The [comparison suite](docs/comparison.md) measures key-only and ranked workloads separately.

## Two distinct contracts

For independent implementations, see the [binary storage specification and test vectors](SPEC.md) and the [static v1 search specification](docs/static-format.md).

**Colophon compatibility.** Read the existing static v1 index and reproduce its specified ranking. Use the [standalone Go and JavaScript readers](docs/static.md) without CGO or a runtime Rust process. The Rust reader runs against checked-in upstream fixtures. Use `indicis publish DIR` to build a v1 publication from public documents.

**Extensible local search.** Allow different analysis, candidate generation, filters and ranking without changing the meaning of v1 indexes. Strict command search and vault label suggestions are separate profiles. No network, key storage, shell execution, database or systemd dependency in the core library.

See the [optional Rust providers](docs/extraction.md#rust-providers) for build-time extension points and examples.

## Consumers

| Consumer | Inputs and ranking | Boundaries |
| --- | --- | --- |
| [Colophon](https://github.com/jmylchreest/colophon/blob/main/search/SPEC.md) | Unicode tokens, prefix expansion, BM25, optional typo tolerance | Preserve v1, including tie-breaks and errors |
| [Recursh](https://github.com/jmylchreest/recursh/blob/main/README.md) | Literal fragments, optional shell tokens, time-ordered iterators and explicit fuzzy fallback | Caller handles authorisation, encryption, host policy and event identity. The library can collapse repeated text |
| [Rosec](https://github.com/jmylchreest/rosec/blob/main/README.md) | Future opt-in interactive search of permitted labels and provider metadata | No secret values, no changes to standard exact lookup or glob behaviour |
| Atuin experiment | Compare a strict fragment mode with existing quoted fuzzy terms and daemon mode | Propose a small upstream change only after demonstrated benefit |

See the [optional secrets feature](docs/secrets.md), [implementation and evaluation](docs/design.md) and [synthetic history cases](history-cases.json).

See the [name and registry checks](docs/names.md).

See [contributing](CONTRIBUTING.md) and the [changelog](CHANGELOG.md).

See the [search roadmap and compatibility review](docs/roadmap.md) for implementation status, reference discrepancies and product experiments.
