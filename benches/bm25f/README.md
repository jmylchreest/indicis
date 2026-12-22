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
