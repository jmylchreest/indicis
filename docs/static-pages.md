# Stream a static publication

Choose version 4 for a public single BM25 index that would exceed the
[legacy build limits](capacity.md). The publisher takes source documents
one at a time. It never opens an earlier manifest. Rebuild from the original
documents because an old preview can omit indexed text. Use v5 for
named plans and weighted fields. Keep v2 or v3 for equality columns.

## Deploy

Upgrade Rust, native, Go and browser readers first. Use a fresh directory
and a private temporary filesystem with enough free space for sorting.
The CLI reads one JSON document per line with `--paged`. The default
publisher still takes a JSON array and emits v1.

```sh
printf '%s\n' '{"id":"one","title":"Quick start","url":"/start","body":"Deploy safely"}' \
  '{"id":"two","title":"Recovery","url":"/restore","body":"Roll back a deployment"}' |
  indicis publish public-next --paged --passages
echo '{"text":"deploy","limit":5,"fuzzy":true}' | indicis colophon public-next
```

- In Rust call `publish_paged` with a fallible document iterator, publication
  options, analyser, passage flag, static settings, scratch directory and
  sink. In Go use `search.BuildPaged(next, scratch, dst, opts)`. Return
  `io.EOF` at the end of input. Each document crosses the native boundary
  separately. Built-in static analysers and BM25 settings work in both.
- Use Rust `Reader::open`, Go `search.OpenLazy` or a budgeted snapshot.
  Eager loading is unavailable for v4 and v5. Automatic retention stays on demand.
  Open the browser reader over HTTPS or localhost for Web Crypto. Serve
  stored gzip bytes without HTTP content decoding. The same modular and
  standalone readers support all five versions.
- Publish public information only. Cards expose previews and metadata.
  Passages expose the full public body. The analyser, prefix expansion,
  optional per-token typo fallback and ID tie order follow v1.
- Store identical repeated paths idempotently. The sink receives the
  manifest last. A failed source, duplicate ID, full scratch device or
  object write may leave unreferenced objects. Verify the new release
  before switching traffic. Keep previous generations and their objects
  until readers drain. Roll back by restoring the prior manifest and
  matching reader assets. A client built at a48a797 read v1, v2 and v3
  in the compatibility check and rejected v4.

## Stream a collection

Go and Rust can stream a collection without first collecting documents
or building a map of every heading in memory. Here is a Go publisher
using a caller-supplied `next func() (search.PagedDocument, error)`.

```go
fields := []search.Field{
    {Name: "title", Source: "title", Weight: 4},
    {Name: "heading", Source: "custom", Weight: 3},
    {Name: "body", Source: "body", Weight: 1},
}
collection := search.Collection{
    Engines: map[string]search.Engine{
        "best": {Type: search.Fields, Fields: fields},
        "combined": {Type: search.BM25F, Fields: fields},
    },
    Plans: map[string]search.Plan{
        "default": {Engines: []string{"best"}},
        "combined": {Engines: []string{"combined"}},
        "both": {Engines: []string{"best", "combined"}, Fusion: search.RRF},
    },
}
opts := search.BuildOptions{Fuzzy: true, Passages: true, SkipOversizedPassages: true}
manifest, err := search.BuildPagedCollection(next, scratch, dst, opts, collection, search.CompactOptions{})
```

Return `search.PagedDocument{Doc: doc, Fields: map[string]string{"heading": heading}}`
for each document and `io.EOF` at the end. Leave `Field.Text` nil. Each
distinct custom name must have exactly one value per row. Use an empty
string for a missing heading. Title, body, full text and each named
custom field are separate inputs. Multiple engines can share an input
with different weights or BM25 settings. The writer sorts posting rows
and IDs externally. It writes each projection once. All projection metadata lives in pages or their
directories, so `CompactOptions.InlineBytes` has no effect.

Rust takes an iterator of `Result<(Document, BTreeMap<String, String>), Error>`
in `CompactOptions::publish_paged`. Use empty custom text maps in the
schema and set `StaticSettings::allow_large` to rank bodies over 1 MiB
without publishing their passages. The corresponding Go option is
`SkipOversizedPassages` when passages are enabled. Normal documents
retain their query-aware passages. The encoded Go input frame includes
the document and all custom fields and must fit within 16 MiB.

