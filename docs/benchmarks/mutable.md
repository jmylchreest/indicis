# Mutable collection measurements

[BenchmarkDatabaseUpdates](../../go/database_test.go) edits the timestamps of one or 100 definitions across 10,000 synthetic files with one symbol each. Each case uses a separate Linux amd64 process on an AMD Ryzen AI 5 340. Times average five synchronous calls using the local release library. Bytes count the last JSON request, including the operation envelope. Chunk counts refer to the last update. Peak RSS is the whole process high-water mark from Linux wait4, including setup, the Go fixture, temporary allocations and overlapping old and new views. It does not isolate the incremental memory of the replacement.

| Mode | Files changed | ms/edit batch | Request bytes | Chunks reused | Peak KiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Host | 1 | 15.75 | 306 | 1 | 88,268 |
| Host | 100 | 16.23 | 21,186 | 1 | 86,892 |
| Durable | 1 | 7.30 | 305 | 31 | 67,644 |
| Durable | 100 | 109.42 | 21,185 | 4 | 86,556 |
| Clean host rebuild | 1 | 63.21 | 2,038,973 | 0 | 141,660 |
| Clean host rebuild | 100 | 56.97 | 2,039,864 | 0 | 167,020 |

Host edits reuse unaffected full chunks and repack changed and partial chunks. Global counts still require a pass over the collection. Durable writes rewrite affected buckets and sync storage. The 100-file durable batch cost more time than rebuilding a disposable view on this filesystem. Rebuilds include querying stats and closing the previous handle. These short shared-machine runs are indicative and depend on edit distribution and storage.

From the project root, run `./scripts/build-purego`. In the Go module run `go test . -run '^$' -bench '^BenchmarkDatabaseUpdates$' -benchtime=5x`. For separate RSS readings compile once with `go test -c` and run the test executable under a process memory monitor for each case with e.g. `-test.run='^$' -test.bench='^BenchmarkDatabaseUpdates$/^host$/^100$' -test.benchtime=5x`.

A local AIDE codeindex test with a disposable Bolt store indexed synthetic Go files. After initial indexing, save, rename, removing every definition, deleting the empty file and switching branches, a host update matched a fresh search rebuilt from Bolt, including all returned IDs. The six snapshots contained 3, 2, 2, 1, 1 and 2 definitions respectively.
