//! Version four keeps only the first five routing bits in the commit.
//! The incremental writer never expands the complete tree.
mod encoding;
mod group;
pub(super) use group::Monitor;
pub use group::*;
mod layout;
mod reuse;
pub(super) use reuse::Reuse;
mod stream;
mod wal;
pub use layout::*;
pub use wal::*;
mod upgrade;
use super::{
    Arc, Changes, Database, Deserialize, Digest, Error, FileStore, Manifest, Map, Options, Record,
    Serialize, Sha256, Storage, WriteKeys, Zeroizing, binary, content_name, decode, directory,
    generation, partition, postings, publish,
    routing::{MAX_DEPTH, children, hash, marker},
};
use std::path::Path;
pub(super) use stream::stage;
pub use stream::{import_stream, import_stream_with_leaf_rows};

const BASE: u64 = 32;
const PAGE_LIMIT: usize = 16 << 10;
const TARGET: usize = 4 << 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    id: u64,
    node: Node,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Node {
    Branch([Option<String>; 2]),
    Leaf {
        directory: directory::DirEntry,
        summary: Option<Vec<u64>>,
        posting: Option<postings::PostingEntry>,
    },
}

const LOG_STAGE: &str = "staged-edits-v1-";
/// Caller holds the writer lease. Collection can reclaim interrupted installs.
pub(super) fn staged_file(parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(LOG_STAGE)
        .rand_bytes(16)
        .tempfile_in(parent)
}

pub(super) fn journal_object(name: &str) -> bool {
    content_name(name, "wal-")
        || content_name(name, "wal-a-")
        || content_name(name, "wal-b-")
        || name
            .strip_prefix(LOG_STAGE)
            .is_some_and(|tail| tail.len() == 16 && tail.bytes().all(|b| b.is_ascii_alphanumeric()))
}
pub(super) fn valid(name: &str) -> bool {
    content_name(name, "range-")
}

pub(super) fn validate(root: &Manifest) -> Result<(), Error> {
    if root.version == 4 {
        if !root.splits.is_empty()
            || !root.directory.is_empty()
            || !root.postings.is_empty()
            || root
                .ranges
                .iter()
                .any(|(&id, name)| id >= BASE || !valid(name))
        {
            return Err(Error::Invalid);
        }
    } else if !root.ranges.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn address(data: &[u8]) -> String {
    crate::digest_path("range-", &Sha256::digest(data), "")
}

fn parse(id: u64, name: &str, data: &[u8], summaries: bool) -> Result<Node, Error> {
    if data.len() > PAGE_LIMIT || address(data) != name {
        return Err(Error::Invalid);
    }
    let page: Page = serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
    if page.id != id {
        return Err(Error::Invalid);
    }
    match &page.node {
        Node::Branch(pair) => {
            if marker(id).ilog2() >= MAX_DEPTH || pair.iter().flatten().any(|n| !valid(n)) {
                return Err(Error::Invalid);
            }
        }
        Node::Leaf {
            directory,
            summary,
            posting,
        } => {
            directory.validate()?;
            if directory.count > directory.rows
                || summary.as_ref().map(Vec::len) != summaries.then_some(256)
            {
                return Err(Error::Invalid);
            }
            if let Some(p) = posting {
                p.validate()?;
            }
        }
    }
    Ok(page.node)
}

fn put(store: &mut impl Storage, id: u64, node: Node) -> Result<String, Error> {
    let data = serde_json::to_vec(&Page { id, node }).map_err(|_| Error::Invalid)?;
    if data.len() > PAGE_LIMIT {
        return Err(Error::Limit);
    }
    let name = address(&data);
    match store.create(&name, &data) {
        Ok(()) => (),
        Err(Error::AlreadyExists) => {
            if *store.get(&name)? != data {
                return Err(Error::Invalid);
            }
        }
        Err(e) => return Err(e),
    }
    Ok(name)
}

pub(super) fn expand(
    root: Manifest,
    read: impl FnMut(&str) -> Result<Zeroizing<Vec<u8>>, Error>,
) -> Result<Manifest, Error> {
    expand_since(root, None, read)
}

// A hash authenticates the entire subtree at this position. Only compare
// siblings reached through a checked parent at the same routing prefix.
pub(super) fn expand_since(
    mut root: Manifest,
    prior: Option<&Manifest>,
    mut read: impl FnMut(&str) -> Result<Zeroizing<Vec<u8>>, Error>,
) -> Result<Manifest, Error> {
    if root.version != 4 || root.ranges.is_empty() {
        return Ok(root);
    }
    let prior = prior.filter(|p| {
        p.version == 4
            && p.generation.checked_add(1) == Some(root.generation)
            && p.summaries.is_some() == root.summaries.is_some()
    });
    let mut todo: Vec<_> = std::mem::take(&mut root.ranges)
        .into_iter()
        .map(|(id, name)| {
            let old = prior.and_then(|p| p.ranges.get(&id)).cloned();
            (id, name, old)
        })
        .collect();
    let mut total = 0usize;
    while let Some((id, name, old)) = todo.pop() {
        if old.as_ref() == Some(&name) {
            continue;
        }
        match parse(id, &name, &read(&name)?, root.summaries.is_some())? {
            Node::Branch(pair) => {
                root.splits.push(id);
                let previous = if let Some(key) = old
                    && let Node::Branch(nodes) =
                        parse(id, &key, &read(&key)?, root.summaries.is_some())?
                {
                    nodes
                } else {
                    [None, None]
                };
                for ((child, n), before) in children(id).into_iter().zip(pair).zip(previous) {
                    if let Some(key) = n {
                        todo.push((child, key, before));
                    }
                }
            }
            Node::Leaf {
                directory,
                summary,
                posting,
            } => {
                total = total.checked_add(directory.rows).ok_or(Error::Limit)?;
                root.directory.insert(id, directory);
                if let (Some(s), Some(bits)) = (&mut root.summaries, summary) {
                    s.insert(id, bits);
                }
                if let Some(p) = posting {
                    root.postings.insert(id, p);
                }
            }
        }
    }
    root.splits.sort_unstable();
    root.validate_routing()?;
    Ok(root)
}

fn subtree(
    store: &mut impl Storage,
    root: &Manifest,
    id: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    let node = if root.splits.binary_search(&id).is_ok() {
        let [a, b] = children(id);
        Node::Branch([
            subtree(store, root, a, cancel)?,
            subtree(store, root, b, cancel)?,
        ])
    } else if let Some(entry) = root.directory.get(&id) {
        Node::Leaf {
            directory: entry.clone(),
            summary: root.summaries.as_ref().map(|s| s[&id].clone()),
            posting: root.postings.get(&id).cloned(),
        }
    } else {
        return Ok(None);
    };
    put(store, id, node).map(Some)
}

pub(super) fn pack(
    store: &mut impl Storage,
    root: &Manifest,
    cancel: &dyn Fn() -> bool,
) -> Result<Manifest, Error> {
    let mut ranges = Map::new();
    for id in 0..BASE {
        if let Some(name) = subtree(store, root, id, cancel)? {
            ranges.insert(id, name);
        }
    }
    Ok(Manifest {
        version: 4,
        ranges,
        blocks: Map::new(),
        directory: Map::new(),
        postings: Map::new(),
        compression: root.compression,
        weights: root.weights.clone(),
        generation: root.generation,
        splits: Vec::new(),
        summaries: root.summaries.as_ref().map(|_| Map::new()),
        catalogue: root.catalogue.clone(),
    })
}

type Edits = Map<(String, String), Option<Arc<Record>>>;

pub(super) const fn belongs(id: u64, bits: u64) -> bool {
    let bit = marker(id);
    (bit | (bits & (bit - 1))) - BASE == id
}

fn size(rows: &Edits) -> usize {
    rows.values()
        .flatten()
        .fold(0usize, |n, r| n.saturating_add(binary::estimated_size(r)))
}

fn divide(id: u64, edits: Edits) -> [Edits; 2] {
    let mut pair = [Map::new(), Map::new()];
    for (key, value) in edits {
        let index = usize::from(hash(&key.0, &key.1) & marker(id) != 0);
        pair[index].insert(key, value);
    }
    pair
}

struct Writer<'a> {
    block_rows: layout::Packing,
    leaf_rows: usize,
    db: Database<FileStore>,
    cancel: &'a dyn Fn() -> bool,
}

