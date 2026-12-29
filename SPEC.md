# Indicis storage specification

**Status.** Experimental binary interchange profiles as written at `af0d0a5`. Version each family independently. The [static search v1 specification](docs/static-format.md) remains stable and defines its own browser format and ranking. This document defines record interchange and index structures. It does not specify ranked query scores or the proposed [extractor API](docs/extraction.md).

## 1. Conformance

An implementation declares the profiles, versions, codecs and operations it supports. A record reader MUST reconstruct live records and MAY ignore accelerators after consuming their framing. A verifier MUST also validate their contents. A writer MUST produce correct accelerators. Implementations MUST reject unsupported required features, invalid references, overflow, truncation and trailing data. A partial lookup checks only what it reads and MUST NOT claim full verification.

| Entry point | Profile | Identifying bytes |
| --- | --- | --- |
| CLI timeline directory | Manifest, base and deltas | `INDM` + byte 1, `INDP` + u32 4, `INDS` + u32 1 |
| Ranked directory | Commit v1 and ranked pages | 32 digest bytes then JSON, decoded page `IRB5` |
| Encrypted ranked storage | Optional outer object envelope | `ISE1` |
| CLI diagnostic batch | Snapshot v1 | gzip of JSON |

Magic strings are literal ASCII. Integers are little endian, signed values use two’s complement and f32 is IEEE 754 binary32. No alignment or implicit padding. Lengths and ordinals are u32 unless stated. Indices start at zero. `blob` means byte length then those bytes. `str` is a UTF-8 blob. `list(T)` is count then that many T. JSON is UTF-8. Preserve the full precision of i64 and u64 including JSON numbers. Reject duplicate keys. CRC means CRC-32/ISO-HDLC as returned by zlib.crc32, stored as u32. Bit zero is the least significant bit.

Validate lengths against remaining bytes and configured limits before allocation. Bound decompression output. Require exact consumption of each bounded structure. Validate checksums and object IDs before using summaries. Plain checksums and hashes detect damage. Use trusted storage or authenticated objects and independently enforce access and freshness. Resolve names only within the selected store.

### Records

Identity is the pair (namespace, id), both nonempty strings of at most 256 and 1,024 bytes respectively. Primary text may be empty. Time is signed i64 seconds. Chronological order means decreasing time, breaking ties by increasing namespace then id in unsigned UTF-8 byte order.

| JSON member | Value |
| --- | --- |
| namespace, id, text | Required strings |
| time | i64, default zero |
| fields, numbers | Maps from attribute names to strings and i64 respectively |
| tags, metrics | Maps to arrays of strings and i64 respectively |
| vectors | Map to arrays of 1–16,384 finite f32 values |
| nulls | Set encoded as an array of explicitly null attribute names |

Optional collections default to empty. Attribute names are unique across collections, 1–256 bytes, excluding `text` and `time`. At most 256 names and 4,096 combined tag and metric elements per record. Combined text, field values and tag values may occupy at most 1 MiB. A timeline `extra` is a blob of length zero for no attributes or a JSON record with namespace, id and text set to empty strings and time equal to the row time. Restore these columns before validating. This blob has a fixed schema. Arbitrary application payloads have no assigned encoding yet.

## 2. Timeline directory

Choose the highest numeric `manifest-N`. N is a positive canonical decimal u64 without leading zeros. Fail on malformed generation names or a corrupt selected generation. Each file is at most 65,536 bytes and contains `INDM`, u8 1, JSON and a final CRC covering all preceding bytes.

```json
{"generation":2,"files":["segment-base","segment-update"],"paged":true}
```

Generation MUST match N. Files are 1–256 distinct names of at most 64 ASCII letters, digits or hyphens starting with `segment-`. When paged is true the first file is INDP. All other files are INDS. Missing paged means false. Apply in array order. The last occurrence of an identity wins even when its time is earlier. A tombstone removes that identity. Resolve replacements before filtering, deduplication or limiting. A negative text lookup alone cannot exclude a newer deletion.

For either directory family, publish immutable data first, then create the next generation atomically without replacing an existing name. Begin at 1. Keep referenced files alive while readers use that generation. Never infer membership from unreferenced objects.

### 2.1 Timeline frames

Each frame has a 13-byte header then exactly packedLength bytes.

| Offset | Type | Meaning |
| ---: | --- | --- |
| 0 | u8 | Tag |
| 1 | u32 | Decoded length |
| 5 | u32 | Packed length |
| 9 | u32 | CRC over header bytes 0 through 8 followed by packed bytes |

