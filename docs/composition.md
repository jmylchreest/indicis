# Fusion and federation

**Fusion** combines rankings of the same documents. Give each engine instance
a distinct name and use stable IDs from the same authorised collection snapshot.
**Federation** interleaves independent collections. Document identity is the
pair `(source, id)`. The same ID can appear once per source.

## Experimental API

[Run the three examples](../examples/composition/README.md) with the same inputs.

| Language | Entry point |
|---|---|
| Rust | `indicis::composition::compose(&collections, limit)?` |
| Go | `hits, err := indicis.Compose(collections, limit)` |
| JavaScript | `const hits = await compose(collections, limit)` from `reader.js` or `search.js` |

Supply ranked candidates best first, with finite scores and unique IDs per
input. A collection has a unique source name, a fusion rule and 1–16 inputs.
Each input specifies its engine name, weight and ranked list. Source and
engine names are nonblank and at most 128 UTF-8 bytes. Authorise hits
before composition. These calls do no retrieval or access checks.

| Rule | Use |
|---|---|
| `rrf-v1` | Sum `1 / (60 + rank)` across lists, with ranks starting at one. Use weight 1. |
| `weighted-rrf-v1` | Multiply each rank contribution by the engine weight. |
| `sum-v1` | Sum weighted scores on comparable scales. |
| `max-v1` | Keep the highest weighted score among matching engines. |

Weights must be finite, positive and at most 100. Ties within a collection
use ascending document ID. Each hit includes its source, ID, local score and
per-engine contributions. Federation takes one hit per source in input order
each round until the limit is reached. Zero returns all hits. Unknown rules,
duplicate identities within a list and invalid weights fail the call.

See the [shared cases](../crates/indicis/tests/composition.json) and
[static plan format](browser.md).

## Query a published plan

The [static example](../examples/static/README.md) publishes one experimental
v2 manifest. All three readers run the same named plans over its inline v1
indexes. For example, `combined` fuses BM25 and best-field rankings with RRF.

| Reader | Query on an open reader |
|---|---|
| Rust | `let hits = reader.query("browser", 10, "combined")?;` |
| Go | `hits, err := reader.Query("browser", 10, "combined")` |
| JavaScript | `const hits = await reader.query("browser", 10, {plan: "combined"});` |

The native query helpers enable typo fallback. Rust also offers
`search_plan(text, limit, typos, plan)`. Existing search methods select
`default`, the only plan available on v1. Unknown names return an error.
Go exposes `Query` on both an eager index and a lazy reader. It delegates
validation, scoring and fusion to Rust through purego.

Each reader ranks all matching candidates before applying the final limit.
Lazy readers fetch cards for the winners. A plan covers one collection with
shared document IDs and cards. For separate publications, query each plan
and federate its results using the composition API above. A single input
with `max-v1` and weight 1 preserves a source's fused scores.
