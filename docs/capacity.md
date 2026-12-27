# Capacity and resource limits

Choose a storage path before sizing a deployment. A search cache budget
controls retention. It cannot guarantee a process RSS ceiling.

## Durable ranked collections

There is no fixed four-million-row ceiling on a durable generation.
Upgrade **all** readers, verifiers and maintenance tools before writing
larger generations. Older software may fail to open, search or verify them.
The on-disk encoding is unchanged.

- [Ranked storage](embedded.md#adaptive-partitions) starts with 32 hash
  buckets. Explicit splits extend a leaf from five to at most 62 hash bits.
  With versions 2 and 3 the root stores split IDs and per-leaf directory references. It must fit
  in one 64 MiB object. Writers retain block descriptors for the whole
  generation and a migration tracks the keys in the affected range.
  This limits practical fan-out. An individual decoded object is limited to
  64 MiB. Primary binary blocks hold up to 4,096 rows. Writers split blocks
  automatically. Directory entries and posting ordinals have finite widths.
- [Version 4 range commits](range-commits.md) move split IDs, summaries
  and references into a tree under at most 32 root pointers. The opt-in
  file writer limits key tracking to the input batch and active range.
  Lazy and budgeted readers stream the tree during search. Regular
  writers and maintenance still load block descriptors.
- [Partition search](embedded.md#search-across-partitions) allows up to
  16 workers. It retains every eligible match for exact global ranking.
  The estimated ranking charge is the binary row size estimate plus
  1,024 bytes per match. Primary byte and workspace limits apply per
  page. A worker can decode a full block before the shared byte check.
  Optional masks add 256 JSON integers per populated partition to the
  64 MiB root in versions 2 and 3. The existing limit of 10,000 hits per page still applies.
- [Generation summaries](pages.md) are optional. The writer can skip a
  catalogue when the frequency column would exceed one 64 MiB object or
  the decoded inputs exceed 512 MiB. Exact queries can do more work.
- Default weighted posting publication limits each bucket to 64 MiB of
  encoded lists, dictionary and header. [IMFP3](weighted-pages.md) lets
  writers opt into bounded runs and separate dictionary pages. Its
  per-bucket document count remains a u32.
- Direct searches have a 512 MiB candidate block budget. Paged reads
  allow a working set smaller than the collection. High-cardinality
  grouping, exact counts and wide result windows may exhaust workspace.
  Budget errors are not empty result sets. Propagate them to callers.
- A durable [resident view](resident.md) can decode at most 512 MiB of
  block data. [Streaming imports](stream-import.md) stage any number of
  input rows within counter and storage limits. Native frames stay within
  16 MiB and each transfer window within 512 MiB. Full resident output
  must fit in memory. Choose paged storage for larger collections.
- A ranked request accepts 4,096 bytes of query text, up to 10,000
  requested hits or 128 with explanations. The batch path allows 128
  requests and 10,000 total requested hits per atomic response.
  [Ranked batch pages](ranked-batch.md) cross these windows on a
  retained generation. Batch candidates and legacy statistics can spill
  to anonymous plaintext files. Allow space for merges. Legacy histogram
  output is limited to 32 MiB of estimated buckets at 64 bytes each.
  Large result maps can still return a resource error.
- The block identity cache stops admitting new entries at four million cached
  keys or 32,768 blocks and retires rewritten blocks. Direct search can limit speculative preallocation
  to four million entries. Neither operation discards indexed rows.

## Other engines

- [Timeline segments](segments.md) accept four million operations per
  segment and 128 MiB per encoded or decoded frame. Views repack on append at 255
  layers. One CLI head can reference 256 packed files. Multi-store recent
  reads release each partition and spill beyond the first 10,000 hits. Hosts must colocate updates and tombstones with
  their keys. This API provides no cross-store transaction.
- [Legacy static publishing](static-v3.md) uses a 64 MiB indexed-input and
  dictionary accounting budget, four million tokens per postings build
  and four million trigram windows for fuzzy expansion. A static object
  is limited to 16 MiB. [Paged static publishing](static-pages.md)
  removes those aggregate build budgets through external sorting and
  paged directories while keeping the individual object limit.
- [Static search](static.md) has its own limits. For example, the Rust
  reader checks 4,096 query bytes, 64 tokens, 128 Unicode scalars per
  token and 10,000 fuzzy candidates per expansion. Use error-returning
  Go APIs. The original Index.Search reports errors as nil. Browser
  passage previews can fall back to the short excerpt independently of
  matching.

These are scaling constraints, not a complete list of input validation
rules. Test upgrades with representative text sizes, skew, matches and
update patterns. The release-only regression test in
[large_generation.rs](../crates/indicis/tests/large_generation.rs)
exercises a real boundary crossing and compares results across readers.
