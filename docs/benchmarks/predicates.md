# Indexed predicates

Enable `indicis.Equality` on a pre-authorised [resident](../resident.md). With a field policy, only fields marked filterable enter the predicate index. Each chunk stores exact strings and numeric keys in field-local ordered dictionaries with sorted 16-bit row IDs. Prefix and inclusive range lookups traverse the matching key interval. `contains` checks the distinct strings for that field and can be expensive on unique paths. Cancellation can wait for this per-chunk work. Budget accounting includes dictionary keys and list capacities. High-cardinality strings can increase the charge substantially, including for filterable primary text.

Presence and explicit nulls use separate masks. An empty list is present without matching a value. Missing means absent, excluding nulls. Multivalued predicates match any element. Exact masks allow complements within the authorised chunk even for nested conditions. The verifier still checks the original row before scoring. Masks are ephemeral for Boolean combinations.

Go diagnostics expose `FilterRows` for predicate matches in indexed chunks before namespace selection, `EstimatedRows` for the combined plan and `RowsVisited` for actual verifier input. `FilterFirstChunks` and `LexicalFirstChunks` count sparse intersections by the posting list chosen to drive traversal. Dense masks and automatic broad-query scans do not increment either. `PostingsRead` counts candidate traversal and excludes dictionary and mask construction.

## Cardinality and order

Run `./scripts/build-purego`, then `go test . -run 'TestFilterCardinality|TestResidentPredicates' -v` under `go/`. The [fixture](../../go/predicates_test.go) has 4,096 rows in a single chunk, a label selected by row number modulo label count and a rare term on the first row. All rows include the common term. Charges include both predicate and trigram indexes. On Linux amd64 the estimate equalled the visited count in all four cases.

| Labels | Term | Charged bytes | Predicate rows | Visited | Traversal |
| ---: | --- | ---: | ---: | ---: | --- |
| 2 | common | 95,332 | 2,048 | 2,048 | Dense |
| 2 | rare | 95,332 | 2,048 | 1 | Lexical first |
| 4,096 | common | 528,204 | 1 | 1 | Filter first |
| 4,096 | rare | 528,204 | 1 | 1 | Equal cardinality |

A separate Go representation check inserted every second row or just row zero into a 4,096-position universe. List bytes are the packed 16-bit payload, mask bytes are 64 unsigned 64-bit words, and Roaring uses `GetSizeInBytes` from the AIDE checkout's Go Roaring v2.33.3 dependency with default containers. These are individual sets, excluding application and allocator overhead.

| Members | List bytes | Mask bytes | Roaring bytes |
| ---: | ---: | ---: | ---: |
| 1 | 2 | 512 | 12 |
| 2,048 | 4,096 | 512 | 4,106 |

The [Rust differential test](../../crates/indicis/tests/predicates.rs) compares indexed and scan results after access filtering, a durable update, refresh and collection. The Go policy fixture excludes 80 higher-scoring rows and checks the eligible top ten, counts and projections. A private AIDE parser and Bolt fixture over 80 generated Go functions matched the exhaustive top ten with language, kind and interior path predicates. The interior fragment matched 40 rows and the same leading prefix matched none.
