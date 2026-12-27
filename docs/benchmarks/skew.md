# Import and sharding under skew

The [ranked import probe](../../scripts/skew-capacity.py) takes one or more release binaries. Each sample creates an independent database from JSON, starts a new paged reader twice, and verifies the exact total, distinct count and first two IDs. The input repeats one command or gives each row a different suffix. Every row owns a separate key. This measures skew in text values across hash ranges. See the [single-key update probe](../segments.md#capacity-checks) for skew in writes.

Build with `cargo build --release --locked -p indicis-cli`, then run `python3 scripts/skew-capacity.py target/release/indicis` on Linux. The probe reports elapsed import time including sync, user CPU time, process peak RSS, logical file sizes and first and repeat query times. The filesystem cache stays enabled. A first query reopens the store after import and can benefit from cached file pages.

## Measurements

Linux release builds, six runs per cell with executable order alternating. The baseline is the tree merged in #185. Each cell shows medians. The last four columns describe the updated writer and reader. Import time includes opening a new database, building a full batch and syncing immutable objects.

| Rows | Text | Baseline user s | Updated user s | Baseline elapsed s | Updated elapsed s | Peak KiB | Stored bytes | First ms | Repeat ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 20,000 | Repeated | 0.072 | 0.065 | 0.308 | 0.242 | 19,854 | 204,364 | 5.85 | 5.21 |
| 20,000 | Unique | 0.105 | 0.099 | 0.300 | 0.354 | 19,970 | 362,000 | 8.92 | 9.37 |
| 150,000 | Repeated | 0.469 | 0.343 | 0.847 | 0.704 | 99,706 | 996,507 | 23.70 | 22.36 |
| 150,000 | Unique | 0.699 | 0.681 | 1.091 | 1.183 | 99,994 | 2,154,299 | 88.46 | 83.20 |

Uniform groups of 64 rows reuse fragment membership. At 150,000 repeated rows this reduced median user CPU time by 27% and elapsed time by 17%. File sizes matched the baseline throughout. With unique text, elapsed imports were slower at both scales despite slightly lower CPU time. Sync latency varied, so measure the target filesystem before sizing writers. The batch import retains input records. Use [streaming imports](../stream-import.md) for bounded staging.

## Timeline frame rotation

Run `cargo test --release --locked -p indicis --test segments -- --ignored rotate_large_timeline`. The release probe rotated 4,000,001 distinct keys sharing one text, wrote and decoded each frame and verified the last three IDs after skipping 3,999,998 rows. On Linux the test executable took 5.75 seconds with 741,956 KiB peak RSS. The probe deliberately retains the entire view. Frame rotation bounds individual frames, while the total retained heap grows with the number of live keys. Use paged bases and host routing for a smaller resident working set.

## Static vocabulary skew

The [static probe](../static.md#query-input-and-errors) measures object requests around the typo expansion boundary, including an exact read after a rejected query. It requires no committed data files.
