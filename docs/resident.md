# Resident ranked search

See [budgeted static readers](budgeted-static.md) for filesystem, object loader and Bolt examples.

For atomic edits from Go, see [mutable ranked collections](mutable.md).

Use this mode when one process repeatedly searches a fixed, authorised collection. Opening pays the cost of reading checked blocks and preparing a generation. Keep the ordinary [ranked reader](embedded.md) for occasional searches, changing permissions and small memory budgets.

## Interfaces and lifetime

After creating the [demo store](embedded.md#try-a-ranked-store), send one JSON request per line. The CLI assumes access to the entire store, holds its exclusive lease, reads up to 1 MiB per request and exits at EOF.

```sh
target/release/indicis db resident demo <<'JSON'
{"text":"git","order":"recent","limit":10}
{"text":"log git","order":"recent","limit":10}
JSON
```

In Rust, call `db.resident(allow)?` once, then `view.search(&request)?`, `search_until` or `search_batch`. The predicate selects records at construction. The loader reads whole blocks before filtering. Use a trusted store. Publication attempts and dropping the owning database invalidate the view. Subsequent searches return `Error::Cancelled`. Use `db.refresh(&mut view, allow)?` to explicitly refresh a Rust view. The returned count is the number of complete immutable chunks reused. The owner must be the same database for reuse. Every record is reauthorised, changed or previously filtered blocks are reloaded and global counts and duplicate checks are recomputed. A failed refresh leaves the view invalid. There is no automatic watcher. Keep the database alive, stop readers and drop views before locking or changing permissions. Invalidation alone retains memory. Standalone `Resident::from_batch` accepts pre-authorised records and uses the last occurrence of a key.

With the [native Go build](embedded.md), pass records once and close the shared handle explicitly.

```go
index, err := client.Open(ctx, records) // client is indicis.NativeClient
if err != nil {
    return err
}
defer index.Close()
results, err := index.Search(ctx, indicis.Query{Text: "git", Order: "recent", Limit: 10})
```

`Open` accepts up to 64 MiB of request JSON. For larger collections use `OpenChunked` below. Calls share the Rust index and copy only query and response JSON. Close waits for searches and releases the index for all copies. `Open` and `Search` check cancellation at call boundaries. For cooperative cancellation use `SearchWith` with an empty `Selection` and diagnostics disabled. Open a new handle after changes to records or authorisation. There is no background process or result cache. See [memory limitations](privacy.md).

## Cancelling a running operation

Give each Go `SearchWith` or `Configure` its own context. A superseded search returns `context.Canceled` or `context.DeadlineExceeded` with an empty result and nil diagnostics. Other searches on the same handle continue. Close waits for the synchronous calls to return. Rust callers can pass a predicate to `search_with_until` or `configured_until`.

Preparation checks cancellation before building, every 64 rows of newly built chunks and before returning a replacement. Cancellation observed at these checks discards the replacement. After the final check Go can still publish the completed configuration under the registry lock. In that race success means the new configuration committed, even if the context has since expired. Reconfiguration preserves the data generation. Concurrent replacement can still return `ErrStaleGeneration`.

Search polls at native entry, every 64 engine checkpoints and before encoding. Checkpoints include chunk boundaries, posting traversal and scanned rows. Lock waits, individual field analysis, ranking, serialisation, copying and cleanup can delay return. There is no hard deadline guarantee. See [cancellation measurements](benchmarks/cancellation.md).

## Optional retrieval engines

`indicis::capabilities()` in Rust and `indicis.Capabilities()` in Go list stable engine names, supported fields and operators, exactness and the in-memory schema version. `scan` is always available. Trigram and equality indexes are opt-in and independent per collection. Existing `Search` calls use the configured snapshot. Without configuration the existing recent literal and dense vector shortcuts stay active.

```go
opts := indicis.ResidentOptions{
    Engines: []indicis.Engine{indicis.Trigram, indicis.Equality},
    Prepare: true,
    Budget: 64 << 20,
}
if err := index.Configure(ctx, opts); err != nil {
    return err
}
query := indicis.Query{Text: "client", Limit: 20}
plan, err := index.Explain(ctx, query, indicis.Selection{})
if err != nil {
    return err
}
selection := indicis.Selection{Generation: &plan.Generation}
result, stats, err := index.SearchWith(ctx, query, selection, true)
```

Rust callers use `let next = view.configured(options)?` and publish the completed view by replacing their shared `Arc<Resident>` under a short write lock. Readers should clone the Arc before releasing the read lock. Go's `Configure` does this internally. Concurrent replacement can return `ErrStaleGeneration`. Searches already holding a snapshot finish against it. A generation identifies data within a collection and can stay the same through reconfiguration. It does not identify an authorisation scope. Stop readers and discard **all** snapshots when permissions change.

- Pass an empty selection for automatic planning. `scan` alone bypasses all optional data. Use `Engines` to require one or both indexes. Unsupported explicit selections fail with `Error::Unavailable` or `ErrUnavailable`. Malformed or duplicate selections fail validation.
- Trigrams cover weighted literals and policy token prefixes. Each mandatory term can occur in a different field. OR branches combine by union. Negated terms remain with the verifier. Short terms, unsupported analysis and hybrid vector queries can require a scan.
- Equality schema 2 supports [indexed predicates](benchmarks/predicates.md) on filterable fields. It uses exact per-field dictionaries, numeric ranges, presence and null masks. It combines nested `all`, `any` and `not` before ranking. Combining engines intersects candidates by default. `Union` broadens the candidate set. The verifier rechecks candidate eligibility and lexical matches. Trigram hash collisions can only add work.
- `Prepare` retains analysed tokens, normalised text and original offsets for weighted fields with a versioned policy analyser. A query-level analyser without a field policy stays uncached. Changing the configuration rebuilds derived data. `db.refresh` reuses complete unchanged authorised chunks with identical weights, policy and options. A changed analyser or field policy requires a new collection.
- `Budget` limits the per-view charge for retained derived data. Zero disables storage. If a chunk exceeds the remaining charge, automatic queries scan it. The charge estimates posting storage and counts prepared capacities. It excludes the base collection, temporary allocations, allocator overhead and other live snapshots. Configure an empty set of options to release derived data after existing readers finish. No on-disk format changes are required.

`explain` selects a plan without scoring. `search_with` accepts an optional mutable `Diagnostics`. Go `SearchWith` returns nil diagnostics when the last argument is false. Diagnostics report engine IDs, fallback codes, generation, charged bytes, reused or skipped chunks, rows visited, owned records reconstructed, postings read, document fields analysed or reused, candidates and hits. Field counts include highlighting. Timings are nanoseconds. Go `CallNS` includes native work and callbacks, so avoid adding it to the phase times. Diagnostics contain no search text, values or IDs. The [paired measurements](benchmarks/resident.md) include overhead and candidate ratios.

## Chunked Go ingestion

```go
index, load, err := client.OpenChunked(ctx, records, indicis.ChunkedJSON)
if err != nil {
    return err
}
defer index.Close()
```

For incremental input or larger transfers, use [OpenStream or ImportStream](stream-import.md).

This is a synchronous call. Keep the input slice and its maps unchanged until return. Go sends whole rows in frames targeting 1 MiB, capped at 16 MiB each and 512 MiB total. Duplicate keys retain the final value. Rust uses anonymous plaintext files in the system temporary directory above 65,536 input rows, builds the snapshot and requests a final commit before publishing the handle. Failure discards staging. Cancellation is checked between rows, at publication and on return. It cannot interrupt a Rust build already in progress. A cancelled return closes any newly created handle. The caller's input and decoded rows can coexist. This API bounds transfer sizes, not total resident memory.

`ChunkedJSON` is the default chunk encoding. `BinaryV1` packs primary fields and uses JSON for sparse attributes. Both use the same JSON query and response ABI. See the [frame contract](../crates/native/README.md#resident-frames).

## Query execution

The resident view loads [IRB4 and IRB5 bitmaps](pages.md) from immutable blocks and checks content identifiers. Use `db verify` for full recomputation of derived metadata. Filtered blocks, older formats and Go batches build their own authorised bitmaps. A single indexed fragment borrows its bitmap and reuses counts computed for this authorised view. Each chunk pools strings and stores offsets, with extra attributes only for records that have them. A resident view of a durable collection accepts at most 512 MiB of decoded input. The separate in-memory batch import accepts at most four million rows. These limits do not bound process RSS.

Recent unfiltered literal searches intersect exact fragment bitmaps and count first occurrences of each distinct text. Unindexed fragments require substring checks. Verification and ranking borrow pooled text and sparse attributes. Only requested output fields, labels, spans and hit identities are copied. Dense vector tiles group four rows at a time and preserve dimension order. Queries still score every eligible vector.

See [the paired measurements](pages.md) for fresh processes, memory and startup.

## Historical measurements at 5bdbf5c

Synthetic data on Linux amd64 under variable load. [Raw results](../benches/results/resident.jsonl) include median and p95 in milliseconds over nine timed repetitions after the first request. Each request checks the ordered ten IDs against the expected result. The first request includes process startup and reading the store with filesystem caches uncontrolled. RSS is sampled from the resident CLI after its first response.

| Rows | First git ms | Warm git ms | RSS MiB |
| ---: | ---: | ---: | ---: |
| 10,000 | 14.35 | 0.032 | 9.7 |
| 100,000 | 167.04 | 0.047 | 53.4 |
| 1,000,000 | 2,212.59 | 0.080 | 480.8 |

| One million rows | git ms | canary ms | absent ms |
| --- | ---: | ---: | ---: |
| Fresh Indicis CLI | 417.760 | 5.886 | 3.329 |
| Open CLI session | 417.103 | 0.234 | 0.012 |
| Session with decoded block cache | 358.782 | 0.074 | 0.016 |
| Resident CLI | 0.080 | 0.016 | 0.014 |
| SQLite FTS5 | 0.440 | 0.046 | 0.044 |
| Tantivy | 9.702 | 0.066 | 0.063 |

The [comparison](benchmarks/comparison.md) uses different transports and search contracts. The other engines use token search. Indicis also returns exact totals and text frequencies. Every row contains git and a word beginning with row. The resident median was 0.045 ms for row, 0.049 ms for git row and 0.019 ms for git canary. These cases benefit from complete postings or a single rare hit.

A separate resident run during higher machine load measured 1.18 ms for `row1234`, 98.43 ms for `row9` and 153.52 ms for `it`. The first two expand to 111 and 111,111 different words. The two-byte fragment scans the vocabulary. In that same run `git` took 0.042 ms and startup took 4.56 seconds. These measurements make partial fragments and startup priorities for further work.

Native Go at 10k rows measured 17.82 ms per rebuilt batch and 0.025 ms per reused query. Go allocation counts exclude Rust memory. At 10k 16-dimensional vectors, 15 deterministic L2 top-ten queries matched the NumPy oracle. Session and resident medians were 20.81 and 0.483 ms. In-process USearch exact measured 0.106 ms in the resident run. The CLI timing includes JSON transport.

Against commit `381a9bc`, five alternating 200k-row runs reduced new block bytes on a single deletion from 67,880 to 46,795 and new blocks from two to one. Median deletion fell from 57 to 37 ms. Initial store size grew from 2,215,769 to 2,335,089 bytes and median import rose from 2.55 to 3.80 seconds. The new writer avoids sizing via JSON but pays for dictionary construction. Updates still read the touched bucket. Retest timings on an idle host before setting budgets.

## Reproduction

Build the matching CLI and native library first. See [comparison dependencies](benchmarks/comparison.md). Pass the path to the previous release executable as BASELINE.

```sh
cargo build --release --locked --workspace
for n in 10000 100000 1000000; do
  python3 benches/compare.py --rows "$n" --engines indicis,sqlite,tantivy --runs 9
done
python3 benches/compare.py --rows 1000000 --engines resident --runs 9
python3 benches/writes.py --baseline "$BASELINE"
for mode in shell resident; do
  python3 benches/vectors.py --mode "$mode" --runs 15
done
(cd go && INDICIS_BIN="$PWD/../target/release/indicis" CGO_ENABLED=0 go test -bench NativeReuse -benchmem -count=1)
```

### Large full collection readers

A full collection reader checks the sum of decoded input block sizes at
open and refresh, including reused blocks. Each IRB7 block is charged at
the larger of its decoded length and expanded string charge. The result can
exceed the snapshot inventory's decoded byte count. The default allowance is 512 MiB.
For larger trusted stores use Rust `CollectionReader::open_with_decoded_limit`
or Go `OpenOptions.ResidentDecodedBytes` with a matching native library.
Pass zero for the existing default. The Rust snapshot argument is `None`
for a live store and `Some(generation)` for an authenticated, caller-retained
snapshot. Retain all referenced objects while that snapshot is open.

The allowance controls how much decoded input may be materialised. Process
memory can be much larger because rows, keys and acceleration structures
require additional storage. The derived accelerator budget remains separate.
Use paged readers when the full view will not fit comfortably in RAM.
