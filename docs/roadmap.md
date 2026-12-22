# Roadmap

The [guides](README.md) describe the current release. These are open questions and experiments.

## Fusion and federation contracts

- [x] Add v2 manifest validation and named plan execution to the Rust static reader and expose it through Go via purego. Run the same manifest, queries and failure cases through all three readers, keeping the separate composition benchmarks.
- [ ] Turn the [experimental API](composition.md) and [examples](../examples/composition/README.md) into end-user contracts. Cover identity and snapshot compatibility, authorisation, ranking windows, tie breaks, limits, explanations, pagination, unavailable sources and errors.
- [ ] Specify strategy registration, versioning and capability negotiation for portable plans. Keep shared Rust, Go and browser examples for each rule, including federation of fused collections.

## Search quality

- Measure an inverted index for exact keyword filters. The [current implementation](benchmarks/provider-benchmarks.md#optional-providers) stores extra tags and scans them. Compare disk use, ingestion and latency against the same exact matches.
- Compare section-level indexing with [optional passages](static.md#matches-beyond-the-preview) for long documents. Measure bytes transferred and snippet relevance.
- Measure field weights, proximity and reranking with labelled document and identifier queries. Track the position of the first useful result and preserve exact identifiers.
- Compare approximate vector retrieval with the existing exact implementation. Measure recall, latency and memory with and without filters.

## Compatibility

- [ ] Prototype the Rust static reader in WebAssembly behind the existing [browser API](../js/search.js). Run the shared search fixtures and compare compressed download size, startup time, first query latency and repeated searches against JavaScript. Verify that lazy shard loading still works on static hosts.

Run the [static fixtures](static-format.md#12-conformance-test-vectors) in Rust, Go and JavaScript. Keep document order identical and compare scores within 1e-9. Cover dotted I, Greek sigma, decomposed accents, Unicode numbers and changes to Unicode tables. A change to tokenisation needs a new analyser identifier and a rebuild.

Compare current [shard routing](static.md#loading-shards) with wider ranges for small shards and longer prefixes for oversized ones. Measure cold transfer, request count, cache reuse after edits and first-result latency. Verify that short prefixes still reach every matching term in Rust, Go and JavaScript. Measure the benefit of loading Unicode tables separately for sites that only use `simple-1`.

Keep the [binary interchange tests](../SPEC.md#5-interoperability-vectors) current as formats change. Add independent fixtures for compressed and encrypted objects.

## Local storage

- Test updates during interactive searches, especially when a new write shadows an older match. Measure the cost of maintaining summaries and refreshing resident views.
- Test expiry, cancellation and revocation across multiple sources. Decide how to report incomplete results when a source is locked or unavailable.
- Measure startup, peak memory, bytes read and tail latency on fixed hardware. Include common terms, rare identifiers, misses and repeated commands. Compare with the [existing benchmarks](benchmarks/comparison.md).

## Optional hosting

Evaluate object storage for infrequently queried collections. Measure the cost of idle indexes, range requests, caching and data transfer. Keep networking and credentials outside the core library.

Before offering a service, define who can decrypt each collection. Test tenant isolation, access revocation, deletion across snapshots, interrupted writes and restoration from backups. Validate demand and operating costs before committing to a hosted API.
