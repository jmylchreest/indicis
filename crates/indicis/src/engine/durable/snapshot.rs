//! Transfer a single ranked generation without enumerating unrelated objects.
use super::{
    Block, Digest, Error, FileStore, Manifest, Serialize, Sha256, Storage, Zeroizing, codec,
    decode_root, directory, generation, postings,
};
use std::path::Path;
mod contract;
use contract::Kind;
pub use contract::*;

/// Counts include the commit object. Shared references count once per visit.
#[derive(Debug, Default, Serialize)]
pub struct SnapshotReport {
    /// Selected generation.
    pub generation: u64,
    /// Lowercase SHA-256 of the resolved commit, including its checksum.
    pub root_digest: String,
    /// Number of references checked, including reused objects.
    pub verified_objects: u64,
    /// Stored bytes checked, before decompression.
    pub verified_bytes: u64,
    /// Objects newly written to the destination.
    pub copied_objects: u64,
    /// Stored bytes newly written to the destination.
    pub copied_bytes: u64,
}

/// Copy one committed generation into a dedicated, existing private directory.
///
/// The source needs writable lease storage. Use the same destination for later
/// generations of the same collection. Existing objects are never overwritten.
/// Cancellation between objects leaves verified dependencies available for retry.
///
/// # Errors
/// Fails on missing data, invalid digests, a busy destination, a conflicting
/// generation, cancellation or I/O errors. Retry after uncertain publication.
pub fn export_snapshot(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    number: u64,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    copy_snapshot(source.as_ref(), destination.as_ref(), number, None, &cancel)
}

