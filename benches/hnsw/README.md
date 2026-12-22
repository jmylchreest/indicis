# HNSW evaluation

**Defer production adoption.** At search effort 128, 10,000 rows was the
smallest tested size where unfiltered vector search beat the exact median
for both k values on both seeds. At 50,000 rows, hybrid recall@10 reached
only 53.54% and filtered top-100 requests always retried exact search.
A full graph rebuild took 27–49 seconds at that size. These results leave
the Rust and Go APIs exact. Only this isolated executable selects HNSW.

## Reproduce on Linux

From this directory, using Rust 1.97.1 for the reported run, execute

```sh
cargo test --release --locked
cargo build --release --locked
for seed in 7 31; do
    for n in 2000 10000 50000; do
        target/release/indicis-hnsw-evaluation "$n" "$seed"
    done
done
```

Each process prints one `build` line and twelve `query` lines. The remaining
columns match [builds.csv](builds.csv) and [queries.csv](queries.csv). These
files include individual seed results and p95 times. Each query line covers
24 requests. Divide overlap by 24 × k to recover recall, including exact
retries. Lexical columns apply only to hybrid rows. A second process with
2,000 records and seed 7 reproduced all overlap and retry counts.

The synthetic AIDE workload alternates memory and documentation records
with 100 repeating topics. PCG64 generates independent 32-dimensional f32
coordinates in [-0.5, 0.5] with no external model. The row and graph RNGs
start separately with the listed seed. The query RNG uses that seed XOR
0xabcdef. Topic and embedding are independent, so overlap measures agreement
with exact retrieval and cannot predict relevance on semantic embeddings.

## Retrieval and permissions

* Exhaustive `Resident::search` is the oracle. The graph uses squared L2
  for traversal, M 16, base degree 32 and construction effort 128. Take up
  to ef neighbors, check the bucket predicate and keep at most 2k eligible
  candidates. Retry exact if fewer than k survive or the corpus is smaller
  than ef. The 10% filter admits bucket zero, which contains memory rows.
* Hybrid search unions these candidates with the exact lexical top k for
  the topic. Use a temporary Indicis `Index` over unique candidates with
  default weights for exact L2 and lexical scoring. Timings include this
  construction, the lexical pass and any retry. The lexical-only measurement
  uses the same topic and limit. Truncating tied lexical candidates before
  fusion can discard strong vector matches.
* Only build from an authorized live snapshot. The lifecycle test deletes
  the nearest row, revokes the runner-up, refreshes, then compacts and
  refreshes again. At both boundaries it rebuilds from authorized records
  and checks all returned IDs. No concurrent updates or incremental graph
  mutation are modeled. Further tests compare filtered scores with exact
  search, accept zero L2 vectors and reject mismatched dimensions.
* Candidate counts describe only the reranking pool. Any future Go API
  would need explicit approximate opt-in and a result flag distinguishing
  approximate hits from an exact retry. Omit global totals and facets on
  approximate responses unless separately evaluated exhaustively.
* A 120-row test exposed a panic in hnsw 0.11.0 when `nearest` copied 113
  neighbors into a 128-slot output. The small-view fallback covers that
  case. A disconnected graph could still return fewer than ef reachable
  neighbors, so this benchmark is restricted to controlled fixtures.
  Revisit only after safe short-result handling, selective filtering and
  hybrid recall are demonstrated on representative data.

## Measured crossover

Linux x86-64, AMD Ryzen AI 5 340, shared host. Each time pair shows p50
microseconds for seeds 7 and 31. Recall pools both seeds. The oracle ran
first on each query. Differences near parity are sensitive to load.

| Rows | k | ef | Exact µs | Graph µs | Recall |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 2,000 | 10 | 128 | 213 / 236 | 211 / 194 | 97.71% |
| 2,000 | 100 | 128 | 234 / 265 | 416 / 396 | 96.19% |
| 10,000 | 10 | 128 | 922 / 1,033 | 452 / 737 | 98.75% |
| 10,000 | 100 | 128 | 999 / 1,582 | 639 / 1,347 | 97.67% |
| 50,000 | 10 | 128 | 5,116 / 4,875 | 1,709 / 1,219 | 99.38% |
| 50,000 | 100 | 128 | 5,081 / 4,512 | 2,094 / 1,264 | 97.21% |
| 50,000 | 10 | 1,024 | 4,810 / 4,044 | 6,094 / 4,062 | 99.58% |
| 50,000 | 100 | 1,024 | 5,057 / 5,429 | 6,773 / 7,673 | 99.46% |

At 50,000 rows with 10% eligibility, raising ef from 128 to 1,024 moved
recall@10 from 97.08% to 99.17% and reduced exact retries from 5/48 to
zero. At k=100 it reduced retries from 48/48 to 31/48, with 99.75% final
recall and 19 ms median latency versus 13–15 ms for exhaustive search.

For hybrid top 10 at 50,000 rows and ef 128, lexical-only took 1,310 / 1,006 µs
and recovered 52.08% of exact hybrid hits. The graph union took 3,265 / 2,508 µs
and recovered 53.54%. Exact hybrid took 44,081 / 35,294 µs. Raising ef to
1,024 left recall@10 unchanged and improved recall@100 from 75.60% to 81.17%.

| Rows | Resident build ms | Graph build ms | Resident RSS KiB | Combined RSS KiB |
| ---: | ---: | ---: | ---: | ---: |
| 2,000 | 5 / 4 | 224 / 206 | 11,300 / 11,312 | 12,104 / 12,144 |
| 10,000 | 25 / 29 | 2,348 / 2,878 | 44,716 / 44,720 | 49,276 / 49,272 |
| 50,000 | 124 / 198 | 48,895 / 26,703 | 204,300 / 204,296 | 117,884 / 229,576 |

RSS is a process snapshot from Linux `VmRSS` immediately after each build.
Both include source records and allocator state. RSS fell during the longer
50,000-row run, so subtraction cannot reliably isolate graph memory. Peak
usage and production refresh costs remain open.
