# Analysed term postings

Select Rust `Engine::Terms` or Go `indicis.Terms` in resident options.
The field policy selects analysers. Each authorised chunk builds ordered
dictionaries by field ordinal. The engine stores sorted unique row IDs
per token. Enable Prepare for original positions and repeated occurrences.
Scoring still uses the complete field evidence. Literal fields retain an
uncovered candidate list. Fuzzy, syntax, vector and query-time analyser
overrides use other compatible plans or scan. Expansions over 256 lists
drop the restriction for that chunk. No block skipping occurs because
exact counts, facets, offsets, context and ties need every matching row.
The dictionaries are disposable and share the configured byte limit.
No reader format changes. Refresh reuses immutable chunks only under
the same weights and options, and reanalyses replacement chunks.

Run `cargo test --release -p indicis --test planner posting_cost -- --ignored --nocapture`.
On Linux amd64, Ryzen AI 5 340, a 5,000-row three-term corpus took
2.37 ms and 23,344 accounted bytes for the optional data. The layout
experiment compares a checksum over u16 IDs with decoding single-byte
gaps then computing the same checksum, averaged over 1,000 iterations.
All gaps fit in one byte here. Larger gaps would require more bytes.

| Term | Rows visited | Flat bytes | Gap bytes | Flat ns | Gap ns |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rare | 1 | 2 | 1 | 1 | 1 |
| Medium | 500 | 1000 | 500 | 19 | 257 |
| Common | 5000 | 10000 | 5000 | 278 | 2466 |

Keep flat postings for now. These payload timings exclude dictionary
lookup and scoring. Broad queries can switch to exhaustive evaluation.
The planner suite also checks mixed fields, duplicate terms, phrase and
prefix cases, refresh and compaction against the scorer.
