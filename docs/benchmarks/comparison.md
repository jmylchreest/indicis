# Local search comparison

See the [IRB4 rerun and CPU profiles](cpu.md) for one-shot keys, ranked reads, resident searches and the compression experiment. Earlier measurements follow.

## Containerised apples-for-apples: Indicis vs Tantivy (Rust)

Run on 2026-12-24 at commit `4087c2a` using [`benches/tantivy`](../../benches/tantivy/README.md) (5,000 rows, 100 labelled queries at depth 20, exact parity verified across every mode). Each mode ran inside a fresh, equal-sized Podman container (`--cpus=2 --memory=1g --memory-swap=1g --network=none`) on `docker.io/library/debian:trixie-slim` (`sha256:ab3b3c8c5159eebfca4376430132d53c4d425f869c765ecbe47177a030da575d`). Host: `Linux 7.3.9-2-cachyos`, `rustc 1.101.0 (4fe83d837 2026-12-22)`. Raw data: [`benches/results/container-tantivy.jsonl`](../../benches/results/container-tantivy.jsonl).

| Mode | Build (ms) | Reopen (ms) | Edit (ms) | Compact (ms) | Disk (B) | Warm p50 (µs) | Warm p95 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Indicis (`scan`) | 19.88 | 3.04 | 2.31 | 21.03 | 210,726 | 22.5 | 34.9 |
| Indicis (`trigram`) | 21.98 | 8.74 | 1.87 | 35.02 | 210,726 | 12.6 | 14.0 |
| Indicis (`identifier` prepared) | 13.82 | 11.42 | 1.83 | 31.21 | 211,203 | 23.5 | 27.7 |
| Tantivy 0.27.0 | 13.85 | 0.32 | 4.22 | 7.26 | 111,449 | 1.1 | 3.6 |

Notes: Tantivy stores only the ID and indexed terms (no original record payloads), while Indicis stores full original records and durable copy-on-write history. On single-document edit + refresh, Indicis (`1.83` to `2.31 ms`) is roughly twice as fast as Tantivy (`4.22 ms`). On exact whole-token lookups, Tantivy's inverted postings lead (`1.1 µs` vs `12.6 µs` trigram); Indicis additionally supports arbitrary substring and identifier matching with caller-owned per-record authorisation.

To reproduce:

```sh
cd benches/tantivy
cargo build --release --locked
for mode in scan trigram identifier tantivy; do
  podman run --rm --cpus=2 --memory=1g --memory-swap=1g --network=none \
    -v "$PWD/target/release/indicis-tantivy-reference:/bench:ro" \
    docker.io/library/debian:trixie-slim /bench "$mode"
done
```

Choose the [paged timeline](../segments.md) for newest-first history with an exact limit. Use [ranked storage](../embedded.md) for scoring, projected attributes, frequencies and totals. The public document reader has its own BM25 contract.

## Top ten newest commands

[The harness](../../benches/compare.py) creates unique synthetic commands with ascending integer timestamps. Each contains the token `git`. Only the newest contains `canary`. None contains `absent`. Every warm-up and timed call must return the expected IDs in order. Atuin prints the selected page in reverse display order, which the harness normalises. Matching a single token here says little about punctuation, arbitrary infixes or relevance.

These Linux amd64 measurements are exploratory. The machine was under varying load. Fresh processes benefit from the OS cache. Session measurements use a persistent CLI over pipes or an embedded library. Meilisearch uses a running local server with HTTP, explicit descending sort and typo tolerance disabled. Query medians use one warm-up and five, seven and three repetitions at 10k, 100k and 1M respectively. Timeline runs use five at each size. The [sample data](../../benches/results/comparison.jsonl) includes the nearest-rank p95, which is the maximum with these small sample sizes.

### Fresh-process medians in milliseconds

| Engine | Rows | Common | Rare | Missing |
| --- | ---: | ---: | ---: | ---: |
| Previous ranked store | 10k | 23.91 | 1.95 | 1.58 |
| Ranked binary store | 10k | 9.66 | 3.11 | 3.42 |
| Previous ranked store | 100k | 339.81 | 8.93 | 1.35 |
| Ranked binary store | 100k | 51.79 | 4.02 | 3.25 |
| Paged timeline | 100k | 5.10 | 7.16 | 8.63 |
| Atuin | 100k | 72.02 | 158.28 | 191.43 |
| Previous ranked store | 1M | 3912.29 | 7.11 | 4.47 |
| Ranked binary store | 1M | 819.36 | 3.42 | 3.09 |
| Paged timeline | 1M | 5.60 | 9.07 | 5.40 |
| Atuin | 1M | 13.81 | 313.37 | 324.48 |

