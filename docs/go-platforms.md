# Embedded Go platform support

The Go module embeds one compressed library on each supported target.
Consumers can build with `CGO_ENABLED=0`. The release job verifies the five
assets and `scripts/package-purego --check` compares a fresh build against
the packaged bytes.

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
