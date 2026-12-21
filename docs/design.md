# Choosing an index

Use the smallest index that answers the question your application asks. A shell picker usually needs the ten most recent matches. A document search may need the best matches across the whole collection.

| Workload | Start with | What the reader does |
| --- | --- | --- |
| Records already in memory | [Index](usage.md#local-application-api) | Searches eligible records. Use `recent` to stop once a page is full. |
| An append-only history | [Segment and Segments](segments.md) | Merges a compact base and updates in time order. |
| Ranked records on disk | [Database](embedded.md) | Opens a committed generation and reads the blocks needed for the request. |
| Repeated queries against one generation | [Resident](resident.md) | Loads an authorised view once. Recreate it when the generation or access changes. |
| Public documentation | [Static v1](static.md) | Scores terms with BM25. The browser fetches shards on demand. Go opens a complete index for reuse. |

## Matching and ordering

A literal search for `prod ctl` requires both fragments. Flags, punctuation and case matter. Use [query syntax](usage.md#local-application-api) for phrases and exclusions, or a named analyser for token matching. The engine never evaluates commands.

Keep a stable namespace and ID for each record. A newer write to the same identity replaces the old record, even if its timestamp is earlier. Resolve replacements and deletions before filtering. Check access before ranking or counting. When several records have identical text, choose the newest eligible occurrence if the user asks for a distinct recent page.

## Data ownership

The host authenticates sources and decides which records a caller may see. It must invalidate outstanding queries, cached results and snapshots when access changes. For sensitive metadata, index only permitted labels and resolve opaque IDs after rechecking access. Keep secret values out of the index.

The [binary specification](../SPEC.md) defines the stored records. The [static specification](static-format.md) defines a separate public format. A static index contains readable text and metadata even when the UI hides a result.

## Checking changes

Compare history queries against the [synthetic cases](../crates/indicis/tests/history-cases.json) and an exact scan. For static search, run the [shared reader tests](static.md#verification). Confirm matching IDs, order and scores before comparing timings. Report first queries separately from repeated ones.
