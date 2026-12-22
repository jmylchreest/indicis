# Indicis

Indicis is a Rust library for searching local records and static websites. You can find a command from fragments you remember, rank documents by relevance or combine text with embeddings. It runs in your application and needs no search service.

For a static site, build the index in Rust or Go and serve it alongside your pages. The JavaScript reader fetches the parts it needs as you type.

## Try it

From a checkout with Rust 1.89 or newer, run the [search example](crates/indicis/examples/search.rs).

```sh
cargo run --locked -p indicis --example search
```

It prints `deploy`. The query `prod ctl` matches `kubectl logs -n production` because both fragments occur in the command, in either order. Literal searches are case-sensitive.

## Use it in Rust

Add Indicis to your application's `Cargo.toml`.

```toml
[dependencies]
indicis = "0.0.9"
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

## Publish a static index in Go

Install the latest released module with `go get github.com/jmylchreest/indicis/go/search`. Since v0.0.8, Go uses the [embedded Rust engine](docs/embedded.md#embedded-rust-with-cgo-disabled). This program writes an index and the matching browser module to `public/search/`.

```go
package main

import (
    "log"

    "github.com/jmylchreest/indicis/go/search"
    "github.com/jmylchreest/indicis/go/search/browser"
)

func main() {
    docs := []search.Doc{
        {ID: "deploy", URL: "/deploy/", Title: "Deployment guide", Body: "Rollback a release"},
    }
    dst := search.DirWriter("public/search")
    opts := search.BuildOptions{AnalyserID: search.Simple2ID}
    if _, err := search.Build(docs, dst, opts); err != nil {
        log.Fatal(err)
    }
    if err := dst.Put("search.js", browser.Bytes()); err != nil {
        log.Fatal(err)
    }
}
```

This example keeps the standalone `search.js` contract. For lazy engine loading,
[add the separate Go asset module](docs/browser.md#embed-in-a-publisher) and
publish its files together. Indexing and native queries still use `go/search`.

Only publish public content. Distribute the [browser licence](go/search/LICENSE) with the module. Go can also [query the index](docs/static.md#loading-shards) with `search.OpenLazy` or `search.Open`.

### Read the index in Rust

Run this from the directory containing `public/`. The reader opens the manifest and fetches the files it needs for the prefix `roll`.

```rust
use indicis::Reader;
use std::{fs::File, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new("public/search");
    let reader = Reader::open(|file| File::open(root.join(file)))?;
    for hit in reader.search("roll", 5, false)? {
        println!("{}", hit.card.title);
    }
    Ok(())
}
```

### Search in JavaScript

Serve `public/` as your site root. Run this in a browser module. Both readers print `Deployment guide`.

```js
import { createReader } from '/search/search.js';

const reader = createReader({ base: '/search/' });
for (const hit of await reader.query('roll', 5)) {
  console.log(hit.title);
}
```

Try the [multi-engine example](examples/static/README.md) to compare BM25, weighted fields and reciprocal rank fusion. The [modular browser reader](docs/browser.md) loads only the selected engines.

## Benchmarks

The [engine matrix](docs/benchmarks/regression.md#engine-matrix) compares Rust and Go across six synthetic corpora. The [paired benchmark workflow](.github/workflows/benchmarks.yml) compares `main` and release tags against the most recent preceding stable release on the same Linux runner. See the [comparison method](docs/benchmarks/regression.md) and [maintenance measurements](docs/benchmarks/maintenance.md).

The [Go benchmark](go/search/reader_test.go) searches 1,000 synthetic pages for `roll` and returns five hits. Both readers use the same files in memory. Lazy opening saves work on the first search. The eager reader reuses decoded postings for later queries.

| Go static reader | Open and search | Search again |
| --- | ---: | ---: |
| Lazy | 3.96 ms | 2.80 ms |
| Eager | 15.80 ms | 0.64 ms |

These historical measurements predate the migration to Rust. They are medians of five runs on one AMD Ryzen AI 5 340 core with Go 1.27.5 on Linux. They exclude network and disk latency. See the [reproduction steps](docs/benchmarks/provider-benchmarks.md#go-reader-modes).

For local Rust search, an [earlier million-record benchmark](docs/benchmarks/cpu.md#one-million-records) found the ten newest `git` keys in 5.38 ms from a fresh process. Full ranking with counts took 240 ms. The [browser measurements](docs/benchmarks/provider-benchmarks.md#static-readers) cover simulated network latency.

## Choose a guide

| I want to… | Start here |
| --- | --- |
| Search a website with Go or JavaScript | [Static search](docs/static.md) |
| Fuse engine rankings or federate collections | [Fusion and federation](docs/composition.md) |
| Filter records or combine text and vectors | [Local search](docs/usage.md) |
| Find the newest matching commands | [History indexes](docs/segments.md) |
| Save an index and update it over time | [Embedded storage](docs/embedded.md) |
| Add an extractor, reranker or snippet provider | [Rust providers](docs/extraction.md#rust-providers) |

**Before indexing sensitive data**, read the [privacy guide](docs/privacy.md). The CLI writes unencrypted files and does no automatic secret scanning. Anyone who can fetch a static index can read its published content.

Indicis is experimental. See the [documentation](docs/README.md), [changelog](CHANGELOG.md) and [contributing guide](CONTRIBUTING.md).

## Licence

Original Indicis work uses the [MIT licence](LICENSE). The Colophon-derived components retain [Apache-2.0](go/search/LICENSE). See [NOTICE](NOTICE) for the file list.
