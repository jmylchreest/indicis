# Document extraction

## Decisions

The Indicis project recorded `indicis-extractors` and `indicis-extraction-performance` on 2026-12-21. These govern the new pipeline. The [static v1 readers](static.md) retain their existing contract.

Select extractors at build time. Each implements the same ingestion contract. Applications can bypass extraction by submitting prepared documents. Readers can run without any format parsers.

1. Extract and tokenise document fields once during ingestion.
2. Score matches independently of stored payloads.
3. Retrieve requested snippets and payloads only for the final top results.
4. Offer IDs and scores alone with zero result fragment reads.
5. Let callers enable extraction, passage storage and highlighting independently.

## Rust providers

See the [benchmark comparison](provider-benchmarks.md) for the storage and query costs of exact term filters and the pass-through cache.

Enable the `providers` Cargo feature on `indicis`. It has no new dependencies. The [integration tests](../crates/indicis/tests/extensions.rs) exercise the pipeline with a multi-record extractor, a model supplied by the application, an authorised database search, reranking, a JSON card resolver and a custom codec.

```rust
use indicis::{Analyser, Error, Index, providers::{PlainText, QueryParser, Terms, stage}};

fn main() -> Result<(), Error> {
    let source = PlainText { namespace: "manual", id: "intro" };
    let words = Terms { field: "words-v1".into(), analyser: Analyser::Simple };
    let batch = stage(&source, "Installing Indicis".as_bytes(), 1, |r| words.index(r))?;
    let mut index = Index::default();
    for record in batch.records {
        index.upsert(record)?;
    }
    let query = words.parse("INDICIS")?;
    let results = index.search(&query, |namespace, _| namespace == "manual")?;
    assert_eq!(results.hits[0].id, "intro");
    Ok(())
}
```

