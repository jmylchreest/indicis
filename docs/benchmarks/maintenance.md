# Ranked maintenance under edits

The [opt-in workload](../../go/maintenance_soak_test.go) uses two closed-loop readers, a pinned reader and one writer. Each edit replaces one synthetic symbol with a new ID. A forced rewrite of up to four buckets and 8 MiB follows every write. Every read checks its exact expected ID and count against the returned generation. The first deliberately stale preparation must fail publication. The pin must delay collection, and reopening must recover the last ID. Both runs passed with one deliberate retry each and zero mismatches.

Linux amd64, AMD Ryzen AI 5 340, release native library, shared machine. Each row covers 50 edits and 50 publications. Times include Go transport. Writer p95 measures whole synchronous calls including contention. Reader quantiles are per completed search. The closed-loop stream can undersample long stalls.

| Rows | Reads | Seconds | Reader p50 / p95 / p99 µs | Commit p95 ms | Publish p95 ms | Peak process KiB |
| ---: | ---: | ---: | --- | ---: | ---: | ---: |
| 5,000 | 13,321 | 0.757 | 22 / 38 / 3,510 | 10.11 | 4.32 | 50,968 |
| 20,000 | 27,416 | 6.065 | 52 / 108 / 2,016 | 67.60 | 29.63 | 532,160 |

| Rows | New staged block bytes | Directory growth while pinned | Bytes per changed JSON byte | Bytes collected |
| ---: | ---: | ---: | ---: | ---: |
| 5,000 | 0 | 4,944,324 | 887 | 4,946,668 |
| 20,000 | 394,534 | 12,311,917 | 2,209 | 12,314,001 |

Directory growth counts immutable blocks and manifests before collection, divided by 5,573 bytes of changes for the ratio. This measures logical storage amplification and excludes temporary writes, filesystem metadata and device amplification. The smaller collection reused all staged block IDs. Collection also retired earlier generations from setup. Peak process RSS includes Go, Rust, fixture construction and collection. These short runs exercise correctness and expose high write amplification for tiny edits. Longer runs are opt-in and require disk space for all generations until final collection.

Run `./scripts/build-purego`, then in `go/` run `INDICIS_SOAK_ROWS=20000 INDICIS_SOAK_EDITS=50 go test . -run '^TestMaintenanceSoak$' -count=1 -v`. To isolate peak RSS, compile with `go test -c` and measure the executable with Linux wait4 using `-test.run '^TestMaintenanceSoak$' -test.v`. Increase the edit count and test timeout for longer soaks.

## Skipping low-value rewrites

For routine maintenance, call `Database.CompactIfNeeded(ctx, budget, minReclaim)`
with `Force` disabled. The Rust planner selects fragmented buckets within the
budget. Go skips staging and publication if none fit or their combined
estimate falls below the byte threshold. A skip reports zero completed
buckets and preserves the generation. The threshold applies to estimated
redundant block bytes. It does not predict net disk savings. Schedule this
check periodically because planning also takes a writer turn.

The same 20,000-row workload on Linux amd64 with a Ryzen AI 5 340 committed
all 50 edits individually. At one edit per 75 ms, both runs verified every
result against its generation, rejected the deliberately stale ticket,
respected the pin and recovered the final ID after reopening.

| Policy | Publications after edits | Pinned growth | Growth / changed JSON | Reader p95 | Commit p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Force after every edit | 50 | 12,311,917 B | 2,209× | 54 µs | 23.0 ms |
| Require 64 KiB estimated reclaim | 0 | 8,432,528 B | 1,513× | 43 µs | 19.2 ms |

No plan qualified on this fixture. Skipping forced rewrites saved 31.5%
of pinned directory growth. A second paced run reproduced the byte counts
with reader p95 near 60 µs in both modes. The remaining cost includes a generation per
commit. Batch independent changes in one `Changes` when atomic visibility
permits. Collection still requires releasing pins.

Under continuous writes without pacing, the two runs took 1.32 s and
0.64 s respectively. Reader p95 rose from 62 µs to 14.3 ms as the
faster writer left fewer gaps for readers (30,181 versus 522 reads).
Compare at a fixed arrival rate for latency and check saturation separately.

Set `INDICIS_SOAK_INTERVAL=75ms` on the command above. Repeat with
`INDICIS_SOAK_MIN_RECLAIM=65536` to select conditional maintenance. Omit
the interval for saturation. In conditional mode `publish95` covers the
whole qualifying maintenance call and is zero when none qualified.
