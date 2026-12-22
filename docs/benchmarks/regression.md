# Paired release benchmarks

Run `python3 benches/regression.py` from a clean Linux checkout with full
Git history and tags, Rust and Go. Run `python3 -B benches/test_regression.py`
to check the log parser. The workflow runs on main, stable version tags
and manual dispatch. It needs a preceding release with the history and
publication suites (v0.0.8 or later).

The script selects the highest stable root version tag reachable from the
first parent. It extracts that revision into a temporary directory and runs
each tree's locked Rust benchmarks and packaged CGO-disabled Go benchmarks
on the same machine in base/head, head/base, base/head order. The benchmark
executables use the same logical CPU via `taskset`. Other jobs may still
share the physical CPU. Rust reports
Divan medians. Go reports average time per operation and Go allocations,
excluding native allocations. Compare like cases within a language.
Resident cases first introduced after a release have no baseline.

The job summary shows the median of three measurements per revision.
Increases of at least 10% prompt review. They do not fail CI. Check raw
samples and repeat noisy comparisons before attributing a change to code.
The 90-day artifact contains raw logs, a Markdown summary and `results.json`
with both revisions, CPU, toolchains and samples under `target/comparison`.
The workflow separately records forced and conditional [durable maintenance](maintenance.md)
when the current revision supports both policies. In those logs `new` is pinned directory growth in
bytes and `logical` is the size of the edits encoded as JSON.
When workloads change, rename the benchmark to avoid misleading comparisons.

## Go binding measurements across the four changes

Five alternating matched runs per build on a shared Ryzen AI 5 340,
Linux amd64, using the same embedded library as c71a9aa with both the history and purego dispatch optimisations, gave these
median times per operation. Each Go sample targeted 180 ms.

| Workload | c71a9aa | Updated |
| --- | ---: | ---: |
| 1M prefix | 796 µs | 643 µs |
| 1M subsequence | 920 µs | 728 µs |
| 1M single character | 6.92 ms | 5.58 ms |
| Weighted symbol hit | 12.28 µs | 11.68 µs |
| Weighted symbol miss | 6.28 µs | 5.94 µs |

Hit allocations fell from 21 to 14 and miss allocations from 20 to 13.
The small latency differences on resident queries overlap run-to-run
variation. These are end-to-end Go timings including Rust execution.

## Release comparison

On the same machine, the CPU-pinned workflow compared v0.0.8 with the
updated working tree. Go's million-row prefix, subsequence and single
character streams took 581 µs, 700 µs and 5.02 ms respectively, down
from 858 µs, 995 µs and 6.89 ms. Rust's corresponding medians changed
by −1.3%, +0.5% and +1.4%. Three Rust increases above 10% in an earlier
unpinned run did not reproduce with CPU affinity. No shared case crossed
the 10% warning threshold in the pinned run.
