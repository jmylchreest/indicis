# Indicis testing candidate

This archive contains a Rust crate, the Go SDK with matching native
modules and the browser library. REVISION identifies the source commit.
Run `sha256sum -c SHA256SUMS` from the extracted directory on Linux to
check the files. Use a copy of your data for compatibility testing.

## Go

From the extracted directory run the following commands.

```sh
cd go
go env GOWORK
CGO_ENABLED=0 go test -tags indicis_local -count=1 ./...
CGO_ENABLED=0 go test -tags indicis_local -run '^$' -bench '^BenchmarkRankedLocality$' -benchtime=50x .
```

GOWORK should resolve to the extracted go.work. It selects the bundled
native modules. With `GOWORK=off` the SDK resolves the published modules
pinned in go.mod. Before disabling the workspace, check that all five
platform pins match the version in `native-release.json`. A candidate
built before publication may still pin an earlier release. The manifest identifies
the native build commit. REVISION identifies the SDK and can include a later pin update.

To test an application, copy the SDK workspace file to a temporary
workspace file in the extracted directory. Set GOWORK to the absolute
path of that copy, then run
`go work use /absolute/path/to/application`. This keeps the application's
own workspace unchanged. Remove the GOWORK override when finished.

The standard native profile uses the default index engines. It omits
optional ranked compression. Check BuildCapabilities before opening
data created with a different build. The Rust default includes ranked
LZ4 and gzip. When the manifest includes a `ranked` map, the archive
provides both profiles for all five targets. Older archives include the
extra build only for Linux amd64. To select it, run the following from the
extracted go directory.

```sh
GOWORK="$(cd .. && pwd)/go-ranked.work" CGO_ENABLED=0 go test -tags indicis_local -count=1 ./...
```

Use compatible codecs for shared files. See the
deployment guide shipped as `docs/go-platforms.md`
for ordinary Go module pins and mixed-generation rollout.

## Rust

Extract the .crate file with tar and use the extracted crate directory
as a Cargo path dependency. Run `cargo test --locked --all-features`
inside that directory to exercise the packaged library.

## What to exercise

Compare filtered top results, permissions, totals and projections
between lazy and budgeted readers. Alternate filters before repeating
a query. Measure first and warm reads separately. Test restart, refresh,
checkpoint recovery and compaction with active snapshots. Record the
revision, platform, capabilities, workspace and cache limits with results.
Check the changelog and docs/embedded.md for options and compatibility.
For concurrent ingestion, use the [reader timing guide](docs/reader-timings.md)
to separate queueing from execution and compare the
[range reuse counters](docs/range-reuse.md) across checkpoint schedules.
