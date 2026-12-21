# Static reader and provider measurements

Linux amd64, 21 December 2026. These local release measurements compare the static reader branch with Indicis `287e7d8` and the original Colophon reader at `24749d2`. The machine was under load. Treat small differences as inconclusive.

## Ranked search

Each default CLI imported 100,000 records using the synthetic generator in [compare.py](../../benches/compare.py). The two directories were byte-identical at 1,749,749 bytes each. The release CLI grew from 3,573,304 to 3,588,360 bytes (+0.42%). Optional providers are disabled in that build.

[paired.py](../../benches/paired.py) alternated binaries and required identical JSON responses. Each repeat used one warm-up and 31 timed pairs per query on one CPU. Values below are the median of the seven per-query changes in median wall time. Positive values mean slower. Fresh processes include startup with a warm filesystem cache. The resident measurement excludes opening.

| Mode | Repeat 1 | Repeat 2 |
| --- | ---: | ---: |
| Fresh ranked query | −0.5% | +2.1% |
| Fresh recent lookup | +0.5% | +2.4% |
| Resident lookup | −0.2% | +0.9% |

An initial unpinned 13-pair run showed a 26% slowdown for the multi-term ranked query. The repeats gave −3% and +7% for that query. There was no consistent large regression.

## Optional providers

Run `cargo run --locked --release -p indicis --features providers --example provider_probe`. The [probe](../../crates/indicis/examples/provider_probe.rs) uses 10,000 short commands with 1,000 matches. It checks counts and the ten newest IDs on every query. Each row below reports the median of five runs of 15 timed searches after warm-up, on one CPU. The database stays open with decoded block caching disabled.

| Mode | Stored bytes | Query median |
| --- | ---: | ---: |
| Direct literal | 234,491 | 4.43 ms |
| Literal through Objects with NoCache | 234,491 | 3.40 ms |
| Exact keyword filter via Terms | 329,131 | 16.47 ms |

The direct medians ranged from 3.28 to 6.92 ms. There is no evidence here that a pass-through cache accelerates search. The exact filter stores extra tags and evaluates a different predicate. It adds 40% to this index and cannot use the primary literal shortcut. Keep it opt-in for exact membership. A dedicated postings path would merit a separate experiment.

## Static readers

The [paired Go driver](../../benches/colophon_v1/paired/main.go) opens one Rust publication of 68 Markdown documents with both pure Go packages. Use a Go workspace containing the Indicis Go module and the original Colophon search module, then run `CGO_ENABLED=0 go run benches/colophon_v1/paired/main.go PUBLICATION_DIR`. Use the [corpus recipe](../../benches/colophon_v1/main.go) and the default manifest. Each pair alternates order. The driver checks complete serialised hits before timing and excludes one warm-up.

| Operation | Original Go | Indicis Go |
| --- | ---: | ---: |
| Open, 11 pairs | 81.92 ms | 84.40 ms |
| search, 151 pairs | 125.93 µs | 11.35 µs |
| searhc, 151 pairs | 184.55 µs | 69.96 µs |
| site search, 151 pairs | 260.71 µs | 27.42 µs |
| absentxyz, 151 pairs | 237.50 µs | 133.16 µs |

Opening sorts the vocabulary. Queries reuse it for binary prefix lookup. All 68 fragments had preview text and the 23 golden queries passed.

A separate Node simulation used six alternating fresh readers per query on a local Colophon publication, limiting results to eight and adding 20 ms to every fetch. The eight IDs and scores agreed. Median completion fell from 259 to 118 ms for search and from 480 to 190 ms for searhc. These timings illustrate request batching under simulated latency. They do not predict real network performance.

## Go reader modes

[BenchmarkStaticReader](../../go/search/reader_test.go) builds a 1,000-page publication with `simple-2` and typo support. Every page has a unique title and the same body. The prefix `roll` matches all pages. Both modes rank them and return five cards. The first measurement includes opening the reader for each operation. The repeat measurement opens once before starting the timer. Both use an in-memory filesystem with real gzip and JSON decoding.

Run from the repository root with an available logical CPU in place of 4.

```sh
cd go
for run in 1 2 3 4 5; do
    CGO_ENABLED=0 taskset -c 4 go test ./search -run '^$' -bench '^BenchmarkStaticReader$' -cpu=1 -benchtime=500ms -count=1
done
```

Go 1.27.5 on Linux amd64, AMD Ryzen AI 5 340. Values are milliseconds per operation, rounded to three decimal places. Each column is one run of the four cases in order.

| Mode | 1 | 2 | 3 | 4 | 5 | Median |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Eager open and search | 20.244 | 13.540 | 16.928 | 15.795 | 13.763 | 15.795 |
| Eager repeat | 0.820 | 0.613 | 0.583 | 0.641 | 0.770 | 0.641 |
| Lazy open and search | 3.735 | 4.320 | 3.958 | 3.843 | 4.017 | 3.958 |
| Lazy repeat | 2.624 | 3.227 | 2.797 | 2.803 | 3.311 | 2.803 |

Repeated lazy queries decode the selected shards again. A different distribution of first letters, more selective queries or remote storage can change the balance.
