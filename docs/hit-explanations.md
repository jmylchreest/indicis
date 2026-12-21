# Explaining ranked hits

Set Rust `Request.explain`, Go `Query.Explain` or JSON `"explain": true`
to request a per-hit explanation. The planner's `Explain` method continues
to describe execution. Read `hit.explanation` in Rust or `hit.Explanation`
in Go after running the query. Both are absent by default.

```go
results, err := resident.Search(ctx, indicis.Query{
    Text: "SearchSymbols", Explain: true, Limit: 2,
})
```

## Interpreting the result

For relevance, sum the explanation's lexical, vector and context contributions
to reproduce the hit score up to floating-point rounding. The regular
`hit.context` identifies individual bonuses, including recency, frequency,
proximity, source and the sum of matching preferences.

| Transform | Meaning |
| --- | --- |
| `weighted` | Text score and vector similarity each multiplied by their configured weight |
| `reciprocal_rank` | Each present branch contributes weight divided by its one-based rank plus the fusion constant |
| `recent`, `descending` | Integer time or attribute determines order even if displayed floating-point scores coincide |
| `frequency`, `frecency` | Occurrence count or the sum of exponentially decayed occurrences determines order |

The last two rows use explicit sort orders. Their lexical and vector
contributions are zero. Fusion ranks are measured after eligibility checks
and before collapsing duplicate texts or paging. A zero rank means that
branch did not participate in fusion.

`decided_by` reports the comparison against the preceding eligible ordered
hit, including across offsets. The overall leader gets `first`. Other
values are `score`, `time`, `attribute`, `namespace` and `id`. Only the
criterion is reported.

## Bounds and disclosure

Request at most 128 hits per explained page. Larger limits fail with
`Error::Limit` or `ErrLimit`. The field list takes winning names from
highlight-permitted matches in first occurrence order. It contains at most
eight distinct names of at most 256 UTF-8 bytes each. `truncated` indicates
that additional permitted names exceeded this budget. Hidden names stay
absent even when their scores contribute. Explanations do not include raw
queries, attribute values, snippets, embeddings or other records. Projection
and highlighting are independent opt-ins. Key-only APIs reject explanations.

## Worked comparisons

The [Rust fixtures](../crates/indicis/tests/explanation.rs) and
[Go tests](../go/explanation_test.go) use synthetic symbol definitions.

- For two SearchSymbols results, definition A ranks first lexically and
  second by vector similarity. Definition B reverses the ranks. With unit
  weights and fusion constant 60 both receive 1/61 + 1/62. Equal times
  and namespaces leave ID as the deciding comparison.
- Two durable memories and a session entry each earn 12 lexical points.
  The durable namespace adds 3 points. Their IDs settle the tie at 15.
  The session entry follows at 12. One restricted field contributes to
  the lexical score but its name stays hidden.

## Cost

Run in `go` against a matching release library.

```sh
CGO_ENABLED=0 go test -run '^$' -bench BenchmarkHitExplanation -benchmem -benchtime=500ms -count=3 .
```

A resident query matching 5,164 synthetic names and returning 20 hits
took 4.16 ms with explanations disabled and 4.35 ms enabled. Median Go
allocation counts rose from 30 to 70 and bytes per operation from 10,780
to 16,614. These are medians of three run means on a shared Linux amd64
Ryzen AI 5 340 with Go 1.27.5. Timing ranges overlapped. Go heap statistics
exclude Rust allocations. Some specialised retrieval paths switch to the
general scorer to produce explanations.
