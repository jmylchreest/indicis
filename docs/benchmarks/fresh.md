# One-shot ranked store searches

Use a fresh process for interactive history lookup. No worker, service or persistent plaintext cache is required. With the [demo database](../embedded.md#try-a-ranked-store), request newest keys as follows.

```sh
echo '{"text":"git","order":"recent","limit":10}' | target/release/indicis db recent demo
```

The response is an array of namespace and ID pairs. Use `db query` with the same input for scores, frequencies and exact counts. In Rust, `db.recent(&request, allow, cancel)?` checks eligibility before pagination. It requires recent order and rejects vector, context, highlight, grouping, statistics and output requests. Filters, distinct requests, complex matching and large offsets can use the full evaluator. The CLI assumes access to the entire store.

See [IRB5](../pages.md) for current writer behaviour, summary eligibility and paired measurements.

## IRB4 execution and migration

IRB4 stores each block newest first, breaking ties by namespace and ID. The manifest records the latest timestamp. After filling the requested prefix, the key lookup skips strictly older blocks. Equal timestamps remain eligible. Empty or constant timestamps and sparse matches can require most blocks. Ranked requests must still compute counts across eligible matches.

The IRB4 writer samples up to 64 rows to select up to 48 frequent one- to four-byte fragments per block. It calculates exact row bitmaps over every word and discards lists with few uniform words to limit storage overhead. Queries intersect available masks, checking remaining substrings literally. Sampling never establishes absence. The complete store check regenerates accelerators. Run `db verify DIR` on imported stores. A fast search only checks the objects it reads.

The reader accepts older JSON, IRB2 and IRB3 data. Writes update affected blocks. Use `db compact DIR HEAD` to upgrade the entire live generation. Upgrade readers first. Existing retention and [privacy requirements](../privacy.md) apply. The optional [resident view](../resident.md) can load and refresh the same blocks.

## Measurements

Linux amd64, one million synthetic records, newest ten keys checked on every request. [Raw lexical measurements](../../benches/results/fresh.jsonl) give milliseconds as median and p95 for five repetitions after the first query. Each process timing includes a new CLI, an exclusive store lease and JSON input and output. OS filesystem caches were uncontrolled. Timings vary with system load.

| Query | Ranked at 5bdbf5c | Ranked IRB4 | Keys IRB4 |
| --- | ---: | ---: | ---: |
| git | 402.90 | 228.86 | 7.03 |
| it | 443.80 | 230.01 | 4.78 |
| row9 | 59.85 | 54.22 | 4.45 |
| row1234 | 20.84 | 18.79 | 18.93 |
| canary | 6.86 | 2.15 | 3.05 |
| absent | 4.16 | 2.56 | 2.55 |

The synthetic dataset uses increasing timestamps. Every row contains git and a word beginning with row. The last record also contains canary. A common term can fill a page quickly. The longer row1234 fragment forces more reads. The directory grew from 10,662,382 to 11,380,592 bytes. The measured build including batched commits and garbage collection rose from 6.15 to 6.81 seconds.

The optional resident mode held 62.3 MiB after its first response, down from 479.6 MiB. These are Linux RSS samples, excluding peak construction memory. First response fell from 1,996 to 651 ms in an isolated run. Warm medians fell from 74.03 to 0.082 ms for it and from 39.23 to 2.06 ms for row9. Some lookups regressed. The git median rose from 0.027 to 0.095 ms and row1234 rose from 0.24 to 1.03 ms. A repeat under load took 1,115 ms to open and 4.16 ms for row9. Both runs are included.

### Exact vectors

The direct binary reader streams a vector field and retains a bounded set of winners. Sparse and enriched data can use the attribute decoder. The resident path scores four rows per tile, allowing SIMD for dot products and cosine while keeping the same addition order per row. Euclidean distance retains fused operations. Packed double multiplication was observed in the x86-64 release binary. Code generation depends on the target.

The paired run checked 31 deterministic top-ten L2 queries on 10,000 vectors of dimension 16 against a NumPy exhaustive scan. Median fresh CLI latency fell from 19.50 to 5.65 ms and the open session fell from 14.71 to 5.45 ms. Resident L2 rose from 0.461 to 0.517 ms. The measurements support the direct disk path. They do not establish a speedup for resident L2. Filtered, grouped and hybrid workloads still need separate measurement.

## Reproduction

Set BASELINE to the release CLI built at 5bdbf5c. The [comparison guide](comparison.md) lists Python dependencies.

```sh
cargo build --locked --release --workspace
python3 benches/compare.py --rows 1000000 --runs 5 --engines previous,resident --binary "$BASELINE"
python3 benches/compare.py --rows 1000000 --runs 5 --engines fresh,resident
for mode in query shell resident; do
  for bin in "$BASELINE" target/release/indicis; do
    python3 benches/vectors.py --binary "$bin" --mode "$mode" --runs 31
  done
done
```