Payload is a single raw DEFLATE stream without gzip or zlib wrapper. Both lengths are bounded by 128 MiB. Verify decoded length. Frame 0 is a concatenation of all distinct three-byte windows of primary texts, sorted strictly by bytes. Never cross text boundaries. The directory contains no count. Windows may split a UTF-8 code point.

### 2.2 INDS v1

After the eight-byte magic and version, read exactly four frames in tag order.

| Tag | Decoded layout |
| --- | --- |
| 0 | Trigram directory |
| 1 | `list(str)` namespace dictionary then `list(str)` primary text dictionary |
| 2 | `list(row)`, each row is `rank:u32 time:i64 namespaceIndex:u32 textIndex:u32 id:str extra:blob` |
| 3 | One entry per directory key in order, each `key:bytes[3] prefix:u32 deltas:blob` |

Each dictionary and the row list has at most 4,000,000 entries. Intern identical strings once. Rows are in chronological order. Rank is the ordinal in ascending identity order, forming a permutation with no duplicate identities. A text index of 0xffffffff denotes a deletion with empty extra. Writers use time zero for deletions.

Postings refer to **text dictionary indices**. Emit each matching index once in increasing order. Prefix P represents the initial consecutive indices 0 through P−1. Encode the rest as differences starting with previous = max(0, P−1). Each delta uses minimal unsigned LEB128, seven low bits first, high bit indicating continuation, at most five bytes for u32. For example indices 0, 1, 4, 134 use prefix 2 and bytes `03 82 01`. Reject overflow, duplicate indices and indices outside the dictionary.

### 2.3 INDP v4

An INDP base contains unique live records in chronological order. After magic and version comes the first timestamp as i64 (−2^63 if empty), CRC of those eight bytes, frame 0, then frame 4 containing just the total u32 row count, at most 4,000,000. Read groups until the total is reached exactly. Empty bases have no groups.

Each group starts with frame 8 holding 1–16 consecutive 2,056-byte entries without a count. Its packed length is at most 33,920 bytes. Then read one frame pair per entry in order.

* Entry = 2,048 mask bytes, u32 row count (1–1,024), u32 span. Span covers both frames including both headers, excluding the directory. It lies between 26 and 268,435,482.
* Frame 5 = exactly row count primary strings, without a leading count.
* Frame 6 = the same number of tuples `time:i64 namespace:str id:str extra:blob`.

For each four-byte window in each primary text, set bit i in the initially zero mask. Four ASCII digits give i equal to their decimal value. Otherwise fold bytes from h = 0 via h = 11h + byte, then i = 10000 + (h mod 6384). Set byte floor(i/8) with bit i mod 8. Recompute the mask during verification. Only a clear bit proves absence.

Writers normally finish the first page at 128 rows and flush its group immediately. Later pages target 1,024 rows. Finish a page early after reaching 1 MiB decoded text plus attributes and a group after reaching 1 MiB of framed pairs. Readers MUST use stored counts and spans.

Legacy INDP versions 1–3 omit the timestamp and its CRC. All use frames 0 and 4. Version 1 has only frame pairs, counting strings to the end of frame 5. Version 2 precedes each pair with frame 7 containing mask and row count. Version 3 appends the span to frame 7. None use frame 8.

## 3. Ranked store

Select the highest canonical positive decimal u64 `commit-N`. After any outer decryption, the commit contains the 32 raw SHA-256 bytes of the remaining JSON followed by that JSON. A manifest contains the following members.

| Member | Meaning |
| --- | --- |
| version, generation | Integer 1 and N respectively |
| compression | Optional numeric writer setting for subsequent writes and catalogue IDs |
| weights | Search configuration. Preserve it when copying a store |
| blocks | Map of decimal bucket strings to ordered descriptor arrays |
| `catalog` | Optional collection-wide counts and duplicate text references |

For a minimal writer use weights `{"fields":{"text":1.0}}`. Defaults are exact 2, prefix 1, lexical 1, vector 1, fusion 60 and half_life 604800. Optional policy and context objects govern application search. Preserve them losslessly. A reader unable to enforce a field policy MUST NOT serve restricted queries. See [ranked search](docs/ranked.md).

Bucket = first byte of SHA-256 over `u64(namespace byte length) || namespace bytes || id bytes`, bitwise AND 31. Each live identity occurs once. Blocks are independent. Merge results across blocks, never assume global order. For a new store a writer may group records by bucket, sort chronologically and split into pages of 1–4,096 rows. Limit each stored object and decoded page to 64 MiB.

