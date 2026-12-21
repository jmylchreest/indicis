# Indicis

Indicis is a Rust library for searching local records and static websites. You can find a command from fragments you remember, rank documents by relevance or combine text with embeddings. It runs in your application and needs no search service.

For a static site, build the index in Rust or Go and serve it alongside your pages. The JavaScript reader fetches the parts it needs as you type.

## Try it

From a checkout with Rust 1.85 or newer, run the [search example](crates/indicis/examples/search.rs).

```sh
cargo run --locked -p indicis --example search
```

It prints `deploy`. The query `prod ctl` matches `kubectl logs -n production` because both fragments occur in the command, in either order. Literal searches are case-sensitive.

## Use it in Rust

Add Indicis to your application's `Cargo.toml` from the Git tag.

```toml
[dependencies]
indicis = { git = "https://github.com/jmylchreest/indicis", tag = "v0.0.1" }
```

```rust
use indicis::{Index, Record, Request};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut index = Index::default();
    index.upsert(Record::new("work", "deploy", "kubectl logs -n production"))?;

    let query = Request::literal("prod ctl");
    let results = index.search(&query, |source, _| source == "work")?;
    for hit in results.hits {
        println!("{}", hit.id);
    }
    Ok(())
}
```

The callback decides which records the caller may search. Use the returned IDs to fetch the original content.

## Choose a guide

| I want to… | Start here |
| --- | --- |
| Search a website with Go or JavaScript | [Static search](docs/static.md) |
| Filter records or combine text and vectors | [Local search](docs/usage.md) |
| Find the newest matching commands | [History indexes](docs/segments.md) |
| Save an index and update it over time | [Embedded storage](docs/embedded.md) |
| Add an extractor, reranker or snippet provider | [Rust providers](docs/extraction.md#rust-providers) |

**Before indexing sensitive data**, read the [privacy guide](docs/privacy.md). The CLI writes unencrypted files and does no automatic secret scanning. Anyone who can fetch a static index can read its published content.

Indicis is experimental. See the [documentation](docs/README.md), [changelog](CHANGELOG.md) and [contributing guide](CONTRIBUTING.md).

## Licence

Original Indicis work uses the [MIT licence](LICENSE). The Colophon-derived components retain [Apache-2.0](go/search/LICENSE). See [NOTICE](NOTICE) for the file list.
