# Resident ranked search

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

Go loads caller-supplied records, with a 64 MiB bridge limit. Calls share the Rust index and copy only query and response JSON. Close waits for searches and releases the index for all copies. Cancellation is checked at call boundaries. Open a new handle after changes to records or authorisation. There is no background process or result cache. See [memory limitations](privacy.md).

## Query execution

The resident view loads [IRB4 and IRB5 bitmaps](pages.md) from immutable blocks and checks content identifiers. Use `db verify` for full recomputation of derived metadata. Filtered blocks, older formats and Go batches build their own authorised bitmaps. A single indexed fragment borrows its bitmap and reuses counts computed for this authorised view. Each chunk pools strings and stores offsets, with extra attributes only for records that have them. Construction accepts at most four million records and 512 MiB of decoded durable input. These limits do not bound process RSS.

Recent unfiltered literal searches intersect exact fragment bitmaps and count first occurrences of each distinct text. Unindexed fragments require substring checks. Syntax, filters, analytics and hybrid ranking can materialise candidate records. Dense vector tiles group four rows at a time and preserve dimension order. Queries still score every eligible vector.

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
(cd go && INDICIS_BIN="$PWD/../target/release/indicis" go test -tags indicis_native -bench NativeReuse -benchmem -count=1)
```
