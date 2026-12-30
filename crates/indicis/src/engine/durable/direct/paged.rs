//! Read a committed generation without constructing a resident view.
use super::super::binary::{Columns, RowIndex};
use super::super::postings::{PostingSegment, weighted};
use super::super::{Block, Bytes, Options, ranges};
use super::{
    Database, Error, Map, Order, Page, Ranked, Request, Results, Row, Storage, attributes, ranked,
};
use crate::engine::dictionary::Dictionary;
use crate::engine::runs::Ranking;
use crate::{MemoryBudget, engine::analytics::Accumulator, memory::Charge};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
    sync::Arc,
};
use zeroize::Zeroizing;

enum CachedPosting {
    Primary(PostingSegment),
    Weighted(weighted::Segment),
}
impl CachedPosting {
    fn approx_bytes(&self) -> usize {
        match self {
            Self::Primary(p) => p.approx_bytes(),
            Self::Weighted(p) => p.approx_bytes(),
        }
    }
}
struct RetainedPosting {
    segment: Arc<CachedPosting>,
    _charge: Option<Charge>,
}
/// Aggregate paged planner counters for trusted operators. Candidate counts
/// precede access checks and must not be exposed to untrusted search clients.
#[derive(Default, Debug, Serialize)]
pub struct PagedDiagnostics {
    /// Encoded primary bytes fetched on cache misses.
    pub encoded_bytes: u64,
    /// Primary object reads after adjacent merging, excluding table probes.
    pub primary_reads: u64,
    /// Blocks delivered in multi-block reads.
    pub grouped_blocks: u64,
    /// Decoded bytes of fetched lookup blocks with no matching key.
    pub unmatched_bytes: u64,
    /// Key locator entry bytes read during lookup, excluding attachment.
    pub locator_bytes: u64,

    /// A generation-bound field index restricted this search.
    pub secondary: bool,
    /// A cover served the search directly or supplied candidates via a locator.
    pub covering: bool,
    /// Directory objects fetched during execution.
    pub directory_reads: u64,
    /// Reused directory nodes and leaves.
    pub directory_hits: u64,
    /// Rows passed to verification before authorisation.
    pub rows_examined: u64,
    /// Why no posting lookup was attempted, if any.
    pub fallback: Option<&'static str>,
    /// Number of posting segments published on the pinned generation.
    pub published: usize,
    /// Buckets for which a posting list supplied a candidate restriction.
    pub used: usize,
    /// Buckets scanned without a posting restriction.
    pub unrestricted: usize,
    /// Buckets rejected entirely by posting lists.
    pub rejected: usize,
    /// Row identifiers returned by posting lists before verification.
    pub candidates: usize,
    /// Primary blocks sent to the verifier.
    pub blocks_visited: usize,
    /// Primary blocks bypassed by all restrictions combined.
    pub blocks_skipped: usize,
    /// Posting roots served by retained segments.
    pub posting_hits: usize,
    /// Posting objects fetched from storage, including weighted list pages.
    pub posting_reads: usize,
    /// Primary page hits during this search including projection.
    pub hits: u64,
    /// Primary page misses during this search including projection.
    pub misses: u64,
    /// Bytes of primary pages decoded during this search.
    pub decoded: u64,
    /// Retained directory and posting byte estimate after the search.
    pub auxiliary_bytes: usize,
    /// Retained primary bytes after the search.
    pub primary_bytes: usize,
}
impl PagedDiagnostics {
    fn bucket(&mut self, candidates: Option<&[u32]>) {
        if let Some(ids) = candidates {
            self.used += 1;
            self.rejected += usize::from(ids.is_empty());
            self.candidates += ids.len();
        } else {
            self.unrestricted += 1;
        }
    }
}

/// Primary page retention and ranking scratch limits, in bytes.
#[derive(Clone, Debug)]
pub struct PageOptions {
    /// Local ceiling for retained decoded primary bytes. Zero streams without caching.
    pub cache: usize,
    /// Per-query estimate for exact frequency keys and ranking data.
    pub workspace: usize,
    /// Optional aggregate retention pool shared with static and resident readers.
    pub shared: Option<Arc<MemoryBudget>>,
}

/// Per-reader primary page accounting. Counters persist across trims.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PageStats {
    /// Current decoded bytes retained.
    pub used: usize,
    /// Reads satisfied without fetching a block.
    pub hits: u64,
    /// Reads requiring a fetch, including failed attempts.
    pub misses: u64,
    /// Total successful decoded bytes read.
    pub decoded: u64,
    /// Pages removed due to space or trim.
    pub evictions: u64,
    /// Pages used without retention.
    pub bypasses: u64,
}

// A negative hint only. Collisions still take the exact matching path.
fn key_tag(ns: &str, id: &str) -> u16 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut state = DefaultHasher::new();
    (ns, id).hash(&mut state);
    let [a, b, ..] = state.finish().to_le_bytes();
    u16::from_le_bytes([a, b])
}

// Keep source ordinals for ranking, late projection and cache compatibility.
// A subset is never a valid answer to a full-page request.
#[derive(Clone)]
struct Loaded {
    source_count: usize,
    bytes: Bytes,
    positions: Option<Arc<[usize]>>,
}

impl Loaded {
    fn size(&self) -> usize {
        self.bytes.len() + self.positions.as_deref().map_or(0, std::mem::size_of_val)
    }
    fn covers(&self, requested: Option<&[usize]>) -> bool {
        self.positions.as_ref().is_none_or(|ids| {
            requested.is_some_and(|rows| rows.iter().all(|i| ids.binary_search(i).is_ok()))
        })
    }
    fn local(&self, original: usize) -> Result<usize, Error> {
        self.positions.as_ref().map_or(Ok(original), |ids| {
            ids.binary_search(&original).map_err(|_| Error::Invalid)
        })
    }
    fn locals(&self, ids: &[usize]) -> Result<Vec<usize>, Error> {
        ids.iter().map(|&i| self.local(i)).collect()
    }
    fn open(&self, count: usize) -> Result<Page<'_>, Error> {
        Page::open(
            &self.bytes,
            self.positions.as_ref().map_or(count, |ids| ids.len()),
        )
    }
}

struct KeyHints {
    index: RowIndex,
    tags: Zeroizing<Box<[u16]>>,
    _charge: Option<Charge>,
}

impl KeyHints {
    const fn size_for(rows: usize) -> usize {
        size_of::<Self>() + rows * size_of::<u16>() + RowIndex::extra(rows)
    }
}

struct Cached {
    data: Loaded,
    hints: Option<Box<KeyHints>>,
    _charge: Option<Charge>,
    stamp: u64,
    promote: bool,
}

impl Cached {
    fn size(&self) -> usize {
        self.data.size()
            + self
                .hints
                .as_ref()
                .map_or(0, |h| KeyHints::size_for(h.tags.len()))
    }
}

struct Pages {
    encoded_bytes: u64,
    primary_reads: u64,
    grouped_blocks: u64,
    unmatched_bytes: u64,
    locator_bytes: u64,

    dirs: Map<String, (CachedDir, Option<Charge>)>,
    options: PageOptions,
    stats: PageStats,
    blocks: Map<String, Cached>,
    order: Map<u64, String>,
    dir_bytes: usize,
    primary_limit: usize,
    auxiliary_limit: usize,
    directory_reads: u64,
    directory_hits: u64,
    rows_examined: u64,
}

