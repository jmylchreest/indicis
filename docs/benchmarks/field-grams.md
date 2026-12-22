# Trigram field selection

Leave Rust `trigram_fields` or Go `TrigramFields` empty for a combined
index. With the trigram engine enabled, specify up to 16 distinct weighted
field names to keep separate lists within the same budget. Each positive
fragment intersects up to 16 grams per field and combines fields by union.
The verifier still checks order, case, offsets and full text. Uncovered
nonempty fields can match any term. Their rows stay eligible even when
that means scanning an entire chunk. A short term can use another long
term in the same conjunction. Short-only searches scan.

Run `MEASURE=1 cargo test --release -p indicis --test planner field_trigrams -- --nocapture`.
Each of 5,000 synthetic names has both signature and documentation.
The table gives accounted bytes, rows visited for one matching name,
and p95 microseconds across 40 searches on a shared Ryzen AI 5 340.

| Coverage | Bytes | Visited | tainingSym | triesForAna | Get |
| --- | ---: | ---: | ---: | ---: | ---: |
| Combined | 1431636 | 1 | 3.9 | 4.3 | 5704 |
| Name | 1084400 | 5000 | 6488 | 5235 | 6646 |
| Name and signature | 1409008 | 5000 | 3110 | 3623 | 3076 |
| All separate | 1673848 | 1 | 6.2 | 5.0 | 3532 |

All four selective fragments including ileRefer and pairSear recovered
their sole target. Every result matched the unconfigured reader. Partial
coverage admitted 4,999 extra rows per selective query. Prefer combined
coverage on this workload. These numbers exclude native binding overhead.
