# Embedded Go platform support

The Go module imports one compressed native library per supported target from
the external [`github.com/jmylchreest/indicis-go`](https://github.com/jmylchreest/indicis-go)
repository (default modules tagged `lib/<platform>/v<X.Y.Z>`).
`native-release.json` pins the engine revision, native module version and
per-platform SHA-256 digests. Consumers can build with `CGO_ENABLED=0` and no
Rust toolchain.

For local development against an unpublished Rust build, point `INDICIS_LIB_DIR`
at a scratch directory, build with `./scripts/build-purego`, and create a
gitignored `go/go.work` referencing the local platform module.

The release job verifies each selected profile and `scripts/package-purego --check`
compares a fresh build against `native-release.json`.

| GOOS | GOARCH | CI links Go consumer tests | Release gate runs native queries with CGO disabled |
| --- | --- | --- | --- |
| linux (glibc) | amd64 | Yes | Yes |
| linux (glibc) | arm64 | Yes | Yes |
| darwin | amd64 | Yes | No |
| darwin | arm64 | Yes | No |
| windows | amd64 | Yes | Yes |
| windows | arm64 | Yes | No DLL shipped, host fallback only |

The release job checks both macOS architectures by inspecting their native
exports. The separate macOS CI job is best effort. Exercise the packaged
libraries on your target Mac before deploying.

The release linker and native execution jobs cover Windows amd64 only.
Windows arm64 builds omit the native bridge. CI exercises the same fallback
on Linux with `-tags indicis_no_native` and separately tests a denied
executable mapping with the native bridge enabled.

## Choose ranked codecs in a Go application

The default dependency graph uses the minimal native modules. A release
with a `ranked` map in `native-release.json` also publishes
`github.com/jmylchreest/indicis-go/ranked/<platform>` at the same version.
Each entry is the SHA-256 of that platform's compressed native library.
RC6 has no published ranked modules. Check the release manifest before
selecting a version. Native library compression in transit is independent
of record compression.

Pin the SDK normally. In the application's main module, set `version` to
the exact **native** version in the matching manifest, including the
leading `v`. The following commands select the ranked profile on all
supported targets. Go resolves each replacement through the normal
module proxy and checksum database. No local paths, build tags, workspace
or compiler for Rust are needed.

```sh
export GOWORK=off CGO_ENABLED=0
origin=github.com/jmylchreest/indicis-go
for p in darwin_amd64 darwin_arm64 linux_amd64 linux_arm64 windows_amd64; do
    go mod edit "-replace=$origin/lib/$p@${version:?}=$origin/ranked/$p@$version"
done
go mod tidy
go mod verify
go build -o app .
go version -m app
```

Commit the resulting `go.mod` and `go.sum`. Go ignores replacements in
dependencies, so an application that imports a library using Indicis must
make its own selection. Only the selected profile for the target is linked.
After an SDK upgrade, update the replacements too. If Go selects a newer
minimal module, an old version-specific replacement no longer applies.
Check both capabilities at startup before accepting traffic.

```go
caps, err := indicis.BuildCapabilities()
if err != nil {
    return err
}
if !slices.Contains(caps, "lz4") || !slices.Contains(caps, "gzip") {
    return errors.New("this store requires the ranked native modules")
}
```

### Write policy and reader rollout

* Upgrade every reader, writer, replica and recovery tool first.
  `BuildCapabilities` lists the compiled codecs. A minimal reader returns
  `indicis.ErrUnavailable` for unsupported compressed data. Treat that
  as a compatibility failure and leave the store intact.
* Use `client.CreateWriterWithCodec(ctx, dir, indicis.CodecRaw)` to keep
  new stores readable by minimal readers during rollout. The other explicit
  choices are `CodecLZ4` and `CodecGzip` (gzip level one). Ordinary creation
  follows the build default, raw for minimal and LZ4 for ranked. Opening
  an existing store follows its recorded preference.
* Switch future writes with `indicis.OpenWriterWithCodec(ctx, dir, codec)`.
  This sets a handle-local override. A successful write records the preference
  for later opens. Untouched blocks can keep their former codec. A raw
  preference alone does not make a mixed store compatible with minimal
  readers. In Rust, select the same codec with `Options.compression`.
* For a conversion, use a reader supporting every stored codec, set the
  target policy and force compaction with budgets covering all live buckets
  and their rewritten bytes in one pass. Repeating a small forced job can
  select the same buckets again. If the full pass would exceed your budget,
  rebuild into a separate store. Rebuild dependent postings and verify the
  complete snapshot with the intended reader.
  Keep a verified copy of the previous generation until verification and
  reader cutover finish. To roll back, use a compatible tool to republish
  that retained generation or restore its copy. Keep readers for all retained
  generations until their leases expire.

See the [Go codec measurements](benchmarks/go-ranked-codecs.md) for the
size and latency tradeoff on a synthetic code-search workload.

## Runtime requirements

- Linux needs a compatible glibc loader. The packaged libraries target
  glibc 2.17. For musl or systems without the loader, build with
  `-tags indicis_no_native` to omit this module's purego dependency and
  library. A missing executable interpreter can prevent the process from
  starting before any Go probe can run.
- On Linux and macOS, set `TMPDIR` to a writable filesystem permitting
  executable mappings. The loader writes a private file in a fresh private
  directory, opens it by absolute path and unlinks it. A `noexec` mount
  can prevent loading even when the write succeeds.
- Windows needs a writable, user-private `%LocalAppData%\indicis` cache
  where policy permits loading DLLs. Windows locks loaded files. The loader
  reuses a DLL named by its SHA-256 digest and checks its bytes before
  loading. A mismatched file causes an error. Keep other users from writing
  to this directory.

## Choose a fallback before opening a collection

`indicis.NativeAvailable()` loads the runtime and resolves the ABI without
sending any records. The first load result is cached for the process lifetime.
Restart after fixing a failed load. Check availability separately from query
errors because `ErrUnavailable` can also signal missing data.

```go
func search(ctx context.Context, rows []indicis.Record, q indicis.Query,
    existing func(context.Context, []indicis.Record, indicis.Query) ([]indicis.Result, error),
) ([]indicis.Result, error) {
    if err := indicis.NativeAvailable(); err != nil {
        if errors.Is(err, indicis.ErrUnavailable) {
            return existing(ctx, rows, q)
        }
        return nil, err
    }
    return indicis.NativeClient{}.Search(ctx, rows, q)
}
```

Pass the same authorised records and query to either implementation. The host
chooses the fallback. Indicis never switches engines automatically.

## Native release verification

Tag and manual crate publication both depend on the reusable verification
workflow checked out at the resolved release commit. All five module pins
must match the platform set and version in native-release.json. Their
actual lib.gz files and the fresh builds for both profiles must match
the recorded digests. Linux amd64 and arm64 and Windows amd64 run the feature suite
with GOWORK off. A failed job blocks both publication paths. Keep the
development pins separate from local test builds.

When preparing a manifest, the release builder uses LLVM to check the
four exported ABI symbols on each target. Put `llvm-nm`, `llvm-objdump` and
`llvm-readobj` on the builder's PATH. Consumers only need the Go toolchain.

Before publishing native modules, run the native library workflow in
dry-run mode on the candidate branch. It stages both sets of five modules
in an isolated file proxy and runs the SDK with GOWORK off on Linux amd64,
Linux arm64 and Windows amd64. It checks the platform manifests and archive
hashes. An external Go consumer checks module identity, capabilities and
raw, LZ4 and gzip reads. The minimal reader must reject incompatible data
without changing the files. The publish job requires all three runtime jobs
and pushes the native branch and ten tags atomically.

After a successful dry run, publish from the same revision. Set
`manifest_sha256` to the SHA-256 of the dry run's native-release.json
printed by the build job. An absent or different digest stops the job
before it can use the deploy key. This checks the version, engine
revision, toolchain and all ten archive hashes together. Use the
published run's native-release.json and the matching public module versions
to update the SDK. Run the verification workflow on that new commit.
Keep the module source revision in the manifest. A later commit that pins
the modules must still reproduce their exact bytes.

The destination deploy key uses a temporary known_hosts file populated
by scripts/github-known-hosts. To rotate the key, independently check
GitHub's [published SSH keys](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/githubs-ssh-key-fingerprints),
review the Ed25519 key and fingerprint together, update the script and
run python3 scripts/test-native-verification.py before merging. Never
bootstrap trust from the network connection being authenticated.

## Automated stable releases

Merge a version change on main with a new dated changelog section matching the stable workspace version. For example, workspace version `1.2.3` needs a heading of the form `## [1.2.3] - YYYY-MM-DD`. Put changes under level-three headings. The coordinator ignores ordinary merges and existing entries. Keep main stable until publication completes.

1. The coordinator waits for CI and both benchmark runs on the merged source. It dispatches a native dry run, verifies its manifest and requires the same checksum on the publishing build. Each build tests the staged libraries on Linux amd64, Linux arm64 and Windows amd64.
2. Both profiles for all five targets publish atomically to indicis-go. The coordinator checks the tags, hashes and engine revision, updates the SDK and examples, and opens a pin PR. Separate dispatches test the generated head, including a rebuild against the published libraries. The coordinator only merges its exact generated tree. It never approves reviews or overrides branch protections.
3. The pin merge receives a fresh CI and benchmark run. The coordinator pushes the root, Go SDK and embedded asset tags atomically. It explicitly dispatches the crates.io workflow with the verified CI run ID. After checking the public crate and installing both Go modules in a clean consumer it publishes the GitHub Release.

The repository must permit Actions to create PRs. Only the release job receives write access for dispatch, the generated PR, tags and release. Native credentials remain in the native publishing workflow and crates.io credentials remain in the trusted publisher. GitHub can hold PR-triggered checks created by the Actions token for approval. The coordinator dispatches its required checks independently.

If interrupted, inspect the failed job and resolve the cause. Resume **Coordinate stable release** from main with the same version including its leading v. Resume only on the original source or its generated pin merge. A complete matching set of native tags is reused. Partial or conflicting tags, an unexpected pin diff or an unrelated main commit stop the run. Never move a published tag. An unrelated engine change after native publication requires a new version. Existing manual workflows remain available for pre-releases.