impl Pages {
    fn evict(&mut self) -> Result<(), Error> {
        let (_, key) = self.order.pop_first().ok_or(Error::Invalid)?;
        let page = self.blocks.remove(&key).ok_or(Error::Invalid)?;
        self.stats.used -= page.size();
        self.stats.evictions += 1;
        Ok(())
    }
    // Never evict records for optional offsets. A replaced subset of the
    // same source block has a different ordinal space and backing buffer.
    fn remember_offsets(
        &mut self,
        block: &Block,
        bytes: &Bytes,
        page: &Page<'_>,
    ) -> Result<(), Error> {
        if let Some(cached) = self.blocks.get_mut(&block.name)
            && cached.hints.is_none()
            && Arc::ptr_eq(&cached.data.bytes, bytes)
        {
            let size = KeyHints::size_for(page.rows.len());
            let budget = self
                .primary_limit
                .min(self.options.cache.saturating_sub(self.dir_bytes));
            if size <= budget.saturating_sub(self.stats.used) {
                let charge = self
                    .options
                    .shared
                    .as_ref()
                    .and_then(|pool| pool.claim_primary(size));
                if self.options.shared.is_none() || charge.is_some() {
                    let tags = page
                        .rows
                        .iter()
                        .map(|row| key_tag(row.ns, row.id))
                        .collect();
                    cached.hints = Some(Box::new(KeyHints {
                        index: page.index(bytes)?,
                        tags: Zeroizing::new(tags),
                        _charge: charge,
                    }));
                    self.stats.used += size;
                }
            }
        }
        Ok(())
    }
    fn weighted_rows(
        &mut self,
        block: &Block,
        data: &Loaded,
        positions: Option<&[usize]>,
        q: &Request,
        weights: &super::super::Weights,
        complete: bool,
    ) -> Result<Vec<crate::Record>, Error> {
        if let Some(ids) = positions
            && let Some(hints) = self
                .blocks
                .get(&block.name)
                .filter(|p| Arc::ptr_eq(&p.data.bytes, &data.bytes))
                .and_then(|p| p.hints.as_ref())
        {
            let columns = if complete {
                Columns::All
            } else {
                Columns::Candidates(q, Some(weights))
            };
            return hints
                .index
                .selected(&data.bytes, ids.iter().copied(), None, columns);
        }
        let page = data.open(block.count)?;
        if positions.is_some() {
            self.remember_offsets(block, &data.bytes, &page)?;
        }
        if !complete {
            page.candidates(q, positions, Some(weights))
        } else if let Some(ids) = positions {
            page.materialise_selected(ids, Columns::All)
        } else {
            page.materialise()
        }
    }
    fn plan_group(
        &mut self,
        store: &impl Storage,
        blocks: &[Block],
        mut start: usize,
        docs: Option<&[u32]>,
        budget: usize,
    ) -> Result<Vec<Zeroizing<Vec<u8>>>, Error> {
        let names: Vec<_> = blocks
            .iter()
            .take(32)
            .take_while(|b| {
                let include =
                    !self.blocks.contains_key(&b.name) && contains_doc(docs, start, b.count);
                start = start.saturating_add(b.count);
                include
            })
            .map(|b| b.name.as_str())
            .collect();
        if names.len() < 2 {
            return Ok(Vec::new());
        }
        let group = store.adjacent(&names, budget)?;
        if group.len() > names.len() {
            return Err(Error::Invalid);
        }
        if !group.is_empty() {
            self.primary_reads = self.primary_reads.saturating_add(1);
            self.grouped_blocks = self.grouped_blocks.saturating_add(group.len() as u64);
        }
        Ok(group)
    }
    fn lookup_page(
        &mut self,
        store: &impl Storage,
        block: &Block,
        encoded: Option<Zeroizing<Vec<u8>>>,
        (offset, candidates): (usize, Option<&[u32]>),
        point: Option<(&str, &str)>,
        (targets, q): (&Map<(&str, &str), Vec<usize>>, &Request),
    ) -> Result<Vec<crate::Record>, Error> {
        let before = self.stats.misses;
        let decoded_before = self.stats.decoded;
        let rows = candidates.and_then(|docs| {
            let start = offset - block.count;
            let skip = docs.partition_point(|&doc| (doc as usize) < start);
            sparse_rows(
                Some((u32::try_from(start).ok()?, &docs[skip..])),
                block.count,
            )
        });
        let data = self.load_grouped(store, block, rows.as_deref(), encoded)?;
        let records = self.select_rows(block, &data, rows.as_deref(), point, targets, q)?;
        if records.is_empty() && self.stats.misses != before {
            self.unmatched_bytes = self
                .unmatched_bytes
                .saturating_add(self.stats.decoded - decoded_before);
        }
        Ok(records)
    }
    fn select_rows(
        &mut self,
        block: &Block,
        data: &Loaded,
        ids: Option<&[usize]>,
        point: Option<(&str, &str)>,
        targets: &Map<(&str, &str), Vec<usize>>,
        q: &Request,
    ) -> Result<Vec<crate::Record>, Error> {
        if let Some(ids) = ids {
            // Hash collisions still require exact identity checks. A retained sparse
            // page may also contain rows selected by a previous, unrelated query.
            let local = data.locals(ids)?;
            let mut matches = data
                .open(block.count)?
                .materialise_selected(&local, Columns::Projection(q))?;
            self.rows_examined = self.rows_examined.saturating_add(matches.len() as u64);
            matches.retain(|r| targets.contains_key(&(r.namespace.as_str(), r.id.as_str())));
            return Ok(matches);
        }
        let bytes = &data.bytes;
        let cached = self
            .blocks
            .get_mut(&block.name)
            .filter(|p| p.data.positions.is_none() && Arc::ptr_eq(&p.data.bytes, bytes));
        if let Some(target) = point
            && let Some(hints) = cached.as_ref().and_then(|p| p.hints.as_ref())
        {
            let tag = key_tag(target.0, target.1);
            if !hints.tags.contains(&tag) {
                return Ok(Vec::new());
            }
            return hints.index.selected(
                bytes,
                hints
                    .tags
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &t)| (t == tag).then_some(i))
                    .inspect(|_| self.rows_examined = self.rows_examined.saturating_add(1)),
                Some(target),
                Columns::Projection(q),
            );
        }
        let page = Page::open(bytes, block.count)?;
        self.rows_examined = self.rows_examined.saturating_add(block.count as u64);
        if point.is_some() {
            self.remember_offsets(block, bytes, &page)?;
        }
        let selected: Vec<_> = page
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| targets.contains_key(&(row.ns, row.id)).then_some(i))
            .collect();
        if selected.is_empty() {
            return Ok(Vec::new());
        }
        page.materialise_selected(&selected, Columns::Projection(q))
    }
    fn load_rows(
        &mut self,
        store: &impl Storage,
        block: &Block,
        rows: Option<&[usize]>,
    ) -> Result<Loaded, Error> {
        self.load_grouped(store, block, rows, None)
    }
    fn load_grouped(
        &mut self,
        store: &impl Storage,
        block: &Block,
        rows: Option<&[usize]>,
        encoded: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Loaded, Error> {
        let stamp = self.stats.hits + self.stats.misses;
        if let Some(page) = self.blocks.get_mut(&block.name)
            && page.data.covers(rows)
        {
            if page.data.source_count != block.count {
                return Err(Error::Invalid);
            }
            self.stats.hits += 1;
            self.order.remove(&page.stamp);
            page.stamp = stamp;
            page.promote = false;
            self.order.insert(stamp, block.name.clone());
            return Ok(page.data.clone());
        }
        self.stats.misses += 1;
        let raw = if let Some(bytes) = encoded {
            bytes
        } else {
            self.primary_reads = self.primary_reads.saturating_add(1);
            store.get(&block.name)?
        };
        self.encoded_bytes = self.encoded_bytes.saturating_add(raw.len() as u64);
        let bytes = Arc::new(super::super::decode_block(store, block, raw)?);
        let page = Page::open(&bytes, block.count)?;
        self.stats.decoded = self.stats.decoded.saturating_add(bytes.len() as u64);
        let mut data = Loaded {
            source_count: block.count,
            bytes: bytes.clone(),
            positions: None,
        };
        // A loop over widely scattered matches can evict its own working set.
        // Keep complete records independent of query, projection and permissions.
        // A handful of selected rows can exceed one eighth of a small
        // subpage. Still require a measured twofold byte saving below.
        let sparse_limit = block.count / if bytes.len() < 64 << 10 { 4 } else { 8 };
        if self.options.cache != 0
            && self.primary_limit != 0
            && let Some(ids) = rows
            && !ids.is_empty()
            && ids.len() <= sparse_limit
            && ids.is_sorted_by(|a, b| a < b)
        {
            // Different filters often touch different ordinals in the same
            // block. Rebuild their union from the verified source on a miss.
            let mut combined = Vec::new();
            if let Some(previous) = self.blocks.get(&block.name)
                && previous.data.source_count == block.count
                && let Some(old) = &previous.data.positions
            {
                combined.extend_from_slice(old);
                combined.extend_from_slice(ids);
                combined.sort_unstable();
                combined.dedup();
            }
            // Allow two individually sparse selections to straddle the
            // original cutoff without repeatedly discarding each other.
            let ids = if combined.is_empty()
                || combined.len() > (2 * sparse_limit).min(block.count / 4)
            {
                ids
            } else {
                &combined
            };
            let records = page.materialise_selected(ids, Columns::All)?;
            let refs = records.iter().collect::<Vec<_>>();
            if let Ok(mut small) = super::super::binary::encode(&refs)
                && small.len() + std::mem::size_of_val(ids) < bytes.len() / 2
            {
                small.shrink_to_fit();
                data = Loaded {
                    source_count: block.count,
                    bytes: Arc::new(small),
                    positions: Some(ids.into()),
                };
            }
        }
        self.retain(block, data, stamp)
    }
    fn retain(&mut self, block: &Block, data: Loaded, stamp: u64) -> Result<Loaded, Error> {
        let size = data.size();
        // A stream of directories can otherwise displace every sparse row.
        // Reclaim only what the new selection needs, keeping at least half
        // the reader budget available to metadata under contention.
        if data.positions.is_some() && size <= self.primary_limit {
            let old = self.blocks.get(&block.name).map_or(0, Cached::size);
            let demand = (self.stats.used - old)
                .saturating_add(size)
                .min(self.primary_limit)
                .min(self.options.cache / 2);
            while self.dir_bytes > self.options.cache - demand {
                let Some((key, (dir, _))) = self.dirs.pop_first() else {
                    break;
                };
                self.dir_bytes -= dir.charge(&key);
            }
        }
        let budget = self
            .options
            .cache
            .saturating_sub(self.dir_bytes)
            .min(self.primary_limit);
        if size > budget {
            self.stats.bypasses += 1;
            return Ok(data);
        }
        // Give a compact selection one chance to survive a broad scan.
        // Two full-page demands without a subset hit promote it normally.
        if data.positions.is_none()
            && let Some(old) = self.blocks.get_mut(&block.name)
            && old.data.positions.is_some()
            && !old.promote
        {
            old.promote = true;
            self.stats.bypasses += 1;
            return Ok(data);
        }
        if let Some(old) = self.blocks.remove(&block.name) {
            self.order.remove(&old.stamp);
            self.stats.used -= old.size();
            self.stats.evictions += 1;
        }
        let charge = if let Some(pool) = self.options.shared.clone() {
            let mut acquired = None;
            loop {
                if let Some(charge) = pool.claim_primary(size) {
                    acquired = Some(charge);
                    break;
                }
                let available = pool.primary_available();
                if self.stats.used.saturating_add(available) < size || self.order.is_empty() {
                    break;
                }
                self.evict()?;
            }
            let Some(charge) = acquired else {
                self.stats.bypasses += 1;
                return Ok(data);
            };
            while self.stats.used > budget - size {
                self.evict()?;
            }
            Some(charge)
        } else {
            while self.stats.used > budget - size {
                self.evict()?;
            }
            None
        };
        self.stats.used += size;
        self.order.insert(stamp, block.name.clone());
        self.blocks.insert(
            block.name.clone(),
            Cached {
                data: data.clone(),
                hints: None,
                _charge: charge,
                stamp,
                promote: false,
            },
        );
        Ok(data)
    }
}

