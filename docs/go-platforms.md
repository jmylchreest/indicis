# Embedded Go platform support

The Go module imports one compressed native library per supported target from
the external [`github.com/jmylchreest/indicis-go`](https://github.com/jmylchreest/indicis-go)
repository (one Go module per platform, tagged `lib/<platform>/v<X.Y.Z>`).
`native-release.json` pins the engine revision, native module version and
per-platform SHA-256 digests. Consumers can build with `CGO_ENABLED=0` and no
Rust toolchain.

For local development against an unpublished Rust build, point `INDICIS_LIB_DIR`
at a scratch directory, build with `./scripts/build-purego`, and create a
gitignored `go/go.work` referencing the local platform module.

The release job verifies the five assets and `scripts/package-purego --check`
compares a fresh build against `native-release.json`.

| GOOS | GOARCH | CI links Go consumer tests | CI runs native queries with CGO disabled |
| --- | --- | --- | --- |
| linux (glibc) | amd64 | Yes | Yes |
| linux (glibc) | arm64 | Yes | Yes |
| darwin | amd64 | Yes | Yes |
| darwin | arm64 | Yes | Yes |
| windows | amd64 | Yes | Yes |
| windows | arm64 | Yes | No DLL shipped, host fallback only |

The release linker and native execution jobs cover Windows amd64 only.
Windows arm64 builds omit the native bridge. CI exercises the same fallback
on Linux with `-tags indicis_no_native` and separately tests a denied
executable mapping with the native bridge enabled.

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
actual lib.gz files and the five fresh builds must match the recorded
digests. Linux amd64 and arm64 and Windows amd64 run the feature suite
with GOWORK off. A failed job blocks both publication paths. Keep the
development pins separate from local test builds.

Before publishing native modules, run the native library workflow in
dry-run mode on the candidate branch. It stages the five versioned modules
in an isolated file proxy and runs the SDK with GOWORK off on Linux amd64,
Linux arm64 and Windows amd64. It checks the embedded platform manifests
and archive hashes. The publish job requires all three runtime jobs and
pushes the native branch and five tags atomically.

After a successful dry run, publish from the same revision. Set
`manifest_sha256` to the SHA-256 of the dry run's native-release.json
printed by the build job. An absent or different digest stops the job
before it can use the deploy key. This checks the version, engine
revision, toolchain and all five archive hashes together. Use the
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
