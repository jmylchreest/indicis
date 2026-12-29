# Stream a ranked collection

Choose the destination before reading the first record. Use a private,
writable scratch directory with enough disk space for plaintext sort runs.
The input must be pre-authorised. Every record is validated, including
superseded rows. The last occurrence of each namespace and ID wins.

| Destination | Rust | Go NativeClient | Memory needed |
| --- | --- | --- | --- |
| Resident | `Resident::from_stream` | `OpenStream` | All live rows and snapshot statistics |
| Durable v4 | `import_stream` | `ImportStream` | Sort buffers, active ranges and block encoding |

For durable imports, create an empty private directory first. Rust takes
an iterator of fallible records, scratch path and cancellation predicate.
Go pulls one record per callback. Return `io.EOF` only after clean input.
A producer error aborts staging. Cancellation is checked during staging, spills and merges.
A blocking producer, individual record or filesystem operation can still delay it. Go requires a matching native library with the
[stream action](../crates/native/README.md#resident-frames).

```go
generation, err := client.ImportStream(ctx, dir, scratch, next)
if err != nil {
    return err
}
reader, err := indicis.OpenSnapshot(ctx, dir, generation, indicis.OpenOptions{
    Residency: indicis.ResidencyLazy, Workspace: 64 << 20,
})
if err != nil {
    return err
}
defer reader.Close()
```

The CLI creates its own destination. Supply weights, one record per line
and a final JSON null followed by EOF. A truncated stream fails. Each
line can occupy up to 16 MiB including the newline. Query workspace is
in bytes. Each query line receives one JSON result or error.

```sh
mkdir -m 700 scratch
indicis db import-stream collection scratch <<'JSON'
{}
{"namespace":"n","id":"a","text":"first"}
{"namespace":"n","id":"a","text":"replacement"}
null
JSON
echo '{"text":"replacement"}' | indicis db query-paged collection 67108864
```

## Residency and limits

The unified ranked reader now resolves automatic residency to lazy with
zero budget and budgeted otherwise, including for version 1. Select full
explicitly for resident-only features. The 512 MiB decoded block limit
on durable full loads and direct queries remains. Use a paged reader
to process more candidate bytes. It traverses v4 routing pages without
hydrating the entire directory. Exact distinct counts and top hits
still need workspace. Binary paged readers can spill global
ranking, grouping and statistics. See [ranked batches](ranked-batch.md). See [capacity](capacity.md).

Resident generation counts input records. The existing Rust batch and
native chunked loaders use anonymous files in the system temporary
directory above 65,536 input records. Set TMPDIR to a private filesystem
on Unix or use the explicit streaming APIs to control scratch placement.
The original chunked call remains limited to 512 MiB. Streaming pulls
successive windows of at most 32 frames of up to 16 MiB each. Both
resident paths still require room for the complete snapshot.

## Publication and rollback

Upgrade readers, native libraries and maintenance tools before switching
writers. Keep the previous store and publish into a new directory.
Both stream paths stage an estimated 8 MiB of keys and encoded records
at a time, plus space for the record crossing the threshold. Each private
frame stores a binary routing key, sequence and lengths, followed by the
namespace, ID and a single JSON payload. The merge compares keys and
forwards bytes. Only the last occurrence of a key is parsed into a record.

A merge reads at most 16 inputs, each with a 64 KiB read buffer.
Up to 16 anonymous files remain open per level of the sort. Allow file
descriptor headroom for the writer and other active readers. The final
merge streams into the destination. Plan for up to twice the encoded
run size during an intermediate merge, plus the published store. Scratch
stays plaintext regardless of the compression settings for the destination.

The durable
writer sorts by low hash bits, splitting dense ranges at 4,096 rows or
an estimated 4 MiB. Large single records remain subject to format limits.
Generation one becomes visible only when the commit is published. A
failed write can leave unreferenced objects. Reopen after an uncertain
commit before retrying. Verify the new store before switching readers.
To roll back, switch to the retained directory and replay later changes.
Retain pinned generations until readers finish. Use [range commits](range-commits.md)
for subsequent edits.

## Measure stream import writes

Set `TMPDIR` to a private disk-backed directory. The release probe
generates ID-sorted records with a JSON keyword field, writes independently
compressed groups of up to 128 rows with a 4,096-row leaf target, reopens
the store and checks every field of every record. It rejects duplicates
and missing keys. The timer excludes the verification pass.

```sh
INDICIS_PROBE_ROWS=1000000 cargo test --locked --release -p indicis --lib stream_import_capacity -- --ignored --nocapture
```

The probe reports initial and intermediate logical run bytes, peak live
scratch bytes and retained size separately. Divide merged rows by input
rows for the average number of intermediate rewrites. Linux process
write counters include filesystem effects. Peak RSS is the process
high-water mark at publication. These figures do not measure SSD wear.

### One million records on Linux

A local release comparison against `6a20baa` used the fixture above
with extra run-length instrumentation and identical 128-row blocks.
Both stores retained 71,173,460 bytes. All records matched on reopen.

| Measurement | Previous sorter | Framed sorter |
| --- | ---: | ---: |
| Initial run count | 57 | 75 |
| Intermediate merges | 55 | 4 |
| Intermediate rows written | 4,980,299 | 857,664 |
| Initial scratch MB | 511.2 | 412.9 |
| Intermediate scratch MB | 2,545.8 | 354.1 |
| Peak live scratch MB | 732.2 | 448.2 |
| Process write GB | 4.50 | 2.33 |
| Peak RSS at publication, KiB | 16,084 | 12,624 |
| Import seconds | 80.22 | 33.82 |

The table uses decimal MB and GB. The new buffer charges allocation
capacity, which produced more initial runs. The 75% reduction in scratch
bytes held across repetitions. Wall times varied substantially with host
load. Separate runs measured 37.36 seconds before and 60.06 seconds after
the change. Measure on dedicated storage before predicting throughput.

## Reproduce the earlier capacity probes

Build the release CLI and run
`python3 scripts/import-capacity.py target/release/indicis` on Linux.
The fixture uses one hot text and distinct IDs. Primary text alone
exceeds 512 MiB before compression. The probe samples process high-water
RSS, anonymous scratch files and logical writes. It checks the exact
total on a fresh process and a repeated query with zero page retention.
The OS file cache stays enabled. The numbers below predate the framed
merge and include concurrent builds on this host.

| Live keys | Import seconds | Peak RSS KiB | Peak scratch GB | First / repeat seconds |
| ---: | ---: | ---: | ---: | ---: |
| 3,999,999 | 79.03 | 18,900 | 2.33 | 1.59 / 0.82 |
| 4,000,000 | 158.01 | 17,684 | 2.33 | 2.32 / 0.60 |
| 4,000,001 | 69.35 | 18,668 | 2.33 | 0.70 / 0.60 |

Each run read about 715 MB of JSON, wrote 10.13 GB including merge
passes (14.2 times input) and retained about 29.8 MB across 6,118 files.
High repetition favours compression. Scratch scales with input and each
additional merge level rewrites runs. RSS sampling excludes the generator,
OS cache and caller allocations.

Run `cargo test --release -p indicis --test stream resident_capacity -- --ignored`
for the same key counts in memory. With the local release library, run
`INDICIS_STREAM_CAPACITY=1 go test -tags indicis_local -run TestStreamTransferBoundary .`
from the Go module for 512 MiB minus one byte, exactly 512 MiB and one byte over.

## Tune initial leaf size

When scattered edits rewrite too much data, try a smaller leaf during
the initial durable import. Rust offers `import_stream_with_leaf_rows`
with the target before the cancellation predicate. Go offers
`client.ImportStreamWithLeafRows(ctx, dir, scratch, 256, next)`.
The CLI takes the same optional number after the scratch path.

The target ranges from 1 to 4096 records per initial leaf. The default
remains 4096. The writer splits by a further hash bit whenever the row
or byte target is exceeded. This does not limit collection size.
Smaller leaves mean more files, directory reads and sync operations.
Even selective queries can visit more routing pages. Compare import
time, edit traffic, allocated disk space and query latency before choosing.
Measure inserts and deletes as well as updates that keep their keys.

This setting affects initial packing only. Range commits preserve the
branches and can grow leaves up to the usual thresholds. Merging leaves
can undo the initial subdivision. The format stays v4. Existing v4 readers
can open the result. Upgrade the native library before opting in from Go.