enum CachedDir {
    Route {
        id: u64,
        summaries: bool,
        node: Box<ranges::Node>,
    },
    Leaf(Vec<Block>),
    Selected(Vec<(usize, Block)>),
    Node(Vec<super::super::directory::DirChild>),
}

impl CachedDir {
    fn charge(&self, key: &str) -> usize {
        self.est_bytes()
            .saturating_add(if matches!(self, Self::Route { .. }) {
                key.len()
            } else {
                0
            })
    }
    fn est_bytes(&self) -> usize {
        match self {
            Self::Route { node, .. } => {
                size_of::<ranges::Node>()
                    + size_of::<Self>()
                    + match node.as_ref() {
                        ranges::Node::Branch(pair) => {
                            pair.iter().flatten().map(String::capacity).sum::<usize>()
                        }
                        ranges::Node::Leaf {
                            directory,
                            summary,
                            posting,
                        } => {
                            directory.name.capacity()
                                + summary
                                    .as_ref()
                                    .map_or(0, |v| v.capacity() * size_of::<u64>())
                                + posting.as_ref().map_or(0, |p| p.name.capacity())
                        }
                    }
            }
            Self::Leaf(blocks) => dir_size(blocks),
            Self::Selected(blocks) => blocks
                .iter()
                .map(|(_, b)| size_of::<usize>() + dir_size(std::slice::from_ref(b)))
                .sum(),
            Self::Node(children) => children
                .iter()
                .map(|c| {
                    size_of::<super::super::directory::DirChild>()
                        .saturating_add(c.entry.name.len())
                        .saturating_add(c.grams.len().saturating_mul(size_of::<u64>()))
                })
                .sum(),
        }
    }
}

fn dir_size(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .map(|b| {
            size_of::<Block>()
                .saturating_add(b.name.len())
                .saturating_add(b.grams.len().saturating_mul(size_of::<u64>()))
        })
        .sum()
}

fn cache_dir(pages: &mut Pages, key: &str, value: CachedDir) {
    let est = value.charge(key);
    // Lend spare capacity to primary pages, reclaiming only a small
    // routing working set when new selective reads arrive under pressure.
    let cap = pages.options.cache;
    if pages.dir_bytes.saturating_add(est) <= pages.auxiliary_limit.min(cap / 8) {
        while pages
            .stats
            .used
            .saturating_add(pages.dir_bytes)
            .saturating_add(est)
            > cap
        {
            if pages.evict().is_err() {
                return;
            }
        }
    }
    let used = pages.stats.used.saturating_add(pages.dir_bytes);
    if pages.options.cache > 0
        && pages.dir_bytes.saturating_add(est) <= pages.auxiliary_limit
        && used.saturating_add(est) <= pages.options.cache
    {
        let charge = if let Some(pool) = &pages.options.shared {
            let Some(charge) = pool.claim_primary(est) else {
                return;
            };
            Some(charge)
        } else {
            None
        };
        pages.dir_bytes += est;
        pages.dirs.insert(key.to_owned(), (value, charge));
    }
}

fn load_route(
    db: &Database<impl Storage>,
    pages: &mut Pages,
    id: u64,
    name: &str,
    selective: bool,
) -> Result<ranges::Node, Error> {
    let summaries = db.head.summaries.is_some();
    if let Some((
        CachedDir::Route {
            id: stored,
            summaries: expected,
            node,
        },
        _,
    )) = pages.dirs.get(name)
    {
        if id != *stored {
            return Err(Error::Invalid);
        }
        if summaries == *expected {
            return Ok(node.as_ref().clone());
        }
        // A branch can be shared by manifests with different summary policies.
        return ranges::read_node(&db.head, &db.store, id, name);
    }
    let node = ranges::read_node(&db.head, &db.store, id, name)?;
    if selective && pages.options.cache != 0 && pages.auxiliary_limit != 0 {
        cache_dir(
            pages,
            name,
            CachedDir::Route {
                id,
                summaries,
                node: Box::new(node.clone()),
            },
        );
    }
    Ok(node)
}

fn load_dir(
    store: &impl Storage,
    pages: &mut Pages,
    entry: &super::super::directory::DirEntry,
) -> Result<Vec<Block>, Error> {
    if let Some((CachedDir::Leaf(cached), _)) = pages.dirs.get(&entry.name) {
        pages.directory_hits = pages.directory_hits.saturating_add(1);
        return Ok(cached.clone());
    }
    pages.directory_reads = pages.directory_reads.saturating_add(1);
    let loaded = super::super::directory::read(store, entry)?;
    if !pages.dirs.contains_key(&entry.name) {
        cache_dir(pages, &entry.name, CachedDir::Leaf(loaded.clone()));
    }
    Ok(loaded)
}

// Offsets are relative to the immutable directory, even if a later
// generation reaches it with a different leaf offset.
fn offsets(blocks: Vec<Block>) -> impl Iterator<Item = (usize, Block)> {
    let mut start = 0;
    blocks.into_iter().map(move |block| {
        let pos = start;
        start += block.count;
        (pos, block)
    })
}

fn ranked_directory<S: Storage>(
    store: &S,
    pages: &mut Pages,
    entry: &super::super::directory::DirEntry,
    base: u32,
    selected: Option<&[u32]>,
) -> Result<impl Iterator<Item = (usize, Block)> + use<S>, Error> {
    let (all, subset) = if let Some(docs) = selected
        && entry.count > 1
        && pages.options.cache > 0
        && pages.auxiliary_limit > 0
        && !matches!(pages.dirs.get(&entry.name), Some((CachedDir::Leaf(_), _)))
    {
        (
            Vec::new(),
            selected_blocks(store, pages, entry, base, docs)?,
        )
    } else {
        (load_dir(store, pages, entry)?, Vec::new())
    };
    Ok(offsets(all).chain(subset))
}

fn selected_blocks(
    store: &impl Storage,
    pages: &mut Pages,
    entry: &super::super::directory::DirEntry,
    base: u32,
    docs: &[u32],
) -> Result<Vec<(usize, Block)>, Error> {
    let base = base as usize;
    let lo = docs.partition_point(|&d| (d as usize) < base);
    let hi = docs.partition_point(|&d| (d as usize) < base.saturating_add(entry.rows));
    let docs = &docs[lo..hi];
    if docs.is_empty() {
        return Ok(Vec::new());
    }
    let cached = match pages.dirs.get(&entry.name) {
        Some((CachedDir::Selected(blocks), _)) => blocks.as_slice(),
        _ => &[],
    };
    if docs.iter().all(|&d| {
        let pos = d as usize - base;
        let i = cached.partition_point(|(start, _)| *start <= pos);
        i > 0 && pos - cached[i - 1].0 < cached[i - 1].1.count
    }) {
        pages.directory_hits += 1;
        return Ok(cached
            .iter()
            .filter(|(start, b)| contains_doc(Some(docs), base.saturating_add(*start), b.count))
            .cloned()
            .collect());
    }
    pages.directory_reads += 1;
    let loaded = super::super::directory::read(store, entry)?;
    // Retain previously selected descriptors as well so alternating filters
    // can reuse the same directory. Every descriptor keeps its exact bloom.
    let blocks: Vec<_> = offsets(loaded)
        .filter(|(start, b)| {
            contains_doc(Some(docs), base.saturating_add(*start), b.count)
                || cached
                    .binary_search_by_key(start, |(offset, _)| *offset)
                    .is_ok()
        })
        .collect();
    if let Some((old, _)) = pages.dirs.remove(&entry.name) {
        pages.dir_bytes -= old.charge(&entry.name);
    }
    cache_dir(pages, &entry.name, CachedDir::Selected(blocks.clone()));
    Ok(blocks)
}

fn load_dir_node(
    store: &impl Storage,
    pages: &mut Pages,
    entry: &super::super::directory::DirEntry,
) -> Result<Vec<super::super::directory::DirChild>, Error> {
    if let Some((CachedDir::Node(cached), _)) = pages.dirs.get(&entry.name) {
        pages.directory_hits = pages.directory_hits.saturating_add(1);
        return Ok(cached.clone());
    }
    pages.directory_reads = pages.directory_reads.saturating_add(1);
    let loaded = super::super::directory::read_node(store, entry)?;
    cache_dir(pages, &entry.name, CachedDir::Node(loaded.clone()));
    Ok(loaded)
}

