//! Binary directory pages (`IDIR` v1 leaves and `IDRN` v1 internal nodes)
//! moving per-block descriptors out of `commit-*` roots.
//!
//! Buckets with at most [`LEAF_MAX_BLOCKS`] blocks are stored as a single
//! flat `IDIR` v1 leaf (`tree: false`). Larger buckets automatically promote
//! into a balanced, content-addressed `IDRN` v1 tree (`tree: true`) whose
//! internal nodes carry OR'd trigram blooms and aggregate counts so non-matching
//! subtrees are pruned without reading leaf pages.
use super::{
    Block, Deserialize, Error, LIMIT, Request, Serialize, Storage, Weights, codec, valid_block,
};
use sha2::{Digest, Sha256};
use std::io::Read;
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"IDIR";
const NODE_MAGIC: &[u8; 4] = b"IDRN";
const VERSION: u8 = 1;
const FLAG_COMPRESSED: u8 = 1 << 0;
const FLAG_BINARY: u8 = 1 << 1;
const FLAG_LATEST: u8 = 1 << 2;
const FLAG_CODEC: u8 = 1 << 3;
const KNOWN_FLAGS: u8 = FLAG_COMPRESSED | FLAG_BINARY | FLAG_LATEST | FLAG_CODEC;
const NODE_FLAG_TREE: u8 = 1 << 4;
const KNOWN_NODE_FLAGS: u8 = KNOWN_FLAGS | NODE_FLAG_TREE;
const GRAMS: usize = 256;
// Each block entry is at least 32 (digest) + 4 (count) + 1 (flags) + 2048 (grams).
const MIN_ENTRY: usize = 32 + 4 + 1 + GRAMS * 8;
// Each internal child entry is at least 32 (digest) + 4 (count) + 8 (rows) + 1 (flags) + 2048 (grams).
const MIN_NODE_ENTRY: usize = 32 + 4 + 8 + 1 + GRAMS * 8;

/// Maximum block descriptors stored in a single `IDIR` v1 leaf page.
pub(super) const LEAF_MAX_BLOCKS: usize = 64;
/// Maximum child entries stored in a single `IDRN` v1 internal node page.
pub(super) const NODE_FANOUT: usize = 32;

/// Root-level summary for one immutable, content-addressed bucket directory page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DirEntry {
    pub name: String,
    pub count: usize,
    pub rows: usize,
    pub compressed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<u32>,
    pub all_binary: bool,
    /// True when `name` points to an `IDRN` v1 internal node rather than an `IDIR` v1 leaf.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tree: bool,
}

/// Child pointer and aggregate pruning summary inside an `IDRN` v1 internal node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirChild {
    pub entry: DirEntry,
    pub latest: Option<i64>,
    pub grams: Vec<u64>,
}

impl DirChild {
    /// Conservative trigram bloom pruning matching [`Block::possible`].
    pub(super) fn possible(&self, q: &Request, w: &Weights) -> bool {
        super::grams_possible(&self.grams, q, w)
    }

    fn from_blocks(entry: DirEntry, blocks: &[Block]) -> Self {
        let mut grams = vec![0_u64; GRAMS];
        let mut latest = None;
        for b in blocks {
            for (dst, &src) in grams.iter_mut().zip(&b.grams) {
                *dst |= src;
            }
            if let Some(ts) = b.latest {
                latest = Some(latest.map_or(ts, |cur: i64| cur.max(ts)));
            }
        }
        Self {
            entry,
            latest,
            grams,
        }
    }

    fn from_children(entry: DirEntry, children: &[Self]) -> Self {
        let mut grams = vec![0_u64; GRAMS];
        let mut latest = None;
        for c in children {
            for (dst, &src) in grams.iter_mut().zip(&c.grams) {
                *dst |= src;
            }
            if let Some(ts) = c.latest {
                latest = Some(latest.map_or(ts, |cur: i64| cur.max(ts)));
            }
        }
        Self {
            entry,
            latest,
            grams,
        }
    }
}

