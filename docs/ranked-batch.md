# Page a ranked batch

Use `search_ranked_batch` in Rust, `SearchRankedBatch` in Go or the CLI
against a retained ranked generation. Each call returns one page of one
query. The zero-based `index` identifies the query. Counts, groups, facets
and summaries cover all authorised matches for that query. Read them once
per index. Concatenate hits in response order.

```sh
indicis db ranked-batch collection <<'JSON'
{
  "generation": 1, "scope": "demo/reader-7/access-4",
  "workers": 2, "workspace": 33554432, "decoded_bytes": 1073741824,
  "page_size": 10000,
  "queries": [
    {"text":"hot","limit":20000,"stats":"time","width":60},
    {"text":"hot","limit":400,"explain":true}
  ]
}
JSON
```

Repeat the original request with `cursor` set to the returned `next` until
there is no continuation. In Go, set `batch.Cursor = page.Next` until the
string is empty. Each query starts at its own offset. Its limit is the
total wanted across pages and defaults to 20. The page size ranges from
one to 10,000 hits. Explanations reduce the maximum to 128 per page.
An empty result advances to the next query. A later page may fail even
when earlier pages succeeded. Use the existing atomic batch APIs when
all results must succeed together.

Keep every snapshot dependency alive using a lease or an immutable copy.
Go and CLI require a pre-authorised store. Rust accepts an access predicate.
Change scope whenever the collection or permissions change. Continuations
bind the root, scope, ordered queries and progress. Changing any of them
invalidates the token. Tokens grant no access rights. Authenticate untrusted
client state separately. Workers, budgets and page size can change between
calls. Reduce page size on a projection error. Each page shares the existing
16 MiB projection allowance. A single oversized row, excess analytics
output or insufficient workspace can still fail. Return errors to callers.

## Execution and storage

The ranking stage counts occurrences before collapsing duplicate text.
For common orders independent of frequency it retains competitive hits
and merges exact counts with their final positions. Other plans sort by
identity, compute reciprocal ranks when needed, group equal text in
stable key order and select the final window. Equal scores retain the
same time and key tie breaks as a scan. Legacy numeric statistics sort
signed observations and compute exact percentiles, sums and buckets.
Groups and histograms each have an estimated 32 MiB output allowance
on the spill path. See [partition budgets](embedded.md#search-across-partitions).

Set the system temporary directory (`TMPDIR` on Unix) to a private
filesystem sized for plaintext runs **before starting the process**.
Use encrypted scratch when data at rest must remain encrypted. External
sort files are anonymous and disposable. They are separate from the
optional analytics offload pool. Disk exhaustion can return Unavailable.
Cancellation is cooperative and a merge can delay it. An in-memory batch
shares one authorisation list and ranks one query at a time. Durable
batches feed checked records directly to bounded runs. Paged readers
can also use runs for global plans on binary blocks. The ordinary direct
query budget and the existing single-response limits remain in place.

Each page scans eligible partitions again. Deep offsets, high cardinality,
wide records and hybrid queries can require substantial scratch space and
I/O. The workspace estimate excludes output, transient blocks, the system
file cache and allocator overhead.

No storage migration is required. Upgrade the native library alongside Go
for the new `database_v1` action `ranked_batch`. Older clients can continue
using partition pages against the same compatible snapshot. Roll back by
returning to that API and restarting the traversal. The cursor formats
are independent.

## Capacity probes

Run `cargo test --release -p indicis --test ranked_batch -- --include-ignored`
to check 3,999,999, 4,000,000 and 4,000,001 batch matches and metric
observations. The tests also compare spilled ranking against an authorised
scan and exercise wide projections, query boundaries and deep ties.

After building the release CLI, run
`python3 scripts/ranked-capacity.py target/release/indicis 100000 1000000 4000001`.
This Linux sample uses four workers, a 32 MiB ranking allowance, one
hot text, ten timestamps, exact statistics and two hits. Each search
opens a fresh process. The OS file cache stays enabled. Other builds
ran concurrently. The script compares both results and checks the
expected count, sum, percentile and winning IDs.

| Rows | First / repeat seconds | Peak RSS KiB | Peak scratch MB | Logical writes MB |
| ---: | ---: | ---: | ---: | ---: |
| 100,000 | 0.156 / 0.145 | 26,868 | 0 | 0 |
| 1,000,000 | 2.091 / 1.966 | 76,284 | 32.9 | 66.0 |
| 4,000,001 | 11.660 / 10.866 | 94,728 | 142.3 | 424.0 |

RSS and file sizes are sampled from the first process. The largest
query read 2,052 primary blocks with 155 MB of decoded data. Logical
writes were about 2.7 times those decoded bytes. This workload favours
local frequency counting. Distinct, hybrid and high-cardinality plans
can write complete records on multiple merge passes.
