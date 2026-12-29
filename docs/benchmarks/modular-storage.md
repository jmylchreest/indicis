# Modular storage measurements

These are synthetic release builds on one Linux x86-64 host with Rust 1.101.0. The filesystem cache was left warm. Short runs expose differences in work performed but give little information about tail latency or other devices. Reproduce from the repository root with a private scratch directory on the filesystem under test.

## 1. Build footprint

The linked `core_search` example measured 1,835,664 bytes with defaults disabled and 1,972,880 with `standard`. Both omit optional compression. The minimal executable saves 7%. The compiler can discard unused functionality, so measure the actual application too.

The default native shared library grew from 8,950,352 bytes on 32d098c to 9,466,280 bytes (+5.8%, 2,998,951 gzip). Disabling its default engines produced 9,402,000 bytes (2,968,113 gzip). It retains the storage and static APIs for ABI compatibility. The Rust feature split gives embedders more control.

```sh
for features in '' standard; do
  cargo build --release --locked -p indicis --no-default-features --features "$features" --example core_search
  wc -c target/release/examples/core_search
done
cargo build --release --locked -p indicis-native
wc -c target/release/libindicis_native.so
gzip -nc9 target/release/libindicis_native.so | wc -c
# Repeat the native build and measurements with --no-default-features.
```

## 2. Selective reads

`cargo run --release --locked -p indicis --example field_probe` searches 32,768 rows with a literal and an exact keyword filter. The initial leaf target was 512 rows. One of 16 matches was denied. The probe checks the serialized response against ordinary search. Median times over nine warm samples exclude attachment and its full digest check.

| Reader | Ordinary | Indexed | Blocks visited |
| --- | ---: | ---: | ---: |
| Lazy | 12.410 ms | 0.816 ms | 99 → 15 |
| Budgeted (8 MiB) | 9.804 ms | 0.268 ms | 99 → 15 |

The sidecar took 39.005 ms to build and added 917,504 bytes (28 bytes per posting). Rebuilding and attaching for every query would lose the benefit here.

## 3. Batching and immutable layout

`cargo run --release --locked -p indicis --example storage_probe` checks 512 keys against 16,384 records. Each cell is the median elapsed time in milliseconds for the entire request over three passes after opening. Directory runs preceded pack runs. Compare batching within a layout before drawing conclusions about the device.

| Reader | Directory individual | Directory batch | Pack individual | Pack batch |
| --- | ---: | ---: | ---: | ---: |
| Lazy | 63.796 | 4.902 | 26.883 | 2.063 |
| Budgeted (8 MiB) | 21.586 | 2.015 | 7.935 | 0.854 |
| Full | 5.626 | 1.823 | 3.718 | 1.296 |

Packing 114 objects totalling 236,840 bytes produced one 245,976-byte file (+3.9% in logical bytes). A host-supplied in-memory byte slice took 4.802 ms per lazy batch. This exercises the range interface without measuring OS mapping performance.

## 4. Publication and partitioning

`cargo run --release --locked -p indicis --example update_probe` replaces eight records per batch for twelve batches in 16,384 rows. Hot edits revisit the same eight keys. Each policy verifies generation 13. Verified bytes were identical across policies for each workload (120,311 scattered and 111,917 hot).

| Median elapsed time | Scattered | Hot |
| --- | ---: | ---: |
| Synchronous publication | 32.603 ms | 119.920 ms |
| Prepare and recover | 71.911 ms | 70.118 ms |
| Log acknowledgement only | 1.507 ms | 1.367 ms |
| Log through recovery and publication | 70.537 ms | 40.334 ms |

Acknowledgement leaves committed readers on the old generation until recovery. Only one batch may be outstanding. Synchronous maxima reached 169 and 190 ms respectively. These samples do not establish a throughput advantage.

```sh
cargo build --release --locked -p indicis-cli
python3 scripts/shard-capacity.py target/release/indicis 100000 80
python3 scripts/range-capacity.py target/release/indicis 10
python3 scripts/skew-capacity.py target/release/indicis --rows 20000
```

Hot edits measured 13.130/22.034 ms p50/p95 and added 389,924 bytes. Uniform edits measured 14.662/31.488 ms and added 3,450,003 bytes. The broad query took 66.361 ms hot and 33.142 ms uniform. Locality reduced write cost while the broad query remained sensitive to skew.

The range probe pruned 1,023 of 1,024 partitions with four workers, reading one directory and one block (80 decoded bytes). A 64-byte edit added nine files totalling 6,578 bytes. The import probe took 0.2545 s for repeated text, 0.2743 s for unique suffixes and 0.4108 s for diverse text. These are local partition results. Multi-host scaling, power-loss durability and cold-cache latency still need separate qualification.

## Follow-up qualification

These Linux measurements use the same commands above plus the hot-leaf probe below. Some capacity runs overlapped compilation and other filesystem activity. Timings describe this host under load. Compare counts, bytes and exact result checks first. The probes use synthetic inputs.

### Multiple indexes and publication

The 32,768-row field probe took 14.163 ms scanning and 0.849 ms indexed with lazy reads. The corresponding budgeted times were 10.124 and 0.290 ms. Blocks visited fell from 99 to 15. A one-row commit with posting reuse took 26.414 ms and produced the same digest as a separate 50.324 ms full index build. Both paths still write all posting bytes. The coordinated commit test attaches two indexes in decreasing selectivity, checks at most two block visits, compares results with a scan and compares both digests with independent rebuilds.

### Grouped log

For twelve batches of eight changes, full recovery after the final batch took 152.354 ms scattered and 29.732 ms hot. Including all acknowledgements, the totals were 171.649 and 41.995 ms respectively. Median acknowledgements were 1.528 and 1.008 ms. The trusted-base variant took 129.191 and 49.348 ms in total. Another run showed substantial filesystem jitter. There is no consistent latency win for trusted-base recovery. Keep full verification by default. The grouped workload publishes one successor. Per-batch publication advances the generation twelve times and offers different visibility.

### Read budgets

A pack with 114 objects has a 9,120-byte table. With no table reservation the host provider made 448 range requests per repeat batch. With a 16 KiB ceiling it made 113. Directory and block verification still run on every cold read. On local files lazy batch medians were 2.233 ms on demand and 2.267 ms preloaded. The request reduction alone does not justify enabling preloading by default.

### Hot leaves

Run `cargo run --locked --release -p indicis --example hot_probe`. Each store starts with 32,768 records. One key is replaced 21 times. Wide rows start with 256 deterministic hexadecimal characters. The key is always replaced with short revision text. Added bytes are logical file lengths including retained generations. The first edit includes splitting. Later edits use the resulting tree.

| Input | Row target | First edit added bytes | Following 20 added bytes | Median following edit |
| --- | ---: | ---: | ---: | ---: |
| Short | 4,096 | 4,401 | 87,813 | 10.15 ms |
| Short | 256 | 23,262 | 143,972 | 11.09 ms |
| Short | 64 | 34,786 | 94,328 | 13.09 ms |
| Wide | 4,096 | 20,659 | 413,401 | 53.65 ms |
| Wide | 256 | 282,923 | 1,429,321 | 26.48 ms |
| Wide | 64 | 304,009 | 295,942 | 13.33 ms |

For wide records a 64-row target reduced subsequent edit bytes by 28%. The first split still outweighed those savings across the measured run. Smaller leaves added overhead on short records. Keep the 4,096-row default and measure the actual edit distribution before splitting.

### Failure and maintenance checks

The restart test exits during replay. A separate test injects cancellation at each successive callback and recovers twice. The mixed mutation test compares 576 operations across twelve published generations against an independent map. These tests exercise recovery and process interruption. Device power loss, disk-full recovery and platform-specific flush guarantees need separate tests.

An 80-edit Go maintenance run on 5,000 rows completed 80 publications while two readers made 19,547 reads. Read p50/p95/p99 measured 0.030/0.121/9.485 ms. Collection respected a pinned reader and reclaimed 7,930,565 bytes after release. The test checked the latest marker after reopening. Repeat with `INDICIS_SOAK_EDITS=80 INDICIS_SOAK_ROWS=5000 go test -tags indicis_local -count=1 -run '^TestMaintenanceSoak$' -v .` in the Go module with the matching local native build.

### Million-row broad queries

`python3 scripts/shard-capacity.py target/release/indicis 1000000 80` originally failed to return a total with 64 MiB query workspace. The paged frequency map charged 96 bytes plus text per distinct value, which exceeded that budget even before accounting for text. The revised path shares the timeline dictionary, compares complete strings and charges pooled string capacity plus 40 bytes per entry for metadata. Workspace is a planning estimate. It does not bound process RSS. The dictionary uses 32-bit ordinals and exact counting still scales with distinct text.

Both reruns checked the generation, one million matches and a known edited key. On the shared test host, hot edits added 436,978 bytes and measured 106.811/309.291 ms p50/p95. Uniform edits added 4,684,350 bytes and measured 54.236/204.758 ms. The broad query took 1.989 s hot and 3.004 s uniform. The runs overlapped substantial filesystem work. Repeat on isolated hardware for latency comparisons.

`python3 scripts/skew-capacity.py target/release/indicis --rows 100000` checked exact totals, unique counts and top hits for identical, related and diverse text. Import user CPU times were 0.691, 1.027 and 1.801 seconds. Stored bytes were 658,330, 1,450,603 and 12,107,899 respectively. The paged regression test also checks the same complete response for 6,145 distinct texts in 512 KiB and 4 MiB workspaces, plus explicit limit failure at 64 KiB.

### Large manifest migration

Run `python3 scripts/range-capacity.py target/release/indicis 14` on Linux. The fixture has 16,384 possible slots and hits the manifest byte limit before populating all of them. The CLI rejected a manifest one byte over 64 MiB without publishing and upgraded the exact-limit input. Generation three stored 212,860,995 bytes across 56,991 objects with a 2,709-byte root. The 66-byte edit added 13 files and 7,289 bytes. The four-worker query pruned 13,545 of 13,546 populated partitions, visited one directory and one block and decoded 82 bytes.

The initial upgrade took 372.619 seconds with other work on the same device. A four-row addition took 0.377 seconds, full verification took 28.529 seconds, and the later single edit took 5.795 seconds. Repeat partition requests took 1.859 and 0.145 seconds. These results warrant a migration rehearsal with the intended filesystem and concurrent workload. The small root alone gives no guarantee about publication latency or filesystem metadata costs.

### Native profiles

On this Linux x86-64 host the default standalone native build measured 9,602,208 bytes before compression. The separately remapped `scripts/build-purego` builds with `INDICIS_DEVICE_HINTS=1` measured 3,010,442 gzip bytes for `INDICIS_ENGINES=scan`, 3,028,055 for `terms,equality` and 3,038,839 for `default`. The scan profile saves less than 1% here, because the native ABI still includes durable storage, history and static readers. The Rust durable feature now uses the same hash table dependency as timeline indexing. A core-only build continues to omit it.

### Compact native library

On Linux x86-64 the default native library measured 9,899,928 bytes in release and 5,139,144 bytes with the compact profile. The gzip level 9 sizes were 3,144,518 and 1,789,166 bytes respectively, a 43% reduction in distribution size. Both passed local Go integration tests. Compact selects size optimisation and thin LTO, while retaining the same ABI and engines. Measure application latency before choosing it.

### Routing and hot keys

`routing_probe` records sequential decimal IDs in namespace events. Ten million keys took 0.774 s and assigned 311,172 to 313,641 keys per root. At 100 million the range was 3,121,808 to 3,127,951 in 7.18 s cumulative. This exercises hashing and counters only. It excludes document payloads, persistence, replicas and queries. All requests for one key still land on one root. Splitting addresses activity spread across distinct keys, while read replication can help a single popular key.

### Checkpoint intervals