impl DirEntry {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if !valid_dir(&self.name) || self.count == 0 || self.rows == 0 {
            return Err(Error::Invalid);
        }
        if let Some(level) = self.codec {
            codec::check(level)?;
            if self.compressed != (level != 0) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}

pub(super) fn dir_id(data: &[u8]) -> String {
    crate::digest_path("dir-", &Sha256::digest(data), "")
}

pub(super) fn valid_dir(name: &str) -> bool {
    name.strip_prefix("dir-").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

fn parse_digest(name: &str) -> Result<[u8; 32], Error> {
    let hex = name.strip_prefix("block-").ok_or(Error::Invalid)?;
    if hex.len() != 64 {
        return Err(Error::Invalid);
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

const fn hex_nibble(b: u8) -> Result<u8, Error> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        _ => Err(Error::Invalid),
    }
}

/// Encode a non-empty bucket's block descriptors into an `IDIR` v1 object.
pub(super) fn encode(
    blocks: &[Block],
    compression: u32,
) -> Result<(DirEntry, Zeroizing<Vec<u8>>), Error> {
    if blocks.is_empty() {
        return Err(Error::Invalid);
    }
    codec::check(compression)?;
    let mut raw = Zeroizing::new(Vec::with_capacity(
        5 + blocks.len().saturating_mul(MIN_ENTRY + 12),
    ));
    raw.extend_from_slice(MAGIC);
    raw.push(VERSION);
    let count = u32::try_from(blocks.len()).map_err(|_| Error::Limit)?;
    raw.extend_from_slice(&count.to_le_bytes());

    let mut rows = 0usize;
    let mut all_binary = true;
    for b in blocks {
        if !valid_block(&b.name) || b.grams.len() != GRAMS || b.count == 0 {
            return Err(Error::Invalid);
        }
        if let Some(level) = b.codec {
            codec::check(level)?;
            if b.compressed != (level != 0) {
                return Err(Error::Invalid);
            }
        }
        rows = rows.checked_add(b.count).ok_or(Error::Limit)?;
        all_binary &= b.binary;

        raw.extend_from_slice(&parse_digest(&b.name)?);
        let b_count = u32::try_from(b.count).map_err(|_| Error::Limit)?;
        raw.extend_from_slice(&b_count.to_le_bytes());

        let mut flags = 0u8;
        if b.compressed {
            flags |= FLAG_COMPRESSED;
        }
        if b.binary {
            flags |= FLAG_BINARY;
        }
        if b.latest.is_some() {
            flags |= FLAG_LATEST;
        }
        if b.codec.is_some() {
            flags |= FLAG_CODEC;
        }
        raw.push(flags);
        if let Some(ts) = b.latest {
            raw.extend_from_slice(&ts.to_le_bytes());
        }
        if let Some(level) = b.codec {
            raw.extend_from_slice(&level.to_le_bytes());
        }
        for &word in &b.grams {
            raw.extend_from_slice(&word.to_le_bytes());
        }
    }

    let payload = if compression == 0 {
        raw
    } else {
        codec::encode(raw, compression)?
    };
    if payload.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    let entry = DirEntry {
        name: dir_id(&payload),
        count: blocks.len(),
        rows,
        compressed: compression != 0,
        codec: Some(compression),
        all_binary,
        tree: false,
    };
    Ok((entry, payload))
}

fn parse_dir_digest(name: &str) -> Result<[u8; 32], Error> {
    let hex = name.strip_prefix("dir-").ok_or(Error::Invalid)?;
    if hex.len() != 64 {
        return Err(Error::Invalid);
    }
    let mut out = [0u8; 32];
    let bytes = hex.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

/// Encode a non-empty list of child directory nodes into an `IDRN` v1 internal node.
pub(super) fn encode_node(
    children: &[DirChild],
    compression: u32,
) -> Result<(DirEntry, Zeroizing<Vec<u8>>), Error> {
    if children.is_empty() {
        return Err(Error::Invalid);
    }
    codec::check(compression)?;
    let mut raw = Zeroizing::new(Vec::with_capacity(
        5 + children.len().saturating_mul(MIN_NODE_ENTRY + 12),
    ));
    raw.extend_from_slice(NODE_MAGIC);
    raw.push(VERSION);
    let len = u32::try_from(children.len()).map_err(|_| Error::Limit)?;
    raw.extend_from_slice(&len.to_le_bytes());

    let mut count = 0usize;
    let mut rows = 0usize;
    let mut all_binary = true;
    for child in children {
        child.entry.validate()?;
        if child.grams.len() != GRAMS {
            return Err(Error::Invalid);
        }
        count = count.checked_add(child.entry.count).ok_or(Error::Limit)?;
        rows = rows.checked_add(child.entry.rows).ok_or(Error::Limit)?;
        all_binary &= child.entry.all_binary;

        raw.extend_from_slice(&parse_dir_digest(&child.entry.name)?);
        let c_count = u32::try_from(child.entry.count).map_err(|_| Error::Limit)?;
        raw.extend_from_slice(&c_count.to_le_bytes());
        let c_rows = u64::try_from(child.entry.rows).map_err(|_| Error::Limit)?;
        raw.extend_from_slice(&c_rows.to_le_bytes());

        let mut flags = 0u8;
        if child.entry.compressed {
            flags |= FLAG_COMPRESSED;
        }
        if child.entry.all_binary {
            flags |= FLAG_BINARY;
        }
        if child.latest.is_some() {
            flags |= FLAG_LATEST;
        }
        if child.entry.codec.is_some() {
            flags |= FLAG_CODEC;
        }
        if child.entry.tree {
            flags |= NODE_FLAG_TREE;
        }
        raw.push(flags);
        if let Some(ts) = child.latest {
            raw.extend_from_slice(&ts.to_le_bytes());
        }
        if let Some(level) = child.entry.codec {
            raw.extend_from_slice(&level.to_le_bytes());
        }
        for &word in &child.grams {
            raw.extend_from_slice(&word.to_le_bytes());
        }
    }

    let payload = if compression == 0 {
        raw
    } else {
        codec::encode(raw, compression)?
    };
    if payload.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    let entry = DirEntry {
        name: dir_id(&payload),
        count,
        rows,
        compressed: compression != 0,
        codec: Some(compression),
        all_binary,
        tree: true,
    };
    Ok((entry, payload))
}

/// Decode and strictly validate an `IDRN` v1 internal node against its parent [`DirEntry`].
pub(super) fn decode_node(raw: &[u8], entry: &DirEntry) -> Result<Vec<DirChild>, Error> {
    entry.validate()?;
    if !entry.tree {
        return Err(Error::Invalid);
    }
    let mut cur = Cursor(raw);
    if &cur.fixed::<4>()? != NODE_MAGIC || cur.byte()? != VERSION {
        return Err(Error::Invalid);
    }
    let len = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
    if len == 0 || len > cur.0.len() / MIN_NODE_ENTRY {
        return Err(Error::Invalid);
    }
    let mut children = Vec::with_capacity(len);
    let mut total_count = 0usize;
    let mut total_rows = 0usize;
    let mut all_binary = true;
    for _ in 0..len {
        let digest = cur.fixed::<32>()?;
        let name = crate::digest_path("dir-", &digest, "");
        let c_count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
        let c_rows = usize::try_from(cur.u64()?).map_err(|_| Error::Limit)?;
        if c_count == 0 || c_rows == 0 {
            return Err(Error::Invalid);
        }
        let flags = cur.byte()?;
        if flags & !KNOWN_NODE_FLAGS != 0 {
            return Err(Error::Invalid);
        }
        let compressed = flags & FLAG_COMPRESSED != 0;
        let child_binary = flags & FLAG_BINARY != 0;
        let tree = flags & NODE_FLAG_TREE != 0;
        let latest = if flags & FLAG_LATEST != 0 {
            Some(cur.i64()?)
        } else {
            None
        };
        let child_codec = if flags & FLAG_CODEC != 0 {
            let level = cur.u32()?;
            codec::check(level)?;
            if compressed != (level != 0) {
                return Err(Error::Invalid);
            }
            Some(level)
        } else {
            None
        };
        let mut grams = Vec::with_capacity(GRAMS);
        for _ in 0..GRAMS {
            grams.push(cur.u64()?);
        }
        total_count = total_count.checked_add(c_count).ok_or(Error::Limit)?;
        total_rows = total_rows.checked_add(c_rows).ok_or(Error::Limit)?;
        all_binary &= child_binary;
        let child_entry = DirEntry {
            name,
            count: c_count,
            rows: c_rows,
            compressed,
            codec: child_codec,
            all_binary: child_binary,
            tree,
        };
        child_entry.validate()?;
        children.push(DirChild {
            entry: child_entry,
            latest,
            grams,
        });
    }
    if !cur.0.is_empty()
        || total_count != entry.count
        || total_rows != entry.rows
        || all_binary != entry.all_binary
    {
        return Err(Error::Invalid);
    }
    Ok(children)
}

fn put_idempotent(store: &mut impl Storage, key: &str, payload: &[u8]) -> Result<(), Error> {
    match store.create(key, payload) {
        Ok(()) | Err(Error::AlreadyExists) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Write a bucket's block descriptors as either a flat `IDIR` v1 leaf (when
/// `blocks.len() <= LEAF_MAX_BLOCKS`) or a balanced content-addressed `IDRN` v1
/// tree of `IDIR` v1 leaves. Unchanged subtrees produce identical digests and
/// are deduplicated by storage.
pub(super) fn write_tree(
    store: &mut impl Storage,
    blocks: &[Block],
    compression: u32,
) -> Result<DirEntry, Error> {
    if blocks.is_empty() {
        return Err(Error::Invalid);
    }
    if blocks.len() <= LEAF_MAX_BLOCKS {
        let (entry, payload) = encode(blocks, compression)?;
        put_idempotent(store, &entry.name, &payload)?;
        return Ok(entry);
    }
    let mut level = Vec::with_capacity(blocks.len().div_ceil(LEAF_MAX_BLOCKS));
    for chunk in blocks.chunks(LEAF_MAX_BLOCKS) {
        let (entry, payload) = encode(chunk, compression)?;
        put_idempotent(store, &entry.name, &payload)?;
        level.push(DirChild::from_blocks(entry, chunk));
    }
    finish_level(store, level, compression)
}

#[derive(Default)]
pub(super) struct Inline {
    blocks: Vec<Block>,
    level: Vec<DirChild>,
}
impl Inline {
    pub(super) fn add(
        &mut self,
        store: &mut impl Storage,
        block: Block,
        compression: u32,
    ) -> Result<(), Error> {
        self.blocks.push(block);
        if self.blocks.len() == LEAF_MAX_BLOCKS {
            self.flush(store, compression)?;
        }
        Ok(())
    }
    fn flush(&mut self, store: &mut impl Storage, compression: u32) -> Result<(), Error> {
        if !self.blocks.is_empty() {
            let entry = write_tree(store, &self.blocks, compression)?;
            if read_all(store, &entry)? != self.blocks {
                return Err(Error::Invalid);
            }
            self.level.push(DirChild::from_blocks(entry, &self.blocks));
            self.blocks.clear();
        }
        Ok(())
    }
    pub(super) fn finish(
        mut self,
        store: &mut impl Storage,
        compression: u32,
    ) -> Result<DirEntry, Error> {
        self.flush(store, compression)?;
        finish_level(store, self.level, compression)
    }
}

fn finish_level(
    store: &mut impl Storage,
    mut level: Vec<DirChild>,
    compression: u32,
) -> Result<DirEntry, Error> {
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(NODE_FANOUT));
        for group in level.chunks(NODE_FANOUT) {
            let (entry, payload) = encode_node(group, compression)?;
            put_idempotent(store, &entry.name, &payload)?;
            next.push(DirChild::from_children(entry, group));
        }
        level = next;
    }
    level.pop().map(|c| c.entry).ok_or(Error::Invalid)
}

/// Fetch, verify digest, decompress if needed, and decode an `IDRN` v1 internal node.
pub(super) fn read_node(store: &impl Storage, entry: &DirEntry) -> Result<Vec<DirChild>, Error> {
    entry.validate()?;
    if !entry.tree {
        return Err(Error::Invalid);
    }
    let data = store.get(&entry.name)?;
    codec::check_size(data.len())?;
    if dir_id(&data) != entry.name {
        return Err(Error::Invalid);
    }
    let raw = if entry.compressed {
        codec::decode(&data)?
    } else {
        data
    };
    decode_node(&raw, entry)
}

/// Read all block descriptors reachable from either a flat `IDIR` v1 leaf or an
/// `IDRN` v1 directory tree root.
pub(super) fn read_all(store: &impl Storage, entry: &DirEntry) -> Result<Vec<Block>, Error> {
    if !entry.tree {
        return read(store, entry);
    }
    let mut out = Vec::with_capacity(entry.count.min(LEAF_MAX_BLOCKS));
    let mut stack = vec![entry.clone()];
    while let Some(node) = stack.pop() {
        if node.tree {
            let children = read_node(store, &node)?;
            // Push in reverse so output order matches leaf order.
            for child in children.into_iter().rev() {
                stack.push(child.entry);
            }
        } else {
            out.extend(read(store, &node)?);
        }
    }
    if out.len() != entry.count {
        return Err(Error::Invalid);
    }
    Ok(out)
}

/// Record every `dir-*` object digest reachable from `entry` (including internal
/// `IDRN` nodes and leaf `IDIR` pages) into `live` for garbage collection.
pub(super) fn collect_live(
    store: &impl Storage,
    entry: &DirEntry,
    live: &mut super::Set<String>,
) -> Result<(), Error> {
    let mut stack = vec![entry.clone()];
    while let Some(node) = stack.pop() {
        if !live.insert(node.name.clone()) {
            continue;
        }
        if node.tree {
            for child in read_node(store, &node)? {
                stack.push(child.entry);
            }
        }
    }
    Ok(())
}

struct Cursor<'a>(&'a [u8]);
impl Cursor<'_> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut buf = [0u8; N];
        self.0.read_exact(&mut buf).map_err(|_| Error::Invalid)?;
        Ok(buf)
    }
    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.fixed::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.fixed()?))
    }
    fn i64(&mut self) -> Result<i64, Error> {
        Ok(i64::from_le_bytes(self.fixed()?))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.fixed()?))
    }
}

