# Mixed resident workload

The `resident-soak-v1` fixture exercises concurrent queries during whole-snapshot replacement. Run from `go` with `CGO_ENABLED=0`. Start with 5,000 and 50,000 rows. Set `-rows` to 250000 or 1000000 only with sufficient memory for two live generations. Sweep `-readers` from 1 to 64 or `-collections` from 1 to 20 separately. The extended run stays outside CI.

```sh
go build -o "$TMPDIR/soak" ./bench/soak
"$TMPDIR/soak" -rows 5000 -readers 1 -queries 160
"$TMPDIR/soak" -rows 50000 -readers 4 -queries 40
"$TMPDIR/soak" -rows 5000 -readers 8 -collections 5 -queries 40
"$TMPDIR/soak" -rows 5000 -readers 4 -duration 3m
```

Each reader cycles through short, broad, missing and selective literal queries. Each generation must match the forced scan for all four queries before publication. Every sixteenth measured request also verifies the same pinned view. A single writer stages a replacement every 40 requests, injects an invalid load, checks that the previous view still works and tests a cancelled call. It then publishes a new view with a renamed key, an edit and a missing final row. `-update 0` disables replacement. Errors fail the run.

Latency uses the last 65,536 completed searches or all searches for shorter runs. Throughput includes validation, updates and recovery. Cold open sums initial collection creation and optional index preparation. Native time sums selection, matching and ranking. The remainder includes Go scheduling, copies, diagnostics and serialisation. Go allocation bytes include replacement and oracle work. Linux peak RSS covers the entire process including setup. Disk writes, compaction, Bolt hydration and judged relevance are outside this in-memory fixture. Replacement bytes measure framed input, so they do not measure durable write amplification.

## Observations

Linux amd64, AMD Ryzen AI 5 340, Go 1.27.5 with CGO disabled, library from `8496c42`. Other builds were active. Measurements characterise this machine and do not establish regression thresholds. [Raw aggregate results](soak.jsonl) include counts, byte charges and phase totals. No queries returned stale results in the recorded runs.

| Rows | Collections | Readers | Queries | p50 / p95 / p99 ms | Queries/s | Cold ms | Peak MiB | Replacements |
| ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 5000 | 1 | 1 | 160 | 0.593 / 0.937 / 1.160 | 870 | 37.9 | 32.7 | 4 |
| 50000 | 1 | 4 | 160 | 10.258 / 22.836 / 35.952 | 118 | 185.6 | 255.8 | 4 |
| 5000 | 5 | 8 | 320 | 0.926 / 3.427 / 4.441 | 1299 | 98.0 | 50.7 | 8 |
| 5000 | 1 | 4 | 176526 | 0.956 / 2.239 / 3.206 | 980 | 32.7 | 93.0 | 4413 |