impl Writer<'_> {
    fn check(&self) -> Result<(), Error> {
        if (self.cancel)() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    fn roots(&mut self, touched: Map<u64, Edits>) -> Result<bool, Error> {
        let mut changed = false;
        for (id, edits) in touched {
            let old = self.db.head.ranges.remove(&id);
            let updated = self.edit(id, old.clone(), edits, false)?;
            changed |= updated != old;
            if let Some(name) = updated {
                self.db.head.ranges.insert(id, name);
            }
        }
        Ok(changed)
    }

    fn construct(&mut self, mut touched: Map<u64, Edits>) -> Result<bool, Error> {
        if touched.len() < 2 || !self.db.store.monitor.as_ref().is_some_and(|m| m.parallel()) {
            return self.roots(touched);
        }
        // Only live checkpoint writers opt in. Recovery and cancellable callers
        // stay serial. Both sets of names share the parent's directory barrier.
        let split = *touched
            .keys()
            .nth(touched.len() / 2)
            .ok_or(Error::Invalid)?;
        let other = touched.split_off(&split);
        let mut store = self.db.store.share()?;
        store.begin_objects();
        let mut head = self.db.head.clone();
        head.ranges = self.db.head.ranges.split_off(&split);
        let block_rows = self.block_rows.clone();
        let leaf_rows = self.leaf_rows;
        std::thread::scope(|scope| {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let mut writer = Writer {
                        db: Database::from_manifest(store, head, Options::default()),
                        block_rows,
                        leaf_rows,
                        cancel: &|| false,
                    };
                    let changed = writer.roots(other)?;
                    writer.db.store.flush_objects()?;
                    Ok::<_, Error>((changed, writer.db.head.ranges))
                })
                .map_err(|_| Error::Unavailable)?;
            let local = self.roots(touched);
            let (changed, ranges) = worker.join().map_err(|_| Error::Unavailable)??;
            self.db.head.ranges.extend(ranges);
            Ok(local? || changed)
        })
    }

    fn build(&mut self, id: u64, rows: Edits) -> Result<Option<String>, Error> {
        self.build_with(id, rows, Reuse::default())
    }

    fn build_with(&mut self, id: u64, rows: Edits, reuse: Reuse) -> Result<Option<String>, Error> {
        self.check()?;
        if rows.is_empty() && reuse.skipped.is_empty() {
            return Ok(None);
        }
        if rows.len() > self.leaf_rows || (rows.len() > 1 && size(&rows) > TARGET) {
            if !reuse.skipped.is_empty() {
                return Err(Error::Invalid);
            }
            if marker(id).ilog2() >= MAX_DEPTH {
                return Err(Error::Limit);
            }
            drop(reuse);
            let [a, b] = children(id);
            let [left, right] = divide(id, rows);
            let node = Node::Branch([self.build(a, left)?, self.build(b, right)?]);
            return put(&mut self.db.store, id, node).map(Some);
        }
        self.pack_leaf(id, &rows, reuse).map(Some)
    }

    fn pack_leaf(&mut self, id: u64, rows: &Edits, mut reuse: Reuse) -> Result<String, Error> {
        let monitor = self.db.store.monitor.clone();
        let cap = self
            .block_rows
            .fixed_rows()
            .filter(|_| monitor.as_ref().is_some_and(|m| m.incremental()));
        let mut ends = Vec::new();
        let mut skipped = Vec::with_capacity(reuse.skipped.len());
        let packing = self.db.store.clock();
        let mut blocks = Vec::new();
        let mut records: Vec<_> = rows.values().flatten().map(AsRef::as_ref).collect();
        if self.block_rows.groups(&mut records) {
            let mut rest = records.as_slice();
            while !rest.is_empty() || !reuse.skipped.is_empty() {
                self.check()?;
                let consumed = records.len() - rest.len();
                if reuse.skipped.front().is_some_and(|s| s.0 == consumed) {
                    let (_, block, end) = reuse.skipped.pop_front().ok_or(Error::Invalid)?;
                    skipped.push(blocks.len());
                    ends.push(end);
                    blocks.push(block);
                    continue;
                }
                if rest.is_empty() {
                    return Err(Error::Invalid);
                }
                let (part, next) = rest.split_at(self.block_rows.end(rest));
                if cap.is_some() {
                    let last = part.last().ok_or(Error::Invalid)?;
                    ends.push(reuse::Boundary {
                        upper: (last.namespace.clone(), last.id.clone()),
                        bytes: part.iter().map(|r| binary::estimated_size(r)).sum(),
                    });
                }
                self.db.pack_rows(
                    id,
                    &mut blocks,
                    part.to_vec(),
                    false,
                    monitor.as_deref(),
                    &mut reuse,
                )?;
                rest = next;
            }
        } else {
            self.db.pack_rows(
                id,
                &mut blocks,
                records,
                true,
                monitor.as_deref(),
                &mut reuse,
            )?;
        }
        if let Some((m, start)) = packing {
            m.add(start, |s| &mut s.pack_ns);
        }
        self.db.write_keys = WriteKeys::default();
        let name = self.write_leaf(id, &blocks)?;
        // Incremental publication rechecks every object in a changed leaf.
        // A no-op produces an identical node and is pruned by that walk.
        if reuse.prior.as_ref() == Some(&name) {
            let reading = self.db.store.clock();
            for i in skipped {
                let block = &blocks[i];
                let data = self.fetch_stored(block)?;
                if self.db.store.block_id(&data) != block.name {
                    return Err(Error::Invalid);
                }
            }
            if let Some((m, start)) = reading {
                m.add(start, |s| &mut s.leaf_read_ns);
            }
        }
        // An oversized group may have split again inside pack_rows. Only
        // retain boundaries when every group emitted exactly one block.
        if let (Some(m), Some(rows)) = (monitor, cap)
            && ends.len() > 1
            && ends.len() == blocks.len()
        {
            m.retain_bounds(
                id,
                reuse::Bounds {
                    name: name.clone(),
                    rows,
                    ends: ends.into_boxed_slice(),
                },
            );
        }
        Ok(name)
    }

    fn write_leaf(&mut self, id: u64, blocks: &[super::Block]) -> Result<String, Error> {
        let compression = self.db.compression();
        let directory = directory::write_tree(&mut self.db.store, blocks, compression)?;
        if directory::read_all(&self.db.store, &directory)? != blocks {
            return Err(Error::Invalid);
        }
        let node = Node::Leaf {
            directory,
            summary: self
                .db
                .head
                .summaries
                .as_ref()
                .map(|_| partition::summary(blocks)),
            posting: None,
        };
        put(&mut self.db.store, id, node)
    }

    fn edit(
        &mut self,
        id: u64,
        old: Option<String>,
        edits: Edits,
        insert_only: bool,
    ) -> Result<Option<String>, Error> {
        self.check()?;
        if edits.is_empty() {
            return Ok(old);
        }
        if let Some(name) = old {
            let routing = self.db.store.clock();
            let data = self.db.store.get(&name)?;
            let node = parse(id, &name, &data, self.db.head.summaries.is_some())?;
            if let Some((m, start)) = routing {
                m.add(start, |s| &mut s.routing_ns);
            }
            match node {
                Node::Branch([l, r]) => {
                    let [a, b] = children(id);
                    let [left, right] = divide(id, edits);
                    let node = Node::Branch([
                        self.edit(a, l, left, insert_only)?,
                        self.edit(b, r, right, insert_only)?,
                    ]);
                    return put(&mut self.db.store, id, node).map(Some);
                }
                Node::Leaf {
                    directory, summary, ..
                } => {
                    let mut bounds = None;
                    if let Some(m) = &self.db.store.monitor {
                        m.visit(id);
                        if m.incremental() && !insert_only {
                            bounds = m.take_bounds(id);
                        }
                    }
                    if let Some(index) = bounds
                        && index.name == name
                        && self.block_rows.fixed_rows() == Some(index.rows)
                        && directory.codec == Some(self.db.compression())
                        && directory.count == index.ends.len()
                        && directory.rows.saturating_add(edits.len()) <= self.leaf_rows
                        && index
                            .ends
                            .iter()
                            .map(|end| end.bytes)
                            .sum::<usize>()
                            .saturating_add(size(&edits))
                            <= TARGET
                    {
                        return self.rewrite_indexed(id, &directory, index, edits);
                    }
                    return self.rewrite(id, directory, summary, edits, insert_only);
                }
            }
        }
        let mut rows = edits;
        rows.retain(|_, v| v.is_some());
        self.build(id, rows)
    }

    fn rewrite(
        &mut self,
        id: u64,
        entry: directory::DirEntry,
        summary: Option<Vec<u64>>,
        edits: Edits,
        insert_only: bool,
    ) -> Result<Option<String>, Error> {
        let reading = self.db.store.clock();
        let mut rows = Edits::new();
        let mut staged = None;
        let mut count = 0usize;
        let expected = entry.rows;
        let cache = entry.count > 1 && expected <= binary::ROWS && !insert_only;
        let mut reuse = Reuse::default();
        let mut todo = vec![entry];
        let mut mask = vec![0u64; 256];
        let mut bytes = 0usize;
        while let Some(page) = todo.pop() {
            self.check()?;
            if page.tree {
                todo.extend(
                    directory::read_node(&self.db.store, &page)?
                        .into_iter()
                        .map(|c| c.entry),
                );
                continue;
            }
            for block in directory::read(&self.db.store, &page)? {
                self.check()?;
                for (word, bits) in mask.iter_mut().zip(&block.grams) {
                    *word |= bits;
                }
                count = count.checked_add(block.count).ok_or(Error::Limit)?;
                let remember = (cache && staged.is_none()).then_some(&mut reuse);
                bytes = bytes.saturating_add(self.load_rows(id, block, &mut rows, remember)?);
                // Repartition a legacy oversized leaf incrementally. Flush only
                // between blocks so a single valid large record always fits.
                if count < expected && (rows.len() >= binary::ROWS || bytes >= TARGET) {
                    reuse = Reuse::default();
                    staged = self.edit(id, staged, std::mem::take(&mut rows), true)?;
                    bytes = 0;
                }
            }
        }
        if count != expected || summary.is_some_and(|s| s != mask) {
            return Err(Error::Invalid);
        }
        if let Some((m, start)) = reading {
            m.add(start, |s| &mut s.leaf_read_ns);
        }
        if staged.is_some() {
            staged = self.edit(id, staged, rows, true)?;
            return self.edit(id, staged, edits, insert_only);
        }
        for (key, value) in edits {
            if value.is_some() {
                if rows.insert(key, value).is_some() && insert_only {
                    return Err(Error::Invalid);
                }
            } else {
                rows.remove(&key);
            }
        }
        self.build_with(id, rows, reuse)
    }
}

