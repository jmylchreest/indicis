# Attributing reader latency during ingestion

Use the Go `CollectionReader` methods below for a sampled call. Each
returns a `ReaderDiagnostics` alongside the usual result. The report
contains durations, plan information and counters without query text,
keys or values. Keep it with trusted operators. Candidate counts can
include records before authorisation.

```go
hits, search, err := ranked.SearchWithTimings(ctx, query)
if err != nil {
    return err
}
keys := make([]indicis.Key, len(hits.Hits))
for i, hit := range hits.Hits {
    keys[i] = indicis.Key{Namespace: hit.Namespace, ID: hit.ID}
}
values, projection, err := primary.LookupBytesWithTimings(ctx, keys, "payload")
if err != nil {
    return err
}
// Consume values and record the two reports separately.
```

Both methods keep their reader gate through response decoding. Each
`Generation` comes from that execution. Two different collections can
have different generations. A client that needs a consistent pair
must pin and publish that pair itself. No separate generation or cache
request is made. Failed calls return no results or diagnostics.
`Search`, `SearchWithDiagnostics` and `LookupBytes` continue to work
without the additional clocks.

## What the counters mean

All durations are elapsed nanoseconds on the Go monotonic clock.

| Field | Interval |
| --- | --- |
| `GateNS` | Acquire this Go reader, including cancellation checks and any queue behind other calls on the same handle. |
| `MarshalNS` | Encode the request in Go. |
| `CallNS` | Entire synchronous ABI call, including native execution, I/O waits, response encoding, scheduling and host callbacks. |
| `CopyNS` | Time in instrumented transport copies inside `CallNS`. |
| `UnmarshalNS` | Decode the response in Go, including copying projected bytes into independent owned slices. |

Do not add `CopyNS` to `CallNS`. Time the outer operation separately
to include lock and lease management, validation, request preparation
and cleanup. Measure application queueing, key selection, payload
decompression, client decoding and snapshot swaps in the application.
A long native call alone cannot identify the underlying source of a stall.

For budgeted and lazy readers, `Paged` reports deltas for that call.
`DirectoryReads` and `DirectoryHits` count route and directory fetches
and reuse. `Hits` and `Misses` count primary page accesses.
`Decoded` is the logical byte length of successfully decoded primary
pages on misses. It excludes directory traffic, filesystem amplification
and bytes copied into results. `PrimaryBytes` and `AuxiliaryBytes` are
retention estimates after the call, including retained auxiliary indexes.
They are gauges in bytes, independent of process RSS.

Search retains its existing planner counters. In a projection,
`BlocksVisited` is the sum of primary hits and misses.
`RowsExamined` counts exact row key comparisons after any negative
key hints. Duplicate requests share that work. Ranking and posting
counters do not apply to projection. Full readers have no `Paged`
report. A full search includes `Resident` diagnostics.

Rust callers can use `CollectionReader::lookup_many_with_diagnostics_until`
for the same batch and optional paged counters. The Go transport timers
apply only to the Go SDK.

## Native contract

Timed search reuses `database_v1/read_diagnostics`. The pinned generation
is in `result.generation`. Timed byte projection requires the distinct
`database_v1/lookup_bytes_diagnostics` action, with the same inputs as
`lookup_bytes`. Its single response has a 69-byte prefix followed by
the complete, unchanged `IBYT1` frame.

1. Five ASCII bytes `IBYD1`.
2. Eight unsigned little-endian 64-bit integers in order,
   `DirectoryReads`, `DirectoryHits`, `RowsExamined`, `Hits`,
   `Misses`, `Decoded`, `PrimaryBytes`, `AuxiliaryBytes`.
   For full readers all eight are zero.
3. ASCII `IBYT1`, nonzero little-endian u64 generation and little-endian
   u32 batch count. Each requested position then has a byte tag. Zero is
   absent or denied, one is a missing field, two is null and three is a
   little-endian u32 length followed by exactly that many payload bytes.
   Length zero represents a present empty value.

The SDK rejects truncation, unknown framing, counter sum overflow,
count mismatch, invalid tags and trailing bytes. Payloads stay binary
including duplicate values. The SDK parses both the prefix and
the reply before clearing its temporary response buffer.

## Linux amd64 measurements

The [Go benchmark](../go/reader_timings_local_test.go) used a local
RC7 release build on a shared AMD Ryzen AI 5 340. Both readers were
pinned with 4 MiB cache and 4 MiB workspace each. Each probe searched
512 records, then projected 16 keys with 2,048 opaque bytes each from
a v4 store. Each output, including ordered hits, matched the ordinary
operations on the original pinned generations. Writers updated the
keys being read. Primary edits used a journalled pipelined group writer
with packed checkpoints. The pressure control continuously overwrote a
separate file in 256 KiB chunks with a sync after each write.

The table shows nearest-rank p95 in microseconds over 128 warm probes per
cell. Each cell gives the result without and with that extra sync loop.
Gate, call and decode values are sums across the two calls **within**
each probe, then ranked separately. Pair time covers both SDK calls.
Individual percentiles cannot be added.

| Concurrent work | Pair | Gate | Call | Decode |
| --- | ---: | ---: | ---: | ---: |
| None | 1,165 / 760 | 2.73 / 1.90 | 843 / 653 | 132 / 74 |
| Primary writer | 485 / 1,098 | 1.21 / 3.28 | 413 / 951 | 45 / 99 |
| Ranked writer | 1,170 / 761 | 3.49 / 2.16 | 927 / 687 | 107 / 90 |
| Both writers | 782 / 1,055 | 1.21 / 3.42 | 696 / 914 | 72 / 115 |
| Another client on the same handles | 1,213 / 1,598 | 665 / 483 | 832 / 1,017 | 95 / 117 |
| Another client on separate handles | 1,311 / 1,340 | 2.89 / 3.50 | 1,108 / 1,168 | 115 / 122 |

Sharing one pair of handles produced a clear queue signal. Host load
varied across the cases, and several timings fell under added pressure.
These tests demonstrate attribution. They cannot explain the 16.63 s
client outlier in [#239](https://github.com/jmylchreest/indicis/issues/239).

A separate read-only series compared ordinary and timed calls on the
same handles. Each of three runs alternated which variant went first
over 2,048 pairs. The median p50 across runs was 584 µs ordinary and
599 µs timed, a 2.6% increase. The per-run p50 increase ranged from
1.4% to 3.5%. The median p95 was 1,334 / 1,450 µs, with individual
ordinary p95 values ranging from 1,117 to 3,730 µs. Sample when needed.
In the short read-only matrix runs Go allocated 111,011 / 111,396
bytes per probe including the parity checks. Concurrent benchmark
allocations also count background goroutines. Go allocation counters
exclude native memory.

From the Go module, select a workspace with matching native modules or
use the matching published pins. Run the following commands.

```sh
CGO_ENABLED=0 go test -tags indicis_local -run '^$' -bench '^BenchmarkReaderTimings$' -benchtime=128x -benchmem .
CGO_ENABLED=0 go test -tags indicis_local -run '^$' -bench '^BenchmarkReaderTimings$/^alternating$' -benchtime=2048x -count=3 .
```

Use the reported `pair-p*-us` values for elapsed SDK latency.
The Go benchmark's `ns/op` also includes verification. Each iteration
of the alternating benchmark includes both variants.
