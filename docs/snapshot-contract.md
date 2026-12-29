# Ranked snapshot contract v1

Use this optional contract when a publisher and a reader need to agree
on the identity and requirements of a plaintext ranked snapshot. The
contract covers one logical commit, including its schema, analyser,
routing and transitive references. It leaves the stored generation
unchanged. Existing applications can continue to use the same files.

## Publish and consume

1. Use a private immutable export or hold a generation pin. Keep the
   source and every dependency available throughout the operation.
   Give the collection a stable host identity independent of its path.
2. Describe that generation. Optionally request a new inventory file
   outside the database. The writer checks referenced objects and
   streams the inventory to a temporary sibling. It syncs and installs
   the file without replacing an existing name. Failure can leave a
   completed file after an uncertain sync. Verify its digest or retry
   with a fresh name.
3. Check the target build's capabilities. Supply a compatible snapshot
   or upgrade the reader if any requirement is missing. Authenticate
   the **whole contract** through the host's trusted publication channel.
   Bind it to the intended collection, generation and access policy.
   Publish only after every dependency is durable.
4. On the reader, authenticate the contract and confirm the expected
   collection and generation. Reject replay according to the host's
   revision policy. Verify against the pinned store, then use
   [a fixed reader](embedded.md#open-a-fixed-snapshot) on that same
   generation. Keep the pin until the last reader finishes.

For example, with an immutable generation 3 in `copy`, the publisher
can create the following two files in a fresh private directory.

```sh
indicis db describe-snapshot copy 3 docs-production objects.jsonl > contract.json
```

Check the command's exit status before publishing anything. After
authenticating the contract, the reader can run these commands.

```sh
indicis db snapshot-capabilities
indicis db verify-contract copy < contract.json
```

Verification checks support before opening the store, compares the
resolved root, walks its references and regenerates the inventory
digest and totals. It needs neither a listing nor a writable store. It
does not read the optional inventory file. If using that file for a
transfer, check its SHA-256 against the authenticated contract before
using any references. Validate all names and sizes independently.
Verification covers object identity and encoding. Use database
verification for semantic checks such as rebuilding summaries.

| Operation | Rust | Go |
| --- | --- | --- |
| Supported v1 requirements | `snapshot_capabilities()` | `SnapshotCapabilities(ctx)` |
| Describe | `describe_snapshot(path, 3, "docs-production", None, cancel)` | `DescribeSnapshot(ctx, path, 3, "docs-production", "")` |
| Verify | `verify_contract(path, &contract, cancel)` | `VerifyContract(ctx, path, contract)` |

Pass `Some(inventory_path)` or a non-empty filename to write the
inventory. A walk reads every referenced object and decompresses
compressed payloads. It retains the root, a directory traversal stack
and current payloads in memory. Use it at publication or admission.
A selective query can continue to use normal pruning afterwards.

## Publication, recovery and retirement

A contract neither grants access nor acquires a lease. Immutable
exports require retention by the host. In a mutable directory, protect
the chosen generation against collection before resolving it. Use
[reader leases or a pinned host transaction](host-store-leases.md).
Do not race an unprotected historical open against retirement. If
retention is uncertain, fail the open. For a refresh, pin the successor,
verify it and recheck the publication before releasing the prior pin.

Local writers retain the exclusive file lock. They create immutable
objects without overwrite, verify reused content and publish the
checksummed commit last. Reject stale generations. On ambiguous I/O,
reopen and check the published identity before retrying. Use
`Database::recover` with the expected head and a known retained
generation for a damaged head. Rollback and recovery publish a new
generation. Issue a new contract for it. To stop using the contract
with an older client, retain the original supported generation and
use the previous trusted snapshot delivery mechanism.

A distributed host must provide durable create-if-absent, immutable
reads by identity and atomic conditional publication on the prior
root and writer epoch. Use strongly consistent reachability and pin
information for collection. Retire roots before their dependencies.
Protect rollback generations, active readers, shared bases and pending
transfers. Defer reclamation on uncertain ownership or reachability.
A directory listing alone cannot establish distributed ownership.
See [the storage guarantees](storage-contracts.md#object-and-root-contracts).

## Wire format

The contract is a JSON object. All fields are required. Reject unknown
versions and unsupported requirements. Use exact unsigned integers
throughout. Hashes are lowercase hexadecimal SHA-256 strings.

| Field | Meaning |
| --- | --- |
| `version` | Contract version 1, u32 |
| `collection` | Host identity of 1 to 1,024 UTF-8 bytes |
| `generation` | Positive u64 in the collection |
| `manifest` | Ranked manifest version 1 to 4, u8 |
| `root_digest`, `root_bytes` | Hash and u64 length of the resolved commit, including the 32-byte checksum |
| `required` | Sorted, duplicate-free ASCII array of required format and codec names |
| `inventory_digest` | Hash of the exact inventory bytes including the final LF |
| `objects`, `stored_bytes`, `decoded_bytes` | Checked u64 reference count and byte sums, including the root and repeated references |

The commit starts with the 32 raw SHA-256 bytes of the following JSON
body. For overlays use the [resolved commit](storage-contracts.md#local-private-roots)
as exported. Physical paths, replica order and overlay link locations
are outside the contract.

The inventory is UTF-8 JSON Lines without a BOM. Emit compact objects
in the member order below with a single LF after each. Use shortest
decimal integers. Escape double quotes and backslashes with a backslash.
Use the short JSON escapes for backspace, tab, LF, form feed and CR.
Encode other C0 controls as lowercase four-digit Unicode escapes.
Emit all other Unicode directly without normalisation.

1. Emit `version`, `collection`, `generation` as the header.
2. Emit one reference per visit with `name`, `format`, `codec`, `stored`,
   `decoded`, `digest`. Lengths are u64 bytes. Hash the stored payload
   before decompression. The name is `commit-N` for the root or a kind
   prefix followed by the digest for a dependency.
3. Visit the root first. In version 4, visit raw routing pages next,
   in descending root ID order and depth first, second child before
   first. Skip null children. Then use the expanded directory and
   posting maps as below. For inline blocks, visit ascending numeric leaf
   IDs and preserve block array order. For paged roots visit descending
   numeric leaf IDs. Emit each directory before its children. Visit
   children depth first in reverse encoded order and preserve block
   order within directory leaves.
4. Visit catalogue IDs if present, then postings by ascending numeric
   leaf ID, following each weighted segment immediately with its list
   pages in encoded order. Count repeated references on every visit.

| Name prefix | Formats |
| --- | --- |
| `commit-` | `manifest-1`, `manifest-2`, `manifest-3`, `manifest-4` |
| `range-` | [`range-1`](range-commits.md#version-4-format) |
| `dir-` | `idir-1` leaf or `idrn-1` node |
| `block-` | `json-1`, `irb2`, `irb3`, `irb4`, `irb5`, `irb6`, `irb7` or `catalogue-1` |
| `post-` | `ipst-1`, `ipst-2`, `imfp-1`, `imfp-2`, [`imfp-3`](weighted-pages.md) |
| `plist-` | `plist-1` |

Requirements include each referenced format and codec, the declared
manifest compression preference, `summaries-1` when summaries are
present and `catalogue-1` when a catalogue is present. Codecs are
`raw`, `gzip` (levels 1 to 9), `lz4` and `zstd`. The root is raw.
Stored and decoded objects are individually limited to 64 MiB, with
a 128 KiB decoded limit for list pages and 16 KiB for routing pages. Reject overflow before summing
lengths or allocating a range. A range-backed host must verify that
offset plus stored length fits the backing object before reading.

## Interoperability vector

Prefix the exact UTF-8 bytes of `{"version":1,"generation":1,"weights":{}}`
without a newline with their 32-byte binary SHA-256. Save the 73 bytes
as `commit-1`. For collection `example` the inventory is

```jsonl
{"version":1,"collection":"example","generation":1}
{"name":"commit-1","format":"manifest-1","codec":"raw","stored":73,"decoded":73,"digest":"d0becf980940acfd9056d4f366dc289936c68d50fe1ec20df502595141793b61"}
```

The inventory digest is
`0729c7a271ce612481b02db9bc603e35e09c93b5a1307cf74d8419f529554dda`.
The requirements are `["manifest-1","raw"]`. Both
[Rust](../crates/indicis/tests/snapshot_contract.rs) and
[Go](../go/contract_local_test.go) execute this vector.