The [v5 benchmark](../benches/streamed_static/README.md) records peak
memory, scratch space, publication size and cold reads beyond the
compact build limits. Allow memory for the largest input row and its
distinct terms in addition to the sort buffers.

## Format

A v5 root contains `v`, `analyzer`, `docCount`, one `documents` tree,
`projections`, `engines` and `plans`. Each projection has `avgdl` and
two trees, `terms` and `grams`. The analyser, engine settings, numeric
projection references and plans follow [compact collections](static-v3.md).
Every projection shares the same document ID space. Readers can reuse
a projection's matching postings across engines before fetching the
cards selected by the final plan.

The v4 JSON root contains `v: 4`, `analyzer`, `bm25`,
`docCount`, `avgdl` and `pages`. The latter has three entries. Each
entry is null for an absent tree or holds `file` and `height`. A file
is `index/<sha256>.json.gz` with a lower-case digest of the stored
bytes. Height zero means a leaf. A branch holds up to 128 triples
`[first, last, file]` in increasing scalar order. Each inclusive bound
contains at most the first 128 Unicode scalars of its key. Visit all
overlapping intervals, including equal boundaries, then check full keys.

| Tree | Sorted leaf rows |
| --- | --- |
| documents | `[id, fragmentPath, 0, 0]` |
| terms | `[term, id, frequency, documentLength]` |
| grams | `[paddedTrigram, term, 0, 0]` |

The builder sorts 8 MiB runs by estimated row and string bytes, merges
pairs of runs on disk and targets 512 KiB of JSON per leaf. A single
larger row can occupy its own page. A hot list may span many pages.
The reader computes document frequency across the entire matching list
before ranking. It opens document pages for selected IDs and fetches
their cards. Unchanged objects keep the same address across input orders.

The token total is a checked u64. Document count, frequency and document
length remain checked u32 values. IDs are limited to 1 MiB. The v4
combined title and body limit is 1 MiB. Each stored or decoded object and each CLI or
native input frame must fit in 16 MiB. Allow space for the largest
analysed document and output buffers. Scratch use scales with encoded
rows, including repeated IDs and repeated term text in fuzzy rows.
For v4 and v5 the writer limits posting expansion per document to
64 MiB across projections, counting ID bytes, term bytes and 16 bytes
per distinct posting. Each term has a separate 64 MiB fuzzy expansion
budget, counting its bytes plus 12 for each distinct trigram. This
limits the cost of repeating an exceptionally long ID or term in sort
runs. Exceeding either budget returns a limit error before publication.
Use a quota-controlled scratch volume. Sorting cleans up its temporary
files when it returns. Broad queries still have [query limits](capacity.md)
and retain the matching posting lists. The Rust reader charges decoded
pages against the query budget, normally 64 MiB.

## Linux release measurements

Run `python3 scripts/static-capacity.py target/release/indicis` after
`cargo build --locked --release -p indicis-cli`. The generated sources
exercise one below, at and one above both 64 MiB of legacy source
accounting and four million tokens and distinct-vocabulary trigram
positions. All six builds succeeded. The hot list uses 180,000 IDs of
90 bytes each. Both the equivalent flat document map and its posting
list exceed the old 16 MiB decoded object limit.

| Input | Peak RSS KiB | Peak sampled scratch bytes | Stored bytes | Files | Root bytes | First / repeat ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 3,999,999 tokens | 38,396 | 172,993,603 | 7,233,847 | 209 | 429 | 4.83 / 6.01 |
| 4,000,000 tokens | 38,376 | 172,862,329 | 7,233,808 | 209 | 428 | 4.12 / 4.48 |
| 4,000,001 tokens | 40,524 | 173,714,139 | 7,234,004 | 209 | 430 | 4.27 / 3.64 |
| Hot list | 27,512 | 81,649,622 | 1,215,425 | 104 | 427 | 147.11 / 125.72 |

Times include fresh CLI processes with OS caching. RSS and scratch
samples exclude the source generator. The four-million-plus-one case
wrote about 537 MB including scratch, roughly 74 times the compressed
output. The highly repetitive hot fixture wrote about 180 MB. Disk
bandwidth and free space matter. In the [request test](../crates/indicis/tests/static_pages.rs)
with 22,000 matches, opening required one root request. A top-one
lookup needed six more requests including the card.
