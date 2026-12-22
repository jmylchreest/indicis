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

This is an Indicis-side recommendation. Production rollout needs the
host maintainers' decision and a repeat against the merged revision.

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

The combined worktree at 99b283b with the platform changes from 379d0e1
indexed 5,164 symbols. Sixteen requests per plan matched complete forced
scan results at depth 20 with trigram, term and combined selection.
With native loading disabled the same workload hydrated 141 hits from
Bolt. A separate judged replay measured 10/16 top-five hits for Bleve,
11/16 for identifier and 14/16 for lowercase literal. These targets
measure the host workload only. No production service was changed.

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