/// Decode and strictly validate an `IDIR` v1 payload against its root [`DirEntry`].
pub(super) fn decode(raw: &[u8], entry: &DirEntry) -> Result<Vec<Block>, Error> {
    entry.validate()?;
    let mut cur = Cursor(raw);
    if &cur.fixed::<4>()? != MAGIC || cur.byte()? != VERSION {
        return Err(Error::Invalid);
    }
    let count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
    if count != entry.count || count > cur.0.len() / MIN_ENTRY {
        return Err(Error::Invalid);
    }
    let mut blocks = Vec::with_capacity(count);
    let mut rows = 0usize;
    let mut all_binary = true;
    for _ in 0..count {
        let digest = cur.fixed::<32>()?;
        let name = crate::digest_path("block-", &digest, "");
        let b_count = usize::try_from(cur.u32()?).map_err(|_| Error::Limit)?;
        if b_count == 0 {
            return Err(Error::Invalid);
        }
        let flags = cur.byte()?;
        if flags & !KNOWN_FLAGS != 0 {
            return Err(Error::Invalid);
        }
        let compressed = flags & FLAG_COMPRESSED != 0;
        let binary = flags & FLAG_BINARY != 0;
        let latest = if flags & FLAG_LATEST != 0 {
            Some(cur.i64()?)
        } else {
            None
        };
        let block_codec = if flags & FLAG_CODEC != 0 {
            let level = cur.u32()?;
            codec::check(level)?;
            if compressed != (level != 0) {
                return Err(Error::Invalid);
            }
            Some(level)
        } else {
            None
        };
        let mut grams = Vec::with_capacity(GRAMS);
        for _ in 0..GRAMS {
            grams.push(cur.u64()?);
        }
        rows = rows.checked_add(b_count).ok_or(Error::Limit)?;
        all_binary &= binary;
        blocks.push(Block {
            latest,
            name,
            compressed,
            codec: block_codec,
            binary,
            grams,
            count: b_count,
        });
    }
    if !cur.0.is_empty() || rows != entry.rows || all_binary != entry.all_binary {
        return Err(Error::Invalid);
    }
    Ok(blocks)
}

