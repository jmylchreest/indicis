# Compact history indexes

Use `Segment` for a batch of already authorised records and `Segments` for a newest-first view across batches. This path supports literal fragments, record filters, namespaces, paging and optional collapse by primary text. The general `Index` handles scoring, query syntax, vector search, replicated revision requirements and analytics. The compact path rejects these options explicitly.

## Index text files

Use a stable document ID. Each invocation reads one UTF-8 document of up to 1 MiB, including newlines. A NUL byte or invalid UTF-8 fails the write. The ID is stored in the `files` namespace with the current Unix timestamp in seconds. Reusing it replaces the previous document. Equal timestamps use namespace and ID order. The CLI treats an ID as a label and never opens that path.

```sh
cargo build --release -p indicis-cli
cli=target/release/indicis
"$cli" init library --text README.md < README.md
"$cli" append library --text docs/usage.md < docs/usage.md
echo '{"order":"recent","text":"hybrid"}' | "$cli" recent library
```

Input redirection lets the shell report a missing file before starting the CLI. A pipe works too. Concatenating multiple files creates one document. Use one invocation per document or a JSON batch for bulk input. Plain `append` still expects JSON. No automatic secret detection, PDF extraction, binary parsing, filesystem watching or recursive ingestion occurs. Keep sensitive inputs out of the diagnostic store. Results contain matching keys. The caller owns the original files.

## Try the CLI

Use a fresh private path and synthetic inputs. The files are compressed plaintext, including keys, text, metadata and any embeddings.

```sh
cargo build --release -p indicis-cli
cli=target/release/indicis
echo '{"records":[{"namespace":"a","id":"1","time":10,"text":"kubectl logs api"}]}' | "$cli" init timeline
echo '{"expected_generation":1,"records":[{"namespace":"b","id":"2","time":20,"text":"kubectl logs api"}]}' | "$cli" append timeline
echo '{"order":"recent","text":"logs ctl","distinct":true}' | "$cli" recent timeline
echo '{"expected_generation":2,"delete":[{"namespace":"b","id":"2"}]}' | "$cli" append timeline
"$cli" vacuum timeline
"$cli" check timeline
```

The first page contains only writer b's ID 2. After deleting it and compacting, the same query returns writer a's ID 1. Check reports generation 4, one active segment and one live occurrence. The CLI trusts the local store and returns IDs. Use the library when each occurrence requires an access check.

## Embedded operation

1. Pass an iterator of records and an iterator of deletion keys to `Segment::build`. Resolve duplicates in input order. The last write for a namespace and ID wins, then deletions take precedence. A replacement can carry an older event timestamp.
2. Write the batch through `Segment::write_to` and load through `Segment::read_from`. The caller supplies the byte streams. Keep provider credentials and any authenticated encryption outside this format. Publish only after the writer completes and the backing object is durable.
3. Call `Segments::append` in publication order. Older rows shadowed by a new key are masked regardless of the query. A later deletion cannot expose an older copy of the same key. Clones share immutable data. Mutating a view invalidates prior clones. Check `current` using the captured generation before displaying asynchronous results.
4. Use `Segments::recent` with a literal request, `Order::Recent`, an access predicate and a cancellation callback. Use `compact` then `single` to write a replacement base. Rebuild from trusted live inputs if permissions change. Drop obsolete snapshots to release their buffers.

For a cold reader, write the oldest layer with `Segment::write_paged` and use `Segments::recent_paged` on the newer deltas. A paged base may discard deletions because it has nothing older to mask. Always encode subsequent deltas with `write_to`. To reduce delta count, `merged_delta` preserves tombstones across the merge. The reader merges the matching deltas and base in chronological order. It checks newer keys before returning a base row, even when a replacement has different text or an older timestamp.

The library interns namespaces and text in fixed-capacity blocks. Occurrences refer to pooled IDs and text ordinals. The sorted key permutation supports replacement lookup. Optional attributes are stored separately from the common row layout. Search chooses the shortest posting list for a three-byte window across all fragments. An initial run of consecutive text ordinals is implicit. Subsequent ordinals are delta encoded. Occurrence offsets map each text to a contiguous slice of row positions.

