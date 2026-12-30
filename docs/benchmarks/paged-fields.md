# Paged search over literal and analysed fields

[Issue #246](https://github.com/jmylchreest/indicis/issues/246) reported a
full scan even with published postings. On this reproduction, 0.3.0
examined all 34,121 rows on every search. The [mixed-field planner](../weighted-pages.md#mixed-literal-and-analysed-fields)
examined 58 rows for the selective hit, zero for the miss and 54 for
each query with a common prefix.

## Workload

The [Go benchmark](../../go/paged_fields_bench_test.go) generates a v4
store with compact columns. Each record contains a filterable literal
`text` field at weight 4 and the same string in `name` at weight 1 using
`simple-1`. It publishes ordinary weighted postings in 32 buckets.
Every 588th record contains `GetHTTPClient` (58 occurrences). The rest
contain `ResolveSymbol` and a decimal ID. This is synthetic data matching
the reported shape. The distribution of real identifiers matters.

Each case opens a budgeted reader, compares the first response against
exhaustive `NativeClient.Search`, then times 100 sequential warm
`SearchWithDiagnostics` calls with limit 58. It checks totals throughout
and the complete ordered result again at the end. Percentiles use
nearest ranks. The Go call includes encoding, native work and decoding.

## Results

Linux amd64, AMD Ryzen AI 5 340, Go 1.27.5, CGO disabled. The first run
used the published Go native v0.3.0 module. The second used the same SDK
with the patch built locally using Rust 1.97.1 and the minimal release
profile. Numbers are p50 / p95 in milliseconds from one paired run.
They are observations for this machine and corpus.

| Query | Budget | 0.3.0 (ms) | Patched (ms) | Rows examined after | Matches |
| --- | ---: | ---: | ---: | ---: | ---: |
| `GetHTTPClient` | 8 MiB | 29.203 / 32.455 | 0.414 / 0.507 | 58 | 58 |
| `GetHTTPClient` | 32 MiB | 28.942 / 35.907 | 0.413 / 0.499 | 58 | 58 |
| `GetQuartzRoute` | 8 MiB | 29.123 / 33.293 | 0.164 / 0.178 | 0 | 0 |
| `GetQuartzRoute` | 32 MiB | 28.655 / 30.396 | 0.163 / 0.182 | 0 | 0 |
| `GetHTTPClienx` fuzzy | 8 MiB | 40.549 / 48.978 | 0.414 / 0.515 | 58 | 58 |
| `GetHTTPClienx` fuzzy | 32 MiB | 40.710 / 44.425 | 0.411 / 0.450 | 58 | 58 |
| `ResolveSymbol9999` | 8 MiB | 30.117 / 38.266 | 0.354 / 0.965 | 54 | 1 |
| `ResolveSymbol9999` | 32 MiB | 31.119 / 36.940 | 0.352 / 0.388 | 54 | 1 |
| `ResolveSymbol99999` | 8 MiB | 30.778 / 35.200 | 0.346 / 0.442 | 54 | 0 |
| `ResolveSymbol99999` | 32 MiB | 29.279 / 30.811 | 0.343 / 0.383 | 54 | 0 |

### Reader costs

Both budgets gave the following counters. The old path reported
`field_analyser` and used zero buckets. The patch read 32 posting objects
on the first call and reused all 32 buckets without additional posting
reads on warm calls. Neither version decoded additional primary page
bytes on warm calls. Rows examined count rows sent to verification.
Primary decoding is measured separately in bytes.

| Case | First primary bytes decoded | Retained primary bytes | Retained auxiliary bytes |
| --- | ---: | ---: | ---: |
| 0.3.0, all queries | 2,448,924 | 2,448,924 | 141,184 |
| Patched hit or fuzzy | 2,090,197 | 11,386 | 1,180,936 |
| Patched miss | 0 | 0 | 1,048,576 |
| Patched common prefix | 2,086,458 | 11,247 | 1,176,524 |

A fresh reader still decoded most primary pages for dispersed hits.
The first call used the normal OS cache. These measurements do not
establish cold-device latency. Peak process RSS was 322,556 KiB for
0.3.0 and 283,424 KiB for the patch. These high-water marks include
fixture generation, import, publication, the exhaustive reference and
the Go runtime. Use the retention counters above to size the reader.

## Upgrade check

In a separate 2,048-row compact store written and indexed by the public
0.3.0 library, both readers returned identical serialised results for
six queries on the same generation. The fixture included different
literal and analysed values, a split identifier, a two-edit typo, dotted
I, the Kelvin sign and a miss. The patch examined zero to three rows per
query. The original library examined 2,048. No postings were rewritten.

## Reproduce

Run in `go/` with the selected native module. Check `go list -m` or
`go env GOWORK` first. To compare builds, use a private Go workspace
containing the SDK and the matching local platform module, as in
[CI](../../.github/workflows/ci.yml). Changing Rust source alone leaves
the Go SDK on its pinned binary.

```sh
CGO_ENABLED=0 go test -run '^$' -bench '^BenchmarkPagedFields$' -benchtime=100x -benchmem -count=1 .
```

For parity checks run `cargo test --locked -p indicis --test paged_mixed_fields`
from the repository root. These tests include unequal field values,
case variants, compound terms, Unicode, filters, one and two edits,
offsets and partition cursors across writes, refresh and republication.
