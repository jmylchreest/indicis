# Portable browser search

For new static sites, see [compact collections and reader compatibility](static-v3.md).

A static index describes its data. The application supplies all executable
modules. The [example](../examples/static/README.md) builds a site in Go,
checks it against Rust and runs JavaScript in Bun and Chrome.

## Pick the distribution

- The self-contained `js/search.js` includes the synchronous text helpers.
  Go publishers can distribute it with its licence using `assets.Standalone()`.
- For lazy loading, serve [js/dist](../js/dist) under one directory with JavaScript
  MIME types. Keep relative file names, LICENSE and Unicode notices intact.
  Use a versioned URL for the directory and deploy it atomically. The entry
  imports adapters relative to its own URL even when the data is on a CDN.
  The modular entry offers query, rank, hydrate, loadManifest and prefetch.
  Call `loadTextTools()` once for synchronous text operations. The standalone
  build also retains direct synchronous exports.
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

The last two lines require the example's combined plan. To inspect a
publication without downloading postings, call `await reader.loadManifest()`.
For v2, look up the selected name in `plans` (defaulting to `default`) and
resolve each ID in its `engines` array against the manifest's `engines` map.
The declarations include the type, ranking and any required or optional
features. Treat the returned manifest as immutable. Create a new reader
when switching publication generations.

Ranking downloads
postings without cards. Hydration accepts original hits from a single ranking
and reader generation. Copies and stale hits fail. Query handles refill after
rejected remote URLs. Use `createMultiReader` for independent sources and
`createHybridReader` for two application readers over a shared corpus.

## Widget API

Import from `reader.js` or the standalone `search.js`. Both expose
`loadTextTools()`, the reader factories, the engine registry and `compose()`.
The package exports `@indicis/search/reader` and `@indicis/search` include
[modular](../js/dist/reader.d.ts) and [standalone](../js/search.d.ts)
TypeScript declarations. Treat scorer and adapter file names as implementation
details. The [demo widget](../examples/static/index.html) renders segments
with DOM text nodes.

```js
import {createReader, createMultiReader, loadTextTools} from './assets/reader.js';

const reader = createReader({base: './search/'});
const text = await loadTextTools();
const query = 'deploy';
for (const hit of await reader.query(query, 8)) {
  const match = hit.match ?? query;
  const preview = hit.text || hit.excerpt || '';
  const title = text.highlight(hit.title || hit.url, match);
  const snippet = text.snippet(preview, match, {snippetStrategy: 'density'});
  const count = text.countMatches(preview, match);
  console.log(title, snippet, count);
}
```

Historical cards can have `hit.text === null`. Fall back to `hit.excerpt` as above.
Pass each hit's own `match` to respect its source analyser and accepted fuzzy
spellings. The helpers are synchronous after loading. A query loads any
Unicode tables it needs. For raw strings before a query, specify
`await loadTextTools({analyser: 'simple-2-full'})` and ship `unicode.js`.
The default is `simple-1`.

| Method | Result |
|---|---|
| `analyse(text)` | Normalised tokens |
| `highlight(text, match)` | Ordered `{text, mark}` segments for the whole string |
| `snippet(text, match, options)` | Segments around a match, with optional ellipses |
| `countMatches(text, match)` | Number of matching token occurrences |
| `matchRanges(text, match)` | Matching `{term, start, end}` spans using UTF-16 offsets for `text.slice(start, end)` |
| `matchedTerms(text, match)` | Distinct normalised matching tokens in first occurrence order |

A custom snippet strategy receives the matching spans and original text.
Return the zero-based index of the match to centre the window on. For example,
`text.snippet(preview, match, {snippetStrategy: spans => spans.length - 1})`
selects the final occurrence. Use `first`, `coverage` or `density` for the
built-in strategies. No callback runs for empty matches. On the standalone
reader, a per-call `snippetStrategy` overrides the reader default for that call.

### Observe a search

```js
const hooks = {
  onQueryStart() { showSpinner(); },
  onQueryEnd({status, count, durationMs}) {
    hideSpinner();
    recordTiming(status, count, durationMs);
  },
  onLoad({kind}) { recordLoad(kind); },
  onCacheHit({kind}) { recordReuse(kind); },
  onSourceError({source}) { showUnavailable(source); },
};
const local = createReader({base: './search/', hooks});
const all = createMultiReader([{name: 'local', reader: local}], {hooks});
```

Use the `createMultiReader` export for federation. Query events wrap a public
`query` or `queryWithStatus` call. Hybrid readers also accept `hooks` alongside
`lexical` and `semantic`. The end status is `success`, `aborted` or `error`.
An aborted caller signal reports `aborted` even with a custom reason.
A successful federated call can report unavailable sources through
`onSourceError` and `queryWithStatus`. Resource events on individual readers
cover manifest, engine instance, shard, fragment and passage loads and reuse.
They describe reader activity, including prefetch. Browser caches can reduce HTTP transfers.
Events omit queries, document contents and raw exceptions. Observer failures
are isolated. Callbacks run on the caller's thread, so keep them short.

### Change results

```js
const reader = createReader({
  base: './search/',
  filter: ({id}) => !hidden.has(id),
  rerank: ({id, score}) => pinned.has(id) ? score * 2 : score,
  transform: hit => ({label: hit.title || hit.url}),
});
```

These optional synchronous callbacks receive a second argument with
`query` and `plan`. Failures reject that source's operation. The default
ranking remains portable across languages. Application callbacks are local
JavaScript configuration and cannot be supplied in an index.

