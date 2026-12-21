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
