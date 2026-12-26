# Mutable ranked collections in Go

Use [Database](../go/database.go) for pre-authorised records that change between searches. Use the [fixed resident API](resident.md) for immutable data. Both mutable modes use the Rust engine through `indicis_call_v1` and the `database_v1` operation. Call `Close` to release a shared handle. Copies share a lifetime and repeated closes are safe.

## Durable database

Create an empty database in an existing trusted private directory. The native file store takes an exclusive lease until close. `ErrBusy` means the lease could not be acquired. Keep the directory and its contents under the sole control of the owner. The standard embedded Go build writes uncompressed plaintext blocks and cannot read optional codecs it was built without. Retained generations consume disk space. See [storage maintenance](embedded.md) before using the Rust database tools with a closed store.

```go
db, err := client.CreateDatabase(ctx, dir) // indicis.NativeClient
if err != nil {
    return err
}
defer db.Close()
stats, err := db.Commit(ctx, 1, indicis.Changes{
    Records: []indicis.Record{{Namespace: "main.go", ID: "run", Text: "Run"}},
    Delete:  []indicis.Key{{Namespace: "main.go", ID: "old"}},
})
if err != nil {
    return err
}
```

Use `indicis.OpenDatabase(ctx, dir)` to reopen with the stored weights. `Stats` gives the current generation. Pass it to `Commit` to guard against stale writes. A successful commit publishes one new generation and refreshes the resident snapshot before returning. `Refresh` explicitly reloads that view. `ErrStaleGeneration` calls for rereading the generation and reconciling the edits.

After `ErrAmbiguous`, a manifest may already be durable. The affected handle refuses further operations. Close it, reopen and inspect the generation and records before deciding which changes remain. If opening fails, investigate the store before retrying. Creation can also report this error. Do not blindly replay durable writes.

For independent writes over a shared immutable snapshot, use
[`indicis.CreateOverlay`](embedded.md#private-overlays), then open the
private directory with `OpenWriter` or `OpenDatabase`.

## Host-managed records

If Bolt or another host already owns the records, use `view, err := client.OpenHost(ctx, sourceRevision, rows)`. The view is disposable and has no files. Its local generation starts at one. `Revision` is a separate monotonic source counter. Keep authorisation and configuration changes outside that counter. Rebuild the view when either changes.

1. Commit a coherent source transaction. Construct `indicis.Changes` with complete changed rows and explicit keys for every removed definition. For a rename include the old keys and the new records. For an empty file include all former keys and no upserts.
2. Call `stats, err := view.Publish(ctx, previousRevision, newRevision, changes)`. The new revision must be greater. Unrelated keys survive. As with durable commits, the last upsert for a key wins and deletion takes precedence.
3. If the acknowledgement was lost, resend the exact last transition in the same order. The view keeps a serialised copy of the last batch to recognise a replay. A matching retry returns the same generation without applying changes twice. A conflicting or older transition returns `ErrStaleGeneration`. Compare the revision returned by `view.Stats(ctx)` with the source, then replay missing transitions or rebuild if the history is incomplete. Rebuild after a restart or a source revision reset.

## Visibility and cancellation

`result, stats, err := db.Search(ctx, query)` returns one snapshot and its matching counters. Readers can run together. Writes, refresh and close wait for readers. Reads begun after a successful write see that generation or a newer one. Readers never observe half a batch. Each request is limited to 512 MiB of JSON and each search reply to 64 MiB. The full resident view must fit in memory.

All operations check cancellation on entry to Go and native execution. Searches poll during scoring and discard results on cancellation. Host edits poll while rebuilding chunks and immediately before the swap. Cancellation after the last poll can race with success. Lock waits, serialisation, individual chunk construction, global counts, opens, refresh and durable writes after admission can delay return. An admitted durable write reports its publication outcome even if the deadline expires. See [update measurements](benchmarks/mutable.md).

For partition inspection, splitting and sibling merges see [adaptive partitions](embedded.md#adaptive-partitions).

## Online maintenance

Use one scheduler per durable database. These synchronous [Go operations](../go/maintenance.go) share the existing exclusive file lease. Run preparation in a background goroutine if needed.

1. Call `plan, err := db.Plan(ctx, indicis.CompactionBudget{Buckets: 4, Bytes: 8 << 20})`. Skip zero buckets. The planner estimates excess pages from the row count, allowing for a separate newest page. It prioritises the largest excess fraction and breaks ties by smaller stored size. `InputBytes` measures stored object lengths. `ScratchBytes` assumes similar output size. `ReclaimableBytes` estimates the excess fraction of those bytes. Variable row widths, compression and deduplication can materially change both estimates. Set `Force` to include packed buckets.
2. Pass the generation and same budget to `db.Prepare(ctx, plan.Generation, budget, progress)`. Input and staged output each have the specified cap. Manifest bytes, decoding, resident memory and filesystem overhead are additional. The callback receives initial progress and one update per completed bucket. It may cancel the context. Never close the handle inside the callback. Cancellation can wait for a whole bucket. No fitting bucket or output over budget gives `ErrLimit`. A cancelled job can leave unreachable objects.
3. Use `db.PublishCompaction(ctx, job.Ticket)` or `db.Discard(ctx, job.Ticket)`. A new successful preparation replaces the previous ticket. Concurrent edits proceed during the rewrite. A changed generation invalidates the job and returns `ErrStaleGeneration` on preparation or publication. Retry from a fresh plan. Under continuous edits, `db.Compact(ctx, budget)` reserves one writer turn, briefly blocking edits while readers can continue during preparation. Publication and resident refresh exclude readers. Resolve `ErrAmbiguous` as for commits.
4. Separately call `db.Collect(ctx, generation, keep, false)` for the object count. Retain at least one generation. Set the last argument to true only to remove retired manifests and unreachable objects. This explicit operation verifies retained snapshots and can block readers. It checks cancellation at admission. Live jobs and pins defer removal with `ErrBusy`.

Use `reader, err := db.Pin(ctx)` for a read-only view across data changes. Pins keep the storage lease even if the original handle closes. `db.Revoke()` permanently denies reads on that handle and all its pins, including calls still polling or returning through Go. It cannot retract results already delivered or abort admitted durable publication. Close every handle and rebuild with a fresh authorised scope. Rust callers retain a `Pinned` guard from `db.pin(&view)` and must drop it on revocation. Ordinary Rust resident leases still expire at publication.

See [maintenance measurements](benchmarks/maintenance.md) for reader latency and delayed reclamation.
