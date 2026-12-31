# Changelog

## Unreleased

### Changed

- Paged searches over mixed fields now use mandatory literal `contains` filters on `text` to narrow short fuzzy queries and explicit alternatives when the query alone cannot narrow the scan (#253).

## [0.3.3] - 2026-12-30

### Added

- [Durable I/O diagnostics and layout trials](docs/embedded.md#planning-packed-lookups) report primary and locator work, observe range transfers and recommend a measured configuration within a memory limit.
- Go exposes coordinated sharded commits, locator attachment on open, snapshot table budgets and optional read-ahead for range sources.

### Changed

- Packed key batches merge adjacent verified reads when the pack directory is resident. Locator lookups reuse sparse decoded selections. Clustered writers can avoid splitting a group near a page boundary. Existing packs and default search scoring remain compatible.

## [0.3.2] - 2026-12-30

### Added

- [Static BM25F](docs/static-v3.md#combine-field-evidence) combines title, heading and body matches per query token. Enable it per engine in compact and streamed collections. Existing best-field scores and publication defaults stay unchanged. [#248](https://github.com/jmylchreest/indicis/issues/248)
- Go [`search.QueryCompact`](docs/static-v3.md#run-one-query-in-go) builds a temporary native snapshot and runs a named plan in one call. [#249](https://github.com/jmylchreest/indicis/issues/249)
- [Paged v5 collections](docs/static-pages.md#stream-a-collection) accept documents with custom fields one at a time. Rust and Go writers share projections across named engines, fuse scores and publish the manifest last. [#250](https://github.com/jmylchreest/indicis/issues/250)

### Compatibility

- Paged builds now reject any one document or fuzzy term exceeding the [64 MiB expansion budget](docs/static-pages.md#format). This limits scratch usage for exceptionally long IDs and terms.
- Deploy matching native libraries and browser assets before using the new APIs, BM25F or v5. Readers continue to support v1 through v4. Existing sites need no rebuild.

## [0.3.1] - 2026-12-30

### Fixed

- Paged weighted searches can reuse [existing postings](docs/weighted-pages.md#mixed-literal-and-analysed-fields) for literal text alongside fields such as `simple-1`. Selective identifiers and eligible typos avoid a full scan while preserving exact verification, ranking and pagination. No index rebuild is needed. [#246](https://github.com/jmylchreest/indicis/issues/246)

## [0.3.0] - 2026-12-29

### Added

- [Stream ranked imports](docs/stream-import.md) and [publish static v4 indexes](docs/static-pages.md) with external sorting. Ranked generations can exceed four million rows. Static readers in Rust, Go and the browser fetch matching pages on demand.
- [Search across partitions](docs/embedded.md#search-across-partitions) with global ranking and stable pagination. [Place partitions and replicas](docs/placement.md) across file stores and retry verified copies during search.
- [Field indexes](docs/embedded.md#generation-bound-field-indexes), ordered covers and batched key lookups let paged readers narrow matches and return selected fields without loading every record. Rust and Go can store and retrieve opaque bytes directly.
- [Range commits](docs/range-commits.md) rewrite affected ranges and reuse unchanged blocks. [Group writers](docs/embedded.md#group-commit) can acknowledge journal sync or wait for publication. Checkpoint packs reduce file syncs and support bounded, resumable compaction.
- [Move a committed generation](docs/embedded.md#moving-a-committed-generation) between hosts and verify its contents. Local publication, packs and overlays no longer require hard links.

### Migration from 0.2.0

- Existing stores remain readable. Upgrade readers, writers and recovery tools before enabling new layouts, posting formats, codecs or [compact columns](docs/embedded.md#compact-ranked-strings), writing opaque bytes or crossing [four million rows](docs/capacity.md). Existing Base64 strings stay text until the application decodes and rewrites them.
- Rust builds with `default-features = false` can enable `standard` to keep all modules without ranked codecs. Update exhaustive matches for `Value::Bytes` and `Kind::Bytes` and account for `Record.blobs` and `ResourceUsage.collections` in struct literals and patterns.
- Use a matching [Go native library](docs/go-platforms.md). Switch unkeyed literals for `OpenOptions`, `Record` and `ResourceUsage` to keyed fields.
- `Automatic` ranked readers now stay paged even on v1 stores. Choose `Full` explicitly for resident acceleration. [Static query limits](docs/static.md#query-input-and-errors) apply across Rust, Go and the browser. Browser callers should handle `RangeError` for excessive input or fuzzy expansion.

## 0.3.0-rc.8

### Compatibility

- RC8 carries forward the RC7 storage and search changes. The on-disk formats and public APIs are unchanged from RC7.
- The [static search guide](docs/static.md#give-titles-or-headings-more-weight) explains how to prioritise titles in v2 and v3 collections while keeping result cards intact.

## 0.3.0-rc.7

### Added

- Go `SearchWithTimings` and `LookupBytesWithTimings` separate [reader wait and execution times](docs/reader-timings.md) and return the pinned generation and counters from the same call. Rust readers expose per-batch projection diagnostics. [#239](https://github.com/jmylchreest/indicis/issues/239)
- Rust `configure_compact_columns` and Go `ConfigureCompactColumns` enable [block-local IRB7 string compression](docs/embedded.md#compact-ranked-strings). Upgrade readers and recovery tools before opting in. Existing stores retain their write format by default. [#234](https://github.com/jmylchreest/indicis/issues/234) and [#235](https://github.com/jmylchreest/indicis/issues/235)
- Go applications can select raw, LZ4 or gzip writes with a compatible native build. [Release tooling](docs/go-platforms.md#choose-ranked-codecs-in-a-go-application) now stages optional ranked-codec modules alongside the minimal modules. [#236](https://github.com/jmylchreest/indicis/issues/236)
- [Index-only field investigation](docs/index-only.md) documents the values needed to reproduce exact hits, scores and spans. Projection permissions continue to control retrieval. [#237](https://github.com/jmylchreest/indicis/issues/237)

### Fixed

- Forced compaction converts directory codecs even when the primary blocks already use the requested codec. The object adapter preserves reader leases during collection.
- Resident refresh rechecks immutable blocks when their bucket changes. Detached bucket compaction honours local row limits and column settings.

### Changed

- Incremental journalled v4 writers remember [fixed-row block boundaries](docs/range-reuse.md) during a lease so repeated scattered edits can skip decoding unchanged blocks. Rust and Go `GroupStats` expose visits, fetches, bytes and skips. [#238](https://github.com/jmylchreest/indicis/issues/238)
- Reopened durable search writers cache key fingerprints for unchanged blocks within the existing budget. Later edits can skip a read when the block stays in the same bucket and none of its keys match the edits. [#232](https://github.com/jmylchreest/indicis/issues/232)

### Migration

- Use a matching RC7 native build for the new Go operations and counters. Update exhaustive Rust patterns and unkeyed Go literals for `GroupStats`. Upgrade all readers before enabling compact columns or a new write codec.

## 0.3.0-rc.6

### Added

- Store opaque fields with Rust `Record.blobs` or Go `Record.Blobs`. A `bytes` policy enables explicit projection. Go `LookupBytes` returns owned byte slices in key order. Range imports and journals carry the payload as raw bytes.

### Migration

- Upgrade readers, writers and recovery tools before writing opaque fields. They require IRB6 pages and binary journal frames. Existing data stays readable. Existing Base64 strings retain their original type until the application decodes and rewrites them.
- Update exhaustive Rust matches for `Value::Bytes` and `Kind::Bytes`. Use `Record::new` or defaults for new fields and update exhaustive Rust patterns and unkeyed Go literals for `Record`, `GroupStats` and `PackCompactionStep`.

### Changed

- The Go SDK and examples pin all five `v0.3.0-rc.6` native modules.
- Checkpoint pack compaction batches locator updates and retirement syncs across packs. Bounded steps report locator bytes and file and directory sync counts in Rust and Go. Writer statistics also report locator bytes. [#231](https://github.com/jmylchreest/indicis/issues/231)

## 0.3.0-rc.5

### Changed

- The Go SDK and examples pin all five `v0.3.0-rc.5` native modules.

### Fixed

- Opening a full group of 256 disjoint history segments now reuses the existing indexes. This avoids rebuilding cached history before the first query.

## 0.3.0-rc.4

### Added

- [Portable generation sync and hot block placement](docs/embedded.md#moving-a-committed-generation) verify reachable objects and support staging complete packs on multiple hosts.
- Go `LookupStrings` returns a single projected text field in key order with a binary response. New Go operations require a matching native build.

### Changed

- The Go SDK pins all five `v0.3.0-rc.4` native modules. Applications can use portable storage and `LookupStrings` without a workspace override.

- Stream imports write length-delimited scratch records and merge up to 16 runs at once. Resident and durable imports retain last-write-wins semantics (#225).

- Paged searches retain more sparse candidates across alternating queries. A single broad scan can no longer immediately replace a cached subset with a full page (#227).
- Paged weighted searches reuse sparse candidates and verified row offsets within the reader budget. The block row cap now applies to new file-backed bucket writes as well as range writes.

- Local publication, checkpoint packing, overlays and secondary shard installation no longer require hard links. New overlays copy their reachable base. Upgrade readers before enabling the portable layout. Existing stores remain readable.
- Paged primary reads can group adjacent blocks and cache exact row offsets within the reader budget.

- Budgeted v4 point and batch reads reuse verified routing pages within the existing auxiliary cache limit (#220).
- Warm v4 point projections can skip unrelated cached binary pages using budgeted key hints. Pages warmed by batches can gain hints on the first point read if space remains. Positive candidates still require an exact match (#222).

## 0.3.0-rc.3

### Changed

- Rust and Go [bulk writers](docs/bulk-writes.md) keep independent deletes and upserts in the same batch. An upsert following a pending delete of the same key still starts a new batch.

- Version four checkpoints can reuse verified, unchanged record blocks during leaf rewrites. Rust and Go expose [routing hints and checkpoint counters](docs/embedded.md#grouping-independent-writes) for tuning mixed updates.

- The Go SDK pins the five `v0.3.0-rc.3` native modules so applications can use the new storage features without a workspace override.

- Native library publication now checks the staged Go modules on Linux and Windows and requires a matching dry run manifest before publishing all five platform tags atomically.

### Fixed

- Cross-compiled Darwin libraries omit machine-specific debug paths before the linker computes the build UUID.

## 0.3.0-rc.2

### Added

- Paged readers can rank exact text matches from a [compact cover](docs/embedded.md#compact-ordered-covers) ordered by text and time. They check permissions before counting and decode projections only for the returned page.
- Release qualification now exercises upgrades from v0.2.0, interrupted checkpoint publication and collection, and restricted queries with legacy libraries.

### Fixed

- The native library workflow accepts numbered release candidates. The testing bundle links omitted documentation to its source revision.

## 0.3.0-rc.1

### Added

- Rust and Go can build [compact ordered covers](docs/embedded.md#compact-ordered-covers) with direct key access and shared labels. Existing writers keep their original format.

- Go callers can [compare measured block and page layouts](docs/embedded.md#comparing-layouts) under a memory budget.

- Go readers can [decode ordered scalar columns](docs/embedded.md#ordered-scalar-columns) without constructing a field map per hit.

- Go partition, placed and ranked batch searches accept [per-key permissions](docs/embedded.md#per-key-permissions).

- Rust and Go group writers report counts, cumulative times and the slowest individual file and directory syncs with their operation kinds.

- Rust and Go callers can [limit pack compaction](docs/embedded.md#compacting-checkpoint-packs) by replacement count and resume between foreground writes.

- Rust and Go writer statistics report time waiting to hand asynchronous checkpoint journals to the publisher.

- Rust and Go checkpoint writers can [select the journal format adaptively](docs/embedded.md#adaptive-checkpoint-journals) and report inline groups and promotions. Segmented journalling remains the default.

- Rust and Go writers can [coalesce small checkpoint journals](docs/embedded.md#inline-checkpoint-journals) before each durable receipt and report journal file and byte counts. [Pack compaction](docs/embedded.md#compacting-checkpoint-packs) can reclaim retired members after collection without changing generation identities.

- Rust and Go checkpoint writers can [pack small immutable objects](docs/embedded.md#packed-checkpoint-objects) into shared files to reduce file syncs. This opt-in layout requires hard links and updated readers. Writer statistics distinguish physical files from logical objects.

- Rust and Go [checkpoint writers](docs/embedded.md#checkpoint-limits) can build two independent ranges concurrently. Writer statistics now report routing, leaf reads, encoding, compression and immutable file sync costs.

- Rust and Go group writers can [journal the next checkpoint during construction](docs/embedded.md#checkpoint-limits), distinguish queue pressure from oversized requests and report write timings and backlog.

- Rust and Go group writers can [publish multiple durable groups together](docs/embedded.md#checkpoint-limits) with batch, byte and time limits. Producers can wait for queue capacity with a timeout.
- Rust and Go journalled group writers can [verify changed range paths](docs/embedded.md#incremental-checkpoint-verification) after checking the full base once under the writer lease.
- Rust and Go v4 writers can [group concurrent edits](docs/embedded.md#group-commit) with a bounded queue and wait for journal sync or publication. Optional pipelining lets the next group sync during verification of its predecessor.
- Rust and Go can [size and cluster v4 pages](docs/embedded.md#byte-targets-and-online-repacking), refresh ordered covers from unchanged roots and share a workspace limit across readers. Full readers accept an explicit decoded input limit.
- Ordered covering reads buffer offsets and data. Go requests framed field values and accepts older JSON replies.
- Paged ranking can use a selective ordered cover with a key locator. Candidate decoding skips unrelated scalar and vector allocations before projecting winners.

- Rust and Go collection readers can [sort frequencies in private scratch](docs/embedded.md#high-cardinality-paged-queries) for broad non-distinct paged queries.
- Rust readers can [retry verified immutable reads across replicas](docs/embedded.md#immutable-replica-failover) and audit pinned snapshots without listing storage objects.
- [Qualification probes](docs/benchmarks/modular-storage.md#persistence-qualification) exercise disk exhaustion, server loss, large sharded imports and exhaustive record checks.

- Rust and Go now support [configurable compressed blocks, key locators, sharded field files and ordered covering indexes](docs/embedded.md#physical-layout-and-ordered-reads) for v4 stores. Existing packing remains the default.
- [Segmented range logs](docs/embedded.md#segmented-logs) support durable batches between checkpoints. Rust can search a private pending view.
- Rust adds bounded root repacking, heat-driven maintenance, verified replica promotion, shared query admission and packed snapshot read-ahead. Local Go builds can select a compact native profile.

- Paged searches share the compact string dictionary with timeline indexing to track exact text frequencies in less workspace. Local Go library builds can select resident engines and device hints independently. The standalone Rust durable module omits flate2 unless gzip or another module needs it.
- Rust and Go can [commit matching field indexes](docs/embedded.md#coordinated-field-file-publication), reuse unchanged postings and plan across several attached indexes. Place field outputs outside the store directory to avoid collisions with storage metadata.
- [Grouped range edits](docs/embedded.md#deferred-range-publication) support durable coalescing and optional smaller leaves for hot updates. Rust adds a pending key view and recovery against a verified base.
- Rust pack readers can preload the immutable object table within a separate [byte budget](docs/embedded.md#immutable-snapshot-packs).

- Paged readers can [limit primary and auxiliary pages separately](docs/embedded.md#independent-retention-limits) and report directory activity and rows examined.
- [Field indexes](docs/embedded.md#generation-bound-field-indexes) narrow exact keyword, numeric and composite filters on paged v4 generations.
- [Deferred range publication](docs/embedded.md#deferred-range-publication) reserves a single durable successor for explicit verification and recovery in Rust and Go.
- [Immutable packs](docs/embedded.md#immutable-snapshot-packs) combine a verified generation into a single file. Rust and Go also report advisory storage capabilities.
- [Stream imports](docs/stream-import.md#tune-initial-leaf-size) can create smaller initial leaves to reduce bytes rewritten by scattered edits. Rust, Go and the CLI keep the existing default.
- Lazy, budgeted and full readers can [project records by key in batches](docs/embedded.md#read-a-record-by-key) from a pinned v4 binary snapshot in Rust and Go.
- [Native builds](crates/native/README.md#ranked-storage-codecs) can opt into LZ4 and gzip with the `ranked-codecs` feature. Standalone builds keep their current default.

- [Static readers](docs/static.md#query-input-and-errors) enforce analysed query budgets across Rust, Go and the browser. Browser queries report excessive input and fuzzy expansion with `RangeError`.
- [Ranked writers](docs/capacity.md#ranked-record-and-frame-boundaries) split oversized blocks before storage, check compressed frame sizes and build repeated fragment masks once per uniform group of 64 rows.

- Rust callers can select search-only, static, segment and durable builds. Rust and native builds can choose resident trigram, equality and term engines independently. Rust, Go and the CLI report compiled modules. Codec-free Rust consumers can enable `standard` to retain all modules.
- Database administrators can [walk live records](docs/embedded.md#walk-live-records-for-offline-migration) in Rust and Go without collecting all decoded rows in memory.

- [History batches](docs/segments.md) can rotate before a frame fills. Appends repack layers automatically. Recent and ranked searches can combine more than 256 partitions, and recent searches can page past 10,000 hits.

- Rust, Go and CLI callers can [page ranked batches](docs/ranked-batch.md) across query, hit and explanation windows. Large rankings and statistics can spill to temporary disk. Partition searches stream v4 routing pages. Binary paged readers support grouping, statistics, frequency, hybrid scoring and explanations.

- Rust, Go and CLI callers can [stream ranked imports](docs/stream-import.md) into v4 storage and search by page. Rust and Go can also stage resident snapshots beyond four million rows. Large batch loads use temporary disk space. Automatic ranked readers now stay paged even for version 1 stores. Request full residency explicitly.

- Rust, Go and CLI publishers can [stream static v4 indexes](docs/static-pages.md) with external sorting and paged manifests. The Rust, Go and browser readers fetch matching pages on demand.
- [Ranked range upgrades](docs/range-commits.md) stream legacy file roots and private overlays. Lazy and budgeted readers now traverse version 4 routing pages during search.

- Rust, Go and CLI writers can [publish weighted postings](docs/weighted-pages.md) exceeding 64 MiB per bucket using opt-in IMFP3 pages. Upgrade readers and maintenance tools first.
- Rust, Go and CLI hosts can opt into [version 4 range commits](docs/range-commits.md) to page ranked routing metadata and edit only affected ranges. Upgrade all storage tools first.
- Rust, Go and CLI hosts can [describe and verify retained snapshots](docs/snapshot-contract.md) with versioned object references, checked lengths and reader capability negotiation.
- Rust, Go and CLI hosts can [place ranked partitions across file stores](docs/placement.md), cap replica transfers and retry verified copies during search.
- Rust, Go and CLI users can [search retained partitions](docs/embedded.md#search-across-partitions) with bounded workers, exact global ranking and stable continuations. Optional root summaries skip irrelevant directories and require upgraded readers.
- Rust, Go and CLI users can create [private overlays](docs/embedded.md#private-overlays) on a shared plaintext snapshot, edit them independently and export a standalone generation.
- Rust, Go and CLI writers can inspect, split and merge [ranked partitions](docs/embedded.md#adaptive-partitions). Upgrade all storage tools before opting into version 3.
- Added a [Rust recovery example](docs/segments.md#rebuild-a-timeline-from-an-encrypted-journal) for encrypted journals with disposable timeline caches.
- Rust, Go and CLI users can export a ranked generation, reuse verified objects on subsequent exports and verify a copy independently.
- Rust and Go readers can open a fixed, caller-retained generation without listing the store or writing a lease.
- Go writers can defer resident construction until search, pin or refresh to reduce memory during ingestion.
- Rust and Go bulk writers buffer ordered changes and return the generation after each flush.
- Rust and Go collection readers can return planner diagnostics alongside results. Weighted literal searches can use disk-backed trigram postings to reduce record decoding.
- Go bulk writers can overlap one commit with the next batch. Rust and Go writers can publish missing posting buckets incrementally.

### Changed

- Budgeted ranked readers can [retain sparse records](docs/embedded.md#sparse-ranked-reads) from small and large pages, reclaim directory space for selected records and reuse verified routing nodes and selected block descriptors across filtered searches.

- Segmented checkpoints [share a directory sync](docs/benchmarks/modular-storage.md#individual-sync-latency) when retiring journal segments and their descriptor after publication.

- File collection [batches directory syncs](docs/embedded.md#collecting-retired-files) for unreachable objects after retiring manifests.

- Range commits [share a directory sync](docs/benchmarks/modular-storage.md#write-latency-under-storage-contention) across immutable objects before publication. File syncs and the final publication sync remain in place.

- External sorting reuses encoded records between runs and streams the final merge. Truncated runs fail verification.

- Ranked imports [reuse common text prefixes](docs/benchmarks/skew.md#shared-prefix-optimisation) when indexing records with varying suffixes. Existing indexes and readers remain compatible.

- Durable ranked generations can exceed four million rows. Upgrade all readers and maintenance tools before crossing that boundary. See [capacity and resource limits](docs/capacity.md).
- Writers retire fingerprints for replaced blocks and stream weighted posting pages to reduce memory use.

- Deferred Go writers reuse one OS thread for commits to reduce native memory growth during imports. Close the writer to release the worker.
- Durable writes skip disjoint immutable blocks. Collection verifies retained generations one bucket at a time to reduce peak memory.
- Paged searches skip record allocation when a required literal is absent from the decoded page.
- Large weighted posting lists now use independently verified pages so selective queries can skip unrelated data. Upgrade readers before publishing IMFP v2.

### Fixed

- Gate crate publication on verified native archives and packaged runtime tests for the release commit. Pin the GitHub SSH host key for native module publication.

- Preserve authorised full snapshots across failed refreshes and reuse immutable v4 directory and posting caches. Reject zero-generation leases and malformed UTF-8 in Go edits before admission.

- Encrypted stores now honour external reader leases during collection.

- Generation collection now reclaims unreferenced segmented journal payloads and interrupted descriptor staging files after recovery.

## [0.2.0] - 2026-12-25

### Added

- Opt-in ephemeral disk offload for budget-bounded `Resident` derived chunks (`OffloadPool`, `SpillHandle`, `ISPL` v1 codec, `Resident::with_offload`, and Go `purego` diagnostics parity).
- Opt-in private workspace spill for bounded broad-query analytics in `PagedReader` (`PagedReader::with_spill`, exact associative merge, budget refund on flush, and quota enforcement).
- Threshold-gated multi-level content-addressed directory tree (`IDRN` v1 internal nodes above 64 blocks per bucket, fanout 32, OR'd trigram blooms, copy-on-write deduplication, GC reachability, and per-node cache accounting).
- Content-addressed disk-backed inverted posting segments (`IPST` v1/v2 with explicit `FLAG_HAS_TRIGRAMS` header flag, 128-doc delta-varint blocks, skip tables, `ceil_f32` block-max upper bounds, exact substring/infix and trigram intersections, `Manifest::postings`, incremental `Database::publish_postings`, compaction invalidation, `posting_cache`, and Go `(*Database).PublishPostings`).
- Lock-free multi-process read-only open mode (`FileStore::open_readonly`), Windows-safe `.lock`/`.gen` sidecar `ReaderLease`, stale-lease reaping, GC retention of leased generations, `PagedReader::with_lease`/`set_lease`, `CollectionReader::with_lease`, native and Go `OpenOptions.ReadOnly`, and `docs/host-store-leases.md`.
- Externalised Go native libraries into per-platform modules at `github.com/jmylchreest/indicis-go` (`native-release.json`, `scripts/package-purego --check` SHA-256 verification, scratch `go.work` CI workflow).

### Fixed

- `Terms` dictionary prefix expansion now enforces `PER_TERM_LIMIT = 256` per AND factor instead of discarding the entire query restriction, eliminating the wide-prefix tail-latency spike on identifier queries while keeping OR branches exact.
- Eliminated the `open()`-to-`acquire_lease()` race window on read-only native opens by acquiring the lease before reading the manifest.
- Fixed trigram key deduplication in `intersect_trigram_and` to use `sort_unstable` + `dedup`.

## [0.1.0] - 2026-12-24

### Fixed

- Paged durable readers now cancel queued Go calls without blocking on native locks, skip trimming on cancelled requests, validate pages before caching or evicting, retry shared-pool claims under contention, group winner projections per block, and attach a fallback Go finaliser.
- Go now sends the explicit automatic mode flag when opening pooled readers with on-demand retention.
- Guarded `IDIR` v1 directory decoding against forged huge counts before pre-allocation, enforced combined `dir_bytes` and primary block cache accounting within `PageOptions.cache`, and removed an `expect` from static residency eviction.

### Changed

- Rewrote `README.md` with the multi-language architecture overview, modular engines, comparison table, consumer links, and containerised benchmark results (`benches/results/container-tantivy.jsonl`, `benches/results/residency-ratios.jsonl`).
- Updated `docs/residency-architecture.md` with the capability matrix and completed `#77` increments.
- The static publication matrix checks Rust, purego and JavaScript results together. Rust and Go also compare cache accounting at six memory budget ratios.
- Limited single-stage static queries can stream sorted postings. Resident token indexes support unanchored OR and trigrams can prune long fuzzy alternatives.
- Static ranking reuses document lengths and filter results across matching terms and skips unused fusion explanations.

### Added

- Unified `CollectionReader` (`Residency`: `Lazy`, `Budgeted`, `Full`, `Automatic`) and `OpenOptions` in Rust and Go `purego` (wired through native `open_unified` with `Generation`, `Refresh`, `Trim`, `Revoke` and `page_stats`).
- `ResidentOptions::all`, `ResidentOptions::with_engines`, `Database::resident_with`, and Go `AllResidentEngines` / `AllResidentOptions`.
- Mutable `PagedReader::refresh()`, `PagedReader::generation()`, bounded `IDIR` directory page caching with corrupt-commit preservation, and Go `Generation` / `Refresh` parity.
- `IDIR` v1 content-addressed directory pages, `commit` v2 manifests, lazy per-bucket streaming in `PagedReader`, and Go `Database.PublishDirectory` via `purego`.
- Exact `syntax`, `analyser`, `fuzzy`, `subsequence`, multi-field weights, highlight spans and filtered/projected vector-only queries in `PagedReader`, with workspace accounting for analytics, projection and spans.
- Rust and Go can stream exact literal and vector searches from a committed database with configurable primary page retention and query workspace.

- Rust and Go [resource pools](docs/budgeted-static.md#separate-retention-and-static-query-budgets) can separately cap static cache and resident acceleration, reserve static query input and result bytes, and report live charges.

- Go host views support budgeted acceleration across incremental publications with `ConfigureHost` and `HostMemory`.
- Rust and Go static readers coalesce concurrent object loads and can share a retention budget with other readers and resident indexes.
- [Automatic static residency](docs/budgeted-static.md#let-the-reader-choose-retention) selects lazy, budgeted or full retention within a caller-supplied cache limit. Rust and Go expose effective mode, pinned charges and cumulative decoded bytes.
- [Static identifier analysis and pre-ranking metadata equality](docs/static-v3.md#search-code-and-filter-by-metadata) work across Rust, Go and JavaScript. Rust callers constructing experimental `StaticCollection` literals must add `equality: vec![]` to keep the previous behaviour.
- [Budgeted static readers](docs/budgeted-static.md) retain decoded objects across Rust and Go queries. Go can read immutable snapshots from a filesystem or a host object loader.
- Go treats a typed nil `map[string]any` query filter as omitted. Allocated empty predicates remain invalid.

- [Compact v3 collections](docs/static-v3.md) share projections and metadata across engines. Rust, Go and JavaScript readers also read existing v1 and v2 publications.

- Rust `publish_collection` and Go `search.BuildCollection` publish [experimental v2 plans](docs/composition.md#publish-a-collection) with one shared set of cards and optional passages. Fields can score titles, bodies or custom text keyed by document ID.

## [0.0.10] - 2026-12-22

### Breaking changes

- Removed `go/search/browser`. Go publishers now import `github.com/jmylchreest/indicis/embed/go` as `assets`. Replace `browser.Bytes()` with [a bundle of files](docs/browser.md#embed-in-a-publisher) from `assets.Standalone()` or `assets.FromManifests`. Native indexing and queries stay in `go/search`.

### Changed

- JavaScript readers now let the browser or custom `fetch` schedule independent shard and result card requests without a four-file batch limit.

### Added

- Both JavaScript readers expose lazy text tools, match ranges and terms, query and resource hooks, result callbacks, reader inspection and cache lifecycle methods. TypeScript declarations cover both package entry points.
- Rust, Go and the CLI now query the same experimental v2 static plans as JavaScript, including best-field ranking and four fusion rules. Existing v1 searches use the default plan.
- CI benchmarks fusion and federation and reports ranking quality separately for the Rust, Go and JavaScript readers.
- Rust, Go and JavaScript can fuse engine rankings within a collection and interleave independent collections with per-engine score contributions.
- Added a modular browser reader, independent Go and Rust asset packages, and a runnable example for BM25, experimental best-field ranking and reciprocal rank fusion.
- Bun builds and validates the browser modules and their embedded copies, serves the demo and runs the browser benchmarks.

## [0.0.9] - 2026-12-22

### Added

- Rust and Go benchmarks compare scan, trigram, terms and equality plans on shared synthetic data and verify durable recovery.
- Rust and Go resident collections support engine discovery, per-query plan selection, explanations, optional diagnostics and budgeted trigram, equality and analysed-field indexes.
- Go `NativeClient.OpenChunked` loads collections above 64 MiB in bounded frames with a final publication check.
- Paired Rust and Go synthetic benchmarks check exact search results against a scan before comparing timings.
- GitHub Actions compares Rust and Go search benchmarks with the previous release on one runner and retains the measurements.
- Resident collections can share memory limits, choose sparse execution by selectivity and cancel active Rust work from Go contexts.
- Rust and Go support per-field trigram selection and optional analysed term postings.
- Go callers can publish host revisions, commit durable edits, pin snapshots and schedule bounded compaction.
- Go callers can use `Database.CompactIfNeeded` to skip rewrites below a minimum estimated saving.
- Search supports optional ordered subsequences, per-hit explanations and indexed path, presence and range filters.

### Changed

- Go history scans avoid redundant checks for the first authorised key.
- Resident ranking borrows pooled rows and sparse attributes. Refresh reuses prepared analysis and postings for unchanged authorised chunks.
- Native calls reuse callback tables and avoid reflective argument packing for the v1 call.

### Fixed

- Windows amd64 now registers native buffer callbacks with the return type required by the Go runtime.

## [0.0.8] - 2026-12-21

### Added

- Go callers can use `Index.SearchChecked` and `search.AnalyseChecked` to handle binding errors explicitly. Use `errors.Is(err, search.ErrLimit)` to detect search resource limits.
- Go indexes, readers, segments and history views now support explicit, idempotent `Close`. Both Go packages expose `ErrClosed`, `ErrInvalid`, `ErrLimit` and `ErrUnavailable` for use with `errors.Is`.

### Fixed

- Re-emitting a reopened publication preserves the passage directory and its text windows. Static publication rejects invalid UTF-8 document IDs.
- Appending a history segment transfers only new groups and the positions of superseded keys. Existing key blocks remain shared until compaction.

### Changed

- Go now [embeds Rust through purego](docs/embedded.md#embedded-rust-with-cgo-disabled) for static search, ranked batches and history candidates. Supported builds use Linux with glibc or macOS on amd64 and arm64, or Windows on amd64. No CGO or build tags are required. Upgrading the static publisher can change content-addressed filenames.
- The zero-value Go client runs in process. An explicit CLI path retains subprocess cancellation.

## [0.0.7] - 2026-12-21

### Added

- Go callers can [stream history candidates in pure Go](docs/segments.md#go-history) with the same prefix, subsequence and execution visibility rules as Rust.

## [0.0.6] - 2026-12-21

### Added

- Rust callers can use [`Segments::candidates`](docs/segments.md#rank-shell-history) to stream every eligible execution for literal prefixes or narrow ordered subsequence searches before ranking.

## [0.0.5] - 2026-12-21

### Fixed

- Browser results select passages using fuzzy matches. Pass [`hit.match`](docs/static.md#highlight-fuzzy-matches) to the formatting helpers for matching highlights and counts.

### Added

- The Rust library can be packaged independently for crates.io. Stable release tags trigger [publication checks](CONTRIBUTING.md#publish-a-release), including all-feature tests of the extracted crate.

## [0.0.4] - 2026-12-21

### Added

- Go publishers can set [`SkipOversizedPassages`](docs/static.md#matches-beyond-the-preview) alongside `Passages` to keep full ranking and a preview for bodies over 1 MiB. Other pages retain their passages.

## [0.0.3] - 2026-12-21

### Added

- Rust, Go and JavaScript support [Unicode 17 analysers](docs/static.md#unicode-matching). Choose `simple-2` for NFC and case folding or `simple-2-full` for expansions such as ß to ss. Existing publications default to `simple-1`.
- Go can open [lazy static readers](docs/static.md#loading-shards) with `OpenLazy` or select either mode with `OpenWithMode`. Rust and Go expose initial posting paths. Browser readers can prefetch them with cancellation.

- Browser readers can opt into [multi-term snippets](docs/static.md#multi-term-snippets) with `snippetStrategy: 'coverage'` or `'density'`. The default remains `'first'`.

### Changed

- The Rust workspace and fuzz targets now require Rust 1.89. File leases use the standard library. The separate Kingfisher adapter still requires Rust 1.99.
- Updated LZ4, Zstandard, hashbrown and RustCrypto dependencies. The encrypted storage tests now open an object generated by 0.0.2.

## [0.0.2] - 2026-12-21

### Added

- Go publishers can embed the matching JavaScript reader with [`browser.Bytes()`](docs/static.md#browser).
- Publish [optional passages](docs/static.md#matches-beyond-the-preview) from Rust or Go for matches beyond the short preview.
- Open independent history blocks with [`Segments::from_disjoint`](docs/segments.md#reopen-independent-blocks).
- Added [Husky hooks](CONTRIBUTING.md#git-hooks) for Aide decisions, secret scanning and Rust checks.
- Grouped benchmark reports under `docs/benchmarks/` and moved raw data and flame graphs to `benches/results/`.

### Fixed

- Browser snippets keep the matching word when a long unbroken suffix leaves no space after it in the preview window.

### Changed

- Browser [ranking and card retrieval](docs/static.md#rank-before-fetching-cards) can run separately. Federated and hybrid readers fetch cards after selection.

- The static browser reader loads up to four independent postings shards together so multi-term searches need fewer network round trips.

## [0.0.1] - 2026-12-21

### Changed

- Rust and Go source APIs now use `Analyser` and `analyser`. Go uses `Analyse` and `SimpleAnalyserID`. JavaScript exports `analyse`. Update source callers when upgrading. Existing `analyzer` and `catalog` wire keys are preserved.

- Ranked indexes now default to LZ4 and [remember compression per generation](docs/pages.md#per-index-configuration). The standard build retains gzip support. Upgrade readers before publishing new manifests. Use `db compression DIR` to inspect the effective writer.

### Added

- A [Rust example](crates/indicis/examples/search.rs), [Go example](go/search/example_test.go) and [guides](docs/README.md). Rust errors now implement `std::error::Error`. The CLI supports `--version` and `db --help`.
- An [MIT licence](LICENSE) for original work and [attribution](NOTICE) for Apache-2.0 components.

- [Optional Rust providers](docs/extraction.md#rust-providers) for ingestion, search, result presentation and object storage. The default provider cache retains nothing. Custom outer codecs use the IPK1 envelope.

- [Binary storage specification](SPEC.md) and independent Python checks for timeline and ranked data interchange.

- [Static v1 search](docs/static.md) in pure Go and JavaScript with sorted prefix lookup, concurrency-safe Go typo lookup and batched browser fetches. Rust publications now include query-aware snippet text by default. The CLI supports named deployments and disabling typo shards.

- [Codec benchmarks](docs/benchmarks/codecs.md) for compression, decompression, allocation traffic and fresh-process CPU time.

- [IRB5 storage](docs/pages.md) with independently compressed recent pages, adaptive prefix postings, generation-wide text frequencies for unrestricted recent queries, and configurable LZ4, gzip and Zstandard. Upgrade readers before writing.
- Resident views precompute bitmap counts and avoid redundant string lookups. A paired benchmark checks complete responses between builds.

- [Cold and resident CPU profiles](docs/benchmarks/cpu.md), interactive flame graphs and a paired block compression benchmark.

- [One-shot newest keys](docs/benchmarks/fresh.md) with time pruning, persistent frequent fragment bitmaps and direct exact vector retrieval. New IRB4 blocks require a current reader.
- Compact per-block resident strings, incremental refresh for Rust database views and four-lane exact vector scoring.

- [Resident ranked search](docs/resident.md) in Rust, the CLI and native Go, with newest-first postings and exact dense vector search.
- IRB3 term postings and binary vectors, block reuse within changed buckets and a write amplification benchmark. Use a current reader before writing or compacting a store.

- Binary ranked blocks, sparse page postings, direct literal ranking, streaming facet counts and lazy projection. Compaction upgrades old stores. Older binaries cannot read upgraded manifests.
- Optional authenticated Rust storage, cancellation for durable and batched searches, parser fuzzing and [comparative benchmarks](docs/benchmarks/comparison.md).

- [Embedded ranked stores](docs/embedded.md) with immutable blocks, atomic generation commits, rollback, recovery, retention, migration and interactive queries.
- Multivalued attributes, null and missing filters, policy-controlled projection, facets, nested grouping and shared batch execution.
- Colophon v1 publication and an optional native Go batch binding.

- Optional strict field policies, per-field analysers, original UTF-8 spans and borrowed highlight slices.
- Global ranked search across compatible indexes, `query-many` diagnostics and snapshot-bound Rust cursors.
- Context bonuses for frequency, age, proximity, sources and predicates, with per-request overrides and numeric explanations. The Go batch wrapper accepts context and highlights.

- `recent-many` and `Segments::recent_many` merge independent paged timelines with global ordering, distinct text and pagination. Use `benches/scale.py --native` to measure a single CLI process across multiple partitions.

- UTF-8 file input, paged cold search, selective delta compaction, explicit generation recovery, cleanup previews and fresh-process benchmarks.

- Compact timeline segments with indexed literal search, append-only generations, delete keys, compaction and a range probe for misses.

- Colophon v1 reader and conformance fixtures, local timeline search, typed filters, source revisions, exact vector retrieval, rank fusion and statistics.
- Diagnostic CLI, compressed local snapshots, Go batch client and separate offline Kingfisher experiment.

- Optional offline scanner interface with an explicit disabled result from the no-op provider.
- Example history queries and expected ordering for the planned search library.

### Changed

- `explain FILE` returns a redacted plan. Use `query FILE` to retrieve hits. Record attributes now reject reserved and duplicate names across types.

- Clear additional query, posting, statistics and subprocess buffers on drop. See [privacy limits](docs/privacy.md).
- Rust callers using exhaustive struct literals or error matches should account for new fields and the `Error::Expired` and `Error::AlreadyExists` variants. Existing JSON queries retain their defaults.

- CLI searches and `Segments::recent_seekable` skip irrelevant v3 and v4 page payloads. Run `check` to verify all frames. Streaming searches retain checksum checks on rejected pages.

- Paged stores now write v4 with grouped directories, newest-time bounds, checked seek distances, per-page fragment filters and a smaller first page. Existing v1 through v3 stores remain readable. Use `vacuum` to upgrade. Older clients cannot read upgraded bases.
- Cold benchmarks now support paired release binaries, concurrent readers and partitioned million-record history fixtures.

- General ranked queries select the requested prefix before sorting and retain the best occurrence per distinct text.

- The library now lives in `crates/indicis`. Local path dependencies should use that directory.