Short fragments and common windows fall back to the chronological walk. Sparse candidates are sorted by timeline position. A heap merges segment heads using descending time, then ascending namespace and ID. Eligibility and filters precede literal verification and deduplication. Candidate generation alone can produce false positives. Original UTF-8 bytes determine final membership. Common hits can stop after filling the page. A short or common fragment with no eligible results can still require a full traversal.

## Binary format and publication

The experimental v1 delta segment starts with `INDS`, byte 1 and three zero bytes. Each section has a one-byte tag, decoded and encoded lengths as little-endian u32, and a little-endian CRC32 over the tag, lengths and compressed bytes. Payloads are independent raw DEFLATE streams. Integer fields are little endian. Variable-length byte strings use a u32 length.

| Tag | Contents |
| --- | --- |
| 0 | Sorted unique three-byte windows |
| 1 | Two counted dictionaries of UTF-8 namespaces and primary texts |
| 2 | Counted timeline rows with key rank, signed 64-bit time, namespace and text ordinals, ID and optional JSON attributes. The maximum u32 text ordinal means deletion. |
| 3 | Three-byte keys with consecutive prefix length and length-delimited, base-128 delta postings |

`Segment::might_match` reads only the header and directory. A negative answer for **every** active segment rules out a request. A positive answer requires the normal lookup across all layers because even an apparently irrelevant segment may contain a replacement or deletion. This probe does not check unread bytes. Full opening checks section checksums, bounds, ordering, references and trailing bytes. CRC32 detects accidental corruption. It offers no protection against malicious edits.

New CLI stores and full compactions write a paged `INDP` version 1 base. The manifest marks it with `paged`. Missing flags select the existing `INDS` reader. Use `vacuum` to upgrade. Older binaries will reject the new manifest. Keep a backup when migrating.

The paged base uses the same checked frames with a trigram directory (tag 0), live row count (4) and successive text (5) and attribute (6) pairs. Each page closes at 1,024 rows or after its raw contents reach 1 MiB, so a single large record can exceed the target. A query can reject the whole base from the directory. Otherwise it reads sequential pages and stops when enough results have been merged. A byte search in each text page skips attribute decompression on a miss. The reader still checks the compressed frame checksum. Only matching rows that need structured filtering require JSON attribute decoding. `check` reads all blocks. A partial query cannot vouch for unread pages.

A CLI directory contains immutable segment objects and numbered manifests. A manifest uses `INDM`, version byte 1, JSON generation and ordered filenames followed by a little-endian CRC32. The CLI syncs the new segment before publishing the next manifest using a no-overwrite operation. Concurrent writers starting at the same generation cannot both claim its successor. Retry from the current generation on conflict. Unix builds sync the store directory around publication. Crash durability depends on filesystem guarantees. Unpublished objects are ignored. A malformed newest manifest fails closed. This mechanism provides neither authenticated rollback protection nor coordination across synchronised machines.

## Maintenance and recovery

| Command | Effect |
| --- | --- |
| `indicis check DIR` | Validate the current generation and count live records. |
| `indicis squash DIR` | Merge two or more deltas while keeping the base intact. Newer deletions continue to mask older records. |
| `indicis vacuum DIR` | Rebuild one paged base from all live records. |
| `indicis recover DIR GENERATION OUT` | Validate that generation and rebuild it in a new directory. An existing output path is rejected. |
| `indicis prune DIR` | Validate the current generation and preview superseded manifest and object counts. |
| `indicis prune DIR --apply` | Remove superseded manifests and the objects they reference exclusively. This discards recovery history. |

Preview pruning and stop other readers and writers before applying it. A concurrent reader using an old manifest could lose its files. The CLI checks the generation again before deletion. It leaves unrelated files and unreferenced objects from interrupted writes alone. A malformed manifest can block cleanup. Recover a known good generation to a fresh directory in that situation. No operation guarantees secure erasure. Do not sync the directory as a private shell-history archive.

