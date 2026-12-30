# BM25F evaluation

Keep the current literal default. BM25F moved all eight prose targets into
the top five, but four of eight symbol targets lost rank. A full-name bonus
fixed this synthetic regression. Evaluate the bonus on independent real
queries before shipping it. This isolated executable leaves all production
APIs, scores, static readers and formats unchanged.

## Reproduce

From this directory with Rust 1.97.1 and Go 1.27.5, run

```sh
cargo test --release --locked
cargo build --release --locked
go test -count=1 -v ./...
```

The Go test harness sends a typed `Experiment` to the local Rust executable.
`Profile` selects literal or experimental scoring. `Hit.Terms` reports numeric
field lengths, raw and adjusted frequencies, document frequency, IDF and
contribution in sorted unique query term order. Add `Hit.Bonus` once to the
sum of contributions. Literal results use the current engine directly and
have no per-term breakdown. The hand check compares Rust with independent
Go calculations at absolute tolerance 1e-10.

## Statistics and scoring

Start from live, authorized documents in the requested scope. Collect all
statistics after these restrictions and before query matching. Rebuild on
any change to access, filter scope or snapshot. Empty fields count toward N
and contribute zero tokens. A zero-frequency field contributes zero even
when the entire column is empty. A document counts once toward df regardless
of repetition or matching fields. The durable test compares refreshed and
compacted exports with a clean rebuild after a deletion and insertion.

The experiment lowercases fixtures, splits on whitespace, deduplicates
query terms and requires every term. For field f, L is its length, A its
mean, w its weight (4 name, 1 body) and b its normalization coefficient
(0.25 name, 0.75 body). For each query term compute

```text
x_f = w_f * tf_f / (1 - b_f + b_f * L_f / A_f)
idf = ln((N + 1) / (df + 0.5))
sat(x) = 2.2 * x / (1.2 + x)
BM25F = sum_over_terms(idf * sat(x_name + x_body))
```

For example, across four visible rows with mean lengths 0.5 and 2,501,
a term in two rows has IDF ln(2). A one-token name and two-token body
both entirely composed of that term contribute adjusted frequencies
4/1.25 and 2/(0.25 + 1.5/2501). The Go test also checks a single occurrence
in a 10,000-token comment, hidden rows, an empty row and equal-score ID order.

The shared-b control sets both coefficients to 0.75. Pooled length also
uses one ratio of combined length to combined mean. Separate saturation
replaces the joint saturation with sat(x_name) + sat(x_body).
The optional name bonus adds 2 for whole-query equality with the name.
These last two scoring extensions are separate from standard BM25F. The
literal engine already rewards exact fields. A second bonus had no observed
rank benefit there.

## Held-out comparisons

Eight decision, memory and documentation prompts and eight exact names use
targets separate from the hand fixtures. The symbol cases reuse the names,
roles and ID permutations from `TestContextJudgements` in issue #44. Added
callers repeat a name and the intended implementation has a long comment.
This construction favors extensions that reward evidence in both fields.
The fixed 128 documents and judgments are in [relevance_test.go](relevance_test.go).

Each pair below is prose / symbols. Top five counts correct targets among
eight. MRR uses up to 100 results. Drops count exact symbol targets ranked
below their literal position. Cost in µs uses the lower median across eight
per-query medians of 21 in-process calls on a shared Linux x86-64 host.

| Profile | Top five | MRR | Drops | Cost µs |
| --- | --- | --- | ---: | --- |
| Literal | 4 / 8 | .562 / .383 | 0 | 49.1 / 49.4 |
| Literal + name | 4 / 8 | .562 / .383 | 0 | 32.9 / 33.3 |
| Pooled length | 8 / 0 | 1 / .125 | 8 | 2.8 / 2.1 |
| Shared b | 8 / 8 | .667 / .250 | 4 | 3.6 / 5.2 |
| BM25F | 8 / 8 | .667 / .250 | 4 | 5.1 / 4.6 |
| Separate saturation | 8 / 8 | .667 / 1 | 0 | 3.5 / 3.1 |
| BM25F + name | 8 / 8 | .667 / 1 | 0 | 6.4 / 5.4 |
| Bleve | 8 / 0 | 1 / .125 | 8 | 41.6 / 25.6 |

Bleve uses its default in-memory mapping and an AND match over all fields.
Literal uses weighted substring matching. BM25F uses precomputed token counts.
Consequently this compares complete retrieval strategies with differing
tokenization, preprocessing and output costs. Timing excludes construction,
process startup and JSON transport. Small-sample differences are noisy.

## Static BM25F on Colophon manual sections (#248)

On the original 242-section corpus the tuned three-field plan put a
relevant result first as often as Colophon's two-engine RRF plan. RRF
remained ahead on nDCG@10. The same pattern held on a newer 245-section
manual. Keep BM25F opt-in. The untuned weights reduced ranking quality.

| Compact v3 plan | Relevant first | nDCG@10, 55 development | nDCG@10, 17 check | nDCG@10, all 72 | MRR@10 | Recall@5 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Best field | 60 | .9025 | .8778 | .8966 | .8854 | .9444 |
| BM25F, same parameters | 56 | .8448 | .8937 | .8563 | .8611 | .9583 |
| BM25F, tuned | 65 | .9099 | .9783 | .9261 | .9426 | .9722 |
| Two best-field engines, RRF | 65 | .9334 | .9489 | .9371 | .9375 | .9653 |

