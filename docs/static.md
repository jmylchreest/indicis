# Static search for public documentation

Build once with either the [pure Go package](../go/search) or Rust. The [browser module](../js/search.js) reads the same [v1 format](static-format.md). All three use simple-1, BM25, prefix expansion, optional per-token typo fallback and stable ID ties. This path is independent of the general ranked store and its compression choices.

## Publish

Run these commands from the repository root in a POSIX shell. The prefix `roll` finds the guide because its body contains `Rollback`.

```sh
cargo build --locked -p indicis-cli
cli=target/debug/indicis
printf '%s\n' '[{"id":"guide","title":"Deploy","url":"/guide/","body":"Rollback a release"}]' \
  | "$cli" publish public-index --manifest preview.json
printf '%s\n' '{"text":"roll","limit":8,"fuzzy":true}' \
  | "$cli" colophon public-index --manifest preview.json
```

Supply a fresh output directory. The default manifest is `manifest.json`. Use `--no-fuzzy` to omit the trigram index. Rust callers can use `write_colophon_with` and `Reader::open_manifest`. Serve gzip shards as stored bytes so the browser can decompress them once.

**Only publish public material.** Every fragment can expose the first 1,500 Unicode characters of the whitespace-normalised body, plus a short word-aware excerpt and metadata. The browser highlights a matching window when possible. A match outside the available preview can still rank because indexing covers the entire title and body. Old fragments without extended text still work. Avoid embedding secrets in documents, metadata or URLs.

## Go

From your Go module with Go 1.22 or newer, install the reader and builder.

```sh
go get github.com/jmylchreest/indicis/go/search@v0.0.2
```

See the [runnable example](../go/search/example_test.go) to build an index in memory. The package uses only the standard library. Use a trusted local publication. Open it once per generation and reuse the index.

```go
idx, err := search.OpenManifest(os.DirFS("public-index"), "preview.json")
if err != nil {
    return err
}
hits := idx.Search("rollback", 8)
```

Use `search.Open` for the default manifest or `search.NewIndex(docs, search.BuildOptions{Fuzzy:true})` for in-memory construction. Treat documents and returned metadata maps as immutable. Both constructors sort the vocabulary once. Concurrent typo searches share one lazily built trigram map. Custom analysers must be concurrency-safe and are for in-memory queries only. Leave the analyser unset for v1 publication. The Go reader and writer cap individual objects at 16 MiB before and after compression. The total size of an eager Go index depends on the trusted publication.

## Browser

Go publishers can write the matching module with the [optional browser package](../go/search/browser). In a function returning an error, use the same `search.Writer` as the publisher.

```go
// import "github.com/jmylchreest/indicis/go/search/browser"
return dst.Put("search.js", browser.Bytes())
```

This needs only Go. Importing `search` alone leaves the script out of your binary. Keep the script’s attribution and distribute its [Apache-2.0 licence](../go/search/LICENSE).

Alternatively, copy [search.js](../js/search.js) and the generated `public-index/` directory to your web root. Run this code in a module at the root.

```js
import {createReader, snippet} from './search.js';
const reader = createReader({base: '/public-index/', manifest: 'preview.json'});
const controller = new AbortController();
const hits = await reader.query('rollback', 8, {signal: controller.signal});
const previews = hits.map(h => snippet(h.text || h.excerpt, 'rollback'));
```

Render segments as text nodes. Abort superseded requests with the controller. The reader caches decoded objects, sorts keys once per accessed shard and requests up to four files per batch per query. It loads independent postings shards together, fetches trigram shards only for missed terms and loads result cards after ranking. Concurrent local lookups without cancellation share pending requests. Independently cancellable requests share completed data. Remote sources retain per-site deadlines and URL checks. Multiple readers can be composed with `createMultiReader` or `createHybridReader`. Hybrid retrieval requires a caller-supplied semantic reader.

### Rank before fetching cards

Use `query()` for a single request. To select results yourself, call `rank()` to get frozen `{id, score}` objects in BM25 order without fetching fragments. A limit of zero returns every match. Pass the original objects from one ranking back to the same reader.

```js
const hits = await reader.rank('rollback', 20, {signal: controller.signal});
const cards = await reader.hydrate(hits.slice(0, 4), {signal: controller.signal});
```

