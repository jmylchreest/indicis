# Snapshot and partition contracts

This design guides [the storage implementation](https://github.com/jmylchreest/indicis/issues/170).
For the APIs available today, see [embedded storage](embedded.md) and
[reader leases](host-store-leases.md). A consumer can now open a fixed
ranked snapshot without a directory listing, write permission or a running
service. For a host that owns its records, see the [encrypted journal
example](segments.md#rebuild-a-timeline-from-an-encrypted-journal).

## What applications own

An application can keep its own authoritative log and discard the entire
derived index. It can also use a durable Indicis collection as the source
of truth. In either case the host authenticates the root, grants access,
chooses a backend and provides any encryption keys. Indicis validates
objects and implements indexing, visibility and search. The host owns
network transport, placement, fencing and distributed coordination.

| Mode | What a reader pins | What a write publishes |
| --- | --- | --- |
| Immutable | An authenticated root identified by content | A separate snapshot |
| Mutable | One committed root and its routing version | A successor conditional on the expected root |
| Private overlay | A specific base root and an ordered set of private changes | A new private root bound to the same base |

Each mode supports independent residency choices. Opening a snapshot
must never imply loading the entire collection into memory.

## Object and root contracts

[Snapshot contract v1](snapshot-contract.md) defines the portable ranked root, required capabilities and streamed reference inventory for a retained plaintext generation.

Keep the existing exclusive `Storage` API available to local writers.
A read-only source needs only bounded reads by immutable identity.
An archive maps these reads to byte ranges. A host can map them to a
local cache or object store. An immutable source with guaranteed retention
does not need a lease directory.

| Operation | Required behaviour |
| --- | --- |
| Open | Resolve one trusted root. Check format, required features, schema, analyser and routing version before serving results. |
| Read | Check lengths and offsets before allocation. Verify the addressed bytes before decoding. Enforce decoded limits independently. |
| Pin | Guarantee that every reachable object stays readable until release. Fail closed if retention cannot be established. |
| Refresh | Pin and validate the successor, recheck publication, swap the reader, then release its old pin. Keep the original reader usable on failure. |
| Create | Persist an immutable object without overwrite. On a name collision, verify the existing payload before reuse. |
| Publish | Atomically advance the expected root after all dependencies are durable. Reject stale ownership or a stale root. |
| Collect | Reclaim only unreachable objects after checking readers, writers, retained generations, shared bases and pending transfers. Defer deletion on uncertain reachability. |

A root carries collection identity, generation, required capabilities,
routing version and references to paged directories. References carry
object kind, format, verification identity, codec and checked lengths.
Physical locations belong to the host. Confidential stores may require
keyed identifiers. A content checksum alone cannot establish who
published a snapshot.

An absent optional accelerator permits exact fallback. A missing or
damaged referenced object is an integrity failure. A query that cannot
finish within its resource budget returns an explicit error. Neither
condition may produce an apparently complete subset of hits.

## Publication, recovery and sharing

1. Pin the expected root and stage new objects under a protected writer
   or transfer lifetime. Reuse verified objects within the same trust domain.
2. Write changed directory paths from leaves to root. Keep unchanged
   subtrees shared. Validate the proposed reachable set before publication.
3. Commit the root last. A local writer holds its exclusive lease.
   A distributed host must condition the update on both the expected
   root and the current ownership epoch. If that guarantee is unavailable,
   allow only immutable publication.
4. After an ambiguous outcome, reopen and compare the published identity
   before retrying. Rollback publishes a successor referencing a retained
   snapshot and must respect current revocation and deletion policy.
5. Protect the source while copying a snapshot. Publish the destination
   only after its dependencies are durable. Independent copies must
   survive source collection. A thin overlay requires a durable base pin
   or an explicit retention guarantee from its provider.

An object shared across stores needs collection coordinated across the
entire sharing domain. A private store cannot infer that an external
reference has expired from its own local listing.

## Local private roots

[File overlays](embedded.md#private-overlays) copy a plaintext base into a
private directory. Creation walks only the selected root. The private writer
publishes an immutable `commit-N` after installing the retained objects.
An `IOV1` commit contains four magic bytes, a 32-byte SHA-256 checksum of
the following JSON and the JSON body. The body binds the exact base
commit digest, sorted partition tombstones and a cumulative private
manifest. Per-key deletions within a changed leaf are reflected in its
replacement blocks. Only unchanged descriptors are inherited. A layout
transition between inline and paged manifests supplies all descriptors.
The private root supplies its own routing, catalogue and posting references.

The file adapter resolves a single private root and its base into a
regular manifest. Both the stored delta and resolved root must fit the
object limit. Readers and maintenance operate on that one logical
generation. The hidden base stays outside private object collection.
A standalone export traverses the resolved manifest and requires no
overlay support on the receiving side beyond support for its ranked format.

## Routing and movement

[Version 4](range-commits.md#version-4-format) stores the same logical prefixes in immutable routing pages.

[Local ranked writers](embedded.md#adaptive-partitions) use the low five
hash bits for versions 1 and 2. Version 3 adds a strictly increasing
`splits` array of internal partition IDs. Begin with leaves 0 through 31.
Each split replaces one leaf with both children, even for empty ranges.
Every internal node must have its ancestors listed. Only leaves may own
directory or posting entries. Primary descriptors remain in paged trees.

Hash the little-endian 64-bit namespace byte length, namespace bytes
and ID bytes together with SHA-256. Read the first eight bytes as a
little-endian unsigned integer. At depth `d`, encode a leaf as
`(1 << d) + low_d_bits - 32`. If that ID is split, consume one more bit.
Depth is bounded at 62. The manifest generation pins the routing map.
Inserts, replacements and deletes use the same rule. Placement and block
encoding do not enter the hash.

The current implementation fences concurrent edits with an exclusive
local writer throughout migration. Distributed ownership and live
cross-store movement remain host responsibilities.

For example, split prefix `01` into `010` and `011`. Build both children
from a pinned parent, replay changes through a known commit boundary,
fence the old writer and verify complete, disjoint key coverage. Publish
both children in one routing update. Before cutover a reader sees only
the parent. After cutover it sees only the children. Retain the parent
for prior readers. On failure before cutover, resume from the committed
parent under valid ownership.

Choose splits from sustained byte growth, write rates and maintenance
cost. Replicate read-heavy ranges and use measured latency and queue
depth when selecting an eligible replica of the pinned snapshot.
Coalesce writes to a single hot key under one ordered owner. Bound
concurrent moves, reserve destination space and apply a cooldown before
reversing a split. Hosts can merge cold neighbours under the same
cutover rules.

## Exact search and bounded work

Resolve replacements and tombstones by logical key before filtering,
ranking, counting or grouping. A hidden replacement must never reveal
an older visible value. Authorise before computing user-visible totals.
Use conservative summaries to skip partitions. Merge using stable
logical keys and consistent ranking statistics. Fetch further candidates
when deduplication or grouping exhausts a local result window.

Bind cursors to snapshot, query, ordering and access scope. Reject a
stale cursor when the snapshot or permission scope is unavailable.
A broad query can still visit every partition. Bound parallelism, decoded
bytes, working memory, temporary disk and transfer sizes independently
of total stored rows. See [the capacity tracker](https://github.com/jmylchreest/indicis/issues/169).

## Partition summary format

The optional `summaries` field on a version 2 or 3 ranked root maps
each populated directory ID to 256 unsigned 64-bit JSON integers.
Use the decimal ID strings from `directory`. The value is the bitwise OR
of all block trigram masks under that directory. For each consecutive
three-byte window in each indexed text field, start at zero, multiply by
257 and add the next byte three times. Reduce modulo 16,384. Bit `i` is
`1 << (i % 64)` in word `i / 64`. For example, an empty set of trigrams
gives 256 zero words. A single field containing only `abc` sets bit
9,510, so word 148 is 274,877,906,944 and all other words are zero.
The root checksum covers this field. Hydration
checks the masks against all block descriptors. Only authenticated,
retained roots should be used for selective reads.

[Partition search](embedded.md#search-across-partitions) checks this
mask, then existing internal directory child summaries, then individual
block masks. A positive test always requires further evaluation.
The parallel path uses primary data for exact matching. It does not
truncate candidates per partition or require published posting lists.

In a local CLI check, 8,192 records in 33 partitions had text
`needle sample N` with N cycling from 0 through 82. One also contained
`unicorn`. The root grew from 5,265 to 27,653 bytes. A literal miss
went from 33 directory reads to zero, `unicorn` from 33 to one, and
`needle` stayed at 33. Primary reads stayed at zero, one and 33
respectively. Results matched the previous CLI at 87eb43e after
normalising the generation. That CLI rejected the new field and verified
all rows once summaries were disabled. These are object counts for a
synthetic workload. They do not establish a latency improvement.

## First implementation checks

- Export a pinned ranked generation while a writer commits and collects.
  Open the copy with a source that rejects listing and writes. Compare
  IDs, scores, totals, filters, grouped results and projections with the
  pinned source. Repeat after removing access to the original store.
- Exercise raw and compressed blocks, directory trees, primary and
  weighted postings, list pages, catalogues and partial acceleration.
  Record every object requested on open, a miss and a selective hit.
- Inject failure before and after publication, truncate an object and
  race refresh against collection. Prove that the old snapshot survives
  failed refresh and that an incomplete export never becomes current.
- Check Rust and Go against identical fixtures. Publish a byte-level
  specification and interoperability vectors before enabling new
  encodings. Require explicit opt-in to incompatible writes and test
  mixed-version readers before rollout.