/// Read-only, exclusive lease on a durable generation. Authorise each search.
/// Global ranking plans may spill to anonymous temporary files.
pub struct PagedReader<S: Storage> {
    pub(in crate::engine::durable) cover: Option<Arc<super::super::CoverReader>>,
    secondary: Vec<super::super::secondary::Attached>,
    pub(in crate::engine::durable) db: Database<S>,
    pages: Pages,
    posting_cache: Map<String, RetainedPosting>,
    spill: Option<Arc<crate::OffloadPool>>,
    pub(in crate::engine::durable) frequency_scratch: Option<std::path::PathBuf>,
    lease: Option<super::super::backend::ReaderLease>,
}

impl<S: Storage> PagedReader<S> {
    /// Open the latest manifest. No directory pages or primary records are read until search.
    /// # Errors
    /// Rejects missing, invalid or inaccessible manifests.
    pub fn open(store: S, options: PageOptions) -> Result<Self, Error> {
        let latest = store.latest_generation()?;
        let root = super::super::paged_root(&store, latest)?;
        Ok(Self::from_database(
            Database::from_manifest(store, root, Options::default()),
            options,
        ))
    }

    pub(in crate::engine::durable) fn from_database(db: Database<S>, options: PageOptions) -> Self {
        Self {
            db,
            cover: None,
            secondary: Vec::new(),
            pages: Pages {
                options,
                stats: PageStats::default(),
                blocks: Map::new(),
                order: Map::new(),
                dirs: Map::new(),
                dir_bytes: 0,
                primary_limit: usize::MAX,
                auxiliary_limit: usize::MAX,
                directory_reads: 0,
                directory_hits: 0,
                rows_examined: 0,
                encoded_bytes: 0,
                primary_reads: 0,
                grouped_blocks: 0,
                unmatched_bytes: 0,
                locator_bytes: 0,
            },
            posting_cache: Map::new(),
            spill: None,
            frequency_scratch: None,
            lease: None,
        }
    }
    /// Attach an advisory-locked `ReaderLease` so this
    /// reader pins its current generation against concurrent GC and advances the
    /// lease automatically on [`Self::refresh`].
    #[must_use]
    pub fn with_lease(mut self, lease: super::super::backend::ReaderLease) -> Self {
        self.set_lease(lease);
        self
    }
    /// Replace or attach an advisory-locked reader lease in place.
    pub fn set_lease(&mut self, lease: super::super::backend::ReaderLease) {
        self.lease = Some(lease);
    }
    /// Attach an opt-in private offload pool so broad-query analytics workspace
    /// can spill intermediate runs to disk when `PageOptions::workspace` would
    /// otherwise be exceeded, merging exact results back in [`Self::search_until`].
    #[must_use]
    pub fn with_spill(mut self, pool: Arc<crate::OffloadPool>) -> Self {
        self.spill = Some(pool);
        self
    }
    /// Generation currently pinned by this reader.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.db.generation()
    }
    /// Advance to the latest committed generation while reusing unchanged
    /// content-addressed directory and primary pages. Leaves the current
    /// snapshot intact if the newer root is missing or invalid.
    ///
    /// On version 2 to 4 roots this avoids reading `dir-*` pages; stale `block-*`
    /// entries remain until evicted by LRU pressure or [`Self::trim`].
    /// # Errors
    /// Rejects missing, invalid or inaccessible latest manifests.
    pub fn refresh(&mut self) -> Result<u64, Error> {
        let Some(latest) = self.db.reload_root(self.lease.as_mut())? else {
            return Ok(self.db.generation());
        };
        self.cover = None;
        // Never use a partial field index after publication.
        self.secondary
            .retain_mut(|old| old.refresh(&self.db.head).is_ok());
        // V4 descriptors live in range leaves. The caches are keyed by
        // immutable names and remain bounded even if a leaf becomes stale.
        if self.db.head.version == 4 {
            return Ok(latest);
        }
        if self.db.head.version >= 2 {
            let has_tree = self.db.head.directory.values().any(|d| d.tree);
            if !has_tree {
                let live_dirs: std::collections::BTreeSet<&str> = self
                    .db
                    .head
                    .directory
                    .values()
                    .map(|d| d.name.as_str())
                    .collect();
                self.pages
                    .dirs
                    .retain(|name, _| live_dirs.contains(name.as_str()));
                self.pages.dir_bytes = self
                    .pages
                    .dirs
                    .iter()
                    .map(|(key, (dir, _))| dir.charge(key))
                    .sum();
            }
        } else {
            self.pages.dirs.clear();
            self.pages.dir_bytes = 0;
            let live_blocks: std::collections::BTreeSet<&str> = self
                .db
                .head
                .blocks
                .values()
                .flatten()
                .map(|b| b.name.as_str())
                .collect();
            let mut stale = Vec::new();
            for key in self.pages.blocks.keys() {
                if !live_blocks.contains(key.as_str()) {
                    stale.push(key.clone());
                }
            }
            for key in stale {
                if let Some(page) = self.pages.blocks.remove(&key) {
                    self.pages.order.remove(&page.stamp);
                    self.pages.stats.used -= page.size();
                    self.pages.stats.evictions += 1;
                }
            }
        }
        let live_posts: std::collections::BTreeSet<&str> = self
            .db
            .head
            .postings
            .values()
            .map(|p| p.name.as_str())
            .collect();
        self.posting_cache
            .retain(|name, _| live_posts.contains(name.as_str()));
        self.pages.dir_bytes = self
            .pages
            .dirs
            .iter()
            .map(|(key, (dir, _))| dir.charge(key))
            .sum::<usize>()
            .saturating_add(
                self.posting_cache
                    .values()
                    .map(|p| p.segment.approx_bytes())
                    .sum::<usize>(),
            );
        Ok(latest)
    }
    pub(in crate::engine::durable) fn limit_pages(&mut self, primary: usize, auxiliary: usize) {
        self.trim();
        self.pages.primary_limit = primary;
        self.pages.auxiliary_limit = auxiliary;
    }
    /// Current page charges and cumulative reads.
    #[must_use]
    pub const fn stats(&self) -> PageStats {
        self.pages.stats
    }
    /// Drop retained pages without closing the lease.
    pub fn trim(&mut self) {
        self.db.store.clear_cache();
        self.pages.dirs.clear();
        self.posting_cache.clear();
        let pages = &mut self.pages;
        pages.dir_bytes = 0;
        pages.stats.evictions += pages.blocks.len() as u64;
        pages.blocks.clear();
        pages.order.clear();
        pages.stats.used = 0;
    }
    /// Search one page at a time. A failed query never returns a partial page.
    /// # Errors
    /// Reports invalid requests, unsupported plans, cancellation, resource or storage errors.
    pub fn search_until(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        self.execute(q, allow, cancel, None)
    }

    // Each reader is borrowed exclusively throughout the operation. Snapshot
    // scalar counters only, without walking cache entries or fetching pages.
    pub(in crate::engine::durable) fn start_diagnostics(&self) -> PagedDiagnostics {
        PagedDiagnostics {
            directory_reads: self.pages.directory_reads,
            directory_hits: self.pages.directory_hits,
            rows_examined: self.pages.rows_examined,
            encoded_bytes: self.pages.encoded_bytes,
            primary_reads: self.pages.primary_reads,
            grouped_blocks: self.pages.grouped_blocks,
            unmatched_bytes: self.pages.unmatched_bytes,
            locator_bytes: self.pages.locator_bytes,

            hits: self.stats().hits,
            misses: self.stats().misses,
            decoded: self.stats().decoded,
            ..PagedDiagnostics::default()
        }
    }
    pub(in crate::engine::durable) const fn finish_diagnostics(&self, d: &mut PagedDiagnostics) {
        let after = self.stats();
        d.encoded_bytes = self.pages.encoded_bytes.saturating_sub(d.encoded_bytes);
        d.primary_reads = self.pages.primary_reads.saturating_sub(d.primary_reads);
        d.grouped_blocks = self.pages.grouped_blocks.saturating_sub(d.grouped_blocks);
        d.unmatched_bytes = self.pages.unmatched_bytes.saturating_sub(d.unmatched_bytes);
        d.locator_bytes = self.pages.locator_bytes.saturating_sub(d.locator_bytes);

        d.directory_reads = self.pages.directory_reads.saturating_sub(d.directory_reads);
        d.directory_hits = self.pages.directory_hits.saturating_sub(d.directory_hits);
        d.rows_examined = self.pages.rows_examined.saturating_sub(d.rows_examined);
        d.hits = after.hits.saturating_sub(d.hits);
        d.misses = after.misses.saturating_sub(d.misses);
        d.decoded = after.decoded.saturating_sub(d.decoded);
        d.auxiliary_bytes = self.pages.dir_bytes;
        d.primary_bytes = after.used;
    }

    /// Return results and counters from a single execution on the pinned generation.
    /// # Errors
    /// Propagates the same failures as [`Self::search_until`].
    pub(in crate::engine::durable) fn search_with_diagnostics_until(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<(Results, PagedDiagnostics), Error> {
        let mut d = self.start_diagnostics();
        d.published = self.db.head.postings.len();
        d.fallback = Some("empty_namespaces");
        let result = self.execute(q, allow, cancel, Some(&mut d))?;
        self.finish_diagnostics(&mut d);
        let total: usize = if self.db.head.version == 4 {
            if d.published == 0 && d.fallback.is_none() {
                d.fallback = Some("unpublished");
            }
            d.blocks_skipped
        } else if self.db.head.version >= 2 {
            self.db.head.directory.values().map(|root| root.count).sum()
        } else {
            self.db.head.blocks.values().map(Vec::len).sum()
        };
        d.blocks_skipped = total.saturating_sub(d.blocks_visited);
        Ok((result, d))
    }

    #[allow(clippy::too_many_lines)]
    fn execute(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
        mut diagnostics: Option<&mut PagedDiagnostics>,
    ) -> Result<Results, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let w = &self.db.head.weights;
        let plan = q.plan_for(w)?;
        let is_direct = self.db.direct(q);
        if !q.minimum_revisions.is_empty() || (!is_direct && !self.db.all_binary()) {
            return Err(Error::Unavailable);
        }
        if q.namespaces
            .as_ref()
            .is_some_and(std::collections::BTreeSet::is_empty)
        {
            return Ok(empty_results(q, self.db.generation()));
        }
        let terms: Vec<_> = q.text.split_whitespace().collect();
        if is_direct
            && let Some(cover) = self.cover.as_deref()
            && let Some((mut result, examined)) =
                cover.ranked_text(q, w, &terms, self.pages.options.workspace, &allow, &cancel)?
        {
            self.pages.rows_examined = self.pages.rows_examined.saturating_add(examined);
            if let Some(d) = diagnostics {
                d.covering = true;
                d.candidates = usize::try_from(examined).unwrap_or(usize::MAX);
                d.used = 1;
            }
            result.generation = self.db.generation();
            return Ok(result);
        }
        let mut acc = Accumulator::with_spill(q, self.spill.clone());
        let scratch = std::env::temp_dir();
        let workspace = self.pages.options.workspace;
        let selection = super::super::secondary::select(
            &self.secondary,
            self.cover.as_deref(),
            &q.filter,
            workspace / 4,
            &cancel,
        )?;
        if let Some(d) = &mut diagnostics {
            d.secondary = selection.is_some();
            d.covering = selection.as_ref().is_some_and(|s| s.covering);
        }
        let workspace = workspace - selection.as_ref().map_or(0, |s| s.bytes);
        let frequency_dir = self.frequency_scratch.clone();
        let mut matches = Matches::new(q, workspace);
        if !is_direct && !self.general_supported(q) {
            matches.runs = Some(Ranking::new(
                &scratch,
                (workspace / 4).clamp(1, 8 << 20),
                q,
                w,
                q.offset,
            ));
        }
        if let Some(dir) = frequency_dir.as_deref()
            && matches.runs.is_none()
            && !q.distinct
        {
            let bytes = (workspace / 2).clamp(1, 8 << 20);
            matches.left = matches.left.checked_sub(bytes).ok_or(Error::Limit)?;
            matches.frequencies = Some(crate::external::Sort::bounded(dir, bytes));
        }
        let mut literals = Vec::new();
        let posting = if selection.is_some() && self.db.head.version >= 2 {
            Err("secondary")
        } else {
            let available = self.db.head.version == 4 || !self.db.head.postings.is_empty();
            let text = PostingQuery::plan(q, w, &plan, &terms, is_direct, available);
            if text.is_err()
                && available
                && (q.syntax || q.fuzzy)
                && !q.subsequence
                && q.vector.is_none()
                && q.analyser.is_none()
                && w.fields.len() > 1
                && w.fields.get("text").is_some_and(|weight| *weight > 0.)
            {
                required_literals(&q.filter, &mut literals);
            }
            if literals.is_empty() {
                text
            } else {
                Ok(PostingQuery::Weighted(&literals))
            }
        };
        if let Some(d) = &mut diagnostics {
            d.fallback = posting.as_ref().err().copied();
        }
        if self.db.head.version >= 2 {
            // Stream one bucket directory node/leaf at a time, consulting optional
            // IPST v1 posting segments first and pruning subtrees via trigram blooms.
            let mut walk =
                ranges::LeafWalk::new(&self.db.head, None, selection.as_ref().map(|s| &s.paths));
            while let Some(leaf) = walk.next(&cancel, |id, name| {
                load_route(&self.db, &mut self.pages, id, name, selection.is_some())
            })? {
                let root = leaf.directory;
                if !root.all_binary {
                    return Err(Error::Unavailable);
                }
                if self.db.head.version == 4
                    && let Some(d) = &mut diagnostics
                {
                    d.published += usize::from(leaf.posting.is_some());
                    d.blocks_skipped = d
                        .blocks_skipped
                        .checked_add(root.count)
                        .ok_or(Error::Limit)?;
                }
                if cancel() {
                    return Err(Error::Cancelled);
                }
                if let Some(summary) = &leaf.summary
                    && !super::super::grams_possible(summary, q, w)
                {
                    continue;
                }
                let candidates = if let Some(selected) = &selection {
                    Some(selected.docs.get(&leaf.id).ok_or(Error::Invalid)?.clone())
                } else if let Ok(query) = &posting {
                    bucket_candidates(
                        &self.db.store,
                        &mut self.pages,
                        &mut self.posting_cache,
                        leaf.posting.as_ref(),
                        diagnostics.as_deref_mut(),
                        query,
                    )?
                } else {
                    None
                };
                if let Some(d) = &mut diagnostics {
                    d.bucket(candidates.as_deref());
                }
                if candidates.as_ref().is_some_and(Vec::is_empty) {
                    continue;
                }
                let mut stack: Vec<super::super::directory::DirEntry> = vec![root];
                let mut doc_offset = 0_u32;
                let mut cand_idx = 0_usize;
                while let Some(entry) = stack.pop() {
                    if cancel() {
                        return Err(Error::Cancelled);
                    }
                    if entry.tree {
                        if !child_tree_maybe_matches(&entry, candidates.as_deref(), doc_offset) {
                            doc_offset = doc_offset
                                .saturating_add(u32::try_from(entry.rows).unwrap_or(u32::MAX));
                            continue;
                        }
                        let children = load_dir_node(&self.db.store, &mut self.pages, &entry)?;
                        for child in children.into_iter().rev() {
                            if candidates.is_some() || child.possible(q, w) {
                                stack.push(child.entry);
                            }
                        }
                        continue;
                    }
                    let base = doc_offset;
                    let blocks = ranked_directory(
                        &self.db.store,
                        &mut self.pages,
                        &entry,
                        base,
                        selection.as_ref().and(candidates.as_deref()),
                    )?;
                    doc_offset = base.saturating_add(u32::try_from(entry.rows).unwrap_or(u32::MAX));
                    for (offset, block) in blocks {
                        let start = base.saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
                        let end =
                            start.saturating_add(u32::try_from(block.count).unwrap_or(u32::MAX));
                        let hit_candidate = candidates.as_ref().is_none_or(|docs| {
                            while cand_idx < docs.len() && docs[cand_idx] < start {
                                cand_idx += 1;
                            }
                            cand_idx < docs.len() && docs[cand_idx] < end
                        });
                        if !hit_candidate || !block.possible(q, w) {
                            continue;
                        }
                        if let Some(d) = &mut diagnostics {
                            d.blocks_visited += 1;
                        }
                        visit_one(
                            &mut self.pages,
                            &self.db.store,
                            block,
                            candidates.as_deref().map(|docs| (start, &docs[cand_idx..])),
                            is_direct,
                            &plan,
                            q,
                            w,
                            &terms,
                            &allow,
                            &cancel,
                            &mut acc,
                            &mut matches,
                        )?;
                    }
                }
            }
        } else {
            for (&slot, blocks) in &self.db.head.blocks {
                let candidates = if let Ok(query) = &posting {
                    bucket_candidates(
                        &self.db.store,
                        &mut self.pages,
                        &mut self.posting_cache,
                        self.db.head.postings.get(&slot),
                        diagnostics.as_deref_mut(),
                        query,
                    )?
                } else {
                    None
                };
                if let Some(d) = &mut diagnostics {
                    d.bucket(candidates.as_deref());
                }
                if candidates.as_ref().is_some_and(Vec::is_empty) {
                    continue;
                }
                let mut doc_offset = 0_u32;
                let mut cand_idx = 0_usize;
                for block in blocks {
                    let end =
                        doc_offset.saturating_add(u32::try_from(block.count).unwrap_or(u32::MAX));
                    let start = doc_offset;
                    let hit_candidate = candidates.as_ref().is_none_or(|docs| {
                        while cand_idx < docs.len() && docs[cand_idx] < doc_offset {
                            cand_idx += 1;
                        }
                        cand_idx < docs.len() && docs[cand_idx] < end
                    });
                    doc_offset = end;
                    if !hit_candidate || !block.possible(q, w) {
                        continue;
                    }
                    let block = block.clone();
                    if let Some(d) = &mut diagnostics {
                        d.blocks_visited += 1;
                    }
                    visit_one(
                        &mut self.pages,
                        &self.db.store,
                        block,
                        candidates.as_deref().map(|docs| (start, &docs[cand_idx..])),
                        is_direct,
                        &plan,
                        q,
                        w,
                        &terms,
                        &allow,
                        &cancel,
                        &mut acc,
                        &mut matches,
                    )?;
                }
            }
        }
        if let Some(runs) = matches.runs.take() {
            return runs.finish(q, w, self.db.generation(), q.offset, &plan, &cancel);
        }
        let total = matches.total;
        let unique = matches.complete_frequencies(&cancel)?;
        let hits = matches.finish(q, w, &plan, &mut self.pages, &self.db.store, &cancel)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        let (facets, aggregate) = acc.finish_until(&cancel)?;
        Ok(Results {
            facets,
            aggregate,
            generations: Vec::new(),
            generation: self.db.generation(),
            total,
            unique,
            hits,
            summary: None,
            groups: Map::new(),
        })
    }
    fn general_supported(&self, q: &Request) -> bool {
        let hybrid = q.vector.is_some() && !q.text.trim().is_empty();
        self.db.all_binary()
            && matches!(q.order, Order::Relevance | Order::Recent)
            && self.db.head.weights.ranking(q).is_none()
            && q.stats.is_none()
            && q.group.is_none()
            && !q.explain
            && !hybrid
    }
}

