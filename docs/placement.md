# Place a ranked snapshot across file stores

A host can distribute a retained plaintext generation across independent
directories or mounted filesystems. The writer remains exclusive. The
host controls which replicas serve each logical leaf. Indicis searches
the primary data with [the same exact ranking and cursor rules](embedded.md#search-across-partitions).
No source database or directory listing is needed at query time.

## Stage and publish

1. Pin the generation for the whole deployment. Get the populated leaf
   IDs from the matching routing map and authenticate the resolved
   commit digest from snapshot verification. Never take paths, a digest
   or a placement from a search client.
2. Allocate a dedicated private directory per replica store. Assign each
   populated leaf to at least two distinct failure domains if one may
   fail. Reserve space and stage one destination at a time with
   `indicis::stage_replica` or Go's `indicis.StageReplica`. Each call
   holds a source lease. It needs permission to create that lease.
3. Pass a `ReplicaTransfer` with the generation, digest, populated
   partitions and a byte budget. An empty list copies only the root.
   The budget counts newly written object payloads, including the root.
   Existing objects are verified before reuse. A failed transfer can
   leave verified objects. Keep the previous placement active and retry
   with a fresh allowance. Quarantine damaged copies before restaging.
4. Publish the complete `Placement` atomically after all transfers
   succeed. Compare both the expected previous placement and ownership
   epoch. Use a fresh epoch even on rollback. Retain previous placements
   through active reads and the rollback window. Coordinate reclamation
   across all placements and pending transfers.
5. Call `indicis::search_placed` or Go's `indicis.SearchPlaced` with the
   placement and a normal partition request. Rust accepts an access
   predicate. Go and the CLI require pre-authorised data. Put healthy
   replicas first. The reader retries missing, unreadable or corrupt
   objects in order and fails the request if no verified copy remains.
   The host can change replica order between pages. The logical commit,
   query and scope stay fixed. Keep the physical counters private.

The CLI reads a transfer plan from standard input. This example assumes
a trusted digest in `$digest`, generation 3 with only leaves 4 and 7
populated, and existing empty directories `east` and `west`.

```sh
for dest in east west; do
  indicis db stage-replica demo "$dest" <<JSON
{"generation":3,"digest":"$digest","partitions":[4,7],"budget":8388608}
JSON
done
```

After both commands succeed, supply the trusted placement as a JSON
file. In this example the host prefers different stores for each leaf.

```sh
cat > placement.json <<JSON
{"digest":"$digest","roots":["east","west"],
 "partitions":{"4":["east","west"],"7":["west","east"]}}
JSON
indicis db placed-page placement.json <<'JSON'
{"generation":3,"scope":"demo/revision-4","workers":2,
 "decoded_bytes":33554432,"workspace":16777216,
 "query":{"text":"git","limit":20}}
JSON
```

The response adds `attempts`, `bytes` and `failures` to the logical page.
Attempts include retries. Bytes count returned stored payloads, including
corrupt copies. A successful page reports recovered failures.

## Compatibility and limits

A replica stores the resolved commit bytes as `replica-<digest>`, where
the suffix is the lowercase SHA-256 of those bytes. For version 4, each replica also stores the complete routing tree. The selected primary
blocks and directory pages retain their original content names and
codecs. No posting lists, catalogue objects or database commits are
created. A root file can already exist from an earlier transfer to that
store. Only the host's publication establishes readiness.

Keep these partial copies separate from writable databases. Use a full
snapshot export for recovery. Existing clients can keep reading the
original store unchanged. Roll back by publishing the retained placement
or serving the original generation directly. Each search reads the full
root and uses memory proportional to the placement map and retained
matches. A new destination pays for the root even for one small leaf.
The host provides network timeouts, durable coordination, credentials,
placement policy and retention. A blocked filesystem operation can
delay failover.

## Reproduce the local demonstration

Run the [Linux host test](../go/placement_linux_test.go) from the Go
module with a matching local native library. Run each case in a separate
process for the peak memory measurement.

```sh
for mode in uniform range key; do
  CGO_ENABLED=0 go test -tags indicis_local -count=1 -v \
    -run "^TestPlacementWorkloads$/^$mode$" .
done
```

The fixture distributes 1,024 rows across three directories with two
copies per populated leaf. Each window contains 32 complete replacements.
The example requires at least half the requests to hit one leaf for
three consecutive windows, then waits four windows before another
action. If one key accounts for at least half that leaf's requests the
single owner keeps only the last unpublished replacement per key.
Otherwise the example adds a read replica under a 64 KiB budget. This
policy assumes read demand follows the update distribution. A production
host should measure the two separately. Never collapse operations with
independent visibility or ordering requirements.

The test rotates preferred replicas, exercises an old placement during
concurrent reads, rejects stale updates, takes one store offline and
rolls back. It compares ordered hits, scores, projected fields and counts
for filtered queries with a full scan. The following local Linux run
used a debug native build and four concurrent requests.

| Workload | Stored bytes by original store | New bytes moved | Replacements committed | Writes/s | Write amplification |
| --- | --- | ---: | ---: | ---: | ---: |
| Uniform | 56,740 / 58,407 / 56,878 | 0 | 96 | 600 | 7.67× |
| Hot range | 56,941 / 58,577 / 56,971 | 36,864 | 19 | 1,306 | 21.32× |
| Single key | 56,876 / 58,512 / 56,971 | 0 | 1 | 98 | 404.38× |

Writes/s measures committed replacements in one batch. Amplification
divides writer file growth by the JSON bytes of those replacements.
The root dominates small commits here. Replication traffic is separate.

| Workload | First / warm median ms | Mean queue ms | CPU ms | Peak RSS KiB | Queries/s | Object attempts | Bytes read |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Uniform | 6.42 / 8.36 | 32.12 | 284 | 300,280 | 422 | 96 | 1,185,942 |
| Hot range | 9.79 / 9.25 | 32.80 | 288 | 290,856 | 371 | 96 | 1,179,648 |
| Single key | 5.07 / 7.67 | 27.49 | 280 | 298,196 | 478 | 160 | 1,212,800 |

First means the first placed search after staging. The OS cache was
left intact. The 32 warm queries share one arrival time. Queue time
ends at admission. CPU covers process activity during that burst,
including the concurrent old reader. Peak RSS includes setup and scan
checks. Search uses no spill files and left replica bytes unchanged.
These figures describe one local run. They do not measure cold disks,
network throughput or multi-machine speedup.