// FileStore::list would allocate one name per immutable object on every edit.
pub(super) fn latest(store: &FileStore, cancel: &dyn Fn() -> bool) -> Result<u64, Error> {
    let mut head = 0;
    for (i, file) in std::fs::read_dir(&store.root)
        .map_err(|_| Error::Unavailable)?
        .enumerate()
    {
        if i % 256 == 0 && cancel() {
            return Err(Error::Cancelled);
        }
        let name = file
            .map_err(|_| Error::Unavailable)?
            .file_name()
            .into_string()
            .map_err(|_| Error::Invalid)?;
        if let Some(s) = name.strip_prefix("commit-") {
            let n = s.parse::<u64>().map_err(|_| Error::Invalid)?;
            if n == 0 || generation(n) != name {
                return Err(Error::Invalid);
            }
            head = head.max(n);
        }
    }
    Ok(head)
}

/// Atomically edit a file store using version four routing pages.
///
/// Close other writers first. Even an empty batch opts into the new format.
/// Upgrade all readers before committing. Reopen after uncertain publication.
///
/// # Errors
/// Rejects stale heads with `Expired`, lock contention or cancellation with
/// `Cancelled`, and invalid edits, failed reads or unrepresentable splits.
pub fn commit_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    changes: Changes,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    apply_ranges(
        path.as_ref(),
        expected,
        changes,
        Publication::Commit(binary::ROWS),
        cancel,
    )
}
pub(super) const PENDING: &str = "pending-ranges-v1";