The intervals run admits 128 batches of 16 new records with 768 bytes of repeated text per row and publishes after every 64 batches. Two shared-host runs showed substantial filesystem variance. In the faster run the coalescing log took 888 ms total and the segmented log 1,615 ms. Median acknowledgement was 4.06 and 4.67 ms, p95 was 7.91 and 9.53 ms, and the two checkpoints together took 312 and 957 ms respectively. Under heavy concurrent build and import traffic total times were 27.0 s and 20.3 s respectively. Both produced three generations with the same verified byte count. Segmentation avoids copying all prior payloads per append but adds syncs and files. Keep the coalescing log for small batches unless deployment measurements justify a switch.

```sh
cargo run --locked --release -p indicis --example routing_probe
cargo run --locked --release -p indicis --example update_probe -- intervals
cargo build --locked -p indicis-native --profile compact
gzip -nc9 target/compact/libindicis_native.so | wc -c
```

### Failure boundaries

The restart test exits a child process during prepared publication and checks recovery twice with both log formats. A separate Linux CLI check limited a child writer to one byte per output file using RLIMIT_FSIZE. A failed replacement left no successor commit. The previous generation verified, and retrying without the restriction published a verifiable successor. This simulates a file write error. Physical power loss, real filesystem exhaustion, cross-host partitions and persistent device faults still need dedicated qualification.

### Persistence qualification

On a shared Linux x86-64 host, 100 independent generation-1 packs held one million records each with disjoint decimal IDs. Each shard had a common text and one known rare match. Six workers initially produced 640,566,186 bytes on disk. After the external sort changes, four workers rebuilt all packs byte for byte. Separate processes verified the expected rare match and exact broad total in each pack. An exhaustive walk checked all 100 million IDs and payloads, rejecting any omission, duplicate or out-of-range key.

| Four-worker phase | Wall time | Median per shard | p95 per shard |
|---|---:|---:|---:|
| Stream import and durable pack publication | 258.0 s | 8.668 s | 17.418 s |
| Fresh open, selective and broad queries combined | 10.7 s | 401 ms | 587 ms |
| Exhaustive audit | 22.6 s | 852 ms | 1,167 ms |

These percentiles describe the population of shards, with one process per shard per phase. Filesystem caches remained populated. The build used a 5 GiB private tmpfs for staging and an encrypted Btrfs volume for the published packs. Staging fsync costs differ from durable directory imports. These numbers exclude network transfers, global merging and coordination. The high compression ratio reflects the repeated-text fixture.

A separate single shard held 10 million distinct text values in 168,699,436 bytes. Publication took 115.1 s. The default exact broad query returned `Error::Limit` at 64 MiB workspace. Enabling frequency scratch on the same immutable file gave 10 million matches, 10 million unique texts and frequency one for every returned hit. The fresh open and selective query took 3.88 s, followed by 10.59 s for the broad query. After moving scratch-only text out of the ordinary winner structure to preserve a 2 KiB analytics budget, a second run under load took 4.79 s and 18.18 s respectively. Both runs used the original pack. A separate record audit took 22.14 s. The scratch directory for this query used a private 2 GiB tmpfs. The workspace setting alone is not an RSS ceiling.

For a matched comparison of import cost, four alternating pairs of one-million-row repeated-text builds used the same staging filesystem and identical IDs. Median import time moved from 7.19 s to 4.84 s. Median child CPU time including packing moved from 7.00 s to 4.81 s. Host contention varied considerably. Every output had the same SHA-256. The sort now copies already encoded rows between intermediate runs and streams the final merge. It verifies the run length and record boundaries.

Use a private `TMPDIR` on the staging volume and new directories on the destination volume. The driver retains the published packs.

```sh
cargo build --locked --release -p indicis --example pack_capacity
python3 scripts/pack-capacity.py target/release/examples/pack_capacity "$OUTPUT/repeated" --workers 4
python3 scripts/pack-capacity.py target/release/examples/pack_capacity "$OUTPUT/unique" --workers 1 --shards 1 --rows 10000000 --unique
```

### Failure qualification

- `scripts/storage-pressure` mounts a 2 MiB tmpfs inside an isolated Linux user and mount namespace. After one acknowledged batch, the filesystem returned ENOSPC on a further write. Checkpointing also failed without publishing a new head. Freeing one page allowed a new segment but prevented its descriptor replacement. After releasing space, two recoveries returned the same generation and only the acknowledged update. Dry-run and applied collection identified and reclaimed the orphan.
- `cargo test --locked -p indicis --test journal_kill --test journal_restart` terminates a writer between segment creation and descriptor replacement and separately exits during prepared publication. The former left an unused payload and temporary descriptor. Collection removed both after recovery. The retained generation stayed verifiable.
- `cargo run --locked -p indicis --example replica_pressure` starts two independent same-host TCP servers. Truncation, payload corruption, restoration, preferred-server termination and loss of both replicas exercised retry behaviour against a pinned digest. Every successful result matched the original serialized response. Losing all verified sources returned an error.

These tests do not establish survival of physical power loss, controller write reordering, a failed host, or a partition between physical machines. Repeat with real deployment storage and networking before making those claims.

## Byte sizing, clustering and mixed workloads

