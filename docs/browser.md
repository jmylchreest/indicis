# Portable browser search

A static index describes its data. The application supplies all executable
modules. The [example](../examples/static/README.md) builds a site in Go,
checks it against Rust and runs JavaScript in Node and Chrome.

## Pick the distribution

- Existing sites can keep `js/search.js` or `go/search/browser.Bytes()`.
  They remain self-contained and include the synchronous text helpers.
- For lazy loading, serve [js/dist](../js/dist) under one directory with JavaScript
  MIME types. Keep relative file names, LICENSE and Unicode notices intact.
  Use a versioned URL for the directory and deploy it atomically. The entry
  imports adapters relative to its own URL even when the data is on a CDN.
  The modular entry offers query, rank, hydrate, loadManifest and prefetch.
  Import the standalone build when synchronous presentation helpers are required.
- `distribution.json` version 1 lists the file groups. Include `core`, `shared`,
  each declared engine and, for `simple-2` or `simple-2-full`, `unicode`.
  Unknown deployments can ship all files. Browsers load code only as needed.

```js
import {createReader} from './assets/reader.js';
const reader = createReader({base:'./search/'});
const hits = await reader.query('browser', 5);
const top = await reader.rank('browser', 2, {plan:'combined'});
const cards = await reader.hydrate(top);
```

The last two lines require the example's combined plan. Ranking downloads
postings without cards. Hydration accepts original hits from a single ranking
and reader generation. Copies and stale hits fail. Query handles refill after
rejected remote URLs. Use `createMultiReader` for independent sources and
`createHybridReader` for two application readers over a shared corpus.

## Embed in a publisher

The [Go asset module](../embed/go) has no native dependency. For a site using
only BM25 and simple-1, import `github.com/jmylchreest/indicis/embed/go` as
`assets` and its `engines/bm25` subpackage. Select files directly from the
manifest returned by `search.Build`.

```go
files, err := assets.FromManifests([]assets.Module{bm25.Module}, manifest)
if err != nil { return err }
for name, data := range files {
    if err := dst.Put("assets/"+name, []byte(data)); err != nil { return err }
}
```

Add `fields.Module` and `unicode.Module` for those capabilities. With
`assets.FromManifests(engines.All, first, second)` the binary links everything
and the output contains the union required by both indexes. Use
`assets.Files(engines.All...)` when an external producer's configuration is
unknown. Rust provides `indicis_js::from_manifests(&[first, second])` and
`indicis_js::all()`. Its [Cargo features](../embed/rust/README.md) control
binary inclusion. Both selectors reject missing dependencies. They select
files only. The browser validates query and format semantics.

## Manifest and scoring contract

A [v1 publication](static-format.md) selects `bm25-v1` and plan `default`.
An explicit `engine` or `ranking` must match `bm25-v1`. The analyser is
`simple-1`, `simple-2` or `simple-2-full`. BM25 requires finite `k1 >= 0` and
`0 <= b <= 1`. Existing named manifests, explicit URLs and discovery work
without republishing.

The experimental v2 envelope uses a shared `analyzer`, a map of 1–16
`engines` and a map of 1–32 `plans`. Names match `^[a-z][a-z0-9-]{0,63}$`.
Each engine has a `type` and `ranking`. See the [publisher](../examples/static/go/main.go)
for a complete manifest. Each projection embeds a v1 manifest with the same
analyser, IDs and fragment references, relative to the envelope directory.

| Type | Ranking | Data and scoring |
|---|---|---|
| `bm25-v1` | `bm25-v1` | `index` holds the full v1 publication. |
| `fields-v1` | `best-field-v1` | `fields` holds 1–8 uniquely named projections with `name`, `index` and finite `weight` in (0, 100]. |

Each projection uses its own document lengths, term frequencies, prefix
expansion and per-token fuzzy fallback. A field contributes its BM25 score
times its weight. The maximum wins, with the earliest field providing match
evidence on ties. This differs from repeating boosted terms in a v1 document.

Plan `default` is mandatory. A plan specifies `engines`, an ordered nonempty
array of distinct engine names. A single engine runs directly. Multiple
engines require `fusion: "rrf-v1"`. Each list contributes `1/(60 + rank)`
for every matching ID using one-based ranks before limiting. The first
contributing list supplies match evidence. Scores sort descending, then by
ID in Unicode code point order. Choose a plan at reader creation or per
query. Unknown plans fail. Keep a separate v1 manifest for older clients.

Optional `required` and `optional` arrays on manifests and engine declarations
hold up to 32 identifiers each. No mandatory extensions are supported yet.
Unknown optional identifiers have no effect. Unsupported versions, analysers,
rankings, engines, mandatory extensions, `params`, `module` or `script`
declarations and malformed fields fail before shard reads. There is no
implicit fallback to another scorer. Federation reports failed sources.

## Register an implementation

The entry exports `engines`. Pass an explicit `engines` object to restrict or
extend the trusted registry. A key is a versioned type and its value is a
zero-argument loader with `ranking` and `indexes(spec)` properties. The latter
validates engine-specific parameters synchronously and returns v1 projections
for common validation. A loader imports a fixed application-owned URL.
Never construct an import path from a manifest. Shared loader promises hold
code only. Failed loads drop the promise and cancelled callers stop waiting
without cancelling another reader.

The loaded module exports `create(spec, context)` and `installUnicode(scan17)`.
The factory returns `rank(query, signal)`, `prefetch(query, signal)` and
`cards(manifest, rows, limit, signal, plan)`. Rank returns `manifest`, ordered
`ranked` ID/score pairs and an internal `plan` for match evidence. Use the
[BM25 adapter](../js/src/bm25.js) and [field adapter](../js/src/fields.js) as
templates. Cache data in the supplied per-index context. Preserve cancellation,
card validation and refill. Regenerate distributions from `js/src` with
`bun run build`. The [test commands](../examples/static/README.md)
cover distribution sizes, historical fixtures, engine selection and fusion.
