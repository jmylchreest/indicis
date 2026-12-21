# Adaptive resident search

Resident search now chooses how to visit candidates separately for each chunk.
The [resident API](../resident.md) still verifies every candidate with the
original scorer. Explain and search report the same plan.

## How to read the diagnostics

For each searchable spelling the planner uses the smallest trigram list.
Equality filters supply additional lists. Mandatory intersections take the
smallest upper bound and unions sum their bounds, capped at the chunk size.
An unsupported alternative invalidates a union restriction. Negative predicates
remain with the verifier.

* At up to 25% estimated coverage, `sparse` walks sorted row IDs directly.
  Intersections start with the smallest list and binary search the rest.
  Unions sort and deduplicate candidate IDs.
* Above 25%, `dense` combines row masks and visits the set positions.
* At 75% or more, automatic selection switches to `scan` and adds `broad`
  to `Fallback`. Explicit index requests keep the index. Explicit scan
  bypasses prepared fields as well. Automatic scans can reuse prepared fields.

Go reports `Strategy` as `mixed` when traversal varies between chunks.
`EstimatedRows` adds the verification upper bounds for the chosen paths.
`PostingsRead` counts list entries consumed and binary search comparisons.
`MaskPositionsExamined` counts one position per mask combination or traversal
step. Initial allocation and writes from postings are excluded. `RowsVisited`
counts candidates before namespace checks. Explain reports estimates without
executing retrieval. These counters contain no search terms.

## Weighted symbol measurements

Linux amd64, Ryzen AI 5 340, release native build, Go 1.27.5, shared machine.
The synthetic corpus weights name, signature and documentation 4/2/1.
Each mode first checks its top 20 and total against explicit scan. Timed calls
disable diagnostics. Run from the repository root with a rebuilt host library.

```sh
./scripts/build-purego
cd go
CGO_ENABLED=0 go test -run '^$' -bench '^BenchmarkAdaptiveResident$' -benchtime=100x -benchmem .
```

With one hit for `zqx`, automatic selection read one posting, examined zero
mask positions and visited one row at every size. Latencies are p50/p95 in
microseconds. Allocation counts and bytes cover the Go heap per automatic
call. Native temporary allocations are outside the Go measurement.

| Rows | Auto | Scan | Forced trigram | Allocations | Bytes |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,024 | 17.8/20.1 | 235/409 | 13.7/32.4 | 20 | 1,976 |
| 8,192 | 8.4/11.0 | 3,640/8,100 | 12.7/17.3 | 21 | 1,984 |
| 32,768 | 18.5/21.3 | 18,984/30,169 | 14.7/15.8 | 21 | 1,984 |

At 8,192 rows the crossover fell between half and full coverage. The 75%
cutoff is a heuristic within that interval. Selection time is a single
instrumented sample in microseconds, excluding ranking and the matching loop
(which includes final mask traversal). It is sensitive to machine load.

| Coverage | Mode | p50/p95 µs | Selection µs | Postings | Mask positions | Visited |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Half | scan | 4,143/5,911 | 8.1 | 0 | 0 | 8,192 |
| Half | auto | 1,976/2,488 | 18.2 | 4,096 | 8,192 | 4,096 |
| Half | trigram | 1,819/2,852 | 13.7 | 4,096 | 8,192 | 4,096 |
| All | scan | 5,054/7,191 | 8.5 | 0 | 0 | 8,192 |
| All | auto | 5,115/6,749 | 11.2 | 0 | 0 | 8,192 |
| All | trigram | 6,327/8,778 | 22.3 | 8,192 | 8,192 | 8,192 |

## AIDE replay

A local Go test overlay extended the [AIDE comparison](https://github.com/jmylchreest/indicis/issues/19)
at AIDE revision `15d64a1` with five more queries and diagnostic logging.
The harness indexed 772 files and loaded 5,164 symbols from Bolt before search.
Resident calls made zero Bolt reads. Both configured profiles matched all
21 unconfigured full top-20 results. The first two rows sum the original
16 lookups. All sparse cases examined zero mask positions.

| Profile | Query set | Estimated rows | Postings | Visited |
| --- | --- | ---: | ---: | ---: |
| Lowercase literal | Original 16 | 785 | 5,027 | 380 |
| Prepared identifier | Original 16 | 1,958 | 25,143 | 486 |
| Both, per query | `a`, `id` | 5,164 | 0 | 5,164 |
| Literal | `get` | 360 | 360 | 360 |
| Identifier | `get` | 350 | 350 | 350 |
| Literal | `new` | 158 | 158 | 158 |
| Identifier | `new` | 156 | 156 | 156 |
| Literal | `test` | 347 | 347 | 347 |
| Identifier | `test` | 290 | 290 | 290 |
