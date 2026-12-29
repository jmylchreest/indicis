# One-shot retrieval with IRB5

Upgrade readers before writers. The reader accepts IRB2 through IRB7 and legacy JSON. See [compact columns](embedded.md#compact-ranked-strings) for the optional IRB7 writer. Use `db verify DIR` on a trusted copy, then `db compact DIR HEAD` to rewrite the live generation. Keep the required decoders installed while older generations remain accessible.

## Layout

- Writers sort rewritten rows by descending time, then namespace and ID. New or compacted buckets with at least 512 rows and large rewrites of at least 4,096 rows start with an independent object of up to 64 rows. Subsequent objects target 1 MiB with a ceiling of 4,096 rows. Each has its own content ID and uses the configured storage protection. A newest-first request can skip strictly older objects. Tied timestamps and rare matches can require more reads.
- Each block selects up to 48 exact substring bitmaps. Alongside the original fragment sample, IRB5 samples across up to 4,096 rows and tracks up to 512 four-byte word prefixes. Recurring prefixes get priority. Postings include infix matches anywhere in the word. Missing lists fall back to literal checks.
- Compaction and commits writing at least 1,024 records and at least one eighth of the live count (rounded down) can build a generation catalogue. It requires binary blocks, at most 512 MiB of decoded block data and enough space for one four-byte slot per row in a 64 MiB frequency object. If these checks fail the writer omits this optional summary. Construction rereads the collection and allocates additional memory for text references, maps and bitmaps. A small write discards the catalogue. The next query is exact but may scan many blocks until another bulk write or compaction.
- The catalogue stores total and distinct counts for the empty query and selected fragments. A text ID is its first row ordinal within this generation. When texts repeat, an additional object using the index codec holds four bytes per row before compression. First occurrences store frequencies and subsequent occurrences reference them. Reading frequencies decodes that whole object. All-unique generations omit it. IDs can change at the next commit.
- Manifest fragment keys encode actual bytes. Secure manifests and frequency objects along with the data. FileStore is plaintext. Full verification regenerates the summaries. Fast queries only check objects they read. See [privacy](privacy.md).

## Eligibility

Use Rust `Database::search_all` only when the caller may read every record. CLI `db query` and `db shell` assume this access. For restricted callers use `Database::search` with a predicate. Global counts never answer scoped requests.

The shortcut covers direct primary-text recent order, an empty query or one catalogued literal of up to four bytes, and offset plus limit up to 10,000. Filters, distinct output, projections, syntax and other unsupported options use the ordinary evaluator. For keys only, [db recent](benchmarks/fresh.md) works independently of the catalogue.

[Resident views](resident.md) are optional. They precompute total and distinct cardinalities after authorisation and borrow single-fragment bitmaps. Construction skips interning IDs, samples text repetition before interning, and skips the frequency map when the entire collection has unique texts.

## Compression

See the [codec measurements](benchmarks/codecs.md) for throughput, heap traffic and end-to-end query timings.

New ranked stores use **LZ4**. The standard CLI and library enable both `lz4` and `gzip`. Add `zstd` for Zstandard level 1. Each compressed format includes its own header. LZ4 and Zstandard include a decoded length bounded at 64 MiB. All builds support raw blocks.

| Cargo flags for either package | Available ranked block codecs | New index |
| --- | --- | --- |
| Default | LZ4, gzip, raw | LZ4 |
| `--features zstd` | LZ4, gzip, Zstandard, raw | LZ4 |
| `--no-default-features --features gzip` | gzip, raw | gzip 1 |
| `--no-default-features --features zstd` | Zstandard, raw | Zstandard |
| `--no-default-features --features lz4` | LZ4, raw | LZ4 |
| `--no-default-features` | raw | raw |

For other combinations, the preference order is LZ4, gzip, Zstandard, then raw. Cargo unifies features across dependants. Build just the desired package, for example `cargo build --release -p indicis-cli --no-default-features --features lz4`. The features control ranked database blocks and frequency objects. Snapshot, timeline and Colophon formats retain their existing compression dependencies.

### Per-index configuration

The generation manifest stores the writer preference. A successful import, create, commit or compaction saves the effective setting. A read or failed stale write leaves it unchanged. Rollback and recovery restore the selected generation's preference. Cache settings stay local.

```sh
# Standard build, LZ4 by default
echo '{"version":1,"records":[]}' | indicis db create history
indicis db compression history

# Convert generation 1 to gzip and remember the choice
INDICIS_OPTIONS='{"compression":"gzip"}' indicis db compact history 1
indicis db compression history
# {"codec":"gzip","compression":1}
```

Use `"auto"` or omit compression to inherit the index setting. Explicit values include `"raw"` (0), `"gzip"` (1), gzip levels 1–9, `"lz4"` (10) and `"zstd"` (11). Rust callers can set `Options::compression` with `Options::AUTO`, `Options::LZ4`, `Options::ZSTD` or the numeric levels. `Database::compression()` and `db compression DIR` report the effective next writer, including any override. Use a clean environment to inspect the saved choice.

**Upgrade readers first.** Older manifests without a preference use the build default for new writes. Existing objects stay unchanged until rewritten. Commits can leave mixed codecs. Compact with all required decoders enabled to convert every live block. Keep old decoders available for retained snapshots. Opening an index fails when a declared codec is unavailable. Older blocks without codec metadata are checked when read. Run `db verify DIR` before migrating. Older readers reject manifests carrying the new fields.

## Reproduce

These measurements predate the switch to LZ4. Use a private directory for synthetic data. Set `BASE` to the release executable built at `9711525` and `DATA` to an existing private directory on the same filesystem as the temporary directory. Keep a separate copy of the default release before enabling optional features.

```sh
cargo build --release --locked --workspace
cp target/release/indicis "$DATA/current"
python3 benches/compare.py --binary "$BASE" --rows 1000000 --engines full --runs 7 --save-store "$DATA/old"
INDICIS_OPTIONS='{"compression":1}' python3 benches/compare.py --binary "$DATA/current" --rows 1000000 --engines full --runs 7 --save-store "$DATA/new"
python3 benches/paired.py "$BASE" "$DATA/old/db" "$DATA/current" "$DATA/new/db" --runs 9
INDICIS_OPTIONS='{"compression":1}' python3 benches/writes.py --baseline "$BASE" --binary "$DATA/current" --rows 200000 --runs 3
cargo build --release --locked -p indicis-cli --features lz4,zstd
python3 benches/block_sizes.py "$DATA/old/db" --codecs --runs 7
```

## Measurements

Linux x86-64, one million synthetic rows, newest ten results. The [paired benchmark](../benches/paired.py) alternates builds and checks complete JSON equality for each operation. Times include process startup and JSON for fresh queries. The OS file cache was uncontrolled. The machine was heavily loaded, so interpret the two runs together. Resident first response is a single observation per build and includes opening the view. Resident medians reuse the open process. The [raw results](../benches/results/pages.json) give milliseconds in baseline and IRB5 order for paired operations.

| Operation | IRB4 run 1 | IRB5 run 1 | IRB4 run 2 | IRB5 run 2 |
| --- | ---: | ---: | ---: | ---: |
| query git | 1637.635 | 18.645 | 701.329 | 7.426 |
| query it | 584.676 | 7.382 | 779.551 | 8.880 |
| query row9 | 271.162 | 14.239 | 143.854 | 10.146 |
| query row1234 | 42.888 | 57.538 | 37.326 | 52.032 |
| query canary | 6.707 | 5.424 | 8.831 | 9.619 |
| query absent | 4.997 | 5.749 | 8.506 | 9.386 |
| query git row | 337.139 | 465.786 | 481.211 | 470.012 |
| recent git | 10.126 | 4.704 | 8.113 | 5.170 |
| recent it | 8.290 | 4.124 | 8.407 | 5.445 |
| recent row9 | 8.365 | 3.856 | 8.180 | 4.612 |
| recent row1234 | 23.651 | 30.945 | 30.909 | 43.692 |
| recent canary | 2.893 | 2.974 | 4.107 | 4.157 |
| recent absent | 2.325 | 2.680 | 2.834 | 4.103 |
| recent git row | 5.987 | 3.548 | 8.238 | 3.973 |
| first resident | 1070.843 | 691.527 | 1626.835 | 721.473 |
| resident git | 0.374 | 0.139 | 0.215 | 0.138 |
| resident it | 0.215 | 0.112 | 0.246 | 0.096 |
| resident row9 | 5.163 | 0.546 | 3.659 | 0.456 |
| resident row1234 | 2.918 | 1.192 | 1.830 | 0.801 |
| resident canary | 0.144 | 0.057 | 0.091 | 0.027 |
| resident absent | 0.025 | 0.027 | 0.016 | 0.016 |
| resident git row | 0.212 | 0.481 | 0.204 | 0.195 |

The default executable grew from 3,408,632 to 3,547,432 bytes. The default store went from 11,380,592 to 11,274,671 bytes. Resident RSS after the first response was 64,028 and 62,680 KiB respectively. Peak worker memory increased from 432,964 to 569,348 KiB. These memory samples come from separate full builds. The timing comparison above uses the paired runs.

### Compression after compaction

The same executable with both optional codecs enabled ran seven timed processes per cell after warm-up. Each copy passed the same JSON comparisons. Binary sizes use individually enabled release builds.

| Format | Store bytes | CLI bytes | Query git (ms) | Query row1234 (ms) | Query git row (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| gzip 1 | 11182031 | 3547432 | 12.94 | 182.06 | 1386.78 |
| raw | 58777158 | 3547432 | 11.35 | 115.63 | 1236.75 |
| LZ4 | 16251950 | 3559040 | 11.02 | 112.86 | 1088.99 |
| Zstandard | 9568258 | 4275336 | 13.98 | 132.18 | 1275.26 |

Zstandard gave the smallest store. LZ4 added 11,608 bytes to the default executable and gave the fastest full multi-term scan in this run. High host load makes small latency differences inconclusive. Gzip was the default for this trial.

### Writes

Medians of three interleaved trials on 200,000 rows. The delete targets a single old key. New bytes count immutable data blocks only. Baseline is IRB4 and binary is IRB5.

```text
median import_ms store_bytes delete_ms new_blocks new_block_bytes
baseline 11786.688 2378334 193.734 1 47503
binary 13066.977 2387189 23.587 1 27396
```

Both search trials favoured IRB5 on common short fragments. The longer row1234 query slowed in both fresh modes. Multi-term ranking still scans candidates and showed no consistent benefit. Imports cost about 11% more here. The delete rewrote a smaller block. Repeat under low load and measure incremental summary maintenance before relying on the bulk-build speedups for a continually changing history.