// Weighted postings cover raw text bytes regardless of how the query is
// analysed. Other fields can also match tags absent from those postings.
// Only conjunctions preserve necessity. A bounded prefix of each literal
// suffices because the verifier still evaluates the entire filter.
fn required_literals<'a>(filter: &'a crate::Filter, out: &mut Vec<&'a str>) {
    use crate::Filter;
    if out.len() >= 8 {
        return;
    }
    match filter {
        Filter::Contains(field, key) if field == "text" && key.len() >= 3 => {
            out.push(&key[..key.char_indices().nth(32).map_or(key.len(), |(i, _)| i)]);
        }
        Filter::All(filters) => {
            for child in filters {
                required_literals(child, out);
            }
        }
        _ => {}
    }
}

enum PostingQuery<'a> {
    Primary(&'a [&'a str]),
    Weighted(&'a [&'a str]),
    Folded(weighted::Folded),
}

impl<'a> PostingQuery<'a> {
    fn plan(
        q: &Request,
        w: &crate::Weights,
        plan: &crate::engine::query::Plan,
        terms: &'a [&'a str],
        direct: bool,
        available: bool,
    ) -> Result<Self, &'static str> {
        if q.subsequence {
            return Err("subsequence");
        }
        if q.syntax {
            return Err("syntax");
        }
        if q.vector.is_some() {
            return Err("vector");
        }
        if q.analyser.is_some() {
            return Err("analyser");
        }
        if terms.is_empty() {
            return Err("empty");
        }
        if w.fields.len() == 1 && w.fields.contains_key("text") {
            if !direct {
                return Err("unsupported_fields");
            }
        } else if !terms.iter().any(|s| s.len() >= 3) {
            return Err("short_terms");
        }
        if !available {
            return Err("unpublished");
        }
        if direct {
            return Ok(Self::Primary(terms));
        }
        let mut analysed = false;
        if let Some(policy) = &w.policy {
            for (name, field) in policy {
                if let Some(analyser) = field.analyser
                    && w.fields.get(name).is_some_and(|weight| *weight > 0.)
                {
                    // NFC and expanding folds can change even an ASCII
                    // prefix. Raw byte postings cannot certify coverage.
                    if analyser.unicode17() {
                        return Err("field_analyser");
                    }
                    analysed = true;
                }
            }
        }
        if analysed {
            return weighted::Folded::new(plan, q.fuzzy)
                .map(Self::Folded)
                .ok_or("field_analyser");
        }
        Ok(Self::Weighted(terms))
    }
}

