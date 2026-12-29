# Can a ranked field discard its source value?

Keep the source value for every field used by today's ranked search.
Even a request for IDs alone can need the original bytes to decide which
records match. [Issue #237](https://github.com/jmylchreest/indicis/issues/237)
investigates a separate option for derived collections whose application
already owns the source.

In Rust, `FieldPolicy.project` controls explicit retrieval. Go supplies
the same `project` flag in the field policy. Leaving it off still stores
the value. Search boosts, highlighting, filtering and aggregation have
their own permissions. A trusted full export or record walk can recover
the value. No setting discussed below changes the current schema or SDKs.

## Which operations remain exact?

This table assumes a named string column is dropped from the ranked blocks.
The primary text, keys and all other columns remain available.

| Operation | Evidence still available | Decision |
| --- | --- | --- |
| Reject a literal candidate | A complete, current [weighted posting list](weighted-pages.md) can rule out a necessary trigram. | Safe to prune. Positive candidates still need verification. |
| Literal, phrase, substring, prefix, syntax and exclusions | Trigrams lose order, repetition and field identity. Short inputs can have no trigrams. | Retain the value for matching and fallback scans. |
| Analysed, fuzzy or compound matching | Folded tokens may need the original spelling, boundaries and order. Some plans bypass postings entirely. | Retain the value. |
| Ranking and highlights | The winning field, whole-field equality, prefix bonus, proximity and original UTF-8 spans can differ for identical postings. | Retain the value even for ranked IDs alone. |
| Filters, groups, facets and projection on the field | A hashed secondary key can identify candidates. Equality still needs collision resolution. Null, missing and present-empty values can all lack trigrams. | Retain exact values and presence states. A cover containing labels also stores those values. |
| Counts, distinct, frequency and ties | Primary text determines duplicate identity and frequency. Filters and matches determine eligible occurrences. | Keep primary text. Authorise and resolve every match before counting, collapsing duplicates or paging. |
| Queries independent of the field | All relevant inputs may still be present. A positive search weight or a context preference can introduce a hidden dependency. | Only safe if the planner proves independence for every branch, including fallback. |
| Export, walks, verification, compaction and recovery | Current tools can read complete records and rebuild dropped or stale accelerators. | Preserve that contract. A missing source value cannot silently become absent, null or empty. |

## Two different answers from the same postings

The [executable example](../crates/indicis/tests/index_only.rs) indexes only
`symbol`, with projection disabled. Both records have the same primary text.
Swap the two symbols in a single commit and republish the IMFP3 pages.

| Query | Before, a = `ababa`, b = `babab` | After, a = `babab`, b = `ababa` |
| --- | --- | --- |
| `ababa` | Only a | Only b |
| `abab` | a scores 2 at `[0, 4)`, b scores 1 at `[1, 5)` | b scores 2 at `[0, 4)`, a scores 1 at `[1, 5)` |
| `ab` | Both match, a ranks first | Both match, b ranks first |

The [IMFP3 builder](../crates/indicis/src/engine/durable/postings/weighted/runs.rs)
deduplicates trigram and document pairs within a run. Each symbol supplies
`aba` and `bab`. After collection, the live IMFP3 roots and pages are
byte-identical across the two generations. Each generation has **97 unique bytes**
of uncompressed posting objects, comprising a 45-byte root, a 42-byte
directory and 10 bytes of pairs shared across the two buckets. This excludes
the manifest, primary blocks and filesystem overhead. The [scorer](../crates/indicis/src/engine/query.rs)
needs the prefix position to distinguish these hits. The short query uses
the paged reader's scan fallback.

```sh
cargo test --locked -p indicis --features durable --test index_only
```

The check compares lazy, budgeted and full readers with an in-memory
scan of the original records. It covers reopening, updates before and
after publication, compaction, deletion, verification and full export.
It compares IDs, order, scores, spans, groups, counts and distinct results.
Projection remains denied.

## Two possible designs for a future format

**Exact token membership.** A separate, unranked operation could answer
whether a particular token occurs in one named field. It would need a
versioned analyser, exact token bytes, complete field-specific postings
and stable document identities for every live record. Persist the distinction
between missing, null and present values. Reject ordinary ranked queries,
snippets, projection and analytics requiring the dropped field. Do not
reinterpret an existing literal query as a token lookup. Supporting more
ranking features could require counts, positions, lengths and evidence
for whole-field and prefix bonuses. The primary text dictionary in
[ranked blocks](../crates/indicis/src/engine/durable/binary.rs) refers back
to the source text by offset. It cannot supply this independent vocabulary.

**Application-owned source.** A host could resolve original values from an
immutable snapshot. Bind collection identity, source revision, schema and
content digest to the [snapshot contract](snapshot-contract.md). Pin that
revision for as long as a reader, retained generation or recovery job needs
it. Check access before resolving values. Resolve every required candidate
before scoring, including all eligible rows in a fallback scan. Looking up
only the final hits is too late. Fail the whole request on unavailable,
stale or mismatched content. Include source reads in the budget.

Both designs would need an explicit, persisted retention policy independent
of projection. Keep full retention as the default for existing and new fields.
Require reader support in Rust and Go before enabling writes. Reject incompatible
schemas and queries as invalid before execution. A reader lacking required
capabilities must reject the snapshot as unavailable. Publish replacements and deletes
atomically with the new evidence. Preserve prior generations through compaction
and recovery. An incomplete index must cause an error if there is no complete
source to scan. A policy change requires rebuilding from authoritative data.
Postings can disclose term membership. Fragments reveal substrings and
some dictionaries and covers contain whole values. Omitting the source
does not guarantee redaction. Apply the collection's access policy to each
of these objects.

Neither alternative currently provides equivalent ranked results from
the existing postings alone. The 177,472,307 bytes of signatures, documentation
and definitions in the Linux replay in #237 describe the original string
payloads. They cannot be counted as a saving. Before adopting
either design, compare equivalent queries and recovery against retained
records, including sparse updates and failures. Count all field data,
side structures and retained generations. Report bytes written per logical
edit through compaction, source traffic, peak RSS and cold and warm p95
latency with the same cache and access policy.