On Linux x86-64 with disk-backed Btrfs scratch, run the release `field_probe` example with `INDICIS_PAYLOAD=1`. This adds a 1 KiB unweighted string to each of 32,768 records. Set `INDICIS_PAGE_BYTES` for an estimated byte target and numeric grouping by line, then add `INDICIS_CLUSTER=name` for string grouping first. These are probe controls. Applications use [the local write policy](../embedded.md#byte-targets-and-online-repacking).

All layouts returned the same 15 authorised matches as their respective full scans. Each indexed search visited 15 blocks. The figures below use nine calls per case. Timings on the shared host varied substantially with concurrent IO and builds. Decoded bytes exclude filesystem read-ahead and measure work at the decoder, not physical disk traffic.

| Layout | Lazy indexed median | Decoded bytes | Budgeted indexed median | Blocks in full scan |
|---|---:|---:|---:|---:|
| Ordinary | 7.58 ms | 6,047,544 | 1.124 ms | 99 |
| 64 KiB by line | 1.37 ms | 926,440 | 0.351 ms | 639 |
| 64 KiB by name and line | 0.80 ms | 509,399 | 0.209 ms | 639 |
| 16 KiB by name and line | 0.97 ms | 80,589 | 0.583 ms | 2,571 |

An earlier pass measured 4.84 ms and 0.87 ms for ordinary and clustered 64 KiB lazy reads respectively. The smallest pages reduced decoding most, but increased object count and took 43.87 s to import in the later run versus 21.29 s for ordinary packing. A single clustered 64 KiB commit with index reuse took 3.33 s under contention. Keep page sizing opt-in. Repeat under controlled storage load before selecting a deployment default.

Run `cargo run --release -p indicis --example mixed_probe -- 1024` with private disk-backed scratch. One reader continuously searches generation one. Another refreshes after each alternating hot and scattered replacement and one root repack attempt. The initial 8,192 rows use ordinary packing, then migrate to 16 KiB groups by source. Both runs finished at generation 1,047, verified the first and last generations, wrote 244,143 bytes in repacks and retained 4,184,444 charged bytes within the shared 4 MiB cap. Workspace is separately limited to 16 MiB.

| Operation | Concurrent builds p50 / p95 / p99, ms | Quieter repeat p50 / p95 / p99, ms |
|---|---:|---:|
| Pinned queries | 0.68 / 1.85 / 3.73 | 0.65 / 0.91 / 1.27 |
| Commits | 16.56 / 153.92 / 711.67 | 9.13 / 78.17 / 351.37 |
| Repack attempts | 2.86 / 14.47 / 116.42 | 2.06 / 4.46 / 20.85 |

The runs completed 118,687 and 56,338 pinned queries respectively. Repacking includes roots already in the requested layout. Commit tail latency warrants further investigation. The probe retains every generation. Compare directory enumeration, sync latency and periodic collection independently before attributing the outliers to one cause.

## Replica and platform checks

The release `replica_pressure` example isolates each connection, disables both, restores service and checks exact response parity. It also tests a stalled TCP peer, truncation, corruption and process loss. The local exercise binds only loopback.

For separate hosts, set `INDICIS_REPLICA_FIXTURE` to a new pack path when running the example once. Stage the same synthetic pack on each host. Unset the variable and start the same example with the pack path as its sole argument on each host. Forward the printed loopback addresses through private tunnels. Run the client without arguments with `INDICIS_REPLICA_TUNNELS` set to two comma-separated local socket addresses. Use the same build and codec settings. The client simulates isolation at the range provider. Real network partitions, independent devices and host failures need their own infrastructure tests. Both local server mode and forwarded-address mode were exercised on one Linux machine.

The examples were checked with device hints enabled for Windows x64 and Linux ARM64. These are compilation checks. Run both probes on the target filesystem to measure native IO and durability behaviour.

## Long ordered pages

For #200, `BenchmarkOrderedProjection` imports 7,799 synthetic records, requests seven fields and times the complete native call with Go decoding. The benchmark checks identity, order, field count and line on every page outside timing and compares the first and last complete pages against the JSON transport. Run with the matching local library and `go test -tags indicis_local -run '^$' -bench '^BenchmarkOrderedProjection$' -benchtime=100x .` from the Go module. Set `INDICIS_BENCH_COVER_JSON=1` to exercise the original transport on the same reader.

The original unbuffered path measured 35.32 ms p50 and 48.74 ms p95. Buffering alone measured 34.38 and 69.62 ms on a busy host. The final implementation buffers the offset and row streams independently, batches native cancellation polls and requests framed values. The first 100-call comparison with a complete JSON cross-check on every iteration passed. That validation produced substantial extra allocations and was moved to the first and last iterations for paired timings.

| Same buffered reader, quieter run order | p50 ms | p95 ms |
|---|---:|---:|
| Framed | 18.91 | 20.75 |
| JSON | 27.03 | 33.86 |
| JSON | 24.58 | 30.88 |
| Framed | 21.46 | 23.56 |

Under concurrent load, framed p95 also reached 35.73 ms. This synthetic fixture does not qualify a production corpus or guarantee tail latency. Count-only requests read keys without fetching projection values. Regression coverage includes an 80,000-byte projection, offset window crossings, permission exclusions, cancellation, cursor continuation, incomplete frames and output ownership after the native response buffer is cleared.

## Write latency under storage contention

Run `cargo run --locked --release -p indicis --example mixed_probe -- 1024 revisions` with private disk-backed scratch. The original mode repeatedly assigns the same value to key zero, allowing the writer to reuse its existing immutable objects after the first edit. The optional mode stores a changing revision on **every** write. Both modes print separate hot and scattered percentiles. The probe keeps every generation, refreshes a live reader, repacks one root per step and checks a pinned reader concurrently.

On Linux x86-64 with Btrfs on an encrypted volume, temporary release-build timers measured elapsed time around the writer open, latest-generation listing, individual file syncs and directory syncs. In the original workload before the change, the listing averaged 0.40 ms. Syncs took 89% of aggregate commit time and 93% of time in the ten slowest commits. The directory scan still grows with retained objects. This test does not establish its cost on larger stores.

The range writer now syncs every new immutable file before installing its name, then syncs the directory once for changed roots before staging indexes or publishing a commit or pending descriptor. It still syncs the publication file and the directory after installation. A retry can encounter previously installed objects, so the barrier depends on changed roots even if no new files were created. The existing platform-specific directory sync behaviour is unchanged.

The following comparison used one instrumented run of 1,024 actual replacements. A temporary switch alternated the original and grouped paths in A/B/B/A order per pair of hot and scattered edits. Each path handled 256 hot and 256 scattered writes. Compilation and other tests overlapped parts of the run. The first 32 repack attempts also migrate the layout, so the exact file counts differ slightly.

| Path | File syncs | Directory syncs | p50 ms | p95 ms | p99 ms |
|---|---:|---:|---:|---:|---:|
| Original | 2,068 | 2,068 | 23.10 | 169.86 | 1,204.54 |
| Grouped | 2,080 | 1,024 | 16.79 | 115.87 | 262.69 |

Both the original and final generations verified. The pinned reader completed 108,070 searches. Syncs still accounted for 93% of grouped commit time. One original commit spent 12.09 seconds syncing a single directory-index file. In separate 1,024-step runs of the original repeated-value workload, directory syncs fell from 2,615 to 1,537 with identical file sync counts, while p99 moved from 161 to 200 ms. The observed p99 improvement in the interleaved workload is sensitive to individual stalls.

A separate control on the same filesystem wrote 256 new 4 KiB files, syncing each before rename and syncing the parent afterwards. The combined sync times alone reached 2.64 ms p50, 99.70 ms p95 and 192.83 ms p99. These numbers describe this host under load. They do not distinguish filesystem, device and competing workload effects. Measure the target volume directly before setting a durability latency objective. Where several edits can share a visibility boundary, submit them together to amortise publication.

A final uninstrumented 128-step release run with revisions verified both generations and completed 19,026 pinned queries. Commit p50/p95/p99 were 13.55/64.27/167.71 ms. The slowest single hot write still took 8.74 seconds. Report maximum latency alongside percentiles for small samples.

## Group commit under bursts

Run `cargo run --locked --release -p indicis --example update_probe -- groups`.
Each case starts with 16,384 records and issues eight bursts of eight edits.
A burst targets one repeated key or eight scattered keys. The baseline
services the burst serially with `commit_ranges`. The group writer admits
up to eight submissions or 1 MiB with a 2 ms batching window. It used eight
generations per case versus 64 individually. Each run verified the snapshot
and compared all records with the expected final values outside the timer.

Times below are in milliseconds on the shared Linux Btrfs host. Each row
reports the median of three runs for each percentile, last acknowledgement
and total time through flush. Max is the worst observation across those runs.
The receipt clock starts at the beginning of each burst, including time
queued behind other work. These are burst response times. The observations
within each group are correlated and eight groups give little tail resolution.

| Keys | Boundary | p50 | p95 | Max | Last ack | Published |
|---|---|---:|---:|---:|---:|---:|
| Scattered | Individual publication | 19.36 | 35.76 | 86.72 | 285.54 | 285.54 |
| Scattered | Group publication | 21.33 | 25.95 | 91.29 | 174.55 | 174.55 |
| Scattered | Group journal | 27.47 | 34.52 | 63.29 | 202.18 | 224.22 |
| Repeated | Individual publication | 110.61 | 237.02 | 2157.37 | 1692.13 | 1692.13 |
| Repeated | Group publication | 5.58 | 7.90 | 29.61 | 47.92 | 47.92 |
| Repeated | Group journal | 43.04 | 89.00 | 90.64 | 364.01 | 464.97 |

The cases ran in fixed order without overlapping our builds. Device load
varied widely. Individual repeated-key publication took 282–5795 ms in
total. In an earlier exploratory run during compilation, scattered group
publication hit 1928 ms for a single burst. No tail bound follows from these
numbers. Prefer grouped publication when requests can share visibility.
Journal acknowledgement reserves a durable successor early, but the next
burst can still wait for full verification and publication of that successor.
Measure sustained queueing and recovery cost on the deployment volume before
selecting a policy.

## Acknowledging a second group during verification

Run `cargo run --locked --release -p indicis --example update_probe -- pairs`.
The release probe imports 131,072 records. It issues two consecutive one-edit
commits to different keys and flushes after each pair. The second timer
starts after the first receipt. Each run alternates blocks of eight pairs
in serial, pipelined, pipelined, serial order twice on the same collection.
That gives 32 pairs per policy per run. Snapshot verification and comparison
of every record with the expected final state follow the timed writes.

Results on the shared Linux Btrfs host, in milliseconds. The first three
columns of timings cover just the second acknowledgement. The last column
includes both commits and the publication barrier.

| Run | Journal mode | Second p50 | Second p95 | Second max | Pair publication p50 |
|---|---|---:|---:|---:|---:|
| 1 | Serial | 20.75 | 245.24 | 16675.36 | 42.58 |
| 1 | Pipelined | 10.47 | 41.03 | 58.29 | 35.97 |
| 2 | Serial | 49.31 | 472.63 | 655.96 | 101.65 |
| 2 | Pipelined | 21.90 | 57.76 | 66.64 | 49.15 |
| 3 | Serial | 23.33 | 75.60 | 100.20 | 44.20 |
| 3 | Pipelined | 25.41 | 101.71 | 114.05 | 55.41 |

Pipelining improved both second-write percentiles in two runs and regressed
in the third. With 32 observations the second slowest determines p95.
The outliers and reversal make these results unsuitable for setting a
latency objective. A separate test paused the publisher before verification
and observed two durable receipts while the original generation was still
visible. Recovery replayed both in order across four interruption states.

The `groups` probe also includes pipelining. In a follow-up run, scattered
burst p95 was 30.06 ms for serial journalling, 29.31 ms for pipelining
and 24.86 ms for grouped publication. Repeated-key p95 was 3218.05,
9.07 and 22.91 ms respectively. The serial result was dominated by one
stall. The pipeline still waits for staging and verifies every successor.
Choose it when early receipts matter and remeasure sustained writes on the
target storage before enabling it.

## Incremental checkpoint verification

Run `cargo run --locked --release -p indicis --example update_probe -- verify`.
Use `verify-pipeline` for pipelined writes. The corresponding
`verify-split` and `verify-split-pipeline` modes reduce the initial leaf
target from 4,096 to 256 rows. The paired workload above keeps the journal
policy fixed and alternates full and incremental verification in blocks of
eight pairs. Each mode has 32 pairs and four writer opens per run. Timing
excludes the final full snapshot verification and comparison of every record
with the expected state.

The table reports milliseconds on shared Linux Btrfs storage. Open is the
median across writer opens. Second measures acknowledgement of the second
edit. Pair covers both edits through publication. Max is the worst pair
time. Each row reports the median of each percentile over
three runs. Compare within each policy and layout because device load differed
between probes.

| Leaf target | Journal | Verification | Open | Second p95 | Pair p50 | Pair p95 | Pair max |
|---:|---|---|---:|---:|---:|---:|---:|
| 4,096 | Serial | Full | 0.19 | 16.67 | 20.00 | 30.54 | 67.34 |
| 4,096 | Serial | Incremental | 2.65 | 15.47 | 18.23 | 25.13 | 56.02 |
| 4,096 | Pipelined | Full | 0.40 | 45.86 | 57.28 | 219.19 | 2833.08 |
| 4,096 | Pipelined | Incremental | 3.42 | 45.22 | 61.24 | 120.49 | 728.77 |
| 256 | Serial | Full | 1.32 | 196.32 | 97.80 | 395.77 | 1030.24 |
| 256 | Serial | Incremental | 16.50 | 113.76 | 66.95 | 190.79 | 659.54 |
| 256 | Pipelined | Full | 1.20 | 23.39 | 77.23 | 102.58 | 312.32 |
| 256 | Pipelined | Incremental | 27.11 | 28.83 | 43.12 | 61.40 | 152.84 |

The split layout's final snapshot had 3,009 object references. Pipelined
pair p95 fell in all three runs, while the second acknowledgement p95 rose
in all three. Verification happens after staging, so early receipts can
already overlap that work. Serial pair p95 improved in two split runs and
regressed from 106.44 to 414.48 ms in the other. Device stalls and small
samples make the tail estimates sensitive to individual writes.

Incremental verification adds a full scan at open. Consider it for long-lived
writers on protected stores when publication is the bottleneck. The test
for two sibling leaves checks that only the changed leaf is expanded and that
a damaged unchanged directory is detected at open and during full recovery.

## Sustained writes and queue capacity

Run `cargo run --locked --release -p indicis --example update_probe -- sustained`
and repeat with `sustained-wait`. Both probes import 131,072 records with a
512-row initial leaf target. Each pass submits 128 edits to scattered keys
or cycles through eight hot keys. The writer groups up to four requests
or 1 MiB, waiting up to 1 ms. Checkpointed runs use an 8 MiB journal budget,
a one-second interval and a limit of two, four or eight synced groups.
Every policy uses full verification. Each pass ends with a flush and then
an untimed snapshot check and comparison of every record against a reference
map. Policies run in forward then reverse order within each workload.

The immediate submission probe waits for the oldest ticket on rejection and
retries the same edit. It observed 117–121 rejected attempts per pass under
this deliberate overload. The waiting probe uses a 60-second capacity timeout
and a separate receipt observer. Its acknowledgement clock includes queue
admission. The probes ran separately on shared Linux Btrfs storage. Their
different producer loops and device load preclude attributing throughput
differences between probes solely to the waiting API.

Rates below divide 256 edits by combined elapsed time through both flushes.
Generations are per pass. The last two columns give the two p95 receipt
times and the worst receipt in milliseconds for the waiting probe.

| Keys | Policy | Generations | Immediate edits/s | Waiting edits/s | Waiting p95 ms | Max ms |
|---|---|---:|---:|---:|---:|---:|
| Scattered | Serial | 32 | 35.9 | 67.1 | 98 / 166 | 197 |
| Scattered | Pipelined | 32 | 44.1 | 45.3 | 261 / 169 | 337 |
| Scattered | 2 groups | 16 | 31.3 | 46.8 | 372 / 306 | 528 |
| Scattered | 4 groups | 8 | 72.0 | 62.7 | 215 / 318 | 372 |
| Scattered | 8 groups | 4 | 194.5 | 45.2 | 3189 / 240 | 3207 |
| Hot | Serial | 32 | 73.0 | 86.5 | 141 / 71 | 154 |
| Hot | Pipelined | 32 | 63.4 | 51.1 | 198 / 182 | 238 |
| Hot | 2 groups | 16 | 69.5 | 32.2 | 283 / 566 | 719 |
| Hot | 4 groups | 8 | 77.3 | 60.5 | 136 / 107 | 2352 |
| Hot | 8 groups | 4 | 112.8 | 221.7 | 109 / 95 | 118 |

All 2,560 waiting submissions succeeded on the first attempt. At eight
groups per checkpoint, p95 admission took 9–10 ms for hot keys and 6–13 ms
for scattered keys. Cheap admission can coexist with slow receipts. The
worker pauses journal ingestion during checkpoint publication. Repeated
updates to eight keys can collapse to eight replacements, while a scattered
checkpoint can rewrite many separate leaves. Eight groups improved hot-key
throughput in both probes. The scattered result reversed between probes,
including a 3.2-second stall. These short runs do not establish a latency
bound or a universal checkpoint size. Measure time to visibility, admission
and receipt latency separately on the deployment volume.

## Overlapping checkpoint construction

Run `cargo run --locked --release -p indicis --example update_probe -- construction`.
The probe imports 131,072 records and applies 128 replacements per pass
to eight hot keys or to keys spaced 797 apart. Each case runs forward
and in reverse policy order. The group limit is four requests or 1 MiB
with a 1 ms delay. Both checkpoint modes allow four groups, 8 MiB and
one second per generation. The writer uses default verification.
After each pass the probe verifies the snapshot and compares every
record with the expected state outside the timed interval.

On a shared Linux host we ran idle, load, load and idle in sequence.
Idle means no deliberate competitor. Load adds one thread overwriting
4 KiB of random data at offset zero in a separate temporary file on
the same volume, flushing and calling fsync after each 20 ms wait.
Each row combines four passes. Throughput divides 512 edits by total
time through flush. Admit and receipt show the range of per-pass p95s
in ms. Receipt starts before admission and includes observer delay.
Published acknowledges visibility. Other policies acknowledge durable
journal installation. Backlog is the peak count of outstanding edits.
Lag is the longest time in ms from first journal sync to publication.

The remaining columns average cumulative phase times in ms per pass.
Queue measures the wait of the first admitted request in each group.
Journal includes file installation and sync. Stage covers construction.
Verify measures separate successor verification. Dir counts directory
syncs across the writer and Publish counts generation installation.
Times overlap. Zero lag for Published means there is no journal.

| Run | Keys | Policy | Edits/s | Admit | Receipt | Backlog | Lag | Queue | Journal | Stage | Verify | Dir | Publish |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | Published | 45 | 52–264 | 159–1260 | 8 | 0 | 2773 | 0 | 2722 | 0 | 398 | 127 |
| idle | scattered | Journalled | 36 | 37–183 | 76–435 | 8 | 929 | 3466 | 156 | 2676 | 423 | 515 | 87 |
| idle | scattered | Pipelined | 40 | 36–125 | 75–259 | 12 | 3144 | 3095 | 122 | 2566 | 382 | 369 | 88 |
| idle | scattered | Checkpointed | 66 | 64–110 | 78–634 | 20 | 674 | 1811 | 223 | 1479 | 94 | 258 | 87 |
| idle | scattered | AsyncCheckpointed | 70 | 5–61 | 86–713 | 36 | 1580 | 1551 | 364 | 1610 | 91 | 298 | 14 |
| idle | hot | Published | 57 | 56–130 | 174–377 | 8 | 0 | 2192 | 0 | 2111 | 0 | 172 | 149 |
| idle | hot | Journalled | 40 | 65–219 | 140–482 | 8 | 1630 | 2701 | 123 | 2406 | 417 | 438 | 106 |
| idle | hot | Pipelined | 42 | 31–193 | 63–606 | 12 | 611 | 2990 | 158 | 2448 | 319 | 483 | 139 |
| idle | hot | Checkpointed | 164 | 38–119 | 66–177 | 20 | 180 | 694 | 157 | 490 | 79 | 155 | 18 |
| idle | hot | AsyncCheckpointed | 103 | 5–60 | 48–415 | 36 | 932 | 1050 | 448 | 980 | 84 | 358 | 23 |
| load | scattered | Published | 45 | 49–257 | 146–759 | 8 | 0 | 2782 | 0 | 2639 | 0 | 230 | 192 |
| load | scattered | Journalled | 18 | 44–278 | 90–887 | 8 | 8349 | 6902 | 182 | 6000 | 412 | 562 | 188 |
| load | scattered | Pipelined | 101 | 33–42 | 68–89 | 12 | 126 | 1194 | 55 | 719 | 438 | 162 | 48 |
| load | scattered | Checkpointed | 74 | 74–297 | 87–383 | 20 | 1251 | 1384 | 184 | 1370 | 113 | 185 | 28 |
| load | scattered | AsyncCheckpointed | 41 | 19–164 | 270–558 | 36 | 2459 | 2699 | 432 | 2539 | 119 | 359 | 52 |
| load | hot | Published | 101 | 24–58 | 72–531 | 8 | 0 | 1179 | 0 | 1175 | 0 | 114 | 90 |
| load | hot | Journalled | 27 | 46–298 | 93–620 | 8 | 3955 | 4623 | 123 | 3816 | 483 | 503 | 122 |
| load | hot | Pipelined | 42 | 46–222 | 97–570 | 12 | 570 | 2921 | 161 | 2284 | 417 | 520 | 163 |
| load | hot | Checkpointed | 48 | 105–122 | 291–816 | 20 | 886 | 2321 | 508 | 1856 | 104 | 522 | 61 |
| load | hot | AsyncCheckpointed | 94 | 15–80 | 120–474 | 36 | 1066 | 1145 | 414 | 1055 | 121 | 377 | 37 |

Overlapping construction reduced the worst observed admission p95 in
each comparison with serial checkpoints. Under load, hot throughput
nearly doubled while scattered throughput fell from 74 to 41 edits/s.
The idle scattered result changed direction on repetition. Peak backlog
rose from 20 to 36 and worst visibility lag increased in all four cases.
Keep the choice explicit. For scattered writes, measure construction
before adding concurrency. In one loaded Journalled pass, staging took
12.46 s of 13.52 s through flush, including any filesystem waits within
staging. Journal installation took 0.20 s. Further profiling should
separate leaf reconstruction, encoding and file persistence.

The second pair sampled Linux process VmHWM every 50 ms, including
import and parity checks. Peaks were 20,356 KiB loaded and 21,508 KiB
idle. The first pair reported 20,700 KiB idle and 1,003,432 KiB loaded
via child resource usage. The high sample is unreliable.
The shell can pass peak child usage from the preceding build to the
last benchmark wrapper. See [checkpoint workers](#checkpoint-workers)
for per-process measurements. Whole runs across policies cannot
establish a memory bound.

## Checkpoint workers

Build with `cargo build --locked --release -p indicis --example update_probe`.
Run `python3 scripts/checkpoint-capacity.py target/release/examples/update_probe workers`
on Linux. Add `--load` for the competing 4 KiB writer described above.
Set TMPDIR on the volume being tested. Both the competing file and
the disposable store use that location.

The fixture, full verification and parity checks match the construction
probe above. Each 128-edit pass publishes eight checkpoints. The probe
uses the serial checkpoint policy so only construction concurrency
varies. It runs one, two, two, one, two, one, one and two workers for
each key distribution. Two workers share one publication barrier.
They split by touched top-level range count, so an uneven workload
can leave one worker idle.

The timed runs used idle, load, load and idle order. Each row combines
eight passes. Edits/s includes flush. Receipt is the mean of per-pass
receipt p95s in ms. Files and KiB are mean newly installed immutable
objects and their combined size per pass. Other columns show mean ms
per pass. Stage is elapsed construction time. Sync counts immutable
file sync time across workers and can exceed Stage. Read includes
decoding and validating existing leaves. Encode and Codec use only
the second pair of runs because those timers were added after the
first pair.

| Run | Keys | Workers | Edits/s | Receipt | Files | KiB | Stage | Sync | Routing | Read | Encode | Codec |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | 1 | 71 | 260 | 776 | 442 | 1422.3 | 1185.3 | 6.8 | 50.2 | 15.2 | 3.2 |
| idle | scattered | 2 | 74 | 257 | 776 | 443 | 1316.9 | 2158.2 | 7.5 | 53.7 | 15.4 | 3.2 |
| idle | hot | 1 | 84 | 234 | 384 | 244 | 963.4 | 808.2 | 3.1 | 25.9 | 5.6 | 1.2 |
| idle | hot | 2 | 113 | 143 | 384 | 244 | 731.0 | 1165.5 | 3.2 | 25.5 | 5.9 | 1.3 |
| load | scattered | 1 | 63 | 276 | 776 | 442 | 1613.5 | 1353.3 | 7.4 | 54.7 | 16.2 | 3.4 |
| load | scattered | 2 | 54 | 359 | 776 | 443 | 1886.8 | 3181.3 | 7.4 | 51.7 | 16.0 | 3.6 |
| load | hot | 1 | 69 | 257 | 384 | 244 | 1315.8 | 1160.8 | 2.9 | 24.3 | 6.6 | 1.5 |
| load | hot | 2 | 106 | 172 | 384 | 244 | 715.3 | 1125.3 | 3.8 | 29.3 | 7.9 | 1.6 |

Serial file sync accounted for 83–88% of construction. Scattered updates
installed 776 immutable objects for only 128 edits. Under contention two
workers improved hot-key throughput from 69 to 106 edits/s while scattered
throughput fell from 63 to 54. Idle hot-key results changed direction
between runs. Test on the intended filesystem before enabling this option.
The next opportunity is to reduce how many files each checkpoint installs
while preserving independent reads and durable publication.

Separate memory runs measured the probe PID with Linux wait4. Whole
process peaks were 20,160 KiB without the competing writer and 19,240
KiB with it, including import and parity checks across both worker
counts. These runs overlapped other verification and are excluded
from the timing table. The old cumulative child measurement followed
the build when run order reversed. A control wrapper started with
58,320 KiB already recorded after a preceding allocation, while wait4
reported only 9,636 KiB for its child. Use the PID-specific value.

## Checkpoint packing

These historical measurements used the earlier alias layout. See
[portable packs](#portable-packs) for measurements of the replacement.

Use the [checkpoint workers](#checkpoint-workers) fixture with
`python3 scripts/checkpoint-capacity.py target/release/examples/update_probe packing`.
Add `--load` for the competing writer. One construction worker alternates
between loose and packed output in the same order as the worker comparison.
All modes use full verification. Each pass checks the complete record set
against the expected state. The four runs used idle, load, load and idle order
on a shared Linux host. Peak RSS across whole runs was 18,476–19,688 KiB.

Each row covers eight 128-edit passes. Throughput includes flush. Receipt
is the mean of per-pass p95s from submission through durable acknowledgement.
Objects counts logical names and Files counts new physical immutable files.
KiB is encoded member payload, excluding pack tables. All phase times are
mean ms per pass. Sync is part of Stage. One loaded scattered loose pass
published nine generations. The other passes each published eight.

| Run | Keys | Layout | Edits/s | Receipt ms | Objects | Files | KiB | Stage | Sync | Verify | Journal |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | loose | 54 | 337 | 776 | 776 | 442 | 1887.1 | 1631.8 | 118.8 | 282.4 |
| idle | scattered | packed | 190 | 81 | 776 | 29 | 443 | 226.5 | 54.1 | 109.7 | 262.6 |
| idle | hot | loose | 135 | 115 | 384 | 384 | 244 | 596.0 | 475.4 | 72.3 | 191.7 |
| idle | hot | packed | 355 | 44 | 384 | 16 | 244 | 90.6 | 17.1 | 72.5 | 152.1 |
| load | scattered | loose | 43 | 447 | 777 | 777 | 443 | 2309.5 | 2067.7 | 111.3 | 403.3 |
| load | scattered | packed | 307 | 52 | 776 | 29 | 443 | 156.2 | 36.9 | 91.6 | 124.9 |
| load | hot | loose | 90 | 197 | 384 | 384 | 244 | 976.8 | 838.5 | 91.3 | 276.8 |
| load | hot | packed | 320 | 48 | 384 | 16 | 244 | 104.6 | 21.4 | 85.8 | 150.1 |

Packing reduced file sync time for every distribution. The largest
throughput difference also coincided with lower journal time. Shared
storage varied considerably between passes. Treat the ratios as
workload measurements. The four runs preceded the final hard-link
preflight and stricter member checks.

### Final packing comparison

The final build repeated the loaded and idle runs with four passes
per row, including the stricter validation. Peak RSS was 20,524 KiB
and 20,060 KiB respectively. The same units and definitions apply.

| Run | Keys | Layout | Edits/s | Receipt ms | Objects | Files | KiB | Stage | Sync | Verify | Journal |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | loose | 75 | 248 | 776 | 776 | 442 | 1313.9 | 1099.9 | 99.1 | 211.8 |
| idle | scattered | packed | 264 | 64 | 776 | 29 | 443 | 166.2 | 40.1 | 80.8 | 174.7 |
| idle | hot | loose | 116 | 114 | 384 | 384 | 244 | 758.6 | 631.1 | 89.0 | 198.3 |
| idle | hot | packed | 317 | 46 | 384 | 16 | 244 | 93.5 | 18.3 | 68.5 | 177.7 |
| load | scattered | loose | 41 | 498 | 776 | 776 | 442 | 2481.6 | 2177.7 | 130.2 | 338.3 |
| load | scattered | packed | 179 | 93 | 776 | 29 | 443 | 233.6 | 49.1 | 110.3 | 297.9 |
| load | hot | loose | 139 | 184 | 384 | 384 | 244 | 574.2 | 450.0 | 72.4 | 224.6 |
| load | hot | packed | 178 | 262 | 384 | 16 | 244 | 121.6 | 28.6 | 81.3 | 435.2 |

Throughput improved across all four comparisons. Loaded hot-key
receipt latency regressed. One packed pass had a receipt p95 of
865 ms, with 1,139 ms in journal installation and 147 ms in
construction across that pass. The other three packed p95s were
45–75 ms. Packing accelerates construction but gives no bound on
journal sync latency. Keep it opt-in.

### Packed reads and retained space

Run `target/release/examples/update_probe packing-reads`. Import 32,768
rows with a 256-row leaf target, update 128 scattered keys in packed
checkpoints, collect all but the head and export that generation to
an empty directory. Check both root digests and look up all edited keys
individually and as a batch. Measurements exclude open and use the OS
page cache. Each layout has two reader opens with five sweeps each.
The budgeted reader uses 8 MiB. Unix file counts and lengths count
each inode once. Allocated bytes use the filesystem's reported block
counts and exclude directory overhead.

| Layout | Files | File lengths (bytes) | Allocated bytes | Lazy single / batch (ms) | Budgeted single / batch (ms) |
|---|---:|---:|---:|---:|---:|
| Loose export | 710 | 338,926 | 2,904,064 | 3.95 / 2.73 | 1.97 / 1.26 |
| Mixed store after collection | 299 | 469,222 | 1,499,136 | 3.89 / 2.73 | 2.11 / 1.34 |

Times are medians for 128 lookups on the final build. This small
comparison includes warm caches and concurrent test activity. It
does not establish cold-read parity. Packed file lengths include the
member tables and obsolete members alongside live ones. The mixed
store retained 38% more bytes by length while occupying 48% fewer
allocated file blocks on this volume. A copied snapshot drops retired
members. Measure both figures over longer update and retention cycles
before enabling packing for space-sensitive workloads.

## Inline checkpoint journals

Use `python3 scripts/checkpoint-capacity.py target/release/examples/update_probe inline`
after a release build. Both modes use packed checkpoint objects, one
construction worker and full verification. The probe compares segmented
journals with atomic replacement of a single coalesced journal in the
same alternating sequence as the packing probe. Each 128-edit pass
checks every record against the expected state after flush.

Idle and load rows combine eight passes each on the shared Linux host,
in idle, load, load and idle order. The competitor uses the same 4 KiB
file sync loop as the construction probe. The checkpoint limit was
four groups, 8 MiB and one second. One scattered baseline pass hit
nine generations and a 3.4-second maximum receipt time. The other
63 passes published eight generations each. Whole-run peak RSS ranged
from 19,184 to 20,816 KiB.

The large rows use a separate `inline-large` run without a deliberate
competitor. Those rows combine four passes each, with 4,096 extra
repeated text bytes per edit and up to 16 groups per checkpoint.
Both payload size and checkpoint size changed. Compare journals within
each row pair.

Throughput includes flush. Receipt is the mean of per-pass p95s from
submission through receipt in ms. Groups, file installations and KiB
are per-pass journal averages including replacements. Stage, directory
sync and journalling are cumulative ms averaged across passes. Directory
sync overlaps both other timers. Inline journal time includes decoding
and coalescing. Segmented journal time starts after encoding.

| Run | Keys | Journal | Edits/s | Receipt ms | Groups | Files | KiB | Stage | Dir sync | Journal ms |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | segmented | 261 | 66 | 32 | 64 | 18.2 | 159.0 | 181.3 | 191.1 |
| idle | scattered | inline | 374 | 45 | 32 | 32 | 36.7 | 154.8 | 94.8 | 85.8 |
| idle | hot | segmented | 187 | 119 | 32 | 64 | 17.9 | 175.4 | 358.0 | 292.5 |
| idle | hot | inline | 267 | 54 | 32 | 32 | 26.7 | 140.7 | 195.3 | 158.3 |
| load | scattered | segmented | 148 | 168 | 32 | 64 | 18.2 | 401.7 | 403.3 | 322.1 |
| load | scattered | inline | 265 | 72 | 32 | 32 | 36.7 | 204.0 | 150.1 | 135.1 |
| load | hot | segmented | 480 | 34 | 32 | 64 | 17.9 | 75.6 | 93.3 | 89.3 |
| load | hot | inline | 598 | 27 | 32 | 32 | 26.7 | 75.9 | 61.0 | 46.2 |
| large | scattered | segmented | 581 | 10 | 32 | 64 | 536.2 | 103.8 | 49.5 | 85.3 |
| large | scattered | inline | 677 | 9 | 32 | 32 | 4463.5 | 99.4 | 29.3 | 63.4 |
| large | hot | segmented | 111 | 350 | 32 | 64 | 535.4 | 71.8 | 547.4 | 1017.2 |
| large | hot | inline | 381 | 45 | 32 | 32 | 1021.0 | 43.4 | 150.9 | 251.9 |

The inline journal halved file installations and improved measured
throughput. Storage stalls varied widely between passes. For large
scattered edits, inline journal bytes grew 8.3 times for a 17% throughput
gain. Keep segmented logging as the default and evaluate both write
volume and tail latency on the intended storage.

## Reclaiming retired pack members

Run `target/release/examples/update_probe compact` for the same 32,768-row
fixture as the packed read comparison. After collection, pin the head,
preview and apply compaction using surviving names, then confirm the
next preview finds no work. The probe checks the generation digest
against an unpacked export and reads all 128 changed keys.

The Linux run selected 21 packs with 351 surviving members. Preview
took 4.4 ms and application took 67 ms. Combined selected file lengths
fell from 284,630 to 189,710 bytes. Across the store, lengths fell from
469,222 to 374,302 bytes and allocated blocks from 1,499,136 to 1,404,928
bytes. The equivalent loose export used 338,926 bytes by length and
2,904,064 bytes by allocation. These measurements exclude directory
metadata. Legacy overlays can retain the old files separately.

## Adaptive checkpoint journals

Build the release example and run the Linux harness from the repository root.

```sh
cargo build --locked --release -p indicis --example update_probe
for mode in adaptive adaptive-large inline-large mixed
do
    python3 scripts/checkpoint-capacity.py target/release/examples/update_probe "$mode"
done
```

The first three modes use the inline comparison fixture. Each alternates
four passes per policy for each key distribution. Rates include flush.
The table gives throughput over 512 edits, mean pass receipt p95 and
mean journal KiB per 128 edits. Each cell gives segmented followed by
adaptive. Small passes allow four groups per checkpoint and large passes
allow sixteen with 4 KiB of extra text per edit.

| Edits | Edits/s | p95 ms | Journal KiB |
| --- | ---: | ---: | ---: |
| Small scattered | 432 / 525 | 36 / 31 | 18.2 / 36.7 |
| Small hot | 539 / 665 | 29 / 24 | 17.9 / 26.7 |
| Large scattered | 692 / 700 | 10 / 10 | 536.2 / 730.5 |
| Large hot | 869 / 1194 | 11 / 8 | 535.9 / 1021.0 |

Large scattered passes promoted twice each, after three inline groups
per checkpoint. Forced inline used 4,463.5 KiB in a separate run.
Adaptive saved 84% of those bytes while still writing 36% more than
segmented. Both hot workloads stayed inline. All passes verified the
snapshot and checked every row. Process peak RSS was below 21 MiB.
Storage contention varied between runs. Compare rates within each pair.

## Mixed reads, writes and compaction

Run the `mixed` probe again with `--load` to add a competing 4 KiB write
and sync loop. Two independent 16,384-row stores exchange roles over 32
rounds. Each round pins both heads for lazy point reads, submits 128
edits to one store and collects and compacts the other. The exclusive
writer lease prevents simultaneous maintenance and writes in one store.
Each reader checks 64 keys with a 1 ms pause between requests. Half
the edits target eight hot keys and half scatter across the store.
Each adds 1 KiB of repeated text. The packed writer uses asynchronous
publication, eight groups per checkpoint and full verification.

Receipt times include admission and waiting for the durable ticket.
Lookup times exclude opening and the pause between requests. Elapsed
time includes writer reopening, publication and maintenance during
the rounds. A final collection, compaction, snapshot verification and
comparison of every row with the expected state run outside the timer.

Each Linux run sampled 4,096 durable receipts and 4,096 lookups.

| Load | Elapsed s | Receipt p50 / p95 / p99 ms | Max receipt ms | Lookup p50 / p95 / p99 µs | Peak RSS KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| No added syncs | 33.8 | 9 / 53 / 93 | 154 | 93 / 163 / 190 | 16,748 |
| Competing syncs | 55.3 | 14 / 82 / 248 | 1,278 | 103 / 180 / 204 | 16,192 |

The runs promoted 128 and 127 journals respectively and compacted
1,370 and 1,375 packs, counting repeat work. Combined file lengths
grew from 414,628 to 672,986 bytes in both runs. Allocated file blocks
fell from 5,906,432 to 1,167,360 bytes as packed updates replaced loose
objects. These figures count each inode once per store and exclude
directory metadata. The short runs with compressible values do not
establish steady-state growth or a production latency bound. Competing
syncs pushed the slowest receipt past one second.

## Directory syncs during collection

The mixed probe now reports queue admission percentiles separately from
receipt times. Each round prints the slowest receipt, retired name and
pack counts, collection time including open, compaction time including
listing, and writer statistics. `publisher_wait_ns` measures the journal
worker's time handing sealed slots to the publisher. Timings for
different threads overlap. A group can be waiting for publication
while the other store is collecting or compacting.

For this Linux comparison both release builds used the instrumented
probe and `mixed --load`. The baseline synced after every deletion.
The batched version synced after retiring manifests, then once per
256 unreachable files or remaining fraction. Collection of four
manifests and 450 unreachable objects thus requires three directory
syncs instead of 454. Journal, object installation and publication
barriers stayed the same. The two binaries ran in opposite orders
across pairs, with separate temporary stores each time.

| Run | Elapsed s | Median collection ms | Median compaction ms | Receipt p95 / p99 ms | Max receipt ms | Lookup p99 µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline 1 | 84.2 | 1,585 | 279 | 111 / 484 | 5,236 | 421 |
| Batched 1 | 26.4 | 54 | 431 | 93 / 161 | 6,445 | 203 |
| Batched 2 | 19.3 | 50 | 278 | 112 / 183 | 768 | 189 |
| Baseline 2 | 63.6 | 1,033 | 212 | 96 / 178 | 338 | 200 |

Collection medians fell by 95–97% and both mixed runs finished sooner.
The second pair each removed 14,008 names during the timed rounds and
compacted 1,370 packs including final cleanup. All four runs passed
snapshot and row verification. Earlier compaction can overlap more of
the active writer's work. Compaction medians and maximum receipt times
rose in both pairs. The p99 improvement in the first pair did not repeat.

In the slowest baseline round, directory syncs took 5.57 s across the
writer threads while publisher handoff took 19 µs. In the slowest
batched round, journal installation took 6.85 s, compaction took 7.04 s
on the other store and publisher handoff took 86 ms. These overlapping
round totals cannot attribute a particular stall to a single syscall.
Measure compaction pacing and file sync latency on the target device
before setting a tail latency objective.

## Pacing pack compaction

The `paced` mode uses the same two-store mixed workload. Collection
continues in parallel. Once the maintenance worker has listed the
surviving names, it waits for foreground receipts. Every 100 ms that
receipts remain outstanding it scans up to 256 candidates and rewrites
at most one partial pack. It releases the writer lease before each
wait. When all tickets have returned it drains the remaining names,
which may overlap publication. Every round waits for maintenance and
publication before rotating stores. Compaction time includes waiting.

The example owns the pacing policy. Applications can choose a different
signal, interval and budget using `compact_packs_step` or
`CompactPacksStep`. A step cannot interrupt an in-flight sync.
The normal compaction calls retain their existing behaviour.

Build the example in release mode, then run the Linux comparison with
the same competing sync loop for all four processes.

```sh
for mode in mixed paced paced mixed
do
    python3 scripts/checkpoint-capacity.py target/release/examples/update_probe "$mode" --load
done
```

| Run | Elapsed s | Receipt p50 / p95 / p99 ms | Max receipt ms | Lookup p99 µs | Packs compacted |
| --- | ---: | ---: | ---: | ---: | ---: |
| Mixed 1 | 34.1 | 14.6 / 206 / 716 | 2,170 | 203 | 1,379 |
| Paced 1 | 15.9 | 4.7 / 22 / 154 | 4,933 | 190 | 1,378 |
| Paced 2 | 9.1 | 5.2 / 26 / 51 | 81 | 200 | 1,370 |
| Mixed 2 | 13.1 | 15.1 / 47 / 70 | 988 | 184 | 1,375 |

All four runs completed maintenance and verified both snapshots and
every final row. Adaptive checkpoints vary with admission timing,
so the exact pack counts differ. Pacing reduced observed receipt p99
by 78% and 26% in the two pairs. Host load varied considerably.
Lookup p99 moved in opposite directions across the pairs.

The slowest paced receipt took 4.93 s. In that round the writer
recorded 4.85 s of directory sync time and 71 ms of publisher waits.
These totals overlap other work. Pacing left a substantial outlier
and remains an application policy. Preserve the existing durability
barriers and qualify the schedule on the intended storage device.

## Individual sync latency

Two Linux release builds ran the paced comparison with competing syncs
in opposite orders. Both recorded individual successful file and directory
`sync_all` calls across the journal and publication threads. The baseline
used separate directory barriers for retiring the segments and descriptor.
The combined build shared that barrier after durable publication. Both
kept the staged root until the cleanup barrier completed.

Run `python3 scripts/checkpoint-capacity.py target/release/examples/update_probe paced --load`.
Sum `file_syncs` and `directory_syncs` across the 32 round reports.
Take the largest `max_file_sync_ns` and `max_directory_sync_ns` across
those reports. Sampling follows flush and precedes writer close.
These counters exclude the other store's maintenance work.

| Run | File syncs | Directory syncs | Slowest file / directory sync ms | Receipt p95 / p99 ms | Max receipt ms | Elapsed s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Separate 1 | 2,207 | 2,210 | 599 / 598 | 61 / 284 | 1,697 | 22.7 |
| Combined 1 | 2,206 | 2,080 | 213 / 214 | 61 / 107 | 295 | 19.1 |
| Combined 2 | 2,206 | 2,080 | 206 / 58 | 59 / 157 | 424 | 16.0 |
| Separate 2 | 2,208 | 2,211 | 4,215 / 263 | 81 / 168 | 4,299 | 28.6 |

Each run issued 4,096 writes in 1,024 journal groups and checked both
final snapshots and all records. Sharing the barrier saves one directory
sync per segmented checkpoint. Adaptive checkpoint boundaries varied
slightly, with 129 published generations in each baseline and 128 in
each combined run. The number of directory syncs fell by about 6%.

The worst baseline receipt occurred in a round with a 4,215 ms file
sync during journal or anchor replacement. The longest directory sync
in that same round took 28 ms. The combined runs also saw stalls during
segment installation and log replacement. These are separate operations
from retirement. The measured p99 gains varied widely and cannot be
attributed solely to the reduced barrier count.

## Issue qualification, 196 through 213

Linux amd64, AMD Ryzen AI 5 340, local release library. These are synthetic
workloads on a shared host. The private 9.4 million row integration corpus
was unavailable. Use these measurements to choose experiments, not service
level guarantees. The 32,768 row and 7,799 row workloads are independent.

### Ranked equality and locality (196, 199, 203, 211)

Run the release field_probe with INDICIS_PAYLOAD=1, then repeat with
INDICIS_PAGE_BYTES=65536 and INDICIS_CLUSTER=name. All 15 permitted hits
matched the full scan. Each secondary occupied 917,504 bytes.

| Layout | Import s | Lazy scan ms | Lazy indexed ms | Indexed decoded bytes | Budgeted indexed ms | Commit with reuse ms |
|---|---:|---:|---:|---:|---:|---:|
| Ordinary | 0.66 | 35.15 | 4.40 | 6,047,544 | 0.497 | 23.44 |
| Clustered 64 KiB | 1.30 | 42.57 | 0.81 | 509,399 | 0.145 | 31.62 |

Full scans visited 99 and 639 blocks respectively. Both indexed queries
visited 15. Clustering improved selective searches at a cost to imports
and scans. See [layout advice](../embedded.md#comparing-layouts) for mixed
workloads. Separately, the range refresh regression measured one directory
read and 31 posting hits after editing one range, against 32 directory reads
on cold open. The test checks result parity and trims the cache.

### Ordered reads (200, 201)

In the Go module with the matching native library, run
`CGO_ENABLED=0 go test -tags indicis_local -run '^$' -bench '^BenchmarkOrderedProjection$' -benchmem -benchtime=50x`.
Use INDICIS_NARROW=1 for the line number alone and INDICIS_COLUMNS=1
for typed columns. The wide projection has five strings and two numbers.
Each call returns 7,799 rows. Timing includes native execution, transfer
and decoding. Validation runs outside timing.

| Fields | API | p50 ms | p95 ms | Bytes/op | Allocations/op |
|---|---|---:|---:|---:|---:|
| One | ReadCover | 6.89 | 10.82 | 3,980,211 | 47,736 |
| One | ReadCoverColumns | 4.37 | 6.11 | 918,629 | 24,330 |
| Seven | ReadCover | 16.31 | 23.58 | 7,048,198 | 141,325 |
| Seven | ReadCoverColumns | 16.48 | 23.87 | 4,557,058 | 63,347 |

The narrow projection benefits most. Wide projections allocated less
with similar wall time. Both use the same framed transport.

### Cover encoding experiment (202)

Run `python3 scripts/cover-codec-probe.py` with no flags, --compact or
--anchors. Repeat each with --unique. This Linux Python model starts with
65,536 sorted rows, 32 or 65,536 distinct labels, and four required string
fields. It models the ICOV0001 key, projection and offset encoding and a
candidate using 128-row dictionaries, signed order deltas and scalar IDs.
Anchors add the first key of each page to an in-memory search directory.
Build includes generation of the sorted input, encoding, sync and hashing.
The probe averages 256 random key seeks and times one 7,799-row listing.
Peak RSS includes the interpreter, mappings and result verification.

| Labels | Encoding | File bytes | Build s | Seek ms | List ms | Peak KiB |
|---|---|---:|---:|---:|---:|---:|
| Repeated | Current model | 11,719,632 | 0.540 | 0.022 | 23.04 | 44,232 |
| Repeated | Compact | 1,155,504 | 0.144 | 1.613 | 14.24 | 29,936 |
| Repeated | Compact with anchors | 1,185,689 | 0.146 | 0.170 | 14.78 | 30,280 |
| Unique | Current model | 11,719,632 | 0.342 | 0.026 | 26.40 | 44,600 |
| Unique | Compact | 4,060,592 | 0.181 | 2.369 | 19.31 | 33,900 |
| Unique | Compact with anchors | 4,090,777 | 0.172 | 0.227 | 18.67 | 33,748 |

The original model spends 3,789,760 bytes on keys, 6,356,992 on projections
and 1,572,880 on offsets and trailer. Repeated compact pages spend 624,128
on dictionaries, 265,120 on keys and 262,144 on projections. Unique pages
spend 3,355,136, 350,624 and 350,720 respectively. Directory and trailer
cost 4,112 bytes or 34,297 with anchors.

The model checks every row in 97-row slices crossing ties and rejects
changes to data, directory and trailer against a trusted whole-file digest.
It does not implement the native cursor, optional fields, external sorting
or generation verification. Keep ICOV0001. Even with anchors the model
requires decoding an entire page for a single hit. Test independently
addressable keys and projections in Rust before proposing a format change.

### Receipts, visibility and admission (204, 205)

Run `python3 scripts/checkpoint-capacity.py target/release/examples/update_probe construction`
then repeat with --load. The second run adds a competing 4 KiB write and
sync every 20 ms plus IO time. Idle means no deliberate competing sync.
The shared machine also ran other work, including builds. Each process
imported 131,072 records, tested each policy in forward and reverse order
and verified the snapshots and changed records. All 40 rounds accepted
and published 128 edits each. Peak process RSS was 20,428 KiB without
deliberate load and 20,120 KiB with load.

Times are milliseconds. Pairs give the two runs in order. Receipt p95
includes admission and observation by a separate thread. Flush measures
elapsed time for the entire round through durable publication. Backlog
and journal-to-visibility lag are maxima across both rounds. Published
has no journal. The final six columns sum both rounds. Times overlap,
including directory sync within other operations.

| Load | Keys | Policy | Receipt p95 | Flush | Backlog | Lag | Queue | Journal | Stage | Verify | Dir sync | Publish |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| idle | scattered | Published | 228.3 / 282.5 | 1781.7 / 8127.0 | 8 | 0.0 | 4051 | 0 | 9633 | 0 | 322 | 273 |
| idle | scattered | Journalled | 234.9 / 209.7 | 2557.0 / 2159.7 | 8 | 168.9 | 4593 | 228 | 3318 | 820 | 693 | 106 |
| idle | scattered | Pipelined | 75.5 / 69.9 | 1102.8 / 1063.4 | 12 | 54.5 | 2076 | 102 | 1322 | 636 | 295 | 90 |
| idle | scattered | Checkpointed | 88.1 / 855.1 | 701.0 / 3835.1 | 20 | 1092.6 | 4325 | 596 | 3615 | 224 | 503 | 43 |
| idle | scattered | AsyncCheckpointed | 263.3 / 741.3 | 2500.0 / 4347.0 | 36 | 2246.8 | 5015 | 853 | 6227 | 213 | 818 | 68 |
| idle | repeated | Published | 738.4 / 1537.8 | 1664.7 / 3670.7 | 8 | 0.0 | 4907 | 0 | 5116 | 0 | 224 | 216 |
| idle | repeated | Journalled | 72.7 / 118.4 | 1049.8 / 1659.8 | 8 | 112.8 | 2629 | 112 | 1643 | 722 | 357 | 105 |
| idle | repeated | Pipelined | 66.8 / 218.7 | 1074.1 / 2985.6 | 12 | 213.6 | 3841 | 188 | 2785 | 842 | 639 | 143 |
| idle | repeated | Checkpointed | 197.5 / 244.2 | 1455.0 / 1832.1 | 20 | 265.8 | 2979 | 680 | 2255 | 192 | 630 | 35 |
| idle | repeated | AsyncCheckpointed | 141.3 / 133.1 | 1353.4 / 1040.8 | 36 | 418.7 | 1817 | 724 | 1981 | 175 | 615 | 30 |
| loaded | scattered | Published | 3414.0 / 467.9 | 5696.9 / 3389.7 | 8 | 0.0 | 9002 | 0 | 8670 | 0 | 397 | 413 |
| loaded | scattered | Journalled | 2573.2 / 218.7 | 8860.6 / 3602.5 | 8 | 4101.6 | 12312 | 443 | 7670 | 793 | 1451 | 2576 |
| loaded | scattered | Pipelined | 69.3 / 144.2 | 1001.3 / 2185.9 | 12 | 164.7 | 2975 | 168 | 2128 | 772 | 471 | 132 |
| loaded | scattered | Checkpointed | 213.5 / 291.9 | 1197.9 / 1667.1 | 20 | 295.1 | 2471 | 314 | 2258 | 164 | 321 | 52 |
| loaded | scattered | AsyncCheckpointed | 266.6 / 146.2 | 2086.3 / 1103.5 | 36 | 556.9 | 2566 | 679 | 2786 | 157 | 500 | 35 |
| loaded | repeated | Published | 86.4 / 333.0 | 872.5 / 2815.0 | 8 | 0.0 | 3613 | 0 | 3446 | 0 | 323 | 238 |
| loaded | repeated | Journalled | 113.1 / 584.8 | 1265.2 / 5514.2 | 8 | 333.6 | 6636 | 391 | 5040 | 732 | 1093 | 261 |
| loaded | repeated | Pipelined | 209.0 / 67.3 | 2538.7 / 1062.1 | 12 | 129.4 | 3393 | 185 | 2656 | 537 | 646 | 188 |
| loaded | repeated | Checkpointed | 244.5 / 55.2 | 3875.4 / 453.4 | 20 | 2655.0 | 4150 | 385 | 3683 | 149 | 2691 | 45 |
| loaded | repeated | AsyncCheckpointed | 160.1 / 170.3 | 1407.8 / 946.5 | 36 | 473.1 | 1909 | 768 | 1891 | 146 | 598 | 49 |

In the first loaded scattered journalled round, the longest file sync
took 3,729 ms during immutable object installation. The longest directory
sync took 11 ms. The longest visibility lag reached 4,102 ms. A fast
journal receipt alone does not bound visibility. Pipelining helped the
scattered workload here. Results for repeated keys varied with run order.
Keep the scheduling choice explicit and repeat on dedicated storage.

For admission, the Rust paused worker and Go TrySubmit tests cover queue
saturation, permanent limits, cancellation before calling native code,
retry and worker failure. Retry only a rejected admission. A failure
after receipt requires checking the published generation.

### Correctness and release checks (197, 198, 206 through 210, 212, 213)

The configurable full-reader allowance from PR 198 covers issue 197.
Refresh tests now exercise failure, retry, revocation and recovery.
Go tests preserve pending edits and reject malformed keys before flushing.
Lease tests reject generation zero and preserve valid pins. The Rust
resident oracle and three restricted Go searches use the same access
fixture. Transport tests check status identity, malformed generations
and cancellation.

The local native build passed Go tests and the race detector. With
GOWORK=off, the pinned linux_amd64 v0.2.0 module failed TestKeyAccessPages.
Keep publication blocked until the pinned modules match the release build
and the [platform checks](../go-platforms.md) pass. The local negative
checks cover archive drift and host key replacement. No release was made.

### Native compact covers (202 follow-up)

The opt-in [compact cover](../embedded.md#compact-ordered-covers) uses a
direct offset for each key and projection. Unlike the page experiment,
it shares a repeated run label without decoding other rows. It keeps the
original 24-byte offset entries and uses positional projection cells.
The default writer still produces ICOV0001.

Repeat the ordered Go benchmark above with INDICIS_COLUMNS=1 and the
seven-field projection. Use INDICIS_COMPACT=1 to select the second format.
Set INDICIS_UNIQUE=1 for distinct equal-length labels and a prefix scan.
The control uses one label and an exact scan. Each returns all 7,799 rows.
The benchmark checks order, IDs and scalar values against a JSON read.

| Labels | Format | File bytes | Build ms | Listing p50 / p95 ms |
|---|---|---:|---:|---:|
| Repeated | ICOV0001 | 1,884,053 | 35.24 | 20.25 / 43.03 |
| Repeated | ICOV0002 | 1,503,012 | 71.88 | 18.28 / 27.45 |
| Unique | ICOV0001 | 1,884,053 | 31.70 | 19.16 / 25.74 |
| Unique | ICOV0002 | 1,526,406 | 51.45 | 19.93 / 34.93 |

These Linux amd64 runs used a local release build with ranked codecs,
50 timed reads and one timed build per case on a shared host. File sizes
fell by 19 to 20 percent. Build time increased in both cases. Projection
encoding currently parses the sorted JSON once more to produce each
compact row. Prefer the original format when build cost dominates.

### Sparse ranked reads and physical layout

Run the release field_probe example with INDICIS_PAYLOAD=1 and
INDICIS_BUDGET=1048576. Leave INDICIS_PAGE_BYTES unset for the default
layout. For the other runs set INDICIS_CLUSTER=name and the indicated
byte target. Zero retains the 512-row target with local sorting by name
and line. The probe checks all results against a scan over 32,768 rows
with 1 KiB payloads. One of 16 matching records is denied.

| Layout | Lazy first indexed ms | Decoded bytes, lazy | Budgeted median µs | Final primary misses |
|---|---:|---:|---:|---:|
| Default | 3.92 | 6,047,544 | 23 | 0 |
| Sorted, 0 | 3.40 | 6,047,544 | 21 | 0 |
| Sorted, 65536 | 0.68 | 509,399 | 399 | 14 |
| Sorted, 16384 | 0.92 | 80,589 | 596 | 0 |

Linux amd64, nine indexed searches including the first, after a scan.
Filesystem caches were uncontrolled. Decoded bytes measure processor
work and do not establish physical device traffic. The sorted zero-byte
target previously took 4.35 ms at the median with 15 final misses on
c94e31a. Timings vary on this shared host.

Local sorting left the matches spread across 15 blocks in every case.
Smaller pages cut the first decode cost but added directory work. Many
small pages fall below the 64 KiB threshold for retaining sparse rows.
Benchmark both new and repeated terms before choosing a page target.

### Small pages and cross-leaf placement

With the same field_probe settings and a 1 MiB reader budget, sparse
retention on small pages reduced final misses for the sorted 64 KiB
target from 14 to zero. The 16 KiB and row-limited layouts also had zero
final misses. All three retained the original lazy decode counts. This
change affects retention after a read, with no conversion of stored pages.

Run the following from go with a matching ranked-codecs native build.

```sh
CGO_ENABLED=0 GOMAXPROCS=3 go test -tags indicis_local -run '^$' \
  -bench '^BenchmarkRankedLocality$' -benchtime=50x -benchmem .
```

The benchmark distributes 32,768 events across routing leaves, sorts
locally by text with a 64 KiB target and selects 512 equal labels.
It checks all 20 ranked hits and totals against a full scan after each
timed query. The secondary reader uses 2 MiB for retained pages and
32 MiB for workspace. The trimmed run drops reader pages between calls.
The compact cover orders projected data by text and sequence across
leaves. Its time includes decoding into Go, constructing records and
ranking all candidates through the native client. Build, attachment,
trimming and verification are outside timing.

| Path | Previous mean ms | Revised mean ms |
|---|---:|---:|
| Secondary after trim | 3.61–3.96 | 3.28–3.62 |
| Secondary warm | 1.46–1.67 | 0.76–1.17 |
| Compact cover and rerank | 1.32–1.51 | 1.49–1.62 |

Two Linux amd64 passes in opposite order with ee17a1e as the baseline.
A concurrent import contributed to timing variation. The cover path
allocated roughly 455 KB per operation in Go versus 143 KB for the
secondary. This comparison relies on complete sort keys, unrestricted
access and literal scoring with all required fields projected. Missing
keys, filtered access or collection-wide statistics require separate
parity checks. Keep the ordinary ranked reader as the general path.

### RC2 selective reads and incremental writes

Run the release field_probe with INDICIS_PAYLOAD=1, then add
INDICIS_PAGE_BYTES=65536 and INDICIS_CLUSTER=name. The first read follows
reader trimming. It can still benefit from the OS cache. Medians span
nine searches. These Linux amd64 samples ran during release builds.
Use the byte counts for layout decisions and repeat timings on the target
device. Peak RSS was about 20 MiB for each layout, measured for the whole
process. The reader cache budget was 8 MiB.

| Layout | Build ms | Attach ms (budgeted) | First indexed ms (budgeted) | Warm median ms | Lazy indexed median ms | Decoded bytes (lazy) |
|---|---:|---:|---:|---:|---:|---:|
| Ordinary | 148 | 1.09 | 11.77 | 0.067 | 8.24 | 6,047,544 |
| Clustered 64 KiB | 143 | 0.75 | 1.37 | 0.034 | 1.14 | 509,399 |

The initial index took 917,504 bytes. Replacing one matching row and
deleting another reduced permitted matches from 15 to 13. The reopened
index matched a scan and its digest matched a fresh rebuild. The 180-byte
JSON edit added 36,682 bytes to the ordinary store and 10,506 to the
clustered store. Both produced a new 917,476-byte index. These are
retained file lengths, excluding filesystem metadata and transient IO.
Reusing index entries still writes the entire sidecar. The clustered
base occupied 1,733,310 bytes against 1,534,813 for ordinary layout.

The mixed update_probe replay (4,096 edits per mode) measured receipt
p95/p99/max of 88.90/138.55/264.79 ms in mixed mode and
59.15/91.90/1,254.43 ms with pacing. The slowest paced round included
a 1,181 ms replacement log sync. Pacing does not guarantee a bound.
Keep durability barriers enabled.

### Disjoint bulk changes

On Linux amd64, seed 1,000 records in namespace n with IDs old0 through
old999. Use the default Go bulk writer to alternate deletion of each old
ID with insertion of new0 through new999. Flush once at the end. Measure
the increase in regular file lengths without collection. With the same
RC2 native library, the original SDK made 1,001 commits and added
24,843,913 bytes. Tracking pending deleted keys made one commit and added
59,032 bytes, identical to submitting all independent upserts before the
deletes. Both searches returned 1,000 replacements and no old records.
See [bulk visibility](../bulk-writes.md) before relying on automatic
flush boundaries.

### V4 checkpoint bursts

Build and run the Linux matrix with these commands.

```sh
cargo build --locked --release -p indicis --example burst_probe
python3 scripts/burst-capacity.py --kind mixed
python3 scripts/burst-capacity.py --batch 512
```

Each process imports and verifies 65,536 records in 32 unsplit roots
with 128 rows per block. One change group replaces a stable key, replaces
a key with a new identity, deletes a key or updates a hot key. The skew
workload cycles through 64 keys. Mixed interleaves the four operations.
Each submission is one checkpoint with incremental verification and
packed objects. The probe waits for publication, checks a pinned reader,
measures 101 point reads, reopens through recovery and checks every live
record against the expected revision. A separate process interruption
test exercises recovery during construction, publication and collection.

The following runs used input order and a limit of 512 groups. Encoded
MB compares the original packing path with the same counters against
verified block reuse. Decoded and encoded sizes are uncompressed. Object
MB measures newly installed payload excluding journal and pack headers.
All byte figures use decimal MB.

| Workload | Groups | Unique leaves | Visits | Decoded MB | Encoded MB before / after | Reused blocks | Object MB |
|---|---:|---:|---:|---:|---:|---:|---:|
| Stable keys | 1,000 | 32 | 64 | 23.97 | 23.98 / 14.93 | 409 | 1.76 |
| Stable keys | 10,000 | 32 | 640 | 240.26 | 240.32 / 149.78 | 4,102 | 18.66 |
| Key churn | 1,000 | 32 | 64 | 23.97 | 23.98 / 23.09 | 38 | 2.43 |
| Key churn | 10,000 | 32 | 640 | 240.26 | 240.32 / 232.11 | 360 | 25.53 |
| Deletes | 1,000 | 32 | 64 | 23.88 | 23.70 / 22.81 | 38 | 2.37 |
| Deletes | 10,000 | 32 | 640 | 221.92 | 220.09 / 211.90 | 350 | 22.13 |
| Skew | 1,000 | 30 | 60 | 22.47 | 22.47 / 1.41 | 932 | 0.51 |
| Skew | 10,000 | 30 | 600 | 224.71 | 224.71 / 14.05 | 9,320 | 5.13 |

Immutable object deduplication already avoided installing identical
blocks. Reuse saves encoding work. It does not change installed bytes
for a fixed checkpoint sequence or bypass leaf validation. Deleting
keys often shifts later block boundaries and prevents reuse.

Mixed input was 0.177 MB for 1,000 groups and 1.773 MB for 10,000,
measured as serialised Changes including repeated operations. Prefix
uses a stable sort on the original key's root. New churn IDs occupy
a separate domain. This ordering would be unsafe for arbitrary dependent
edits. Retained growth counts each inode once, including pack overhead
and generation files. It excludes temporary writes, deleted journals
and filesystem metadata. RSS includes import and verification. Times
are single shared-host samples and include the wait for publication.

| Workload | Groups | Limit | Order | Visits | Encoded MB | Object MB | Growth MB | Time s | Point p95 µs | Peak MiB |
|---|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|
| mixed | 1,000 | 512 | input | 64 | 22.31 | 2.37 | 2.46 | 1.55 | 585 | 22.0 |
| mixed | 1,000 | 512 | prefix | 64 | 12.37 | 1.51 | 1.57 | 1.02 | 518 | 22.2 |
| mixed | 1,000 | 4,096 | input | 32 | 11.66 | 1.23 | 1.28 | 0.88 | 452 | 23.0 |
| mixed | 10,000 | 512 | input | 640 | 220.48 | 24.40 | 25.34 | 17.91 | 380 | 22.7 |
| mixed | 10,000 | 512 | prefix | 618 | 27.78 | 6.85 | 7.13 | 8.23 | 515 | 22.9 |
| mixed | 10,000 | 4,096 | input | 96 | 35.01 | 3.89 | 4.03 | 2.58 | 1477 | 26.6 |
| mixed | 10,000 | 4,096 | prefix | 96 | 13.51 | 1.93 | 2.01 | 2.63 | 425 | 27.9 |
| delete | 10,000 | 512 | input | 640 | 211.90 | 22.13 | 23.04 | 12.38 | 320 | 22.6 |
| delete | 10,000 | 512 | prefix | 51 | 16.75 | 1.74 | 1.87 | 1.65 | 654 | 23.4 |
| stable | 10,000 | 512 | input | 640 | 149.78 | 18.66 | 19.34 | 10.18 | 446 | 22.6 |
| stable | 10,000 | 512 | prefix | 51 | 18.88 | 2.22 | 2.35 | 1.97 | 508 | 23.6 |
| skew | 10,000 | 4,096 | input | 90 | 2.11 | 0.77 | 0.80 | 0.87 | 378 | 22.5 |
| skew | 10,000 | 4,096 | prefix | 32 | 0.75 | 0.27 | 0.29 | 0.39 | 379 | 22.2 |
| churn | 10,000 | 4,096 | input | 96 | 36.08 | 4.01 | 4.17 | 2.64 | 433 | 31.6 |
| churn | 10,000 | 4,096 | prefix | 96 | 15.79 | 2.26 | 2.34 | 7.89 | 569 | 32.8 |

For the 10,000 mixed groups, moving from 512 to 4,096 groups per checkpoint
in input order cut revisits from 608 to 64. Adding prefix grouping at
4,096 reduced growth again, from 4.03 to 2.01 MB. The latter two
runs had similar elapsed times. A larger checkpoint uses more memory
and can delay visibility. Use the smallest checkpoint that meets the
workload's throughput and visibility goals.

At 512 groups, grouping stable updates or deletes reduced visits from
640 to 51. Key churn still scattered the new IDs across roots. Its
grouped sample took longer despite writing fewer bytes. Sync latency
varied across runs. A competing-build delete sample took 57.23 s
including 24.88 s of file sync, compared with 12.38 s on replay.
Use repeat runs on the intended storage before changing defaults.

## Portable packs

Linux amd64 qualification on a Ryzen AI 5 340, compared with the RC4
branch at `0393818`. Run release binaries with the same feature set and
CPU affinity in baseline, candidate, candidate, baseline order.

```sh
cargo build --locked --release -p indicis --all-features --example update_probe
taskset -c 2,3 target/release/examples/update_probe packing-reads
taskset -c 2,3 target/release/examples/update_probe packing
```

The write probe alternates packed and loose checkpoints over 131,072
rows. Each pass submits 128 edits across eight generations, verifies
the head and checks records. The hot case edits eight keys repeatedly.
Times below are medians of eight passes per configuration. Receipt p95
is the median of the individual pass percentiles. Shared device load
varied considerably, including between runs of the loose control.

| Edits and layout | Publication ms | Receipt p95 ms | File syncs | Directory syncs |
| --- | ---: | ---: | ---: | ---: |
| Scattered, RC4 packed | 430.3 | 54.1 | 109 | 104 |
| Scattered, portable | 425.6 | 54.2 | 117–133 | 112–113 |
| Scattered, loose on candidate | 1,515.6 | 202.0 | 856 | 104 |
| Hot, RC4 packed | 843.7 | 127.0 | 96 | 104 |
| Hot, portable | 573.4 | 68.9 | 104–106 | 112–114 |
| Hot, loose on candidate | 1,624.0 | 259.8 | 464 | 104 |

Updating every touched locator leaf directly took 216–220 file syncs on
the hot workload. Buffering fresh mappings in bounded branch pages more
than halved that count. A split still adds work. The portable layout
retained the publication advantage over loose files in both workloads.
The timings alone cannot establish a speedup over RC4 across devices.

The read probe looks up 128 edited keys in 32,768 rows after collection.
Each cell is a median elapsed time in microseconds for all 128 keys,
over 20 samples including reader warmup. Budgeted readers use 8 MiB.

| Layout | Lazy single reads | Lazy batch | Budgeted single reads | Budgeted batch |
| --- | ---: | ---: | ---: | ---: |
| RC4 packed | 4,165 | 2,920 | 856 | 637 |
| Portable | 4,494 | 2,977 | 953 | 672 |
| Loose on candidate | 3,925 | 2,639 | 945 | 678 |

Portable reads were 2–11% slower than the old packed layout in this
sample. Budgeted times tracked the candidate loose control closely.
Portable storage occupied 1,531,904 allocated bytes across 300 files,
compared with 1,499,136 for the older packed layout and 2,904,064 for
710 loose files. Directory metadata is excluded.

For transfer, placement and verified retries run
`cargo test --release -p indicis --test checkpoint_packing -- --nocapture`.
The 2,048-row fixture copied 97 objects initially and four after a single
edit. Repeating an unchanged sync copied zero bytes and still verified
the destination. A separate test verifies a leased reader across hot
block relocation and compaction.

For the SDK comparison use matching native libraries and a local Go module
override as in CI. `BenchmarkWarmPoint` reads a 40,000-row collection.
`BenchmarkProjectionTransport` checks all 198 escaped strings in every
iteration. Only the candidate supports the binary response.

```sh
cd go
CGO_ENABLED=0 GOMAXPROCS=2 go test -tags indicis_local -run '^$' \
  -bench 'BenchmarkWarmPoint|BenchmarkProjectionTransport' -benchmem -benchtime=350ms -count=3 .
```

## Batching checkpoint pack relocations

[Issue 231](https://github.com/jmylchreest/indicis/issues/231) reported
high write volume during post-collection maintenance. Compare the
instrumented baseline `f3265e1` with the batched implementation on the
same filesystem. Allow at least 2 GiB of private temporary storage.

```sh
INDICIS_PACKS=6798 INDICIS_STEP=256 cargo test --release --locked \
  -p indicis --lib pack_churn_probe -- --ignored --nocapture
```

The probe constructs deterministic synthetic checkpoint bundles. The
larger fixture matches the issue's 6,798 partial packs and 9,463 surviving
members, with one retired object per partial pack and 6,798 additional
objects in unaffected packs. Both versions replaced 1,523,409,532 bytes
with 597,657,892 bytes. The probe previews once, steps through a sorted
listing in slices of 256 names, compares cumulative results with the
preview and reads every live object back by digest. The table below uses
wall time and Linux `/proc/self/io` `write_bytes` for the step loop only. This excludes setup,
preview and final verification. The probe isolates physical relocation
from the original application's replay, generation recovery and search.

| Implementation and pack limit | Calls | File syncs | Directory syncs | Locator bytes | Pack + locator bytes per moved member | Linux write GB | Wall s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Unbatched, 256 | 28 | 16,099 | 27,192 | 619,015,594 | 128,572 | 6.80 | 146.83 |
| Batched, 256 | 28 | 7,246 | 84 | 29,753,332 | 66,302 | 1.46–1.53 | 59.13–92.87 |
| Batched, 32 | 220 | 10,085 | 660 | 218,452,002 | 86,242 | 2.22 | 63.15 |

Linux amd64 on Btrfs, shared host with varying build and test load.
There was one run per case and a second 256-pack batched run. The
two batched runs at 256 had identical sync and locator counts. Their
wall times and per-call tails varied substantially. File syncs include
one per replacement pack. Linux write counts include filesystem effects
and do not measure device traffic.

At 32 packs the median step took 143 ms and p95 took 778 ms. At 256
packs p95 ranged from 6.62 to 9.20 s across only 28 calls per run.
Choose smaller steps where the exclusive writer lease competes with
foreground work. No step can guarantee a deadline.

On the smaller 512-pack fixture the 256-pack limit reduced locator
bytes from 46,031,872 to 269,718. A one-pack limit still wrote
46,031,872 locator bytes because no calls could share edits. In an
initial comparison elapsed time rose from 5.36 to 6.32 s despite lower
write volume. Two more runs in alternating order measured 8.97 and
12.73 s unbatched against 2.14 and 3.39 s batched. Use the byte and sync
counts to compare work and remeasure latency on the target device.

### End-to-end check on 512 partial packs

For a paired check, use the RC6 `objects/churn.rs` in both the
instrumented baseline and `6ee13d7` with `INDICIS_PACKS=512` and
`INDICIS_STEP=256`. The probe emits one JSON result after verification.
`step_io` covers relocation. `total_io` starts before fixture creation
and ends after reopening and verifying the store. The operating system
fields are null where unavailable.

Both runs verified all 1,224 surviving objects by digest, including
712 moved members. The compactor copied 44,944,000 payload bytes
without decoding records. The store shrank from 114,901,426 to
45,177,266 bytes in both runs. Files occupied 115,564,544 allocated
bytes before compaction and 46,358,528 afterwards, using the Unix
block counts.

| Linux amd64, Btrfs | Unbatched | Batched |
| --- | ---: | ---: |
| Peak process RSS through verification, KiB | 7,088 | 6,988 |
| Step loop read calls, bytes returned (`rchar`) | 207,466,826 | 161,704,672 |
| Step loop `read_bytes` | 52,269,056 | 94,724,096 |
| Step loop `write_bytes` | 313,540,608 | 96,526,336 |
| Whole fixture `rchar` | 485,263,806 | 439,501,653 |
| Whole fixture `read_bytes` | 105,660,416 | 195,420,160 |
| Whole fixture `write_bytes` | 476,622,848 | 282,234,880 |
| Step loop wall time, s | 10.18 | 8.59 |
| Median / maximum step, s | 2.21 / 7.00 | 2.69 / 5.55 |

The batched run returned fewer bytes to the process, but Linux
attributed more storage reads to it. Cache state was uncontrolled.
Each run made only three calls on a shared host, so p95 and p99 both
select the maximum. This pair checks accounting and result parity.
Use larger repeated runs for latency and cache comparisons.

### RC6 opaque field size

A Linux amd64 probe selected nonempty symbol files by CRC32(path) modulo
32 equal to zero in a Linux 7.4 source index. It compressed the same
31,493,271 JSON bytes per file with Snappy (6,896,771 bytes in aggregate)
and split each compressed payload into at most 24,000 bytes per record.
Each fresh v4 store used the raw block codec, eight rows per block,
a 128-row initial leaf target and a 32 MiB budgeted reader. Four runs
alternated the formats in ABBA order. Each reopened store returned all
1,909 chunks, reconstructing all 1,867 original files byte for byte.

| Record field and lookup | Retained file lengths | Import ms, both runs | Read and verify ms, both runs |
| --- | ---: | ---: | ---: |
| Base64 keyword with `LookupStrings` | 9,904,784 | 3,278 / 823 | 304 / 229 |
| Opaque bytes with `LookupBytes` | 7,604,441 | 2,671 / 934 | 189 / 228 |

Opaque fields saved 2,300,343 bytes (23.22% of the Base64 store). These
are regular file lengths after import. The measurement excludes allocated
block rounding, device traffic, update journals and compaction. Timing
varied between runs and does not establish a throughput change.