fn bucket_candidates(
    store: &impl Storage,
    pages: &mut Pages,
    cache: &mut Map<String, RetainedPosting>,
    entry: Option<&super::super::postings::PostingEntry>,
    mut diagnostics: Option<&mut PagedDiagnostics>,
    query: &PostingQuery<'_>,
) -> Result<Option<Vec<u32>>, Error> {
    let Some(entry) = entry else {
        return Ok(None);
    };
    let seg = if let Some(cached) = cache.get(&entry.name) {
        if let Some(d) = &mut diagnostics {
            d.posting_hits += 1;
        }
        Arc::clone(&cached.segment)
    } else {
        if let Some(d) = &mut diagnostics {
            d.posting_reads += 1;
        }
        let loaded = Arc::new(if matches!(query, PostingQuery::Primary(_)) {
            CachedPosting::Primary(super::super::postings::read(store, entry)?)
        } else {
            let Some(segment) = weighted::Segment::read(store, entry)? else {
                return Ok(None);
            };
            CachedPosting::Weighted(segment)
        });
        let est = loaded.approx_bytes();
        let used = pages.stats.used.saturating_add(pages.dir_bytes);
        if pages.options.cache > 0
            && pages.dir_bytes.saturating_add(est) <= pages.auxiliary_limit
            && used.saturating_add(est) <= pages.options.cache
        {
            let charge = pages
                .options
                .shared
                .as_ref()
                .and_then(|pool| pool.claim_primary(est));
            if pages.options.shared.is_none() || charge.is_some() {
                pages.dir_bytes = pages.dir_bytes.saturating_add(est);
                cache.insert(
                    entry.name.clone(),
                    RetainedPosting {
                        segment: Arc::clone(&loaded),
                        _charge: charge,
                    },
                );
            }
        }
        loaded
    };
    let mut reads = 0;
    let result = match (seg.as_ref(), query) {
        (CachedPosting::Weighted(s), PostingQuery::Weighted(terms)) => {
            s.intersect(store, terms, pages.options.workspace, &mut reads)?
        }
        (CachedPosting::Weighted(s), PostingQuery::Folded(probes)) => {
            s.folded_candidates(store, probes, pages.options.workspace, &mut reads)?
        }
        (CachedPosting::Primary(s), PostingQuery::Primary(terms)) => {
            let mut stats = super::super::postings::PostingStats::default();
            if let Some(docs) = s.intersect_trigram_and(terms, &mut stats)? {
                return Ok(Some(docs));
            }
            return Ok(Some(s.intersect_substring_and(terms, &mut stats)?));
        }
        _ => return Ok(None),
    };
    if let Some(d) = diagnostics {
        d.posting_reads += reads;
    }
    Ok(result)
}

fn child_tree_maybe_matches(
    entry: &super::super::directory::DirEntry,
    candidates: Option<&[u32]>,
    doc_offset: u32,
) -> bool {
    let Some(docs) = candidates else {
        return true;
    };
    let end = doc_offset.saturating_add(u32::try_from(entry.rows).unwrap_or(u32::MAX));
    let start_idx = docs.partition_point(|&d| d < doc_offset);
    start_idx < docs.len() && docs[start_idx] < end
}

