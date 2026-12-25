# Multi-Process Readers & Host-Managed KV Backends

Indicis supports lock-free multi-process read concurrency over `FileStore` using
immutable content-addressed objects plus advisory-locked MVCC lease sidecars.

## Filesystem (`FileStore`)

- Writers acquire the exclusive `.indicis-lock` file via `FileStore::open`.
- Readers open without taking the writer lock via `FileStore::open_readonly`.
- Each active reader registers a `ReaderLease` under `leases/`:
  - `lease-<pid>-<seq>.lock`: advisory-locked sidecar held for the reader's lifetime.
  - `lease-<pid>-<seq>.gen`: ASCII decimal generation currently pinned by the reader.
- Splitting `.lock` and `.gen` keeps Windows mandatory byte-range locks from blocking
  the writer when inspecting active generations.
- `Database::collect()` calls `Storage::leased_generations()`, which:
  - Retains every generation referenced by a live (`WouldBlock`) lease alongside the
    latest `keep` generations.
  - Automatically reaps stale `.lock` + `.gen` pairs whose owning process exited or crashed.
- `PagedReader::refresh()` updates its attached `ReaderLease` automatically when advancing
  to a newer committed generation.

## Host-Managed KV Backends (Bolt / redb)

Host-managed transactional KV stores provide the same guarantees natively without
sidecar lease files:

1. Store immutable `commit-<n>`, `dir-*`, `block-*`, and `post-*` objects in a bucket/table.
2. Store the active generation pointer in a single root key updated inside the host's
   atomic write transaction alongside object writes.
3. Readers open an MVCC read transaction, read the current root pointer, and hold that
   transaction (or an equivalent epoch entry in a host table) for the duration of the query
   or snapshot pin.
4. Run `Database::collect()` only for generations strictly older than every active MVCC
   reader snapshot, reporting pinned generations via `Storage::leased_generations()`.