1. Execute the named plan, including any fusion within the publication.
   The built-in engines submit independent reads together during queries
   and prefetch. The browser or your custom `fetch` implementation controls
   network concurrency across fields, engines and sources.
2. Filter IDs and scores before the limit. Return a boolean. Filtering is
   a display policy. Publish only public data.
3. Return a finite score from `rerank`. Ties retain plan order. Both
   `rank` and `query` use this order. These stages read no result cards.
4. Apply the requested limit or allocate slots across federated sources.
   Hydrate selected cards and refill after rejected remote URLs.
5. `transform` receives a copy of each hydrated card and returns additional
   fields. Existing fields take precedence. Federation assigns the source.

### Inspect and replace a publication

`await reader.describe()` returns a detached summary of the version, analyser,
configured plan, all plan definitions, engine types, rankings and feature
declarations. It needs only the manifest and discovery if configured.
`reader.clearCache()` aborts active requests and drops the current publication.
The next request resolves it again. `await reader.refresh()` clears it and
immediately returns the newly loaded manifest. Old ranked hits become invalid
even when the underlying files are identical. `reader.dispose()` permanently
closes the reader and can be called repeatedly. Manage these operations on
each source reader. Other readers and shared module code stay available.

## Embed in a publisher

### Migrate a Go publisher from v0.0.9

| Use case | Go import | Files to serve |
|---|---|---|
| Build or query a native index | `github.com/jmylchreest/indicis/go/search` | Index files only |
| Keep one self-contained script | `github.com/jmylchreest/indicis/embed/go` | Both files from `assets.Standalone()` |
| Load browser engines on demand | `github.com/jmylchreest/indicis/embed/go` | All files returned by the asset selector |

**Breaking Go change.** Remove the `go/search/browser` import and add
`assets "github.com/jmylchreest/indicis/embed/go"`. Replace the single
`browser.Bytes()` write with a loop over the returned bundle. For one
script, use `files := assets.Standalone()` and keep the browser import of
`search.js`. For modular delivery, use the selector below and import
`./assets/reader.js`. The `createReader(...).query(...)` call stays the same.
The [Go asset module](../embed/go) works independently of the native binding.
Use matching versions for both Go modules. For a local checkout see the
[example module replacements](../examples/static/go/go.mod).

```sh
go get github.com/jmylchreest/indicis/go@v0.3.2 github.com/jmylchreest/indicis/embed/go@v0.3.2
```

For a BM25 site using `simple-1`, add these imports and pass the manifest
returned by `search.Build` to the selector. Write into a fresh, versioned
deployment directory before switching the page to its new asset URL.

```go
import (
    assets "github.com/jmylchreest/indicis/embed/go"
    "github.com/jmylchreest/indicis/embed/go/engines/bm25"
    "github.com/jmylchreest/indicis/go/search"
)

func writeAssets(dst search.Writer, manifest *search.Manifest) error {
    files, err := assets.FromManifests([]assets.Module{bm25.Module}, manifest)
    if err != nil { return err }
    for name, data := range files {
        if err := dst.Put("assets/"+name, []byte(data)); err != nil { return err }
    }
    return nil
}
```

Import `embed/go/engines/fields` for `fields.Module` and `embed/go/unicode` for
`unicode.Module` (including the README's `simple-2` example). Import
`embed/go/engines` for `engines.All`. These paths share the same repository prefix. With
`assets.FromManifests(engines.All, first, second)` the binary links everything
and the output contains the union required by both indexes. Use
`assets.Files(engines.All...)` when an external producer's configuration is
unknown. If an asset is omitted at deployment, the affected query rejects
when the browser imports it. A federated reader reports the unavailable
source through `queryWithStatus` and continues with healthy sources.
Keep older versioned directories available for cached pages.

### Rust publishers

The workspace crate [indicis-js](../embed/rust) provides `indicis_js::from_manifests(&[first, second])` and
`indicis_js::all()`. Its [Cargo features](../embed/rust/README.md) control
binary inclusion. Both selectors reject missing dependencies. They select
files only. The browser validates query and format semantics.

## Manifest and scoring contract

[Identifier analysis and equality filters](static-v3.md#search-code-and-filter-by-metadata)
use the shared scorer. Identifier analysis needs no Unicode asset. Custom
engines must declare `equality: true` and apply the fourth argument of
`rank(query, signal, analysis, accepts)` before scoring when the predicate
is present. Readers reject filtered plans containing unsupported engines.

A [v1 publication](static-format.md) selects `bm25-v1` and plan `default`.
An explicit `engine` or `ranking` must match `bm25-v1`. The analyser is
`simple-1`, `identifier-1`, `simple-2` or `simple-2-full`. BM25 requires finite `k1 >= 0` and
`0 <= b <= 1`. Existing named manifests, explicit URLs and discovery work
without republishing.

[Rust, Go and JavaScript](composition.md#query-a-published-plan) share the
built-in plan format. Browser-specific extensions require a corresponding
native implementation for portability.

[Compact v3](static-v3.md) and [paged v5](static-pages.md)
share the same `fields` adapter. A `bm25f` ranking combines evidence
per query token. A `best-field` ranking keeps the highest weighted
field score. Use the same plan and query options with either format.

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
engines require a [fusion rule](composition.md). Use `rrf-v1` without weights.
For `weighted-rrf-v1`, `sum-v1` or `max-v1`, supply a `weights` array in engine
order, for example `[3, 1]`. The first contributing engine supplies match
evidence, except that `max-v1` uses the winning engine. Scores sort descending, then by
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
