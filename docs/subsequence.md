# Ordered identifier abbreviations

Set Rust `Request.subsequence` or Go `Query.Subsequence` to true for
interactive symbol lookup. Literal matching remains the default.

```go
query := indicis.Query{Text: "GCS", Subsequence: true, Highlight: true}
results, err := resident.Search(ctx, query)
```

Each query scalar must appear in order. Skipping intervening characters
is allowed. Substituting or reordering characters is not. The scorer
compares the first scalar of each Unicode lowercase mapping without
normalising or expanding the original string. It selects the earliest
possible occurrence at each step. Repeated characters need separate
occurrences. Highlights are half-open byte offsets in the original UTF-8
text, one per matched scalar, subject to the field's highlight policy.

Use a nonblank query, relevance ordering and a positive primary text
weight. This profile scores only the primary text and rejects syntax,
an explicit query analyser, typo tolerance and vector search. The
automatic plan bypasses trigrams and term postings. Forcing either returns unavailable.
For an authorised history view, use `Subsequence` with `Segments.Candidates`
or Go `CandidateQuery.MayMatch` before ranking. Both pass through
non-ASCII inputs for verification. Discard partial results on cancellation.

Each match earns 8 points at the start, after a separator, or at a
camel-case or acronym boundary. A contiguous continuation earns 4.
Add 1/(1+skipped scalars) per match, including the leading gap. A whole
case-insensitive match earns 65,536 extra points, above the maximum
fragment score under the 4,096-byte query budget. Existing text and lexical
weights and any context bonuses still apply. Equal scores prefer newer
timestamps, then namespace and ID in ascending order.

## Interactive check

The [shared cases](../go/testdata/subsequence.json) include repeated
letters, separators, Greek letters, tied names and ambiguous alternatives.
Without a literal GCS entry, GetContainingSymbol beats GatewayCachingServer.
APIListFindings beats AccessLogFormatter for ALF. An exact GCS beats both
a separated G_C_S and a longer expansion.

Run from `go` with a matching release build.

```sh
CGO_ENABLED=0 go test -run '^$' -bench BenchmarkAbbreviations -benchtime=500ms -count=3 .
```

The resident benchmark alternates the two abbreviations over 5,160
synthetic names plus the four named alternatives. Median of three run
means on a shared Ryzen AI 5 340, Linux amd64, Go 1.27.5 and release Rust.
MRR@10 assigns zero to a miss. This small labelled example measures
abbreviation lookup only.

| Profile | Mean time per query, median run | MRR@10 |
| --- | ---: | ---: |
| Literal | 127 µs | 0 |
| Identifier token prefix | 5,131 µs | 0 |
| Ordered subsequence | 386 µs | 1 |
