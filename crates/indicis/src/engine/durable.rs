//! Copy-on-write ranked index. Each generation names a complete set of blocks.
use super::{
    Arc, Deserialize, Error, Index, Key, Map, Record, Request, Results, Serialize, Set, Weights,
};

use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use zeroize::Zeroizing;
mod backend;
pub use backend::{
    PackCompaction, PackCompactionStep, cluster_keys, compact_packs, compact_packs_step,
    replicate_pack,
};
pub(super) mod binary;
mod bulk;
pub use bulk::*;
mod catalogue;
mod cover;
pub use cover::*;
mod codec;
#[cfg(feature = "providers")]
mod ranked_codec;
#[cfg(feature = "providers")]
pub use ranked_codec::RankedCodec;
mod direct;
pub use direct::*;
mod directory;
mod fragments;
mod maintenance;
mod overlay;
mod placement;
pub use placement::*;
mod partition;
pub use partition::*;
pub mod postings;
mod ranges;
mod resident;
pub use ranges::{
    CheckpointLayout, GroupOptions, GroupPolicy, GroupStats, GroupTicket, GroupWriter,
    PendingEdits, WalBudget, WalReceipt, append_ranges, commit_indexed, commit_ranges,
    commit_ranges_with_leaf_rows, extend_ranges, journal_ranges, log_ranges, pending_edits,
    recover_changed_ranges, recover_ranges, search_pending_ranges,
};
pub use ranges::{
    HeatThresholds, LayoutTrial, PageLayout, RangeHeat, RepackBudget, RepackReport,
    configure_block_rows, configure_compact_columns, configure_pages, import_stream,
    import_stream_with_leaf_rows, range_root, recommend_layout, repack_range,
};
mod routing;
pub use routing::*;
mod pack;
pub use pack::{
    RangeRead, StorageHints, pack_snapshot, snapshot_from_ranges, snapshot_from_ranges_with_budget,
    snapshot_with_range_observer, snapshot_with_read_ahead, storage_hints,
};
mod secondary;
pub use secondary::{IndexOutput, SecondaryFields, build_secondary, build_shards, commit_sharded};
mod snapshot;
pub use snapshot::*;
mod unified;
pub use maintenance::*;
pub use resident::*;
pub use unified::*;
#[cfg(feature = "encrypted")]
mod encrypted;
pub use backend::{FileStore, Storage};
#[cfg(feature = "encrypted")]
pub use encrypted::Encrypted;

const LIMIT: u64 = 64 << 20;
const CHUNK: usize = 1 << 20;
type Rows = Vec<Arc<Record>>;

/// Persistence settings. Zero cache entries disables record retention.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    /// AUTO follows the index preference. Zero stores raw blocks, 1–9 select gzip.
    /// An explicit codec becomes the preference on the next commit or compaction.
    #[serde(
        deserialize_with = "codec::setting",
        skip_serializing_if = "codec::automatic"
    )]
    pub compression: u32,
    /// Maximum decoded blocks retained across searches.
    pub cache_blocks: usize,
}
impl Options {
    /// Follow the committed setting, falling back to the build default.
    pub const AUTO: u32 = codec::AUTO;
    /// Default for new indexes and manifests without a preference.
    pub const DEFAULT_COMPRESSION: u32 = codec::DEFAULT;
    /// Validate an explicit codec and cache size before creating a store.
    /// # Errors
    /// Returns Unavailable for missing codec features and Invalid for bad settings.
    pub const fn validate(self) -> Result<(), Error> {
        if self.cache_blocks > 1024 {
            return Err(Error::Invalid);
        }
        if self.compression == Self::AUTO {
            Ok(())
        } else {
            codec::check(self.compression)
        }
    }
    /// LZ4 blocks. Requires the lz4 feature.
    pub const LZ4: u32 = codec::LZ4;
    /// Zstandard level one. Requires the zstd feature.
    pub const ZSTD: u32 = codec::ZSTD;
}
impl Default for Options {
    fn default() -> Self {
        Self {
            compression: Self::AUTO,
            cache_blocks: 0,
        }
    }
}
/// Atomic batch. Last upsert wins, then deletions take precedence.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Changes {
    /// Complete replacement records.
    pub records: Vec<Record>,
    /// Keys to remove.
    pub delete: Vec<Key>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest: Option<i64>,
    name: String,
    compressed: bool,
    // Older blocks identify their codec only in the object itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codec: Option<u32>,
    #[serde(default)]
    binary: bool,
    // A missing bit proves absence. A positive result still needs exact scoring.
    grams: Vec<u64>,
    count: usize,
}
fn gram(w: &[u8]) -> usize {
    w.iter().fold(0usize, |h, &b| h * 257 + usize::from(b)) % 16384
}
// Compare whole chunks so unrelated texts need just one comparison.
// A partial final chunk is cheap enough to rescan.
fn shared_bytes(left: &[u8], right: &[u8]) -> usize {
    left.as_chunks::<8>()
        .0
        .iter()
        .zip(right.as_chunks::<8>().0)
        .take_while(|(a, b)| a == b)
        .count()
        * 8
}

// The first two bytes before a change can start a new trigram. Skip
// only windows wholly contained in the previously indexed prefix.
fn new_trigrams<'a>(previous: &[u8], next: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
    let skip = shared_bytes(previous, next).saturating_sub(2);
    next[skip..].windows(3)
}
fn fingerprint<'a>(rows: impl Iterator<Item = &'a Record>, weights: &Weights) -> Vec<u64> {
    let mut bits = vec![0; 256];
    let mut previous: &[u8] = &[];
    for row in rows {
        for key in weights.fields.keys() {
            if let Some(value) = if key == "text" {
                Some(&row.text)
            } else {
                row.fields.get(key)
            } {
                for w in new_trigrams(previous, value.as_bytes()) {
                    let bit = gram(w);
                    bits[bit / 64] |= 1 << (bit % 64);
                }
                previous = value.as_bytes();
            }
        }
    }
    bits
}
fn grams_possible(grams: &[u64], q: &Request, w: &Weights) -> bool {
    if q.subsequence
        || q.syntax
        || q.vector.is_some()
        || q.analyser.is_some()
        || w.policy
            .as_ref()
            .is_some_and(|p| p.values().any(|f| f.analyser.is_some()))
    {
        return true;
    }
    q.text
        .split_whitespace()
        .flat_map(|s| s.as_bytes().windows(3))
        .all(|s| {
            let bit = gram(s);
            grams[bit / 64] & (1 << (bit % 64)) != 0
        })
}