Each descriptor contains `name`, `count`, `compressed` (boolean), `binary` (true for IRB pages), `grams` (256 u64 words), and in current writes `latest` (first timestamp) and `codec` (numeric). For plain storage the name is `block-` followed by 64 lowercase hex digits of SHA-256 of the **packed** bytes. Check the identifier before decompression. Legacy binary=false or absent means a JSON array of records.

For each three-byte window in each string selected by weights.fields (primary text under text, otherwise a present fields value), fold from h = 0 via h = 257h + byte. Set bit h mod 16384 in the zero-initialised grams array, word floor(bit/64), position bit mod 64. Do not cross field boundaries. This summary supports literal matching only.

### 3.1 Ranked codecs

| Code | Object bytes |
| ---: | --- |
| 0 | Raw bytes |
| 1–9 | One gzip member at the requested encoder level |
| 10 | `LZ4B`, u32 decoded length, one raw LZ4 block without another size prefix |
| 11 | `ZSTB`, u32 decoded length, Zstandard frame, writer level 1 |

Compressed is true exactly when the code is nonzero. Check length before decoding and require exact output. Older compressed descriptors without a code use magic to distinguish LZ4B and ZSTB, otherwise gzip. Use the descriptor for each page, even if it differs from the current manifest setting. Automatic selection is a writer option only. The default preference is LZ4, gzip level 1, Zstandard, then raw, subject to compiled features. Reject unavailable codecs explicitly. Never reinterpret an unknown codec as raw.

### 3.2 IRB5 decoded page

Read the following in order. Repetition by N has no count prefix. Map entries use increasing UTF-8 keys. Sparse row indices are strictly increasing within each column and in range.

| Order | Contents |
| ---: | --- |
| 1 | ASCII `IRB5`, u32 N equal to descriptor count |
| 2 | N namespace strings, then N id strings, then N primary text strings, then N i64 times |
| 3 | `list(key:u16 mask:u64)` page postings |
| 4 | Fragment bitmap blob |
| 5 | Term dictionary blob |
| 6 | `list(name:str entries:list(row:u32 value:str))` for fields |
| 7 | `list(name:str entries:list(row:u32 value:i64))` for numbers |
| 8 | `list(row:u32 data:blob)` for rows with tags, metrics or nulls. Data is JSON `[tags,metrics,nulls]` using empty maps and array for absent collections |
| 9 | For each row, `list(name:str values:list(f32))` of vectors |

For a page containing stored byte fields, replace the magic with `IRB6` and append one column list after the vectors, `list(name:str entries:list(row:u32 value:blob))`. Both the column list and each entries list are nonempty. Apply the same key ordering and sparse row rules as for string fields. A zero-length value is present. Nulls remain in row metadata. Attribute names must be unique across types within each row, 1 to 256 UTF-8 bytes, excluding `text` and `time`. Each row allows up to 256 attribute names and 1 MiB of combined opaque bytes. With the default write policy, pages without these columns keep the IRB5 encoding. A generation can contain both page types.

Journal batches and import records with opaque values have a common binary prefix. Read ASCII `IBLB0001`, a little-endian u32 byte count and exactly that many bytes of entries. Each entry is `row:u32 name:str value:blob` in strictly increasing order by zero-based row and UTF-8 name. There must be at least one entry. The remaining bytes are the existing JSON metadata without inline blobs. Reject duplicate, truncated, out-of-range or conflicting fields. Check the enclosing journal digest over the complete framed data. Payload-free batches retain their previous encoding. Upgrade all readers, recovery tools and writers before using these formats.

Rows follow chronological order. All accelerators use only primary text. Word splitting uses the Unicode White_Space property, case sensitive, without normalisation. Use byte offsets and allow byte windows within multibyte characters.

**Page postings.** For N ≤ 64 write count zero. Otherwise compute the same 14-bit trigram hash as grams. For each key set bit floor(row/64) in a u64 mask. Keep nonzero masks with at most half of ceil(N/64) bits set, ordered by increasing key, taking the first floor(N/4). An omitted key gives no information.

**Fragment bitmaps.** Each entry is a u64 key followed by ceil(N/64) u64 words. Bit i identifies row i. Unused bits are zero. Key encodes a 1–4 byte window within a word by starting at integer 1 and shifting left eight bits then ORing each successive byte. For example `ab` is 0x016162. Entries are sorted by key with no count. Reproduce selection as follows.