#[allow(clippy::too_many_arguments)]
fn visit_one(
    pages: &mut Pages,
    store: &impl Storage,
    block: Block,
    candidates: Option<(u32, &[u32])>,
    is_direct: bool,
    plan: &crate::engine::Plan,
    q: &Request,
    w: &super::super::Weights,
    terms: &[&str],
    allow: &impl Fn(&str, &str) -> bool,
    cancel: &impl Fn() -> bool,
    acc: &mut Accumulator,
    matches: &mut Matches<'_>,
) -> Result<(), Error> {
    if is_direct {
        visit_block(
            pages, store, block, candidates, q, w, terms, allow, cancel, acc, matches,
        )
    } else {
        visit_general_block(
            pages, store, block, candidates, plan, q, w, terms, allow, cancel, acc, matches,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_general_block(
    pages: &mut Pages,
    store: &impl Storage,
    block: Block,
    candidates: Option<(u32, &[u32])>,
    plan: &crate::engine::Plan,
    q: &Request,
    w: &super::super::Weights,
    terms: &[&str],
    allow: &impl Fn(&str, &str) -> bool,
    cancel: &impl Fn() -> bool,
    acc: &mut Accumulator,
    matches: &mut Matches<'_>,
) -> Result<(), Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    let positions = sparse_rows(candidates, block.count);
    let data = pages.load_rows(store, &block, positions.as_deref())?;
    // IRB stores text and sparse strings verbatim. A required literal absent
    // from the whole decoded buffer cannot occur in any searchable field.
    // Matches in metadata or across boundaries still need exact verification.
    if !q.syntax
        && !q.subsequence
        && q.vector.is_none()
        && q.analyser.is_none()
        && !w
            .policy
            .as_ref()
            .is_some_and(|fields| fields.values().any(|f| f.analyser.is_some()))
        && let Some(term) = terms.iter().max_by_key(|t| t.len())
        && term.len() >= 3
        && data.positions.is_none()
        && memchr::memmem::find(&data.bytes, term.as_bytes()).is_none()
    {
        return Ok(());
    }
    // Candidate evaluation uses local offsets. Winners retain source ordinals
    // even if a later query replaces the cached subset before projection.
    let local = positions
        .as_deref()
        .map(|ids| data.locals(ids))
        .transpose()?;
    let records = pages.weighted_rows(
        &block,
        &data,
        local.as_deref(),
        q,
        w,
        matches.runs.is_some(),
    )?;
    let block = Arc::new(block);
    pages.rows_examined = pages.rows_examined.saturating_add(records.len() as u64);
    let recent = q.order == Order::Recent;
    for (i, r) in records.iter().enumerate() {
        if i % 64 == 0 && cancel() {
            return Err(Error::Cancelled);
        }
        if q.namespaces
            .as_ref()
            .is_some_and(|ns| !ns.contains(&r.namespace))
            || !allow(&r.namespace, &r.id)
            || !q.filter.accepts(r)
        {
            continue;
        }
        if let Some(runs) = &mut matches.runs {
            let mut candidate = Vec::new();
            crate::engine::Candidate::append(&mut candidate, r, q, w, plan)?;
            if let Some(row) = candidate.pop() {
                if super::super::binary::estimated_size(r).saturating_add(1024) > matches.left {
                    return Err(Error::Limit);
                }
                runs.push(&row, q, w)?;
            }
            continue;
        }
        let evidence = plan.evaluate(q, r.into(), w, false);
        let similarity = q.vector.as_ref().map(|v| v.score(r)).transpose()?.flatten();
        if evidence.is_none() && similarity.is_none() {
            continue;
        }
        acc.add_charged(r, q, &mut matches.left)?;
        let has_lexical = evidence.is_some();
        let lexical = evidence.map_or(0., |e| e.score);
        #[allow(clippy::cast_precision_loss)]
        let rank_score = if recent {
            r.time as f64
        } else {
            similarity
                .unwrap_or_default()
                .mul_add(w.vector, lexical * w.lexical)
        };
        let row = Row {
            ns: &r.namespace,
            id: &r.id,
            text: &r.text,
            time: r.time,
        };
        matches.push_general(
            Ranked {
                row,
                lexical: if has_lexical {
                    lexical
                } else {
                    similarity.unwrap_or_default()
                },
                score: rank_score,
                recent,
                position: (0, positions.as_ref().map_or(i, |ids| ids[i])),
            },
            &block,
            has_lexical,
            similarity,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn visit_block(
    pages: &mut Pages,
    store: &impl Storage,
    block: Block,
    candidates: Option<(u32, &[u32])>,
    q: &Request,
    w: &super::super::Weights,
    terms: &[&str],
    allow: &impl Fn(&str, &str) -> bool,
    cancel: &impl Fn() -> bool,
    acc: &mut Accumulator,
    matches: &mut Matches<'_>,
) -> Result<(), Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    let sparse = sparse_rows(candidates, block.count)
        .filter(|_| !matches!(q.filter, crate::Filter::AnyRecord) && q.vector.is_none());
    let data = pages.load_rows(store, &block, sparse.as_deref())?;
    let page = data.open(block.count)?;
    let block = Arc::new(block);
    let eligible = |row: Row<'_>| {
        q.namespaces.as_ref().is_none_or(|ns| ns.contains(row.ns)) && allow(row.ns, row.id)
    };
    if let Some(v) = &q.vector {
        return scan_vector(&page, &block, v, w.vector, &eligible, cancel, matches);
    }
    let mask = page.mask(terms);
    if mask == 0 {
        return Ok(());
    }
    if let Some(ids) = sparse {
        let local = data.locals(&ids)?;
        pages.rows_examined = pages.rows_examined.saturating_add(ids.len() as u64);
        for ((record, i), index) in page
            .candidates(q, Some(&local), None)?
            .iter()
            .zip(ids)
            .zip(local)
        {
            let row = page.rows[index];
            if cancel() {
                return Err(Error::Cancelled);
            }
            if eligible(row)
                && q.filter.accepts_text(record, row.text)
                && terms.iter().all(|term| row.text.contains(term))
            {
                acc.add_charged(record, q, &mut matches.left)?;
                matches.push(
                    ranked(row, terms, w, q.order == Order::Recent, (0, i)),
                    &block,
                )?;
            }
        }
        return Ok(());
    }
    pages.rows_examined = pages.rows_examined.saturating_add(block.count as u64);
    let (bits, exact) = page.fragments.restrict(terms, block.count);
    let attrs = attributes(&page, q)?;
    for (i, row) in page.rows.into_iter().enumerate() {
        if i % 64 == 0 && cancel() {
            return Err(Error::Cancelled);
        }
        if bits[i / 64] >> (i % 64) & 1 == 0
            || !Page::selected(mask, i)
            || !eligible(row)
            || !exact && !terms.iter().all(|term| row.text.contains(term))
        {
            continue;
        }
        if let Some(records) = &attrs {
            if !q.filter.accepts_text(&records[i], row.text) {
                continue;
            }
            acc.add_charged(&records[i], q, &mut matches.left)?;
        }
        matches.push(
            ranked(row, terms, w, q.order == Order::Recent, (0, i)),
            &block,
        )?;
    }
    Ok(())
}

fn scan_vector(
    page: &Page<'_>,
    block: &Arc<Block>,
    v: &crate::Vector,
    weight: f64,
    eligible: &impl Fn(Row<'_>) -> bool,
    cancel: &impl Fn() -> bool,
    matches: &mut Matches<'_>,
) -> Result<(), Error> {
    page.column(&v.field, |i, values| {
        if i % 64 == 0 && cancel() {
            return Err(Error::Cancelled);
        }
        let row = page.rows[i];
        if !eligible(row) {
            return Ok(());
        }
        if values.iter().any(|x| !x.is_finite()) {
            return Err(Error::Invalid);
        }
        let lexical = v.score_slice(values)?;
        matches.push_general(
            Ranked {
                row,
                lexical,
                score: lexical.mul_add(weight, 0.),
                recent: false,
                position: (0, i),
            },
            block,
            false,
            Some(lexical),
        )
    })
}

fn empty_results(q: &Request, generation: u64) -> Results {
    Results {
        facets: q.facets.iter().map(|k| (k.clone(), Map::new())).collect(),
        aggregate: q.aggregate.as_ref().map(|_| crate::Bucket::default()),
        generations: Vec::new(),
        generation,
        total: 0,
        unique: 0,
        hits: Vec::new(),
        summary: None,
        groups: Map::new(),
    }
}

struct Winner {
    block: Arc<Block>,
    index: usize,
    group: usize,
    ns: Zeroizing<String>,
    id: Zeroizing<String>,
    time: i64,
    score: f64,
    lexical: f64,
    has_lexical: bool,
    similarity: Option<f64>,
    recent: bool,
}
impl Winner {
    fn rank(&self) -> Ranked<'_> {
        Ranked {
            row: Row {
                ns: &self.ns,
                id: &self.id,
                text: "",
                time: self.time,
            },
            position: (0, self.index),
            score: self.score,
            lexical: self.lexical,
            recent: self.recent,
        }
    }
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.ns.len() + self.id.len()
    }
}
impl Ord for Winner {
    fn cmp(&self, b: &Self) -> Ordering {
        self.rank().cmp(&b.rank())
    }
}
impl PartialOrd for Winner {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl PartialEq for Winner {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b).is_eq()
    }
}
impl Eq for Winner {}

struct Matches<'a> {
    runs: Option<Ranking<'a>>,
    winner_texts: Vec<Zeroizing<String>>,
    frequencies: Option<crate::external::Sort<'a, (String, Option<usize>)>>,
    total: usize,
    ids: Dictionary,
    counts: Vec<usize>,
    distinct: Option<HashMap<usize, Winner>>,
    top: BinaryHeap<Winner>,
    k: usize,
    left: usize,
}
impl Matches<'_> {
    fn new(q: &Request, workspace: usize) -> Self {
        Self {
            total: 0,
            runs: None,
            winner_texts: Vec::new(),
            frequencies: None,
            ids: Dictionary::default(),
            counts: Vec::new(),
            distinct: q.distinct.then(HashMap::new),
            top: BinaryHeap::new(),
            k: if q.limit == 0 {
                0
            } else {
                q.offset.saturating_add(q.limit)
            },
            left: workspace,
        }
    }
    fn push(&mut self, item: Ranked<'_>, block: &Arc<Block>) -> Result<(), Error> {
        self.push_general(item, block, true, None)
    }
    fn push_general(
        &mut self,
        item: Ranked<'_>,
        block: &Arc<Block>,
        has_lexical: bool,
        similarity: Option<f64>,
    ) -> Result<(), Error> {
        self.total = self.total.checked_add(1).ok_or(Error::Limit)?;
        let row = item.row;
        let group = if let Some(sort) = &mut self.frequencies {
            if row.text.len() > self.left {
                return Err(Error::Limit);
            }
            sort.push((row.text.to_owned(), None), row.text.len())?;
            0
        } else {
            let group = self.ids.intern_charged(row.text, &mut self.left)? as usize;
            if group == self.counts.len() {
                self.counts.push(0);
            }
            self.counts[group] += 1;
            group
        };
        if self.k == 0 {
            return Ok(());
        }
        let old = if let Some(best) = &self.distinct {
            best.get(&group)
        } else if self.top.len() == self.k {
            self.top.peek()
        } else {
            None
        };
        if let Some(previous) = old {
            if item >= previous.rank() {
                return Ok(());
            }
            self.left += previous.bytes();
        }
        // Reuse the evicted winner's slot. Ordinary searches keep the
        // original winner size and do not pay for scratch-only text.
        let group = if self.frequencies.is_some() {
            let slot = if let Some(previous) = old {
                self.left += self.winner_texts[previous.group].len();
                previous.group
            } else {
                self.left = self
                    .left
                    .checked_sub(size_of::<String>())
                    .ok_or(Error::Limit)?;
                self.winner_texts.push(Zeroizing::new(String::new()));
                self.winner_texts.len() - 1
            };
            self.left = self.left.checked_sub(row.text.len()).ok_or(Error::Limit)?;
            self.winner_texts[slot] = Zeroizing::new(row.text.to_owned());
            slot
        } else {
            group
        };
        self.left = self
            .left
            .checked_sub(size_of::<Winner>() + row.ns.len() + row.id.len())
            .ok_or(Error::Limit)?;
        let winner = Winner {
            block: block.clone(),
            index: item.position.1,
            group,
            ns: Zeroizing::new(row.ns.to_owned()),
            id: Zeroizing::new(row.id.to_owned()),
            time: row.time,
            score: item.score,
            lexical: item.lexical,
            has_lexical,
            similarity,
            recent: item.recent,
        };
        if let Some(best) = &mut self.distinct {
            best.insert(group, winner);
        } else {
            super::retain(&mut self.top, winner, self.k);
        }
        Ok(())
    }
    // Data sorts before winner markers for equal text. Only winners need
    // their individual frequencies retained after the final merge.
    fn complete_frequencies(&mut self, cancel: &impl Fn() -> bool) -> Result<usize, Error> {
        let Some(mut sort) = self.frequencies.take() else {
            return Ok(self.counts.len());
        };
        self.counts.resize(self.winner_texts.len(), 0);
        for (index, text) in std::mem::take(&mut self.winner_texts)
            .into_iter()
            .enumerate()
        {
            self.left += text.len() + size_of::<String>() - size_of::<usize>();
            sort.push((text.to_string(), Some(index)), text.len())?;
        }
        let mut unique = 0;
        let mut previous = None;
        let mut count = 0;
        for (i, item) in sort.ordered()?.enumerate() {
            if i % 1024 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let (text, marker) = item?;
            if previous.as_ref() != Some(&text) {
                unique += 1;
                previous = Some(text);
                count = 0;
            }
            if let Some(index) = marker {
                if count == 0 {
                    return Err(Error::Invalid);
                }
                *self.counts.get_mut(index).ok_or(Error::Invalid)? = count;
            } else {
                count += 1;
            }
        }
        Ok(unique)
    }
    fn finish(
        mut self,
        q: &Request,
        w: &super::super::Weights,
        plan: &crate::engine::Plan,
        pages: &mut Pages,
        store: &impl Storage,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<crate::Hit>, Error> {
        drop(self.ids);
        if let Some(best) = self.distinct {
            for winner in best.into_values() {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                super::retain(&mut self.top, winner, self.k);
            }
        }
        let mut budget = self.left.min(16 << 20);
        let winners: Vec<_> = self
            .top
            .into_sorted_vec()
            .into_iter()
            .skip(q.offset)
            .collect();
        if q.select.is_empty() && !q.highlight {
            return winners
                .into_iter()
                .map(|winner| {
                    if cancel() {
                        return Err(Error::Cancelled);
                    }
                    let frequency = self.counts[winner.group];
                    let mut hit = winner.rank().hit(q, &[], frequency, &mut budget)?;
                    if winner.similarity.is_some() {
                        hit.similarity = winner.similarity;
                    }
                    if !winner.has_lexical {
                        hit.lexical = None;
                    }
                    Ok(hit)
                })
                .collect();
        }
        // Group projected/highlighted winners by block so each evicted page is loaded and opened once.
        let mut by_block: Map<&str, (&Arc<Block>, Vec<usize>)> = Map::new();
        for (pos, winner) in winners.iter().enumerate() {
            by_block
                .entry(winner.block.name.as_str())
                .or_insert_with(|| (&winner.block, Vec::new()))
                .1
                .push(pos);
        }
        let mut hits: Vec<Option<crate::Hit>> = (0..winners.len()).map(|_| None).collect();
        for (block, positions) in by_block.into_values() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let mut ids = positions
                .iter()
                .map(|&pos| winners[pos].index)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            let data = pages.load_rows(store, block, Some(&ids))?;
            let page = data.open(block.count)?;
            let records = if q.highlight {
                Some(page.candidates(q, None, Some(w))?)
            } else {
                None
            };
            for pos in positions {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                let winner = &winners[pos];
                let frequency = self.counts[winner.group];
                let mut rank = winner.rank();
                let index = data.local(winner.index)?;
                rank.position.1 = index;
                rank.row = page.rows[index];
                let mut hit = if q.select.is_empty() {
                    rank.hit(q, &[], frequency, &mut budget)?
                } else {
                    rank.hit_from_page(&page, q, frequency, &mut budget)?
                };
                if winner.similarity.is_some() {
                    hit.similarity = winner.similarity;
                }
                if !winner.has_lexical {
                    hit.lexical = None;
                }
                if let Some(records) = &records
                    && let Some(evidence) = plan.evaluate(q, (&records[index]).into(), w, true)
                {
                    let span_bytes: usize = evidence
                        .spans
                        .iter()
                        .map(|s| size_of::<crate::Span>() + s.field.len())
                        .sum();
                    budget = budget.checked_sub(span_bytes).ok_or(Error::Limit)?;
                    hit.spans = evidence.spans;
                }
                hits[pos] = Some(hit);
            }
        }
        hits.into_iter().map(|h| h.ok_or(Error::Invalid)).collect()
    }
}

