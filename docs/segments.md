# Compact history indexes

Use `Segment` for a batch of already authorised records and `Segments` for a newest-first view across batches. This path supports literal fragments, record filters, namespaces, paging and optional collapse by primary text. The general `Index` handles scoring, query syntax, vector search, replicated revision requirements and analytics. The compact path rejects these options explicitly.

## Reopen independent blocks

Use `Segments::from_disjoint(blocks)?` for segments whose `(namespace, id)` pairs never overlap. Supply blocks in publication order. A temporary hash set checks keys once, including tombstones. It borrows the strings and uses memory proportional to the number of keys. Repeated command text and equal timestamps are fine. A duplicate key across layers fails with `Error::Invalid`.

Opening up to 256 disjoint segments reuses their existing indexes. Larger groups are repacked on open. A later append can still trigger repacking to make room for the new layer.

For updates, deletions or overlapping journals use `append` in order. You can also append to a disjoint view after opening it. To compare both paths, run `cargo run --release -p indicis --example disjoint`. The timer excludes segment construction.

## Rebuild a timeline from an encrypted journal

The [Rust integration test](../crates/indicis/tests/encrypted_journal.rs)
models a host with a private command journal and a disposable segment
cache. Run it with synthetic records from the repository root.

```sh
cargo test --locked -p indicis --features encrypted --test encrypted_journal
```

The host supplies a trusted checkpoint containing the ordered identities
of committed batches. The test keeps this checkpoint and the two independent
store keys in memory across file reopens. A real host must durably publish
the checkpoint after writing the batches, authenticate it and protect
against rollback. Directory listings can include uncommitted writes.

1. Open the journal and cache in separate private directories with
   [independent keys](embedded.md). Use a cache per authorised scope.
   Include the source batch identity and indexing version in each cache
   name. Rebuild under a fresh scope when permissions or policy change.
2. Load each encrypted segment in checkpoint order. On a cache miss or
   decode error, read and verify that journal batch, build its segment
   and try to cache it. An immutable damaged entry can cause repeated
   misses until the host retires it.
3. Append each segment to a private view so replacements and deletions
   take effect. Publish only the complete view. If a required batch cannot
   be recovered, serving a prefix could reveal a deleted command.

Choose the verification policy explicitly. With `EveryBatch`, a warm
cache saves segment construction while the host still reads, decrypts and
checks every committed journal batch. Use this when source corruption
must fail the read even on a cache hit.

With `OnCacheMiss` and two committed batches the test reads one journal batch after an
append, zero on a warm reopen and both after discarding the cache.
A warm reopen still decrypts every referenced segment and holds the
timeline in memory. It cannot establish journal health. Verify backups
separately. The example assumes at most 256 layers and pre-authorised
records. Larger histories need compaction or multiple bounded views.

## Rank shell history

Use `Segments::candidates` when the caller needs to count executions or rank matches before taking a page. Each item borrows a namespace and ID. Order is unspecified. Repeated commands with different keys yield separate items. Replacements and tombstones follow the same visibility rules as `recent`.

```rust
use indicis::{CandidateQuery, Error, Segments};

fn count_git(view: &Segments, writer: &str) -> Result<usize, Error> {
    view.candidates(
        CandidateQuery::Prefix("git "),
        |namespace, _| namespace == writer,
        || false,
    )
    .try_fold(0, |count, key| key.map(|_| count + 1))
}
```

`Prefix` matches the start of the primary text exactly, including case and whitespace. `Subsequence("gst")` admits `git status`. For ASCII inputs it requires the characters in order, ignoring case. Non-ASCII commands always pass the subsequence check, and a non-ASCII query admits every eligible key. Apply the caller's Unicode and smart-case rules before scoring. Both modes accept an empty query.

The first callback filters visible keys before they reach the caller. The second requests cancellation. Cancellation or a stale view yields `Err(Error::Cancelled)` once and ends iteration. Discard partial counts or rankings on error. For asynchronous results, capture `view.generation()` before searching and check `view.current(generation)` before displaying them.