| Extension | How to use it |
| --- | --- |
| Extractor | Implement `Extractor<Input>` with a fallible sink. `PlainText` accepts UTF-8. Call `stage` with a record cap to produce one `Changes` batch for `Database::commit`. Reconcile removed IDs separately. |
| Analysis | Supply a `TextAnalyser` or a built-in `Analyser` to `Terms`. Store distinct terms in a versioned keyword attribute. Under a strict policy allow filtering on that attribute. |
| Query parsing | Implement `QueryParser` to generate an ordinary validated request. `Syntax` uses the expression parser. `Terms` requires exact presence of all query terms using filters, without retokenising document text. Existing prefix, fuzzy and scoring profiles remain independent. |
| Screening | Combine with the `secrets` feature. Use `secrets::screen` on the original record before any external processing and after adding fields. The existing scanner is re-exported as `SecretScanner`. Only a clean verdict passes. Screen external payloads separately. |
| Embeddings | Implement `EmbeddingProvider` and set the model field and dimensions on `Embeddings`. Use `index` on the record and `query` to populate the request vector. Model selection and execution belong to the host. |
| Reranking | Request an authorised first page large enough for the candidate set. Call `results.rerank(&ranker, k)` once before resolving payloads. A `Reranker` supplies one finite score per hit. Equal scores retain engine order. Totals retain their original meaning. Reranking independent pages does not produce a global ordering. |
| Application data | Call `results.resolve(&resolver)` for a single collection. A `PayloadResolver` checks the generation and access revision, returning one optional value per hit in order. Skip this call for keys and scores. No application data is persisted automatically. |
| Snippets | Pass authorised text from the same revision and its matching spans to `snippet`. `Window(n)` returns a borrowed UTF-8 slice bounded in Unicode scalar values. A custom `SnippetProvider` can select a passage. The host escapes output. |
| Storage | Implement `Storage` or wrap an existing exclusive store with `Objects::new(store)`. Forward cache invalidation through wrappers. |
| Cache | `NoCache` stores nothing. `with_cache` accepts a lease-local `Cache` for immutable blocks. Retained data can contain plaintext. Evict it on revocation. This is separate from the ranked engine's `cache_blocks`, which defaults to zero. |
| Compression | Prefer native per-index settings for built-in codecs. `RankedCodec::new` adapts one compiled codec. Use `with_codec` on a fresh store for a custom `Codec` and select raw database pages to avoid double compression. See [IPK1](../SPEC.md#35-optional-ipk1-block-adapter). |

Custom providers are trusted, statically linked code. Bound their input, allocations and output. Keep authorisation in the host and pass its eligibility callback to search. Invalidate retained results when permissions change.

## Proposed document extensions

An extractor maps one typed input to zero or more documents. A callback lets a manual emit one section at a time. The host supplies stable source identity, revision and access scope. The indexer owns analysis, weighting, storage and limits. A host with parsed records can call the same document sink directly.

```text
extract(source, context, emit) -> success | error
emit(document) -> continue | stop | error
```

Each document carries a stable ID, named searchable fields, optional exact or range filters, optional passage boundaries and an optional opaque payload. Keywords are explicit searchable values. Display metadata never implicitly contributes terms. Passage offsets refer to UTF-8 bytes in the emitted plain text before analysis. Preserve a mapping to the original text when normalisation changes lengths. A highlight-only client can supply its own text from the same revision.

Use optional Cargo features or separate crates for Rust parsers and separately imported Go packages for Go adapters. Test equivalent adapter outputs with shared fixtures. Keep parser dependencies out of the browser. Bind extraction to a versioned configuration so changed extraction rules trigger reindexing. On cancellation or error, discard staged output for that source. Enforce input, output, nesting and passage limits before committing it.

## Proposed host mappings

| Host | Reuse at ingestion | Query and result |
| --- | --- | --- |
| Colophon | Use rendered page text and manual sections from `internal/build/search.go` and `manual.go`. Use explicit SEO keywords with page tags as fallback. Preserve anchors. | Rank titles, headings, keywords and body. Return the section link, version and optional thumbnail reference. Select a matching passage or fall back to a summary for keyword-only matches. |
| Aide | Map existing `pkg/code.Symbol` records. Index name, signature and doc comment. Filter by project, language and kind. | Return symbol ID, path and line range. Resolve source against the indexed revision. Keep reference traversal in Aide. |
| Recursh | Accept privacy-screened `crates/core/src/lib.rs` events. Preserve literal commands, punctuation and logical and physical directories. | Apply host, shell and time constraints before newest-per-command selection. Resolve writer and event ID in the authorised journal. Avoid duplicating commands in payloads. |
| Rosec | Accept only explicitly allowed public attributes and labels from the existing metadata view. Exclude secret values. | Preserve exact and glob filters and locked/unlocked results. Let Rosec resolve opaque IDs and recheck access. Disable passages. |
| Tvarr | Map `internal/models` channel and EPG programme records separately. Index channel aliases, groups, titles, subtitles, genres and descriptions. | Filter by source and channel. For a live programme require start ≤ now < stop. Resolve shared logos by channel ID. Exclude playback URLs and credentials. |

## Payloads and previews

A proposed Colophon result fragment could carry this application data.

```json
{
  "url": "/guide/#install",
  "image": {"src": "/assets/install.4d2f.webp", "alt": "Installation screen"}
}
```

An application could also supply a Base64 string. For n bytes, encoding takes 4 × ceil(n / 3) ASCII bytes before JSON framing and compression. Bound serialised payload size. Prefer a cacheable asset reference for shared or large media. Indicis treats strings as data and never fetches or decodes them. The host controls rendering. Every static fragment is public.

For long pages, evaluate section-level documents first. If a section is still too large, compare bounded passage storage with resolving text by ID. Keep enough match location information to choose a passage without reading every candidate body. A missing preview returns null in the proposed API. A match on a keyword need not appear in the body.

## Acceptance checks

Compare equal rankings and filters across IDs-only, snippet-only and payload queries. Count fragment reads and decoded bytes, including a test with large inline payloads. Verify that payload changes alone leave postings and scores unchanged. Exercise cancellation, invalid spans, Unicode, repeated headings and matches beyond the initial 1,500 characters.

Measure stripped binary size, index and compressed transfer bytes, ingestion throughput, peak memory and cold and warm p50/p95 latency. Compare a minimal build with each optional feature separately. Include the pure Go publisher and browser reader. Report actual requests and bytes for referenced media separately from search results.
