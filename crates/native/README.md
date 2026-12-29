# Indicis native bridge

The Rust engines live in [indicis](../indicis). The synchronous ABI preserves `indicis_batch_v1` and `indicis_resident_v1`. Go uses `indicis_resident_v2`, which writes one status byte on failure before returning zero. Batch and `indicis_call_v1` return status directly. Zero indicates success, 1 invalid input, 2 a stale generation, 3 a resource limit and 4 unavailability. The [ranked and resident entry points](src/lib.rs) accept v1 JSON. [Static and history calls](src/bindings.rs) use a separate tagged request with callbacks for data transfer. Only this crate permits linker export attributes. It contains no unsafe blocks.

The [internal Go transport](../../go/internal/native) selects a compressed library using Go platform filenames. It loads the library once and retains the callback trampolines for the process lifetime. Public Go packages own API adaptation and user callbacks. The [Go asset module](../../embed/go) requires no native library.

## Updating libraries

The Go SDK selects five platform modules published separately in
`jmylchreest/indicis-go`. For local changes run `scripts/build-purego`
with INDICIS_LIB_DIR set to a build directory and use a Go workspace
to select that archive, as in the [CI job](../../.github/workflows/ci.yml).
For an unpublished test bundle use `scripts/package-candidate` and the
[testing instructions](../../docs/candidate.md).

| Go target | Rust target |
| --- | --- |
| linux/amd64 | x86_64-unknown-linux-gnu |
| linux/arm64 | aarch64-unknown-linux-gnu |
| darwin/amd64 | x86_64-apple-darwin |
| darwin/arm64 | aarch64-apple-darwin |
| windows/amd64 | x86_64-pc-windows-gnullvm |

For release builds use Linux amd64 with Rust 1.97.1, the Rust standard libraries for all five targets, the official Zig 0.17.1 distribution and LLVM tools on PATH. The [native workflow](../../.github/workflows/publish-native-libs.yml)
can build the five targets in dry-run mode. It creates the candidate
manifest. After publishing the native modules, update native-release.json
and the Go requirements and checksums. Verify the matching source revision
with `scripts/package-purego --check` before tagging the SDK. The
[verification workflow](../../.github/workflows/verify-native.yml)
also compares the downloaded module bytes.

## Resident frames

`indicis_call_v1` accepts `op=ranked` with actions `capabilities`, `configure`, `explain`, `search` and `load`. Existing batch and resident symbols keep their wire formats. Load supplies the row count, optional weights and a binary flag. Rust requests decimal frame numbers from zero through the synchronous size and fill callbacks. All integers are little endian.

| Component | Encoding |
| --- | --- |
| Header | Four bytes `IRJ1` or `IRB1`, u32 sequence, u32 payload byte length |
| JSON payload | One nonempty array of complete v1 records |
| Binary payload | One or more rows, each with namespace, ID and text as u32 byte length plus UTF-8, i64 time and a u32-length JSON attribute block |
| Attribute block | Empty for simple rows. Otherwise a v1 record with empty primary strings and omitted time. The binary primary fields take precedence. |
| Publication | After exactly the declared row count and a successful build, Rust requests `publish` and requires the six bytes `commit` |

Frames cannot split rows. The maximum is 16 MiB including the header, 512 MiB for all frames of a load. No pointer crosses a callback lifetime. Go clears the completed transfer buffer and Rust zeroises its frame after decoding. Decoded records remain owned by Rust until failure or closure. Publication failure discards the staged view. Both languages exercise the [same frame vectors](../../go/internal/native/testdata/resident-frames.json).

The opt-in ranked action `stream` takes optional weights, a private
`scratch` directory and an optional destination `path`. Without a path
it returns load statistics and a resident ID. With a path it returns
the committed v4 generation. Rust pulls IRJ1 frames under decimal keys
`window/slot` starting at `0/0`. After `0/31` the next key is `1/0`.
Each window is at most 512 MiB. Sequence numbers continue across
windows, from zero to at most u32::MAX minus one. A frame holds at most
65,536 records. Return the literal bytes `commit` in place of the next
frame only on clean end of input. Errors abort staging. Event 7 polls
cancellation. No partial handle or resume token survives the call.

The ranked action `stream_ranges` uses the same frames and callback protocol. It requires a destination path and an initial `leaf_rows` target from 1 to 4096. A separate action lets older libraries reject unsupported tuning.

Use a dedicated release toolchain with the same installed components as the verification job. Installing Rust sources can change embedded standard library paths and consequently the compiled bytes. On a mismatch, CI retains the rebuilt libraries for one day. Verify the workflow revision and artifact digest before inspecting them. Only use artifacts produced from reviewed source and require a fresh successful comparison before merging.

## Local engine selection

`scripts/build-purego` builds the default resident accelerators unless
`INDICIS_ENGINES` is set to `scan` or a comma-separated subset of
`trigram,equality,terms`. Use `INDICIS_DEVICE_HINTS=1` to include advisory
device detection. For example, run
`INDICIS_LIB_DIR=target/terms-lib INDICIS_ENGINES=terms scripts/build-purego`.
Use separate output directories for each profile. Check Go
`BuildCapabilities()` before enabling an engine. All profiles preserve the
storage, static and history entry points required by the native ABI.
Published modules keep the default configuration.

## Ranked storage codecs

For a standalone build matching the standard ranked Rust and CLI codecs, run
`cargo build --release --locked -p indicis-native --features ranked-codecs`
or `INDICIS_RANKED_CODECS=1 scripts/build-purego`. Use a separate
`INDICIS_LIB_DIR` for local builds. Record the flag with the artifact.

The minimal standalone build has no ranked compression features and writes
plain blocks. The opt-in build can read plain, LZ4 and legacy gzip blocks.
New stores default to LZ4. Existing stores can retain their saved setting.
Cargo unifies features of shared dependencies when building multiple
packages together. Building the CLI alongside native can therefore enable
codecs even without the flag. Build the native package alone for predictable
minimal artifacts.

Upgrade every reader and maintenance tool before publishing compressed
objects. Stage new data separately. Retain the prior store and compatible
binary together for rollback. A minimal reader cannot decode LZ4 or gzip.
The flag does not change published Go modules or enable encryption.

## Administrative record walk

The `database_v1` action `walk_records` takes a file path and expected
generation. Use only on fully authorised plaintext data. Event 5 sends
newline-delimited JSON records after the buffer reaches 512 KiB or at
end of input. Each record stays within one callback. Return nonzero to
abort. Event 4 polls cancellation. A successful final response contains
`generation` and `count`. A failure invalidates the entire stream.

## Ordered cover responses

The default `database_v1` action `cover_page` returns JSON. With `frames: true` a supporting library returns `ICPG1`, a little-endian u64 count, a u32 hit count, then a length-prefixed JSON continuation (including literal null). Each hit contains two length-prefixed UTF-8 strings for namespace and ID followed by a u32 field count. Each field contains a length-prefixed UTF-8 name and a length-prefixed JSON value. All lengths are little-endian u32 byte counts. Count-only responses have no hits. The Go client accepts the earlier JSON response and copies the result before the transport wipes its buffer.

`configure_pages` sets the local v4 write hints. The new pool descriptor uses `admission` with a pair of resource limits and aggregate workspace bytes. It omits both legacy limit fields so unsupported libraries reject the descriptor. Use a matching native build for incremental covering updates. Older implementations of `build_cover` can ignore the optional previous file and rebuild from the primary data.