The iterator scans distinct texts once per layer and visits the occurrence lists for matches. It requires no extra index. Run `cargo bench -p indicis --bench candidates` for median times over 21 complete iterations on 100,000 unique commands and 1,000,000 executions of 10,000 commands. The timer excludes startup, construction, opening, decryption and ranking.

### Go history

The root Go package uses the [embedded Rust engine](embedded.md#embedded-rust-with-cgo-disabled). It works with `CGO_ENABLED=0` and needs no CLI. Build segments from already authorised records. The index retains only namespace, ID and primary text. It does not read Rust segment files.

```go
import (
    "context"
    "github.com/jmylchreest/indicis/go"
)

func countGit(ctx context.Context, records []indicis.Record, writer string) (int, error) {
    base, err := indicis.BuildSegment(records, nil)
    if err != nil {
        return 0, err
    }
    defer base.Close()
    view, err := indicis.FromDisjoint(base)
    if err != nil {
        return 0, err
    }
    defer view.Close()
    count := 0
    err = view.Candidates(ctx, indicis.Prefix("git "),
        func(k indicis.Key) bool { return k.Namespace == writer },
        func(k indicis.Key) bool {
            count++
            return true
        })
    if err != nil {
        return 0, err
    }
    return count, nil
}
```

Reuse the view for subsequent queries. Use `indicis.Subsequence("gst")` for the same conservative narrowing as Rust. The second callback receives each eligible matching key. Return `false` to stop early. Callbacks run synchronously and may start another query. Keep eligibility stable for the scan. Go checks permissions for up to 1,024 groups before Rust matches their texts. An append transfers new keys and the positions that Rust hid. Scans share immutable key blocks across generations. A replacement copies a visibility bitset. Compaction rebuilds the key table and discards hidden slots.

Closing a segment releases all copies of its handle. Views already built from it retain their references. Closing a view invalidates its scans with `indicis.ErrClosed`, including when called from a callback.

Use `view.Append(delta)` for overlapping writes and deletions. Pass deleted keys as the second argument to `BuildSegment`. Go refreshes the key table when an append repacks 255 layers. Use `BuildSegments` to split a large input, append each batch in order and close each batch after use. Updates invalidate active scans. Discard partial results on context errors or `indicis.ErrStaleGeneration`. Before publishing asynchronous results, check `view.Current(generation)` with the token from `view.Generation()` captured before the scan.

Rust and Go exercise the [same candidate cases](../go/testdata/candidates.json). For the Go benchmark, run `CGO_ENABLED=0 go test -bench '^BenchmarkCandidates$' -benchtime=21x -benchmem .` from `go/`. Go reports the mean time per complete scan.

#### Go binding measurements

The table shows median time per complete warm scan across five runs of `go test -run '^$' -bench '^BenchmarkCandidates$' -cpu=1 -benchtime=300ms -benchmem` in each Go module. The comparison alternated execution order on Linux amd64 with Go 1.27.5, CGO disabled and an AMD Ryzen AI 5 340. The 100,000-row fixture uses unique commands. The million-row fixture repeats 10,000 distinct commands. These are local measurements and exclude index construction and updates.

| Query | 100K Go v0.0.7 | 100K Rust via purego | 1M Go v0.0.7 | 1M Rust via purego |
| --- | ---: | ---: | ---: | ---: |
| Common prefix | 1.86 ms | 0.96 ms | 706 µs | 659 µs |
| Specific prefix | 1.84 ms | 0.79 ms | 181 µs | 91 µs |
| Subsequence `gst` | 4.71 ms | 2.03 ms | 1.09 ms | 784 µs |
| Subsequence `g` | 3.09 ms | 1.59 ms | 7.94 ms | 6.04 ms |
| Missing `xyz` | 5.45 ms | 2.06 ms | 419 µs | 217 µs |

The new binding uses about 13 KiB of Go allocations per million-result scan in this fixture. The previous implementation reported zero. Run `go test -run '^$' -bench '^BenchmarkHistoryUpdates$' -benchmem` to measure building, opening and replacing a single record in a separate 100,000-row fixture. Native allocations are outside Go's heap counters.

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

## Search several independent stores

```sh
echo '{"text":"logs","order":"recent","distinct":true,"limit":20}' | indicis recent-many laptop workstation
```

Pass authorised paged store directories, most recent first when convenient. Time ranges can overlap. Keep each (namespace, ID) and all replacements and tombstones for it in one store. The caller owns this partitioning invariant. Independent stores cannot hide one another's stale keys. Use a single base with deltas for a replicated update stream.

The CLI scans one store at a time and checks their generations again before emitting results. Missing, duplicate or changed directories fail the request. There is no cross-store transaction. Only the current store needs open files and resident deltas. In Rust, pass pairs of borrowed delta views and seekable base readers to `Segments::recent_many`, with the same request, access predicate and cancellation callback as `recent_seekable`. Keep inputs immutable and check permissions before opening readers.

The merge orders eligible hits by descending time, then ascending namespace and ID. For windows through 10,000 it keeps at most offset + limit winners across all partitions and accounts for distinct text copies against a 32 MiB budget. For deeper pages it merges sorted runs, selecting the newest row for each text before sorting the survivors. A single page still returns at most 10,000 hits. Rust callers can use `RecentMerge` to supply a private scratch directory and release each partition immediately. The convenience functions use the system temporary directory. Runs may contain plaintext keys and distinct texts. Keep scratch private and budget for the full match set. Pagination follows global deduplication. Once the page is full, a strictly older base can be skipped. Equal timestamps still require comparing keys. Deltas are searched even when the base is excluded.

## Embedded operation

1. Pass an iterator of records and an iterator of deletion keys to `Segment::build`. Resolve duplicates in input order. The last write for a namespace and ID wins, then deletions take precedence. A replacement can carry an older event timestamp.
2. Write the batch through `Segment::write_to` and load through `Segment::read_from`. The caller supplies the byte streams. Keep provider credentials and any authenticated encryption outside this format. Publish only after the writer completes and the backing object is durable.
3. Call `Segments::append` in publication order. Older rows shadowed by a new key are masked regardless of the query. A later deletion cannot expose an older copy of the same key. Clones share immutable data. Mutating a view invalidates prior clones. Check `current` using the captured generation before displaying asynchronous results.
4. Use `Segments::recent` with a literal request, `Order::Recent`, an access predicate and a cancellation callback. Use `compact` then `single` to write a replacement base. Rebuild from trusted live inputs if permissions change. Drop obsolete snapshots to release their buffers.

For a cold reader, write the oldest layer with `Segment::write_paged` and use `Segments::recent_paged` for streams or `Segments::recent_seekable` for trusted seekable files on the newer deltas. A paged base may discard deletions because it has nothing older to mask. Always encode subsequent deltas with `write_to`. To reduce delta count, `merged_delta` preserves tombstones across the merge. The reader merges the matching deltas and base in chronological order. It checks newer keys before returning a base row, even when a replacement has different text or an older timestamp.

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

New CLI stores and full compactions write a paged `INDP` version 4 base. The reader also accepts paged v1 through v3 and unpaged `INDS` stores. The manifest's `paged` flag selects the paged reader. Use `vacuum` to upgrade an existing store. Older binaries cannot read v4 bases. Keep a backup when migrating.

Version 4 follows the eight-byte magic with the newest live timestamp (little-endian i64, minimum i64 for an empty base) and its little-endian CRC32. Full validation recomputes the maximum. All versions then use a trigram directory (tag 0) and live row count (4). Version 1 follows with text (5) and attribute (6) pairs. Version 2 inserts a checked summary (7) before each pair. Version 3 adds a little-endian u32 to the end of that summary containing the total encoded byte length of the following two frames, including their headers. The summary checksum covers this distance.

Version 4 groups up to 16 of those 2,056-byte entries in a single checked directory frame (tag 8), followed by the corresponding text and attribute pairs in entry order. The first page gets its own directory. Later groups also close after the compressed payload reaches 1 MiB. A reader can combine consecutive rejected entries into one seek without decompressing another summary per page.

The writer closes the first page after 128 rows to bound startup work and subsequent pages after 1,024 rows. A page also closes when its raw data reaches 1 MiB. A single large record can exceed this target.

Each inflated summary stores 2,048 bytes of bits followed by a little-endian u32 row count. For every four-byte window within a single text, set bit `i % 8` in byte `i / 8`. Four ASCII digits map to their decimal value. For other windows, start at zero, multiply by 11 and add each unsigned byte in turn, then take the remainder modulo 6,384 and add 10,000. Hash collisions only add candidate pages. Short terms cannot exclude pages using this filter.

The reader first probes the global directory. When a required window is missing, the streaming path checksums both compressed frames without inflating them. The CLI and seekable reader jump over those frames on v3 and v4 bases. They still read the last rejected page to catch truncation. A seek can succeed beyond EOF. Skipped payloads receive no integrity check during a seek. Validate imported files with `check` before searching and keep them immutable. A checksum cannot authenticate input.

For a candidate page the reader verifies all fragments against individual texts before inflating attributes. Only structured filters require decoding JSON attributes. `check` recomputes every summary. A partial query cannot vouch for unread pages. High-entropy text can saturate the filter and a selective query can still read the entire compressed stream.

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

Each segment allows up to four million input operations and 128 MiB per encoded or decoded frame. The CLI accepts up to 64 MiB of JSON per input and 256 active segments. Rust `Segment::rotate` and CLI publication split batches conservatively using the worst case posting size. Apply all parts in order. In-memory appends automatically repack at 255 layers and retain tombstones. The CLI packs the delta suffix before a publication would reach 256 files, without rewriting the paged base. A single INDM v1 head still fits 256 fully packed files. Route additional keys to independent partitions before that boundary. Retire old generations with prune only after readers finish. Cold queries stream the base and keep newer deltas in memory. Page buffers are released as the reader advances. Paged deduplication has a 32 MiB accounting budget for strings and estimated per-entry overhead. This is not a process memory limit. Large offsets, deltas and full checks or compactions require additional memory. No background worker or persistent cache runs.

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

### Page filters and concurrent readers

The Linux comparison below alternated release binaries from `b372be3` and the v2 reader. Each used its own freshly built stores. Every result had to agree with a scan of the synthetic input. Each CLI process started fresh with the OS cache enabled. For each 100k dataset we measured 101 single-reader trials and 26 batches of four simultaneous readers (104 observations per query and version). The table shows milliseconds before → after.

| Dataset | Common p50 | Rare p50 | Rare p95 with four readers | Missing p50 |
| --- | ---: | ---: | ---: | ---: |
| History | 0.99 → 1.03 | 5.53 → 3.43 | 14.55 → 9.22 | 0.68 → 1.00 |
| Rust source | 1.06 → 0.83 | 6.76 → 2.88 | 19.06 → 7.19 | 0.73 → 0.84 |
| Documentation | 2.30 → 1.46 | 22.09 → 5.37 | 63.63 → 18.54 | 0.85 → 0.88 |
| Metadata | 2.04 → 1.49 | 5.71 → 3.49 | 11.36 → 6.68 | 0.92 → 0.97 |
| Rare word | 1.22 → 0.94 | 5.10 → 3.23 | 7.93 → 4.47 | 1.07 → 1.06 |

The rare word fixture inserts “nightingale” every 8,192 records. The other rare queries contain digits. Index sizes increased by 1.6–5.2%. Building also requires computing and compressing a filter per page. Misses still rely on the same global directory. These measurements do not establish consistent sub-millisecond latency or a bound on scheduler delays.

[The partition benchmark](../benches/scale.py) builds independent, disjoint chronological ranges of one million history records each. Each range is compacted, pruned and checked. A Python driver starts a CLI process for each visited range and collapses duplicate texts using the synthetic generator. The oracle scans the latest full cycle of 12,345 texts. Common requests fill the page in the newest partition. Rare matches and misses visit every partition. These are end-to-end medians of 21 trials including process startup and the driver.

| Events | Common p50 | Rare p50 | Rare p95 | Missing p50 |
| --- | ---: | ---: | ---: | ---: |
| 1M | 0.91 → 0.74 ms | 48.21 → 24.39 ms | 52.12 → 28.42 ms | 0.90 → 0.98 ms |
| 10M | 1.49 → 1.31 ms | 511.99 → 281.86 ms | 626.94 → 343.33 ms | 9.18 → 8.62 ms |

The ten stores grew from 88,050,638 to 92,524,011 bytes. This benchmark uses ordered partitions with no updates across partitions. It does not measure a single 10M segment or general distributed merging.

To reproduce, set `old` to a trusted baseline release binary and `root` to an empty private directory. Allow at least 1 GiB free disk and 2 GiB available RAM for these fixtures. The CLI limits apply per batch and per partition.

```sh
cli=target/release/indicis
python3 -B benches/cold.py "$cli" "$root/solo" --baseline "$old" --runs 101 --kinds history code docs metadata words
python3 -B benches/cold.py "$cli" "$root/load" --baseline "$old" --runs 26 --workers 4 --kinds history code docs metadata words
python3 -B benches/scale.py "$old" "$root/old" --build-only
python3 -B benches/scale.py "$cli" "$root/new" --build-only
python3 -B benches/scale.py "$cli" "$root/new" --baseline "$old" "$root/old" --runs 21
```

### Direct page seeking

The paired Linux run used `58df519` as the v2 baseline. Use the commands above with 51 trials for 100k history, docs and words, and 21 trials for partitioned history. The table gives fresh-process medians with the OS cache enabled. A separate metered 10k-row test for `zone-7234` read 13,815 of 65,610 encoded bytes. This counts bytes returned by the reader, independent of filesystem read-ahead.

| Dataset | Rare p50 v2 → v3 | Common p50 v2 → v3 | Miss p50 v2 → v3 |
| --- | ---: | ---: | ---: |
| History 100k | 4.78 → 3.99 ms | 1.65 → 1.69 ms | 1.57 → 1.61 ms |
| Docs 100k | 4.97 → 4.82 ms | 1.13 → 1.06 ms | 1.06 → 1.06 ms |
| Rare word 100k | 3.46 → 2.98 ms | 1.17 → 1.06 ms | 0.98 → 1.00 ms |
| History 1M | 24.12 → 22.53 ms | 0.94 → 1.13 ms | 0.96 → 0.88 ms |
| History 10M | 286.64 → 266.76 ms | 1.26 → 1.31 ms | 9.28 → 9.88 ms |

The ten v3 stores were rebuilt from checked v2 partitions using `recover` and validated with `check`. Total storage grew by 35,734 bytes to 92,559,745 bytes. Each rejection still requires reading a summary. Shared-host timings varied, particularly for writes. One 100k history build took 10.39 seconds. Three repeats took 75–78 ms for v3 and 74–77 ms for v2. Common queries and misses showed no consistent benefit.

### Grouped pages and native search

The Linux baseline at `4179ee4` ran one v3 CLI process per visited partition. The v4 candidate used one `recent-many` process. Ten synthetic stores each contained one million events across eight namespaces and no deltas. All ten were rebuilt from the baseline using `recover` and validated with `check`. Ordered keys had to match the generator's scan oracle. Runs alternated with the OS cache enabled. The single-reader comparison used 101 trials per query, the concurrent comparison used 26 batches of four readers (104 samples). Times include process startup. Tail percentiles here describe the sampled machine, with only about one observation above p99.

| History workload | Single p50 v3 → v4 | Single p95 v3 → v4 | Single p99 v3 → v4 | Four readers p95 v3 → v4 | Four readers p99 v3 → v4 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1M common | 0.83 → 0.91 ms | 1.42 → 1.50 ms | 1.56 → 1.73 ms | 2.26 → 1.94 ms | 2.54 → 2.29 ms |
| 1M rare | 22.21 → 17.38 ms | 27.48 → 22.15 ms | 32.52 → 23.30 ms | 43.65 → 40.25 ms | 55.37 → 44.18 ms |
| 1M absent | 0.90 → 0.70 ms | 1.33 → 1.36 ms | 1.45 → 1.54 ms | 1.36 → 1.35 ms | 1.42 → 1.45 ms |
| 10M common | 1.22 → 1.15 ms | 1.91 → 2.58 ms | 3.03 → 3.21 ms | 1.52 → 1.86 ms | 1.64 → 1.93 ms |
| 10M rare | 233.33 → 162.79 ms | 263.01 → 183.98 ms | 310.87 → 229.90 ms | 349.76 → 264.19 ms | 389.43 → 279.23 ms |
| 10M absent | 8.77 → 1.32 ms | 10.62 → 2.15 ms | 12.02 → 2.95 ms | 11.19 → 1.98 ms | 11.47 → 2.18 ms |

The baseline driver assumes chronological ranges and can stop after one store on a common hit. Native search checks every supplied generation, even when time bounds exclude older bases. This changes the work done on common hits. A separate early comparison using the same Python driver for both formats reduced the 10M rare median from 244 to 199 ms with grouped summaries alone. The 40k-row seek test previously took 39 seeks and now requires at most six.

Total storage fell from 92,559,745 to 89,182,365 bytes. The release CLI grew from 1,959,080 to 2,045,464 bytes. A Linux process high-water sample for a rare query measured 3,852 KiB for one v3 partition, 4,008 KiB for one v4 partition and 4,088 KiB for the ten-partition v4 merge. Resident deltas and larger result windows can increase this considerably.

A separate 401-trial 100k history rerun compared single-store `recent` and measured rare p99 at 8.85 → 7.30 ms. An earlier 51-trial sample had a 20.28 ms v4 maximum. Builds also varied, with two v4 history builds at 83 ms and 3.42 s versus 78 and 86 ms for v3. The measurements do not establish a build speedup or fixed latency guarantee.

To repeat, build both sets of stores as in the partition benchmark above using the v3 and v4 release binaries. Then run

```sh
python3 -B benches/scale.py "$cli" "$root/new" --native --baseline "$old" "$root/old" --runs 101
python3 -B benches/scale.py "$cli" "$root/new" --native --baseline "$old" "$root/old" --runs 26 --workers 4
```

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

## Capacity checks

Run `python3 scripts/timeline-capacity.py target/release/indicis` after a release build. On Linux with a 32-descriptor limit, 260 single-record replacements with a repeated deletion took 1.13 seconds including process startup and sync. Generation 261 held eight files and 39 live keys. Across 257 stores of 40 rows each with overlapping text and tied times, distinct pages at offsets 0 and 10,000 returned the expected keys in 25.47 ms and 18.55 ms. These single samples check scale boundaries. Cache warmth affects their timings.

Run `python3 scripts/shard-capacity.py target/release/indicis` to compare 80 commits against a 100,000-row ranked import. Two Linux runs with immutable file reuse measured median commits of 14.6 to 15.6 ms for one hot key and 15.2 to 26.7 ms for uniformly distributed keys. Retained growth including old generations was 389,924 and 3,450,003 bytes respectively. Baseline medians ranged from 17.1 to 22.7 ms and 14.0 to 28.6 ms. Timing varied too much to establish a general speedup. An experimental extra split on repeated edits grew the hot case to 888,636 bytes. Repeated writes to one key must still reach one owner. Distribute unrelated keys by hash, monitor write rates per range and move whole key histories when rebalancing.