impl<S: Storage> PagedReader<S> {
    pub(in crate::engine::durable) fn lookup_batch(
        &mut self,
        batch: &mut super::super::unified::Lookup<'_>,
        positions: Vec<usize>,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        use super::super::{ranges, unified::wanted};
        let root = &self.db.head;
        root.weights.check_query(batch.q)?;
        let store = &self.db.store;
        let keys = batch.keys;
        let mut walk = ranges::LookupWalk::new(root, keys, positions)?;
        while let Some((dir, group)) = walk.next(cancel, |id, name| {
            load_route(&self.db, &mut self.pages, id, name, true)
        })? {
            let targets = wanted(keys, group);
            let leaf_rows = dir.rows;
            let point = if targets.len() == 1 {
                targets.keys().next().copied()
            } else {
                None
            };
            let candidates = self
                .secondary
                .iter()
                .find(|i| i.fields.primary())
                .map(|i| {
                    i.positions(
                        targets.keys().copied(),
                        cancel,
                        &mut self.pages.locator_bytes,
                    )
                })
                .transpose()?;
            let mut offset = 0usize;
            let mut stack = vec![dir];
            while let Some(node) = stack.pop() {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                if !contains_doc(candidates.as_deref(), offset, node.rows) {
                    offset = offset.checked_add(node.rows).ok_or(Error::Limit)?;
                    continue;
                }
                if node.tree {
                    stack.extend(
                        load_dir_node(store, &mut self.pages, &node)?
                            .into_iter()
                            .rev()
                            .map(|c| c.entry),
                    );
                    continue;
                }
                let blocks = load_dir(store, &mut self.pages, &node)?;
                let mut queued = Vec::new().into_iter();
                for (i, block) in blocks.iter().enumerate() {
                    if cancel() {
                        return Err(Error::Cancelled);
                    }
                    let possible = contains_doc(candidates.as_deref(), offset, block.count);
                    offset = offset.checked_add(block.count).ok_or(Error::Limit)?;
                    if !possible {
                        continue;
                    }
                    block.validate()?;
                    if !block.binary {
                        return Err(Error::Invalid);
                    }
                    if queued.len() == 0
                        && i + 1 < blocks.len()
                        && !self.pages.blocks.contains_key(&block.name)
                    {
                        queued = self
                            .pages
                            .plan_group(
                                store,
                                &blocks[i..],
                                offset - block.count,
                                candidates.as_deref(),
                                *batch.budget,
                            )?
                            .into_iter();
                    }
                    let records = self.pages.lookup_page(
                        store,
                        block,
                        queued.next(),
                        (offset, candidates.as_deref()),
                        point.filter(|_| block.count < leaf_rows),
                        (&targets, batch.q),
                    )?;
                    for record in records {
                        root.weights.check_record(&record)?;
                        let indices = targets
                            .get(&(record.namespace.as_str(), record.id.as_str()))
                            .ok_or(Error::Invalid)?;
                        batch.project(&record, indices)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl<S: Storage> PagedReader<S> {
    pub(in crate::engine::durable) fn attach_shards(
        &mut self,
        dir: &std::path::Path,
        fields: crate::SecondaryFields,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        let index = super::super::secondary::attach(&self.db.head, dir, fields, &cancel)?;
        self.secondary.retain(|old| old.fields != index.fields);
        self.secondary.push(index);
        Ok(())
    }
    pub(in crate::engine::durable) fn attach_secondary(
        &mut self,
        path: &std::path::Path,
        fields: crate::SecondaryFields,
        digest: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        if self.db.head.version != 4 {
            return Err(Error::Unavailable);
        }
        let index = super::super::secondary::Secondary::open(
            &self.db.store,
            self.generation(),
            path,
            fields,
            digest,
            cancel,
        )?;
        self.secondary.retain(|old| old.fields != index.fields);
        self.secondary
            .push(super::super::secondary::Attached::single(index));
        Ok(())
    }
}

fn sparse_rows(candidates: Option<(u32, &[u32])>, count: usize) -> Option<Vec<usize>> {
    candidates.and_then(|(start, docs)| {
        let n = docs.partition_point(|&doc| ((doc - start) as usize) < count);
        // Dense pages are cheaper to materialise linearly.
        (n <= count / 2).then(|| {
            docs[..n]
                .iter()
                .map(|&doc| (doc - start) as usize)
                .collect::<Vec<_>>()
        })
    })
}

fn contains_doc(docs: Option<&[u32]>, start: usize, rows: usize) -> bool {
    docs.is_none_or(|ids| {
        ids.get(ids.partition_point(|&id| (id as usize) < start))
            .is_some_and(|&id| (id as usize) < start.saturating_add(rows))
    })
}
