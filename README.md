# Indicis

A proposed Rust search library for Colophon indexes, shell commands and permitted vault metadata. The optional [secrets interface](crates/indicis/src/secrets.rs) currently ships only a no-op provider. Search itself is at the design and acceptance-fixture stage. Run `cargo test --features secrets` to exercise the interface.

## Two distinct contracts

**Colophon compatibility.** Read the existing static v1 index and reproduce its specified ranking. Keep the existing Go implementation and JavaScript reader as references. A conformant reader is the first deliverable. A native builder follows if a consumer needs it.

**Extensible local search.** Allow different analysis, candidate generation, filters and ranking without changing the meaning of v1 indexes. Strict command search and vault label suggestions are separate profiles. No network, key storage, shell execution, database or systemd dependency in the core library.

## Consumers

| Consumer | Inputs and ranking | Boundaries |
| --- | --- | --- |
| [Colophon](https://github.com/jmylchreest/colophon/blob/main/search/SPEC.md) | Unicode tokens, prefix expansion, BM25, optional typo tolerance | Preserve v1, including tie-breaks and errors |
| [Recursh](https://github.com/jmylchreest/recursh/blob/main/README.md) | Literal fragments, optional shell tokens, time-ordered iterators and explicit fuzzy fallback | Caller authorises records, handles encryption, host policy, event identity and deduplication |
| [Rosec](https://github.com/jmylchreest/rosec/blob/main/README.md) | Future opt-in interactive search of permitted labels and provider metadata | No secret values, no changes to standard exact lookup or glob behaviour |
| Atuin experiment | Compare a strict fragment mode with existing quoted fuzzy terms and daemon mode | Propose a small upstream change only after demonstrated benefit |

See the [optional secrets feature](docs/secrets.md), [implementation and evaluation](docs/design.md) and [synthetic history cases](history-cases.json).

See the [name and registry checks](docs/names.md).

See [contributing](CONTRIBUTING.md) and the [changelog](CHANGELOG.md).
