# Compact history indexes

Use `Segment` for a batch of already authorised records and `Segments` for a newest-first view across batches. This path supports literal fragments, record filters, namespaces, paging and optional collapse by primary text. The general `Index` handles scoring, query syntax, vector search, replicated revision requirements and analytics. The compact path rejects these options explicitly.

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

The library interns namespaces and text in fixed-capacity blocks. Occurrences refer to pooled IDs and text ordinals. The sorted key permutation supports replacement lookup. Optional attributes are stored separately from the common row layout. Search chooses the shortest posting list for a three-byte window across all fragments. An initial run of consecutive text ordinals is implicit. Subsequent ordinals are delta encoded. Occurrence offsets map each text to a contiguous slice of row positions.

Short fragments and common windows fall back to the chronological walk. Sparse candidates are sorted by timeline position. A heap merges segment heads using descending time, then ascending namespace and ID. Eligibility and filters precede literal verification and deduplication. Candidate generation alone can produce false positives. Original UTF-8 bytes determine final membership. Common hits can stop after filling the page. A short or common fragment with no eligible results can still require a full traversal.

## Binary format and publication

The experimental v1 segment starts with `INDS`, byte 1 and three zero bytes. Each section has a one-byte tag, decoded and encoded lengths as little-endian u32, and a little-endian CRC32 over the tag, lengths and compressed bytes. Payloads are independent raw DEFLATE streams. Integer fields are little endian. Variable-length byte strings use a u32 length.

| Tag | Contents |
| --- | --- |
| 0 | Sorted unique three-byte windows |
| 1 | Two counted dictionaries of UTF-8 namespaces and primary texts |
| 2 | Counted timeline rows with key rank, signed 64-bit time, namespace and text ordinals, ID and optional JSON attributes. The maximum u32 text ordinal means deletion. |
| 3 | Three-byte keys with consecutive prefix length and length-delimited, base-128 delta postings |

`Segment::might_match` reads only the header and directory. A negative answer for **every** active segment rules out a request. A positive answer requires the normal lookup across all layers because even an apparently irrelevant segment may contain a replacement or deletion. This probe does not check unread bytes. Full opening checks section checksums, bounds, ordering, references and trailing bytes. CRC32 detects accidental corruption. It offers no protection against malicious edits.

A CLI directory contains immutable segment objects and numbered manifests. A manifest uses `INDM`, version byte 1, JSON generation and ordered filenames followed by a little-endian CRC32. The CLI syncs the new segment before publishing the next manifest using a no-overwrite operation. Concurrent writers starting at the same generation cannot both claim its successor. Retry from the current generation on conflict. Unix builds sync the store directory around publication. Crash durability depends on filesystem guarantees. Unpublished objects are ignored. A malformed newest manifest fails closed. This mechanism provides neither authenticated rollback protection nor coordination across synchronised machines.

**Vacuum retains old files.** It publishes one live base while older manifests and objects remain available for readers. A logical delete or compaction does not erase old bytes. No automated garbage collection, secure purge or encryption is provided. Do not sync this diagnostic directory as a private shell-history archive.

Each segment allows up to four million input operations and 128 MiB per encoded or decoded section. The CLI accepts up to 64 MiB of JSON per input and 256 active segments. Compact before reaching the layer limit. A merged base must fit the same segment limits. The limits are per object. Provision memory for the entire live view and additional compaction space. The CLI loads full segments on possible matches. There is no memory mapping, background process or remote service.

## Measurements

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
