# Resident retrieval measurements

Local Linux amd64 run on an AMD Ryzen AI 5 340 with Rust 1.97.1, Zig 0.17.1 and Go 1.27.5. Rust used the Cargo bench profile with Divan's allocation profiler. Go used the embedded release library with CGO disabled. These builds differ, so compare strategies within each language. The host was shared and CPU frequency was uncontrolled.

Both generators produce 5,164 records with the same names, signatures, comments and language values. Each query requests up to 20 hits. The selective term is `GetHTTPClient01234`, the miss is `NoSuchSymbol` and the broad term is `Client`. Name and recent search only the primary text. The weighted profiles search name, signature and comment with weights 4, 2 and 1. Analysed uses `identifier-1` and prepared fields. Automatic planning uses trigrams with a 64 MiB budget. The scan bypasses optional data, which remains allocated for both paths.

Each timed case follows a full result comparison with the scan. Rust checks the serialised response. Go checks all exported result fields. Times below are p50 / p95 in microseconds for 51 samples per cell. The last column in each group enables diagnostics on automatic planning. Recent order has its own rows since it changes ranking. This compares `search_with` and `SearchWith` plans. Ordinary unconfigured `search` and `Search` retain their specialised recent path.

### Rust

| Profile | Query | Scan | Automatic | With diagnostics |
| --- | --- | ---: | ---: | ---: |
| Name | Selective | 547.4 / 665.5 | 10.0 / 10.3 | 9.9 / 10.1 |
| Name | Miss | 352.0 / 437.2 | 6.6 / 7.1 | 6.7 / 6.7 |
| Name | Broad | 761.1 / 1,448.1 | 736.1 / 783.9 | 721.9 / 861.1 |
| Recent | Selective | 425.0 / 431.7 | 9.4 / 9.6 | 9.5 / 9.8 |
| Recent | Miss | 338.7 / 357.6 | 6.8 / 6.9 | 6.7 / 6.7 |
| Recent | Broad | 719.3 / 788.4 | 722.9 / 752.5 | 717.3 / 731.3 |
| Weighted | Selective | 1,226.2 / 1,484.5 | 11.9 / 12.7 | 12.0 / 12.4 |
| Weighted | Miss | 937.9 / 1,045.6 | 7.6 / 8.1 | 7.7 / 8.0 |
| Weighted | Broad | 1,486.1 / 2,766.4 | 1,463.2 / 1,749.7 | 1,470.4 / 1,874.5 |
| Analysed | Selective | 11,326.9 / 12,261.0 | 31.6 / 33.1 | 32.2 / 32.9 |
| Analysed | Miss | 10,830.6 / 12,057.0 | 17.9 / 18.7 | 17.6 / 17.9 |
| Analysed | Broad | 10,948.1 / 12,113.8 | 2,362.0 / 3,929.4 | 1,665.3 / 2,254.5 |

### Go

| Profile | Query | Scan | Automatic | With diagnostics |
| --- | --- | ---: | ---: | ---: |
| Name | Selective | 466.9 / 534.9 | 14.9 / 20.1 | 53.8 / 68.9 |
| Name | Miss | 376.7 / 417.7 | 37.0 / 46.0 | 13.7 / 16.4 |
| Name | Broad | 847.2 / 879.1 | 839.2 / 868.7 | 861.0 / 927.1 |
| Recent | Selective | 477.4 / 585.3 | 15.4 / 63.3 | 53.6 / 76.3 |
| Recent | Miss | 387.6 / 415.1 | 37.5 / 64.2 | 43.0 / 57.4 |
| Recent | Broad | 783.0 / 827.7 | 782.1 / 2,253.4 | 789.9 / 897.0 |
| Weighted | Selective | 1,190.7 / 1,288.3 | 17.3 / 22.1 | 64.8 / 77.9 |
| Weighted | Miss | 980.1 / 1,085.7 | 12.3 / 15.4 | 43.5 / 57.7 |
| Weighted | Broad | 1,369.0 / 1,529.1 | 1,399.6 / 1,910.0 | 1,439.0 / 2,863.4 |
| Analysed | Selective | 10,437.0 / 11,720.6 | 38.6 / 73.5 | 40.3 / 59.0 |
| Analysed | Miss | 10,903.8 / 12,393.9 | 22.2 / 25.2 | 44.4 / 49.1 |
| Analysed | Broad | 11,806.3 / 14,091.3 | 1,653.3 / 4,039.6 | 1,583.8 / 2,378.0 |