impl Block {
    fn validate(&self) -> Result<(), Error> {
        if !valid_block(&self.name)
            || self.grams.len() != 256
            || self.count == 0
            || (self.binary && self.count > binary::ROWS)
        {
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

    fn possible(&self, q: &Request, w: &Weights) -> bool {
        grams_possible(&self.grams, q, w)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compression: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "catalog")]
    catalogue: Option<catalogue::Catalogue>,
    version: u8,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    ranges: Map<u64, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    splits: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summaries: Option<Map<u64, Vec<u64>>>,
    generation: u64,
    weights: Weights,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    blocks: Map<u64, Vec<Block>>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    directory: Map<u64, directory::DirEntry>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    postings: Map<u64, postings::PostingEntry>,
}

#[cfg(test)]
fn bucket(ns: &str, id: &str) -> u64 {
    routing::hash(ns, id) & 31
}
fn object(data: &[u8]) -> String {
    crate::digest_path("block-", &Sha256::digest(data), "")
}
fn content_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
fn valid_block(name: &str) -> bool {
    content_name(name, "block-")
}
fn generation(n: u64) -> String {
    format!("commit-{n}")
}
fn versions(store: &impl Storage) -> Result<Vec<u64>, Error> {
    let mut out = Vec::new();
    for name in store.list()? {
        if let Some(v) = name.strip_prefix("commit-") {
            let n = v.parse::<u64>().map_err(|_| Error::Invalid)?;
            if n == 0 || generation(n) != name {
                return Err(Error::Invalid);
            }
            out.push(n);
        }
    }
    out.sort_unstable();
    Ok(out)
}
fn paged_root(store: &impl Storage, n: u64) -> Result<Manifest, Error> {
    decode_root(&store.get(&generation(n))?, n)
}
fn manifest_root(store: &impl Storage, n: u64) -> Result<Manifest, Error> {
    let bytes = store.get(&generation(n))?;
    ranges::expand(decode_root(&bytes, n)?, |name| store.get(name))
}

fn decode_root(bytes: &[u8], n: u64) -> Result<Manifest, Error> {
    let m = parse_root(bytes)?;
    if m.generation != n {
        return Err(Error::Invalid);
    }
    Ok(m)
}
fn parse_root(bytes: &[u8]) -> Result<Manifest, Error> {
    codec::check_size(bytes.len())?;
    let (hash, data) = bytes.split_at_checked(32).ok_or(Error::Invalid)?;
    if Sha256::digest(data)[..] != *hash {
        return Err(Error::Invalid);
    }
    let m: Manifest = serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
    if m.generation == 0 {
        return Err(Error::Invalid);
    }
    m.validate_routing()?;
    ranges::validate(&m)?;
    if let Some(summaries) = &m.summaries
        && (m.version < 2
            || summaries.len() != m.directory.len()
            || summaries
                .iter()
                .any(|(slot, bits)| bits.len() != 256 || !m.directory.contains_key(slot)))
    {
        return Err(Error::Invalid);
    }
    match m.version {
        1 => {
            if !m.directory.is_empty() {
                return Err(Error::Invalid);
            }
        }
        2..=4 => {
            if !m.blocks.is_empty() {
                return Err(Error::Invalid);
            }
            for entry in m.directory.values() {
                entry.validate()?;
            }
        }
        _ => return Err(Error::Invalid),
    }
    if let Some(level) = m.compression {
        codec::check(level)?;
    }
    Index::new(m.weights.clone())?;
    Ok(m)
}
/// Verify and visit every primary record of a pinned plaintext generation,
/// including immutable sources that cannot list objects.
///
/// Only use with a trusted snapshot and an unrestricted visitor. As with
/// [`Database::walk_records`], directory metadata is hydrated and an error can
/// follow earlier callbacks. Publish derived output only after success.
///
/// # Errors
/// Rejects invalid data, cancellation and storage errors.
pub fn walk_snapshot<S: Storage>(
    store: S,
    expected: u64,
    cancel: impl Fn() -> bool,
    visit: impl FnMut(&Record) -> Result<(), Error>,
) -> Result<usize, Error> {
    if expected == 0 {
        return Err(Error::Invalid);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    let head = paged_root(&store, expected)?;
    Database::from_manifest(store, head, Options::default()).walk_records(expected, cancel, visit)
}

fn manifest(store: &impl Storage, n: u64) -> Result<Manifest, Error> {
    hydrate(store, manifest_root(store, n)?)
}

fn hydrate(store: &impl Storage, mut m: Manifest) -> Result<Manifest, Error> {
    if m.version >= 2 {
        for (&slot, entry) in &m.directory {
            m.blocks.insert(slot, directory::read_all(store, entry)?);
        }
    }
    for block in m.blocks.values().flatten() {
        block.validate()?;
    }
    if let Some(summaries) = &m.summaries
        && m.blocks
            .iter()
            .any(|(slot, blocks)| summaries.get(slot) != Some(&partition::summary(blocks)))
    {
        return Err(Error::Invalid);
    }
    for p in m.postings.values() {
        p.validate()?;
    }
    if let Some(c) = &m.catalogue {
        c.validate(&m)?;
    }
    Ok(m)
}
fn publish_paged(
    store: &mut impl Storage,
    m: &Manifest,
    previous: Option<&Manifest>,
    compression: u32,
) -> Result<Map<u64, directory::DirEntry>, Error> {
    let mut root = Manifest {
        compression: m.compression,
        catalogue: m.catalogue.clone(),
        ranges: Map::new(),
        version: m.version.max(2),
        splits: m.splits.clone(),
        summaries: m.summaries.clone(),
        generation: m.generation,
        weights: m.weights.clone(),
        blocks: Map::new(),
        directory: Map::new(),
        postings: m.postings.clone(),
    };
    for (&slot, blocks) in &m.blocks {
        if blocks.is_empty() {
            continue;
        }
        if let Some(old) = previous
            && let Some(entry) = old.directory.get(&slot)
            && m.directory.get(&slot) == Some(entry)
            && old.blocks.get(&slot) == Some(blocks)
        {
            root.directory.insert(slot, entry.clone());
            continue;
        }
        let entry = directory::write_tree(store, blocks, compression)?;
        if previous.is_some_and(|old| old.splits != m.splits)
            && directory::read_all(store, &entry)? != *blocks
        {
            return Err(Error::Invalid);
        }
        root.directory.insert(slot, entry);
    }
    if root.version == 4 {
        let compact = ranges::pack(store, &root, &|| false)?;
        publish(store, &compact)?;
    } else {
        publish(store, &root)?;
    }
    Ok(root.directory)
}
fn publish(store: &mut impl Storage, m: &Manifest) -> Result<(), Error> {
    store.create(&generation(m.generation), &encode_root(m)?)
}
fn encode_root(m: &Manifest) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut bytes = Zeroizing::new(vec![0; 32]);
    serde_json::to_writer(&mut *bytes, m).map_err(|_| Error::Invalid)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Error::Limit);
    }
    let hash = Sha256::digest(&bytes[32..]);
    bytes[..32].copy_from_slice(&hash);
    Ok(bytes)
}

fn read_block(store: &impl Storage, block: &Block) -> Result<Zeroizing<Vec<u8>>, Error> {
    decode_block(store, block, store.get(&block.name)?)
}
fn decode_block(
    store: &impl Storage,
    block: &Block,
    data: Zeroizing<Vec<u8>>,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    codec::check_size(data.len())?;
    if store.block_id(&data) != block.name {
        return Err(Error::Invalid);
    }
    if block.compressed {
        codec::decode(&data)
    } else {
        Ok(data)
    }
}
fn decode(raw: &[u8], block: &Block) -> Result<Rows, Error> {
    let records: Vec<Record> = if block.binary {
        binary::Page::open(raw, block.count)?.records()?
    } else {
        serde_json::from_slice(raw).map_err(|_| Error::Invalid)?
    };
    if records.len() != block.count {
        return Err(Error::Invalid);
    }
    Ok(records.into_iter().map(Arc::new).collect())
}

