# One-shot compact query

Both paths build a compact collection from the 100 synthetic pages in
`publicationPages` and query `deploy rollback` for ten cards. The default
plan fuses BM25 with a title/body engine (weights 4/1, k1 2, b 0.3) using RRF.
Typo fallback and passages are enabled. Published writes a Go object map,
opens it with zero retention, queries and closes. OneShot runs the same
publisher and reader in Rust and drops all objects on return.

| Linux amd64, release build | Published | OneShot |
|---|---:|---:|
| Build and query, median ms/op | 21.37 | 19.06 |
| Go bytes allocated/op | 1,704,694 | 275,468 |
| Go allocations/op | 2,335 | 323 |
| Sampled peak Go heap, bytes | 2,200,648 | 1,651,168 |
| Sampled peak native heap, bytes | 2,162,720 | 2,659,296 |

On an AMD Ryzen AI 5 340 with Go 1.27.5, OneShot was faster in 8 of 10
alternating pairs. Each timing is the median of ten 20-operation batches,
one fresh process per batch. The host was also running tests and timing varied under load. The clearest gain was
84% fewer bytes allocated by Go. The native heap grew while it held the
compressed publication for the query. Browser-only passage objects are
discarded after writing. Reuse a prebuilt reader for repeated
queries to avoid rebuilding and compressing the collection each time.

## Reproduce

Start at the repository root with the matching 0.3.2 native module selected
in the Go workspace. Use an absolute `GOWORK` for local overrides. Pick CPUs
available on your machine. The memory probe requires glibc 2.33 or newer.

```sh
root=$PWD
out="$root/target/compact-query"
mkdir -p "$out"
printf '{"Replace":{"%s/go/search/peaks_linux_test.go":"%s/benches/compact-query/peaks_linux_test.go"}}\n' \
    "$root" "$root" > "$out/overlay.json"
cc -shared -fPIC -x c -o "$out/probe.so" - <<'C'
#include <malloc.h>
size_t live_native(void) {
    struct mallinfo2 stats = mallinfo2();
    return stats.uordblks + stats.hblkhd;
}
C
cd go
CGO_ENABLED=0 go test -tags indicis_local -overlay="$out/overlay.json" \
    -c -o "$out/query.test" ./search
"$out/query.test" -test.run '^TestQueryCompact'
for i in $(seq 1 10); do
    modes='Published OneShot'
    if [ "$((i % 2))" = 0 ]; then modes='OneShot Published'; fi
    for mode in $modes; do
        GOMAXPROCS=1 taskset -c 5 "$out/query.test" -test.run '^$' \
            -test.bench "^BenchmarkQueryCompact$/^${mode}$" -test.benchtime=20x -test.benchmem
    done
done
for i in $(seq 1 9); do
    for mode in Published OneShot; do
        INDICIS_QUERY="$mode" INDICIS_HEAP_PROBE="$out/probe.so" GOMAXPROCS=2 \
            taskset -c 3,5 "$out/query.test" -test.run '^TestCompactPeaks$' -test.v
    done
done
```

The peak figures are medians across nine separate processes per path after
loading the library and collecting the Go heap. Each probe samples Go
`HeapAlloc` and the glibc allocator (`uordblks + hblkhd`) on a 100 μs ticker.
These are process-wide heap estimates. Sampling can miss brief peaks and the
two heaps can peak at different times. Neither includes all resident memory.
