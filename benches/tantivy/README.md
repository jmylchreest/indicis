# Exact Rust reference

Run from this standalone workspace with Rust 1.97.1 on Linux.

```sh
cargo test --release --locked
cargo build --release --locked
for mode in scan trigram identifier tantivy; do
  /usr/bin/time -v target/release/indicis-tantivy-reference "$mode"
done
```

The resident-soak-v1 text pattern has 5,000 rows and one unique client
token per row. Query j targets ID (97j mod 5000), after one warm-up.
Each mode checks the same 100 labelled IDs and exact totals at depth 20.
The test also checks replacement visibility before and after compaction.
Hydration includes IDs only. Indicis reads keys from memory. Tantivy reads
a stored ID. Times include request construction and result handling.

One run on a shared AMD Ryzen AI 5 340 with Linux x86-64. RSS is the
process high-water mark from wait4. Build, reopen, edit and compaction
are milliseconds. Warm columns are microseconds.

| Mode | Build | Reopen | Edit | Compact | Bytes | KiB RSS | p50 | p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Scan | 122.1 | 6.5 | 11.2 | 106.3 | 210726 | 11720 | 50.4 | 84.2 |
| Trigram | 100.0 | 27.6 | 12.8 | 194.3 | 210726 | 11696 | 63.1 | 87.4 |
| Prepared identifier | 131.2 | 29.2 | 10.4 | 116.3 | 211203 | 11832 | 79.3 | 114.1 |
| Tantivy 0.27.0 | 58.5 | 0.3 | 21.4 | 38.7 | 111449 | 22816 | 2.7 | 9.1 |

All modes commit to local disk, reopen without dropping OS caches and
refresh readers after one edit. Indicis rebuilds resident data on reopen
and compaction, retaining durable history. Both configured modes allow
64 MiB for primary text. The identifier profile uses identifier-1.
Tantivy uses TEXT and a direct term query with frequencies, one writer
thread and a 50 MB writer allowance. Its merge consolidates live segments.
Disk bytes include retained files after close. Tantivy stores only the ID
and indexed terms, so its size excludes original source storage.

Keep Tantivy as a reference. Exact tokens benefit from postings, but this
fixture cannot judge ambiguous ordering. Whole-token BM25 does not preserve
arbitrary substring or identifier analysis. The result motivates native
postings evaluation. An adapter would require separate permission, update,
Go boundary and Bleve replay tests. The MIT-licensed crate brings extra
transitive dependencies including native compression builds to validate
on every packaged target. Only this standalone lockfile includes them.

## Matching definition targets

Set INDICIS_JUDGEMENTS to a local JSON file and run
`cargo run --release --locked`. Use arrays named records and labels.
Each record has a string id, text and optional fields.signature and
fields.doc. Each label has a query and a target id. IDs are used only for
judging. This mode reports aggregate relevance only.

An isolated run on AIDE 15d64a1 used the local opt-in codeindex comparison
fixture (untracked test SHA-256 c34003b98ed63b87024bd73a9cccc8ac4ee729d9dd9d6555ae1eb22cb5c0c7b9).
A private Go overlay exported 5,164 symbols from 772 files and the 16
definition targets. No checkout data is committed. The same process
tested the Go bindings at 2782a23 with CGO enabled for parsing, an isolated
Bolt store and production Bleve. The machine was busy (one-minute load
14.89). Times cover 160 lookups per Go profile including Bolt hydration,
20 candidates and judgement at depth 10. All accelerated Indicis top 20
results matched their corresponding unconfigured resident results.

| Profile | Hits@5 of 16 | MRR@10 | p50 µs | p95 µs |
| --- | ---: | ---: | ---: | ---: |
| Bleve | 10 | .451 | 3675 | 6421 |
| Identifier | 11 | .431 | 26606 | 42962 |
| Prepared trigrams | 11 | .431 | 106 | 467 |
| Prepared terms | 11 | .431 | 159 | 3518 |
| Prepared terms and trigrams | 11 | .431 | 125 | 408 |
| Lowercase literal | 14 | .505 | 3913 | 7361 |
| Literal trigrams | 14 | .505 | 95 | 368 |
| Tantivy TEXT | 3 | .167 | — | — |

Name, signature and documentation use weights 4, 2 and 1. Identifier
uses identifier-1 for name and signature and simple-1 for documentation.
Each accelerated collection has 64 MiB available. The combination used
11,234,067 accounted bytes and reduced the worst observed term-only
candidate count from 4,096 to 93. Tantivy uses default TEXT tokens and
a disjunction of field-boosted BM25 clauses. It lacks identifier splitting
and arbitrary infix matching here. Its scores are a separate judgement.
It ran in Rust without Go or Bolt, so there is no paired latency claim.

## Definition edit parity

Run both tests here with the Rust toolchain above and Go 1.27.5.

```sh
cargo test --release --locked --test edits
(cd bleve && go test -count=1 -run '^TestEditTrace$' .)
```

The [shared synthetic trace](edits.json) keeps a mock definition live while
a store definition is saved under its original ID, renamed with an ID change
and deleted. The names are lowercase single tokens to remove identifier
splitting and infix differences from this visibility check. After each
commit, five queries check exact totals and sorted IDs at depth 20. The
`symbolset` probe covers the complete live set. A dash means zero hits.

| Commit | searchsymbols | resolvesymbols | draft | saved | symbolset |
| --- | --- | --- | --- | --- | --- |
| Initial | mock, store | — | store | — | mock, store |
| Save | mock, store | — | — | store | mock, store |
| Rename | mock | renamed | — | renamed | mock, renamed |
| Delete | mock | — | — | — | mock |

All 20 probes passed independently for Indicis scan, literal trigrams and
prepared identifier trigrams, Tantivy 0.27.0 and Bleve 2.6.4. Indicis
refreshes each durable resident after commit. Tantivy deletes old keys
before insertion and reloads the reader. Bleve applies each change in
one disk-backed batch. This trace measures visibility only. It runs
outside AIDE, excludes Bolt and transport overhead, and makes no ordering
or latency comparison. The Go dependencies live in the nested test module.
