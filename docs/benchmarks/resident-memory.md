# Host-controlled resident memory

Create one `pool := indicis.NewMemoryBudget(bytes)` and use `ResidentOptions{Shared: pool, Prepare: true, Engines: []indicis.Engine{indicis.Trigram}, Budget: perCollection}` with `Configure`. Subsequent configurations retain membership. Rust users can attach an `Arc<MemoryBudget>` with `view.with_budget(pool)` before calling `configured`. Attaching a different pool discards optional data on the new view. No background eviction occurs.

Demote an inactive collection with `Configure(ctx, indicis.ResidentOptions{})`. This releases optional data once the last reader leaves. Automatic queries still search the authorised base. Explicitly forcing a missing engine returns `ErrUnavailable`. Restore by reapplying the desired options. A concurrent build reserves available headroom per chunk and releases unused bytes. If a build loses the race for space, it may need another configure after reclamation. Unchanged shared chunks are charged only once.

`Memory` estimates row and bitmap payloads, pooled and sparse values, vector tiles, prepared tokens and posting charges. Shared figures are subsets, including chunks reused in other snapshots. `pool.Used()` reports aggregate retained charges (`primary`, `static_cache`, and `derived`), including unpublished builds and old views until the last reader releases them. Use it instead of summing snapshot estimates. Charges exclude base data, allocator and map overhead, transient buffers, Go objects and executable mappings. They do not cap process RSS.

## Measurements

Linux amd64, Ryzen AI 5 340, Go 1.27.5, CGO disabled. Each process loaded 256 synthetic rows per collection, using one shared 406,144-byte allowance sized from a probe. The estimated base per view was 102,066 bytes. One collection at a time could retain acceleration. These single observations include process startup and the probe in RSS. The return time includes rebuilding data and running one query.

| Collections | Peak RSS KiB | Return ms |
| ---: | ---: | ---: |
| 1 | 23,836 | 1.43 |
| 5 | 26,836 | 3.23 |
| 20 | 29,120 | 1.59 |

Run `TestBudget` in the Go module and select each subtest in a separate process to measure RSS. The Rust `resident_memory` integration test pins a reader while another collection requests the same allowance. Reclamation and re-enabling occur only after release. This measures synthetic snapshots. Validate checkout switching separately in the host application.

## Paged search rotation

For a committed weighted index, run the Go probe from the `go` directory
with a matching native library. Use a trusted, pre-authorised fixture.
Query diagnostics include counts before authorisation. Each invocation
opens one pinned read-only reader with a shared retention budget. Round
zero includes first-use costs on that reader. OS cache state is independent.

```sh
go run ./bench/paged -dir "$INDEX" -budget 33554432 -rounds 5 narrow
go run ./bench/paged -dir "$INDEX" -budget 33554432 -rounds 5 narrow broad
go run ./bench/paged -dir "$INDEX" -budget 33554432 -rounds 5 narrow broad "two words" rare
```

Use terms present in the fixture and include a broad posting list between
selective queries. Each JSON line records the generation, zero-based round
and query position, elapsed nanoseconds, ordered response digest and page
counters. The probe checks repeatability and the shared byte limit. Compare
digests across builds on the same generation. Sum `Decoded` over a complete
warm round to distinguish cache churn from host scheduling or disk delays.
Measure process CPU and high-water RSS separately from the retained byte
charges. Use a fresh process for each budget.

## Mutable host views

Keep the source revision and records in your store. For example, copy Bolt
values inside a read transaction, then open the view after the transaction
ends. Publish complete changes in revision order after durable commits.

```go
view, err := client.OpenHost(ctx, revision, records)
if err != nil { return err }
defer view.Close()
pool := indicis.NewMemoryBudget(64 << 20)
_, err = view.ConfigureHost(ctx, indicis.ResidentOptions{
    Engines: []indicis.Engine{indicis.Trigram}, Prepare: true,
    Budget: 32 << 20, Shared: pool,
})
if err != nil { return err }
_, err = view.Publish(ctx, revision, nextRevision, changes)
if err != nil { return err }
memory, err := view.HostMemory(ctx)
if err != nil { return err }
log.Printf("base %d, shared pool used %d", memory.Base, memory.PoolUsed)
```