/// Prepare and sync a successor without making it visible. The returned
/// generation is reserved. Call [`recover_ranges`] to finish publication.
///
/// Upgrade every writer first. Only one pending successor is supported.
/// # Errors
/// As for [`commit_ranges`]. After uncertain I/O inspect and recover the store.
pub fn journal_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    changes: Changes,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    apply_ranges(
        path.as_ref(),
        expected,
        changes,
        Publication::Stage(PENDING),
        cancel,
    )
}

#[derive(Clone, Copy)]
pub(super) enum Publication {
    Commit(usize),
    Preview,
    Stage(&'static str),
}

/// Split only the touched v4 leaves to the supplied row target.
///
/// Hosts can apply a smaller target to frequent updates and keep cold regions
/// compact. Existing splits persist across subsequent ordinary commits.
/// # Errors
/// Rejects targets outside 1..=4096 and failures from [`commit_ranges`].
pub fn commit_ranges_with_leaf_rows(
    path: impl AsRef<Path>,
    expected: u64,
    changes: Changes,
    leaf_rows: usize,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    if !(1..=binary::ROWS).contains(&leaf_rows) {
        return Err(Error::Invalid);
    }
    apply_ranges(
        path.as_ref(),
        expected,
        changes,
        Publication::Commit(leaf_rows),
        cancel,
    )
}

fn apply_ranges(
    path: &Path,
    expected: u64,
    changes: Changes,
    publication: Publication,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    if expected == 0 {
        return Err(Error::Invalid);
    }
    let next = expected.checked_add(1).ok_or(Error::Limit)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    let store = FileStore::open(path)?;
    if latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    apply_locked(
        store,
        expected,
        next,
        changes,
        publication,
        &cancel,
        |_, _| Ok(()),
    )
}
/// Sync all requested immutable field files before making a new v4 head visible.
///
/// Returns digests in request order. Use fresh output paths for each attempt.
/// Failed or uncertain publication may leave unreferenced files.
/// # Errors
/// Rejects stale heads, invalid prior indexes, conflicting destinations and I/O failures.
pub fn commit_indexed(
    path: &Path,
    expected: u64,
    changes: Changes,
    outputs: &[super::IndexOutput<'_>],
    cancel: impl Fn() -> bool,
) -> Result<(u64, Vec<String>), Error> {
    let store = FileStore::open(path)?;
    if expected == 0 || latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let next = expected.checked_add(1).ok_or(Error::Limit)?;
    let mut digests = Vec::new();
    apply_locked(
        store,
        expected,
        next,
        changes,
        Publication::Commit(binary::ROWS),
        &cancel,
        |store, head| {
            digests = super::secondary::stage(store, head, outputs, &cancel)?;
            Ok(())
        },
    )?;
    Ok((next, digests))
}
pub(super) fn apply_locked(
    mut store: FileStore,
    expected: u64,
    next: u64,
    changes: Changes,
    publication: Publication,
    cancel: &dyn Fn() -> bool,
    stage: impl FnOnce(&FileStore, &Manifest) -> Result<(), Error>,
) -> Result<u64, Error> {
    let staging = store.clock();
    let head = upgrade::read(&mut store, expected, cancel)?;
    let mut touched = Map::<u64, Edits>::new();
    for row in changes.records {
        head.weights.check_record(&row)?;
        let id = hash(&row.namespace, &row.id) & (BASE - 1);
        touched
            .entry(id)
            .or_default()
            .insert((row.namespace.clone(), row.id.clone()), Some(Arc::new(row)));
    }
    for key in changes.delete {
        if key.namespace.is_empty()
            || key.namespace.len() > 256
            || key.id.is_empty()
            || key.id.len() > 1024
        {
            return Err(Error::Invalid);
        }
        let id = hash(&key.namespace, &key.id) & (BASE - 1);
        touched
            .entry(id)
            .or_default()
            .insert((key.namespace, key.id), None);
    }

    let mut writer = Writer {
        block_rows: layout::target(&store)?,
        leaf_rows: match publication {
            Publication::Commit(n) => n,
            Publication::Stage(_) | Publication::Preview => binary::ROWS,
        },
        db: Database::from_manifest(store, head, Options::default()),
        cancel,
    };
    writer.db.store.begin_objects();
    let roots_changed = writer.construct(touched)?;
    writer.db.head.generation = next;
    writer.db.head.compression = Some(writer.db.compression());
    writer.check()?;
    writer.db.store.finish_objects(roots_changed)?;
    stage(&writer.db.store, &writer.db.head)?;
    writer.check()?;
    if matches!(publication, Publication::Preview) {
        return Ok(next);
    }
    if let Publication::Stage(marker) = publication {
        // All referenced immutable objects have already been synced. Keeping
        // the exact root makes recovery independent of compression defaults.
        let bytes = super::encode_root(&writer.db.head)?;
        writer.db.store.create(marker, &bytes)?;
    } else {
        if let Some((m, at)) = &staging {
            m.add(*at, |s| &mut s.stage_ns);
        }
        let publishing = writer.db.store.clock();
        publish(&mut writer.db.store, &writer.db.head)?;
        if let Some((m, at)) = publishing {
            m.visible(next, at);
        }
        return Ok(next);
    }
    if let Some((m, at)) = staging {
        m.add(at, |s| &mut s.stage_ns);
    }
    Ok(next)
}

pub(super) struct Leaf {
    pub id: u64,
    pub directory: directory::DirEntry,
    pub summary: Option<Vec<u64>>,
    pub posting: Option<postings::PostingEntry>,
}

// A depth-first scan keeps only the pending siblings. Version four never
// materialises the leaf map in a lazy reader, even on refresh.

pub(super) fn leaves_for<'a>(
    root: &'a Manifest,
    store: &'a impl Storage,
    cancel: &'a dyn Fn() -> bool,
    prefix: Option<u64>,
) -> impl Iterator<Item = Result<Leaf, Error>> + 'a {
    let mut walk = LeafWalk::new(root, prefix, None);
    std::iter::from_fn(move || {
        walk.next(cancel, |id, name| read_node(root, store, id, name))
            .transpose()
    })
}

