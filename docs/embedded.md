# Embedded ranked search

Use `Index` for caller-owned memory, `Database<S>` for a durable ranked collection and [paged timelines](segments.md) for literal history lookup. All three run synchronously. The ranked store is experimental. CLI storage is **plaintext**. Rust applications can opt into the encrypted adapter below. Use a private directory, screened data and a trusted client policy. Only expose a collection the caller may access.

## Walk live records for offline migration

Use this administrative operation only when the caller may read every
record and every stored field. It does not apply search permissions or
project fields. Keep plaintext output in a private staging location.

Rust callers use `db.walk_records(expected, cancel, visit)`. The expected
generation must match the open database. A Rust visitor borrows a record
and returns a result. Go callers use
`indicis.WalkRecords(ctx, path, expected, visit)` with a matching native
library. Go opens a plaintext store under the exclusive writer lease and
checks its current head. Close active writers first. Go visitors receive
owned records and return an error to stop. Avoid reentering the store.

Records arrive in physical traversal order. Do not assume stable order
across generations. The walker validates primary blocks, placement,
duplicate keys and catalogue consistency as it goes. Hold all output
as provisional until the walk returns the final record count without
error. Discard staged output on cancellation or failure. This operation
does not copy weights, history, indexes or permissions. Use snapshot
export to transfer a complete retained generation.

Memory includes expanded manifest metadata, a decoded block, duplicate
keys for the largest partition and any visitor allocations. Native
callbacks deliver batches of complete records. Large rows can exceed the
batch target. There is no collection-wide array of decoded records.

## Open a fixed snapshot

Use a [snapshot contract](snapshot-contract.md) to check a trusted root, object inventory and reader capabilities before opening a shared copy.

Use a fixed snapshot when the host already protects an immutable directory,
such as a complete copy of a published generation. In Rust, pass a
`FileStore::open_readonly(path)?` or another `Storage` to
`CollectionReader::open_snapshot(store, generation, options, allow)`.
In Go, use `indicis.OpenSnapshot(ctx, path, generation, opts)` and close the
reader when finished. The Go call requires a native library with the
`open_snapshot` action. Older libraries reject the request.

Supply a positive generation from a trusted publication. The reader opens
that exact manifest without listing the directory or creating a lease.
Lazy and budgeted readers read only the root at open. Other objects are
checked as needed. Full residency loads the authorised records. Refresh
returns the same generation even if a newer manifest exists.

The host must authenticate the source and keep every referenced object
available for the reader's lifetime. A generation number alone cannot
identify a trusted collection. If a writer can reclaim old data, use a
[leased reader](host-store-leases.md) instead.

## Export and verify a snapshot

To share generation 3 of a plaintext ranked store, start with an empty
private directory. Use separate trusted directories for source and destination.

```sh
mkdir -m 700 copy
indicis db export-snapshot source 3 copy
indicis db verify-snapshot copy 3
```

Rust provides `indicis::export_snapshot(source, destination, 3, || false)`
and `indicis::verify_snapshot(destination, 3, || false)`. Go provides
`indicis.ExportSnapshot(ctx, source, destination, 3)` and
`indicis.VerifySnapshot(ctx, destination, 3)` with a native library that
supports both actions.

Export leases the source generation, so its lease directory must be writable.
It locks the destination for writing, checks existing objects by digest,
copies missing dependencies and publishes the commit last. Retry after
interruption or uncertain I/O with the same arguments. A different commit
at the same generation or a damaged existing object fails the export.
For incremental copies, reuse the destination only for the same collection.
Even an unchanged export reads and verifies the destination objects.

Verification needs no write access. Keep the generation stable throughout
verification and subsequent reads. Compare the reported `root_digest`
with the exporter's SHA-256 of the complete commit file received through
a trusted channel. This checks the stored bytes reachable from that root.
It does not authenticate the publisher or rebuild the index. Counts include
the commit and count shared references on each visit. Use the fixed
snapshot reader above to query the verified copy.

**The copy contains all namespaces and fields in plaintext.** Export applies
no reader access filter. Incremental destinations retain earlier generations
and interrupted copies can leave unpublished objects. Use a fresh directory
for a single publication and share it only with authorised recipients.

## Private overlays

Use a private overlay when several writers need independent edits to one
immutable plaintext snapshot. Each writer gets a separate directory and
generation sequence. All participants must be trusted to read **every
base record**, including records later hidden by private edits. Each overlay has an
independent base copy. Allow space for all reachable data on the destination.

Start with a retained source generation and an empty private destination.
Obtain `DIGEST` from the publisher through a trusted channel. It is the
lowercase SHA-256 reported by snapshot verification for that generation.

```sh
mkdir -m 700 private
indicis db create-overlay source 3 "$DIGEST" private
echo '{"delete":[{"namespace":"ns","id":"1"}]}' | indicis db commit private 1
indicis db verify private
mkdir -m 700 standalone
indicis db export-snapshot private 2 standalone
```

Rust callers use `indicis::create_overlay(source, destination, 3, digest, || false)`.
Go callers use `indicis.CreateOverlay(ctx, source, destination, 3, digest)`.
Both return a report for the **source**. The overlay starts at generation
**one**. Open its directory with the usual database, writer or reader APIs.
Use overlay-aware tools and a matching Go native library. The operation
accepts a read-only source. Keep it stable until creation finishes.

Creation checks the expected root, copies the reachable objects into
`.indicis-base` and writes a private copy of the source manifest. The
report counts copied objects and bytes, including that manifest.
After creation the source can be collected or removed. The private
directory must retain its hidden base directory for its entire lifetime.
After uncertain I/O check for a valid generation one. If creation stopped
before publication and left staged files, retry in a fresh directory.

Private commits use copy-on-write blocks. A changed partition replaces
the complete base partition. A tombstone hides an emptied partition.
The reader resolves these changes before access checks, filtering, scoring,
counts or grouping. Each commit refers directly to the same base, so
readers do not replay a chain of changes. Restoring a retained generation
also restores its visibility rules and can bring back deleted records.

