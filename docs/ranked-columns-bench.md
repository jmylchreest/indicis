# Ranked string column measurements

[Issue 234](https://github.com/jmylchreest/indicis/issues/234) and
[issue 235](https://github.com/jmylchreest/indicis/issues/235) concern the
strings inside each independently readable block. The comparison holds the
outer codec fixed. Each pair is **IRB5 / IRB7**, using the same executable
with the opt-in switch off and on. The benchmark records have no opaque
fields.

For 4,160 shuffled records, primary bytes fell by 63.9% raw, 49.0%
with LZ4 and 52.0% with gzip. The corresponding LZ4 edit added 113,146
bytes instead of 218,357. Even the unique-text LZ4 case saved 12.4%,
but the 32-row metadata and the cost of rewriting an entire block for
one small change remain important.

The saving did not guarantee lower latency. Shuffled LZ4 warm search
p95 rose from 5.94 to 7.58 ms. The unique LZ4 import took 345 ms
instead of 88 ms in the five-pair series, despite lower thread CPU time.
Keep compact columns opt-in and measure on production-shaped data.
The results describe a synthetic partition, so they cannot establish the
saving on the kernel replay in the two issues.

## Workload and checks

The [integration test](../crates/indicis/tests/ranked_columns.rs) assigns
26-byte mixed-case IDs to one hash partition. Descending timestamps fix the
physical order. The two sizes are a single 32-row block and a short 64-row
prefix followed by a 4,096-row block. The test reads the initial manifest
to check the block count and final block size.

- **Runs** has a constant language and namespace, three kinds, repeated
  file paths, common text, mostly empty signatures and documentation, and
  a definition missing every seventh row. Paths change every four rows in
  small blocks and every 32 in large blocks.
- **Shuffled** permutes the path and kind assignments. The same 128
  distinct paths in the large grouped block become 130 in the shuffled
  block as the first 64 rows take a different sample. Small blocks have
  eight paths.
- **Unique** uses distinct primary text and distinct values within each
  present string field, with the same namespace and ID distribution.

An independent in-memory `Index` checks scores, ordering across ties,
byte spans, projections, filters, counts, groups and aggregates. The test
checks every walked record through a sparse replacement and deletion,
weighted postings, restart and compaction in both directions. It also
checks the required snapshot formats and the v4 batch projection of
missing, null, empty and non-empty values in caller order.

## Storage and maintenance

All sizes are logical bytes. **Primary** includes only the initial ranked
record blocks. **Store** includes metadata, policy and catalogue files.
**Edit** measures new file bytes for one middle-row documentation update
after reopening the writer. **Repack** measures additional bytes for full
compaction. **Live** counts files after collecting obsolete snapshots.
The probe uses standalone immutable files. These deltas exclude transient
writes and filesystem overhead. They do not measure device I/O.

| Rows, ordering, codec | Primary | Store | Edit | Repack | Live |
| --- | ---: | ---: | ---: | ---: | ---: |
| 32 runs raw | 4159 / 1648 | 6417 / 3906 | 6421 / 3910 | 2498 / 2498 | 6663 / 4152 |
| 32 runs LZ4 | 2033 / 1090 | 4292 / 3349 | 4298 / 3356 | 2395 / 2395 | 4436 / 3494 |
| 32 shuffled raw | 4159 / 1684 | 6417 / 3942 | 6421 / 3946 | 2498 / 2498 | 6663 / 4188 |
| 32 shuffled LZ4 | 2079 / 1137 | 4338 / 3396 | 4344 / 3403 | 2395 / 2395 | 4482 / 3541 |
| 32 unique raw | 5211 / 3362 | 7537 / 5688 | 7537 / 5688 | 2371 / 2371 | 7584 / 5735 |
| 32 unique LZ4 | 2566 / 1944 | 4893 / 4271 | 4895 / 4272 | 2372 / 2372 | 4942 / 4319 |
| 4160 runs raw | 535538 / 184569 | 555595 / 204626 | 531064 / 185476 | 530508 / 184873 | 555600 / 204631 |
| 4160 runs LZ4 | 208998 / 108914 | 212505 / 112421 | 209564 / 111039 | 208421 / 110357 | 212517 / 112436 |
| 4160 shuffled raw | 535538 / 193129 | 555595 / 213186 | 531045 / 193941 | 530489 / 192562 | 555600 / 213191 |
| 4160 shuffled LZ4 | 217878 / 111009 | 221385 / 114516 | 218357 / 113146 | 217187 / 112194 | 221397 / 114531 |
| 4160 shuffled gzip | 138488 / 66435 | 142023 / 69970 | 139044 / 69151 | 139331 / 68376 | 142019 / 69960 |
| 4160 unique raw | 693724 / 449395 | 699156 / 454827 | 688653 / 448076 | 688447 / 447906 | 699157 / 454828 |
| 4160 unique LZ4 | 293454 / 256930 | 298887 / 262363 | 294499 / 258741 | 294069 / 258545 | 298901 / 262366 |

## Time and memory

Build includes database import, indexing, encoding and publication of
pre-generated records. Repack runs after the edit. CPU comes from the
calling thread's Linux scheduler counter. RSS is the process high-water
mark through verification, including the input records. All times are
milliseconds except the amortised build CPU in microseconds per row.

| Rows, ordering, codec | Build | Build CPU | µs CPU/row | Repack | Repack CPU | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 32 runs raw | 5.8 / 4.7 | 1.8 / 1.6 | 56.83 / 49.10 | 7.4 / 3.7 | 1.3 / 1.3 | 6.3 / 6.3 |
| 32 runs LZ4 | 5.1 / 10.3 | 1.5 / 1.5 | 46.54 / 46.69 | 9.1 / 4.9 | 1.5 / 1.2 | 6.3 / 6.3 |
| 32 shuffled raw | 6.5 / 9.9 | 1.4 / 1.6 | 45.16 / 50.61 | 9.4 / 14.6 | 1.5 / 1.7 | 6.3 / 6.3 |
| 32 shuffled LZ4 | 5.4 / 8.0 | 1.6 / 1.7 | 50.79 / 51.73 | 9.1 / 8.3 | 1.4 / 1.4 | 6.3 / 6.3 |
| 32 unique raw | 11.8 / 11.3 | 2.1 / 2.0 | 65.60 / 62.83 | 3.6 / 4.4 | 1.1 / 1.0 | 6.3 / 6.3 |
| 32 unique LZ4 | 12.4 / 7.7 | 1.8 / 1.5 | 55.24 / 46.88 | 5.7 / 5.8 | 1.0 / 1.1 | 6.3 / 6.3 |
| 4160 runs raw | 41.4 / 40.2 | 28.9 / 28.5 | 6.95 / 6.86 | 32.3 / 51.8 | 28.3 / 32.4 | 13.9 / 13.9 |
| 4160 runs LZ4 | 36.5 / 48.2 | 25.4 / 24.6 | 6.10 / 5.91 | 83.5 / 45.6 | 26.2 / 33.8 | 14.2 / 13.3 |
| 4160 shuffled raw | 48.7 / 49.2 | 27.3 / 31.8 | 6.57 / 7.64 | 52.7 / 41.4 | 34.1 / 33.6 | 13.9 / 13.9 |
| 4160 shuffled LZ4 | 42.8 / 69.0 | 28.8 / 29.4 | 6.92 / 7.06 | 32.5 / 36.4 | 28.5 / 33.8 | 13.9 / 13.3 |
| 4160 shuffled gzip | 68.9 / 65.2 | 37.0 / 39.7 | 8.89 / 9.56 | 69.2 / 62.8 | 40.0 / 37.0 | 14.2 / 13.4 |
| 4160 unique raw | 116.5 / 109.3 | 31.4 / 35.7 | 7.55 / 8.59 | 122.2 / 65.5 | 38.3 / 38.8 | 15.7 / 14.2 |
| 4160 unique LZ4 | 87.7 / 345.4 | 32.1 / 28.3 | 7.72 / 6.81 | 139.1 / 161.9 | 37.8 / 36.4 | 15.2 / 14.3 |

## Selective reads

A single ranked match in the last row projects the path. The probe checks
the exact ID, total and path on each call. **Decoded** is the reader's
primary page byte counter across one cold and one warm search. Cold uses
a fresh reader and warm immediately repeats the call. Opening the reader
is outside the timer. The OS page cache remains warm. The separate v4
point test imports 4,096 shuffled records at the default LZ4 setting and
projects one path by the last ID with an 8 MiB reader budget.

| Rows, ordering, codec | Decoded bytes | Cold p95 µs | Warm p95 µs |
| --- | ---: | ---: | ---: |
| 32 runs raw | 4159 / 1648 | 88 / 86 | 46 / 51 |
| 32 runs LZ4 | 4159 / 1648 | 65 / 61 | 40 / 46 |
| 32 shuffled raw | 4159 / 1684 | 87 / 100 | 53 / 83 |
| 32 shuffled LZ4 | 4159 / 1684 | 125 / 120 | 71 / 81 |
| 32 unique raw | 5211 / 3362 | 176 / 120 | 60 / 69 |
| 32 unique LZ4 | 5211 / 3362 | 241 / 203 | 65 / 67 |
| 4160 runs raw | 527087 / 181452 | 8334 / 5740 | 7306 / 5241 |
| 4160 runs LZ4 | 527087 / 181452 | 6822 / 7095 | 5562 / 6195 |
| 4160 shuffled raw | 527068 / 189141 | 9640 / 7345 | 8202 / 6216 |
| 4160 shuffled LZ4 | 527068 / 189141 | 7614 / 7272 | 5941 / 7576 |
| 4160 shuffled gzip | 527068 / 189141 | 19031 / 9569 | 13142 / 6902 |
| 4160 unique raw | 683015 / 442474 | 7634 / 9529 | 7293 / 8187 |
| 4160 unique LZ4 | 683015 / 442474 | 8399 / 8185 | 7239 / 6310 |
| 4096 shuffled LZ4 (point) | – | 2301 / 1635 | 306 / 293 |

## LZ4 repeat

To check two slow results, we ran eleven further pairs of the 4,160-row
LZ4 cases, alternating which setting went first. The large unique import
slowdown and the shuffled warm slowdown did not repeat. Unique warm p95
and build CPU did increase in this series. Individual runs included
multi-second write stalls on the shared host, so the timing results
need isolation before interpreting them as a regression or a speedup.
The block sizes were identical across both series.

| Shape | Build ms | Build CPU ms | Cold p95 µs | Warm p95 µs |
| --- | ---: | ---: | ---: | ---: |
| Shuffled | 127.3 / 83.5 | 17.5 / 22.2 | 4404 / 3789 | 3575 / 3525 |
| Unique | 78.8 / 61.5 | 16.7 / 18.8 | 3121 / 4101 | 2244 / 3604 |

## Fixed-width and packed identifiers

For 4,096 distinct 26-byte IDs, a fixed-width IRB7 stream takes 106,498
bytes including its tag and width. The equivalent IRB5 string list takes
122,880 bytes. Values stay directly addressable in the decoded block.
No interpretation of digits, case, leading zeros or Unicode is required.

The `probe::decimal_ids` experiment evaluates a narrower option. Every
26-digit decimal value fits in 87 bits. The prototype stores each value
as 11 little-endian bytes, then reconstructs and checks all 26 characters.
The test measures an isolated column, including one byte of prototype
metadata and the LZ4 envelope where applicable.

| 4,096 IDs | Fixed | Packed decimal | Fixed + LZ4 | Packed decimal + LZ4 |
| --- | ---: | ---: | ---: | ---: |
| Sequential | 106498 | 45057 | 20993 | 16404 |
| Shuffled across 26 digits | 106498 | 45057 | 101361 | 45236 |

This specialised form would need an ASCII-decimal contract and reconstructed
strings for comparisons, cached offsets and results. The workload in
[#235](https://github.com/jmylchreest/indicis/issues/235) establishes a
width, without guaranteeing a decimal alphabet. IRB7 keeps IDs as exact
borrowed bytes. The prototype is confined to the test.

```sh
cargo test --locked -p indicis --test ranked_columns -- --ignored --exact probe::decimal_ids --nocapture
```

## Reproduction

Measured on Linux x86-64, AMD Ryzen AI 5 340, Rust 1.101.0, release
optimisation, default features. Five pairs of fresh processes per case
alternated which setting ran first. Cells are medians, with each process
reporting nearest-rank p95 over 31 cold and 31 warm samples. Other work
shared the host. Filesystem syncs and scheduling affected timings,
particularly for small writes. Recheck latency on the intended hardware
and workload before changing policy.

Run the routine checks and a single pair from the repository root.
The ignored measurement tests use Linux `/proc`. Vary `ROWS` over 32 and
4160, `SHAPE` over runs, shuffled and unique, and `CODEC` over raw and
lz4. The additional shuffled 4160-row case uses gzip level 1.

```sh
cargo test --locked --release -p indicis --test ranked_columns
for compact in false true; do
  COMPACT="$compact" ROWS=4160 SHAPE=shuffled CODEC=lz4 \
    cargo test --locked --release -p indicis --test ranked_columns \
    -- --ignored --exact probe::measure --nocapture
  COMPACT="$compact" cargo test --locked --release -p indicis \
    --test ranked_columns -- --ignored --exact probe::point --nocapture
done
```