pub(super) fn read_node(
    root: &Manifest,
    store: &impl Storage,
    id: u64,
    name: &str,
) -> Result<Node, Error> {
    parse(id, name, &store.get(name)?, root.summaries.is_some())
}

// Yield one verified leaf at a time. The caller can borrow the reader cache
// for routing, then use that same budget for directories and primary data.
pub(super) struct LeafWalk<'a> {
    root: &'a Manifest,
    flat: std::collections::btree_map::Iter<'a, u64, directory::DirEntry>,
    stack: Vec<(u64, String)>,
    paths: Option<&'a super::Set<u64>>,
}
impl<'a> LeafWalk<'a> {
    pub(super) fn new(
        root: &'a Manifest,
        prefix: Option<u64>,
        paths: Option<&'a super::Set<u64>>,
    ) -> Self {
        let stack = root
            .ranges
            .iter()
            .rev()
            .filter(|&(id, _)| prefix.is_none_or(|p| p == *id))
            .map(|(&id, name)| (id, name.clone()))
            .collect();
        Self {
            root,
            flat: root.directory.iter(),
            stack,
            paths,
        }
    }
    pub(super) fn next(
        &mut self,
        cancel: &dyn Fn() -> bool,
        mut load: impl FnMut(u64, &str) -> Result<Node, Error>,
    ) -> Result<Option<Leaf>, Error> {
        if let Some((&id, entry)) = self.flat.next() {
            return Ok(Some(Leaf {
                id,
                directory: entry.clone(),
                posting: self.root.postings.get(&id).cloned(),
                summary: self.root.summaries.as_ref().map(|m| m[&id].clone()),
            }));
        }
        while let Some((id, name)) = self.stack.pop() {
            if self.paths.is_some_and(|p| !p.contains(&id)) {
                continue;
            }
            if cancel() {
                return Err(Error::Cancelled);
            }
            match load(id, &name)? {
                Node::Branch(pair) => {
                    for (child, path) in children(id).into_iter().zip(pair).rev() {
                        if let Some(key) = path {
                            self.stack.push((child, key));
                        }
                    }
                }
                Node::Leaf {
                    directory,
                    summary,
                    posting,
                } => {
                    return Ok(Some(Leaf {
                        id,
                        directory,
                        summary,
                        posting,
                    }));
                }
            }
        }
        Ok(None)
    }
}

