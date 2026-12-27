# Incremental range commits

Use range commits for a plaintext ranked file store when the writer
cannot retain every block descriptor or the split map, directory
references and optional summaries are approaching the 64 MiB root
limit. **Upgrade every reader, writer, verifier and maintenance tool
before the first range commit.** Older versions reject the new root.
Existing stores keep their current format until the host opts in.

## Write a generation

Close the ordinary writer first. Each call takes the exclusive file
lease, checks the latest generation, applies a normal batch of complete
upserts followed by deletions and publishes the successor last. The
last upsert for each key wins. An empty batch upgrades the format.
Start with an existing database, even if it contains no rows.

```sh
echo '{}' | indicis db commit-ranges demo 1
echo '{"records":[{"namespace":"ns","id":"42","text":"example"}]}' |
  indicis db commit-ranges demo 2
indicis db verify demo
```

Use `indicis::commit_ranges(path, expected, changes, cancel)` in Rust
or `indicis.CommitRanges(ctx, path, expected, changes)` in Go. Each
returns the new generation. A stale head returns `Error::Expired` or
`ErrStaleGeneration`. A busy lease returns `Error::Cancelled` or
`ErrBusy`. Keep batches small enough for the caller and binding.
Check the published generation before retrying an uncertain write.

Retain the previous generation through rollout. Use a current tool to
republish it with `indicis db rollback demo HEAD PRIOR` before reverting
software. This discards the visibility of later edits. Retain their
source log if they need replay. Collection must understand every
retained version. A version 4 merge keeps version 4 even when it removes
the last split.

## Work and limits

- On an ordinary file store the first call streams the legacy root
  through checksum validation. It sorts routing entries in 8 MiB runs
  on the system temporary filesystem. Use a private temporary directory
  with room for the runs and their merge. The writer joins directory
  entries, postings and summaries in depth-first order, converting
  inline descriptors in groups of 64. It retains the header and active
  path. Existing large leaves split when edited.
- Private overlay upgrades also stream the retained base and the private
  delta. A replacement or tombstone suppresses the entire inherited leaf.
  After promotion, opening still hashes the base to verify its identity
  without decoding its original routing map. Ordinary access to older
  overlay generations still resolves their inherited descriptors.
- Later calls read the root and follow the edited hash paths. A changed
  leaf is repacked. Other leaf references are reused. Each updated path
  copies its ancestors. The writer drops the optional generation-wide
  frequency catalogue and invalidates postings for rewritten leaves.
- A rewritten leaf splits above 4,096 rows or 4 MiB of estimated record
  data. A single large row is subject to the normal record and storage
  limits. Splits consume one additional hash bit up to depth 62. An
  unrepresentable split fails before publication. A single hot key
  still belongs to one owner.
- During migration of a large leaf, the writer flushes groups between
  input blocks and checks for duplicates when merging staged groups.
  Memory includes the supplied batch, root, path, one group, one
  decoded block and encoding buffers. The estimates are packing
  targets. They do not cap process RSS. Interrupted work and temporary
  generations of a subtree can leave unreferenced objects for GC.
- The file backend still enumerates names to check the current head.
  This takes time proportional to directory size with bounded memory.
  The regular database writer, compactor and collector still hydrate
  descriptors. Lazy and budgeted readers open and refresh the small
  root, then stream ranges depth first at query time. Corrupt ranges
  fail the query. Even selective queries visit all routing pages.
  Resident readers, snapshot tools and replica staging still expand
  the tree. Each replica needs the complete routing tree.

## Version 4 format

Use the existing checksummed ranked commit encoding. The root has
`version` 4, generation, weights, optional compression and catalogue,
and a `ranges` object mapping decimal IDs 0 through 31 to page names.
Omitted ranges are empty. The inline block, directory, postings and
split collections must be empty. An empty `summaries` object enables
per-leaf masks. An absent or null value disables them.

A page is a raw UTF-8 JSON object of at most 16 KiB. Its name is
`range-` followed by the lowercase hexadecimal SHA-256 of its stored
bytes. The `id` must equal the expected prefix ID using the existing
[hash routing rule](storage-contracts.md#routing-and-movement).
The `node` field has exactly one alternative.

- `branch` contains two nullable page names. For a prefix at depth
  `d`, the child IDs are the parent ID plus 2^d and plus 2^(d+1),
  respectively. Null denotes an empty leaf. A branch at depth 62 is
  invalid.
- `leaf` contains `directory`, the existing directory descriptor,
  `summary`, the 256-word trigram mask or null, and `posting`, an
  optional posting descriptor or null. The mask must agree with the
  root's summary mode.

For example, the following bytes without a trailing newline describe
an empty split at prefix 0.

```json
{"id":0,"node":{"branch":[null,null]}}
```

The name is
`range-5da79ac6c96eeb2974ceff17eed23ae23b873d3d755a33a246655757079f0d43`.
The [wire test](../crates/indicis/tests/routing.rs) checks those bytes
and rejects the same page under another prefix.

## Capacity experiment

Run the [Linux fixture](../scripts/range-capacity.py) with a private
temporary directory and sufficient space for several hundred MiB.

```sh
cargo build --locked --release -p indicis-cli
for depth in 6 10 14; do
  python3 scripts/range-capacity.py target/release/indicis "$depth"
done
```

The fixture creates real JSON primary blocks, directory pages and dense
trigram masks. At depth 14 the original version 3 commit occupied
67,106,488 bytes. Legal trailing JSON whitespace tests one byte below,
exactly at and one byte above 64 MiB. The oversized commit failed
without publishing a successor. The exact-limit upgrade succeeded.
Four more populated leaves took the equivalent flat metadata beyond
the old limit. The new root occupied 2,709 bytes. Verification counted
13,546 live records.

The following local release run measured a single replacement after
migration. RSS is the sampled Linux process high-water mark. Stored
bytes include the new commit, routing pages, directory and block.
The writer used no spill files. The first and repeat searches ran in
fresh processes with the OS cache intact.

| Populated leaves | Edit RSS KiB | Edit ms | Input / written bytes | New files | First / repeat search ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 5,908 | 30 | 63 / 5,872 | 5 | 4 / 5 |
| 1,024 | 5,876 | 20 | 64 / 6,578 | 9 | 26 / 26 |
| 13,546 | 5,796 | 49 | 66 / 7,289 | 13 | 241 / 233 |

The previous largest migration took 121 seconds and reached 167,200 KiB.
The streaming upgrade of the same 64 MiB fixture took 87 seconds and
peaked at 21,240 KiB. The following single-key edit used 5,952 KiB and
wrote 7,289 bytes across 13 files.
Subsequent selective searches opened one directory and one primary
block each after loading the routing pages. The first reached 36,640
KiB. Deployment costs depend on filesystem latency and the number
of small immutable files.

A separate skew test placed 9,000 records in a single original bucket.
A range edit produced four leaves of 2,269, 2,251, 2,258 and 2,222 rows.
The filtered query matched the prior CLI's 3,000 hits, grouped count
and first 100 ordered results including scores and projections.
The CLI at 749bf58 rejected the upgraded head and verified all 9,000
records after rollback.
