# Static search for public documentation

See [budgeted static readers](budgeted-static.md) for filesystem, object loader and Bolt examples.

Build once with either the [Go binding](../go/search) or Rust. The [browser module](../js/search.js) reads the same [v1 format](static-format.md). All three default to simple-1 and use BM25, prefix expansion, optional per-token typo fallback and stable ID ties. This path is independent of the general ranked store and its compression choices.

## Named search plans

Rust, Go, JavaScript and the CLI can read the same experimental v2
publication. See [query examples](composition.md#query-a-published-plan)
and the [demo publisher](../examples/static/go/main.go). The standard
publishers still produce v1 indexes. The demo embeds them in a v2 manifest.

After running `bun run smoke --out target/demo`, query its combined plan with

```sh
printf '%s\n' '{"text":"browser","limit":10,"plan":"combined","fuzzy":true}' | target/release/indicis colophon target/demo
```

## Publish

For large single indexes use [paged publication](static-pages.md) with a streaming source and lazy readers.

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
go get github.com/jmylchreest/indicis/go/search@v0.3.2
```

See the [runnable example](../go/search/example_test.go) to build an index in memory. See the [embedded runtime requirements](embedded.md#embedded-rust-with-cgo-disabled). Use a trusted local publication. Open it once per generation and reuse the index.

```go
idx, err := search.OpenManifest(os.DirFS("public-index"), "preview.json")
if err != nil {
    return err
}
defer idx.Close()
hits, err := idx.SearchChecked("rollback", 8)
if err != nil {
    return err
}
```

Use `errors.Is(err, search.ErrLimit)` to detect a resource limit. Built-in analysis accepts queries up to 4096 bytes, 64 tokens and 128 Unicode scalars per token. The original `Index.Search` returns nil on failure. For standalone tokenisation, `search.AnalyseChecked` reports binding errors and `search.Analyse` panics on them.

Use `search.Open` for the default manifest or `search.NewIndex(docs, search.BuildOptions{Fuzzy:true})` for in-memory construction. Treat documents and returned metadata maps as immutable. Both constructors retain an immutable Rust snapshot and encoded files for re-emission. Custom analysers must be concurrency-safe and are for in-memory queries only. Select a built-in profile with `BuildOptions.AnalyserID` for v1 publication. The Go reader and writer cap individual objects at 16 MiB before and after compression. Eager opening allows 256 MiB of decoded shards, cards, passage directories and text windows. It reads every referenced passage so `Emit` can republish to an empty destination after the original filesystem is gone. Use valid UTF-8 document IDs. Close readers and indexes when finished. Rust publication budgets also apply. A body larger than 1 MiB can still supply ranking terms when Go skips its oversized passages.

### Give titles or headings more weight

Use a [weighted fields collection](composition.md#publish-a-collection)
when a title match should outrank an otherwise equal body match.
For example, give the title weight 4 and the body weight 1. Indicis
scores the fields separately and keeps the original title and body
on the result card. Supply headings as a custom field only if they
are public.

Use `search.BuildCollection` for v2, [`search.BuildCompact`](static-v3.md)
for v3 or [`search.BuildPagedCollection`](static-pages.md#stream-a-collection)
for v5. In v3 and v5, [BM25F](static-v3.md#combine-field-evidence) can
combine evidence from terms split across fields. A v1 index
uses one set of term frequencies and lengths for the combined title and
body. Repeating a title changes those lengths and produces different scores.

## Loading shards

Use `search.OpenLazy(fsys)` for occasional queries. It reads the manifest, then loads postings on demand and opens cards only for the requested hits. Handle the error from `hits, err := reader.Search(query, limit)` because a later read can fail. Use `search.Open(fsys)` to load the index up front for repeated searches.

To choose at runtime, call `search.OpenWithMode(fsys, "manifest.json", mode)` with `search.Lazy` or `search.Eager`. Both modes return a reader with the same error-returning search method. Go and Rust readers accept up to 4,096 query bytes, 64 tokens and 128 Unicode scalars per token.

Go’s `reader.PostingFiles(query)` and Rust’s `reader.posting_files(query)` list the initial paths in query order without reading any shards. A host can warm its own filesystem or object cache. Both readers discard decoded lazy shards after each search.

In JavaScript, call `await reader.loadManifest()` on focus if appropriate. After a short pause in typing, `await reader.prefetch(query, {signal})` warms the postings cache in batches of up to four. Abort obsolete requests with an `AbortController`. Prefetch never loads typo candidates, result cards or passages. A normal query needs no prefetch.

## Browser

For modular loading, follow the [Go embed migration](browser.md#embed-in-a-publisher).
The separate `embed/go` module lets a publisher ship just the engines and
analysers used by its indexes.

For a self-contained reader, write the script and licence from the
[Go asset module](../embed/go) using the same `search.Writer` as the publisher.

```go
// import assets "github.com/jmylchreest/indicis/embed/go"
for name, data := range assets.Standalone() {
    if err := dst.Put(name, []byte(data)); err != nil { return err }
}
return nil
```

This needs only Go. Importing `search` alone leaves the script out of your binary. Keep the script’s attribution and distribute its [Apache-2.0 licence](../embed/go/LICENSE).

Alternatively, copy [search.js](../js/search.js) and the generated `public-index/` directory to your web root. Run this code in a module at the root.

```js
import {createReader, snippet} from './search.js';
const reader = createReader({base: '/public-index/', manifest: 'preview.json'});
const controller = new AbortController();
const hits = await reader.query('rollback', 8, {signal: controller.signal});
const previews = hits.map(h => snippet(h.text || h.excerpt, h.match));
```

Render segments as text nodes. Abort superseded requests with the controller. The reader caches decoded objects, sorts keys once per accessed shard and leaves request scheduling to the browser or custom `fetch` implementation. It loads independent postings shards together, fetches trigram shards only for missed terms and loads result cards after ranking. Concurrent local lookups without cancellation share pending requests. Independently cancellable requests share completed data. Remote sources retain per-site deadlines and URL checks. Multiple readers can be composed with `createMultiReader` or `createHybridReader`. Hybrid retrieval requires a caller-supplied semantic reader.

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

Go rejects a body larger than 1 MiB when passages are enabled. To keep indexing the entire body and publish only its preview, use `search.BuildOptions{Passages: true, SkipOversizedPassages: true}`. Other pages still get passages. The limit counts UTF-8 bytes before whitespace normalisation. This setting does not redact indexed terms. Rust retains its separate 1 MiB limit on the combined title and body.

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
const previews = hits.map(hit => reader.snippet(hit.text || hit.excerpt, hit.match));
```

If the introduction mentions only `image`, both opt-in strategies look for a passage containing both terms. A tie or failed lookup keeps the preview. Each selected result needs at most one directory and one passage request. Repeated query terms count once.

### Highlight fuzzy matches

Each static result card carries a `match` object. Pass it in place of the query string to reuse the analyser and spellings selected during ranking. A search for `grayscale masks` can then highlight `Greyscale masks` with the original spelling. Passing a string still performs prefix matching only.

```js
const [hit] = await reader.query('grayscale masks', 1);
if (hit) {
  const title = reader.highlight(hit.title, hit.match);
  const preview = reader.snippet(hit.text || hit.excerpt, hit.match);
  const occurrences = reader.countMatches(hit.text || hit.excerpt, hit.match);
}
```

`rank()` still returns IDs and scores. `hydrate()` adds the match information for the selected cards. Multi-reader results keep the originating site's matches. For a custom renderer, `match.analyser` identifies the profile and `match.terms` holds one entry per distinct query term. A string matches a token prefix. An array lists exact indexed spellings for one fuzzy term in this document. Count the group once for coverage and each matching token once for occurrences.

Use `reader.snippet()` to apply the reader’s strategy when formatting. The standalone `snippet(text, query, {snippetStrategy: 'density'})` also works on text you already have, without making requests. With more than 32 distinct terms the reader keeps the preview and anchors on the first match.

### Unicode matching

Existing publishers default to `simple-1`. It lowercases characters independently, splits at combining marks and distinguishes Greek final sigma. Existing indexes keep those rules.

For code symbols, see [identifier analysis and equality filters](static-v3.md#search-code-and-filter-by-metadata).

Choose [`simple-2`](static-format.md#unicode-17-analysers) for multilingual text. It matches `μέσος` with `ΜΈΣΟΣ` and decomposed accents with precomposed letters. Cyrillic `ё` and `е` remain distinct. Choose `simple-2-full` to also match `Straße` with `STRASSE`.

- CLI publishers accept `--analyser simple-2` or `--analyser simple-2-full`.
- Go publishers take `search.BuildOptions{AnalyserID: search.Simple2ID}` or `search.Simple2FullID`.
- Rust publishers use `publish_static` with `Analyser::Simple2` or `Analyser::Simple2Full`.

Update readers before rebuilding with a new profile. Readers select it from the manifest. In JavaScript use `reader.analyse`, `reader.highlight`, `reader.countMatches` and `reader.snippet` after loading the manifest or querying. Before loading they default to `simple-1`. Standalone helpers accept an optional final profile ID, except `snippet`, which takes `{analyser: 'simple-2'}`. Highlights preserve the original spelling.

## Verification

From the repository root, run the following commands. Tests use the [pinned fixtures](../crates/indicis/tests/colophon) and open fresh Rust publications with both readers.

```sh
cargo build --locked -p indicis-cli
export INDICIS_BIN="$PWD/target/debug/indicis"
bun install --frozen-lockfile --ignore-scripts
bun run test
node --test js/*.test.mjs
(cd go && CGO_ENABLED=0 go test ./search/... && go test -race ./search/...)
```

The Go package, ES module and format description derive from Colophon search at 24749d2 under Apache-2.0.

### Benchmark static indexing

Run the Rust suite with `cargo bench --locked -p indicis --bench publication`. It times publication with and without fuzzy shards, then measures lazy queries with a reused or reopened reader. Run the Go suite with `(cd go && CGO_ENABLED=0 go test ./search -run '^$' -bench 'Publication|StaticReader' -benchmem)`. Both publishers use 100 synthetic pages with Unicode text, metadata and passages. The reader benchmarks have different datasets and cache policies.

The Go benchmark starts with Go documents and writes to a copying in-memory sink. Timing includes serialization, Rust indexing, compression, callback copies and manifest decoding. Library loading, document preparation, rendering and deployment are excluded. Go allocation figures omit the Rust heap. Compare total emitted bytes using `output-B/op`. Switching from the older Go writer changes object names and can invalidate cached files.

For a local workload, set `INDICIS_BENCH_DOCS` to the absolute path of a JSON array captured by marshaling public `[]search.Doc` immediately before `Build`. Keep the capture outside Git. CI runs only repository-owned synthetic workloads.

## Application data

Today v1 separates the searchable title and body from string-valued display metadata (`meta`). Metadata does not contribute to ranking. Missing and null preview text are accepted. The browser exposes null for missing text, Rust uses `Option<String>` and Go returns the empty string. Use a fallback for empty strings too.

For an application with arbitrary JSON, the fastest existing route is to keep that object in the application and resolve only the returned IDs. Batch lookups and bind them to the same generation as the index. The general ranked store also supports field policies, weights, tags and selected result fields.

A possible static extension would accept explicit index-only keywords and an optional opaque payload in the content-addressed result fragment. Keep the payload out of postings and manifests. The application owns rendering and validation. All published objects are accessible regardless of whether a search returns them. Separate keyword weighting would need defined scoring semantics and parity tests across readers. These extensions are proposals.

## Query input and errors

Rust, Go and the bundled browser engines accept up to 4,096 UTF-8 bytes of query input, 64 analysed tokens **before** deduplication and 128 Unicode scalars per token. The raw byte bound applies to text input. Rust `search_terms` and Go custom analysers also check their output token counts and lengths. The Rust iterator stops after the first excess term. A typo expansion can visit up to 10,000 distinct vocabulary terms for one token. Multiple matching trigrams for the same term consume one slot. Exact prefix matches bypass this fallback.

- Rust returns `Error::Limit`. In Go use `Reader.Search`, `Index.SearchChecked` or `Query` and check `errors.Is(err, search.ErrLimit)`. Legacy `Index.Search` returns nil on error and an empty non-nil slice on a successful miss. A length check alone loses the distinction.
- Browser queries reject with `RangeError` when these limits are exceeded. Handle rejection before displaying results. The browser consumes fuzzy candidates as it visits each page or shard. Multi-engine fusion still requires complete ranked lists. A federated caller should inspect each source's status.
- Passage and snippet budgets affect presentation only. They never cap the number of matching records. A publisher can choose to omit oversized optional passages while still indexing the complete document.

Run `bun scripts/static-capacity.mjs target/release/indicis` to compare the Rust CLI with the modular browser reader. Each v4 publication contains one page of source text with thousands of distinct terms sharing a prefix. On Linux with Bun 1.4.5 the first typo query at 9,999 and 10,000 candidates fetched six objects (180,054 and 180,113 bytes). At 10,001 candidates both readers returned errors and the browser stopped after four reads (90,483 bytes). Repeated queries used zero additional fetches. A subsequent exact lookup still returned the correct document in all three cases.