/// Incrementally install an authenticated generation from a leased directory
/// or a retained immutable pack.
///
/// Use a dedicated destination per collection.
/// A retry reuses verified members. Acknowledged but unpublished journal edits
/// are excluded. Keep the previous generation until all readers release it.
///
/// # Errors
/// Refuses digest mismatch, rollback, contention, conflicting roots and I/O errors.
pub fn sync_snapshot(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    number: u64,
    digest: &str,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    copy_snapshot(
        source.as_ref(),
        destination.as_ref(),
        number,
        Some(digest),
        &cancel,
    )
}
fn copy_snapshot(
    source: &Path,
    destination: &Path,
    number: u64,
    expected: Option<&str>,
    cancel: &dyn Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    if number == 0 {
        return Err(Error::Invalid);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    let source = source.canonicalize().map_err(|_| Error::Unavailable)?;
    let destination = destination.canonicalize().map_err(|_| Error::Unavailable)?;
    if source == destination {
        return Err(Error::Invalid);
    }
    let source = FileStore::open_snapshot_source(source)?;
    let _lease = if source.pack.is_none() {
        Some(source.acquire_lease(number)?)
    } else {
        None
    };
    let mut destination = FileStore::open(destination)?;
    if destination.base.is_some() {
        return Err(Error::Invalid);
    }
    if expected.is_some() {
        if super::ranges::latest(&destination, cancel)? > number {
            return Err(Error::AlreadyExists);
        }
        destination.begin_packed();
    }
    Transfer::run(
        source,
        Some(destination),
        number,
        expected.map(Pin::Sync),
        None,
        cancel,
    )
}

/// Verify the content identities of every object reachable from a retained
/// generation.
///
/// The caller guarantees its lifetime and authenticates the
/// returned root digest. This does not rebuild indexes or validate application data.
///
/// # Errors
/// Returns an error for missing, unreadable or corrupt objects, or cancellation.
pub fn verify_snapshot(
    source: impl AsRef<Path>,
    number: u64,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    if number == 0 {
        return Err(Error::Invalid);
    }
    Transfer::run(
        FileStore::open_readonly(source)?,
        None,
        number,
        None,
        None,
        &cancel,
    )
}

/// Fork a trusted plaintext snapshot into an empty private directory.
///
/// Immutable dependencies are copied under a private
/// retention directory. Open the result normally at generation one.
///
/// Supply the source commit digest through a trusted channel. Keep the source
/// stable through creation. Both directories must be in one trust domain.
///
/// # Errors
/// Rejects an unexpected identity, non-empty destination,
/// cancellation or I/O failure. After uncertain I/O check for generation one.
pub fn create_overlay(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    number: u64,
    digest: &str,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    if number == 0 || digest.len() != 64 {
        return Err(Error::Invalid);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    let source = FileStore::open_readonly(source)?;
    let mut destination = FileStore::open(destination)?;
    if source.root == destination.root
        || destination.base.is_some()
        || destination.list()?.iter().any(|k| k != ".indicis-lock")
    {
        return Err(Error::AlreadyExists);
    }
    let stage = tempfile::tempdir_in(&destination.root).map_err(|_| Error::Unavailable)?;
    let files = FileStore::open(stage.path())?;
    let report = Transfer::run(
        source,
        Some(files),
        number,
        Some(Pin::Overlay(digest)),
        None,
        &cancel,
    )?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    std::fs::rename(stage.path(), destination.root.join(super::overlay::BASE))
        .map_err(|_| Error::Unavailable)?;
    destination.sync()?;
    destination.base = super::overlay::Base::load(&destination.root)?;
    let base = destination.base.as_ref().ok_or(Error::Invalid)?;
    let mut root = decode_root(&base.files.get("root")?, number)?;
    root.generation = 1;
    super::publish(&mut destination, &root)?;
    Ok(report)
}

#[derive(Clone, Copy)]
pub(super) enum Pin<'a> {
    Overlay(&'a str),
    Sync(&'a str),
}

pub(super) struct Transfer<'a> {
    pack: Option<&'a mut super::pack::Writer>,
    inventory: Option<&'a mut contract::Inventory>,
    source: FileStore,
    destination: Option<FileStore>,
    report: SnapshotReport,
    budget: u64,
    cancel: &'a dyn Fn() -> bool,
}

impl<'a> Transfer<'a> {
    pub(super) fn run(
        source: FileStore,
        destination: Option<FileStore>,
        number: u64,
        expected: Option<Pin<'_>>,
        pack: Option<&'a mut super::pack::Writer>,
        cancel: &'a dyn Fn() -> bool,
    ) -> Result<SnapshotReport, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let name = generation(number);
        let bytes = source.get(&name)?;
        let root = decode_root(&bytes, number)?;
        let existing = if let Some(dst) = &destination
            && dst.contains(&name)?
        {
            if dst.get(&name)? != bytes {
                return Err(Error::AlreadyExists);
            }
            true
        } else {
            false
        };
        let report = SnapshotReport {
            generation: number,
            root_digest: crate::digest_path("", &Sha256::digest(&bytes), ""),
            ..SnapshotReport::default()
        };
        let overlay = matches!(expected, Some(Pin::Overlay(_)));
        if let Some(Pin::Overlay(digest) | Pin::Sync(digest)) = expected
            && digest != report.root_digest
        {
            return Err(Error::Invalid);
        }
        let mut transfer = Self {
            pack,
            inventory: None,
            budget: u64::MAX,
            source,
            destination,
            report,
            cancel,
        };
        transfer.visit(root)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        if let Some(dst) = &mut transfer.destination {
            dst.finish_objects(true)?;
            if cancel() {
                return Err(Error::Cancelled);
            }
        }
        transfer.record(if overlay { "root" } else { &name }, &bytes, existing)?;
        Ok(transfer.report)
    }

    fn record(&mut self, name: &str, data: &[u8], existing: bool) -> Result<(), Error> {
        let r = &mut self.report;
        r.verified_objects = r.verified_objects.checked_add(1).ok_or(Error::Limit)?;
        r.verified_bytes = r
            .verified_bytes
            .checked_add(data.len() as u64)
            .ok_or(Error::Limit)?;
        if let Some(pack) = &mut self.pack
            && pack.append(name, data)?
        {
            r.copied_objects += 1;
            r.copied_bytes += data.len() as u64;
        }
        if !existing && let Some(dst) = &mut self.destination {
            self.budget = self
                .budget
                .checked_sub(data.len() as u64)
                .ok_or(Error::Limit)?;
            dst.create(name, data)?;
            r.copied_objects += 1;
            r.copied_bytes += data.len() as u64;
        }
        Ok(())
    }

    fn object(
        &mut self,
        name: &str,
        kind: Kind,
        compressed: bool,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        if (self.cancel)() {
            return Err(Error::Cancelled);
        }
        let prefix = kind.prefix();
        if !name.starts_with(prefix) || name.len() != prefix.len() + 64 {
            return Err(Error::Invalid);
        }
        let (data, existing) = if let Some(dst) = &self.destination
            && dst.contains(name)?
        {
            (dst.get(name)?, true)
        } else {
            (self.source.get(name)?, false)
        };
        if crate::digest_path(prefix, &Sha256::digest(&data), "") != name {
            return Err(Error::Invalid);
        }
        if let Some(inventory) = &mut self.inventory {
            inventory.object(name, kind, compressed, &data)?;
        }
        self.record(name, &data, existing)?;
        Ok(data)
    }

    fn blocks(&mut self, blocks: Vec<Block>) -> Result<(), Error> {
        for block in blocks {
            block.validate()?;
            self.object(
                &block.name,
                Kind::Primary(block.binary, block.codec),
                block.compressed,
            )?;
        }
        Ok(())
    }

    fn visit(&mut self, root: Manifest) -> Result<(), Error> {
        self.visit_since(root, None)
    }

    fn visit_since(&mut self, root: Manifest, prior: Option<&Manifest>) -> Result<(), Error> {
        let root =
            super::ranges::expand_since(root, prior, |name| self.object(name, Kind::Range, false))?;
        for blocks in root.blocks.into_values() {
            self.blocks(blocks)?;
        }
        // Walk one leaf at a time. Hydrating the manifest retains every block
        // descriptor and defeats the purpose of a streaming snapshot copy.
        let mut stack: Vec<_> = root.directory.into_values().collect();
        while let Some(entry) = stack.pop() {
            let data = self.object(
                &entry.name,
                Kind::Directory(entry.tree, entry.codec),
                entry.compressed,
            )?;
            let raw = if entry.compressed {
                codec::decode(&data)?
            } else {
                data
            };
            if entry.tree {
                stack.extend(
                    directory::decode_node(&raw, &entry)?
                        .into_iter()
                        .map(|child| child.entry),
                );
            } else {
                self.blocks(directory::decode(&raw, &entry)?)?;
            }
        }
        if let Some(name) = root.catalogue.and_then(|c| c.ids) {
            self.object(&name, Kind::Catalogue, root.compression != Some(0))?;
        }
        for entry in root.postings.into_values() {
            entry.validate()?;
            let data = self.object(&entry.name, Kind::Posting, entry.compressed)?;
            if let Some(segment) = postings::weighted::Segment::from_verified(data, &entry)? {
                segment.visit_runs(
                    None,
                    |name| self.object(name, Kind::Page, entry.compressed),
                    |_| true,
                )?;
                for name in segment.page_names() {
                    self.object(&name, Kind::Page, entry.compressed)?;
                }
            }
        }
        Ok(())
    }
}

#[test]
fn export_multi_leaf_directory() {
    use super::{Database, Options, Record, Request, Weights, bucket, publish_paged};
    let src = tempfile::tempdir().expect("source");
    let dst = tempfile::tempdir().expect("destination");
    let mut db = Database::create(
        FileStore::open(src.path()).expect("store"),
        Weights::default(),
        Options::default(),
    )
    .expect("create");
    let count = directory::LEAF_MAX_BLOCKS + 1;
    let mut blocks = Vec::new();
    for id in (0..)
        .map(|i| format!("{i:08}"))
        .filter(|id| bucket("ns", id) == 0)
        .take(count)
    {
        let text = if blocks.is_empty() {
            "needle selective"
        } else {
            "needle"
        };
        let row = Record::new("ns", &id, text);
        blocks.push(db.write_chunk(&[&row]).expect("chunk"));
    }
    let mut manifest = db.head.clone();
    manifest.generation = 2;
    manifest.blocks.insert(0, blocks);
    let pages = publish_paged(&mut db.store, &manifest, None, codec::DEFAULT).expect("publish");
    assert!(pages[&0].tree);
    let request = crate::PartitionRequest {
        query: Request::literal("selective"),
        generation: 2,
        scope: "tree".into(),
        workers: 2,
        workspace: 1 << 20,
        decoded_bytes: 1 << 20,
        cursor: None,
    };
    let page = crate::search_partitions(&db.store, &request, |_, _| true, || false).expect("prune");
    assert_eq!(page.result.total, 1);
    assert_eq!(page.stats.directories, 2);
    assert_eq!(page.stats.subtrees_pruned, 1);
    assert_eq!(page.stats.blocks, 1);
    export_snapshot(src.path(), dst.path(), 2, || false).expect("export");
    verify_snapshot(dst.path(), 2, || false).expect("verify");
    let mut copy = Database::open(
        FileStore::open(dst.path()).expect("store"),
        Options::default(),
    )
    .expect("open");
    assert_eq!(
        copy.search(&Request::literal("needle"), |_, _| true)
            .expect("search")
            .total,
        count
    );
}

/// Host-selected primary partitions to stage on a single replica.
#[derive(super::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaTransfer {
    /// Positive source generation.
    pub generation: u64,
    /// Authenticated digest of the resolved commit.
    pub digest: String,
    /// Populated leaf IDs. An empty list stages only the root.
    pub partitions: Vec<u64>,
    /// Maximum newly persisted bytes, including the root.
    pub budget: u64,
}

