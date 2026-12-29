# Ranked codecs in a Go consumer

[Issue #236](https://github.com/jmylchreest/indicis/issues/236) asks how a
Go consumer can choose compressed ranked blocks. The
[deployment guide](../go-platforms.md#choose-ranked-codecs-in-a-go-application)
describes the module selection and the separate write policy.

## Linux amd64 qualification

These measurements use a development snapshot based on `8b62215` with the
new Go writer options and the ranked column changes, leaving compact
columns off. The build used Rust 1.97.1, Zig 0.17.1 and Go 1.27.5 with
`CGO_ENABLED=0`. A private Go file proxy supplied the SDK and Linux
modules. The benchmark ran outside the checkout with `GOWORK=off`.

| Profile | Native lib.gz bytes | External consumer bytes |
| --- | ---: | ---: |
| Minimal | 3,219,652 | 8,076,415 |
| Ranked | 3,228,665 | 8,084,615 |

Both consumer binaries ran the [same programme](../../scripts/qualification/codec/main.go).
The programme checked the selected module path, version and capabilities.
It opened raw data with both readers. The minimal reader rejected LZ4 and
gzip with `ErrUnavailable` and left the files byte-identical. It could
read a store after forced compaction converted live LZ4 blocks to raw.
The Rust CLI verified the generated snapshots. These results apply to
the staged Linux builds only.

## Same records under three write policies

The [benchmark](../../scripts/qualification/codec-bench/main.go) commits
40,000 synthetic symbols with fixed-width IDs, repeated paths, two empty
fields and distinct signatures. It uses the ranked profile and IRB5 for
all three policies, with a 64 MiB reader cache and an 8 MiB workspace.
All queries found 80 matches for `schedule`. The complete serialised
top-20 result had the same SHA-256 across all runs and codecs.

| Write policy | Block bytes | Ingest CPU (s) | Write peak RSS (KiB) | Read peak RSS (KiB) | Fresh p95 (ms) | Warm p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Raw | 8,299,554 | 0.646 | 161,260 | 53,920 | 21.80 | 3.80 |
| LZ4 | 1,697,813 | 0.711 | 160,816 | 49,600 | 16.35 | 3.36 |
| gzip level 1 | 1,302,178 | 0.663 | 153,348 | 49,568 | 32.63 | 3.80 |

Block bytes sum the logical lengths of primary `block-*` files. LZ4
saved 79.5% and gzip saved 84.3% relative to raw on this repetitive
sample. This excludes manifests, postings, filesystem allocation and
physical I/O. The sample is much smaller than the Linux kernel replay.

The table shows medians of five runs in rotating codec order. Each run
used separate write and read processes. Linux `wait4` reported peak RSS
and user plus system CPU, including process startup, library loading and
row generation. Each read run opened 20 readers. Fresh measures open
plus first query, warm measures a repeat on the same reader. The OS page
cache stayed populated. The 19th ordered observation is the per-run p95.
Other builds ran on the host. Fresh-reader p95 ranged from 15.75 to
35.72 ms for raw, 12.48 to 43.77 ms for LZ4 and 16.97 to 60.41 ms for
gzip. Use the space measurements to shortlist codecs and repeat the
latency test on the deployment hardware.

To reproduce, copy the benchmark programme into an application module
with the [ranked pins](../go-platforms.md#choose-ranked-codecs-in-a-go-application).
Run in a fresh directory each time and record each process's resource usage.

```sh
GOWORK=off CGO_ENABLED=0 go build -mod=readonly -o codec-bench main.go
for codec in raw lz4 gzip; do
    ./codec-bench "$codec" "$codec" write
done
for codec in raw lz4 gzip; do
    ./codec-bench "$codec" "$codec" read
done
```

## Compact columns with each codec

A separate run compared the same 40,000 rows with the compact write
policy off and on in a local workspace. The Linux amd64 ranked build
used Rust 1.97.1 and Zig 0.17.1. Five pairs per codec alternated which
format ran first and rotated the codecs. These runs shared the host with
other builds. Compare the two entries in each cell within this series.
The timings varied considerably across runs.

| Codec | Block bytes, default / compact | Ingest CPU s | Peak write RSS KiB | Peak read RSS KiB | Fresh p95 ms | Warm p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Raw | 8,299,554 / 4,621,623 | 0.644 / 0.684 | 157,144 / 157,708 | 50,356 / 45,992 | 16.86 / 14.82 | 2.77 / 4.40 |
| LZ4 | 1,697,813 / 921,589 | 0.987 / 0.966 | 160,660 / 154,568 | 53,432 / 44,968 | 35.18 / 16.36 | 8.47 / 3.48 |
| gzip | 1,302,178 / 634,465 | 1.001 / 0.799 | 159,412 / 157,452 | 49,464 / 49,080 | 57.52 / 30.28 | 11.17 / 5.03 |

All 30 runs returned the same hit count and identical serialised results.
Compact columns reduced the primary bytes by a further 45.7% with LZ4
and 51.3% with gzip. Raw warm latency increased in this sample. See the
[shuffled and unique column tests](../ranked-columns-bench.md) for cases
where the effect differed.

To repeat, use a fresh directory for each run and set
`INDICIS_COMPACT_COLUMNS=1` for the benchmark's write process. The switch
belongs to this benchmark. Applications opt in through
`ConfigureCompactColumns` before creating the writer.