On the selective query the planner visited 15 of 5,164 rows (0.29%). The miss visited zero. The broad query visited every row. For broad searches the additional posting work can outweigh the savings. The derived data charges were 496,496 bytes for name and recent, 1,873,520 bytes for weighted and 7,774,448 bytes for analysed (about 1,506 bytes per row). These exclude the base collection.

## Allocation profile

Divan reported the following allocation counts per weighted literal query over 21 iterations. The narrow scan miss used 468 bytes total. During development the same miss allocated 5,170 times before moving temporary field descriptors onto the stack. Wider profiles with more than three configured fields still allocate a temporary vector. Neither path rebuilds full records during search.

| Query | Scan | Trigram |
| --- | ---: | ---: |
| Selective | 11 | 22 |
| Miss | 6 | 17 |
| Broad | 60 | 71 |

The complete paired runs peaked at 21,524 KiB RSS in Rust and 80,908 KiB in Go, including setup, multiple profiles, the benchmark harness and the loaded library in Go. These are process peaks. They cannot be attributed to a single index.

## Load and transport

The same 5,164 rows were loaded and closed 21 times per encoding. Means include the first native call. Callback copy measures the explicit copies across the ABI. It excludes allocation, clearing and any copies internal to the encoders. Marshal includes frame assembly. Phases omit overhead such as destruction and do not sum to wall time.

| Encoding | Total ms | Wire MB/s | Marshal ms | Copy ms | Rust decode ms | Build ms | Peak RSS KiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Chunked JSON | 15.92 | 64.50 | 6.69 | 0.029 | 3.03 | 4.27 | 50,692 |
| Binary v1 | 16.64 | 68.84 | 7.13 | 0.047 | 2.98 | 4.44 | 46,376 |

Binary v1 transferred more bytes for these sparse records, which explains the higher wire throughput despite the longer load. Keep JSON as the default. Enabling analysis and trigrams on an already open collection took another 22.20 ms on average over 11 builds.

After each load format, 51 instrumented queries requested the top 20 matches for `service001`. Both formats use the same JSON search transport. The mean total includes scoring.

| Load format | Total µs | Go marshal µs | Callback copy µs | Rust encode µs | Go decode µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chunked JSON | 105.23 | 1.14 | 0.75 | 3.03 | 14.89 |
| Binary v1 | 109.03 | 1.11 | 0.66 | 3.10 | 15.04 |

## Existing Go API

`BenchmarkResidentSymbols` exercised the original `Search` call without any optional indexes. These are means in milliseconds over ten iterations using the packaged 0.0.8 library and the local build in separate runs. The short runs are directional and should be repeated on a dedicated machine before setting thresholds.

| Query | 0.0.8 | Local |
| --- | ---: | ---: |
| Weighted selective | 10.13 | 1.26 |
| Weighted miss | 6.21 | 1.47 |
| Analysed selective | 16.13 | 10.74 |
| Analysed miss | 14.49 | 11.85 |

## Reproduction

```sh
cargo bench --locked -p indicis --bench resident
INDICIS_RESIDENT_REPORT=1 cargo bench --locked -p indicis --bench resident
cd go
export CGO_ENABLED=0
go test -run '^$' -bench '^BenchmarkResidentSymbols$' -benchtime=10x -benchmem .
go test -run '^$' -bench '^BenchmarkResidentPlans$' -benchtime=51x -benchmem .
go test -run '^$' -bench '^BenchmarkResidentLoad$' -benchtime=21x -benchmem .
go test -run '^$' -bench '^BenchmarkResidentResponse$' -benchtime=51x -benchmem .
go test -run '^$' -bench '^BenchmarkResidentPrepare$' -benchtime=11x -benchmem .
```

The Rust report columns are profile, term, mode, p50 ns, p95 ns, rows visited and charged bytes. For peak RSS, compile with `cargo bench --no-run` and `go test -c`, then measure each executable directly using Linux `wait4`. Run each load subbenchmark in a separate process. Go's allocation counters exclude the Rust heap. This synthetic workload does not measure downstream application hydration, authorisation changes or judged relevance.
