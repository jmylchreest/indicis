# Indicis

Search local records in Rust or publish a static BM25 index for a website.
The static format also has a Go publisher and a JavaScript reader.

```rust
use indicis::{Index, Record, Request};

fn main() -> Result<(), indicis::Error> {
    let mut index = Index::default();
    index.upsert(Record::new("work", "deploy", "kubectl logs -n production"))?;
    let query = Request::literal("prod ctl");
    let hits = index.search(&query, |source, _| source == "work")?;
    assert_eq!(hits.hits[0].id, "deploy");
    Ok(())
}
```

The callback controls which records the caller may search. Only publish public
documents in static indexes. Indexed terms and previews are readable.

Ranked stores default to LZ4 with gzip compatibility. The `zstd` and `encrypted`
features are optional. The `secrets` feature provides a scanner interface.
Its bundled provider returns `Disabled` and performs no scanning.

## Providers

Enable the `providers` feature for custom extractors and query parsers.
This example indexes a plain text record and searches for an exact term.

```rust
use indicis::{Analyser, Error, Index, providers::{PlainText, QueryParser, Terms, stage}};

fn main() -> Result<(), Error> {
    let source = PlainText { namespace: "manual", id: "intro" };
    let words = Terms { field: "words-v1".into(), analyser: Analyser::Simple };
    let batch = stage(&source, "Installing Indicis".as_bytes(), 1, |r| words.index(r))?;
    let mut index = Index::default();
    for record in batch.records {
        index.upsert(record)?;
    }
    let query = words.parse("INDICIS")?;
    let results = index.search(&query, |namespace, _| namespace == "manual")?;
    assert_eq!(results.hits[0].id, "intro");
    Ok(())
}
```

See the [guides](https://github.com/jmylchreest/indicis/tree/main/docs) for storage,
static publishing and integration examples.

## Licence

Indicis uses the MIT licence. Unicode data is distributed under the Unicode
License v3 (see `UNICODE-LICENSE`). The Colophon test fixtures retain their
Apache-2.0 licence in `tests/colophon/LICENSE`.

### Build profiles

The default Rust build includes `standard` (history segments, static publication and reading, ranked durable storage) plus LZ4 and gzip. For in-memory search and the JSON batch API use `default-features = false`. Callers that previously disabled defaults just to omit codecs should add `features = ["standard"]`. Enable `static`, `segments` or `durable` individually. The durable profile provides scan execution. Add `trigram`, `equality` or `terms` for resident accelerators, or `engines` for all three. Native builds enable all three by default and expose the same individual switches. Explicit requests for omitted engines return an unavailable error. Providers and encryption enable durable. Cargo unifies features across consumers, so measure the final linked application in isolation.

Query `indicis::build_capabilities()`, Go `BuildCapabilities()` or the CLI `indicis capabilities` for compiled modules. The native Go bridge keeps the standard modules and opts into ranked codecs separately. Engine configuration and snapshot requirements remain separate runtime checks.
