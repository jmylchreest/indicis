# Streamed static publication qualification

Run from the repository root. Each invocation uses a fresh process and a temporary directory under the configured system temporary directory. Set `TMPDIR` to a private directory on the filesystem being measured.

```sh
INDICIS_STREAM_VERIFY_LIMIT=1 cargo bench --locked -p indicis --no-default-features --features static --bench streamed_static
cargo bench --locked -p indicis --no-default-features --features static --bench streamed_static
INDICIS_STREAM_DOCS=24000 cargo bench --locked -p indicis --no-default-features --features static --bench streamed_static
```

The first command verifies that compact v3 returns `Error::Limit` before emitting any objects. Its 64 MiB source budget charges title, body, URL and ID bytes plus 128 bytes per document. The 12,000-document corpus costs 86,328,000 bytes at this stage. Its 10,380,000 body tokens also exceed the later 4,000,000-token limit per projection.

The other commands stream v5 documents in reverse ID order to a filesystem sink. Each repeats one paragraph 96 times and has a unique title, heading and final body term. Two field engines share title, custom heading and body postings. One uses best-field scoring and the other BM25F. A third engine indexes title and body together. Trigrams are enabled and passage export is disabled.

## 0.3.2 sample

One run per size on Linux x86-64, AMD Ryzen AI 5 340, Btrfs, Rust 1.101.0. All sizes below are bytes.

| Documents | Publish ms | Peak RSS | Sampled peak scratch | Emitted | Distinct objects |
|---:|---:|---:|---:|---:|---:|
| 12,000 | 3,660 | 26,267,648 | 24,014,331 | 24,929,264 | 12,075 |
| 24,000 | 6,090 | 28,786,688 | 44,468,408 | 49,907,167 | 24,142 |

Publication includes input generation and file writes. Peak RSS is process `VmHWM` through publication. The benchmark samples open scratch file lengths via `/proc/self/fd` every 2 ms to include anonymous runs. Sampling can miss brief peaks. Both metrics may be unavailable without Linux procfs. Emitted bytes count every sink call. Stored bytes count each path once and matched emitted bytes in these runs.

| Documents | Heading via RRF, requests / bytes | Body via weighted sum, requests / bytes |
|---:|---:|---:|
| 12,000 | 9 / 155,528 | 10 / 178,142 |
| 24,000 | 9 / 197,319 | 10 / 206,909 |

Each query opens a fresh reader, searches without typo fallback and checks the sole result against the last document ID. Counts include the manifest and full object lengths. The operating system may cache reads. These selective queries and repetitive bodies measure one workload. Larger vocabularies and common terms can increase scratch use and read costs.
