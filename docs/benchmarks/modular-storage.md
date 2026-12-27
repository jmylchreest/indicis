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