You can reorder or filter the hits. Copies, hits from other readers and hits from an invalidated manifest are rejected. Rank again after a failed remote request invalidates the reader. Invalid remote destinations are omitted. If you select cards yourself, request more hits to fill any gaps.

`createMultiReader` allocates slots by rank across sites, then loads the selected cards. It refills invalid links and reports failed sources through `queryWithStatus`. `createHybridReader` combines ranks before requesting cards. Readers that only expose `query` can still participate but return their cards upfront. Each remote static reader applies its own time budget to ranking and card requests.

### Matches beyond the preview

**Enabling passages publishes the full normalised body.** Only use this for public text. Set `search.BuildOptions{Passages: true}` in Go, use `write_colophon_with_passages` in Rust or run `indicis publish DIR --passages`. Deploy the generated `passage/` directory alongside the fragments. Leave the option off for the original publication layout.

By default the browser uses the short preview first. If no query prefix matches, it may fetch a [passage directory](static-format.md#optional-passage-directory) and one matching passage. It returns the selected text in `hit.text`. A missing file or unsupported query falls back to the preview. Cancellation still ends the query. The reader limits lookup to 32 distinct terms, 1,024 directory entries and a 750 ms budget per card, subject to the source deadline.

### Multi-term snippets

Choose `snippetStrategy` when creating the reader. The choice affects previews only. Document IDs, scores and order stay the same.

| Strategy | When to check for a better passage | Where the snippet starts |
| --- | --- | --- |
| `first` (default) | No query term matches the preview | Around the first match |
| `coverage` | At least one distinct query term is missing | Around the first match |
| `density` | Same as `coverage` | Around the tightest group covering the most distinct terms |

```js
const reader = createReader({base: '/public-index/', snippetStrategy: 'density'});
const query = 'image fisherman';
const hits = await reader.query(query, 8);
const previews = hits.map(hit => reader.snippet(hit.text || hit.excerpt, query));
```

If the introduction mentions only `image`, both opt-in strategies look for a passage containing both terms. A tie or failed lookup keeps the preview. Each selected result needs at most one directory and one passage request. Repeated query terms count once. Matching uses token prefixes.

Use `reader.snippet()` to apply the reader’s strategy when formatting. The standalone `snippet(text, query, {snippetStrategy: 'density'})` also works on text you already have, without making requests. With more than 32 distinct terms the reader keeps the preview and anchors on the first match.

### Unicode matching

The [simple-1 analyser](static-format.md#the-analyser-simple-1) lowercases individual characters. With fuzzy matching disabled, `прив` finds `ПРИВЕТ` and `київ` finds `КИЇВ`. The letters `ё` and `е` remain distinct. Greek `Σ` becomes `σ`, while a final `ς` stays distinct. A query for `μέσος` can therefore miss `ΜΈΣΟΣ`.

Combining marks split tokens. Where possible, normalise both documents and queries to NFC before passing them to the reader or publisher. The set of recognised letters and numbers can also vary with the Unicode tables used by each runtime.

## Verification

From the repository root, run the following commands. Tests use the [pinned fixtures](../crates/indicis/tests/colophon) and open fresh Rust publications with both readers.

```sh
cargo build --locked -p indicis-cli
export INDICIS_BIN="$PWD/target/debug/indicis"
node --test js/search.test.mjs
(cd go && CGO_ENABLED=0 go test ./search/... && go test -race ./search/...)
```

The Go package, ES module and format description derive from Colophon search at 24749d2 under Apache-2.0.

## Application data

Today v1 separates the searchable title and body from string-valued display metadata (`meta`). Metadata does not contribute to ranking. Missing and null preview text are accepted. The browser exposes null for missing text, Rust uses `Option<String>` and Go returns the empty string. Use a fallback for empty strings too.

For an application with arbitrary JSON, the fastest existing route is to keep that object in the application and resolve only the returned IDs. Batch lookups and bind them to the same generation as the index. The general ranked store also supports field policies, weights, tags and selected result fields.

A possible static extension would accept explicit index-only keywords and an optional opaque payload in the content-addressed result fragment. Keep the payload out of postings and manifests. The application owns rendering and validation. All published objects are accessible regardless of whether a search returns them. Separate keyword weighting would need defined scoring semantics and parity tests across readers. These extensions are proposals.