The old view keeps its charges until publication succeeds. Unchanged full
chunks can reuse acceleration. Changed chunks without space scan exactly.
Reapply the options to retry those chunks once space becomes available.
An empty options value drops acceleration. A nil shared pool preserves the
current attachment. Use a new view to detach. These methods apply to
`OpenHost` only. Base records remain in memory. For larger immutable data use
the [static object loader](../budgeted-static.md).

## Resident typo and OR queries

Configure an analysed text policy and enable `Trigram` and `Terms`. Use
`indicis.Query{Text: "antigravtiy plugin_data", Fuzzy: true}` for a typo or
``indicis.Query{Text: `"antigravity" | "observability"`, Syntax: true}`` for OR.
Long fuzzy spellings can use three disjoint trigrams because at most two
edits are allowed. A short alternative, phrase or anchor may require a scan.
The verifier still checks the complete query, including negative terms.
Use automatic selection to allow fallback and inspect `RowsVisited` with
`SearchWith`. Enabling an index alone does not enable fuzzy matching.

When every word matters, try a literal query first. Retrying with fuzzy
matching only after an empty result avoids broadening successful searches.
This changes recall compared with OR. Use the same authorised snapshot for
both calls, preserve filters and only retry the first page.

```go
q := indicis.Query{Text: input, Limit: 10}
result, _, err := resident.SearchWith(ctx, q, indicis.Selection{}, false)
if err == nil && len(result.Hits) == 0 {
    q.Fuzzy = true
    result, _, err = resident.SearchWith(ctx, q, indicis.Selection{}, false)
}
```

## When the primary records exceed RAM

Use a paged reader for a committed, pre-authorised durable database. Close the writer
first. The file reader takes the same exclusive lease as a writer and pins one
generation until close. Opening reads the manifest. Searches load and verify
candidate blocks on demand, so corruption in a cold block can surface at query time.

In Go, given a context, database path and shared memory budget, open one reader
and reuse it across queries. Searches on that handle run serially.

```go
reader, err := indicis.OpenPagedDatabase(ctx, path, indicis.PageOptions{
    Cache: 32 << 20, Workspace: 8 << 20, Shared: pool,
})
if err != nil { return err }
defer reader.Close()
result, _, err := reader.Search(ctx, indicis.Query{Text: "parser", Limit: 10})
if err != nil { return err }
stats, err := reader.CacheStats(ctx)
if err != nil { return err }
fmt.Println(result.Total, stats.Used, stats.Bypasses)
_, err = reader.TrimCache(ctx)
return err
```

In Rust, supply a storage implementation, an optional shared budget and a
per-query authorisation predicate. Here the host permits all rows in one namespace.

```rust
use indicis::{FileStore, PageOptions, PagedReader, Request};

let mut reader = PagedReader::open(FileStore::open(path)?, PageOptions {
    cache: 32 << 20, workspace: 8 << 20, shared: Some(pool.clone()),
})?;
let mut query = Request::literal("parser");
query.limit = 10;
let results = reader.search_until(&query, |ns, _| ns == "docs", || false)?;
println!("{} matches, {} retained bytes", results.total, reader.stats().used);
reader.trim();
```

- The cache holds decoded primary bytes in least-recently-used order.
  Zero disables retention. A block larger than the available budget streams
  through without retention. Shared usage reports these bytes under `primary`.
- Workspace estimates exact frequency tracking (96 bytes plus text per unique
  match) and candidate storage. Ordinary searches keep up to offset plus limit
  candidates. Distinct searches can keep one per unique text. Large or broad
  queries can exceed the estimate allowance and return `Error::Limit` or
  `ErrLimit` without partial results. A zero allowance cannot track any matches.
- Budget separately for the manifest, storage buffers, active block decoding,
  analytics, response data and allocator overhead. These settings do not cap RSS.
  Projecting fields may fetch evicted blocks again.
- Supported plans include direct single-text literal search and exact vector-only
  search on binary blocks. Syntax queries, custom ranking, hybrid search and
  legacy blocks require another reader. Unsupported plans return unavailable.
  Use the existing resident API for writes or accelerated repeated searches.
  Browser readers consume static publications and do not open durable databases.
