# Durable read qualification

Run the release probe on a target directory with enough free space for two copies of the collection, the locator and sorting scratch. Each run creates private temporary stores, imports 16,384 records, publishes a pack and compares positioned file reads with a byte-range provider. The second argument adds a delay in microseconds per provider fetch. It does not affect the file backend. Replace the directory with a mount on the device you want to measure.

```sh
cargo run --locked --release -p indicis --example storage_probe -- "$PWD/target" 0
cargo run --locked --release -p indicis --example storage_probe -- "$PWD/target" 1000
```

Each 64 KiB layout runs point, 32-key scatter and 128-key file queries. The test reports the first request, median of five repeated requests, host fetches including open, cache hits, encoded and decoded bytes, locator reads, grouped blocks, rows examined, import time and locator build time. Filesystem caches are warm. The range provider is in memory. Its imposed latency excludes bandwidth limits, TLS, connection pooling and billing overhead. The Go local suite also exercises a loopback HTTP server responding to byte-range requests.

The stable Linux, Windows and macOS CI jobs run the delayed probe. Compare calls and bytes before elapsed time across different runners. Track the machine, filesystem, device, cache budget and workload before interpreting changes. Run the packed and secondary integration suites for corruption handling, ordered results, projection changes, access filtering, cancellation and cache limits.

## 0.3.3 development comparison

A separate local Linux x86-64 replay used an encrypted Btrfs volume, release builds and 65,536 records with 384 pseudo-random letters each. Both builds used the same 0.3.2 packs, so the comparison isolates reader changes. Keys were selected from one namespace with one ID per row. For scatter, the stride was 1,931. For a file, every 128th ID shared a path. Each projected line number was checked in input order.

The run order was 0.3.2, candidate, candidate, 0.3.2, pinned to CPU 5. Each run rotated three policies over nine trials per layout and query. Each trial opened a new reader, after requesting eviction on that pack only and verifying zero resident pack pages with Linux mincore. The locator and device caches may be warm. Each reader performed the query twice. The table reports median second-query times across 18 trials per build. Open, table preload and locator attachment are excluded. Each locator is 1.75 MiB. Each pack has a separate 1 MiB table allowance.

| Workload | Retention and layout | 0.3.2 ms | Candidate ms | 0.3.2 pack calls | Candidate pack calls |
|---|---|---:|---:|---:|---:|
| 32 scattered | Locator and 1 MiB | 5.384 | 0.466 | 43 | 2 |
| 512 file | Locator and 1 MiB | 31.448 | 4.140 | 422 | 20 |
| 512 file | Clustered, locator and 1 MiB | 6.641 | 4.591 | 60 | 29 |
| 512 file | Lazy, locator | 31.055 | 30.924 | 456 | 275 |
| 512 file | Lazy, no locator | 60.641 | 63.740 | 940 | 192 |

Pack calls exclude the separate locator reads. Fewer calls do not guarantee lower latency. The lazy file scan without a locator was about 5% slower in this sample. The first clustered file query with a locator and 1 MiB took 28.26 ms against 26.41 ms, while the unclustered version took 37.01 ms against 38.11 ms. Host load varied. These observations do not support automatically enabling a locator, cluster policy or read-ahead for every workload.

In the smaller portable probe with 1 ms simulated host delay, the clustered file query had warm medians of 109.1 ms without a locator, 100.8 ms with a locator and 20.0 ms with a locator plus 256 KiB retention. Compare real provider traces and measure writes before applying recommendations to a live deployment. See [planning packed lookups](../../docs/embedded.md#planning-packed-lookups).