1. For N below 64 use an empty blob. Otherwise sample up to 64 rows starting at zero with stride max(1, floor(N/64)). Skip sampled texts longer than 1,024 bytes. Count each window key once per sampled row.
2. Inspect up to 4,096 rows from zero with stride ceil(N/4096). Count the first four bytes of each word at least four bytes long. Admit the first 512 distinct prefix keys and continue counting known keys. For each prefix occurring at least twice, add 64 to its sample count, initially zero if absent.
3. Discard counts below two. Select the first 48 keys by decreasing count then increasing key. Build exact bitmaps over **all** rows and positions within words, including infixes.
4. Keep keys boosted in step 2 and any other keys for which at least one quarter of the words in the bitmap are all zeros or all ones. Sort retained keys numerically.

**Term dictionary.** For each distinct word in increasing UTF-8 order write u32 byte offset within the first row containing that word at its first occurrence, u16 number of matching rows and that many u16 row deltas. Use ascending unique row indices. Start previous at zero once per blob. Carry it across word boundaries and perform addition or subtraction modulo 65,536. Reconstruct the word at the offset in the first decoded row. The blob ends after the last list.

Legacy IRB4 omits step 2 of fragment selection. IRB3 omits the fragment blob entirely. IRB2 also omits the dictionary blob and the final vector column. Its sparse JSON tuples are `[tags,metrics,nulls,vectors]`, including rows with only vectors. IRB2 and IRB3 do not guarantee chronological order.

#### IRB7 adaptive string columns

IRB7 is an opt-in alternative to IRB5 and IRB6. It preserves every string
byte and every row. The surrounding block codec is independent. The
snapshot requirement is `irb7`. Readers must recognise the magic before
interpreting any of the following data.

Begin with ASCII `IRB7`, u32 N and u32 E. N is the descriptor row count
in 1 to 4,096. E is the exact expanded string charge, limited to 64 MiB.
For each row add 12 plus the UTF-8 byte lengths of namespace, ID and primary
text. For each present string field add 8 plus the byte lengths of its
name and value. Check this allowance **before** copying values and require
zero left after the string fields. The original decoded page size bound
also applies. Charge the larger of E and decoded page length for full
materialisation under a decoded input budget.

A `var` is a minimally encoded unsigned 32-bit base-128 integer, low
seven bits first, bit 7 set on every byte except the last. A short string
is a `var` byte length followed by exactly that many UTF-8 bytes.
Read three value streams of N values each in namespace, ID, primary text
order. Each stream starts with a one-byte tag.

| Tag | Payload for K values |
| --- | --- |
| 0 | K short strings |
| 1 | One `var` byte width, then K UTF-8 values of exactly that width |
| 2 | One short string shared by all K occurrences |
| 3 | Runs of positive `var` occurrence count followed by a short string, stopping at exactly K values |
| 4 | A `var` dictionary count D in 1 to K, D short strings, K zero-based `var` ordinals strictly below D |

Reject invalid tags, overflows, truncated data and invalid UTF-8. A shared
value can occur in non-adjacent rows. Time data begins after the complete
third stream. Read the N timestamps, page postings, fragment bitmap and
term dictionary as in IRB5. Term offsets refer to the reconstructed row's
primary text. Readers can borrow all values directly from the decoded page.

Replace step 6 by a u32 field count and strictly increasing columns.
Each column starts with `name:str` and u32 K in 1 to N. If K equals N,
every row is present. Otherwise read a one-byte presence tag.

| Tag | Presence payload |
| --- | --- |
| 0 | K `var` row deltas. The first is an absolute zero-based row. Later deltas are positive. Every row is below N. |
| 1 | ceil(N/8) bytes, row i in bit i modulo 8 of byte floor(i/8), exactly K set bits, unused high bits zero |

Read one K-value stream in ascending present-row order. Missing, null
and present-empty are distinct. Numbers, extras and vectors retain the
IRB5 layout. Finish with the IRB6 sparse byte-column list, including a
zero count when absent. Apply the IRB6 per-row limits and uniqueness
checks. Reject trailing bytes.

The reference writer uses IRB5 or IRB6 for fewer than eight rows. Otherwise
it compares plain, fixed-width, constant, run and first-occurrence dictionary
sizes before outer compression. It measures dictionary entries and all
ordinal widths, and keeps the simpler encoding on ties. IDs in a single
namespace are unique and skip the dictionary search. The
[interoperability vector](spec/check.py) builds an independent page with
mixed encodings, fixed-width IDs and sparse present-empty strings.

