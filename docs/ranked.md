# Ranked application search

Use `Index` for lexical, contextual and hybrid ranking. For newest-first literal lookup in compressed stores, use [the paged reader](segments.md). Colophon v1 retains its own analyser and scoring.

## Run a field-aware query

```sh
cargo build --release --locked --bin indicis
target/release/indicis run <<'JSON'
{
  "version": 1,
  "weights": {
    "fields": {"text": 1, "symbol": 3},
    "policy": {
      "text": {"kind": "text", "highlight": true},
      "symbol": {"kind": "text", "analyzer": "identifier-1", "highlight": true},
      "cwd": {"kind": "path", "filter": true},
      "exit": {"kind": "integer", "filter": true, "sort": true}
    }
  },
  "records": [
    {"namespace":"a","id":"1","time":100,"text":"build client","fields":{"symbol":"HTTPClient","cwd":"/work/a"},"numbers":{"exit":1}},
    {"namespace":"b","id":"2","time":90,"text":"build client","fields":{"symbol":"HTTPClient","cwd":"/work/b"},"numbers":{"exit":0}}
  ],
  "queries": [{
    "text":"client","highlight":true,"distinct":true,
    "context":{"now":100,"recency":0.2,"frequency":0.5,"namespaces":{"b":0.1},
      "preferences":[{"filter":{"eq":["cwd","/work/b"]},"weight":1},
                     {"filter":{"range":["exit",0,0]},"weight":0.5}]}
  }]
}
JSON
```

Expect two eligible occurrences and one distinct hit, ID 2 from b. The winning symbol span is `[4,10)`. The preference contribution is 1.5. No field contents are needed in the response.

## Field policy

Without `weights.policy`, the existing flexible schema and request-wide analyser remain available. With a policy, declare all optional attributes and every field referenced by `weights.fields`. Use `text` for primary content and `time` for the built-in timestamp. Every optional capability defaults to false. Weights are trusted client configuration. Do not let an untrusted request replace them.

| Purpose | Configuration |
| --- | --- |
| Search | Positive boost in `weights.fields` for text, keyword or path. Each fragment can select a different winning field. |
| Tokenise | Omit `analyzer` for case-sensitive literals. Use a [versioned analyser](usage.md) for folded token prefixes. A policy rejects a request-wide analyser override. |
| Filter | Enable `filter` for existence checks, string equality, literal prefixes and substrings, numeric ranges or context predicates. Nested conditions must all be allowed. |
| Sort | Enable `sort` for descending integer, timestamp or duration order. Native recent order always uses record time. |
| Aggregate | Enable `aggregate` for numeric statistics or public string groups. Group values are disclosed. Primary content cannot be grouped this way. |
| Project | Enable `project` to allow raw values in `select`. Vectors are excluded. |
| Vector | Set `"kind":{"vector":3}` for three coordinates and enable `similarity` for queries. |
| Highlight | Enable `highlight` on permitted search fields and request `"highlight":true`. |

For paths, `{"prefix":["path","src/"]}` matches a literal leading string. Use `{"contains":["path","pkg/"]}` for an interior fragment such as `src/pkg/code.go`. Both operators are case-sensitive and accept a string or any matching tag. They apply no path normalisation or glob expansion. In Go, pass these objects through `Query.Filter` and enable `filter` in the field policy on `NativeClient.Weights`. See [indexed predicate measurements](benchmarks/predicates.md).

Missing optional attributes fail positive matches. See [typed arrays, nulls and retrieval](embedded.md) for multivalued fields and missing values. Duration values must be nonnegative. A replicated install must also satisfy its producer allowlist. A field omitted from the search boosts can still be filterable. Searchability and filtering disclose information about a value even if no offsets are returned.

With mixed analysers the query is divided into whitespace fragments unless explicit syntax is used. Analysed fields try a folded prefix first. Plain compound fragments can match ordered token components. Quoted phrases and anchors use contiguous comparisons. Typo matching is opt-in on analysed fields. Each positive fragment contributes its highest boosted field in the best matching alternative. Negative fragments never produce spans. For a folded prefix, spans cover the matched prefix in the original UTF-8. A fuzzy hit covers its token. Compound matches cover the first through last matching component. Repeated fragments use the first matching occurrence.

`hit.highlights("symbol", original)?` returns borrowed `(slice, highlighted)` pairs. It coalesces overlaps and rejects invalid byte boundaries. Use the same authorised field and snapshot, then escape each slice for the rendering target. The helper does not generate markup.

A field with `kind: "bytes"` holds an opaque value. Enable `project` to
select it and `filter` to permit presence, missing and null predicates.
Content matching, ordering, highlighting, aggregation and similarity are
unavailable on bytes. See [opaque record fields](embedded.md#opaque-record-fields).

## Ranking and scope

Set `weights.context` for client defaults. A request `context` replaces the entire default, including preferences. Use an empty object to disable defaults. Context is added after lexical, vector or reciprocal rank fusion scoring. Inspect the five numeric contributions on each hit. Strict recent, frequency, frecency and numeric orders ignore client context and reject explicit request context.

- Recency uses the supplied epoch second `now` and the client half-life. A future timestamp has age zero.
- Frequency multiplies the weight by log2 of the number of eligible matches with identical primary text.
- Proximity sums the reciprocal of one plus the UTF-8 byte gap for consecutive ordered winning fragments in the same field. Reversed or overlapping pairs contribute zero.
- Source bonuses use stable namespace IDs. Use preferences for paths, shell, workspace or exit status. Up to 32 preferences share a 128-node filter budget.

Use `Index::search_many(&[&a, &b], &query, allow)` for independent indexes with disjoint namespaces and identical settings. Supply already authorised sources. From 256 views the global ranking uses bounded sorted runs in the system temporary directory. Use private scratch storage suitable for plaintext. Source indexes, namespace ownership and generation pins remain resident. Use `search_many_until` for cooperative cancellation. The engine applies record access and filters before scoring, computes global ranks, counts and groups, then deduplicates and pages once. Missing required revisions, duplicate namespaces and stale views fail the complete request. Each source must own all updates to its namespaces.

The CLI equivalent is `indicis query-many a.gz b.gz` with one JSON request on stdin. These are diagnostic snapshots produced by `build`. They share a 64 MiB decoded input budget. `recent-many` takes paged store directories instead. Ranked queries scan eligible rows in memory. Neither path implies encrypted storage.

## Snapshot-bound pages

```rust
use indicis::{Index, Request};
fn read(a: &Index, b: &Index, q: &Request, access_revision: u64) -> Result<(), indicis::Error> {
    let mut pages = Index::cursor(vec![a, b], q, |ns, _| ns != "locked", access_revision)?;
    while let Some(page) = pages.next_page(access_revision)? {
        // Consume page.hits under the same access policy.
        if page.hits.is_empty() { break; }
    }
    Ok(())
}
```

The cursor borrows the query and immutable views. Each page recomputes ranking at the next offset, including access checks. Keep the predicate stable and pass the current trusted access revision each time. Change it whenever permissions change. A revision mismatch or source mutation returns `Error::Expired`. Discard the cursor and old snapshots on revocation. Cursors are in-process only and cannot be replayed on another index or sent through the CLI. Before displaying asynchronous results, recheck all source generations in input order and the access revision. For multiple sources use `generations`. The legacy `generation` is the first source's value.

See [privacy review](privacy.md) for data ownership and explicit limits.
