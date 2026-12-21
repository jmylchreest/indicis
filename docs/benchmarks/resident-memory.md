# Host-controlled resident memory

Create one `pool := indicis.NewMemoryBudget(bytes)` and use `ResidentOptions{Shared: pool, Prepare: true, Engines: []indicis.Engine{indicis.Trigram}, Budget: perCollection}` with `Configure`. Subsequent configurations retain membership. Rust users can attach an `Arc<MemoryBudget>` with `view.with_budget(pool)` before calling `configured`. Attaching a different pool discards optional data on the new view. No background eviction occurs.

Demote an inactive collection with `Configure(ctx, indicis.ResidentOptions{})`. This releases optional data once the last reader leaves. Automatic queries still search the authorised base. Explicitly forcing a missing engine returns `ErrUnavailable`. Restore by reapplying the desired options. A concurrent build reserves available headroom per chunk and releases unused bytes. If a build loses the race for space, it may need another configure after reclamation. Unchanged shared chunks are charged only once.

`Memory` estimates row and bitmap payloads, pooled and sparse values, vector tiles, prepared tokens and posting charges. Shared figures are subsets, including chunks reused in other snapshots. `pool.Used()` reports aggregate derived reservations, including unpublished builds and old views until the last reader releases them. Use it instead of summing snapshot estimates. Charges exclude base data, allocator and map overhead, transient buffers, Go objects and executable mappings. They do not cap process RSS.

## Measurements

Linux amd64, Ryzen AI 5 340, Go 1.27.5, CGO disabled. Each process loaded 256 synthetic rows per collection, using one shared 406,144-byte allowance sized from a probe. The estimated base per view was 102,066 bytes. One collection at a time could retain acceleration. These single observations include process startup and the probe in RSS. The return time includes rebuilding data and running one query.

| Collections | Peak RSS KiB | Return ms |
| ---: | ---: | ---: |
| 1 | 23,836 | 1.43 |
| 5 | 26,836 | 3.23 |
| 20 | 29,120 | 1.59 |

Run `TestBudget` in the Go module and select each subtest in a separate process to measure RSS. The Rust `resident_memory` integration test pins a reader while another collection requests the same allowance. Reclamation and re-enabling occur only after release. This measures synthetic snapshots. Validate checkout switching separately in the host application.