### 3.3 Optional catalogue

Traverse buckets in numeric order, descriptors in array order, rows in page order. Catalogue totals maps decimal fragment keys to [occurrence count, distinct primary text count]. Key 0 covers all rows. Other keys follow IRB5 fragment selection over the concatenated rows. A catalogue covers at most 4,000,000 rows. Use it only for a fully authorised collection.

Catalogue ids is null if texts are unique, otherwise a block name pointing to one u32 per row, packed using manifest compression (legacy default gzip). For a text’s first occurrence set bit 31 and store its total frequency in the low 31 bits. Subsequent occurrences store the first row ordinal. A writer may omit the entire catalogue.

### 3.4 Optional ISE1 storage adapter

The caller supplies an independent 32-byte master key per store. Use HKDF-SHA256 with ASCII salt `indicis/ISE1`. Expand separately with info `objects` to 32 bytes and `names` to 64 bytes. Replace the plain block name digest with HMAC-SHA256 using the names key over packed plaintext. Commit names remain unchanged.

Each stored object is `ISE1`, a fresh random 12-byte nonce, AES-256-GCM ciphertext using the objects key, then the 16-byte authentication tag. Associated data is the exact UTF-8 object name. The 64 MiB stored limit includes the 32-byte overhead. Authenticate before parsing. Key wrapping and rollback protection belong to the host.

### 3.5 Optional IPK1 block adapter

Only stores explicitly configured with an outer codec use this envelope. Apply it to every `block-` object, including catalogue IDs. Commits bypass it. The profile is selected by the host when opening the store. A deployment must keep that choice and codec stable. Choose native compression 0 to avoid two compression passes.

| Offset | Encoding |
| ---: | --- |
| 0 | ASCII `IPK1` |
| 4 | u32 outer codec identifier |
| 8 | u32 decoded length |
| 12 | Encoded body through end of object |

Identifiers 0–11 use the encodings in §3.1. Reserve 12–2147483647 for future standard codecs. Private codecs use 2147483648–4294967295 by agreement between implementations. The host supplies the codec. Never load code in response to a stored identifier. Reject mismatches, oversize bodies, invalid streams or incorrect output lengths. Both the full envelope and decoded bytes are bounded by 64 MiB.

The block name hashes the bytes **before** applying IPK1. Verify it after removing the envelope. With encrypted storage the write order is ranked page, native codec, IPK1, ISE1. Use the keyed block identifier from §3.4 on the native codec output. Authenticate ISE1 before reading IPK1. A test-only codec with ID 0x80000001 that reverses its input encodes ASCII `abc` as `49504b310100008003000000636261`. The Rust [provider tests](crates/indicis/tests/extensions.rs) exercise this example.

### 3.6 Experimental immutable pack and field file profiles

`IPACK001` stores the exact object payloads followed by a strictly increasing table sorted by the 32-byte SHA-256 of each UTF-8 object name. Each 80-byte entry contains that name digest, an absolute u64 offset, a u64 stored length and the 32-byte SHA-256 of the payload. Integers are little-endian. The final 16 bytes are the little-endian u64 table offset followed by ASCII `IPACK001`. Require a nonempty table of whole entries and each selected payload wholly before it, at most 64 MiB. Verify selected payloads. Authenticate the file externally.

`ISEC001` is an external digest domain. The file itself is a sequence of unique 28-byte postings sorted by numeric tuple (u64 keyword, i64 measurement, u64 leaf, u32 leaf-local row ordinal). All fields are little-endian. Ordinals start at zero in directory order. The keyword is the first eight SHA-256 bytes of eight zero bytes followed by the UTF-8 value, interpreted as little-endian. Use zero for an omitted dimension. Multiple values produce all combinations. Check original values and authorisation before returning results. The trusted digest is SHA-256 of ASCII `ISEC001`, the raw SHA-256 of the resolved checksummed commit, compact UTF-8 JSON in the form `{"keyword":"text","numeric":"line"}` and all posting bytes, concatenated in that order. Use JSON string escaping as emitted by serde_json with no ASCII conversion of Unicode.

### 3.7 Experimental plaintext edit log

