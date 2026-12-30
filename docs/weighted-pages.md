# Publish large weighted posting lists

Use IMFP3 when a ranked bucket with multiple searchable fields or a
non-primary field exceeds the legacy 64 MiB posting budget. Primary-only
text databases continue to use IPST. This changes the accelerator format
independently of the ranked manifest version.

1. Upgrade readers, verifiers, exporters and collectors. Retain the
   original generation and a verified export. Older tools may open the
   manifest but reject the segment when reading postings or collecting
   objects. Check for `imfp-3` in snapshot capabilities.
2. Call Rust `db.publish_weighted_pages(expected, buckets)`, Go
   `db.PublishWeightedPages(ctx, expected, buckets)` or
   `indicis db weighted-pages DIR EXPECTED BUCKETS` with a positive
   bucket count. Repeat with the returned generation until unchanged.
   The budget controls the number of rebuilt buckets per commit.
3. Readers can refresh after each commit. Unpublished buckets use exact
   scans. Updates and deletes invalidate affected accelerators. Use the
   same command after writes. Standard posting publication retains current
   IMFP3 segments but builds missing weighted segments with the old format.
4. If publication fails, inspect the head before retrying. Immutable
   pages precede the commit and identical objects are checked on reuse.
   Collection can reclaim abandoned pages. Allow disk for output and all
   retained generations. To roll back use `indicis db rollback DIR HEAD OLD`
   with upgraded tools. This restores the entire older data generation.
   For older binaries use a separate verified pre-upgrade export so they
   never encounter IMFP3 during maintenance.

## Layout and resource bounds

The uncompressed `post-` root starts with ASCII IMFP, byte 03, little-endian
u32 document and distinct trigram counts, then up to 32,768 SHA-256
directory digests in run order. An empty vocabulary has no references.
Each `plist-` directory contains at most 3,120 fixed 42-byte entries.
Each entry holds a little-endian u32 document base, inclusive first and
last three-byte keys and a 32-byte data page digest. Each data page holds
up to 26,214 sorted unique pairs of three literal bytes and a big-endian
u16 zero-based offset from the base. Both page types decode to at most
128 KiB. All digests cover stored bytes including any compression.
The raw single-document vector for `abc` has root digest
`3e338b9acd7a8bb8d01fa6c9a471a783734efbaae84225295dd8b4d2a6018fa9`.

The builder sorts up to 1,048,576 occurrences in place (8 MiB), tracks
distinct keys with a bitmap of up to 2 MiB of bits and buffers one
directory, one data page and up to 1 MiB of directory hashes. Allow
additional space for vector capacity, root encoding, codecs, primary
block decoding, the writer cache and manifest. No external sort files
are required. A hot list can span pages. Even one row can span runs.

A paged literal lookup streams all directory pages and reads data pages
whose key range covers one necessary trigram. It checks local ordinals,
collapses duplicate candidates across runs and verifies the complete
request against primary records. Common prefixes may give poor pruning.
If the candidate buffer would exceed workspace or no trigram is available,
the reader scans. Damaged required pages return errors. Snapshot verification
and collection traverse all referenced pages. Split hot buckets to limit
the number of directory reads and the cost of rebuilding after edits.

## Mixed literal and analysed fields

A collection can search a case-sensitive substring in `text` and a folded
token prefix in another field, for example a `simple-1` copy of a symbol.
The two fields can also contain different values. Publish postings once
with `db.publish_postings()` or Go `writer.PublishPostings`. Existing
IMFP1, IMFP2 and IMFP3 postings work without a schema or format change.

The posting keys contain raw bytes from all searchable fields. The planner
looks for a three-byte ASCII sequence required by every spelling of a
clause, including ordered identifier components. It checks all case
variants, including dotted I and the Kelvin sign when they fold to ASCII.
For fuzzy token prefixes, two scalar edits can disrupt at most two of
three disjoint triples. The planner takes the union of all three sets of
candidates.
A short alternative can make the clause unusable. Another required clause
can still narrow the search.

The planner considers up to 12 groups. IMFP1 and IMFP2 choose the smallest
union by encoded length in each bucket. IMFP3 streams the pages covering
one group. A common sequence can still produce many candidates. The normal
verifier checks original fields, token boundaries, filters and permissions
and computes scores and spans. Candidate counts precede access checks.

Check `SearchWithDiagnostics` for posting use and rows examined. With no
safe restriction the reader scans. Examples include a lone short fuzzy
term, a query with no usable ASCII triple and fields using `simple-2` or
`simple-2-full`. The latter support normalisation that raw case variants
cannot cover. Explicit syntax, request-wide analysers, vector queries and
subsequence matching retain their existing paths. Missing postings and
candidate lists exceeding workspace leave the affected bucket unrestricted.
A selected secondary index supplies its own candidates.

See the [mixed-field benchmark](benchmarks/paged-fields.md) for costs on
both selective identifiers and identifiers with a common prefix.

## Reproduce the boundary check

```sh
cargo test --locked -p indicis --release --lib weighted_boundary -- --ignored --nocapture
```

The generated ASCII cycle contains every trigram over 64 symbols once.
For 249 documents the legacy size is 13 + (7 + 249) × 262,144 bytes
before trimming the last document. All deltas fit in one byte.
The table shows one local Linux run with compression disabled. Lookup
times include root reads after reopening and on repeat, with the OS
cache available. They measure candidate retrieval alone.

| Legacy bytes | Builder buffers (bytes) | Stored bytes | Objects | Reads per lookup | First / repeat (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10,223,629 | 9,462,816 | 5,256,701 | 43 | 10 | 2.22 / 2.22 |
| 67,108,863 | 9,613,344 | 6,660,759 | 53 | 65 | 7.29 / 7.33 |
| 67,108,864 | 9,613,344 | 6,660,764 | 53 | 65 | 18.76 / 26.75 |
| 67,108,865 | 9,613,344 | 6,660,769 | 53 | 65 | 14.88 / 13.83 |
| 85,721,101 | 9,446,720 | 5,380,717 | 44 | 83 | 15.08 / 13.00 |

Peak test-process RSS sampled every 20 ms was 17,444 KiB. Buffers count
vector capacities just before final flush. Spill was zero. Repeated rows
give unusually high content reuse. The 320-row case emits 419,430,400
logical pair bytes (5× the trigram count) and crosses a directory boundary.
File storage stages even duplicate writes before checking existing bytes.
Plan for the full logical volume plus metadata, especially with diverse
records. These measurements exclude primary ingestion and network costs.