/// Ranked snapshot backed by immutable objects. Keep the storage lease exclusive.
pub struct Database<S: Storage> {
    store: S,
    head: Manifest,
    options: Options,
    cache: Cache,
    write_keys: WriteKeys,
    lease: Arc<()>,
    owner: Arc<()>,
}
impl<S: Storage> Database<S> {
    /// Effective codec for the next write, including any open-time override.
    #[must_use]
    pub const fn compression(&self) -> u32 {
        if self.options.compression == Options::AUTO {
            match self.head.compression {
                Some(level) => level,
                None => codec::DEFAULT,
            }
        } else {
            self.options.compression
        }
    }
    /// Initialise an empty store at generation one.
    /// # Errors
    /// Rejects existing commits, invalid settings or publication failure.
    pub fn create(store: S, weights: Weights, options: Options) -> Result<Self, Error> {
        Self::import(store, weights, options, Vec::new())
    }
    /// Publish initial records in a single generation.
    /// # Errors
    /// Fails before publication on invalid records or an existing store.
    pub fn import(
        store: S,
        weights: Weights,
        options: Options,
        records: Vec<Record>,
    ) -> Result<Self, Error> {
        options.validate()?;
        if !versions(&store)?.is_empty() {
            return Err(Error::Cancelled);
        }
        Index::new(weights.clone())?;
        let head = Manifest {
            compression: None,
            catalogue: None,
            version: 1,
            ranges: Map::new(),
            splits: vec![],
            summaries: None,
            generation: 0,
            weights,
            blocks: Map::new(),
            directory: Map::new(),
            postings: Map::new(),
        };
        let mut db = Self {
            store,
            head,
            options,
            cache: Cache::default(),
            write_keys: WriteKeys::default(),
            lease: Arc::new(()),
            owner: Arc::new(()),
        };
        db.apply(Changes {
            records,
            delete: Vec::new(),
        })?;
        Ok(db)
    }
    fn from_manifest(store: S, head: Manifest, options: Options) -> Self {
        Self {
            store,
            head,
            options,
            cache: Cache::default(),
            write_keys: WriteKeys::default(),
            lease: Arc::new(()),
            owner: Arc::new(()),
        }
    }
    /// Reload the latest root manifest without hydrating directory pages.
    /// Returns `Ok(None)` when already at the latest generation.
    pub(super) fn reload_root(
        &mut self,
        lease: Option<&mut backend::ReaderLease>,
    ) -> Result<Option<u64>, Error> {
        let latest = self.store.latest_generation()?;
        if latest == self.generation() {
            return Ok(None);
        }
        let next = paged_root(&self.store, latest)?;
        if let Some(lease) = lease {
            // A writer may have advanced and collected the candidate while
            // we read its manifest. Pin it before checking it is still head.
            // Failure leaves the old root and lease intact.
            let pin = lease.successor(self.generation(), latest)?;
            if self.store.latest_generation()? != latest {
                return Err(Error::Unavailable);
            }
            *lease = pin;
        }
        self.head = next;
        self.clear_cache();
        Ok(Some(latest))
    }
    /// Publish directory pages while preserving the current routing map.
    /// # Errors
    /// Rejects stale generations, invalid descriptors or storage failures.
    pub fn publish_directory(&mut self, expected: u64) -> Result<u64, Error> {
        self.check(expected)?;
        let mut next = self.head.clone();
        next.version = next.version.max(2);
        self.advance(next)
    }
    /// Open the latest committed generation. Unpublished objects are ignored.
    /// # Errors
    /// Rejects invalid or missing manifests. Never silently rolls back.
    pub fn open(store: S, options: Options) -> Result<Self, Error> {
        options.validate()?;
        let latest = versions(&store)?.pop().ok_or(Error::Unavailable)?;
        let head = manifest(&store, latest)?;
        Ok(Self::from_manifest(store, head, options))
    }
    /// Republish a verified retained snapshot even if the latest manifest is
    /// damaged. The caller must authorise both generation numbers.
    /// # Errors
    /// Rejects an unexpected head, newer targets and incomplete snapshots.
    pub fn recover(store: S, options: Options, expected: u64, target: u64) -> Result<Self, Error> {
        options.validate()?;
        if versions(&store)?.last() != Some(&expected) || target >= expected {
            return Err(Error::Cancelled);
        }
        let prior = manifest(&store, target)?;
        let mut db = Self {
            store,
            head: prior.clone(),
            options,
            cache: Cache::default(),
            write_keys: WriteKeys::default(),
            lease: Arc::new(()),
            owner: Arc::new(()),
        };
        db.verify_manifest(&prior)?;
        db.head.generation = expected;
        db.advance(prior)?;
        Ok(db)
    }
    /// Current durable generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.head.generation
    }
    /// List committed generation numbers.
    /// # Errors
    /// Fails on an incomplete or invalid listing.
    pub fn snapshots(&self) -> Result<Vec<u64>, Error> {
        versions(&self.store)
    }
    /// Release all cached record references.
    pub fn clear_cache(&mut self) {
        self.store.clear_cache();
        self.cache = Cache::default();
    }
    fn check(&self, expected: u64) -> Result<(), Error> {
        if self.generation() != expected || self.snapshots()?.last() != Some(&expected) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
    fn load(&mut self, b: &Block) -> Result<Rows, Error> {
        let raw = self.cache.get(&self.store, b, self.options.cache_blocks)?;
        decode(&raw, b)
    }
    fn view(&mut self, m: &Manifest, queries: &[Request]) -> Result<Index, Error> {
        self.view_until(m, queries, &|| false)
    }
    fn view_until(
        &mut self,
        m: &Manifest,
        queries: &[Request],
        cancel: &impl Fn() -> bool,
    ) -> Result<Index, Error> {
        let mut index = Index::new(m.weights.clone())?;
        self.visit_checked(m, queries, 512 << 20, cancel, |_, r| {
            if Arc::make_mut(&mut index.data)
                .entry(r.namespace.clone())
                .or_default()
                .insert(r.id.clone(), r)
                .is_some()
            {
                return Err(Error::Invalid);
            }
            Ok(())
        })?;
        index.generation = m.generation;
        index.epoch.store(m.generation, super::Ordering::Release);
        Ok(index)
    }

    /// Visit every live record in storage order for a fully authorised administrator.
    ///
    /// This exposes all fields, irrespective of search projection permissions.
    /// Discard staged output on any error, including a late verification failure.
    /// Memory includes manifest metadata and exact keys for one partition.
    ///
    /// # Errors
    /// Rejects stale generations, corruption and cancellation. Propagates visitor errors.
    pub fn walk_records(
        &mut self,
        expected: u64,
        cancel: impl Fn() -> bool,
        visit: impl FnMut(&Record) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        if expected != self.generation() {
            return Err(Error::Expired);
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        self.clear_cache();
        let root = manifest(&self.store, expected)?;
        self.walk_manifest(&root, &cancel, visit)
    }

    fn verify_manifest(&mut self, m: &Manifest) -> Result<usize, Error> {
        self.walk_manifest(m, &|| false, |_| Ok(()))
    }

    // Records are checked against their deterministic bucket before visiting.
    // Equal keys cannot cross buckets, so retain exact keys for only one slot.
    fn walk_manifest(
        &mut self,
        m: &Manifest,
        cancel: &impl Fn() -> bool,
        mut visit: impl FnMut(&Record) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        Index::new(m.weights.clone())?;
        let mut keys = std::collections::HashSet::new();
        let mut current = None;
        let mut count = 0;
        self.visit_checked(m, &[], usize::MAX, cancel, |slot, r| {
            if current != Some(slot) {
                keys.clear();
                current = Some(slot);
            }
            if !keys.insert((r.namespace.clone(), r.id.clone())) {
                return Err(Error::Invalid);
            }
            visit(&r)?;
            count += 1;
            Ok(())
        })?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(count)
    }
    fn visit_checked(
        &mut self,
        m: &Manifest,
        queries: &[Request],
        mut bytes_left: usize,
        cancel: &impl Fn() -> bool,
        mut visit: impl FnMut(u64, Arc<Record>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut visited = 0usize;
        for q in queries {
            q.plan_for(&m.weights)?;
        }
        for (slot, blocks) in &m.blocks {
            for b in blocks {
                if !queries.is_empty() && !queries.iter().any(|q| b.possible(q, &m.weights)) {
                    continue;
                }
                if cancel() {
                    return Err(Error::Cancelled);
                }
                visited = visited.checked_add(b.count).ok_or(Error::Limit)?;
                let raw = self.cache.get(&self.store, b, self.options.cache_blocks)?;
                if !queries.is_empty() {
                    bytes_left = bytes_left
                        .checked_sub(binary::materialised_size(&raw)?)
                        .ok_or(Error::Limit)?;
                }
                let rows = decode(&raw, b)?;
                if b.latest
                    .is_some_and(|t| rows.iter().map(|r| r.time).max() != Some(t))
                    || fingerprint(rows.iter().map(AsRef::as_ref), &m.weights) != b.grams
                {
                    return Err(Error::Invalid);
                }
                for r in rows {
                    m.weights.check_record(&r)?;
                    if m.route(&r.namespace, &r.id) != *slot {
                        return Err(Error::Invalid);
                    }
                    visit(*slot, r)?;
                }
            }
        }
        if queries.is_empty() {
            self.check_catalogue(m)?;
        }
        Ok(())
    }
    /// Search the current generation with application access checks.
    /// # Errors
    /// Rejects unavailable candidate blocks and invalid requests.
    pub fn search(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Results, Error> {
        self.search_until(q, allow, || false)
    }
    /// Cancel before reading another block or returning a result.
    /// # Errors
    /// Returns Cancelled or any underlying search error.
    pub fn search_until(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        if self.direct(q) {
            return self.literal(q, allow, cancel);
        }
        self.view_until(&self.head.clone(), std::slice::from_ref(q), &cancel)?
            .search_until(q, allow, cancel)
    }
    /// Inspect the number of candidate blocks without loading any records.
    /// # Errors
    /// Rejects invalid queries and unsupported replication floors.
    pub fn explain(&self, q: &Request) -> Result<StoragePlan, Error> {
        let mut index = Index::new(self.head.weights.clone())?;
        index.generation = self.generation();
        index
            .epoch
            .store(index.generation, super::Ordering::Release);
        let query = index.explain(q)?;
        let blocks = self.head.blocks.values().flatten();
        Ok(StoragePlan {
            query,
            direct: self.direct(q),
            blocks: blocks.clone().count(),
            candidates: blocks.filter(|b| b.possible(q, &self.head.weights)).count(),
        })
    }
    /// Share candidate block reads and row access checks across requests.
    /// # Errors
    /// Rejects invalid batches and unreadable candidate blocks.
    pub fn search_batch(
        &mut self,
        queries: &[Request],
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Vec<Results>, Error> {
        self.search_batch_until(queries, allow, || false)
    }
    /// Execute a batch with cooperative cancellation. No partial results escape.
    /// # Errors
    /// Returns the same errors as `search_batch`, including `Error::Cancelled`.
    pub fn search_batch_until(
        &mut self,
        queries: &[Request],
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Results>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        super::validate_batch(queries)?;
        if queries.is_empty() {
            return Ok(Vec::new());
        }
        let head = self.head.clone();
        let scratch = std::env::temp_dir();
        let mut runs = queries
            .iter()
            .map(|q| {
                if !q.minimum_revisions.is_empty() {
                    return Err(Error::Unavailable);
                }
                Ok((
                    q.plan_for(&head.weights)?,
                    super::runs::Ranking::new(
                        &scratch,
                        (32 << 20) / queries.len(),
                        q,
                        &head.weights,
                        q.offset,
                    ),
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let mut keys = crate::external::Sort::new(&scratch);
        self.visit_checked(&head, queries, usize::MAX, &cancel, |_, row| {
            if cancel() {
                return Err(Error::Cancelled);
            }
            keys.push(
                (row.namespace.clone(), row.id.clone()),
                row.namespace.len() + row.id.len(),
            )?;
            let active = |q: &Request| {
                q.namespaces
                    .as_ref()
                    .is_none_or(|set| set.contains(&row.namespace))
            };
            if !queries.iter().any(active) || !allow(&row.namespace, &row.id) {
                return Ok(());
            }
            let mut candidates = Vec::new();
            for (q, (plan, run)) in queries.iter().zip(&mut runs) {
                if active(q) {
                    super::Candidate::append(&mut candidates, &row, q, &head.weights, plan)?;
                    if let Some(c) = candidates.pop() {
                        run.push(&c, q, &head.weights)?;
                    }
                }
            }
            Ok(())
        })?;
        let mut previous = None;
        for key in keys.ordered()? {
            let key = key?;
            if previous.as_ref() == Some(&key) {
                return Err(Error::Invalid);
            }
            previous = Some(key);
        }
        queries
            .iter()
            .zip(runs)
            .map(|(q, (plan, run))| {
                run.finish(q, &head.weights, head.generation, q.offset, &plan, &cancel)
            })
            .collect()
    }
    /// Query a retained generation without changing the head.
    /// # Errors
    /// Rejects missing, corrupt or retired snapshots.
    pub fn search_at(
        &mut self,
        n: u64,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Results, Error> {
        let m = manifest(&self.store, n)?;
        self.view(&m, std::slice::from_ref(q))?.search(q, allow)
    }
    /// Validate all referenced blocks, bypassing the cache.
    /// # Errors
    /// Rejects damaged data or inconsistent metadata.
    pub fn verify(&mut self) -> Result<usize, Error> {
        self.clear_cache();
        let latest = manifest(&self.store, self.generation())?;
        self.verify_manifest(&latest)
    }
    /// Export the current live data and settings to an authorised caller.
    /// # Errors
    /// Fails if any block cannot be verified.
    pub fn export(&mut self) -> Result<(Weights, Vec<Record>), Error> {
        let index = self.view(&self.head.clone(), &[])?;
        Ok((
            index.weights,
            index
                .data
                .values()
                .flat_map(Map::values)
                .map(|r| (**r).clone())
                .collect(),
        ))
    }
    // Estimated row sizes omit dictionary growth, JSON escaping and codec
    // overhead. Retry only sizing errors before any backend operation.
    fn pack_chunk(
        &mut self,
        slot: u64,
        chunks: &mut Vec<Block>,
        rows: &[&Record],
        monitor: Option<&ranges::Monitor>,
    ) -> Result<(), Error> {
        match self.encode_chunk(rows, monitor) {
            Ok(data) => chunks.push(self.put_chunk(slot, rows, &data)?),
            Err(Error::Limit) if rows.len() > 1 => {
                let (a, b) = rows.split_at(rows.len() / 2);
                self.pack_chunk(slot, chunks, a, monitor)?;
                self.pack_chunk(slot, chunks, b, monitor)?;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
    #[cfg(test)]
    fn write_chunk(&mut self, rows: &[&Record]) -> Result<Block, Error> {
        let first = rows.first().ok_or(Error::Invalid)?;
        let slot = self.head.route(&first.namespace, &first.id);
        self.put_chunk(slot, rows, &self.encode_chunk(rows, None)?)
    }
    fn encode_chunk(
        &self,
        rows: &[&Record],
        monitor: Option<&ranges::Monitor>,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let level = self.compression();
        let compact = self.store.compact_columns()?;
        let Some(m) = monitor else {
            return codec::encode(binary::encode_columns(rows, compact)?, level);
        };
        let start = std::time::Instant::now();
        let raw = binary::encode_columns(rows, compact)?;
        m.add(start, |s| &mut s.encode_ns);
        m.count(raw.len() as u64, |s| &mut s.leaf_encoded_bytes);
        let start = std::time::Instant::now();
        let result = codec::encode(raw, level);
        m.add(start, |s| &mut s.codec_ns);
        result
    }
    fn put_chunk(&mut self, slot: u64, rows: &[&Record], data: &[u8]) -> Result<Block, Error> {
        let level = self.compression();
        let name = self.store.block_id(data);
        if let Err(err) = self.store.create(&name, data)
            && (err != Error::AlreadyExists || self.store.get(&name)?.as_slice() != data)
        {
            return Err(err);
        }
        self.write_keys.remember(&name, slot, rows);
        Ok(Block {
            latest: rows.first().map(|r| r.time),
            name,
            count: rows.len(),
            compressed: level != 0,
            codec: Some(level),
            binary: true,
            grams: fingerprint(rows.iter().copied(), &self.head.weights),
        })
    }

    fn rewrite(&mut self, slot: u64, changes: Changes) -> Result<Vec<Block>, Error> {
        let mut live = Map::new();
        let mut chunks = Vec::new();
        let blocks = self.head.blocks.get(&slot).cloned().unwrap_or_default();
        let mut pending = Set::new();
        if !blocks.is_empty() {
            pending.extend(
                changes
                    .records
                    .iter()
                    .map(|r| (r.namespace.clone(), r.id.clone())),
            );
            pending.extend(
                changes
                    .delete
                    .iter()
                    .map(|k| (k.namespace.clone(), k.id.clone())),
            );
        }
        let compact = pending.is_empty();
        let probes: std::collections::HashSet<_> = pending
            .iter()
            .map(|(ns, id)| self.write_keys.digest(ns, id))
            .collect();
        // Keep newly learned keys private until the whole bucket passes the
        // routing and duplicate checks, including a retry after a failed read.
        let mut learned = Vec::new();
        let mut learned_rows = 0;
        for (i, b) in blocks.iter().enumerate() {
            let reusable = !compact && i + 1 < blocks.len();
            if reusable && self.write_keys.disjoint(&b.name, slot, &probes) {
                chunks.push(b.clone());
                continue;
            }
            let rows = self.load(b)?;
            let mut rewrite = compact;
            let keys: Vec<_> = rows
                .iter()
                .map(|r| (r.namespace.clone(), r.id.clone()))
                .collect();
            for key in &keys {
                rewrite |= pending.remove(key);
            }
            // Pack inserts into the tail to avoid one new block per small commit.
            rewrite |= i + 1 == blocks.len() && !pending.is_empty() && !changes.records.is_empty();
            if rewrite {
                // Evict before packing replacements. A failed publication can
                // only cause an extra exact read on retry, never a false skip.
                self.write_keys.forget(&b.name);
            } else {
                if reusable
                    && !self.write_keys.blocks.contains_key(&b.name)
                    && self
                        .write_keys
                        .fits(learned.len() + 1, learned_rows + keys.len())
                {
                    let hashes: Box<[_]> = keys
                        .iter()
                        .map(|(ns, id)| self.write_keys.digest(ns, id))
                        .collect();
                    learned_rows += hashes.len();
                    learned.push((b.name.clone(), BlockKeys { slot, hashes }));
                }
                chunks.push(b.clone());
            }
            for (r, key) in rows.into_iter().zip(keys) {
                self.head.weights.check_record(&r)?;
                if self.head.route(&r.namespace, &r.id) != slot
                    || live.insert(key, rewrite.then_some(r)).is_some()
                {
                    return Err(Error::Invalid);
                }
            }
        }
        self.write_keys.count += learned_rows;
        self.write_keys.blocks.extend(learned);
        drop(pending);
        for r in changes.records {
            live.insert((r.namespace.clone(), r.id.clone()), Some(Arc::new(r)));
        }
        for k in changes.delete {
            live.remove(&(k.namespace, k.id));
        }
        // The newest page is an independent authenticated object. Older pages
        // stay large to preserve compression and bound directory growth.
        let sorted: Vec<_> = live.values().flatten().map(AsRef::as_ref).collect();
        self.pack_rows(
            slot,
            &mut chunks,
            sorted,
            compact || blocks.is_empty(),
            None,
            &mut ranges::Reuse::default(),
        )?;
        Ok(chunks)
    }
    fn pack_rows(
        &mut self,
        slot: u64,
        chunks: &mut Vec<Block>,
        mut sorted: Vec<&Record>,
        compact: bool,
        monitor: Option<&ranges::Monitor>,
        reuse: &mut ranges::Reuse,
    ) -> Result<(), Error> {
        if sorted.is_empty() {
            return Ok(());
        }
        // A v4 head can also be rewritten by a bucket writer or compactor
        // without passing through the range writer's pre-grouping.
        let cap = self.store.block_row_limit()?;
        if !(1..=binary::ROWS).contains(&cap) {
            return Err(Error::Invalid);
        }
        let mut pack = |part: &[&Record]| {
            if let Some((block, decoded)) = reuse.take(part) {
                if let Some(m) = monitor {
                    m.count(1, |s| &mut s.reused_blocks);
                    m.count(decoded, |s| &mut s.leaf_reused_decoded_bytes);
                }
                chunks.push(block);
                Ok(())
            } else {
                self.pack_chunk(slot, chunks, part, monitor)
            }
        };
        sorted.sort_unstable_by(|a, b| {
            b.time
                .cmp(&a.time)
                .then_with(|| a.namespace.cmp(&b.namespace))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut capacity = if sorted.len() >= 512 && (compact || sorted.len() >= binary::ROWS) {
            64.min(cap)
        } else {
            cap
        };
        let mut part = Vec::new();
        let mut size = 2;
        for row in sorted {
            let length = binary::estimated_size(row);
            if !part.is_empty() && (size + length >= CHUNK || part.len() >= capacity) {
                pack(&part)?;
                capacity = cap;
                part.clear();
                size = 2;
            }
            part.push(row);
            size += length;
        }
        if !part.is_empty() {
            pack(&part)?;
        }
        Ok(())
    }
    fn advance(&mut self, mut next: Manifest) -> Result<u64, Error> {
        next.generation = self.generation().checked_add(1).ok_or(Error::Limit)?;
        // An ambiguous publication must also invalidate previously issued views.
        self.lease = Arc::new(());
        if next.summaries.is_some() {
            next.summaries = Some(
                next.blocks
                    .iter()
                    .map(|(&id, blocks)| (id, partition::summary(blocks)))
                    .collect(),
            );
        }
        if next.version >= 2 {
            let compression = self.compression();
            next.directory = publish_paged(&mut self.store, &next, Some(&self.head), compression)?;
        } else {
            next.directory.clear();
            publish(&mut self.store, &next)?;
        }
        self.head = next;
        self.clear_cache();
        Ok(self.generation())
    }

    /// Atomically publish all edits against an expected generation.
    /// # Errors
    /// Rejects stale writes and invalid records. Reopen after uncertain I/O.
    pub fn commit(&mut self, expected: u64, changes: Changes) -> Result<u64, Error> {
        self.check(expected)?;
        self.apply(changes)
    }
    fn apply(&mut self, changes: Changes) -> Result<u64, Error> {
        let inserted = changes.records.len();
        let mut touched = Map::<u64, Changes>::new();
        for r in changes.records {
            self.head.weights.check_record(&r)?;
            touched
                .entry(self.head.route(&r.namespace, &r.id))
                .or_default()
                .records
                .push(r);
        }
        for key in changes.delete {
            if key.namespace.is_empty()
                || key.id.is_empty()
                || key.namespace.len() > 256
                || key.id.len() > 1024
            {
                return Err(Error::Invalid);
            }
            touched
                .entry(self.head.route(&key.namespace, &key.id))
                .or_default()
                .delete
                .push(key);
        }
        let mut next = self.head.clone();
        next.compression = Some(self.compression());
        for (slot, delta) in touched {
            let blocks = self.rewrite(slot, delta)?;
            if blocks.is_empty() {
                next.blocks.remove(&slot);
            } else {
                next.blocks.insert(slot, blocks);
            }
            // Invalidate any stale posting segment for the modified bucket.
            next.postings.remove(&slot);
        }
        let total = next
            .blocks
            .values()
            .flatten()
            .try_fold(0usize, |n, b| n.checked_add(b.count))
            .ok_or(Error::Limit)?;
        next.catalogue = None;
        if inserted >= 1024 && inserted >= total / 8 {
            self.summarise(&mut next)?;
        }
        self.advance(next)
    }
    /// Rewrite all live buckets with the selected compression.
    /// # Errors
    /// Rejects stale generations and damaged blocks.
    pub fn compact(&mut self, expected: u64) -> Result<u64, Error> {
        self.check(expected)?;
        let mut next = self.head.clone();
        next.compression = Some(self.compression());
        for (slot, blocks) in &mut next.blocks {
            *blocks = self.rewrite(*slot, Changes::default())?;
        }
        // Even identical primary blocks can sit under a directory that
        // requires a codec the target reader cannot load.
        next.directory
            .retain(|_, entry| entry.codec == next.compression);
        next.postings.clear();
        self.summarise(&mut next)?;
        self.advance(next)
    }
    /// Validate and republish a retained snapshot as a new generation.
    /// # Errors
    /// Rejects unavailable snapshots and stale writes.
    pub fn rollback(&mut self, expected: u64, target: u64) -> Result<u64, Error> {
        self.check(expected)?;
        let prior = manifest(&self.store, target)?;
        self.clear_cache();
        self.verify_manifest(&prior)?;
        self.advance(prior)
    }
    /// Count or explicitly remove old manifests and unreachable data, keeping
    /// at least the latest generation. Retirement precedes object deletion.
    /// # Errors
    /// Refuses zero retention, stale writes and malformed retained manifests.
    pub fn collect(&mut self, expected: u64, keep: usize, apply: bool) -> Result<usize, Error> {
        if apply && Arc::strong_count(&self.owner) > 1 {
            return Err(Error::Unavailable);
        }
        self.check(expected)?;
        if keep == 0 {
            return Err(Error::Invalid);
        }
        let versions = self.snapshots()?;
        let leased: Set<u64> = self.store.leased_generations()?.into_iter().collect();
        let split = versions.len().saturating_sub(keep);
        let mut old = Vec::new();
        let mut retained = Vec::new();
        for (idx, &v) in versions.iter().enumerate() {
            if idx >= split || leased.contains(&v) {
                retained.push(v);
            } else {
                old.push(v);
            }
        }
        let mut live = Set::new();
        for &n in &retained {
            let bytes = self.store.get(&generation(n))?;
            let root = ranges::expand(decode_root(&bytes, n)?, |name| {
                live.insert(name.to_owned());
                self.store.get(name)
            })?;
            let m = hydrate(&self.store, root)?;
            if apply {
                self.clear_cache();
                self.verify_manifest(&m)?;
            }
            if let Some(name) = m.catalogue.and_then(|c| c.ids) {
                live.insert(name);
            }
            for entry in m.directory.values() {
                directory::collect_live(&self.store, entry, &mut live)?;
            }
            for entry in m.postings.into_values() {
                if (m.weights.fields.len() != 1 || !m.weights.fields.contains_key("text"))
                    && let Some(segment) = postings::weighted::Segment::read(&self.store, &entry)?
                {
                    segment.retain_pages(&mut live);
                    segment.visit_runs(
                        None,
                        |name| {
                            live.insert(name.to_owned());
                            self.store.get(name)
                        },
                        |_| true,
                    )?;
                }
                live.insert(entry.name);
            }
            live.extend(m.blocks.into_values().flatten().map(|b| b.name));
        }
        let objects = self.store.list()?;
        // A staged segment can outlive a failed descriptor publication. Never
        // reclaim journal objects while either recovery fence is present.
        let retired = !objects
            .iter()
            .any(|name| matches!(name.as_str(), ranges::LOG | ranges::PENDING));
        let unused: Vec<_> = objects
            .into_iter()
            .filter(|name| {
                ((retired && ranges::journal_object(name))
                    || valid_block(name)
                    || ranges::valid(name)
                    || directory::valid_dir(name)
                    || postings::valid_posting(name)
                    || postings::weighted::is_page(name))
                    && !live.contains(name)
            })
            .collect();
        if apply {
            self.store.retire(&old, &unused)?;
            self.clear_cache();
        }
        Ok(old.len() + unused.len())
    }

    /// Build primary IPST or weighted multi-field IMFP posting segments for
    /// every non-empty bucket in the current generation and publish them as a
    /// new generation. Existing stores remain readable without postings.
    ///
    /// Mutating a bucket automatically invalidates only that bucket's posting
    /// entry so stale postings can never cause inaccurate results.
    /// # Errors
    /// Propagates storage, limit, and format errors.
    pub fn publish_postings(&mut self) -> Result<u64, Error> {
        self.publish_segments(None, false)
    }

    /// Publish at most `buckets` missing or outdated segments in one atomic
    /// generation. Repeat with the returned generation until it stops changing.
    /// Unpublished buckets still use exact reads. Mutations invalidate touched
    /// segments, so schedule batches after a write burst to avoid wasted work.
    /// This bounds bucket count, not bytes or latency within a bucket.
    /// # Errors
    /// Rejects zero budgets, stale generations and storage or format failures.
    pub fn publish_postings_batch(&mut self, expected: u64, buckets: usize) -> Result<u64, Error> {
        if buckets == 0 {
            return Err(Error::Invalid);
        }
        self.check(expected)?;
        self.publish_segments(Some(buckets), false)
    }

    /// Opt into IMFP3 for up to `buckets` weighted segments. Repeat until
    /// the generation stops changing. Upgrade readers and maintenance tools first.
    /// # Errors
    /// Rejects primary-only databases, zero budgets, stale generations and I/O errors.
    pub fn publish_weighted_pages(&mut self, expected: u64, buckets: usize) -> Result<u64, Error> {
        if buckets == 0
            || (self.head.weights.fields.len() == 1
                && self.head.weights.fields.contains_key("text"))
        {
            return Err(Error::Invalid);
        }
        self.check(expected)?;
        self.publish_segments(Some(buckets), true)
    }

    fn publish_segments(&mut self, budget: Option<usize>, runs: bool) -> Result<u64, Error> {
        let mut built = 0;
        let mut removed = false;
        let mut next = self.head.clone();
        let compression = self.compression();
        for (&slot, blocks) in &next.blocks {
            if budget == Some(built) {
                break;
            }
            if blocks.is_empty() {
                removed |= next.postings.remove(&slot).is_some();
                continue;
            }
            if self.head.weights.fields.len() != 1 || !self.head.weights.fields.contains_key("text")
            {
                if let Some(entry) = next.postings.get(&slot)
                    && postings::weighted::Segment::read(&self.store, entry)?
                        .is_some_and(|s| if runs { s.runs() } else { s.current() })
                {
                    continue;
                }
                built += 1;
                if runs {
                    let mut builder = postings::weighted::Runs::new(compression);
                    for block in blocks {
                        for row in &self.load(block)? {
                            builder.add(&mut self.store, row, &self.head.weights)?;
                        }
                    }
                    next.postings
                        .insert(slot, builder.publish(&mut self.store)?);
                    continue;
                }
                let mut builder = postings::weighted::Builder::default();
                for block in blocks {
                    for row in &self.load(block)? {
                        builder.add(row, &self.head.weights)?;
                    }
                }
                next.postings
                    .insert(slot, builder.publish(&mut self.store, compression)?);
                continue;
            }
            // Incremental: reuse existing posting segments for unmodified buckets.
            if next.postings.contains_key(&slot) {
                continue;
            }
            let mut lists: Map<String, Vec<postings::Posting>> = Map::new();
            let mut doc_id = 0_u32;
            for block in blocks {
                let rows = self.load(block)?;
                for row in &rows {
                    let mut counts: Map<&str, u32> = Map::new();
                    let mut seen_grams: Set<String> = Set::new();
                    for term in row.text.split_whitespace() {
                        let c = counts.entry(term).or_default();
                        *c = c.saturating_add(1);
                        for win in term.as_bytes().windows(3) {
                            seen_grams.insert(postings::trigram_key(win));
                        }
                    }
                    for (term, tf) in counts {
                        #[allow(clippy::cast_precision_loss)]
                        let score = tf as f32;
                        lists
                            .entry(term.to_owned())
                            .or_default()
                            .push(postings::Posting {
                                doc: doc_id,
                                tf,
                                score,
                            });
                    }
                    for gram_key in seen_grams {
                        lists.entry(gram_key).or_default().push(postings::Posting {
                            doc: doc_id,
                            tf: 1,
                            score: 1.0,
                        });
                    }
                    doc_id = doc_id.checked_add(1).ok_or(Error::Limit)?;
                }
            }
            if doc_id == 0 {
                next.postings.remove(&slot);
                continue;
            }
            let entry =
                postings::write_with_flags(&mut self.store, doc_id, &lists, compression, true)?;
            next.postings.insert(slot, entry);
            built += 1;
        }
        if budget.is_some() && built == 0 && !removed {
            return Ok(self.generation());
        }
        self.advance(next)
    }

    /// Checked variant of [`Self::publish_postings`] verifying the current generation.
    /// # Errors
    /// Rejects stale `expected` generations or propagates storage/format errors.
    pub fn publish_postings_checked(&mut self, expected: u64) -> Result<u64, Error> {
        self.check(expected)?;
        self.publish_postings()
    }
}

/// Block pruning estimate and ranking strategy for one snapshot.
#[derive(Serialize)]
pub struct StoragePlan {
    /// Direct primary-column ranking is available.
    pub direct: bool,
    /// Query strategy.
    pub query: super::QueryPlan,
    /// Total blocks.
    pub blocks: usize,
    /// Blocks requiring exact matching.
    pub candidates: usize,
}

// Ephemeral, per-writer fingerprints. A collision only forces an exact read.
// Bound both payload and map overhead even with many tiny obsolete blocks.
#[derive(Default)]
struct WriteKeys {
    seed: std::collections::hash_map::RandomState,
    blocks: Map<String, BlockKeys>,
    count: usize,
}
struct BlockKeys {
    slot: u64,
    hashes: Box<[u64]>,
}
impl WriteKeys {
    fn digest(&self, ns: &str, id: &str) -> u64 {
        use std::hash::BuildHasher;
        self.seed.hash_one((ns, id))
    }
    fn forget(&mut self, name: &str) {
        if let Some(keys) = self.blocks.remove(name) {
            self.count -= keys.hashes.len();
        }
    }
    fn fits(&self, blocks: usize, rows: usize) -> bool {
        self.blocks.len() + blocks <= 32768 && self.count + rows <= 4_000_000
    }
    fn remember(&mut self, name: &str, slot: u64, rows: &[&Record]) {
        self.forget(name);
        if !self.fits(1, rows.len()) {
            // Cache misses always fall back to reading the block.
            return;
        }
        let hashes = rows
            .iter()
            .map(|r| self.digest(&r.namespace, &r.id))
            .collect();
        self.blocks
            .insert(name.to_owned(), BlockKeys { slot, hashes });
        self.count += rows.len();
    }
    fn disjoint(&mut self, name: &str, slot: u64, probes: &std::collections::HashSet<u64>) -> bool {
        let Some(keys) = self.blocks.get(name) else {
            return false;
        };
        // A split or merge can move an intact block. Validate the new route
        // before reusing its fingerprints, just as for a misplaced reference.
        if keys.slot != slot {
            self.forget(name);
            return false;
        }
        keys.hashes.iter().all(|h| !probes.contains(h))
    }
}

type Bytes = Arc<Zeroizing<Vec<u8>>>;
#[derive(Default)]
struct Cache {
    blocks: VecDeque<(String, Bytes)>,
    size: usize,
}
impl Cache {
    fn get(&mut self, store: &impl Storage, b: &Block, limit: usize) -> Result<Bytes, Error> {
        if let Some((_, raw)) = self.blocks.iter().find(|(name, _)| name == &b.name) {
            return Ok(raw.clone());
        }
        let bytes = Arc::new(read_block(store, b)?);
        if limit != 0 {
            while self.blocks.len() >= limit || self.size + bytes.len() > 256 << 20 {
                let (_, old) = self.blocks.pop_front().ok_or(Error::Limit)?;
                self.size -= old.len();
            }
            self.size += bytes.len();
            self.blocks.push_back((b.name.clone(), bytes.clone()));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod legacy {
    use super::*;
    #[test]
    fn trigram_union_includes_every_boundary_window() {
        let a = b"abcdefghijklmnopqrstuvwxyz0123456789";
        for n in 0..=a.len() {
            for end in [b"".as_slice(), b"Z", b"XYZ"] {
                let b = [&a[..n], end].concat();
                let got = a
                    .windows(3)
                    .chain(new_trigrams(a, &b))
                    .collect::<std::collections::BTreeSet<_>>();
                let want = a
                    .windows(3)
                    .chain(b.windows(3))
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(got, want);
            }
        }
    }
    #[test]
    fn split_chunk_at_row_boundary() {
        let dir = tempfile::tempdir().expect("directory");
        let mut db = Database::create(
            FileStore::open(dir.path()).expect("open"),
            Weights::default(),
            Options::default(),
        )
        .expect("create");
        let rows: Vec<_> = (0..=binary::ROWS)
            .map(|i| Record::new("n", format!("{i:05}"), "repeated"))
            .collect();
        for n in [binary::ROWS - 1, binary::ROWS, binary::ROWS + 1] {
            let mut blocks = Vec::new();
            db.pack_chunk(0, &mut blocks, &rows[..n].iter().collect::<Vec<_>>(), None)
                .expect("pack");
            assert_eq!(blocks.len(), n.div_ceil(binary::ROWS));
            let mut count = 0;
            for block in blocks {
                let decoded = decode(&read_block(&db.store, &block).expect("stored"), &block)
                    .expect("decode");
                for row in decoded {
                    assert_eq!(row.id, rows[count].id);
                    count += 1;
                }
            }
            assert_eq!(count, n);
        }
    }
    #[test]
    fn writer_skips_only_disjoint_blocks() {
        let mut cache = WriteKeys::default();
        let r = Record::new("a", "1", "test");
        let probes = std::collections::HashSet::from([cache.digest("a", "1")]);
        assert!(!cache.disjoint("missing", 0, &probes));
        cache.remember("block", 0, &[&r]);
        assert!(!cache.disjoint("block", 0, &probes));
        let miss = std::collections::HashSet::from([cache.digest("b", "1")]);
        assert!(cache.disjoint("block", 0, &miss));
        assert!(!cache.disjoint("block", 1, &miss));
        assert_eq!(cache.count, 0);
    }
    #[test]
    fn repeated_tail_replacement_tracks_live_keys() {
        let tmp = tempfile::tempdir().expect("dir");
        let mut db = Database::import(
            FileStore::open(tmp.path()).expect("lease"),
            Weights::default(),
            Options::default(),
            vec![],
        )
        .expect("create");
        for i in 0..64 {
            db.commit(
                db.generation(),
                Changes {
                    records: vec![Record::new("a", "id", format!("revision {i}"))],
                    delete: vec![],
                },
            )
            .expect("commit");
            assert_eq!(db.write_keys.count, 1);
            assert_eq!(db.write_keys.blocks.len(), 1);
        }
        assert_eq!(db.verify().expect("verify"), 1);
    }
    #[test]
    fn deleting_one_row_preserves_unaffected_block() {
        let tmp = tempfile::tempdir().expect("dir");
        let rows: Vec<_> = (0..)
            .map(|i| format!("{i:08}"))
            .filter(|id| bucket("a", id) == 0)
            .take(binary::ROWS + 10)
            .map(|id| Record::new("a", id, "cmd"))
            .collect();
        let id = rows[0].id.clone();
        let mut db = Database::import(
            FileStore::open(tmp.path()).expect("lease"),
            Weights::default(),
            Options::default(),
            rows,
        )
        .expect("create");
        let last = db.head.blocks[&0][1].name.clone();
        db.commit(
            1,
            Changes {
                records: vec![],
                delete: vec![Key {
                    namespace: "a".into(),
                    id,
                }],
            },
        )
        .expect("commit");
        assert!(db.head.blocks[&0].iter().any(|b| b.name == last));
        assert_eq!(db.verify().expect("verify"), binary::ROWS + 9);
    }
    #[test]
    fn resident_refresh_rechecks_moved_columns() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("directory");
        configure_compact_columns(dir.path(), true)?;
        let rows = (0..)
            .map(|i| i.to_string())
            .filter(|id| bucket("n", id) == 0)
            .take(12)
            .map(|id| Record::new("n", id, "cached text"))
            .collect();
        let mut db = Database::import(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
            rows,
        )?;
        let mut view = db.resident(|_, _| true)?;
        assert_eq!(db.refresh(&mut view, |_, _| true)?, 1);
        let mut next = db.head.clone();
        let moved = next.blocks.remove(&0).expect("bucket");
        next.blocks.insert(1, moved);
        db.advance(next)?;
        assert!(matches!(db.resident(|_, _| true), Err(Error::Invalid)));
        assert_eq!(db.refresh(&mut view, |_, _| true), Err(Error::Invalid));
        Ok(())
    }

    #[test]
    fn resident_charges_expanded_columns_before_copying() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("directory");
        configure_compact_columns(dir.path(), true)?;
        let rows = (0..)
            .map(|i| i.to_string())
            .filter(|id| bucket("n", id) == 0)
            .take(24)
            .map(|id| {
                let mut row = Record::new("n", id, "repeated");
                row.fields.insert("label".to_owned(), "x".repeat(8192));
                row
            })
            .collect();
        let db = Database::import(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options {
                compression: 0,
                ..Options::default()
            },
            rows,
        )?;
        let block = &db.head.blocks[&0][0];
        let data = read_block(&db.store, block)?;
        let limit = binary::materialised_size(&data)?;
        assert!(limit > data.len());
        assert!(matches!(
            db.resident_budgeted(ResidentOptions::default(), None, limit - 1, |_, _| true),
            Err(Error::Limit)
        ));
        db.resident_budgeted(ResidentOptions::default(), None, limit, |_, _| true)?;
        Ok(())
    }

    #[test]
    fn reopened_writer_checks_the_route_of_shared_blocks() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("directory");
        let open = || FileStore::open(dir.path());
        let mut db = Database::create(open()?, Weights::default(), Options::default())?;
        let ids = |slot| {
            (0..)
                .map(|i| i.to_string())
                .filter(move |id| bucket("n", id) == slot)
        };
        let mut left = ids(0);
        let mut right = ids(1);
        let mut block = |id: String| db.write_chunk(&[&Record::new("n", id, "item")]);
        let shared = block(left.next().expect("shared"))?;
        let left_tail = block(left.next().expect("left tail"))?;
        let right_tail = block(right.next().expect("right tail"))?;
        // Only the first reference is correctly routed. Both references precede a
        // valid tail so that a warmed writer could otherwise skip the second.
        let mut head = db.head.clone();
        head.blocks.insert(0, vec![shared.clone(), left_tail]);
        head.blocks.insert(1, vec![shared, right_tail]);
        db.advance(head)?;
        drop(db);

        let mut db = Database::open(open()?, Options::default())?;
        let miss = |id| Changes {
            records: vec![],
            delete: vec![Key {
                namespace: "n".into(),
                id,
            }],
        };
        db.commit(2, miss(left.next().expect("disjoint left key")))?;
        for id in right.take(2) {
            assert_eq!(db.commit(3, miss(id)), Err(Error::Invalid));
            assert_eq!(db.generation(), 3);
        }
        assert_eq!(db.snapshots()?, [1, 2, 3]);
        Ok(())
    }

    #[test]
    fn invalid_bucket_cannot_teach_writer_to_skip_duplicates() -> Result<(), Error> {
        let tmp = tempfile::tempdir().expect("directory");
        let keys: Vec<_> = (0..)
            .map(|i| i.to_string())
            .filter(|id| bucket("a", id) == 0)
            .take(2)
            .collect();
        let open = || FileStore::open(tmp.path());
        drop(Database::import(
            open()?,
            Weights::default(),
            Options::default(),
            vec![Record::new("a", &keys[0], "item")],
        )?);
        let mut db = Database::open(open()?, Options::default())?;
        let first = db.head.blocks[&0][0].clone();
        db.head.blocks.insert(0, vec![first; 3]);
        for _ in 0..2 {
            let edits = Changes {
                records: vec![],
                delete: vec![Key {
                    namespace: "a".into(),
                    id: keys[1].clone(),
                }],
            };
            assert_eq!(db.commit(1, edits), Err(Error::Invalid));
            assert!(db.write_keys.blocks.is_empty());
        }
        Ok(())
    }

    #[test]
    fn verification_rejects_duplicates_and_misplaced_records() {
        let tmp = tempfile::tempdir().expect("directory");
        let mut db = Database::import(
            FileStore::open(tmp.path()).expect("lease"),
            Weights::default(),
            Options::default(),
            vec![Record::new("a", "1", "item")],
        )
        .expect("import");
        let mut m = db.head.clone();
        let slot = bucket("a", "1");
        let blocks = m.blocks.remove(&slot).expect("slot");
        m.blocks
            .insert(slot, vec![blocks[0].clone(), blocks[0].clone()]);
        assert_eq!(db.verify_manifest(&m), Err(Error::Invalid));
        m.blocks.clear();
        m.blocks.insert(slot ^ 1, blocks);
        assert_eq!(db.verify_manifest(&m), Err(Error::Invalid));
        assert_eq!(db.verify(), Ok(1));
    }

    #[test]
    fn read_and_upgrade_original_json() {
        let tmp = tempfile::tempdir().expect("dir");
        let mut store = FileStore::open(tmp.path()).expect("lease");
        let r = Record::new("a", "b", "cmd");
        let raw = serde_json::to_vec(&[&r]).expect("json");
        let name = object(&raw);
        store.create(&name, &raw).expect("object");
        let weights = Weights::default();
        let mut data = serde_json::to_vec(&serde_json::json!({
            "version":1,"generation":1,"weights":weights,
            "blocks":{bucket("a","b").to_string():[{"name":name,"compressed":false,
            "grams":fingerprint(std::iter::once(&r),&weights),"count":1}]}
        }))
        .expect("manifest");
        let mut bytes = Sha256::digest(&data).to_vec();
        bytes.append(&mut data);
        store.create("commit-1", &bytes).expect("publish");
        let mut db = Database::open(store, Options::default()).expect("legacy");
        let q = Request::literal("cmd");
        assert!(!db.explain(&q).expect("plan").direct);
        assert_eq!(db.search(&q, |_, _| true).expect("old").total, 1);
        db.compact(1).expect("upgrade");
        assert!(db.explain(&q).expect("plan").direct);
        assert_eq!(db.search_at(1, &q, |_, _| true).expect("old").total, 1);
    }

    #[test]
    fn paged_directory_v2_reopen_collect_corrupt_and_recover() {
        let dir = tempfile::tempdir().expect("dir");
        let open = || FileStore::open(dir.path()).expect("lease");
        let rows = vec![
            Record::new("ns", "1", "alpha beta"),
            Record::new("ns", "2", "gamma delta"),
        ];
        let mut db =
            Database::import(open(), Weights::default(), Options::default(), rows).expect("import");
        assert_eq!(db.generation(), 1);
        assert_eq!(
            db.search(&Request::literal("alpha"), |_, _| true)
                .expect("ref")
                .total,
            1
        );

        let mut v2 = db.head.clone();
        v2.generation = 2;
        publish_paged(&mut db.store, &v2, None, codec::DEFAULT).expect("publish v2");
        let root_bytes = db.store.get(&generation(2)).expect("root");
        let root: Manifest = serde_json::from_slice(&root_bytes[32..]).expect("json");
        assert_eq!(root.version, 2);
        assert!(root.blocks.is_empty());
        assert!(!root.directory.is_empty());
        drop(db);

        let mut reopened = Database::open(open(), Options::default()).expect("reopen v2");
        assert_eq!(reopened.generation(), 2);
        assert_eq!(
            reopened
                .search(&Request::literal("alpha"), |_, _| true)
                .expect("search v2")
                .total,
            1
        );

        let orphan = crate::digest_path("dir-", &[0xff; 32], "");
        reopened
            .store
            .create(&orphan, b"orphan")
            .expect("write orphan");
        reopened.collect(2, 1, true).expect("collect");
        let names = reopened.store.list().expect("list");
        assert!(!names.contains(&orphan));
        for entry in root.directory.values() {
            assert!(names.contains(&entry.name));
        }

        let target = root.directory.values().next().expect("dir entry");
        reopened.store.remove(&target.name).expect("rm dir");
        reopened
            .store
            .create(&target.name, b"corrupt")
            .expect("corrupt dir");
        drop(reopened);
        assert!(matches!(
            Database::open(open(), Options::default()),
            Err(Error::Invalid)
        ));
    }
}
