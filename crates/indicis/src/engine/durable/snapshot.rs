//! Transfer a single ranked generation without enumerating unrelated objects.
use super::{
    Block, Digest, Error, FileStore, Manifest, Serialize, Sha256, Storage, Zeroizing, codec,
    decode_root, directory, generation, postings,
};
use std::path::Path;

/// Counts include the commit object. Shared references count once per visit.
#[derive(Debug, Default, Serialize)]
pub struct SnapshotReport {
    /// Selected generation.
    pub generation: u64,
    /// Lowercase SHA-256 of the complete stored commit, including its checksum.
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
    if number == 0 {
        return Err(Error::Invalid);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    let source = source
        .as_ref()
        .canonicalize()
        .map_err(|_| Error::Unavailable)?;
    let destination = destination
        .as_ref()
        .canonicalize()
        .map_err(|_| Error::Unavailable)?;
    if source == destination {
        return Err(Error::Invalid);
    }
    let source = FileStore::open_readonly(source)?;
    let _lease = source.acquire_lease(number)?;
    let destination = FileStore::open(destination)?;
    Transfer::run(source, Some(destination), number, &cancel)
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
    Transfer::run(FileStore::open_readonly(source)?, None, number, &cancel)
}

struct Transfer<'a> {
    source: FileStore,
    destination: Option<FileStore>,
    report: SnapshotReport,
    cancel: &'a dyn Fn() -> bool,
}

impl<'a> Transfer<'a> {
    fn run(
        source: FileStore,
        destination: Option<FileStore>,
        number: u64,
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
        let mut transfer = Self {
            source,
            destination,
            report,
            cancel,
        };
        transfer.visit(root)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        transfer.record(&name, &bytes, existing)?;
        Ok(transfer.report)
    }

    fn record(&mut self, name: &str, data: &[u8], existing: bool) -> Result<(), Error> {
        let r = &mut self.report;
        r.verified_objects = r.verified_objects.checked_add(1).ok_or(Error::Limit)?;
        r.verified_bytes = r
            .verified_bytes
            .checked_add(data.len() as u64)
            .ok_or(Error::Limit)?;
        if !existing && let Some(dst) = &mut self.destination {
            dst.create(name, data)?;
            r.copied_objects += 1;
            r.copied_bytes += data.len() as u64;
        }
        Ok(())
    }

    fn object(&mut self, name: &str, prefix: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        if (self.cancel)() {
            return Err(Error::Cancelled);
        }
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
        self.record(name, &data, existing)?;
        Ok(data)
    }

    fn blocks(&mut self, blocks: Vec<Block>) -> Result<(), Error> {
        for block in blocks {
            block.validate()?;
            self.object(&block.name, "block-")?;
        }
        Ok(())
    }

    fn visit(&mut self, root: Manifest) -> Result<(), Error> {
        for blocks in root.blocks.into_values() {
            self.blocks(blocks)?;
        }
        // Walk one leaf at a time. Hydrating the manifest retains every block
        // descriptor and defeats the purpose of a streaming snapshot copy.
        let mut stack: Vec<_> = root.directory.into_values().collect();
        while let Some(entry) = stack.pop() {
            let data = self.object(&entry.name, "dir-")?;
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
            self.object(&name, "block-")?;
        }
        for entry in root.postings.into_values() {
            entry.validate()?;
            let data = self.object(&entry.name, "post-")?;
            if let Some(segment) = postings::weighted::Segment::from_verified(data, &entry)? {
                for name in segment.page_names() {
                    self.object(&name, "plist-")?;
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
        let row = Record::new("ns", &id, "needle");
        blocks.push(db.write_chunk(&[&row]).expect("chunk"));
    }
    let mut manifest = db.head.clone();
    manifest.generation = 2;
    manifest.blocks.insert(0, blocks);
    let pages = publish_paged(&mut db.store, &manifest, None, codec::DEFAULT).expect("publish");
    assert!(pages[&0].tree);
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
