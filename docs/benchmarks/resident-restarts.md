# Resident cold starts

**Defer persistent acceleration.** The synthetic literal trigram cache repaid
its publication cost after roughly two to three unchanged restarts. Loading
still requires authorized records and compatible configuration. A production
design would also need protected storage, retention and cleanup after hard
crashes. This experiment ships no cache reader, writer, Go option or new
format. Existing resident configuration and storage contracts are unchanged.

## Reproduce

Use Linux and the release profile. Run the correctness test first.

```sh
cargo test -p indicis --locked --release --lib restart_and_invalidation
cargo test -p indicis --locked --release --lib measure_restarts -- --ignored --nocapture
```

The [test module](../../crates/indicis/src/engine/durable/resident/planner/cold_start.rs)
generates AIDE-shaped symbol names, including a 5,164-row case. It measures
literal trigrams only. Prepared tokens, Bolt, real checkout contents and
multi-field policies are outside the timing experiment. Every trial starts
a fresh process and then repeats the open inside it. Cold means a fresh
process with normal filesystem caching. Warm means reopening after dropping
the first snapshot. Both include building trusted rows and resident chunks.
No attempt was made to clear OS page caches.

Each pair is cold / warm. Times are milliseconds. RSS in KiB is Linux
VmRSS after the first hit. Each column is the median of three trials on
a shared Ryzen AI 5 340 host with Rust 1.97.1. The lazy variant defers the
whole build until the first query. Reload includes validation and rehashing.

| Rows | Mode | Open ms | First query ms | RSS KiB |
| ---: | --- | ---: | ---: | ---: |
| 5,164 | Rebuild | 28.9 / 26.8 | 0.23 / 0.31 | 9,100 / 9,440 |
| 5,164 | Lazy | 14.1 / 14.2 | 17.42 / 16.54 | 9,096 / 9,372 |
| 5,164 | Reload | 16.1 / 13.0 | 0.28 / 0.26 | 9,128 / 9,404 |
| 20,000 | Rebuild | 103.3 / 87.8 | 0.35 / 0.59 | 19,652 / 12,324 |
| 20,000 | Lazy | 55.1 / 34.1 | 65.13 / 42.01 | 19,696 / 12,356 |
| 20,000 | Reload | 56.0 / 47.1 | 0.22 / 0.35 | 19,664 / 12,324 |
| 80,000 | Rebuild | 400.5 / 433.1 | 0.60 / 0.64 | 62,412 / 79,140 |
| 80,000 | Lazy | 204.6 / 207.1 | 264.58 / 270.27 | 62,444 / 79,124 |
| 80,000 | Reload | 295.6 / 193.0 | 0.91 / 0.69 | 62,480 / 80,072 |

For each cold trial compute open + first query − base snapshot time. Savings
are the difference of the rebuild and reload medians for that quantity.
Divide a single measured publication time by savings to estimate payback.
The write includes a separate pass over raw trigrams and a file sync.

| Rows | Cache bytes | Write ms | Saved ms | Restarts to repay |
| ---: | ---: | ---: | ---: | ---: |
| 5,164 | 495,428 | 31.87 | 15.00 | 2.12 |
| 20,000 | 1,904,215 | 95.23 | 48.57 | 1.96 |
| 80,000 | 7,617,949 | 438.73 | 181.79 | 2.41 |

## Compatibility and invalidation

Each private temporary file contains a version byte, a digest over synthetic
source identity, scope, field and analyzer configuration, engine options
and ordered row identity and text, then raw three-byte keys with little-endian
u16 counts and sorted row IDs, and a CRC32. The loader bounds-checks posting
lists and rehashes keys for each process. This test representation assumes
a trusted private directory. CRC catches accidental damage and provides no
authentication. Raw trigrams can disclose content. Use synthetic data only.

For six probes per case, the test checks complete results against both an
uncached resident and a clean rebuild. Two of two chunks survive restart.
Editing one symbol in one source chunk rebuilds that chunk alone. Changing
the scope or switching the field to identifier analysis invalidates both.
Corrupting the version or checksum, or truncating a file, loses only the
affected chunk. Dropping a partial staged write preserves the previous
entry and removes the temporary file. The test closes the entire cache
directory afterward. A hard process kill and untrusted storage are untested.