The first two plans use weights 4/3/1 for page title, heading and body
with k1 = 1.2 and b = .75. Tuned BM25F uses 16/24/1, k1 = 30 and b = 1.
RRF uses Colophon's production `snapshotPlan`, which adds a fourth
projection for the combined display title. All four include typo support
and passages. The Go reader and embedded JavaScript reader agreed on the
ordered top ten and scores within 1e-9 for all 72 queries in each plan.

The BM25F parameter sweep maximized mean nDCG@10 on the 55 development
queries only. The 1,050 combinations varied title weight (2, 4, 8, 16,
32), heading/title ratio (.5, .75, 1, 1.25, 1.5, 2), k1 (.4, 1.2, 2.4,
4, 10, 30, 100) and b (.01, .25, .5, .75, 1), keeping body weight at 1.
The 17 check queries were visible during earlier exploration of matching
semantics, so treat those results as a small cross-check. The weights are
specific to this manual. On the newer manual, using the same parameters
and queries, nDCG@10 was .9063, .8582, .9309 and .9422 respectively.
Tuned BM25F and RRF each put a relevant result first 66 times.

A development run illustrated why BM25F groups spellings by query token.
For `site search`, a section mentioning `site`, `sites`, `search` and
`searches` could otherwise get four independent contributions. Grouping
these into two contributions raised development nDCG@10 at the original
weights from .7550 to .8448. Each distinct token contributes once using
all accepted prefix or typo spellings across fields, one document
frequency over the union, and one saturation. The query `re re` has one
group and `re red` has two, even though both can match `red`.

| Plan, 242 sections | Cold JS requests | Fetched bytes | Warm Go p50 µs | Warm Go p95 µs | Snapshot bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Best field | 385 | 717,558 | 112 | 326 | 808,459 |
| BM25F, same parameters | 384 | 722,933 | 86 | 195 | 808,454 |
| BM25F, tuned | 371 | 693,938 | 84 | 232 | 808,456 |
| Two best-field engines, RRF | 445 | 805,910 | 145 | 279 | 855,246 |

Cold reads count the first 72-query pass through one new embedded JS reader
with an empty object cache. These are local fetches of stored objects,
excluding reader code and network latency. Snapshot size includes every
published file. Warm times are medians of three runs on a shared Linux
x86-64 host (Ryzen AI 5 340, Go 1.27.5, Node 26.15.1). Each run replays
the queries ten times on one eager Go reader after a warmup pass. Use
the timings as local observations.

### Reproduce the four static plans

Use a Colophon checkout at `56f532ce029b1c0f93aa4584ecb5a4047414d434`
with the original documentation commit available locally. Set
`COLOPHON` to its absolute path. Run the following from the Indicis root
in Bash with the matching built JS assets. It uses a temporary Go workspace
and a [test overlay](colophon_test.go.in), leaving Colophon unchanged.

```bash
(
set -eu
mkdir -p "$HOME/.cache/indicis"
scratch=$(mktemp -d "$HOME/.cache/indicis/bm25f.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
export TMPDIR="$scratch"
export INDICIS_LIB_DIR="$TMPDIR/native"
scripts/build-purego
platform=$(go env GOOS)_$(go env GOARCH)
mkdir "$TMPDIR/lib"
cp "$INDICIS_LIB_DIR/$platform.gz" "$TMPDIR/lib/lib.gz"
printf 'module github.com/jmylchreest/indicis-go/lib/%s\n\ngo 1.21\n' "$platform" > "$TMPDIR/lib/go.mod"
printf 'package %s\n\nimport _ "embed"\n\n//go:embed lib.gz\nvar Library []byte\n' "$platform" > "$TMPDIR/lib/lib.go"
root=$PWD
(cd "$TMPDIR" && go work init "$root/go" "$root/embed/go" "$COLOPHON" ./lib)
export GOWORK="$TMPDIR/go.work" CGO_ENABLED=0
git -C "$COLOPHON" archive 4cf9c1696a94e27c682b5144679aacbbbfb5e924 docs | tar -x -C "$TMPDIR"
python3 - "$COLOPHON" "$TMPDIR" <<'PY'
import json, sys
from pathlib import Path
repo, scratch = map(Path, sys.argv[1:])
build = repo / 'internal/build'
test = build / 'search_relevance_test.go'
patched = scratch / test.name
patched.write_text(test.read_text().replace('"../../docs"', json.dumps(str(scratch / 'docs'))))
files = {str(build / 'zz_bm25f_test.go'): str(Path('benches/bm25f/colophon_test.go.in').resolve())}
(scratch / 'current.json').write_text(json.dumps({'Replace': files}))
files[str(test)] = str(patched)
(scratch / 'original.json').write_text(json.dumps({'Replace': files}))
PY
cd "$COLOPHON"
go test -overlay="$TMPDIR/original.json" -count=3 -v -run '^TestIndicisBM25F$' ./internal/build
go test -overlay="$TMPDIR/current.json" -count=1 -v -run '^TestIndicisBM25F$' ./internal/build
)
```