Use [bounded compaction](mutable.md#online-maintenance) to limit the
number of partitions and primary bytes rewritten per pass. Unchanged
objects stay shared. Collection respects pins and leases and can retire
older private generations. It never deletes the retained base. Protect
rollback generations explicitly through retention or leases.

**To share only the visible snapshot**, export into a fresh empty
directory. Export writes an ordinary self-contained snapshot with the
resolved manifest. Its digest matches verification of the private
generation. The private `IOV1` file has a different physical digest.
Deleting a record from the overlay does not erase the underlying data.
Do not distribute the overlay directory as a filtered copy.

## Adaptive partitions

For large routing maps or incremental file writes, see [version 4 range commits](range-commits.md). The following migration instructions cover versions 1 to 3.

A durable writer can split a busy hash range or merge two cold siblings.
**Upgrade all readers, writers, verifiers and maintenance tools before the
first split.** It publishes a version 3 manifest. Existing version 1 and
2 generations remain readable and ordinary writes preserve their format.

For a store at generation 1, inspect the map and split leaf 0. Its children
have IDs 32 and 64. Merge them by specifying their parent.

```sh
indicis db routing demo
echo '{"namespace":"ns","id":"1"}' | indicis db locate demo
indicis db split demo 1 0
indicis db routing demo
indicis db merge demo 2 0
```

| Rust writer | Go writer | Result |
| --- | --- | --- |
| `db.routing()` | `db.Routing(ctx)` | Generation, format version, leaf IDs, parent IDs, depths, row and block counts |
| `db.locate(&key)` | `db.Locate(ctx, key)` | Generation and leaf ID even for an absent key |
| `db.split_partition(head, leaf)` | `db.SplitPartition(ctx, head, leaf)` | Publish both children at once |
| `db.merge_partition(head, parent)` | `db.MergePartition(ctx, head, parent)` | Publish their common parent |

Use the generation returned by the map as the expected head. On a stale
write, inspect a fresh map before choosing a range again. Go requires a
native library with these actions. Treat IDs as unsigned 64-bit integers
throughout, including when consuming CLI JSON.

Collect write rates and bytes per generation and leaf using sampled
lookups. Split on sustained pressure from many keys. Splitting cannot
distribute writes to one key. Keep those writes ordered under one owner.
Leave a cooldown before merging cold siblings. The host chooses when
to move data and where to place objects.

Each operation holds the exclusive writer lease through validation and
publication. Writes wait for it. The writer checks the affected records,
reuses whole blocks when possible, and checks staged routes and key
coverage before publishing one successor. Other paged ranges keep their
directory references. An inline store first gains directory pages.
The changed ranges lose their posting accelerators and the collection
loses its optional frequency catalogue. Searches remain exact. Rebuild
postings as needed and use compaction to regenerate eligible summaries.

Keep a lease or retain the prior generation through validation.
After uncertain I/O, reopen and inspect the latest generation. If the
parent is still current, retry against it. If cutover succeeded, merge
siblings from deepest to shallowest to preserve subsequent edits.
The last merge returns to version 2. Alternatively, rollback republishes
a retained snapshot **including its data**, which discards intervening
edits from the new head. Older tools may still encounter retained
version 3 snapshots during maintenance. Use current tools for collection.

See [capacity limits](capacity.md) and the [routing format](storage-contracts.md#routing-and-movement).

## Search across partitions

To spread a retained generation across several file stores, see
[host-managed placement and failover](placement.md).

Use `indicis::search_partitions(&store, &request, allow, cancel)` in Rust
or `indicis.SearchPartitions(ctx, path, request)` in Go. Both use a
`PartitionRequest` and return a `PartitionPage`. The CLI and Go bindings
assume a pre-authorised collection. Rust calls the access predicate on
worker threads. Keep it stable and thread-safe.

Hold the requested generation for the entire traversal through an
immutable copy or a lease. Choose a scope string that identifies the
collection, caller and authorisation revision. The host must supply and
validate this scope. When access changes, stop serving the old scope.

For example, with a retained generation 3, run the following command.

```sh
indicis db partition-page demo <<'JSON'
{
  "generation": 3,
  "scope": "demo/reader-7/revision-4",
  "workers": 4,
  "decoded_bytes": 33554432,
  "workspace": 16777216,
  "query": {"text":"git", "order":"recent", "limit":20}
}
JSON
```

Read `result` for hits and global counts. Pass `next` as `cursor` in the
next request until it is absent or null (empty string in Go). Keep the
original query, including offset and limit, unchanged. Workers and budgets
can change. A cursor binds the logical commit, scope, query and next
position. A mismatch returns `Error::Expired` or `ErrExpiredCursor`.
A retired snapshot fails the read. Cursors carry no access rights.
The checksum detects mismatches. Authenticate untrusted client state
separately. Treat `stats` as private operator diagnostics because pruning
counts include work before authorisation.

Each request starts up to 16 workers. On v4 each worker streams a routing
subtree from one of the root pointers. Workers check routing and access
before passing eligible matches to the global ranking stage. Ordinary
relevance and time queries can drop losing candidates early. Global
frequency, hybrid and distinct plans can spill sorted runs to disk.
The coordinator repeats the search on each page. For an ordered list
of queries use [ranked batch pages](ranked-batch.md).

`decoded_bytes` limits total decoded primary input admitted per page.
Each materialised IRB7 block costs the larger of its decompressed length
and its expanded string charge, including repeated values.
`workspace` estimates ranking storage. Below 1 MiB the cumulative match
charge must fit. Larger budgets can be reused as runs flush. Individual
matches must fit the allowance. Directory data, thread stacks, transient
decoding, analytics and replies require additional memory. Configure a
private temporary filesystem for plaintext runs. See [capacity limits](capacity.md).

### Optional partition summaries

The parallel search works with existing snapshots. To skip entire
partitions before opening their directories, publish root summaries.
**Upgrade all readers and maintenance tools first.** Older readers
reject the extra manifest field. Enabling summaries on an inline store
also promotes it to a paged root. Writers maintain summaries on
subsequent generations. Existing paged readers also use them.

```sh
indicis db summaries demo 3 true
indicis db summaries demo 4 false
```

In Rust use `db.partition_summaries(expected, enabled)`. In Go use
`db.PartitionSummaries(ctx, expected, enabled)`. A change publishes a
successor. An unchanged setting returns the current generation. Disabling
the option removes the field from the next root. Keep using updated
tools for retained generations containing it.

A literal miss can avoid all directory and primary reads. Syntax,
analysers, vectors and subsequence matching bypass trigram exclusions.
Short or frequent terms can visit all partitions. Larger roots cost
more to read on every page. Measure with representative queries before
enabling summaries. See [the format and example measurements](storage-contracts.md#partition-summary-format).

## Try a ranked store

Run from the repository root with a fresh destination.

```sh
cargo build --locked --release -p indicis-cli
bin=target/release/indicis
"$bin" db create demo <<'JSON'
{
  "version": 1,
  "weights": {"policy": {
    "text": {"kind":"text"},
    "labels": {"kind":"keywords","filter":true,"aggregate":true,"project":true},
    "shell": {"kind":"keyword","aggregate":true},
    "ms": {"kind":"integers","aggregate":true},
    "cwd": {"kind":"path","filter":true,"project":true}
  }},
  "records": [
    {"namespace":"a","id":"1","text":"git log","fields":{"shell":"zsh"},
     "tags":{"labels":["repo","repo","cli"]},"metrics":{"ms":[12,14]},"nulls":["cwd"]}
  ]
}
JSON
"$bin" db query demo <<'JSON'
{
  "text":"log git",
  "filter":{"all":[{"eq":["labels","cli"]},{"any":[{"null":"cwd"},{"missing":"cwd"}]}]},
  "select":["labels","cwd"],"facets":["labels"],
  "aggregate":{"by":["shell","labels"],"metric":"ms"}
}
JSON
echo '{"text":"absent"}' | "$bin" db explain demo
echo '{"delete":[{"namespace":"a","id":"1"}]}' | "$bin" db commit demo 1
"$bin" db rollback demo 2 1
"$bin" db verify demo
"$bin" db gc demo 3 1
```

The first generation has one hit. The projected directory is null. Both labels have count one. The zsh group has two observations with sum 26. The deletion publishes generation 2 and rollback publishes generation 3 with one live record. The final command previews collection.

## CLI and migration

Commands follow `indicis db OP DIR [ARGS]`. JSON requests arrive over stdin. Mutations require the current generation, except creation and import.

| Operation and arguments | Effect |
| --- | --- |
| `create` or `import` | Load a version 1 batch without queries into a fresh directory. |
| `import FILE` | Read a gzip snapshot from `indicis build`. Last record per key wins. |
| `export` | Emit the full live batch and settings as plaintext JSON. Pipe to `db import NEW` or `build FILE` within the 64 MiB input limit. |
| `commit HEAD` | Apply a JSON object with optional `records` and `delete` arrays. Deletions win. |
| `query [GEN]` | Rank the current or a retained generation. |
| `recent` | [Return newest keys](benchmarks/fresh.md) for an `order=recent` request without totals, projections or highlights. |
| `batch` | Evaluate an array of requests over one snapshot. |
| `shell` | Keep the lease open, read one JSON request per line and emit one result or error per line. EOF ends the session. Each line is limited to 1 MiB. |
| `resident` | Same framing as `shell`. Load the [resident index](resident.md) once and keep the exclusive lease until EOF. |
| `explain` | Report query stages, generation and candidate versus total blocks. No request terms or hit values. |
| `snapshots` and `verify` | List generations or validate every live block in the current generation. |
| `compression` | Show the effective codec and numeric setting for the next write. |
| `compact HEAD` | Rewrite live buckets using the selected compression. |
| `rollback HEAD TARGET` | Validate and republish a retained generation. |
| `recover HEAD TARGET` | Republish an older verified generation even when the latest manifest cannot be decoded. Supply the exact highest generation number. |
| `gc HEAD KEEP [--apply]` | Count retired manifests and unreachable blocks. Explicit application verifies retained data first. Keep at least one generation. |

A failed import can leave an unpublished directory. Use a fresh destination for a retry. Check the current generation after uncertain I/O before retrying a write. Neither recovery nor rollback enforces external authorisation or revocation. Old snapshots can restore deleted records. Apply retention and backup policies accordingly.

## Storage contract

`FileStore::open` takes an exclusive advisory lease on an existing private directory, including during reads. Use a local filesystem with reliable locking. New stores start with 32 hash buckets. A host can [split and merge individual ranges](#adaptive-partitions). A commit validates every block of each touched bucket. It reuses unchanged blocks and repacks edited records and any insert tail into immutable blocks targeting 1 MiB before compression. The writer estimates size directly from fields. Compaction repacks all live records. SHA-256 names permit reuse of identical blocks. Files are synced and published without overwrite, then the checksummed manifest is published last. Unix also syncs the directory. Power loss guarantees depend on the filesystem and platform. Readers ignore orphan blocks and reject a damaged head. Checksums detect accidental corruption. They provide no authentication or encryption.

An application can implement `Storage` over an object backend with exclusive access, consistent listing, bounded reads, durable atomic create-if-absent and ordered removal. Reserve the entire prefix for the database. Return `AlreadyExists` only on a name conflict. A concrete network backend and concurrent writers remain outside the library.

New indexes use LZ4 by default. A successful write persists the [per-index codec](pages.md#per-index-configuration). Use `INDICIS_OPTIONS='{"compression":"gzip","cache_blocks":0}'` or Rust `Options` to override it. The FIFO cache holds up to 1,024 decompressed blocks and at most 256 MiB of payload. It is disabled by default. Call `clear_cache` or drop the database before locking. Cached records can retain sensitive data.

Literal fragments can skip blocks using a trigram bitmap. Syntax and analysed searches bypass that bitmap. Paged weighted queries can still narrow [mixed literal and analysed fields](weighted-pages.md#mixed-literal-and-analysed-fields) with published postings. Eligible vector-only requests stream scores directly from binary blocks. The direct path ranks borrowed columns. The general path materialises candidate records in memory and applies exact checks. Verification reads every block regardless of pruning. Use the in-memory install API for authenticated source revisions. Persistent database generations do not encode replication floors.

### Binary blocks

By default, blocks without opaque values use [IRB5](pages.md) with length-prefixed UTF-8 columns for namespace, ID and primary content, little-endian timestamps, sparse keyword and numeric columns and a JSON extension for arrays and nulls. Vectors use little-endian f32 values. Each block holds an inverted list per case-sensitive whitespace term, referring to its byte offset in the first matching row and delta-coded row IDs. Full verification reconstructs the dictionary. Size and row count determine boundaries with a 4,096-row ceiling. For larger blocks the writer records selected sparse trigram posting masks over 64-row pages. Absent postings never exclude a page. The reader checks the actual fragments before accepting a result. IRB4 adds [frequent fragment bitmaps and time ordering](benchmarks/fresh.md). IRB4, IRB3, IRB2 and JSON blocks remain readable. Run `db compact DIR HEAD` to upgrade the live generation. Older executables cannot read the new manifests.

For vector-only relevance searches with no extra output, grouping, analytics, filters, distinct or context scoring, `db explain` can report `direct`. This path uses a bounded heap and checks authorisation before scoring. The same flag applies to literal primary-text searches ordered by relevance or time without context, syntax, highlighting, vector scoring or legacy stats and grouping. This path filters and accumulates facets and nested metrics per block, retains a bounded heap for the requested prefix and fetches projections for winners. Time bounds can skip ranking older blocks after the heap fills. Scoped searches compute exact totals and duplicate frequencies over eligible matches. Unrestricted recent searches can use generation summaries via Rust `search_all`, CLI `query` and `shell`. The path retains candidate block buffers and per-text counts. Distinct requests also keep a best candidate per text. Multi-field scoring, batches, historical reads and mixed legacy stores use the general path.

Direct queries limit candidate payloads to 512 MiB. Durable generations have no fixed live row limit. See [capacity and resource limits](capacity.md) for sizing and paged reads. Publishing above four million rows requires upgrading readers first, as older versions may reject the generation. Resource and format limits still apply to individual operations. These limits exclude auxiliary allocations. Rust callers can use `search_until` and `search_batch_until` for cooperative cancellation between units of work. Blocking I/O, individual decodes and sorts can delay a cancellation.

### Optional authenticated storage

Enable the Rust crate feature `encrypted` and pass `Encrypted::new(FileStore::open(dir)?, &master)?` to `Database::create` or `Database::open`. Use a fresh private collection and a separate random 32-byte master per store. An application supplies and clears the master. To migrate, import authorised records into a new encrypted store and verify it before applying a separate retirement policy. Wrapping a plaintext store in place does not migrate it.

The ISE1 adapter uses HKDF-SHA256 with separate labels for AES-256-GCM objects and HMAC-SHA256 block IDs. Each write uses a fresh 96-bit OS-random nonce and authenticates the immutable name. Corruption, substitution and wrong keys fail closed. An application must manage key lifetimes, rotation, access and trusted generation floors. A backend can still omit or replay an entire generation. Names reveal generation numbers and repeated blocks. Lengths, timing, access patterns and cached plaintext remain observable. This adapter has synthetic test coverage and has not received independent security review.

## Compact ranked strings

The default writer keeps the existing layout. With compact columns enabled,
each new block of at least eight records uses [IRB7](../SPEC.md#irb7-adaptive-string-columns).
The encoder compares representations independently for each string column.
A repeated path can use a dictionary while a fixed-width ID column stores
its original bytes contiguously. Dense fields omit row numbers. Sparse
fields keep exact presence information. A one-record update never needs
a dictionary in another block.

Upgrade readers and recovery tools on every serving node first. Check
for `irb7` in Rust `snapshot_capabilities()` or Go `SnapshotCapabilities`.
Select the local write policy before opening the exclusive writer.

```rust
indicis::configure_compact_columns(&path, true)?;
```

```go
if err := indicis.ConfigureCompactColumns(ctx, path, true); err != nil {
    return err
}
```

The local setting survives reopen in `string-columns-v1`, a single byte
of 0 or 1. Custom Rust storage can implement `Storage::compact_columns`.
This policy follows the destination writer, so configure it separately
on a replica promoted to write service. It applies to new file-backed
bucket and range blocks and is independent of [outer compression](go-platforms.md).

Old blocks can remain in a mixed generation. Turning the switch off only
affects future writes. Keep a pre-upgrade generation for rollback. Before
moving to older readers, rebuild into a compatible destination or restore
a compatible snapshot and verify its complete requirements. A repack may
reuse unchanged blocks. Full materialisation charges each page for at
least its expanded string volume, so allow for that when sizing a reader.

See the [paired storage measurements](ranked-columns-bench.md) for the
costs of reading, building, editing and compacting these columns. The
[retention investigation](index-only.md) explains why turning off projection
still retains the original bytes.

## Query and API contract

Use [field policies](ranked.md) to allow each operation. A field must have a single representation. Names `text` and `time` are reserved. A record may have 256 optional attributes, 4,096 array elements and 1 MiB of combined text. Store keyword arrays in `tags`, integer arrays in `metrics` and explicit null field names in `nulls`. Equality and ranges match any element. Empty arrays and nulls satisfy `exists`. Absent fields alone satisfy `missing`. Compose predicates with `all`, `any` and `not`.

Projection, facets and nested aggregation require a strict policy. Enable `project` only on retrievable fields. Missing values are omitted, nulls are returned explicitly and vectors cannot be retrieved. Enable `aggregate` only on public dimensions or measurements. A record contributes once per distinct label at each level and once per measurement to each applicable group. Counts precede deduplication and pagination. Limits are 64 selected fields, 16 facets and four grouping levels.

`Index::search_batch` and `Database::search_batch` share one access decision per visited record. The predicate must stay stable for the batch. Requests retain independent ordering and ranking. The batch fails as a unit on invalid input, stale snapshots or budget exhaustion. Allow up to 128 requests, 10,000 requested hits and one request with projection or analytics. `Batch::execute` assumes every input record has already been authorised.

The compatibility boundary includes the version 1 JSON batch, the bounded Rust function `indicis::v1::run(&[u8])` and the `indicis_batch_v1` symbol. Preserve existing request meanings and allow additive response fields. Reject unknown input fields and unsupported versions. Rust source APIs remain pre-1.0. Prefer constructors and defaults to exhaustive struct literals. The CLI `explain FILE` now returns a plan. Use `query FILE` for scored hits.

## Go and Colophon

Use [go/search](static.md) for public documentation and [Segments](segments.md#go-history) for previously authorised history. Both use the same Rust library as ranked queries. The [Go asset module](../embed/go) embeds JavaScript independently.

### Embedded Rust with CGO disabled

The [Go platform matrix and fallback guide](go-platforms.md) covers runtime requirements. The Go module includes compressed libraries for Linux with glibc and macOS on amd64 and arm64, and Windows on amd64. Go embeds only the selected target. Consumers can build with `CGO_ENABLED=0` without Cargo, a C compiler, a build tag or a separate library installation. The executable still needs a compatible system loader and runtime. On Unix the first call writes the library to a private temporary directory, loads it and unlinks it. Choose a temporary filesystem that permits executable mappings. Windows keeps a digest-verified DLL in the user cache.

Use `Client{}` or `NativeClient{}` for in-process ranked batches. The engine checks cancellation at call boundaries. Set `Client.Binary` to an absolute CLI path when cancellation must terminate a running query. Use [NativeClient.Open](resident.md) for repeated queries and close the resident snapshot when finished. Single-buffer ranked input and output are each limited to 64 MiB. For larger resident loads use [OpenChunked](resident.md#chunked-go-ingestion).

The [bridge](../crates/native/src/bindings.rs) uses synchronous callbacks and numeric handles. The [internal Go binding](../go/internal/native) provides typed operations for static search, history and ranked queries. It owns the native handles and translates callback events and status codes. Ranked requests share their JSON encoding with the CLI.

Rust owns search state. Go retains execution keys for callbacks and encoded static objects for re-emission. Call `Close` on each index, reader, segment, history view and resident snapshot when finished. For static and history handles the last active native call releases a closed object. Repeated closure is safe. Go finalisers provide a fallback for those handles. Use `errors.Is` with `ErrClosed`, `ErrInvalid`, `ErrLimit` or `ErrUnavailable` in either Go package. Errors from caller-owned filesystems and writers retain their original identity. The Go heap metrics exclude Rust allocations. See the [build instructions](../crates/native/README.md) for updating packaged libraries.

`indicis publish DIR` accepts a JSON array of public documents with `id`, `title`, `url`, `body` and optional string `meta`. It emits a fresh Colophon v1 publication with [configurable tokenisation](static.md#unicode-matching) (default `simple-1`), prefix and typo shards, and 200-character excerpts. Rust callers can disable typo shards with `write_colophon`. Each object has a 16 MiB limit. The builder enforces additional term and expansion budgets. Publish only content suitable for disclosure.

The [contract suite](../crates/indicis/tests/contract.rs) rebuilds three pinned publications and compares ordering and scores against Go expectations. The browser reader also matched all 23 queries in a local trial. An external Go trial indexed 90 Aide handler symbols and retrieved `APIListFindings` in the first ten results for `findings list`. The nine synthetic history cases agree between memory and disk. Recursh integration awaits its executable and authenticated archive.

## Measurement

See the [modular storage measurements](benchmarks/modular-storage.md) for build sizes, selective lookups, immutable packs and mutation costs.

Run `python3 benches/ranked.py --rows 100000 --runs 5` after the release build. It compares ranked responses against the gzip scan oracle and reports build, update, size and query costs. See the [comparison suite](benchmarks/comparison.md) for additional engines and workload differences.

## Read a record by key

Use a lazy or budgeted reader for binary v4 stores, or a full reader.
Use `lookup_many_until` in Rust or `LookupMany` in Go for a batch. Results
retain input order and duplicates. The workspace covers the batch and all
projected values together, with an upper limit of 16 MiB.
Call `reader.lookup_until(&key, &fields, cancel)` in Rust or
`values, generation, err := reader.Lookup(ctx, key, fields)` in Go.
Go needs a native library with the `lookup` action and a
pre-authorised store. Use a read-only reader to follow live writes.

Use a namespace and ID together. The reader follows the key's hash path
and checks the binary blocks in the selected leaf. It shares the primary
page cache with search. Each selected field requires projection permission.
An empty selection tests existence. A present record can have no selected
values. Rust returns None for denied or missing keys. Go returns a nil
map for absence and a non-nil map for a hit. Check errors before using
the result. Unsupported modes and damaged dependencies fail explicitly.

Each call uses the pinned generation. To combine separate calls use a
fixed snapshot or coordinate refresh and check generation numbers. For a
page of ranked hits prefer selecting fields during search. Individual
lookups can repeatedly decode the same leaf.

## Opaque record fields

Use `Record.blobs` in Rust or `Record.Blobs` in Go for compressed messages,
encoded structures or other bytes that search should leave untouched. Keep
the terms used for retrieval in primary text or separate indexed fields.
Indicis preserves the bytes exactly. The caller controls the payload codec
and its version.

```go
client := indicis.NativeClient{Weights: map[string]any{
    "policy": map[string]any{
        "text": map[string]any{"kind": "text"},
        "data": map[string]any{"kind": "bytes", "project": true},
    },
}}
row := indicis.Record{
    Namespace: "docs", ID: "42", Text: "searchable title",
    Blobs: indicis.Blobs{"data": {0, 255, 10}},
}
// Import row using client.ImportStream, then open the collection.
values, generation, err := reader.LookupBytes(ctx, []indicis.Key{{Namespace: "docs", ID: "42"}}, "data")
```

`LookupBytes` returns owned buffers in key order. Check `Found` for an
authorised record, `Present` for a field and `Null` for explicit null.
A present zero-length slice is empty. A missing or denied record has
`Found == false`. A present non-byte value fails the batch. Use the same
selection rules in Rust with `Value::Bytes`. Each record accepts up to
1 MiB of combined bytes in addition to the text budget. The 256 attribute
limit includes blob keys.

The Go storage adapter, import runs, range journals, and the new IRB6
page columns carry length-delimited bytes. Use `LookupBytes` for bulk reads.
Public JSON represents a record as `"blobs":{"data":[0,255,10]}` and an
explicitly projected value as `{"bytes":[0,255,10]}`. This wrapper keeps
measurements and byte fields distinct. Generic JSON results, selected
fields in spilled queries and INDS segment extras still incur JSON costs.

Upgrade readers and recovery tools before the first byte-bearing write.
An older reader can still use a retained compatible generation. Roll back
to that generation or migrate into a separate store before downgrading.
Existing string values are never decoded automatically. To migrate Base64,
decode once at the application boundary, write to a new field or collection
with a bytes policy and check the original payloads before switching.
See the [physical layout](../SPEC.md#32-irb5-decoded-page).

## Immutable snapshot packs

Use Rust `pack_snapshot` or Go `PackSnapshot` with a source directory, a **new file** and a generation. The exporter leases the source, verifies the reachable objects, writes each once, syncs the temporary pack and publishes it without overwriting. It syncs the containing directory on Unix. The writer retains one index entry per distinct object. The report counts logical bytes before the pack index.

Authenticate the entire file before opening it. Keep it immutable for the reader's lifetime. Use Go `OpenSnapshot` or pass `FileStore::open_snapshot_source(path)?` to Rust `CollectionReader::open_snapshot`. Only fixed-generation access is supported. Unix and Windows readers share one file handle per store. Each lookup searches a sorted trailer, reading up to 40 adjacent entries together, and checks the selected object's digest. Internal checks detect damage. They cannot establish who published a pack.

For a host-managed read-only mapping or another positioned I/O provider, use Rust `snapshot_from_ranges(size, fetch)` with `CollectionReader::open_snapshot`, or Go `SearchPacked` with a pre-authorised `io.ReaderAt`. Keep the mapping valid and unchanged throughout use. Rust retains the callback with the reader. Go borrows the source for one synchronous search and transfers at most 1 MiB per callback. Indicis verifies selected objects and copies them into bounded buffers. The host owns mapping, prefetch and file lifetime.

For remote or high-latency readers, Rust `snapshot_from_ranges_with_budget` and `FileStore::open_snapshot_with_budget` take an explicit table budget in bytes. If the complete 80-byte-per-object table fits, the reader loads it in one request. Otherwise lookups use the ordinary windowed search. This is additional memory outside the page pool. The default remains zero.

The experimental IPACK001 format concatenates object bytes, then sorted 80-byte entries containing SHA-256 of the logical name, offset and length as little-endian u64, and SHA-256 of the stored bytes. The last 16 bytes contain the little-endian index offset and eight magic bytes. Prefer directories for incremental publication.

Rust `storage_hints` and Go `InspectStorage` report positioned access support. The optional `device-hints` feature enables Linux queue rotation reporting. Unknown is normal for virtual and remote storage. The result cannot determine latency or durability. It never changes sync policy.

## Deferred range publication

Use `commit_ranges` or Go `CommitRanges` for synchronous edits. For rebuildable input the existing bulk writer buffers operations until a threshold or explicit flush. Unflushed operations are lost on drop.

For an earlier acknowledgement on a plaintext v4 directory, `log_ranges` or Go `LogRanges` syncs one immutable checksummed batch bound to the current root. The encoded log including its checksum must fit within 64 MiB. Recovery merges the batch and verifies the resulting successor. An acknowledgement confirms logging only. A failed merge requires recovery before another writer can start. Keep a compatible binary and sufficient space available.

Use Rust `extend_ranges` or Go `ExtendRanges` to start or extend a pending log. The writer holds an exclusive lease, merges the changes by key and replaces the synced log atomically. Later batches take precedence. Within each batch, deletions win over upserts. All calls use the same committed base generation and reserve a single successor. The 64 MiB encoded limit applies to the merged result. Each extension reads and rewrites the bounded log. Provision memory for the decoded edits and disk space for both copies. Flush regularly to bound the work. Serialise producers when the order of conflicting updates matters. Check the generation and pending edits after uncertain I/O.

Rust `pending_edits(path, expected)` gives a trusted writer a point-in-time view for key lookups. Fall back to a pinned base reader for absent keys and respect tombstones. Protect this unrestricted plaintext view. Committed readers and ranked searches do not include unpublished edits.

For a durable handoff, `journal_ranges` or Go `JournalRanges` writes the changed immutable objects and syncs a pending successor manifest. This reserves the returned generation. Readers continue to see the prior generation. The host calls `recover_ranges` or Go `RecoverRanges` to verify dependencies, publish the successor and remove the journal. Call recovery at startup and after uncertain I/O. It is safe to repeat following publication. With no pending journal it reports the current generation.

Upgrade every writer and maintenance process first. A pending journal blocks new exclusive writers, including collection. The staged manifest API reserves one successor. Protect the entire directory and never copy a journal between stores. Recovery verifies the entire successor and may take time on large collections. This mode defers visibility and adds verification cost. It still performs the range rewrites before returning. Use a host worker to schedule publication and existing budgeted compaction separately.

### Group commit

Use Rust `GroupWriter::open(path, expected, options)` or Go
`NativeClient.OpenGroupWriter(ctx, path, expected, options)` for an existing
local v4 collection. The writer holds the exclusive lease until drop
or close. Overlays and pending recovery are rejected. Existing direct writes
and search defaults are unchanged. Use coordinated indexed commits separately
when external secondary files must be published with a generation.

Set `GroupOptions` explicitly. A starting experiment is eight requests,
1 MiB and a 2 ms delay. Each of the active and waiting groups has its own
limit of 1–65,536 requests and 1 byte–63 MiB of JSON edits before merging.
These limits exclude caller allocations, decoded heap overhead and publication
workspace. Full queues reject submissions. The delay (zero to one minute)
starts once the worker is free. A full group or flush ends the wait early.
The delay does not bound disk time or the wait behind a preceding publication.

- `submit` (Go `Submit`) only admits work to volatile memory. Use this boundary
  for rebuildable data. Wait on each ticket for a receipt. Dropping a ticket
  leaves its edits queued. In Go call `Wait` or `Close` on every ticket.
- `commit` (Go `Commit`) submits and waits. Use concurrent callers or submit
  several tickets before waiting. Sequential blocking calls cannot share a sync.
  Go checks cancellation before admission. Accepted edits run to completion.
- Rust `GroupPolicy::Published` (Go `Journalled: false`) acknowledges the
  published generation. `Journalled` acknowledges the synced edit log first.
  By default the same worker replays, verifies the full successor and publishes it
  before processing the next group. Readers can still see the previous head.
- Rust `GroupPolicy::Pipelined` (Go `Journalled: true, Pipelined: true`)
  adds a checkpoint thread. Once the first root is staged and synced, the
  writer can log and acknowledge a second group during verification and
  publication of the first. Its log is bound to that exact staged root.
  At most two acknowledged generations can await publication. A third group
  waits for the second root to be staged. Each queued or logged group has
  its own request and byte limits. Allow space for both logs, the staged
  root and immutable files.
- Rust `GroupPolicy::Checkpointed` (Go `Journalled: true` with
  `Checkpoint` set) syncs groups separately and publishes several groups
  in one generation. See [checkpoint limits](#checkpoint-limits).
- `flush` (Go `Flush`) waits for publication through all prior admissions.
  Refresh readers afterwards. Rust drop drains and joins, so flush explicitly
  to observe errors. Go `Close` flushes and releases the lease.

A group has one generation. Within each submission records precede deletes.
Across submissions the last edit in admission order wins, including deletes.
Intermediate values have no separate visibility. A publication failure stops
the worker and fails queued tickets. After an error or crash, release the
writer and run `recover_ranges` (Go `RecoverRanges`) before deciding what
to retry. An unobserved receipt can still correspond to durable work.

Pipelined mode reserves `group-root-v1`, `group-even-v1` and `group-odd-v1`.
A marker in `pending-edits-v1` blocks other writers until shutdown or recovery.
Use a pipeline-aware build for recovery, even if the process stopped with
an idle writer. Older builds reject this marker. Recovery completes the
staged generation first, checks the next log against the published root
and verifies each full successor. Recovery can publish the first generation
before reporting a damaged second log. Keep the directory intact and repair
the failure before retrying. Pending-edit views and manual journal extension
are unavailable during pipeline recovery.

#### Checkpoint limits

Use this policy when multiple acknowledged groups can share a visibility
boundary. A group can contain several submissions. By default, every group receives
a durable acknowledgement after its journal segment and descriptor are
synced. The worker merges those groups in admission order at publication.
A later edit can overwrite an earlier acknowledged value before any reader
sees that value. Receipts name the reserved generation and cannot serve as
unique edit IDs.

For example, to allow four durable groups per checkpoint with at most 8 MiB
of encoded journal payload and 100 ms of accumulation time, use the following
policy in Rust.

```rust
indicis::GroupPolicy::Checkpointed {
    batches: 4,
    bytes: 8 << 20,
    interval: std::time::Duration::from_millis(100),
}
```

Use the corresponding options in Go.

```go
indicis.GroupOptions{
    Requests: 4, Bytes: 1 << 20, Delay: time.Millisecond,
    Journalled: true,
    Checkpoint: &indicis.CheckpointOptions{
        Batches: 4, Bytes: 8 << 20, Interval: 100 * time.Millisecond,
    },
}
```

Set 1–65,536 groups, a checkpoint byte budget between the group byte limit
and 63 MiB, and a positive interval up to one minute. The worker starts
the clock after the first sync. It checkpoints on count, bytes, elapsed
interval, flush or shutdown. It may publish early when the next group's
pre-merge size would exceed the remaining space. The interval excludes
time to complete I/O, replay, verification and publication. The byte
limit bounds encoded payload. Decoded records, queue memory, descriptors
and immutable files consume additional space. The default journal uses
immutable segments. The policy supports incremental verification
in both serial and background modes.

For background construction, use `GroupPolicy::AsyncCheckpointed` with
the same limits or set `Pipelined: true` in the Go example above. One
thread constructs, verifies and publishes the sealed checkpoint while
another syncs groups for its successor. Budget for two checkpoints plus
the admission queue and the group being processed. When both slots are
full the producer must wait for publication to release a slot. Prefer
serial checkpoints unless measurements justify the extra concurrency.
Use flush for reader visibility even after receiving a durable receipt.

This mode reserves `checkpoint-a-v1`, `checkpoint-b-v1` and
`checkpoint-root-v1`. The anchor in `pending-edits-v1` binds a published
root to the preceding journal descriptor. A successor references that
descriptor so it can sync before the preceding root exists. Use a build
supporting this format for recovery, including after an idle crash.
Recovery verifies and publishes in order. A damaged second slot can
leave the first published and the writer blocked pending repair.

For a checkpoint spanning at least two top-level ranges, Rust
`GroupWriter::open_parallel(path, expected, options, incremental)` or
Go `CheckpointOptions{Parallel: true, ...}` lets one helper thread build
half the touched ranges. This works with either checkpoint policy.
The final Rust argument enables the same verification contract as
`open_incremental`. Leave it false for full verification.

Parallel construction can use two leaf workspaces and an extra thread
per active checkpoint. The writer joins both halves before the directory
sync and publishes one generation. A failure on either side prevents
publication. Recovery builds serially. One touched range always uses
one worker. Keep the default single worker for scattered writes unless
[measurements on your volume](benchmarks/modular-storage.md#checkpoint-workers)
show a benefit.

For any group policy, `submit_wait` (Go `SubmitWait`) accepts a capacity
timeout from zero to one minute. A blocked producer asks the worker to take
the partial group and waits until there is room. Admission order determines
write order. A timeout leaves the edit unqueued. An oversized request fails
immediately. Waiting callers retain their input, so bound concurrency too.
Go checks context cancellation before the native call. The capacity timeout
controls waiting inside that call. A flush covers submissions already
admitted when it begins.

Use Rust `try_submit_wait` or Go `TrySubmit` for selective retries.
Only `Ok(None)` or `ErrQueueFull` signals transient capacity failure.
Go's `ErrQueueFull` also matches `ErrLimit` via `errors.Is`, so check
the specific error first. Never automatically resubmit a failed receipt.

Rust `stats()` and Go `Stats()` sample the current writer without a flush.
Queue time starts at the first admission of each group. Journal time
includes durable installation and descriptor updates. Stage time covers
construction, verification measures subsequent checks and publication
measures installing the generation. Maximum lag runs from the first
journal sync per generation through durable publication. Unix directory
sync time overlaps these phases. Backlog counts accepted submissions
through completion of publication and cleanup. Queue bytes measure
encoded admission cost. These counters exclude caller-side retries.

Writer statistics include successful `sync_all` calls on files and
directories. For files use `file_syncs`, `file_sync_ns`, `max_file_sync_ns`
and `max_file_sync_kind` (Go `FileSyncs`, `FileSyncNS`, `MaxFileSyncNS`
and `MaxFileSyncKind`). Replace `file` with `directory` for directory
statistics. Directory measurements exclude opening the directory and
remain zero on platforms without directory syncing. A kind is empty
until the first successful sync. Kinds identify object construction
(`objects`), immutable journal segments (`segment`), generation publication
(`publish`), journal or anchor replacement (`replace_log`), other file
creation (`create`), cleanup (`remove`) or other barriers (`other`).

Maxima cover individual calls across the worker threads of this writer.
The two maxima may be from different checkpoints. Totals overlap journal,
object and publication times. Other stores and external maintenance
workers have their own I/O and are outside these counters.

For asynchronous checkpoints, `publisher_wait_ns` (Go `PublisherWaitNS`)
sums time spent handing sealed journals to the publisher. This includes
waiting for the previous slot to retire. During this wait the worker
cannot log another group. Compare this counter with journal and directory
sync times before increasing checkpoint limits. The handoff follows
receipts for the sealed group, so the wait can affect later receipts.

Construction statistics sum time across workers. Routing covers old
range nodes. Leaf reads include decoding and validation. Packing includes
binary encoding, codec work, record block installation and fingerprints.
Object counts and bytes cover newly installed immutable files, excluding
journals and publication markers. Object time includes file sync. These
measurements overlap and can exceed elapsed stage time.

After publishing a segmented checkpoint, the writer removes its segments
and descriptor under one directory sync. The staged root remains a
recovery marker until that sync succeeds. Recovery can finish cleanup
from the published root even when only a subset of deletions persisted.
Generation collection reclaims leftover unreferenced segments once the
recovery markers are gone. See the [sync measurements](benchmarks/modular-storage.md#individual-sync-latency).

#### Inline checkpoint journals

For small checkpoints, Rust `GroupWriter::open_inline(path, generation,
options, incremental, layout)` takes the same arguments as
`open_with_layout`. In Go set `CheckpointOptions.InlineJournal` to true.
This option works with both checkpoint policies, independently of object
packing, verification and parallel construction.

The first group creates a journal. Each subsequent group validates the
previous checksum and predecessor binding, merges edits in admission
order, syncs a replacement and atomically installs it. The same directory
barrier as other journal writes precedes acknowledgement. The byte limit
counts the original submissions even if later edits overwrite them.
Flush still waits for publication. A failed receipt may cover durable work.
Recover before deciding what to retry.

The serial journal uses the existing single-log encoding. Each background
slot can now contain that encoding instead of a segmented descriptor.
Its first 32 bytes are the SHA-256 of the remaining JSON tuple containing
the predecessor binding and coalesced changes. The first slot binds the
published root. A following slot binds the exact previous journal bytes.
Use a recovery build supporting inline slots before enabling background
inline journalling. Recovery recognises each slot independently.

Compare `journal_files` and `journal_bytes` (Go `JournalFiles` and
`JournalBytes`) through flush. These count file installations and encoded
bytes for acknowledged groups, including descriptor replacements.
They exclude publication, retirement and background anchor updates.
Inline mode reduces file syncs but repeatedly decodes and rewrites live
edits. With distinct keys the total bytes can grow quadratically in the
number of groups per checkpoint. Keep the segmented default for large
or long-running checkpoints. See the [journal comparison](benchmarks/modular-storage.md#inline-checkpoint-journals).

#### Adaptive checkpoint journals

Rust `GroupWriter::open_adaptive` accepts the same arguments as
`open_inline`. In Go enable `CheckpointOptions.AdaptiveJournal` and
leave `InlineJournal` false. Both serial and background checkpoints
support this option. Upgrade recovery tools to support inline slots first.

Each checkpoint starts inline unless the first group exceeds 64 KiB.
The writer switches to segments when the current journal length plus
the next group's admitted bytes exceeds 64 KiB. After at least four
groups it also switches if cumulative inline writes exceed three times
the admitted bytes. These are estimates for selecting a format.
Use the checkpoint limits to bound admission. Repeated edits to a few
keys tend to stay inline because they replace earlier values.

On switching, the writer validates the existing journal, merges the
incoming group, syncs one immutable segment and atomically replaces the
journal with its descriptor. Subsequent groups append segments until
publication. All original admissions still count towards both limits.
The next checkpoint makes a fresh choice. Segmented logging remains
the default. Use it to minimise rewrites of large, distinct edits.

Writer statistics count inline receipts in `inline_groups` and switches
in `journal_promotions` (Go `InlineGroups` and `JournalPromotions`).
Compare `journal_bytes` and receipt latency under your workload using
the [adaptive journal probe](benchmarks/modular-storage.md#adaptive-checkpoint-journals).

#### Grouping independent writes

For a bounded offline batch, compute the top-level v4 routing slot with
Rust `indicis::range_root(namespace, id)` or Go `indicis.RangeRoot(key)`.
The Go function returns a slot and an error for invalid keys. The Rust
function accepts borrowed strings and leaves key validation to the writer.
The slot stays constant when leaves split or merge. Use the normal routing
API for the current leaf.

Group independent edits by slot before forming checkpoints when the order
of intermediate snapshots is unimportant. Keep input order within a slot.
An edit that changes a key can touch two slots. Keep both halves together
and preserve dependencies between edits. Reordering such groups solely by
the old key is safe only when their new keys are independent. For online
streams, use arrival order unless the application can prove independence.
Larger checkpoints trade fewer revisits for more buffered data and longer
waits for visibility. The writer never reorders the checkpoint sequence.

A v4 writer can reuse a verified block without encoding it again when
the layout produces exactly the same sequence of unchanged records with
a compatible codec. Incremental journalled writers can also skip fetching
and decoding whole blocks during construction on later visits to that leaf.
Set a fixed block row cap below 4,096 and leave the byte target and
clustering fields unset to use this optimisation. No on-disk changes are
required.

After building a leaf, the writer remembers the last exact key of each
group before sorting its rows by time. The writer checks the routing slot,
immutable leaf identity, codec and grouping policy before using the keys.
If inserts or deletes shift a boundary, the writer decodes affected groups
until they line up again. A possible split, missing metadata or a different
layout takes the full path. The writer retains up to 4 MiB of charged
boundary metadata per lease. Publication still checks the content of every
block referenced by a changed leaf. An unchanged leaf is checked during
construction when the publication walk would skip it. The index is never
used for restart recovery.

Rust `GroupStats` reports `leaf_visits` including revisits,
`leaf_decoded_bytes` for uncompressed input, `leaf_encoded_bytes`
before compression, and `reused_blocks` for skipped encodes. The Go
names are `LeafVisits`, `LeafDecodedBytes`, `LeafEncodedBytes`
and `ReusedBlocks`. Use a matching native library. These counters cover
construction and exclude verification reads. Compare with `object_bytes`
for newly installed object payload, and account for journal writes,
manifest files, pack headers and filesystem overhead separately.
The [range reuse measurements](range-reuse.md) compare input order with
grouping independent edits by routing root. Only reorder work if visibility
and edit dependencies allow it.

| Rust counter | Go counter | Meaning |
| --- | --- | --- |
| `distinct_leaves` | `DistinctLeaves` | Distinct routing slots, capped at 65,536 per lease |
| `untracked_leaf_visits` | `UntrackedLeafVisits` | Visits outside that set after the cap, possibly including repeats |
| `leaf_block_reads` | `LeafBlockReads` | Logical primary fetches during construction |
| `leaf_read_bytes` | `LeafReadBytes` | Stored bytes fetched before outer decompression |
| `leaf_reused_decoded_bytes` | `LeafReusedDecodedBytes` | Decoded bytes that were subsequently reused without encoding |
| `leaf_skipped_blocks` | `LeafSkippedBlocks` | Blocks reused without decoding, included in `reused_blocks` |
| `peak_leaf_route_bytes` | `PeakLeafRouteBytes` | Peak charge for retained boundaries, excluding distinct slot tracking |

See the [burst measurements](benchmarks/modular-storage.md#v4-checkpoint-bursts)
and [reader timings](reader-timings.md) for concurrent workloads.

#### Packed checkpoint objects

Enable packing per writer with Go `CheckpointOptions.Packed` or Rust
`GroupWriter::open_with_layout`. For example, with an existing store and
checkpoint options in Rust, use full verification and one worker.

```rust
let layout = indicis::CheckpointLayout { packed: true, parallel: false };
let writer = indicis::GroupWriter::open_with_layout(path, generation, options, false, layout)?;
```

Packing works with both checkpoint policies and with parallel construction.
Separate files remain the default. Publication requires atomic, same-directory
installation without replacement. Linux and Android use `RENAME_NOREPLACE`,
Apple targets use exclusive rename and Windows uses a non-replacing move.
Unsupported systems and filesystems can fail publication. No fallback creates
a hard link. Keep the store private and use a filesystem with reliable locking.
Directory sync guarantees depend on the OS and filesystem.

Each construction worker batches up to 32 small immutable objects or
256 KiB of encoded payload per pack, plus names, offsets and temporary
buffers. Larger objects stay separate. A worker syncs the complete
`bundle-<sha256>` file and installs it once. It publishes locator pages
after the pack names are durable. The journal, staged root and visible
commit remain separate files. After interruption run normal range recovery.

Upgrade every reader and recovery tool before enabling packing or syncing
to a new directory. Existing loose objects and older packed aliases remain
readable, even after ordinary copying. Switching off packing affects future
writes. Use `export_snapshot` into an empty directory for loose objects or
`pack_snapshot` for one immutable snapshot file.

Collection removes unreferenced logical names. One live member can retain
a whole pack. Compare allocated blocks and logical bytes separately.
Writer statistics count logical objects and payload bytes in `objects`
and `object_bytes`. The `object_files` counter counts payload files,
including one per pack. Locator updates incur additional metadata and syncs.
See [checkpoint packing measurements](benchmarks/modular-storage.md#checkpoint-packing).

##### Moving a committed generation

Flush the writer first if the transfer must include acknowledged journal
edits. Obtain the resolved root digest through a trusted channel. Create a
dedicated private destination on the receiving machine.

```sh
mkdir -m 700 replica
indicis db sync-snapshot source 3 "$DIGEST" replica
indicis db verify replica
```

Rust `sync_snapshot` and Go `SyncSnapshot` accept a readable source directory
or immutable snapshot file. Directory sources need lease access. The walk
checks reusable objects at the destination and copies missing objects before
publishing the commit. A retry still walks and verifies the generation.
A newer destination head or a conflicting commit at the same number stops
the transfer. Keep one source lineage per destination. After uncertain I/O,
verify the destination before serving. A corrupt destination may require
a fresh directory.

For a cross-platform move, stage a fresh generation and close the destination
before copying it. Preserve the entire staged directory including locator
pages and verify the digest at the receiver. Writer locks, reader leases
and unpublished edits belong to the original host. Avoid bidirectional
synchronisation of live directories. The host handles transport, permissions,
writer fencing and routing. Retain old generations until readers drain.

##### Placing hot blocks

A node can store many packs. Rust `cluster_keys` and Go `ClusterKeys` move
the complete primary blocks containing up to 32 requested keys into a pack
at the expected v4 head. The caller bounds encoded scan bytes. The selected
blocks must fit the 256 KiB payload limit. The operation takes the writer
lease and preserves the generation and root digest. Run collection and
bounded compaction separately to reclaim displaced data.

Use `replicate_pack` or `ReplicatePack` for each trusted destination.
Only intact, fully live packs qualify. **Authorise all neighbouring records**
in the selected blocks. Replication stages data only. Keep it out of
collection until a root references it. Sync the complete generation to each
serving directory before routing searches. For read failover across complete
immutable snapshots use `snapshot_replicas`. The host selects hot keys and
replicas and controls failover. There is no automatic cross-node rebalancer.

Batch lookups can combine adjacent physical reads and reuse row offsets
within the existing cache budget. Go `LookupStrings` projects one text field
in key order and distinguishes absent records, absent fields, null and empty
strings. Denied records appear absent. These Go additions require a matching
native build. The published RC3 modules predate them.

##### IOBJ0001 directory format

Only canonical `block-`, `dir-` and `range-` content names can use this
envelope. Each member's filename still ends with the lowercase SHA-256
of its exact stored payload, including any compression. The payload
retains its existing format. An ordinary object has no envelope.

1. Write the eight ASCII bytes `IOBJ0001`, then concatenate the payloads
   in insertion order. The combined payload limit is 262,144 bytes.
2. Append 1–32 entries sorted by the unsigned bytes of SHA-256 of the
   complete ASCII filename. Each 80-byte entry holds that 32-byte hash,
   the absolute payload offset and byte length as little-endian unsigned
   64-bit integers, then the 32-byte SHA-256 of the payload.
3. Append the absolute table offset as a little-endian unsigned 64-bit
   integer and the eight ASCII bytes `IPACK001`. The table ends exactly
   16 bytes before EOF.
4. Legacy lookups validate the table extent and entry count before
   looking up the requested name. Require its interval to lie entirely
   between byte 8 and the table. Check the payload against both digests.

The portable locator maps the 32-byte logical digest plus a one-byte kind
(`block`, `dir`, `range` in order from zero) to a 32-byte pack digest,
offset and length. Both numbers are little-endian 32-bit integers.
The root is `locator-`. A branch starts with `IFAN0002` and has 16 children
named by appending a lowercase hex digit of the logical digest. A leaf
starts with `ILOC0001`. Both store 257 little-endian 16-bit offsets in rows, up to
2,048 sorted 73-byte entries and a SHA-256 checksum of all preceding
bytes. Offsets partition the rows by digest byte at half the prefix
length rounded down. A branch buffers new mappings until full, then
spills the busiest prefixes into children. Children become durable before
the parent drops those entries. Lookups check the parent first and verify
the selected payload digest.
Editors and full directory walks also check page checksums. The locator
is local to a store. Repacking leaves logical names and v4 roots intact.

The executable vector in `backend/objects.rs` constructs the expected
bytes independently for payloads `abc` and `defg` at offsets 8 and 11
with the table at 15. Run `cargo test -p indicis --lib framing_and_independent_members`.

#### Collecting retired files

Collection checks retained snapshots and reader leases before removing
old manifests. The file store syncs the directory after retiring those
manifests and then after each batch of up to 256 unreachable objects.
Directory syncs use the same platform support as single-file removal.
After an error, rerun collection so it can rescan the remaining names.
The encrypted adapter forwards leases and retirement to its inner store.

Custom Rust backends inherit sequential `Storage::retire` calls to
`remove`. An override must make manifest retirement durable before
deleting any referenced objects, including when retrying a failed sync.

#### Compacting checkpoint packs

After generation collection, close the writer and pass a bounded batch
of directory entry names to Rust `compact_packs(path, &names, apply,
cancel)` or Go `CompactPacks(ctx, path, names, apply)`. Stream names with
Rust `read_dir` or Go `File.Readdirnames` to limit work per call. Any
physical bundle name or surviving member selects its pack. Duplicate members within the same
call, loose files, non-object entries and missing names are skipped.
Each supplied name selects at most one pack of up to 32 members.
Deduplication memory scales with the batch. A later directory sweep
can pick up entries missed during concurrent directory changes.

For foreground workloads use Rust `compact_packs_step(path, &names,
max_packs, cancel)` or Go `CompactPacksStep(ctx, path, names, maxPacks)`.
These calls apply changes. A positive budget limits how many partial
packs can be rewritten. Bound the input slice separately to cap the
number of candidate names scanned, including skips. Each replacement
contains at most 256 KiB of payload plus framing. Sync latency varies,
so neither limit guarantees a deadline.

Advance the input slice by `step.consumed` (Go `step.Consumed`) on
success, including when no replacements were necessary. The replacement
counts and lengths are in `step.report` (Go `step.Report`). Retry the
current slice on error and rescan after concurrent changes. Each call
releases the writer lease before returning. Wait between calls when
foreground writes need the device. The [mixed workload probe](benchmarks/modular-storage.md#pacing-pack-compaction)
shows one scheduling policy for independent stores sharing a device.

Use `apply=false` to preview. The report counts selected packs, surviving
members and combined file lengths before and after rewriting. These are
estimates of storage savings. Open handles and legacy aliases can keep
old bytes allocated. The operation takes the exclusive writer lease on a
plain directory. Readers with pinned generations can continue.

The compactor verifies each surviving payload and syncs each replacement
file. It publishes locator edits together for up to 256 partial packs or
2,048 surviving members, whichever fills the batch first. A step boundary
or legacy file can end a batch earlier. Only after publishing the mappings
does it retire the old files and sync the directory. Cancellation or an
interruption may leave equivalent copies. Retry the current slice and
run collection to reclaim unreferenced bundles. No generation changes
and no retired logical name is recreated. The [pinned-reader probe](benchmarks/modular-storage.md#reclaiming-retired-pack-members) checks the generation digest.

To pace background work, measure elapsed time and inspect
`step.locator_bytes`, `step.file_syncs` and `step.directory_syncs` in Rust
or `step.LocatorBytes`, `step.FileSyncs` and `step.DirectorySyncs` in Go.
Directory sync counts are zero on platforms without that barrier.
Older native libraries omit these counters. The Go SDK then reports zeros.
A checkpoint writer also counts locator bytes in its group statistics.

For a step with surviving members, divide the sum of replacement lengths
and locator bytes by the member count to estimate bytes written per live
member. This excludes filesystem metadata and device amplification.
A one-pack budget minimises the number of packs per lease. Larger budgets
let neighbouring replacements share locator edits and syncs. See the
[post-collection measurements](benchmarks/modular-storage.md#batching-checkpoint-pack-relocations).

#### Incremental checkpoint verification

For a long-lived journalled writer on protected immutable storage, use
Rust `GroupWriter::open_incremental` or Go `GroupOptions{Journalled: true,
Incremental: true, Requests: 8, Bytes: 1048576}`. Serial, pipelined and checkpointed
journalling support this option. A published-only writer rejects it.

Opening the writer verifies the entire current generation under the exclusive
lease. For each subsequent checkpoint the verifier compares the staged tree
with its direct predecessor. It skips a subtree only when the content address
matches at the same routing position. Changed branches are checked down to
the leaves, including the full directories, blocks and postings referenced by
each changed leaf. A split or a newly created branch gets checked in full.

Keep the files immutable for the lifetime of the lease. A writer lease excludes
other cooperating writers. It cannot detect external changes or latent damage
in skipped files. Run independent full snapshot checks and use the default
writer when every checkpoint must check all stored data. Reopening pays the
full scan again. Ordinary restart recovery verifies full pending successors
even when the writer used incremental verification. No extra on-disk state
or persisted trust flag is required.

For a previously verified and protected v4 base, Rust `recover_changed_ranges` can skip unchanged top-level range trees before publication. It still verifies whole changed trees and fully verifies an already published successor. Use ordinary recovery when the base could have changed or been damaged. Keep independent full integrity checks.

For concentrated updates, Rust `commit_ranges_with_leaf_rows` or Go `CommitRangesWithLeafRows` can split touched leaves at 1 to 4,096 records while leaving cold regions untouched. Ordinary commits preserve earlier splits. Small targets increase routing depth, directory costs and the initial rewrite. Measure the expected number of future edits before choosing one. See the [hot-key experiment](benchmarks/modular-storage.md#hot-leaves).

## Independent retention limits

Rust `reader.limit_pages(primary, auxiliary)` and Go `reader.LimitPages(ctx, primary, auxiliary)` trim a paged reader and apply separate byte ceilings for decoded records and directory or posting caches. Each can use the remaining aggregate budget up to its ceiling. Zero disables retention for that class. Lazy readers keep their zero aggregate limit. Directory entries also reserve shared pool capacity. Field sidecars use bounded query workspace.

Use paged diagnostics to distinguish directory reads and hits, primary blocks visited, rows examined and decoded bytes. Counts precede authorisation. Only expose them to trusted operators.

## Generation-bound field indexes

For selective paged v4 searches, build a separate file with Rust `build_secondary` or Go `BuildSecondary`. Choose `SecondaryFields` with a keyword field, a numeric field, or both. Use an empty string to omit a field. Choose a destination outside the store directory. The builder needs the exclusive writer lease and a private scratch area in the destination directory. It reads the current generation, checks records and externally sorts compact postings. Each distinct combination of keyword hash, number, leaf and local ordinal costs 28 bytes. Multivalued composite fields can produce a cross product.

Store the resulting digest in trusted publication metadata alongside the field specification. Attach with Rust `reader.attach_secondary` or Go `reader.AttachSecondary`. Attachment reads the file once to check its digest against the resolved generation and specification. Protect the file from modification throughout use. The sidecar contains numbers and hashes of field values and needs the same access controls as the data. Rebuild it for a new generation. A reader drops the attachment on refresh to a different generation.

A paged reader keeps one attachment per distinct field specification. Attaching the same specification replaces its file only after verification. For each eligible index the reader binary searches both ends of the matching interval and chooses the fewest postings. It reads the winning range in groups of up to 256 entries. An exact equality, inclusive numeric interval or conjunction covering all configured fields can restrict candidates. The reader skips unrelated range branches, verifies original values and permissions and uses the ordinary scorer. Missing predicates, disjunctions and oversized candidate lists use ordinary search. Inspect the paged diagnostics field `secondary` to see whether the index was used. This capability preserves normal query ordering.

### Coordinated field file publication

Use Rust `commit_indexed` or Go `CommitIndexed` with an array of `IndexOutput` specifications. Assign fresh immutable destinations per attempt. The writer syncs every requested index before publishing the data head. A failed build leaves the old head visible and may leave orphan outputs. The returned digests follow request order. Keep these digests and paths with trusted publication metadata. Store readers can still scan the committed data if that metadata is missing. After an uncertain commit, check the visible generation and rebuild missing attachments.

For each output, optionally supply the previous-generation file and its trusted digest. The writer checks the binding and reuses postings for unchanged top-level range trees. It processes the whole prior file and sorts and writes a complete successor. This saves decoding unchanged records while retaining the existing file format. Attaching indexes remains explicit and refresh drops every attachment when the generation changes.

## Physical layout and ordered reads

For new file-backed bucket writes, v4 stream imports or subsequent range edits, call Rust `configure_block_rows` or Go `ConfigureBlockRows` on the private store directory with no writer open. The value persists locally. A cap of 128 keeps independently compressed records in smaller groups. The default 4096 restores ordinary packing. Leaf targets still govern routing splits. Smaller blocks can increase directory size, object count, sync traffic and broad scan cost. Measure both mixed updates and queries before changing the default for a collection. Old generations stay readable.

Choose a retrieval method by the required result.

- For ranked queries with exact totals use a field index. The engine still verifies candidates, applies permissions and scores records.
- For known keys build and attach a secondary index with Rust `SecondaryFields::keys()` or Go `SecondaryFields{}`. The optional locator narrows blocks. Reads still verify full keys and preserve duplicates, missing keys and input order.
- For ordered enumeration use `build_cover` or `BuildCover` with a scalar label, a sortable integer and an explicit projection. Missing sort values are skipped. Multivalued sort fields are unsupported. A schema must permit filtering, sorting and any selected fields. Without a projection the view returns identities only. Keep the digest in trusted generation metadata and keep the file immutable. Attach with `attach_cover` or `AttachCover`. After refresh, reattach a matching file. The host owns the permission epoch and must change it whenever permissions change. Go readers require a pre-authorised collection.

For example, after attaching a view ordered by path and line, read a page in Go with

```go
q := indicis.CoverQuery{
    Label: "src/", Prefix: true, From: 1, Through: math.MaxInt64,
    Scope: permissionEpoch, Limit: 100,
}
page, err := reader.ReadCover(ctx, q)
```

Pass a non-null `page.Next` as `q.Cursor` for the next page. Stop at JSON null. Keep cursors private to the reader. A zero limit counts remaining authorised matches without loading projected fields. The page limit is 10,000 and the logical payload allowance is 16 MiB. This path orders by label, number, namespace and ID. It does not produce relevance scores. The extra file duplicates the selected fields and requires rebuilding on generation changes.

For incremental field maintenance, call `build_shards` or `BuildShards` in a trusted, dedicated directory outside the store. Attach with `attach_shards` or `AttachShards`. Rust `commit_sharded` verifies reused files and builds changed roots before publication. Refresh retains verified handles for unchanged roots, validates replacement files and drops an incomplete attachment. Plain range commits remain safe with scan fallback. A reader which dropped its attachment requires explicit reattachment. Retain files needed by old generations and remove unreferenced files through the host retention policy. Protect the entire directory because adjacent checksums cannot authenticate a malicious replacement.

## Segmented logs

For one ordered producer, Rust `append_ranges` and Go `AppendRanges` sync each new batch and replace a small descriptor. Set cumulative byte and batch ceilings to bound replay. A receipt identifies the proposed successor. Checkpoint with `recover_ranges` or `RecoverRanges` before exceeding either ceiling. Replay holds the coalesced edits in memory, so allow for decoded expansion. After uncertain I/O inspect pending state and the published generation before retrying. Recovery is repeatable. Avoid mixing log modes or editing an overlay. Keep scratch and log files private.

Normal readers see committed data. Rust `search_pending_ranges` holds the writer lease, constructs a provisional root and runs paged scoring and authorisation. It may write unreferenced immutable objects. Reserve it for occasional read-your-writes queries. Its provisional generation must never identify cached results. After recovery, ordinary generation collection reclaims orphan WAL segments from interrupted appends. Either pending marker protects all segments. Reserve `wal-` followed by 64 lowercase hex digits and `staged-edits-v1-` followed by 16 alphanumeric characters for the store. Collection also removes interrupted descriptor replacements matching that pattern.

Long ordered reads use per-call windows of up to 12 KiB for offsets and 64 KiB for data. Larger individual values are bounded by the existing row and response limits. Binary search and count-only reads fetch exact keys without projection read-ahead. No covering file conversion is required.

## Byte targets and online repacking

Use Rust `configure_pages(path, &PageLayout { bytes: 65536, cluster: "source".into(), number: "line".into() })` or Go `ConfigurePages(ctx, path, PageLayout{Bytes: 65536, Cluster: "source", Number: "line"})` on a private store with no active writer. The local policy applies to future imports, changed leaves and repacks. It leaves record identity, routing, replica placement and logical leaf targets unchanged. The row cap still applies. Use a zero layout to reset the hints.

The target is an estimate before compression, up to 1 MiB. A larger record can occupy its own block. Scalar strings and numbers group neighbours inside each hash leaf. Missing values sort first and ties retain key order. Existing v4 block verification and codecs apply independently to each group. Packing can reorder records inside a block. Use an ordered view for result ordering. Small targets increase directory and sync work.

To migrate a live store, retain the old generation, configure the policy, then call `repack_range` for one root at a time from 0 through 31. Supply a bounded `RepackBudget` and use each returned generation as the next expected head. Coordinate with other writers and re-read the head on conflict. Verify before retiring pins. Existing v4 readers understand the resulting data. Older writers ignore the new local policy. Reverting the policy affects future writes only.

Rust `update_cover` and Go `UpdateCover` accept the prior generation, immutable file and trusted digest. Keep the previous manifest available. The builder reuses projections under unchanged routing roots, reads changed roots from primary storage and writes a complete new sorted file. Budget for both files and sort scratch. Attach the new digest after refresh.

Paged ranking can join an attached cover and primary locator when both scalar equality and an inclusive number range are mandatory. The planner estimates a locator lookup at 16 sequential entries and chooses the join only for narrow spans within workspace. Other queries use a compatible field index or scan. Diagnostics expose `covering`. All candidates still pass the normal permission, predicate and ranking checks. Missing sort values make a cover unsafe for equality alone. Projection-only scalar and vector columns are skipped during ordinary candidate materialisation. The compressed block itself is still opened, and rich attributes, aggregate queries and external ranking can require additional decoding.

## Host scheduling and admission

- `repack_range` rewrites at most one of 32 top-level v4 slots. Set row, primary input byte, newly written object byte, external sort run and leaf size limits. Directory reads, sort scratch, decoded objects and filesystem overhead need separate headroom. A rejected step leaves the committed head intact. Retrying can reuse completed immutable objects. An oversized slot needs a larger allowance.
- Share a `RangeHeat` per collection. Record measured key costs and call `step` once per interval. Scores halve each successful interval. Hot roots split first and merge only after cooling. The tracker is process-local. Splits reduce update work for distinct keys but cannot distribute a single popular key. To move read traffic for supported partition snapshots, `Placement::promote_replica` stages and verifies selected leaves, changes their local preference and retains fallback locations. The host must publish placement changes, retain pins and retire old locations.
- Rust `MemoryBudget::with_workspace_limit` and Go `NewResourcesWithWorkspace(limits, bytes)` optionally cap concurrent logical reservations for collection searches and key lookups, ordered pages and configured static queries. Keep the same pool across readers. Retention has a separate limit. The reservation is an admission estimate. It excludes result copies in the host, operating system caches and allocator overhead.
- `snapshot_with_read_ahead` accepts a byte-range provider, a table allowance and a forward window of up to 16 MiB. Large reads bypass the window. Set it to zero for exact requests. A host can provide a stable immutable mapping through the same interface. No device-specific setting is required.
- Use `INDICIS_PROFILE=compact scripts/build-purego` for a size-optimised native library. The default remains release. Rebuild the Go assets when using new operations and test latency on the target platform.

## Immutable replica failover

For plaintext v4 packs use the root digest from trusted generation metadata. Supply independent immutable stores to Rust `snapshot_replicas`. The host controls source selection, timeouts and generation retention. Use one snapshot pin throughout the query.

```rust
let sources = vec![
    indicis::FileStore::open_snapshot_source(first)?,
    indicis::FileStore::open_snapshot_source(second)?,
];
let pinned = indicis::snapshot_replicas(sources, generation, &root_digest)?;
let mut reader = indicis::CollectionReader::open_snapshot(
    pinned, generation, options, allow,
)?;
let results = reader.search(&request)?;
```

The wrapper checks the commit against the pin and each retrieved object's bytes against the digest in its name. It retries missing or corrupt data once per remaining source and prefers the last successful source. Cancellation and limit errors propagate immediately. If no verified copy is reachable, the read fails. Keep storage paths and digest selection outside client input. For remote providers use a common callback type with `snapshot_from_ranges_with_budget`, provide exact reads and enforce deadlines in the transport. Failover applies after source construction. A provider that fails before reading the pack footer must be handled by the host.

Use `walk_snapshot` for an unrestricted primary-record audit or offline migration from a pack. It hydrates directory metadata and validates records before passing each to the visitor. Only publish the derived output after the entire walk succeeds. The audit does not perform end-user authorisation.

## High-cardinality paged queries

Exact unique totals and per-hit text frequencies normally need a dictionary of matching text. A broad query can exhaust its workspace even with a small result limit. For non-distinct paged top-hit searches on a collection reader, use Rust `reader.set_frequency_scratch(Some(dir))` or Go `reader.SetFrequencyScratch(ctx, dir)` to explicitly sort matching texts in a private scratch directory. Use `None` or the empty string to restore in-memory counting. Resident readers reject this setting. Distinct searches still use their normal grouping strategy. Queries already using global ranking runs retain that strategy.

The external sort receives half the available query workspace up to 8 MiB per run. This is a logical allowance, excluding merge buffers, input pages, filesystem caches and host copies. The directory must be private because matching text is written in plaintext. Budget for the encoded text of every authorised match, including duplicates, plus overlapping merge runs. Use a filesystem quota if a hard disk ceiling is needed. This option does not charge the analytics offload pool. Insufficient space or an unreadable run fails the query. Repeated-text workloads generally benefit from leaving this option off.

### Refresh and key safety

Live full readers advance the generation only after rebuilding the authorised
view. After a failed refresh they retry the same generation on the next
refresh. A previously authorised view remains searchable only if its keys
are still allowed. Revocation blocks searches until a successful rebuild.
Call refresh after data changes and reopen readers when changing policy
independently of a generation change.

Budgeted v4 readers retain immutable directory and posting entries on
refresh. The new ranges select entries by content name. Old entries still
count against local and shared budgets until eviction or trim. The routing
regression fixture with 32 ranges and one edit measured one directory read
and 31 posting hits after refresh, compared with 32 directory reads and
31 posting reads on a cold reader. Generation zero is invalid when acquiring
or advancing an external reader lease.

Go writes reject malformed UTF-8 before JSON encoding or implicit bulk
flush. A valid replacement character remains a distinct, addressable key.

### Per-key permissions

Use SearchPartitionsWithAccess, SearchPlacedWithAccess or SearchRankedBatchWithAccess with a trusted KeyAccess built by the host. Supply the complete namespace and ID allow list on every request. An empty list denies every key. Native search applies permissions before selecting hits and computing aggregates. Changing the scope, revision or membership expires existing cursors. Keep cursors private. The older methods assume the entire snapshot is authorised.

The allow list is copied and serialised on every call. Account for that memory separately from search workspace. Restricted requests require an updated native library and fail on older builds.

### Ordered scalar columns

After attaching a cover, call `page, err := reader.ReadCoverColumns(ctx, query, []string{"line"})`. Match `page.Columns["line"][i]` to `page.Keys[i]`. The page owns its memory. Each requested column allocates one cell per returned row, so select only the columns needed. MissingScalar and NullScalar are distinct. StringScalar contains decoded text. NumberScalar and BoolScalar preserve their JSON tokens in Text. Parse integer tokens with strconv.ParseInt to avoid floating point rounding.

The reader still transfers the entire attached projection. Use a narrow cover to reduce transfer costs. Structured fields require ReadCover. Both methods share scope, cursor and generation checks.

### Comparing layouts

Replay the same queries and edits against copies of the same generation with different block row limits and page settings. Check result parity before passing the totals to Go's RecommendLayout. Use the number of qualifying candidates and the number of rows examined across the entire replay, counting repeated visits. Record decoder bytes, locator reads in bytes, rewritten bytes and measured peak memory in the same units. A sample with no locator has zero locator bytes.

The calculation gives a byte of rewriting the same weight as a byte of reading or decoding. Replay operations in representative proportions. The result reports candidates per examined row and favours fewer examined rows when byte costs tie. It cannot predict sync delays, caching or tail latency. Check those separately before applying ConfigureBlockRows and ConfigurePages. Existing layouts and explicit overrides stay unchanged.

### Planning packed lookups

For repeated reads of a single immutable generation, give Rust `FileStore::open_snapshot_with_budget` or Go `OpenSnapshot` with `OpenOptions.PackTableBytes` enough space for the sorted directory (80 bytes per object). This allowance is separate from the decoded cache. A zero allowance or a larger table keeps on-demand lookup. A preloaded table lets a key batch read up to 32 consecutive uncached objects in one request, capped at 256 KiB and half the remaining projection workspace. Planning stops at gaps, cached blocks and locator exclusions. Each member retains its own integrity checks. Old packs need no conversion.

For an immutable range provider use Rust `snapshot_with_range_observer` or Go `SearchPackedWithOptions`. Start with zero read-ahead. Test a forward window of up to 16 MiB when per-request latency dominates. Go splits host callbacks at 1 MiB. Hold the object version stable across all reads. The Rust observer reports bytes requested, fetched and prefetched on successful requests including open. Prefetch is the extra data fetched on a window fill. It may serve later reads. In Go instrument the caller's `io.ReaderAt` to count actual requests.

For live paged collections maintain primary locator shards outside the store. Build with Rust `build_shards` and `SecondaryFields::keys()` or Go `BuildShards` and `SecondaryFields{}`. Supply the same specification on every `commit_sharded` or `CommitSharded` to finish changed shards before the new head becomes visible. Retain the old shards while pinned readers need them. Attach with `attach_shards`, `AttachShards` or the Go open option `LocatorDirectory`. Opening with this option rejects missing or invalid shards. Refresh reuses unchanged roots and drops incomplete attachments. Protect the shard directory as trusted data.

```go
keys := indicis.SecondaryFields{}
if _, err := indicis.BuildShards(ctx, path, shards, generation, keys); err != nil {
    return err
}
r, err := indicis.Open(ctx, path, indicis.OpenOptions{
    ReadOnly: true, Residency: indicis.ResidencyBudgeted,
    Budget: 8 << 20, LocatorDirectory: shards,
})
if err != nil {
    return err
}
defer r.Close()
next, rebuilt, err := indicis.CommitSharded(ctx, path, shards, generation, edits,
    []indicis.SecondaryFields{keys})
```

Check the commit error and refresh the live reader before querying the new generation. Shard verification has an opening cost. Reuse readers where possible. Budgeted locator lookups may retain just the selected rows. Selection still checks complete key identities and respects access controls and projection changes. Routing and directory entries can reclaim up to one eighth of the local cache from primary pages during admission, subject to the auxiliary ceiling and shared pool.

Use Rust `lookup_many_with_diagnostics_until` or Go `LookupBytesWithTimings` for trusted diagnostics. Primary reads count single and grouped primary fetches. Encoded bytes count compressed or raw primary objects, excluding directory probes. Grouped blocks count members of multi-block reads. Locator bytes count entry reads during lookup, excluding attachment. Unmatched bytes count fresh decodes of whole blocks yielding no requested key. This is a lower bound on wasted decoding. Operating system caches and filesystem read-ahead can make device traffic differ substantially.

Replay the same operations and verify identical answers before comparing Rust `recommend_layout` or Go `RecommendMeasuredLayout` trials. Include the relevant open, update and maintenance costs in elapsed nanoseconds. Measure peak bytes consistently and include locator maintenance in transfer bytes. The fastest trial within the memory limit wins, with transfer and memory costs breaking ties. The host chooses whether to apply it. Clustered byte-target packing can now end a page at a group boundary once three quarters full. This works within each routing leaf and leaves hash routing unchanged.

Run `cargo run --release --locked -p indicis --example storage_probe -- DIRECTORY 1000` on each target volume. The directory must exist. This uses disposable stores under that directory. The last argument models microseconds per range fetch in memory. Zero disables delay. Compare file and range results separately. The file benchmark uses a warm filesystem cache. See the [qualification notes](../benches/storage-io/README.md).

### Compact ordered covers

For ranked literal searches with an exact equality filter on the primary
text, use a compact cover with label `text`, number `time` and every
field you intend to select. Each record has a timestamp, including the
default value of zero. An optional numeric field could omit matching
rows. With the default literal scorer every equal text has the same
lexical score. The paged reader orders ties by timestamp and identity,
checks scope and permissions on every request, and loads projected
values for the winning page. It still visits the matching keys to count
authorised rows. Check the covering flag and blocks visited in paged
diagnostics. Cover file reads are separate from record block reads.

The reader falls back to ordinary planning for unsupported query shapes,
missing projections or insufficient workspace. Attaching a cover verifies
the whole file, so reuse the reader across searches. Refresh requires a
cover for the new generation.

Use `indicis::update_compact_cover(path, generation, destination, &spec, None, cancel)`
in Rust or `BuildCompactCover(ctx, path, destination, generation, spec)` in Go.
A compact view is a standalone immutable file. Keep the returned digest with
the matching generation and specification. Authenticate that metadata before
opening the view. Attach it using the same API as an ordinary cover.

ICOV0002 keeps a fixed offset entry per row. It stores the ordering number
as a signed little-endian integer. Repeated labels point directly to the
first label of their sorted run. The reader caches the current label during
a scan. Keys remain independently addressable, so a count can skip every
projection. A cold lookup may need extra reads for the shared label.

Projected cells follow the sorted set of selected field names. Missing
fields, repeated labels and inline strings have separate tags. Other
values retain their JSON representation. Page budgets use the original
JSON length so the smaller file cannot admit a larger logical response.

Upgrade all readers before distributing ICOV0002. Existing BuildCover and
update_cover calls continue to write ICOV0001. Both update paths can reuse
either prior format. In Go use UpdateCompactCover to keep compact output.
To migrate back, rebuild with the original writer. Reattach with the new
digest and restart pagination. Keep earlier files until readers release them.

### Sparse ranked reads

A paged reader can cache the records selected by an indexed literal
filter together. For decoded blocks smaller than 64 KiB the selection
can include up to one quarter of the rows. Larger blocks allow up to
one row in sixteen. In both cases the encoded selection and its row
positions must take less than half the original space. The original row
positions are retained and charged to the primary page budget. The
first read still fetches and decodes the original block.
No on-disk change or index rebuild is required.

A cache entry contains full records so later searches can choose different
fields. Every search still checks permissions and filters, computes scores
and selects winners. A request for other rows or a full scan fetches the
original block. Lazy readers stream the original pages. Use smaller physical
pages when the first read is the main cost.

When filters alternate, the reader can keep rows from both selections in
one entry if the combined selection still meets the size and row limits.
For a secondary search, the reader can retain only the block descriptors
that cover the candidate positions in each directory. Each descriptor
keeps its original offset and trigram filter. A new position outside
those blocks causes a directory read. Full scans and primary lookups
still use complete directories.

These descriptors share the auxiliary limit with verified range nodes.
When metadata crowds out selected rows, the reader can
evict directory or routing entries to make room for primary data up
to half the total budget. This is a limit on reclaiming space. Either
class can still use spare capacity within its configured ceiling.
Posting segments stay in place. Use `limit_pages` to set explicit
ceilings and check decoded bytes and misses after several different
queries.