Each segment allows up to four million input operations and 128 MiB per encoded or decoded frame. The CLI accepts up to 64 MiB of JSON per input and 256 active segments. Compact before reaching the layer limit. A merged batch must fit the same limits. Cold queries stream the base and keep newer deltas in memory. Page buffers are released as the reader advances. Paged deduplication has a 32 MiB accounting budget for strings and estimated per-entry overhead. This is not a process memory limit. Large offsets, deltas and full checks or compactions require additional memory. No background worker or persistent cache runs.

## Fresh-process measurements

[The benchmark](../benches/cold.py) creates synthetic history, source code, documentation and metadata-heavy records. It starts a fresh CLI process per request and checks ordered keys against an independent Python scan. The input directory must be new. The OS file cache remains enabled. Each set has 100,000 records, eight namespaces, 21 trials and a requested page of 20 distinct results. The table records the initial Linux comparison with the original CLI at `2eb1131`. Timings vary on the shared host.

| Corpus | Common p50 before → paged | Rare p50 before → paged | Store bytes before → paged |
| --- | ---: | ---: | ---: |
| History | 14.0 → 1.08 ms | 15.1 → 6.18 ms | 1,118,025 → 871,209 |
| Rust source | 151.7 → 1.38 ms | 135.2 → 7.34 ms | 2,260,850 → 1,711,303 |
| Documentation | 145.1 → 1.10 ms | 129.0 → 10.65 ms | 2,470,371 → 1,903,671 |
| Metadata | 209.6 → 1.20 ms | 337.9 → 6.38 ms | 3,114,210 → 2,499,434 |

Builds in that comparison took 102–637 ms with paging and 91–347 ms with the previous format. Rare hits near the end and misses that share all query trigrams may still read the entire text stream. Keep a fully opened `Segments` view for sustained low-latency lookups. To rerun, use `python3 benches/cold.py target/release/indicis NEW_DIRECTORY`.

### Paired validation

A subsequent run alternated the old and final release binaries for nine trials per request. The host was busier and absolute times changed. Every pair returned identical ordered keys. Median common hits improved by roughly 8–78 times, rare hits by 2.5–28 times. Definite misses were mostly unchanged. These samples include process launch and should not be read as disk-cold guarantees.

| Corpus | Common p50 before → final | Rare p50 before → final | Missing p50 before → final |
| --- | ---: | ---: | ---: |
| History | 50.7 → 6.2 ms | 36.7 → 15.0 ms | 4.6 → 4.8 ms |
| Rust source | 591 → 9.1 ms | 477 → 34.2 ms | 8.0 → 6.5 ms |
| Documentation | 399 → 8.0 ms | 440 → 63.0 ms | 10.1 → 9.7 ms |
| Metadata | 831 → 10.7 ms | 496 → 17.4 ms | 7.2 → 7.2 ms |

## Warm in-memory measurements

Run the same synthetic eight-writer workload in release mode. Add `--unique` to generate one distinct command per event. Omit `--packed` and `--reopen` for the original mutable timeline.

```sh
cargo run --release -p indicis --example history -- --million --packed --reopen
cargo run --release -p indicis --example history -- --million --packed --reopen --unique
```

A Linux sample measured 101 warm requests per case after a binary round trip. Both fixtures ask for 20 distinct results. The common query matches every occurrence. The rare query matches fewer than 20 distinct texts. The absent query contains a missing trigram.

| One million events | 12,345 distinct texts | One million distinct texts |
| --- | ---: | ---: |
| Streamed build | 385 ms | 1.44 s |
| Peak process RSS through build | 63.5 MiB | 120.1 MiB |
| Encoded bytes | 10,616,880 | 13,232,225 |
| Decode from memory | 230 ms | 285 ms |
| Common p50 / p95 | 3.1 / 5.0 µs | 3.0 / 5.3 µs |
| Rare p50 / p95 | 114 / 163 µs | 179 / 260 µs |
| Absent p50 / p95 | 230 / 281 ns | 200 / 240 ns |

The initial mutable timeline run on the repeated fixture measured 2.7 µs, 78 ms and 60 ms at the median respectively. Common pages have some extra lookup overhead. A compressed directory probe read 1,846 bytes in each case. These results exclude disk, process launch, scanner and decryption costs. The records have no optional metadata or embeddings. Peak RSS is sampled before serialisation. Results vary with hardware, load and data distribution.
