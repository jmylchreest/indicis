# Resident search cancellation

The [Go benchmark](../../go/cancellation_test.go) scans one or 5,000 synthetic symbol rows for `HTTPClient` with diagnostics off. It compares `context.Background()` with a reused live cancellable context. Both use the same release build. The separate cancellation run cancels immediately after the first native check samples a live context. Its timer includes work until the next poll, cancellation handling and return to Go.

| Rows | Background µs/op | Cancellable µs/op | Throughput change | Cancel to return µs |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 16.04 | 16.83 | −4.7% | 4.19 |
| 5,000 | 5,247 | 4,305 | +21.9% | 29.48 |

These are medians of five run means on a shared Linux amd64 Ryzen AI 5 340 host, pinned to one logical CPU. Throughput change uses the ratio of median operation times. Broad scan times ranged from 5.02 to 6.67 ms in the background runs and 3.65 to 5.45 ms with polling. The ranges overlap and load varied during the run. The apparent gain gives no reliable estimate of a speedup or small overhead. These samples do not bound cancellation latency for other queries or stages.

Reproduce from the repository root on Linux, choosing an available CPU.

```sh
./scripts/build-purego
cd go
taskset -c 9 go test . -run '^$' -bench '^BenchmarkResidentCancellation$' -count=5 -benchtime=500ms
```
