# Indicis native bridge

The Rust engines live in [indicis](../indicis). The synchronous ABI preserves `indicis_batch_v1` and `indicis_resident_v1`. Go uses `indicis_resident_v2`, which writes one status byte on failure before returning zero. Batch and `indicis_call_v1` return status directly. Zero indicates success, 1 invalid input, 2 a stale generation, 3 a resource limit and 4 unavailability. The [ranked and resident entry points](src/lib.rs) accept v1 JSON. [Static and history calls](src/bindings.rs) use a separate tagged request with callbacks for data transfer. Only this crate permits linker export attributes. It contains no unsafe blocks.

The [internal Go transport](../../go/internal/native) selects a compressed library using Go platform filenames. It loads the library once and retains the callback trampolines for the process lifetime. Public Go packages own API adaptation and user callbacks. The browser package requires no native library.

## Updating libraries

Run `./scripts/build-purego` at the repository root on each target, or pass a Rust target triple with a compatible linker configured. Use the same locked source revision for all five files in `go/internal/native/lib`. Include these files in the Go release commit. The platform CI jobs exercise the packaged copies with CGO disabled. Linux and macOS additionally exercise a fresh local build.

| Go target | Rust target |
| --- | --- |
| linux/amd64 | x86_64-unknown-linux-gnu |
| linux/arm64 | aarch64-unknown-linux-gnu |
| darwin/amd64 | x86_64-apple-darwin |
| darwin/arm64 | aarch64-apple-darwin |
| windows/amd64 | x86_64-pc-windows-gnullvm |

For release builds use Linux amd64 with Rust 1.97.1, the Rust standard libraries for all five targets, the official Zig 0.17.1 distribution and LLVM tools on PATH. The [CI job](../../.github/workflows/ci.yml) pins and verifies the Zig archive. Run [the packaging script](../../scripts/package-purego) from the root. It invokes the [Zig linker adapter](../../scripts/zig-link) for each target.

```sh
./scripts/package-purego
./scripts/package-purego --check
```

The first command updates the packaged libraries. The second rebuilds into a separate directory and fails on any missing, extra or different file. A host-only development build can change the packaged bytes. Regenerate with the pinned tools before committing.

Run `(cd go && CGO_ENABLED=0 go test -count=1 ./...)`. See [runtime requirements](../../docs/embedded.md#embedded-rust-with-cgo-disabled) and [benchmark instructions](../../docs/static.md#benchmark-static-indexing).
