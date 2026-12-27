# Bulk ingestion

Use a bulk writer to load many independent edits. Use a single commit when the whole change must become visible atomically. Each automatic or manual flush publishes one generation. Readers can observe intermediate generations, including the deletion before a later replacement. Dropping the writer discards unflushed edits.

For a new large database, publish a paged directory once before loading. Later commits preserve that format. After the final flush, publish any required postings and choose an explicit retention policy. Collection can validate the entire retained corpus, so keep it out of the per-batch loop.

## Rust

```rust
db.publish_directory(db.generation())?;
let mut writer = db.bulk_writer(indicis::BulkOptions::default())?;
for record in records {
    writer.upsert(record)?;
}
let committed = writer.flush()?;
```

## Go

```go
stats, err := db.PublishDirectory(ctx, generation)
if err != nil { return err }
writer, err := db.BulkWriter(stats.Generation, indicis.BulkOptions{})
if err != nil { return err }
for _, record := range records {
    if err := writer.Upsert(ctx, record); err != nil { return err }
}
return writer.Flush(ctx)
```

Use one producer per writer. Both SDKs default to 50,000 operations or 16 MiB of serialised items including one separator per item. These bounds exclude transient encoding space and database memory. Go buffers before crossing the native boundary and caps the item budget at 63 MiB to leave request headroom. JSON escaping can change the flush point between languages. A single oversized item is rejected. A delete forces a boundary before an upsert of the same namespace and ID because a commit applies deletions last. Disjoint edits can share a batch. Call flush explicitly if readers must see an intermediate generation. The pending delete index contains at most one entry per distinct deleted key in the current buffer. Its metadata and copied keys are separate from the serialised byte count.

Check each result. After a failed commit the writer returns the failure again. Stop, reopen the database and compare its generation with the last confirmed generation before replaying edits. Keep the source stream available until publication succeeds.
