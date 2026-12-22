# Compact static collections

Use a compact collection for new sites. Deploy the matching reader and assets
before switching the manifest. Applications select a plan by name and use the
same query API for all supported formats. Older readers may reject v3.

| Output | Rust publisher | Go publisher |
|---|---|---|
| Single BM25 index (v1) | `publish_static` | `search.Build` |
| Inline collection (v2) | `publish_collection` | `search.BuildCollection` |
| Shared collection (v3) | `CompactOptions::default().publish` | `search.BuildCompact` |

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

## What the version covers

The root integer `v` selects the schema. In v3 the analyzer is `simple`,
`unicode` or `unicode-full` (the behaviour of simple-1, simple-2 and
simple-2-full respectively). Engine type and ranking are `bm25` with `bm25`,
or `fields` with `best-field`. Plans select engine names and use `rrf`,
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