/// Stage search dependencies in a dedicated plaintext replica directory.
///
/// Publish the host placement only after every transfer succeeds. Retries
/// reuse verified objects. A partial replica cannot open as a database.
///
/// # Errors
/// Rejects invalid pins, unknown leaves, exhausted budgets, cancellation,
/// conflicting objects or unavailable storage.
pub fn stage_replica(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    plan: &ReplicaTransfer,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    if plan.generation == 0 {
        return Err(Error::Invalid);
    }
    let source = FileStore::open_readonly(source)?;
    let _lease = source.acquire_lease(plan.generation)?;
    let bytes = source.get(&generation(plan.generation))?;
    let digest = crate::digest_path("", &Sha256::digest(&bytes), "");
    if digest != plan.digest {
        return Err(Error::Invalid);
    }
    let mut root = decode_root(&bytes, plan.generation)?;
    let dst = FileStore::open(destination)?;
    if dst.base.is_some() || dst.root == source.root {
        return Err(Error::Invalid);
    }
    let name = format!("replica-{digest}");
    let existing = dst.contains(&name)?;
    if existing && dst.get(&name)? != bytes {
        return Err(Error::Invalid);
    }
    let mut transfer = Transfer {
        pack: None,
        inventory: None,
        source,
        destination: Some(dst),
        cancel: &cancel,
        budget: plan.budget,
        report: SnapshotReport {
            generation: plan.generation,
            root_digest: digest,
            ..SnapshotReport::default()
        },
    };
    root = super::ranges::expand(root, |name| transfer.object(name, Kind::Range, false))?;
    let ids: super::Set<_> = plan.partitions.iter().copied().collect();
    root.directory.retain(|id, _| ids.contains(id));
    root.blocks.retain(|id, _| ids.contains(id));
    if root.directory.len() + root.blocks.len() != plan.partitions.len() {
        return Err(Error::Invalid);
    }
    // The partition reader needs only primary data. Never publish a partial
    // commit under the database namespace.
    root.catalogue = None;
    root.postings.clear();
    transfer.visit(root)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    transfer.record(&name, &bytes, existing)?;
    Ok(transfer.report)
}

pub(super) fn verify_pending(
    source: FileStore,
    root: Manifest,
    prior: Option<&Manifest>,
    cancel: &dyn Fn() -> bool,
) -> Result<(), Error> {
    Transfer {
        pack: None,
        inventory: None,
        source,
        destination: None,
        report: SnapshotReport::default(),
        budget: u64::MAX,
        cancel,
    }
    .visit_since(root, prior)
}