The initial 1M Atuin attempt exited on the rare query. A fresh isolated run with a 60-second local connection timeout passed every ID check. The unusually fast common result relative to 100k illustrates run-to-run load variation. Atuin stores a full history database and additional metadata. Its 1,088 MB directory is a different storage contract from the 6.07 MB timeline.

The 1M timeline used three non-overlapping partitions. It stops once it has enough eligible keys. Ranked search computes frequency and unique counts across **all** matches. A large result set still scales with matches and distinct strings. The direct path improved the common case by about 4.8× at 1M. The small-store misses regressed in this run. Repeat on an idle host before setting budgets.

### Session medians at one million records

| Engine and interface | Common ms | Rare ms | Missing ms | Directory MB | Build s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Previous ranked CLI | 3593.38 | 2.96 | 0.133 | 10.50 | 18.76 |
| Ranked binary CLI | 645.42 | 0.59 | 0.026 | 10.60 | 18.46 |
| SQLite FTS5 in process | 0.32 | 0.04 | 0.033 | 44.52 | 5.89 |
| Tantivy in process | 18.88 | 0.10 | 0.097 | 15.44 | 3.70 |
| Meilisearch loopback | 3.04 | 1.50 | 1.532 | 467.43 | 19.69 |

The SQLite row ID doubles as the sort key. Tantivy sorts a fast field. Both engines can use token postings. Retaining full counts, decoding blocks and communicating through pipes are additional work for the ranked client. Build time includes client-side generation, initialisation and publication. The previous build is commit `40cd1b4`. Measurements were made during development before the final cache and cancellation changes. File sizes sum logical lengths, including service metadata. Linux peak RSS takes the maximum of the Python harness and its children across build and queries. It includes input preparation. The 1M ranked run peaked at 432,288 KiB compared with 696,672 KiB previously. The timeline used 6.07 MB on disk.

## Separate workloads

- [Colophon](../../benches/colophon.go) generated a 10k publication and compared the top ten IDs and scores to within 1e-9. For the common query a resident Go index took 10.29 ms and a new Rust CLI reading files took 29.94 ms. For the rare term they took 0.97 and 19.51 ms. These include different startup and I/O costs.
- [Exact vector retrieval](../../benches/vectors.py) checked five deterministic 16-dimensional L2 queries over 10k vectors against a NumPy exhaustive scan. Both returned the expected ordered ten. USearch exact in-memory median was 0.67 ms. The durable Indicis CLI session took 134.85 ms, including JSON transport and the general record path. See the subsequent [resident comparison](../resident.md) for binary vectors and steady-state measurements.

## Reproduce

Use an isolated Python 3.12 environment with Tantivy 0.27.0, NumPy 2.5.5 and USearch 2.26.6. The host used Atuin 18.29.0 and Meilisearch 1.60.2. The script creates an isolated home and XDG directories for Atuin and disables synchronisation. The local HTTP server uses a random key and disables analytics. Supply trusted binary paths. Each worker cleans up its temporary collection.

```sh
cargo build --locked --release -p indicis-cli
python3 benches/compare.py --engines indicis,timeline,sqlite,tantivy,atuin --rows 100000 --runs 7
python3 benches/compare.py --engines meili --meili /path/to/meilisearch --rows 100000
python3 benches/compare.py --engines baseline,indicis --baseline /path/to/previous/indicis --rows 1000000 --runs 3
python3 benches/vectors.py --mode shell --rows 10000 --runs 5
root=$PWD
(cd ../colophon/search && GOWORK=off go run "$root/benches/colophon.go" "$root/target/release/indicis" 10000)
```

## Final paired ranked check

After the cache and cancellation changes, `benches/ranked.py --rows 100000 --runs 7` ran first on the previous release binary, then on the new one. This separate corpus uses longer `git log src/moduleN.rs` strings and relevance ordering. Each run compares full results with a scan oracle.

| Measurement | Previous | Binary blocks |
| --- | ---: | ---: |
| Common median | 214.06 ms | 33.15 ms |
| Rare median | 4.87 ms | 3.08 ms |
| Miss median | 1.38 ms | 1.04 ms |
| Initial import | 227.36 ms | 361.83 ms |
| One upsert | 11.65 ms | 14.03 ms |
| Initial store | 1,069,581 B | 1,143,864 B |
| Release CLI | 2,970,936 B | 3,095,152 B |

Import and upsert are single observations. The common-query improvement trades extra posting data and write work for faster reads. The write path still serialises records for chunk sizing. The next experiments should estimate block size without that serialisation and measure whether sparse postings pay for themselves on mixed workloads.