`pending-edits-v1` is a 32-byte SHA-256 checksum of the remaining bytes followed by the UTF-8 JSON pair `[base,changes]`. The base is the resolved checksummed commit's SHA-256 as an array of 32 byte values. Changes contain replacement records and deleted keys. Last replacement wins, then deletions take precedence. Each coalescing operation applies the next batch over that state and replaces the entire log. The file is limited to 64 MiB including the checksum. A prepared `pending-ranges-v1` is the exact checksummed successor manifest. Recovery finishes a prepared successor before removing the edit log and then the pending manifest. Only the published commit is visible to readers.

### 3.8 Experimental segmented log

An alternative encoding of the same writer fence starts with ASCII `IWAL0001`. Bytes 8 through 39 hold SHA-256 of bytes 40 through EOF. Bytes 40 through 71 hold the raw SHA-256 of the resolved checksummed base commit. Bytes 72 through 79 give the sum of payload lengths as little-endian u64. The remainder is a nonempty ordered list of 32-byte SHA-256 digests. Each names an immutable compact UTF-8 JSON Changes object stored as `wal-` followed by the lowercase hexadecimal digest. Repeated entries count repeatedly. The descriptor and each payload are independently limited to 64 MiB.

Sync each payload before publishing the descriptor. Verify the base, lengths and checksums and apply each batch in order with the precedence in section 3.7. Once a prepared successor is durable, resume from the prepared manifest. After durable commit, retire referenced segments, then the descriptor, then the prepared manifest. Ordinary writers must reject either pending marker. An interrupted append may leave unreachable segments.

### 3.9 Experimental retrieval profiles

For `ISEC001`, two empty field names denote a primary locator. The keyword becomes the first eight SHA-256 bytes of little-endian u64 namespace byte length followed by namespace and ID in UTF-8. Measurement is zero. Verify exact identity and permissions. For a per-root file substitute the UTF-8 immutable top-level range object name for the commit bytes in section 3.6. Its filename is `field-` followed by the lowercase hexadecimal binding digest computed without posting bytes. Its adjacent `.sha` file contains the full hexadecimal digest including postings. Both live in a trusted directory. Only a complete set for the current roots may narrow results.

An ordered file contains consecutive pairs of compact UTF-8 JSON values. Each key is `[label,number,namespace,id]` sorted by UTF-8 label bytes, signed i64 number and UTF-8 identity components. Each value is the allowed projection object. The payload is followed by one triple of little-endian u64 offsets per pair giving key start, value start and exclusive end. A little-endian u64 table start and ASCII `ICOV0001` end the file. The trusted SHA-256 input concatenates that ASCII identifier, the raw SHA-256 of the resolved checksummed commit, compact UTF-8 JSON `{"label":"text","number":"line","select":[]}` with the actual field names and sorted selected fields, then the complete file. Keys missing either scalar are omitted. Continuations belong to one query and authorisation scope.

Local `range-layout-v1` is a little-endian u32 from 1 through 4096. It controls future writes and is unnecessary for reading or sharing an existing generation.

## 4. Diagnostic snapshot

The CLI build command emits a single gzip member containing a JSON object with version 1, optional weights, records array and absent or empty queries. Last upsert wins per identity. Both compressed and decoded sizes are limited to 64 MiB. This file is independent of both directory formats.

## 5. Interoperability vectors

For the experimental profiles, run `cargo build --locked -p indicis --example storage_vectors` and `python3 spec/storage.py target/debug/examples/storage_vectors`. The Python reader independently checks the emitted offsets, digests, signed posting, identity routing and coalesced log.

Run `cargo build --locked -p indicis-cli` then `python3 spec/check.py target/debug/indicis` with the standard features. The [independent Python example](spec/check.py) constructs frames, checks decoded bytes, rewrites test objects and requires rejection of damaged checksums. It uses synthetic data and disposable directories. Never rewrite published immutable objects in place.

For a single record with namespace `a`, id `1`, text `abcd`, time −2 and no other attributes, the ranked bucket is 28. The complete decoded 70-byte page in hexadecimal is

```text
4952423501000000010000006101000000310400000061626364feffffffffffffff000000000000000008000000000000000100000000000000000000000000000000000000
```

Its SHA-256 is `aa08c2d601b0c554c680d876f1287126d79765e174b666df83a4af0ace529b7a`. Compression output can vary between encoders. Compare decoded bytes and compute identifiers over the actual stored representation before any outer encryption.

## 6. Evolution

A change to byte layout, required interpretation or accelerator regeneration rules requires a distinct version or explicitly negotiated profile. New codecs require unambiguous identifiers and bounded decoding. Update this document and interoperability vectors alongside format changes. Applications can add extractors without changing storage whenever they emit existing record types.
