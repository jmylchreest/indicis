# Search privacy and zeroisation review

Scope covers the Rust application index, compact timeline, Colophon reader, Rust CLI and Go clients. This is a source review and synthetic test report. It does not certify physical memory erasure. The optional Kingfisher adapter and caller-owned key management are outside this review.

## Findings and changes

| Boundary | Checks and remediation | Remaining exposure |
| --- | --- | --- |
| Ranked access | `engine/federation.rs` checks snapshot generation, requested namespaces, access and filters before scoring. Independent sources share a single ranking pass. The cursor binds the query, predicate, source lineage and caller access revision. | The caller must select permitted indexes, update the access revision, recheck before display and release obsolete clones. A retained clone can keep plaintext alive. |
| Policy and output | `engine/policy.rs` denies undeclared optional attributes and undeclared query capabilities under a strict policy. The matcher emits offsets only for enabled winning fields. Borrowed highlight slices stay with the renderer. | IDs, namespaces, field names, scores, counts, lengths, offsets, ranking preferences and timing can reveal information. Groups expose actual labels. Only enable aggregation on public fields. Without a policy legacy flexible access is retained. |
| Records and queries | `Record`, `Vector`, `Term`, `Request` and `Token` clear owned content on drop. String equality values and numeric filter bounds are cleared. Analysed values, fuzzy character and edit-distance buffers, and temporary statistics values use zeroising owners. | Names, identifiers, offsets, precomputed scores and returned analytics are ordinary values. Copies in registers, moved memory, allocator growth, deserialisation failures and third-party code may survive. |
| Timeline | Pooled strings and page payloads use zeroising buffers. The writer's sorted gram list and encoded posting bytes are now cleared. Distinct text retained for merging is cleared on eviction or drop. | Trigram keys, posting relationships, auxiliary tables and metadata can reveal text. Candidate pages can be decoded before record-level filtering. Open only trusted, permitted stores. Fast seeking does not verify unread payloads. |
| Colophon | CLI lookup strings, padded query characters, temporary trigram keys and fuzzy workspaces are cleared. Prefix expansion borrows the query. | This reader is for published data. Public dictionaries, matched terms, snippets and returned cards remain ordinary allocations. |
| CLI and Go | The CLI bounds and clears input buffers. Errors use fixed categories. The Go client clears marshalled input and its final stdout buffer, including error exits. `query-many` bounds aggregate decoded snapshot input. | JSON encoders, pipes, compressed data, prior buffer allocations and Go strings can retain copies. CLI snapshot settings include client context values. Supply sensitive context per query through stdin. |
| Persistence | Local stores use compression. Checked ingestion requires a clean provider verdict. | Files are plaintext. Old generations, staging files, backups, swap and core dumps can retain records. Purge and compaction cannot promise secure deletion. Standard ingestion and diagnostic CLI operations perform no implicit scanning. |

The [IRB5 catalogue](pages.md) can expose short literal fragments, counts and text repetition patterns. Treat manifests and frequency blocks as sensitive. Protect the entire store, including retained generations.

Projected values clear owned data on drop. Facets and group labels remain public data. The ranked store retains compressed or raw plaintext, including trigram summaries. Its optional cache holds decoded records until eviction or release. A [resident view](resident.md) holds authorised plaintext until dropped, including after invalidation. Chunk string pools, retained fragment keys and bitmaps and dense vector copies are zeroised on drop. Temporary construction maps, masks, offsets and derived counts can retain sensitive information. Close native handles explicitly and drop all views before locking. The native bridge clears its final Rust byte buffers and Go copies. Decoding, intermediate allocations and values returned to Go may retain data. See [embedded storage and ownership](embedded.md).

## Verification

- [Ranked tests](../crates/indicis/tests/ranked.rs) exercise hidden field offsets, denied records with invalid vector dimensions, disallowed context predicates, global counts, expiry after lock and purge, changed access revisions and incompatible sources.
- [CLI smoke tests](../crates/cli/tests/smoke.rs) exercise synthetic canaries and failure without partial JSON. [Go tests](../go/client_test.go) check offsets and bonuses through a real subprocess.
- [Contract tests](../crates/indicis/tests/contract.rs) preserve Colophon results and check replication rules. [Provider tests](../crates/indicis/tests/provider.rs) cover fail-closed checked writes.
- Review the [scanner contract](secrets.md) before indexing history. Use synthetic data for diagnostics. No private shell history is required for the tests.

## Application responsibilities

Keep encryption, authenticated manifests, rollback floors, external key slots and authorisation with the application. Treat client weights, schema and authorised index selection as trusted inputs. Never accept a caller-provided filter as a substitute for the access predicate. Clear application-owned render buffers and close snapshots when locking. Memory locking, allocator-wide wiping, crash-dump protection and OS swap policy require separate platform work.

## Binary reader and encrypted adapter review

- Primary strings borrow decompressed zeroising blocks. Decoded attributes use the existing clearing record type. The cache owns shared references to decompressed plaintext and defaults to disabled. Locking requires dropping active views and clearing the cache. Reader masks, times, block fingerprints and ranking metadata can disclose information and do not all have clearing owners.
- [Encrypted storage](../crates/indicis/src/engine/durable/encrypted.rs) clears its owned derived key arrays and decrypted buffers. Caller input, transient key schedules, library internals, copies from reallocation, OS pages and crash dumps are outside that guarantee. The library exposes no password, key wrapping, key escrow or automatic anti-rollback service.
- [Durability tests](../crates/indicis/tests/durable.rs) include explicit recovery, interrupted publication, wrong keys, renamed and modified objects, cancellation, stale writes, cache bypass and comparison with the scan oracle. The binary decoder tests all truncations and single-bit changes of a small mixed record. The [fuzz target](../fuzz/fuzz_targets/inputs.rs) exercises JSON batches, syntax and compact segments. The direct reader trusts authenticated or privately owned manifests and does not reconstruct every skipped column. Use full verification before accepting an imported store.
- Time and memory budgets are cooperative safeguards. Cap input sizes and isolate untrusted clients at the application boundary. An aggregate or query timeout cannot interrupt an underlying synchronous read. The default CLI and Go client do not enable the encrypted storage adapter.
