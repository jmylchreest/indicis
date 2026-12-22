# Embedded search decision log

## Recommendation

Use resident literal trigrams for substring lookup when memory permits.
In a 16-target host replay they recovered all four interior fragments in
the top ten. Identifier analysis recovered none of those four. For token
prefixes, keep prepared trigrams as the baseline. Adding terms reduced
some candidate counts but did not improve median latency on that replay.
Force scan when validating a new configuration. Prefer no extra index for
small, short-lived collections. Keep the host store authoritative.

Keep the production search adapter available. On ErrUnavailable choose
the host baseline and hydrate from the original store. Propagate permission,
corruption and cancellation errors. Discard an incompatible resident view
and rebuild from a known revision. Never replay an uncertain commit before
checking the reopened generation. Drop optional data on idle checkouts and
bound concurrent rebuilds. Defer automatic migration of storage, persistence
of derived data, approximate vectors and global ranking changes.

**Defer changing the host default.** The evidence supports opt-in use
for selected checkouts. The integration study leaves production routing
to the host maintainers. It makes no change to downstream deployments.

| Workload | Decision | Risk and rollback |
| --- | --- | --- |
| Exact and interior names | Offer literal trigrams | Short and broad requests can scan. Disable optional indexes under memory pressure. |
| Analysed signatures and prose | Offer prepared trigrams. Evaluate term lists per collection. | Splitting identifiers can lose interior fragments. Retain literal mode for those queries. |
| Ambiguous definitions | Keep contextual ranking opt-in | A role preference can suppress the desired declaration. Remove preferences for unknown intent. |
| Live edits | Keep the authoritative store and batch updates | Frequent compaction amplifies writes. Pause maintenance, release pins and reopen at the last verified revision. |
| Vector and hybrid retrieval | Keep exact search | Approximate hybrid recall fell on synthetic data. Defer HNSW and retain the exhaustive scorer. |

See [target support](../../docs/go-platforms.md), [context judgements](../../docs/benchmarks/context.md),
[durable maintenance](../../docs/benchmarks/maintenance.md) and
[shared memory](../../docs/benchmarks/resident-memory.md) for the separate
platform, ranking, recovery and checkout tests.

## Replay without changing the downstream checkout

Use a local AIDE checkout at 15d64a1c76fdd99f301a86835cd9254f77e5f625
and an Indicis build containing the Terms engine and platform fallback.
Go 1.27.5 uses CGO for the host parser. The Indicis binding remains purego.
Set AIDE and INDICIS to absolute checkout paths and TMPDIR to a private
empty scratch directory. Run from that directory. The overlay creates
a test only for these commands. The test uses a temporary store.

```sh
export GOWORK="$TMPDIR/go.work"
go work init "$AIDE/aide" "$INDICIS/go"
export AIDE INDICIS
python3 - <<'PY'
import json, os, pathlib
root = pathlib.Path(os.environ["AIDE"])
src = pathlib.Path(os.environ["INDICIS"]) / "benches/replay/contract.go.txt"
dst = root / "aide/pkg/codeindex/resident_contract_test.go"
pathlib.Path("overlay.json").write_text(json.dumps({"Replace": {str(dst): str(src)}}))
PY
cd "$AIDE"
go test -overlay="$TMPDIR/overlay.json" ./aide/pkg/codeindex -run '^TestResidentContract$' -count=1 -v
go test -tags indicis_no_native -overlay="$TMPDIR/overlay.json" ./aide/pkg/codeindex -run '^TestResidentContract$' -count=1 -v
```

## Merged revision results

The manual replay at Indicis 4bc591ea00b419a0af0e74a3538aa8e7c1b2789b
indexed 5,164 symbols across 772 files. All 48 comparisons matched
complete forced scan results at depth 20. One process selected trigrams,
terms, then both engines. With native loading disabled the fallback
hydrated all 141 returned hits through Bolt.

The separate [judged comparison](../tantivy/README.md) used the same
16 labels and 160 timed lookups per profile, including Bolt hydration.
Times below are microseconds on a shared Linux amd64 Ryzen AI 5 340
with a one-minute starting load of 4.87. Timings vary with load. Bleve
rank order also varied across runs. The manual contract test above
checks parity and fallback only.

| Profile | Hits@5 of 16 | MRR@10 | Median | p95 |
| --- | ---: | ---: | ---: | ---: |
| Bleve | 10 | .485 | 3581 | 6363 |
| Literal | 14 | .505 | 2790 | 4605 |
| Literal trigrams | 14 | .505 | 67 | 231 |
| Identifier | 11 | .431 | 19561 | 32976 |
| Prepared trigrams | 11 | .431 | 75 | 296 |
| Prepared terms | 11 | .431 | 127 | 3085 |
| Prepared terms and trigrams | 11 | .431 | 95 | 311 |

Literal top-ten recovery was 4/4 for exact names, 4/4 for prefixes,
4/4 for interior fragments and 3/4 for multiword requests. Identifier
recovery was 4/4, 4/4, 0/4 and 3/4 respectively. These small families
do not estimate overall relevance. Prepared terms visited up to 4,096
rows on these requests. The combined plan visited at most 93 and used
11,234,163 accounted bytes. Every accelerated result matched its own
unconfigured profile.

## Scale endpoints

Linux amd64, Ryzen AI 5 340, shared machine, Go 1.27.5, CGO disabled.
Build the go/bench/soak executable at f4c832e. For each row below pass
-rows, -readers, -collections and -queries in the order shown. The
[aggregate output](scale.jsonl) includes nanoseconds, allocated bytes,
native and transport counters, fallbacks and recovery attempts. Peak RSS
uses Linux wait4 per process. Throughput includes validation and updates.

| Rows | Readers | Collections | Queries per reader | Updates | p50 / p95 / p99 ms | Queries/s | Cold ms | Peak KiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 5000 | 64 | 1 | 8 | 12 | 3.26 / 124.73 / 184.58 | 621 | 69 | 71580 |
| 5000 | 1 | 20 | 160 | 4 | 0.90 / 1.52 / 2.19 | 639 | 613 | 65136 |
| 250000 | 4 | 1 | 40 | 4 | 25.72 / 255.71 / 309.67 | 13.2 | 1204 | 1021988 |
| 1000000 | 4 | 1 | 20 | 2 | 53.98 / 1704.54 / 1928.57 | 2.27 | 5535 | 2394208 |

All four runs reported zero stale results. One in four requests fell
back to scan. The million-row sample contains only 80 requests. Treat
its tail latency as a warning and measure the real query mix before
using this configuration for interactive search.

## Durable updates

At db2aaa1 run the Go maintenance test with INDICIS_SOAK_ROWS=50000
and INDICIS_SOAK_EDITS=500. Two readers, a pin and a writer completed
305,918 verified reads in 88.38 seconds with one deliberate stale retry
and zero mismatches. Collection waited for the pin and reopen succeeded.
Read p50/p95/p99 was 87/173/1983 µs. Commit p95 was 139.48 ms and
publication p95 was 62.45 ms. Peak RSS was 355,924 KiB. One-minute
host load rose from 8.98 to 17.05.

The directory grew from 9,077,591 to 211,345,316 bytes and returned to
9,076,643 after collection. Each changed JSON byte produced roughly 3,538
bytes of new logical files including manifests. This does not estimate
device writes. Avoid rewriting after every tiny edit. Batch changes,
limit maintenance and monitor pinned generations and available space.