// Partition the request at each authenticated fork. A shared path is read once.
pub(super) struct LookupWalk<'a> {
    keys: &'a [crate::Key],
    stack: Vec<(u64, String, Vec<usize>)>,
}

impl<'a> LookupWalk<'a> {
    pub(super) fn new(
        root: &Manifest,
        keys: &'a [crate::Key],
        positions: Vec<usize>,
    ) -> Result<Self, Error> {
        if root.version != 4 {
            return Err(Error::Invalid);
        }
        let bits = |i: usize| hash(&keys[i].namespace, &keys[i].id);
        let mut groups = Map::<u64, Vec<usize>>::new();
        for i in positions {
            groups.entry(bits(i) & (BASE - 1)).or_default().push(i);
        }
        let stack = groups
            .into_iter()
            .filter_map(|(id, v)| root.ranges.get(&id).map(|name| (id, name.clone(), v)))
            .collect();
        Ok(Self { keys, stack })
    }
    // As with LeafWalk, release the routing cache borrow before reading data.
    pub(super) fn next(
        &mut self,
        cancel: &dyn Fn() -> bool,
        mut load: impl FnMut(u64, &str) -> Result<Node, Error>,
    ) -> Result<Option<(directory::DirEntry, Vec<usize>)>, Error> {
        let bits = |i: usize| hash(&self.keys[i].namespace, &self.keys[i].id);
        while let Some((id, name, v)) = self.stack.pop() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            match load(id, &name)? {
                Node::Leaf { directory, .. } => return Ok(Some((directory, v))),
                Node::Branch(pair) => {
                    let sides: (Vec<_>, Vec<_>) =
                        v.into_iter().partition(|&i| bits(i) & marker(id) == 0);
                    for ((child, name), positions) in children(id)
                        .into_iter()
                        .zip(pair)
                        .zip(<[_; 2]>::from(sides))
                    {
                        if let Some(name) = name
                            && !positions.is_empty()
                        {
                            self.stack.push((child, name, positions));
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

/// Finish an interrupted or staged publication under the exclusive lease.
/// Returns the current generation unchanged if there is no pending root.
/// # Errors
/// Rejects damaged objects, conflicting successors, cancellation or uncertain I/O.
pub fn recover_ranges(path: impl AsRef<Path>, cancel: impl Fn() -> bool) -> Result<u64, Error> {
    recover(path.as_ref(), false, &cancel)
}

/// Recover while trusting all content-addressed trees of the last verified head.
///
/// Only use with a protected immutable base. Unchanged roots are skipped on
/// first publication. After uncertain publication full verification is required.
/// # Errors
/// Returns the same failures as [`recover_ranges`] for the objects visited.
pub fn recover_changed_ranges(
    path: impl AsRef<Path>,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    recover(path.as_ref(), true, &cancel)
}

fn recover(path: &Path, trusted: bool, cancel: &dyn Fn() -> bool) -> Result<u64, Error> {
    let store = FileStore::lock_for_recovery(path)?;
    let current = latest(&store, &cancel)?;
    if store.contains(LOG)?
        && store.size(LOG)? == group::FENCE.len() as u64
        && store.get(LOG)?.as_slice() == group::FENCE
    {
        return group::recover_pipeline(store, current, cancel);
    }
    if store.contains(LOG)?
        && store.size(LOG)? == group::ANCHOR_SIZE
        && store.get(LOG)?.starts_with(group::MAGIC)
    {
        return group::recover_async(store, current, cancel);
    }
    let verification = if trusted {
        Verification::ChangedRanges
    } else {
        Verification::Full
    };
    recover_locked(store, current, verification, cancel)
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Verification {
    #[default]
    Full,
    ChangedRanges,
    Incremental,
}

fn recover_locked(
    store: FileStore,
    current: u64,
    verification: Verification,
    cancel: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    recover_one(store, current, verification, cancel, LOG, PENDING, |_| {
        Ok(())
    })
}

fn recover_one(
    mut store: FileStore,
    current: u64,
    verification: Verification,
    cancel: &dyn Fn() -> bool,
    log: &str,
    marker: &'static str,
    staged: impl FnOnce(&[u8]) -> Result<(), Error>,
) -> Result<u64, Error> {
    if current == 0 {
        return Err(Error::Unavailable);
    }
    let logged = store.contains(log)?;
    if logged && !store.contains(marker)? {
        let changes = decode_log(
            &store,
            &store.get(log)?,
            &store.get(&generation(current))?,
            cancel,
        )?;
        let next = current.checked_add(1).ok_or(Error::Limit)?;
        apply_locked(
            store.share()?,
            current,
            next,
            changes,
            Publication::Stage(marker),
            &cancel,
            |_, _| Ok(()),
        )?;
    }
    if !store.contains(marker)? {
        return Ok(current);
    }
    let next = publish_staged(&mut store, current, verification, cancel, marker, staged)?;
    // Keep the edit log through verification and durable publication. Either
    // marker blocks ordinary writers if recovery stops between removals.
    if logged {
        if log == LOG {
            let data = store.get(log)?;
            wal::retire(&mut store, log, &data)?;
        } else {
            store.remove(log)?;
        }
    }
    store.remove(marker)?;
    Ok(next)
}

fn publish_staged(
    store: &mut FileStore,
    current: u64,
    verification: Verification,
    cancel: &dyn Fn() -> bool,
    marker: &str,
    staged: impl FnOnce(&[u8]) -> Result<(), Error>,
) -> Result<u64, Error> {
    let bytes = store.get(marker)?;
    let mut root = super::parse_root(&bytes)?;
    let next = root.generation;
    if root.version != 4 || !(current == next || current.checked_add(1) == Some(next)) {
        return Err(Error::Expired);
    }
    let name = generation(next);
    if current == next && store.get(&name)? != bytes {
        return Err(Error::Expired);
    }
    let prior = if current != next && verification != Verification::Full {
        let prior = super::paged_root(store, current)?;
        if verification == Verification::ChangedRanges && prior.version == 4 {
            root.ranges
                .retain(|id, name| prior.ranges.get(id) != Some(name));
        }
        (verification == Verification::Incremental).then_some(prior)
    } else {
        None
    };
    staged(&bytes)?;
    let verification = store.clock();
    super::snapshot::verify_pending(store.share()?, root, prior.as_ref(), cancel)?;
    if let Some((m, at)) = verification {
        m.add(at, |s| &mut s.verify_ns);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    if current == next {
        store.sync()?;
    } else {
        let publishing = store.clock();
        store.create(&name, &bytes)?;
        if let Some((m, at)) = publishing {
            m.visible(next, at);
        }
    }
    Ok(next)
}

pub(super) const LOG: &str = "pending-edits-v1";

/// Sync a single bounded batch of v4 edits before rewriting any range.
/// Call [`recover_ranges`] to merge and publish. Only the committed state is visible.
/// # Errors
/// Rejects unsupported stores, invalid edits, conflicts, cancellation and I/O errors.
pub fn log_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    changes: &Changes,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    log(path.as_ref(), expected, changes, false, &cancel)
}

/// Coalesce a batch into a bounded plaintext v4 log under the writer lease.
///
/// Later batches supersede earlier edits. Within a batch deletions win.
/// All batches share one successor and a 64 MiB encoded limit. Flush with
/// [`recover_ranges`] before retrying a batch that exceeds remaining capacity.
/// # Errors
/// Refuses staged successors, stale bases, damaged logs and invalid edits.
pub fn extend_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    changes: &Changes,
    cancel: impl Fn() -> bool,
) -> Result<u64, Error> {
    log(path.as_ref(), expected, changes, true, &cancel)
}

fn read_log(store: &FileStore, root: &[u8], cancel: &dyn Fn() -> bool) -> Result<Changes, Error> {
    decode_log(store, &store.get(LOG)?, root, cancel)
}

fn decode_log(
    store: &FileStore,
    bytes: &[u8],
    root: &[u8],
    cancel: &dyn Fn() -> bool,
) -> Result<Changes, Error> {
    if bytes.starts_with(wal::MAGIC) {
        return wal::replay(store, root, bytes, cancel);
    }
    decode_inline(bytes, &log_base(root))
}

fn decode_inline(bytes: &[u8], binding: &[u8; 32]) -> Result<Changes, Error> {
    let (digest, payload) = bytes.split_at_checked(32).ok_or(Error::Invalid)?;
    if Sha256::digest(payload)[..] != *digest {
        return Err(Error::Invalid);
    }
    encoding::read_changes(payload, Some(binding))
}

/// Point-in-time writer view. Contains unrestricted plaintext edits.
pub struct PendingEdits(Map<(String, String), Option<Record>>);

impl PendingEdits {
    /// Resolve against a pinned reader at the expected generation. An outer
    /// None requires base lookup. An inner None denotes a tombstone.
    #[must_use]
    pub fn lookup(&self, namespace: &str, id: &str) -> Option<Option<&Record>> {
        self.0
            .get(&(namespace.to_owned(), id.to_owned()))
            .map(Option::as_ref)
    }
}

/// Read the current edit log under the exclusive writer fence.
///
/// Only expose this API to a trusted writer. Authorise before returning any
/// data to a user. Normal searches remain on the committed generation.
/// # Errors
/// Rejects missing logs, stale bases, damaged data and unavailable leases.
pub fn pending_edits(path: impl AsRef<Path>, expected: u64) -> Result<PendingEdits, Error> {
    let store = FileStore::lock_for_recovery(path.as_ref())?;
    if latest(&store, &|| false)? != expected {
        return Err(Error::Expired);
    }
    if !store.contains(LOG)? {
        return Err(Error::Unavailable);
    }
    let old = read_log(&store, &store.get(&generation(expected))?, &|| false)?;
    Ok(overlay(old, &Changes::default()))
}

fn overlay(old: Changes, new: &Changes) -> PendingEdits {
    let mut edits = Map::new();
    let mut apply = |record: Record| {
        edits.insert((record.namespace.clone(), record.id.clone()), Some(record));
    };
    for row in old.records {
        apply(row);
    }
    for key in old.delete {
        edits.insert((key.namespace, key.id), None);
    }
    for row in &new.records {
        edits.insert((row.namespace.clone(), row.id.clone()), Some(row.clone()));
    }
    for key in &new.delete {
        edits.insert((key.namespace.clone(), key.id.clone()), None);
    }
    PendingEdits(edits)
}
fn coalesce(old: Changes, new: &Changes) -> Changes {
    let PendingEdits(edits) = overlay(old, new);
    merge_map(edits)
}
fn merge_map(edits: Map<(String, String), Option<Record>>) -> Changes {
    let mut merged = Changes::default();
    for ((namespace, id), row) in edits {
        if let Some(r) = row {
            merged.records.push(r);
        } else {
            merged.delete.push(crate::Key { namespace, id });
        }
    }
    merged
}

fn validate_edits(
    weights: &crate::Weights,
    changes: &Changes,
    cancel: &dyn Fn() -> bool,
) -> Result<(), Error> {
    for row in &changes.records {
        if cancel() {
            return Err(Error::Cancelled);
        }
        weights.check_record(row)?;
        if binary::encode(&[row])?.len() as u64 > super::LIMIT {
            return Err(Error::Limit);
        }
    }
    for key in &changes.delete {
        if key.namespace.is_empty()
            || key.namespace.len() > 256
            || key.id.is_empty()
            || key.id.len() > 1024
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

fn log(
    path: &Path,
    expected: u64,
    changes: &Changes,
    extend: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    if expected == 0 {
        return Err(Error::Invalid);
    }
    let next = expected.checked_add(1).ok_or(Error::Limit)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    let mut store = if extend {
        FileStore::lock_for_recovery(path)?
    } else {
        FileStore::open(path)?
    };
    if store.contains(PENDING)? {
        return Err(Error::Cancelled);
    }
    if latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let root = store.get(&generation(expected))?;
    let head = super::decode_root(&root, expected)?;
    if head.version != 4 || store.base.is_some() {
        return Err(Error::Unavailable);
    }
    validate_edits(&head.weights, changes, cancel)?;
    if extend && store.contains(LOG)? && store.get(LOG)?.starts_with(wal::MAGIC) {
        return Err(Error::Cancelled);
    }
    let previous = if extend && store.contains(LOG)? {
        Some(coalesce(read_log(&store, &root, cancel)?, changes))
    } else {
        None
    };
    let changes = previous.as_ref().unwrap_or(changes);
    write_log(
        &mut store,
        log_base(&root),
        changes,
        previous.is_some(),
        LOG,
        cancel,
    )?;
    Ok(next)
}

fn log_base(root: &[u8]) -> [u8; 32] {
    Sha256::digest(root).into()
}

fn write_log(
    store: &mut FileStore,
    base: [u8; 32],
    changes: &Changes,
    replace: bool,
    name: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<usize, Error> {
    let mut bytes = Zeroizing::new(vec![0; 32]);
    encoding::write_changes(LogBuffer(&mut bytes), changes, Some(&base))?;
    let digest = Sha256::digest(&bytes[32..]);
    bytes[..32].copy_from_slice(&digest);
    if cancel() {
        return Err(Error::Cancelled);
    }
    if replace {
        replace_log(store, name, &bytes, cancel)?;
    } else {
        store.create(name, &bytes)?;
    }
    Ok(bytes.len())
}

fn replace_log(
    store: &FileStore,
    name: &str,
    bytes: &[u8],
    cancel: &dyn Fn() -> bool,
) -> Result<(), Error> {
    // Keep the original acknowledgement recoverable until the complete
    // replacement has reached stable storage. Never truncate a live log.
    use std::io::Write;
    let mut file = staged_file(&store.root).map_err(|_| Error::Unavailable)?;
    file.write_all(bytes).map_err(|_| Error::Unavailable)?;
    store.sync_file(file.as_file(), "replace_log")?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    file.persist(store.path(name)?)
        .map_err(|_| Error::Unavailable)?;
    store.sync_directory("replace_log")
}
struct LogBuffer<'a>(&'a mut Vec<u8>);
impl std::io::Write for LogBuffer<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len().saturating_add(buf.len()) as u64 > super::LIMIT {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
