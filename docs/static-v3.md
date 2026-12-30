# Compact static collections

See [budgeted static readers](budgeted-static.md) for filesystem, object loader and Bolt examples.

Use a compact collection for new sites. Deploy the matching reader and assets
before switching the manifest. Applications select a plan by name and use the
same query API for all supported formats. Older readers may reject v3.

| Output | Rust publisher | Go publisher |
|---|---|---|
| Single BM25 index (v1) | `publish_static` | `search.Build` |
| Inline collection (v2) | `publish_collection` | `search.BuildCollection` |
| Shared collection (v3) | `CompactOptions::default().publish` | `search.BuildCompact` |
| [Paged single index (v4)](static-pages.md) | `publish_paged` | `search.BuildPaged` |
| [Paged collection (v5)](static-pages.md#stream-a-collection) | `CompactOptions::default().publish_paged` | `search.BuildPagedCollection` |

Go and Rust accept the same collection definition for v2 and v3. For example,
given the [collection example](composition.md#publish-a-collection), Go can use
`search.BuildCompact(docs, dst, opts, collection, search.CompactOptions{})`.
In Rust use `CompactOptions::default().publish(&docs, options, analyser, &settings, &collection, sink)`.
Set `CompactOptions.passages` in Rust or `BuildOptions.Passages` in Go for passages.
Use a fresh destination, select browser assets from the returned or written
manifest, then publish the manifest last. Keep old objects while clients may
still have a previous manifest. No conversion is needed to read old sites.

Run `bun run demo --compact` for the [working example](../examples/static).
In the browser, `createReader({base:'/', plan:'combined'}).query('rust', 10)`
selects a named plan. The v1 reader has just the default plan.

## Combine field evidence

A query for “deploy rollback” might match “Deploy” in the title and
“Rollback” in a section heading. The default `search.Fields` engine uses
the highest weighted score from a single field. Choose `search.BM25F`
to credit both matches. In Go, change the type of an engine in the
[collection example](composition.md#publish-a-collection).

```go
parts := collection.Engines["parts"]
parts.Type = search.BM25F
collection.Engines["parts"] = parts
```

In Rust use `CompactOptions::publish_with_bm25f` or
`CompactOptions::publish_paged_with_bm25f`. Pass a `BTreeSet<String>` of
field engine names before the sink. Other engines keep their existing
ranking. A v2 publication only supports the original rankings. Update
the browser and native readers before switching the manifest.

Each distinct analysed query token contributes once. In each field take
all prefix matches, or use the field's typo fallback when no prefix
matches. Sum the frequencies of the accepted spellings, weighted by the
field and divided by `1 - b + b * length / averageLength` for that field.
Empty fields contribute zero. Let `F` be the sum across fields, `N` the
document count and `df` the number of distinct documents matching this
token across all fields before filtering. The contribution is

```text
ln((N + 1) / (df + 0.5)) * F * (k1 + 1) / (F + k1)
```

For example, a prefix matching both “site” and “sites” has one document
frequency and one saturation step. Different query tokens can overlap.
Sort by descending total score then ascending document ID. Measure relevance
with your own queries before switching. [Colophon measurements](../benches/bm25f/README.md)
compare a three-field plan with best-field and reciprocal rank fusion.

## Run one query in Go

```go
hits, err := search.QueryCompact(docs, opts, collection, compact, "deploy rollback", 10, "default")
```

Use the same documents, build options, collection, compact options and
plan you would publish. The matching native library builds an immutable
snapshot in memory, runs the plan and releases it on success or error.
The caller receives ordinary Go results and owns no reader handle or
files. The compact build and query limits still apply. For repeated
queries, publish once and reuse a reader. See the [time and heap
comparison](../benches/compact-query/README.md).

## What the version covers

The root integer `v` selects the schema. In v3 the analyzer is `simple`,
`identifier`, `unicode` or `unicode-full` (the behaviour of simple-1, identifier-1,
simple-2 and simple-2-full respectively). Engine type and ranking are `bm25` with `bm25`,
or `fields` with `best-field` or `bm25f`. Plans select engine names and use `rrf`,
`weighted-rrf`, `sum` or `max` for multiple engines. Fusion weights and
[scoring rules](composition.md) follow v2. Use the Rust enums or Go constants
such as `search.Fields` and `search.RRF`. Names chosen by applications are
opaque. Readers reject unknown versions and unsupported required capabilities.
A change in the meaning of an existing identifier requires a new format
version. Optional extensions must be safe to ignore.

## Storage and execution

- One collection owns a strictly increasing UTF-8 `documents` array of nonempty
  IDs. The `fragments` column stores one card path per ID. A collection of one
  engine uses exactly the same layout as a collection of many.
- Each entry of `projections` contains `lengths` in document order, `avgdl`,
  `shards` and `trigrams`. Each column of lengths or fragment paths is a JSON
  array or a path to a gzip JSON array under `metadata/`. The default inline
  threshold is 64 KiB of encoded JSON per column. Zero selects this default.
  IDs in postings remain strings so inserting an earlier ID does not renumber
  other documents in immutable shards.
- An engine owns its `bm25` settings. Set `scoring` by engine name to override
  k1 and b. An engine or field references a zero-based projection via `index`.
  Identical inputs share projections even when weights differ. Built-in
  analysers can reuse title and body tokens for full text. Custom fields
  supply their own text. Best-field scoring takes the strongest weighted
  field score and does not implement BM25F.
- The lazy reader resolves scoring lengths when needed. The executor fuses
  candidates within one ID space before fetching result cards. Federation
  keeps each source's identity separate. The [v1 format](static-format.md)
  still describes the underlying shards, cards and passages.

## Measuring reader modes and storage

Run `bun run bench:publication` for 11 measured opens per case or add
`--full` for 51. CI publishes the tables in the engine benchmark summary.
The artifact contains `publication.md` and raw nanosecond samples in
`reader-modes.json`. The 192-document fixture covers BM25, weighted fields
and RRF over both. Each uses v2, v3 inline and forced external v3 columns.

| Mode | Rust | Go |
|---|---|---|
| Lazy | `Reader::open` | `OpenWithMode` with `search.Lazy` |
| Eager | `Reader::open` then `into_eager` | `OpenWithMode` with `search.Eager` |

Each pair opens the same directory. Eager readers decode the index and cards at
open. Lazy readers read objects during queries. Each worker discards one
warmup iteration. Startup excludes process and native library startup and uses
a warm filesystem. The first top-10 query is selective. The combined column
takes the median of the paired open and first-query times. Repeat timings
pool five subsequent searches on that reader. Every page is compared with
lazy Rust v2 for IDs, order, scores, titles and URLs. These measurements are
separate from [native Resident retrieval](benchmarks/resident.md).
The browser has its own fetch and cache model.

Storage totals include the manifest, referenced columns, shards, cards and
passages. Browser assets are shown separately. Gzip is estimated per object,
leaving precompressed files intact. Each insert, edit or deletion starts with
the original documents and rebuilds from scratch. A reusable object has both
the same path and the same bytes. This measures cache reuse, not build CPU
time. The insert sorts before all existing IDs to expose ordinal churn.

## Search code and filter by metadata

Use `identifier-1` in v1 and v2 or `identifier` in v3. The analyser splits
letters and numbers at punctuation and underscores, at a lowercase or numeric
to uppercase transition, and before the last capital of an acronym followed
by lowercase text. It then applies simple lowercase. For example,
`HTTPServer2File_cmd` yields `http`, `server2`, `file` and `cmd`.
A prefix search for `server` finds that symbol. Whole identifiers are not
retained as extra tokens. Choose the profile using representative queries.

For v2 or v3, select the public metadata fields that queries can constrain.
This Go example uses an existing collection with a plan named `default`.
Supply the metadata on each document before publishing.

```go
docs := []search.Doc{
    {ID: "a", Title: "HTTPServer2File", Meta: map[string]string{"kind": "func", "file": "api.go"}},
    {ID: "b", Title: "HTTPServer2File", Meta: map[string]string{"kind": "type", "file": "api.go"}},
}
collection.Equality = []string{"kind", "file"}
opts := search.BuildOptions{AnalyserID: search.IdentifierID}
_, err := search.BuildCompact(docs, search.DirWriter(dir), opts, collection, search.CompactOptions{})
if err != nil { return err }
r, err := search.OpenBudgeted(os.DirFS(dir), "manifest.json", 8<<20)
if err != nil { return err }
defer r.Close()
hits, err := r.QueryEqual("server", 10, "default", map[string]string{"kind": "func", "file": "api.go"})
if err != nil { return err }
fmt.Println(hits[0].ID) // a
```

Rust publishers use `Analyser::Identifier` and set
`collection.equality = vec!["kind".into(), "file".into()]`. Use an empty
vector for no indexed keys. JSON collection specifications can omit the field.

```rust
let predicate = std::collections::BTreeMap::from([
    ("kind".into(), "func".into()), ("file".into(), "api.go".into()),
]);
let hits = reader.query_equal("server", 10, "default", &predicate)?;
```

JavaScript readers support the same predicate on both `rank` and `query`.
Use `describe().then(info => info.equality)` to discover indexed keys.

```js
const hits = await reader.query('server', 10, {
  plan: 'default', equality: {kind: 'func', file: 'api.go'},
});
```

All comparisons are exact and case-sensitive. All conditions must match.
Missing metadata differs from an empty string. Empty predicates and unindexed
fields fail. Omit the option or call the ordinary query method for unfiltered
searches. Every projection filters before scoring, fusion and top-k selection.
IDF and average length still describe the full collection. JavaScript's
existing `filter` hook runs after fusion.

The optional manifest property `equality` maps each selected key to a sparse
object of document IDs and string values. Keys follow the engine name syntax
and must be unique, with at most 32 keys. The columns live once in the shared
manifest, outside the retained object budget. Index only the keys you need.
Older clients may ignore new options. Publish matching SDKs and browser assets
together. Never use these public columns to enforce access control.
