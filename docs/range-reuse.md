# Scattered v4 writes

[Issue #238](https://github.com/jmylchreest/indicis/issues/238) asks how
much work the grouped writer can avoid when several checkpoints revisit
the same leaf. It also asks how that compares with ordering independent
edits by routing root.

On this synthetic sample the writer decoded **58.4% fewer primary block
bytes** during construction for 128 scattered replacements. The reduction
was 48.7% for delete/insert churn and 31.5% for dense replacements.
Grouping independent sparse edits by root alone cut visits from 110 to
45. The writer then saved another 8.4% of decoded bytes on that grouped
stream. For grouped dense edits it saved only 1.8%. The results do not
estimate the saving on a full source-tree replay.

## What the writer remembers

The incremental writer verifies the base at open. For a fixed block row
limit below 4,096 and no extra clustering or byte target, it can remember
the greatest key of each block before chronological sorting. This is
local to one writer lease. It retains no record payloads in this table.

A later visit requires the same immutable leaf, matching policy and
compatible block boundaries. Inserts and deletes can shift subsequent
groups. The writer reads those blocks until alignment returns. It falls
back to a full rewrite when a split might be needed or coverage is
uncertain. The publication verifier still checks changed leaves. A
no-op that reuses the same leaf must still check the stored bytes.
Restart recovery keeps its full verification.

## Workload and checks

The [burst probe](../crates/indicis/examples/burst_probe.rs) starts
each process with a fresh v4 import of 4,096 records, each containing
4,096 deterministic opaque bytes. The initial leaf target is 128 rows,
with at most eight rows per independently compressed block. There are
64 journalled submissions, one request per group and eight groups per
packed asynchronous checkpoint, with an 8 MiB cap and 30 s timeout.
Each run checks that eight generations are published and calls
`flush` to wait for the last one.

- **Sparse** replaces 128 existing records, two per submission.
- **Churn** deletes 128 existing records and inserts 128 new identities
  in a disjoint key space.
- **Dense** replaces 4,032 existing records, 63 per submission.

**Input** walks a fixed permutation of the original keys. **Grouped**
stably sorts those edits by `range_root` of the original key. Inserted
keys in churn can route elsewhere. Only independent changes are reordered.
Grouping changes which records become visible at each checkpoint. Use it
only when the application permits different intermediate snapshots.

A second thread projects opaque bytes from leased generation one with a
4 MiB reader budget, checks the exact bytes against the original record
and waits 1 ms between reads. Each run closes the writer, reopens through
recovery, verifies the snapshot, then walks every final record and
compares all fields against the expected revision map. A duplicate,
missing or unexpected record fails the run.

## Leaf construction

Paired values show **control / retained boundaries**. The first three
columns count visits and distinct leaves common to both builds, followed
by blocks skipped with retained boundaries. The control skipped none.
Reused after decoding measures blocks which were read and decoded, then
carried forward without encoding again.

| Workload | Visits | Distinct leaves | Blocks skipped | Block fetches | Stored MiB | Decoded MiB | Reused after decoding MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse input | 110 | 41 | 803 | 1,375 / 572 | 42.17 / 17.55 | 43.56 / 18.13 | 39.43 / 14.00 |
| Sparse grouped | 45 | 41 | 46 | 549 / 503 | 16.80 / 15.39 | 17.35 / 15.90 | 13.48 / 12.02 |
| Churn input | 175 | 45 | 1,032 | 2,185 / 1,153 | 66.95 / 34.33 | 69.16 / 35.46 | 43.90 / 10.20 |
| Churn grouped | 132 | 45 | 784 | 1,682 / 898 | 51.47 / 26.67 | 53.17 / 27.55 | 38.56 / 12.94 |
| Dense input | 360 | 45 | 1,374 | 4,248 / 2,874 | 129.83 / 88.90 | 133.94 / 91.73 | 48.37 / 6.16 |
| Dense grouped | 52 | 45 | 12 | 626 / 614 | 19.13 / 18.79 | 19.76 / 19.40 | 0.65 / 0.29 |

Counts cover primary block fetches during leaf construction. Stored
bytes count returned block payloads before decompression. Decoded bytes
count their uncompressed representation. These exclude directories,
base verification and the separate verification before publication.
They do not measure physical disk traffic. All visits fit in the
65,536-entry distinct slot tracker. Peak route charges cover the
boundary table within its 4 MiB allowance, excluding the slot tracker.

## Publication and retention

| Workload | Encoded MiB | Object MiB | Journal KiB | Locator KiB | File syncs | Growth MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse input | 4.13 | 4.36 | 557.2 | 130.2 | 185 | 4.44 |
| Sparse grouped | 3.87 | 3.90 | 557.2 | 76.8 | 182 | 3.95 |
| Churn input | 25.26 | 25.04 | 561.1 | 406.1 | 272 | 25.25 |
| Churn grouped | 14.61 | 14.57 | 561.1 | 267.3 | 226 | 14.72 |
| Dense input | 85.59 | 84.26 | 17,053.9 | 665.9 | 549 | 84.81 |
| Dense grouped | 19.13 | 18.75 | 17,053.9 | 232.6 | 245 | 18.88 |

The two builds produced the same counters in this table for each edit
order. Encoded bytes count primary data before compression.
Object bytes count installed immutable files. Journal and locator
bytes are separate counters and can include replacements. Growth
measures the difference in regular file lengths between import and
writer close, retaining all generations. No collection or pack sweep
runs here. File syncs span the writer workers.

## Time and memory

Pairs use the same order as above. The route charge applies to the
indexed writer only. The control retained no boundaries.

| Workload | Open ms | Leaf read ms | Verify ms | Update ms | Reader p95 µs | Peak RSS MiB | Peak routes KiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse input | 370.0 / 82.9 | 307.4 / 60.9 | 169.4 / 119.5 | 2,674 / 1,500 | 3,097 / 1,885 | 13.1 / 13.8 | 74.2 |
| Sparse grouped | 36.7 / 170.7 | 54.7 / 59.8 | 37.1 / 35.7 | 365 / 1,309 | 2,212 / 2,211 | 13.3 / 13.6 | 74.2 |
| Churn input | 202.7 / 79.7 | 235.7 / 120.0 | 142.6 / 111.2 | 3,831 / 1,329 | 1,682 / 1,833 | 13.2 / 13.8 | 80.2 |
| Churn grouped | 50.8 / 32.6 | 199.6 / 72.5 | 132.4 / 79.8 | 1,076 / 665 | 2,021 / 1,853 | 13.2 / 13.2 | 80.4 |
| Dense input | 17.0 / 17.8 | 649.5 / 243.5 | 263.3 / 234.9 | 5,215 / 5,736 | 1,853 / 1,373 | 15.9 / 17.4 | 80.2 |
| Dense grouped | 44.9 / 147.0 | 65.8 / 78.5 | 66.8 / 53.1 | 1,330 / 1,609 | 1,990 / 1,764 | 16.4 / 16.1 | 80.2 |

The update time rose for grouped sparse changes and both dense cases.
Reader p95 rose for input-order churn. The route charge peaked at
80.4 KiB. Whole-process RSS rose by up to 1.5 MiB in the medians.
Across all 36 runs, 46,506 pinned lookups returned the expected bytes.
The longest lookup took 172 ms. The longest individual file sync took
3.53 s. Even writer open, which precedes the first retained boundary,
varied substantially. These timings do not establish a general speedup.

Linux amd64 release builds used Rust 1.101.0 and the default codec (LZ4).
Each timing is a median of three processes per case. The order of the
two builds alternated across repetitions.
Open includes the base verification. Update covers generating and
submitting the edit batches through the last publication barrier.
Leaf read and verification times overlap other work. Reader p95 uses
the nearest rank in each process. Peak RSS comes from
Linux `wait4` for the whole process, including import and verification.
Other builds and filesystem syncs shared the host. Treat these times
as workload observations and repeat on deployment hardware.

The paired runs used the development build before the final no-op
recheck refinement. A separate replay of all six cases on the RC7
build reproduced the block, byte and file sync counts. The same
workloads on `fe916ce` with only the probe added reproduced the
control's decode volume and publication counters.

## Reproduction

The comparison keeps incremental verification enabled in both builds.
For the instrumented control, in a separate checkout change only the
second argument to `Monitor::new` in
[group.rs](../crates/indicis/src/engine/durable/ranges/group.rs) to
`false`. This disables boundary retention without changing the
verification policy or checkpoint schedule.

Run these commands for each build. Each invocation prints one JSON
object containing all writer diagnostics and concurrent reader timings.

```sh
cargo build --locked --release -p indicis --example burst_probe
probe=target/release/examples/burst_probe
for order in input prefix; do
    "$probe" stable 128 16 "$order" opaque
    "$probe" churn 128 16 "$order" opaque
    "$probe" stable 4032 504 "$order" opaque
done
```