/// Fetch, verify digest, decompress if needed, and decode a directory page from storage.
pub(super) fn read(store: &impl Storage, entry: &DirEntry) -> Result<Vec<Block>, Error> {
    entry.validate()?;
    let data = store.get(&entry.name)?;
    codec::check_size(data.len())?;
    if dir_id(&data) != entry.name {
        return Err(Error::Invalid);
    }
    let raw = if entry.compressed {
        codec::decode(&data)?
    } else {
        data
    };
    decode(&raw, entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_block(byte: u8, count: usize, binary: bool, latest: Option<i64>) -> Block {
        let name = crate::digest_path("block-", &[byte; 32], "");
        Block {
            latest,
            name,
            compressed: false,
            codec: Some(0),
            binary,
            grams: (0..GRAMS).map(|i| (i as u64) ^ u64::from(byte)).collect(),
            count,
        }
    }

    #[test]
    fn roundtrip_raw_and_compressed() {
        let blocks = vec![
            sample_block(0x11, 100, true, Some(1_700_000_000)),
            sample_block(0xab, 42, false, None),
        ];
        for compression in [0, codec::DEFAULT] {
            let (entry, payload) = encode(&blocks, compression).expect("encode");
            assert!(valid_dir(&entry.name));
            assert_eq!(entry.count, 2);
            assert_eq!(entry.rows, 142);
            assert!(!entry.all_binary);
            assert_eq!(entry.compressed, compression != 0);
            let raw = if entry.compressed {
                codec::decode(&payload).expect("decompress")
            } else {
                payload
            };
            let decoded = decode(&raw, &entry).expect("decode");
            assert_eq!(decoded.len(), blocks.len());
            for (got, want) in decoded.iter().zip(&blocks) {
                assert_eq!(got.name, want.name);
                assert_eq!(got.count, want.count);
                assert_eq!(got.latest, want.latest);
                assert_eq!(got.compressed, want.compressed);
                assert_eq!(got.codec, want.codec);
                assert_eq!(got.binary, want.binary);
                assert_eq!(got.grams, want.grams);
            }
        }
    }

    #[test]
    fn reject_corruption_and_mismatches() {
        let blocks = vec![sample_block(0x01, 10, true, Some(99))];
        let (entry, raw) = encode(&blocks, 0).expect("encode");

        // Reject empty input.
        assert!(matches!(encode(&[], 0), Err(Error::Invalid)));

        // Reject truncations and trailing garbage.
        assert!(matches!(
            decode(&raw[..raw.len() - 1], &entry),
            Err(Error::Invalid)
        ));
        let mut trailing = raw.to_vec();
        trailing.push(0);
        assert!(matches!(decode(&trailing, &entry), Err(Error::Invalid)));

        // Reject bad magic and unknown version.
        let mut bad_magic = raw.to_vec();
        bad_magic[0] = b'X';
        assert!(matches!(decode(&bad_magic, &entry), Err(Error::Invalid)));
        let mut bad_ver = raw.to_vec();
        bad_ver[4] = 2;
        assert!(matches!(decode(&bad_ver, &entry), Err(Error::Invalid)));

        // Reject forged huge count before Vec::with_capacity pre-allocation.
        let mut forged = Vec::with_capacity(9);
        forged.extend_from_slice(MAGIC);
        forged.push(VERSION);
        forged.extend_from_slice(&u32::MAX.to_le_bytes());
        let forged_entry = DirEntry {
            name: dir_id(&forged),
            count: u32::MAX as usize,
            rows: 1,
            compressed: false,
            codec: Some(0),
            all_binary: true,
            tree: false,
        };
        assert!(matches!(
            decode(&forged, &forged_entry),
            Err(Error::Invalid)
        ));

        // Reject summary mismatches.
        let mut bad_rows = entry.clone();
        bad_rows.rows += 1;
        assert!(matches!(decode(&raw, &bad_rows), Err(Error::Invalid)));
        let mut bad_bin = entry.clone();
        bad_bin.all_binary = false;
        assert!(matches!(decode(&raw, &bad_bin), Err(Error::Invalid)));
        let mut bad_count = entry;
        bad_count.count += 1;
        assert!(matches!(decode(&raw, &bad_count), Err(Error::Invalid)));
    }

    #[test]
    fn tree_threshold_roundtrip_dedup_and_gc() {
        use std::collections::BTreeMap;
        struct Mem(BTreeMap<String, Vec<u8>>);
        impl Storage for Mem {
            fn list(&self) -> Result<Vec<String>, Error> {
                Ok(self.0.keys().cloned().collect())
            }
            fn get(&self, key: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
                self.0
                    .get(key)
                    .cloned()
                    .map(Zeroizing::new)
                    .ok_or(Error::Unavailable)
            }
            fn create(&mut self, key: &str, bytes: &[u8]) -> Result<(), Error> {
                if self.0.contains_key(key) {
                    return Err(Error::AlreadyExists);
                }
                self.0.insert(key.to_owned(), bytes.to_vec());
                Ok(())
            }
            fn remove(&mut self, key: &str) -> Result<(), Error> {
                self.0.remove(key).map(|_| ()).ok_or(Error::Unavailable)
            }
        }

        // At or below LEAF_MAX_BLOCKS stays a flat IDIR v1 leaf (tree == false).
        let mut store = Mem(BTreeMap::new());
        let small: Vec<Block> = (0..LEAF_MAX_BLOCKS)
            .map(|i| {
                sample_block(
                    u8::try_from(i).expect("byte"),
                    10,
                    true,
                    Some(i64::try_from(i).expect("ts")),
                )
            })
            .collect();
        let flat = write_tree(&mut store, &small, 0).expect("flat write");
        assert!(!flat.tree);
        assert_eq!(store.0.len(), 1);
        assert_eq!(
            read_all(&store, &flat).expect("flat read").len(),
            LEAF_MAX_BLOCKS
        );

        // Above LEAF_MAX_BLOCKS promotes to IDRN v1 tree (tree == true).
        let mut large: Vec<Block> = (0..LEAF_MAX_BLOCKS * 2 + 5)
            .map(|i| {
                sample_block(
                    u8::try_from(i % 251).expect("byte"),
                    5,
                    i % 2 == 0,
                    Some(i64::try_from(i).expect("ts")),
                )
            })
            .collect();
        let root1 = write_tree(&mut store, &large, codec::DEFAULT).expect("tree write 1");
        assert!(root1.tree);
        assert_eq!(root1.count, large.len());
        assert_eq!(root1.rows, large.len() * 5);
        assert!(!root1.all_binary);
        let decoded = read_all(&store, &root1).expect("tree read");
        assert_eq!(decoded.len(), large.len());
        for (got, want) in decoded.iter().zip(&large) {
            assert_eq!(got.name, want.name);
        }

        // Mutating one block in the last leaf reuses unchanged leaf objects.
        let before_objs = store.0.len();
        let last = large.len() - 1;
        large[last] = sample_block(0xff, 7, true, Some(9999));
        let root2 = write_tree(&mut store, &large, codec::DEFAULT).expect("tree write 2");
        assert!(root2.tree);
        assert_ne!(root1.name, root2.name);
        // Only the modified leaf + new root node should be added (2 objects).
        assert_eq!(store.0.len() - before_objs, 2);

        // GC collect_live captures internal node + all reachable leaves.
        let mut live = super::super::Set::new();
        collect_live(&store, &root2, &mut live).expect("collect");
        assert!(live.contains(&root2.name));
        // 1 internal root + 3 leaves = 4 live dir-* objects.
        assert_eq!(live.len(), 4);
    }
}
