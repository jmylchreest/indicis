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
