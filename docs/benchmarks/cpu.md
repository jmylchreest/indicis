# Cold and resident search profiles

Measured commit `b8ce606` on Linux x86-64. [Open the interactive flame graphs](../../benches/results/flames.html) locally in a browser. Select a profile, zoom with a click or highlight a function. The default view collapses intermediate calls. Full stacks show the sampled frames including inlined functions. [Raw benchmark results](../../benches/results/cpu.jsonl) include both 100k and 1M rows.

See the [IRB5 follow-up](../pages.md) for the changes and paired measurements after this profile.

## Where to invest

1. **Read less per one-shot request.** In `db recent`, block reads accounted for 65% of git CPU samples and 69% for row1234. Gzip decoding alone was on 57% and 59% of stacks respectively. Page opening was another 21–23%. Test a small independently readable newest-first key and text section with per-section integrity checks. Preserve timestamp ties, permission checks, backfill and encrypted storage. Benchmark bytes read, store growth and p95 across common, rare and long fragments.
2. **Reduce work for exact totals.** The full git ranking took 240 ms versus 5.38 ms for keys. Block reads appeared in 42% of ranked samples. Experiment with persistent per-text IDs and exact frequency summaries. Only use summaries when filters, permissions and duplicate handling permit exact answers. Keep the scan oracle and compare against repeated commands as well as unique ones.
3. **Improve fragment coverage.** In warm row9, substring checks appeared in 85% of stacks. Measure how often each block lacks a useful bitmap and test a bounded prefix directory or sparse postings. Warm git spent 68% in matching including 29% in bit counting. Try per-block population counts for single-fragment queries. Keep fallback matching for arbitrary fragments.
4. **Optimise resident startup only where needed.** Global assembly took 36% of lifecycle samples and chunk creation 29%, including 20% in string interning. Test pooling repeated fields selectively. Avoid interning high-cardinality IDs by default if duplicate checks and memory estimates support that change.

These are inclusive shares of sampled CPU time. Parent and child shares overlap. The profiles do not measure filesystem waits, scheduling delays or all dynamic loader costs. The flame graphs aggregate stacks, so horizontal position does not represent elapsed time. Scope is synthetic local search. No personal history was used.

## One million records

Each record contains git and one distinct numbered word. Only the newest contains canary. Every timed query and warm-up checks the ordered IDs of the top ten or all available hits. Each cell is a median in milliseconds from nine repetitions after one initial request. Fresh means a new process and store open per request. Filesystem caches were uncontrolled.

| Fresh process | git | canary | absent | Store MB |
| --- | ---: | ---: | ---: | ---: |
| Indicis ranked | 240.04 | 2.81 | 2.47 | 11.38 |
| Indicis newest keys | 5.38 | 2.85 | 2.82 | 11.38 |
| Indicis paged timeline | 0.98 | 2.07 | 1.38 | 6.07 |
| SQLite FTS5 CLI | 1.98 | 2.01 | 1.54 | 44.52 |
| Atuin 18.29.0 | 17.73 | 148.19 | 153.54 | 1,088.39 |

| Open session | git | canary | absent |
| --- | ---: | ---: | ---: |
| Indicis resident CLI | 0.460 | 0.064 | 0.047 |
| SQLite FTS5 | 0.136 | 0.017 | 0.016 |
| Tantivy 0.27 | 8.505 | 0.037 | 0.036 |

The timeline uses three partitions and returns keys. The ranked and resident APIs also compute totals, distinct text counts and frequencies. Atuin imports a synthetic isolated zsh history and stores additional metadata. SQLite uses row ID as recency. Tantivy uses a fast field. Both use token matching and the session measurements call Python bindings directly. Indicis resident includes pipe and JSON costs. Directory sizes count logical bytes. SQLite CLI was run separately. Atuin's first post-import git call took 2.10 s, excluded from the median.

The resident first response took 745 ms and process RSS after that response was 62.6 MiB. Under variable machine load a separate 31-run resident check measured 662 ms to first response, 0.220 ms for git and 2.34 ms for row9, compared with 3.95 ms for row9 in the initial run. Fresh git key p95 was 10.94 ms. With nine samples p95 is the slowest observation. Repeat under controlled load before setting budgets.

For 31 exact L2 queries at 10k rows and 16 dimensions, the fresh CLI median was 6.18 ms and resident was 0.677 ms. The in-process USearch exact medians were 0.271 and 0.232 ms respectively. Both implementations matched NumPy's ordered top ten.

## Paired compression experiment

The [compression benchmark](../../benches/block_sizes.py) compacts two independent copies, collects obsolete blocks and alternates between copies using the same release executable. It compares full JSON results. Medians exclude the first call and use eleven timed processes per configuration.

| Measurement | Gzip level 1 | Raw blocks |
| --- | ---: | ---: |
| Directory MB | 11.70 | 58.94 |
| Newest git ms | 4.90 | 4.07 |
| Newest row9 ms | 6.47 | 4.09 |
| Newest row1234 ms | 19.40 | 10.21 |
| Ranked git ms | 232.04 | 178.98 |

Raw blocks increased storage fivefold for a 17% median improvement on newest git. Keep compression enabled by default. Both stores were compacted for the experiment, so their layouts differ from the main comparison.

## Reproduction

Run from the repository root with a private TMPDIR on a local filesystem. Use the [benchmark dependencies](comparison.md) plus SQLite CLI, GNU binutils, gperftools and Python 3.12. The [CPU harness](../../benches/cpu.py) uses 64-bit Linux gperftools on the explicit benchmark child only. It requests 1,000 Hz sampling. Resident lifecycle covers open, one query and teardown. Warm samples start after one checked response and stop before EOF. The profiling build adds debug information. Timings use the ordinary release build. The saved synthetic stores, binaries and unredacted profiler files stay local.

```sh
cargo build --release --offline --locked --workspace
for n in 100000 1000000; do
  python3 benches/compare.py --rows "$n" --runs 9 --engines full,sqlite,tantivy,timeline,atuin,sqlite-cli --save-store "$TMPDIR/store$n"
done
db="$TMPDIR/store1000000/db"
python3 benches/compare.py --rows 1000000 --runs 31 --engines resident
python3 benches/block_sizes.py "$db"
for mode in query resident; do
  python3 benches/vectors.py --mode "$mode" --runs 31
done
CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --target-dir target/cpu --release --locked -p indicis-cli
python3 benches/cpu.py "$db" --binary target/cpu/release/indicis --output "$TMPDIR/flames.html"
```
