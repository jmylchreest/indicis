mod maintenance;
use super::{Host, Object, object, store};
use indicis::{
    Batch, Changes, Database, Error, FileStore, Options, Record, Request, Resident, Weights,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IndexOutput {
    destination: String,
    fields: indicis::SecondaryFields,
    previous: Option<String>,
    digest: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct GroupConfig {
    path: String,
    expected: u64,
    requests: usize,
    bytes: usize,
    delay_ns: u64,
    journalled: bool,
    checkpoint: Option<CheckpointConfig>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum JournalMode {
    #[default]
    Segmented,
    Inline,
    Adaptive,
}

#[derive(Deserialize)]
struct CheckpointConfig {
    #[serde(default)]
    journal_mode: JournalMode,
    #[serde(default)]
    parallel: bool,
    #[serde(default)]
    packed: bool,
    batches: usize,
    bytes: usize,
    interval_ns: u64,
    incremental: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Action {
    GroupOpen(GroupConfig),
    GroupCheckpoint(GroupConfig),
    GroupBackground(GroupConfig),
    GroupTrySubmit {
        id: u64,
        changes: Changes,
        timeout_ns: u64,
    },
    GroupPipeline(GroupConfig),
    GroupIncremental(GroupConfig),
    GroupPipelineIncremental(GroupConfig),
    GroupSubmitWait {
        id: u64,
        changes: Changes,
        timeout_ns: u64,
    },
    GroupSubmit {
        id: u64,
        changes: Changes,
    },
    GroupWait {
        id: u64,
    },
    GroupStats {
        id: u64,
    },
    GroupFlush {
        id: u64,
    },
    WalkRecords {
        #[serde(default)]
        frames: bool,
        path: String,
        expected: u64,
    },
    SearchPacked {
        #[serde(default)]
        table_budget: usize,
        #[serde(default)]
        read_ahead: usize,
        size: u64,
        generation: u64,
        query: Box<Request>,
        workspace: usize,
    },
    ExtendRanges {
        path: String,
        expected: u64,
        changes: Changes,
    },
    LogRanges {
        path: String,
        expected: u64,
        changes: Changes,
    },
    JournalRanges {
        path: String,
        expected: u64,
        changes: Changes,
    },
    RecoverRanges {
        path: String,
    },
    CommitRanges {
        path: String,
        expected: u64,
        changes: Changes,
    },
    CommitIndexed {
        path: String,
        expected: u64,
        changes: Changes,
        outputs: Vec<IndexOutput>,
    },
    CommitSplit {
        path: String,
        expected: u64,
        changes: Changes,
        rows: usize,
    },
    ClusterKeys {
        path: String,
        expected: u64,
        keys: Vec<indicis::Key>,
        scan_bytes: u64,
    },
    ReplicatePack {
        path: String,
        destination: String,
        name: String,
    },
    CompactPacksStep {
        path: String,
        names: Vec<String>,
        max_packs: u64,
    },
    CompactPacks {
        path: String,
        names: Vec<String>,
        apply: bool,
    },
    ConfigurePages {
        path: String,
        pages: indicis::PageLayout,
    },
    ConfigureCompactColumns {
        path: String,
        enabled: bool,
    },
    ConfigureBlockRows {
        path: String,
        rows: usize,
    },
    BuildCompactCover {
        previous: Option<(u64, String, String)>,
        path: String,
        expected: u64,
        destination: String,
        cover: indicis::CoverFields,
    },
    BuildCover {
        previous: Option<(u64, String, String)>,
        path: String,
        expected: u64,
        destination: String,
        cover: indicis::CoverFields,
    },
    FrequencyScratch {
        id: u64,
        path: Option<String>,
    },
    AttachCover {
        id: u64,
        path: String,
        cover: indicis::CoverFields,
        digest: String,
    },
    CoverPage {
        #[serde(default)]
        frames: bool,
        id: u64,
        label: String,
        prefix: bool,
        from: i64,
        through: i64,
        scope: String,
        cursor: Option<indicis::CoverCursor>,
        limit: usize,
    },
    CommitSharded {
        path: String,
        expected: u64,
        destination: String,
        changes: Changes,
        specs: Vec<indicis::SecondaryFields>,
    },
    BuildShards {
        path: String,
        destination: String,
        expected: u64,
        spec: indicis::SecondaryFields,
    },
    AttachShards {
        id: u64,
        path: String,
        spec: indicis::SecondaryFields,
    },
    AppendRanges {
        path: String,
        expected: u64,
        changes: Changes,
        bytes: u64,
        batches: usize,
    },
    BuildSecondary {
        path: String,
        destination: String,
        expected: u64,
        spec: indicis::SecondaryFields,
    },
    LimitPages {
        id: u64,
        primary: usize,
        auxiliary: usize,
    },
    AttachSecondary {
        id: u64,
        path: String,
        spec: indicis::SecondaryFields,
        digest: String,
    },
    StorageHints {
        path: String,
    },
    SnapshotCapabilities,
    DescribeSnapshot {
        path: String,
        generation: u64,
        collection: String,
        inventory: Option<String>,
    },
    VerifyContract {
        path: String,
        contract: Box<indicis::SnapshotContract>,
    },
    StageReplica {
        path: String,
        destination: String,
        plan: indicis::ReplicaTransfer,
    },
    RestrictedPartitions {
        path: Option<String>,
        placement: Option<serde_json::Value>,
        access: Access,
        request: Box<indicis::PartitionRequest>,
    },
    RestrictedBatch {
        path: String,
        access: Access,
        request: Box<indicis::RankedBatch>,
    },
    SearchPlaced {
        // Decode numeric JSON map keys after the tagged action has been resolved.
        placement: serde_json::Value,
        request: Box<indicis::PartitionRequest>,
    },
    RankedBatch {
        path: String,
        request: Box<indicis::RankedBatch>,
    },
    SearchPartitions {
        path: String,
        request: Box<indicis::PartitionRequest>,
    },
    PartitionSummaries {
        id: u64,
        expected: u64,
        enabled: bool,
    },
    CreateOverlay {
        path: String,
        destination: String,
        generation: u64,
        digest: String,
    },
    PackSnapshot {
        path: String,
        destination: String,
        generation: u64,
    },
    SyncSnapshot {
        path: String,
        destination: String,
        generation: u64,
        digest: String,
    },
    ExportSnapshot {
        path: String,
        destination: String,
        generation: u64,
    },
    VerifySnapshot {
        path: String,
        generation: u64,
    },
    #[serde(alias = "open_unified_decoded")]
    OpenUnified(OpenUnifiedReq),
    #[serde(alias = "open_snapshot_decoded")]
    OpenSnapshot {
        generation: u64,
        #[serde(flatten)]
        options: OpenUnifiedReq,
    },
    OpenPaged {
        path: String,
        cache: usize,
        workspace: usize,
        pool: Option<super::ranked::Pool>,
        #[serde(default)]
        read_only: bool,
    },
    PageCache {
        id: u64,
        trim: bool,
    },
    Maintenance {
        id: u64,
        work: maintenance::Work,
    },
    // A distinct wire action makes old libraries reject explicit codec choices.
    #[serde(alias = "create_with_codec")]
    Create {
        path: String,
        #[serde(default)]
        options: Options,
        #[serde(default)]
        defer_resident: bool,
        #[serde(default)]
        weights: Box<Weights>,
    },
    #[serde(alias = "open_with_codec")]
    Open {
        path: String,
        #[serde(default)]
        options: Options,
        #[serde(default)]
        defer_resident: bool,
    },
    Host {
        revision: u64,
        #[serde(default)]
        weights: Box<Weights>,
        #[serde(default)]
        records: Vec<Record>,
    },
    LookupBytesDiagnostics {
        #[serde(default)]
        io_counters: bool,
        id: u64,
        keys: Vec<indicis::Key>,
        fields: Vec<String>,
    },
    LookupBytes {
        id: u64,
        keys: Vec<indicis::Key>,
        fields: Vec<String>,
    },
    LookupStrings {
        id: u64,
        keys: Vec<indicis::Key>,
        fields: Vec<String>,
    },
    LookupMany {
        id: u64,
        keys: Vec<indicis::Key>,
        fields: Vec<String>,
    },
    Lookup {
        id: u64,
        key: indicis::Key,
        fields: Vec<String>,
    },
    ReadDiagnostics {
        id: u64,
        query: Box<Request>,
    },
    Read {
        id: u64,
        query: Box<Request>,
    },
    ConfigureHost {
        id: u64,
        options: indicis::ResidentOptions,
        pool: Option<super::ranked::Pool>,
    },
    HostMemory {
        id: u64,
    },
    Stats {
        id: u64,
    },
    Refresh {
        id: u64,
    },
    Commit {
        id: u64,
        expected: u64,
        changes: Changes,
    },
    Locate {
        id: u64,
        key: indicis::Key,
    },
    Routing {
        id: u64,
    },
    SplitPartition {
        id: u64,
        expected: u64,
        partition: u64,
    },
    MergePartition {
        id: u64,
        expected: u64,
        partition: u64,
    },
    PublishDirectory {
        id: u64,
        expected: u64,
    },
    PublishPostings {
        id: u64,
        expected: u64,
    },
    PublishWeightedPages {
        id: u64,
        expected: u64,
        buckets: usize,
    },
    PublishPostingsBatch {
        id: u64,
        expected: u64,
        buckets: usize,
    },
    Publish {
        id: u64,
        expected: u64,
        revision: u64,
        changes: Changes,
    },
}

impl Action {
    pub(super) fn records_mut(&mut self) -> Result<&mut [Record], Error> {
        match self {
            Self::Host { records, .. } => Ok(records),
            Self::GroupTrySubmit { changes, .. }
            | Self::GroupSubmitWait { changes, .. }
            | Self::GroupSubmit { changes, .. }
            | Self::ExtendRanges { changes, .. }
            | Self::LogRanges { changes, .. }
            | Self::JournalRanges { changes, .. }
            | Self::CommitRanges { changes, .. }
            | Self::CommitIndexed { changes, .. }
            | Self::CommitSharded { changes, .. }
            | Self::CommitSplit { changes, .. }
            | Self::AppendRanges { changes, .. }
            | Self::Commit { changes, .. }
            | Self::Publish { changes, .. } => Ok(&mut changes.records),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Serialize, Clone, Copy)]
struct Stats {
    generation: u64,
    revision: u64,
    #[serde(rename = "chunksReused")]
    chunks_reused: usize,
}

#[derive(Serialize)]
struct Reply {
    result: indicis::Results,
    stats: Stats,
}

struct Replay {
    expected: u64,
    changes: Zeroizing<Vec<u8>>,
}

pub(super) struct State {
    db: Option<Database<FileStore>>,
    view: Option<Resident>,
    stats: Stats,
    replay: Option<Replay>,
    uncertain: bool,
    job: Option<(u64, indicis::PreparedCompaction)>,
    pin: Option<indicis::Pinned>,
}

fn cancelled(host: &Host) -> bool {
    host.send(4, "", &[]) != 0
}
fn failure(host: &Host, code: &str) -> Result<(), Error> {
    host.reply(&serde_json::json!({"failure":code}))
}

fn open(
    host: &Host,
    path: String,
    create: Option<Weights>,
    defer_resident: bool,
    options: Options,
) -> Result<(), Error> {
    options.validate()?;
    let store = match FileStore::open(path) {
        Err(Error::Cancelled) => return failure(host, "busy"),
        other => other?,
    };
    let db = if let Some(w) = create {
        match Database::create(store, w, options) {
            Err(Error::Unavailable | Error::AlreadyExists) => return failure(host, "ambiguous"),
            other => other?,
        }
    } else {
        Database::open(store, options)?
    };
    let view = if defer_resident {
        None
    } else {
        Some(db.resident(|_, _| true)?)
    };
    let generation = db.generation();
    register(host, Some(db), view, generation, 0)
}

fn register(
    host: &Host,
    db: Option<Database<FileStore>>,
    view: Option<Resident>,
    generation: u64,
    revision: u64,
) -> Result<(), Error> {
    let state = State {
        db,
        view,
        stats: Stats {
            generation,
            revision,
            chunks_reused: 0,
        },
        replay: None,
        uncertain: false,
        job: None,
        pin: None,
    };
    store(host, Object::Database(Box::new(Mutex::new(state))))
}

impl State {
    // Writers can defer the snapshot until the first operation that needs it.
    fn ensure_view(&mut self) -> Result<(), Error> {
        if self.view.is_none() {
            self.view = Some(
                self.db
                    .as_ref()
                    .ok_or(Error::Invalid)?
                    .resident(|_, _| true)?,
            );
        }
        Ok(())
    }

    fn refresh(&mut self, host: &Host) -> Result<(), Error> {
        self.stats.chunks_reused = if let Some(view) = &mut self.view {
            self.db
                .as_ref()
                .ok_or(Error::Invalid)?
                .refresh(view, |_, _| true)?
        } else {
            self.ensure_view()?;
            0
        };
        host.reply(&self.stats)
    }

    fn commit(&mut self, host: &Host, expected: u64, changes: Changes) -> Result<(), Error> {
        self.advance(host, |db| db.commit(expected, changes))
    }

    fn advance(
        &mut self,
        host: &Host,
        apply: impl FnOnce(&mut Database<FileStore>) -> Result<u64, Error>,
    ) -> Result<(), Error> {
        let db = self.db.as_mut().ok_or(Error::Invalid)?;
        // A failed sync or post-commit refresh may leave a newer manifest on disk.
        // Block reads until the caller reopens and reconciles the generation.
        self.uncertain = true;
        let previous = db.generation();
        match apply(db) {
            // An already complete bounded publication did not change the
            // manifest. Keep any prepared maintenance job and resident view.
            Ok(generation) if generation == previous => {
                self.uncertain = false;
                return host.reply(&self.stats);
            }
            Ok(generation) => self.stats.generation = generation,
            Err(Error::Unavailable | Error::AlreadyExists) => return failure(host, "ambiguous"),
            Err(e) => {
                self.uncertain = false;
                return Err(e);
            }
        }
        self.job = None;
        if let Some(view) = &mut self.view {
            let Ok(reused) = db.refresh(view, |_, _| true) else {
                return failure(host, "ambiguous");
            };
            self.stats.chunks_reused = reused;
        }
        self.uncertain = false;
        host.reply(&self.stats)
    }

    fn host_memory(
        &mut self,
        host: &Host,
        configure: Option<(indicis::ResidentOptions, Option<super::ranked::Pool>)>,
    ) -> Result<(), Error> {
        if self.db.is_some() || self.pin.is_some() {
            return Err(Error::Invalid);
        }
        let view = self.view.as_mut().ok_or(Error::Invalid)?;
        if let Some((options, pool)) = configure {
            let attached = pool
                .map(|p| p.resolve().map(|pool| view.with_budget(pool)))
                .transpose()?;
            let next = attached
                .as_ref()
                .unwrap_or(view)
                .configured_until(options, || cancelled(host))?;
            *view = next;
        }
        host.reply(&view.memory())
    }

    fn publish(
        &mut self,
        host: &Host,
        expected: u64,
        revision: u64,
        changes: Changes,
    ) -> Result<(), Error> {
        if self.db.is_some() || self.pin.is_some() {
            return Err(Error::Invalid);
        }
        let encoded = changes.encode_frame()?;
        if revision == self.stats.revision
            && self
                .replay
                .as_ref()
                .is_some_and(|r| r.expected == expected && r.changes == encoded)
        {
            return host.reply(&self.stats);
        }
        if expected != self.stats.revision || revision <= expected {
            return Err(Error::Cancelled);
        }
        let (next, reused) = self
            .view
            .as_ref()
            .ok_or(Error::Invalid)?
            .edited_until(changes, || cancelled(host))?;
        self.view = Some(next);
        self.stats.revision = revision;
        self.stats.generation += 1;
        self.stats.chunks_reused = reused;
        self.replay = Some(Replay {
            expected,
            changes: encoded,
        });
        host.reply(&self.stats)
    }
}

fn latest_commit(store: &FileStore) -> Result<u64, Error> {
    use indicis::Storage;
    store
        .list()?
        .into_iter()
        .filter_map(|name| name.strip_prefix("commit-")?.parse::<u64>().ok())
        .max()
        .ok_or(Error::Unavailable)
}

fn open_unified(host: &Host, req: OpenUnifiedReq) -> Result<(), Error> {
    let shared = req.pool.map(super::ranked::Pool::resolve).transpose()?;
    let reader = if req.read_only {
        // Acquire the MVCC lease before opening so a concurrent collect()
        // cannot reclaim the generation between manifest read and lease write.
        let mut last_err = Error::Unavailable;
        let mut opened = None;
        for _ in 0..3 {
            let lease_store = FileStore::open_readonly(&req.path)?;
            let candidate = latest_commit(&lease_store)?;
            let lease = lease_store.acquire_lease(candidate)?;
            let files = FileStore::open_readonly(&req.path)?;
            match indicis::CollectionReader::open_with_decoded_limit(
                files,
                None,
                indicis::OpenOptions {
                    residency: req.residency,
                    engines: req.engines.clone(),
                    prepare: req.prepare,
                    budget: req.budget,
                    workspace: req.workspace,
                    shared: shared.clone(),
                },
                req.resident_decoded_bytes,
                |_, _| true,
            ) {
                Ok(reader) => {
                    if matches!(
                        reader.residency(),
                        indicis::Residency::Lazy | indicis::Residency::Budgeted
                    ) {
                        // The reader must match the generation pinned before open.
                        if reader.generation() != candidate {
                            continue;
                        }
                        opened = Some(reader.with_lease(lease));
                    } else {
                        drop(lease);
                        opened = Some(reader);
                    }
                    break;
                }
                Err(Error::Unavailable) => last_err = Error::Unavailable,
                Err(e) => return Err(e),
            }
        }
        opened.ok_or(last_err)?
    } else {
        let files = match FileStore::open(&req.path) {
            Err(Error::Cancelled) => return failure(host, "busy"),
            other => other?,
        };
        indicis::CollectionReader::open_with_decoded_limit(
            files,
            None,
            indicis::OpenOptions {
                residency: req.residency,
                engines: req.engines,
                prepare: req.prepare,
                budget: req.budget,
                workspace: req.workspace,
                shared,
            },
            req.resident_decoded_bytes,
            |_, _| true,
        )?
    };
    store(host, Object::Unified(Box::new(Mutex::new(Some(reader)))))
}

#[derive(Deserialize)]
pub(super) struct OpenUnifiedReq {
    #[serde(default)]
    table_budget: usize,
    #[serde(default)]
    resident_decoded_bytes: usize,
    path: String,
    residency: indicis::Residency,
    #[serde(default)]
    engines: Vec<indicis::Engine>,
    #[serde(default)]
    prepare: bool,
    budget: usize,
    workspace: usize,
    pool: Option<super::ranked::Pool>,
    #[serde(default)]
    read_only: bool,
}

fn open_paged(
    host: &Host,
    path: &str,
    cache: usize,
    workspace: usize,
    pool: Option<super::ranked::Pool>,
    read_only: bool,
) -> Result<(), Error> {
    let shared = pool.map(super::ranked::Pool::resolve).transpose()?;
    let reader = if read_only {
        // Acquire the MVCC lease before opening so a concurrent collect()
        // cannot reclaim the generation between manifest read and lease write.
        let mut last_err = Error::Unavailable;
        let mut opened = None;
        for _ in 0..3 {
            let lease_store = FileStore::open_readonly(path)?;
            let candidate = latest_commit(&lease_store)?;
            let lease = lease_store.acquire_lease(candidate)?;
            let files = FileStore::open_readonly(path)?;
            match indicis::PagedReader::open(
                files,
                indicis::PageOptions {
                    cache,
                    workspace,
                    shared: shared.clone(),
                },
            ) {
                Ok(reader) => {
                    // The reader must match the generation pinned before open.
                    if reader.generation() != candidate {
                        continue;
                    }
                    opened = Some(reader.with_lease(lease));
                    break;
                }
                Err(Error::Unavailable) => last_err = Error::Unavailable,
                Err(e) => return Err(e),
            }
        }
        opened.ok_or(last_err)?
    } else {
        let files = match FileStore::open(path) {
            Err(Error::Cancelled) => return failure(host, "busy"),
            other => other?,
        };
        indicis::PagedReader::open(
            files,
            indicis::PageOptions {
                cache,
                workspace,
                shared,
            },
        )?
    };
    store(host, Object::Paged(Box::new(Mutex::new(Some(reader)))))
}

fn walk_records(host: &Host, path: &str, expected: u64, frames: bool) -> Result<(), Error> {
    let store = match FileStore::open(path) {
        Err(Error::Cancelled) => return failure(host, "busy"),
        other => other?,
    };
    let mut db = Database::open(store, Options::default())?;
    if db.generation() != expected {
        return failure(host, "stale");
    }
    let mut buffer = Zeroizing::new(Vec::new());
    let flush = |data: &mut Zeroizing<Vec<u8>>| -> Result<(), Error> {
        if !data.is_empty() && host.send(5, "", data) != 0 {
            return Err(Error::Cancelled);
        }
        zeroize::Zeroize::zeroize(data.as_mut_slice());
        data.clear();
        Ok(())
    };
    let count = db.walk_records(
        expected,
        || cancelled(host),
        |row| {
            if frames && !row.blobs.is_empty() {
                buffer.extend_from_slice(&row.encode_frame()?);
            } else {
                serde_json::to_writer(&mut *buffer, row).map_err(|_| Error::Invalid)?;
            }
            buffer.push(b'\n');
            if buffer.len() >= 512 << 10 {
                flush(&mut buffer)?;
            }
            Ok(())
        },
    )?;
    flush(&mut buffer)?;
    host.reply(&serde_json::json!({"generation":expected,"count":count}))
}

pub(super) fn run(host: &Host, action: Action) -> Result<(), Error> {
    if cancelled(host) {
        return Err(Error::Cancelled);
    }
    match action {
        Action::WalkRecords {
            path,
            expected,
            frames,
        } => walk_records(host, &path, expected, frames),
        Action::ExtendRanges {
            path,
            expected,
            changes,
        } => reply_ranges(
            host,
            indicis::extend_ranges(path, expected, &changes, || cancelled(host)),
        ),
        Action::LogRanges {
            path,
            expected,
            changes,
        } => reply_ranges(
            host,
            indicis::log_ranges(path, expected, &changes, || cancelled(host)),
        ),
        Action::JournalRanges {
            path,
            expected,
            changes,
        } => reply_ranges(
            host,
            indicis::journal_ranges(path, expected, changes, || cancelled(host)),
        ),
        Action::RecoverRanges { path } => {
            reply_ranges(host, indicis::recover_ranges(path, || cancelled(host)))
        }
        Action::CommitRanges {
            path,
            expected,
            changes,
        } => reply_ranges(
            host,
            indicis::commit_ranges(path, expected, changes, || cancelled(host)),
        ),
        Action::CommitSplit {
            path,
            expected,
            changes,
            rows,
        } => reply_ranges(
            host,
            indicis::commit_ranges_with_leaf_rows(path, expected, changes, rows, || {
                cancelled(host)
            }),
        ),
        Action::CommitIndexed {
            path,
            expected,
            changes,
            outputs,
        } => commit_indexed(host, &path, expected, changes, &outputs),
        Action::StorageHints { path } => host.reply(&indicis::storage_hints(path)),
        Action::SnapshotCapabilities => host.reply(&indicis::snapshot_capabilities()),
        Action::DescribeSnapshot {
            path,
            generation,
            collection,
            inventory,
        } => match indicis::describe_snapshot(
            path,
            generation,
            &collection,
            inventory.as_deref().map(std::path::Path::new),
            || cancelled(host),
        ) {
            Ok(contract) => host.reply(&contract),
            Err(Error::AlreadyExists) => failure(host, "conflict"),
            Err(e) => Err(e),
        },
        Action::VerifyContract { path, contract } => {
            indicis::verify_contract(path, &contract, || cancelled(host))?;
            host.reply(&contract)
        }
        other => run_packs(host, other),
    }
}

fn run_packs(host: &Host, action: Action) -> Result<(), Error> {
    match action {
        Action::SearchPacked {
            table_budget,
            read_ahead,
            size,
            generation,
            query,
            workspace,
        } => search_packed(
            host,
            size,
            generation,
            &query,
            workspace,
            table_budget,
            read_ahead,
        ),
        Action::ClusterKeys {
            path,
            expected,
            keys,
            scan_bytes,
        } => host.reply(&indicis::cluster_keys(
            path,
            expected,
            &keys,
            scan_bytes,
            || cancelled(host),
        )?),
        Action::ReplicatePack {
            path,
            destination,
            name,
        } => {
            indicis::replicate_pack(path, destination, &name, || cancelled(host))?;
            host.reply(&true)
        }
        Action::CompactPacksStep {
            path,
            names,
            max_packs,
        } => host.reply(&indicis::compact_packs_step(
            path,
            &names,
            max_packs,
            || cancelled(host),
        )?),
        Action::CompactPacks { path, names, apply } => {
            host.reply(&indicis::compact_packs(path, &names, apply, || {
                cancelled(host)
            })?)
        }
        other => run_indexes(host, other),
    }
}

fn run_indexes(host: &Host, action: Action) -> Result<(), Error> {
    match action {
        Action::ConfigurePages { path, pages } => {
            indicis::configure_pages(path, &pages)?;
            host.reply(&true)
        }
        Action::ConfigureCompactColumns { path, enabled } => {
            indicis::configure_compact_columns(path, enabled)?;
            host.reply(&true)
        }
        Action::ConfigureBlockRows { path, rows } => {
            indicis::configure_block_rows(path, rows)?;
            host.reply(&true)
        }
        Action::AppendRanges {
            path,
            expected,
            changes,
            bytes,
            batches,
        } => host.reply(&indicis::append_ranges(
            path,
            expected,
            &changes,
            indicis::WalBudget { bytes, batches },
            || cancelled(host),
        )?),
        Action::BuildCompactCover {
            path,
            expected,
            destination,
            cover,
            previous,
        } => host.reply(&indicis::update_compact_cover(
            path.as_ref(),
            expected,
            destination.as_ref(),
            &cover,
            previous
                .as_ref()
                .map(|(n, file, digest)| (*n, file.as_ref(), digest.as_str())),
            || cancelled(host),
        )?),
        Action::BuildCover {
            path,
            expected,
            destination,
            cover,
            previous,
        } => host.reply(&indicis::update_cover(
            path.as_ref(),
            expected,
            destination.as_ref(),
            &cover,
            previous
                .as_ref()
                .map(|(n, file, digest)| (*n, file.as_ref(), digest.as_str())),
            || cancelled(host),
        )?),
        other => run_open_or_index(host, other),
    }
}
fn run_open_or_index(host: &Host, action: Action) -> Result<(), Error> {
    match action {
        Action::Open {
            path,
            defer_resident,
            options,
        } => open(host, path, None, defer_resident, options),
        Action::Create {
            path,
            weights,
            defer_resident,
            options,
        } => open(host, path, Some(*weights), defer_resident, options),
        Action::Host {
            revision,
            weights,
            records,
        } => open_host(host, revision, *weights, records),
        Action::CommitSharded {
            path,
            expected,
            destination,
            changes,
            specs,
        } => {
            if specs.is_empty() {
                return Err(Error::Invalid);
            }
            match indicis::commit_sharded(
                path.as_ref(),
                expected,
                changes,
                destination.as_ref(),
                &specs,
                || cancelled(host),
            ) {
                Ok((generation, parts)) => {
                    host.reply(&serde_json::json!({"generation":generation,"parts":parts}))
                }
                Err(e) => reply_ranges(host, Err(e)),
            }
        }
        Action::BuildShards {
            path,
            destination,
            expected,
            spec,
        } => host.reply(&indicis::build_shards(
            path.as_ref(),
            expected,
            destination.as_ref(),
            &spec,
            || cancelled(host),
        )?),
        Action::BuildSecondary {
            path,
            destination,
            expected,
            spec,
        } => host.reply(&indicis::build_secondary(
            path.as_ref(),
            destination.as_ref(),
            expected,
            &spec,
            || cancelled(host),
        )?),
        other => run_storage(host, other),
    }
}

type Access = std::collections::HashMap<String, std::collections::HashSet<String>>;

fn search_snapshot(host: &Host, action: Action, access: Option<&Access>) -> Result<(), Error> {
    let allow = |ns: &str, id: &str| {
        access
            .as_ref()
            .is_none_or(|keys| keys.get(ns).is_some_and(|ids| ids.contains(id)))
    };
    match action {
        Action::SearchPlaced { placement, request } => {
            match indicis::search_placed(
                &serde_json::from_value(placement).map_err(|_| Error::Invalid)?,
                &request,
                allow,
                || cancelled(host),
            ) {
                Ok(page) => send_search(host, &page),
                Err(Error::Expired) => failure(host, "expired"),
                Err(e) => Err(e),
            }
        }
        Action::RankedBatch { path, request } => {
            #[derive(Serialize)]
            struct Reply<T> {
                page: T,
            }
            let store = FileStore::open_readonly(path)?;
            match indicis::search_ranked_batch(&store, *request, allow, || cancelled(host)) {
                Ok(page) => send_search(host, &Reply { page }),
                Err(Error::Expired) => failure(host, "expired"),
                Err(e) => Err(e),
            }
        }
        Action::SearchPartitions { path, request } => {
            let store = FileStore::open_readonly(path)?;
            match indicis::search_partitions(&store, &request, allow, || cancelled(host)) {
                Ok(page) => send_search(host, &page),
                Err(Error::Expired) => failure(host, "expired"),
                Err(e) => Err(e),
            }
        }
        _ => Err(Error::Invalid),
    }
}

fn run_storage(host: &Host, action: Action) -> Result<(), Error> {
    match action {
        Action::StageReplica {
            path,
            destination,
            plan,
        } => match indicis::stage_replica(path, destination, &plan, || cancelled(host)) {
            Ok(report) => host.reply(&report),
            Err(Error::Cancelled) => failure(host, "busy"),
            Err(e) => Err(e),
        },
        Action::RestrictedPartitions {
            path,
            placement,
            request,
            access,
        } => {
            let search = match (path, placement) {
                (Some(path), None) => Action::SearchPartitions { path, request },
                (None, Some(placement)) => Action::SearchPlaced { placement, request },
                _ => return Err(Error::Invalid),
            };
            search_snapshot(host, search, Some(&access))
        }
        Action::RestrictedBatch {
            path,
            request,
            access,
        } => search_snapshot(host, Action::RankedBatch { path, request }, Some(&access)),
        action @ (Action::SearchPlaced { .. }
        | Action::SearchPartitions { .. }
        | Action::RankedBatch { .. }) => search_snapshot(host, action, None),
        Action::CreateOverlay {
            path,
            destination,
            generation,
            digest,
        } => match indicis::create_overlay(path, destination, generation, &digest, || {
            cancelled(host)
        }) {
            Ok(report) => host.reply(&report),
            Err(Error::AlreadyExists) => failure(host, "conflict"),
            Err(Error::Cancelled) => failure(host, "busy"),
            Err(err) => Err(err),
        },
        Action::PackSnapshot {
            path,
            destination,
            generation,
        } => match indicis::pack_snapshot(path, destination, generation, || cancelled(host)) {
            Ok(report) => host.reply(&report),
            Err(Error::AlreadyExists) => failure(host, "conflict"),
            Err(err) => Err(err),
        },
        Action::SyncSnapshot {
            path,
            destination,
            generation,
            digest,
        } => {
            match indicis::sync_snapshot(path, destination, generation, &digest, || cancelled(host))
            {
                Ok(report) => host.reply(&report),
                Err(Error::AlreadyExists) => failure(host, "conflict"),
                Err(Error::Cancelled) => failure(host, "busy"),
                Err(err) => Err(err),
            }
        }
        Action::ExportSnapshot {
            path,
            destination,
            generation,
        } => match indicis::export_snapshot(path, destination, generation, || cancelled(host)) {
            Ok(report) => host.reply(&report),
            Err(Error::AlreadyExists) => failure(host, "conflict"),
            Err(Error::Cancelled) => failure(host, "busy"),
            Err(err) => Err(err),
        },
        Action::VerifySnapshot { path, generation } => {
            host.reply(&indicis::verify_snapshot(path, generation, || {
                cancelled(host)
            })?)
        }
        Action::OpenUnified(req) => open_unified(host, req),
        Action::OpenSnapshot {
            generation,
            options,
        } => open_snapshot(host, generation, options),
        Action::OpenPaged {
            path,
            cache,
            workspace,
            pool,
            read_only,
        } => open_paged(host, &path, cache, workspace, pool, read_only),
        other => run_existing(host, other),
    }
}

fn run_existing(host: &Host, action: Action) -> Result<(), Error> {
    let id = match action {
        Action::WalkRecords { .. }
        | Action::SearchPacked { .. }
        | Action::ExtendRanges { .. }
        | Action::LogRanges { .. }
        | Action::JournalRanges { .. }
        | Action::RecoverRanges { .. }
        | Action::CommitRanges { .. }
        | Action::CommitIndexed { .. }
        | Action::CommitSplit { .. }
        | Action::ClusterKeys { .. }
        | Action::ReplicatePack { .. }
        | Action::CompactPacksStep { .. }
        | Action::CompactPacks { .. }
        | Action::ConfigurePages { .. }
        | Action::ConfigureCompactColumns { .. }
        | Action::ConfigureBlockRows { .. }
        | Action::BuildCompactCover { .. }
        | Action::BuildCover { .. }
        | Action::BuildShards { .. }
        | Action::CommitSharded { .. }
        | Action::AppendRanges { .. }
        | Action::BuildSecondary { .. }
        | Action::StorageHints { .. }
        | Action::SnapshotCapabilities
        | Action::DescribeSnapshot { .. }
        | Action::VerifyContract { .. }
        | Action::StageReplica { .. }
        | Action::RestrictedPartitions { .. }
        | Action::RestrictedBatch { .. }
        | Action::SearchPlaced { .. }
        | Action::RankedBatch { .. }
        | Action::SearchPartitions { .. }
        | Action::CreateOverlay { .. }
        | Action::PackSnapshot { .. }
        | Action::SyncSnapshot { .. }
        | Action::ExportSnapshot { .. }
        | Action::VerifySnapshot { .. }
        | Action::OpenUnified(_)
        | Action::OpenSnapshot { .. }
        | Action::OpenPaged { .. } => return Err(Error::Invalid),
        Action::GroupOpen(_)
        | Action::GroupCheckpoint(_)
        | Action::GroupBackground(_)
        | Action::GroupTrySubmit { .. }
        | Action::GroupPipeline(_)
        | Action::GroupIncremental(_)
        | Action::GroupPipelineIncremental(_)
        | Action::GroupSubmitWait { .. }
        | Action::GroupSubmit { .. }
        | Action::GroupWait { .. }
        | Action::GroupStats { .. }
        | Action::GroupFlush { .. } => return run_group(host, action),
        Action::Maintenance { id, work } => return maintenance::run(host, id, work),
        Action::Open { .. } | Action::Create { .. } | Action::Host { .. } => {
            return Err(Error::Invalid);
        }
        Action::PageCache { id, .. }
        | Action::LimitPages { id, .. }
        | Action::FrequencyScratch { id, .. }
        | Action::AttachCover { id, .. }
        | Action::CoverPage { id, .. }
        | Action::AttachShards { id, .. }
        | Action::AttachSecondary { id, .. }
        | Action::LookupStrings { id, .. }
        | Action::LookupBytes { id, .. }
        | Action::LookupBytesDiagnostics { id, .. }
        | Action::LookupMany { id, .. }
        | Action::Lookup { id, .. }
        | Action::ReadDiagnostics { id, .. }
        | Action::Read { id, .. }
        | Action::ConfigureHost { id, .. }
        | Action::HostMemory { id }
        | Action::Stats { id }
        | Action::Refresh { id }
        | Action::Commit { id, .. }
        | Action::Locate { id, .. }
        | Action::Routing { id }
        | Action::PartitionSummaries { id, .. }
        | Action::SplitPartition { id, .. }
        | Action::MergePartition { id, .. }
        | Action::PublishDirectory { id, .. }
        | Action::PublishPostings { id, .. }
        | Action::PublishWeightedPages { id, .. }
        | Action::PublishPostingsBatch { id, .. }
        | Action::Publish { id, .. } => id,
    };
    dispatch(host, id, action)
}

fn open_host(
    host: &Host,
    revision: u64,
    weights: Weights,
    records: Vec<Record>,
) -> Result<(), Error> {
    let view = Resident::from_batch(Batch {
        version: 1,
        weights,
        records,
        queries: vec![],
    })?;
    register(host, None, Some(view), 1, revision)
}
fn dispatch(host: &Host, id: u64, action: Action) -> Result<(), Error> {
    let obj = object(id)?;
    if let Object::Unified(reader) = &*obj {
        return unified(host, reader, action);
    }
    if let Object::Paged(reader) = &*obj {
        return paged(host, reader, action);
    }
    let Object::Database(state) = &*obj else {
        return Err(Error::Invalid);
    };
    let mut state = state.lock().map_err(|_| Error::Unavailable)?;
    if state.uncertain {
        return failure(host, "ambiguous");
    }
    match action {
        Action::Read { query, .. } => {
            state.ensure_view()?;
            let view = state.view.clone().ok_or(Error::Invalid)?;
            let snapshot = state.stats;
            drop(state);
            let polls = std::cell::Cell::new(0_u32);
            let result = view.search_until(&query, || {
                let n = polls.get();
                polls.set(n.wrapping_add(1));
                n.is_multiple_of(64) && cancelled(host)
            })?;
            reply(host, result, snapshot)
        }
        Action::ConfigureHost { options, pool, .. } => {
            state.host_memory(host, Some((options, pool)))
        }
        Action::HostMemory { .. } => state.host_memory(host, None),
        Action::Stats { .. } => host.reply(&state.stats),
        Action::Refresh { .. } => state.refresh(host),
        Action::Commit {
            expected, changes, ..
        } => state.commit(host, expected, changes),
        Action::Locate { key, .. } => {
            host.reply(&state.db.as_ref().ok_or(Error::Invalid)?.locate(&key))
        }
        Action::Routing { .. } => host.reply(&state.db.as_ref().ok_or(Error::Invalid)?.routing()),
        Action::PartitionSummaries {
            expected, enabled, ..
        } => state.advance(host, |db| db.partition_summaries(expected, enabled)),
        Action::SplitPartition {
            expected,
            partition,
            ..
        } => state.advance(host, |db| db.split_partition(expected, partition)),
        Action::MergePartition {
            expected,
            partition,
            ..
        } => state.advance(host, |db| db.merge_partition(expected, partition)),
        Action::PublishDirectory { expected, .. } => {
            state.advance(host, |db| db.publish_directory(expected))
        }
        Action::PublishWeightedPages {
            expected, buckets, ..
        } => state.advance(host, |db| db.publish_weighted_pages(expected, buckets)),
        Action::PublishPostingsBatch {
            expected, buckets, ..
        } => state.advance(host, |db| db.publish_postings_batch(expected, buckets)),
        Action::PublishPostings { expected, .. } => {
            state.advance(host, |db| db.publish_postings_checked(expected))
        }
        Action::Publish {
            expected,
            revision,
            changes,
            ..
        } => state.publish(host, expected, revision, changes),
        _ => Err(Error::Invalid),
    }
}

fn reply(host: &Host, result: indicis::Results, snapshot: Stats) -> Result<(), Error> {
    send_search(
        host,
        &Reply {
            result,
            stats: snapshot,
        },
    )
}

// Go already exposes each field as raw JSON. Framing preserves that value
// without parsing an enclosing object for every hit on the receiving side.
fn length(bytes: &mut Vec<u8>, size: usize) -> Result<(), Error> {
    bytes.extend_from_slice(&u32::try_from(size).map_err(|_| Error::Limit)?.to_le_bytes());
    Ok(())
}
fn string(bytes: &mut Vec<u8>, s: &str) -> Result<(), Error> {
    length(bytes, s.len())?;
    bytes.extend_from_slice(s.as_bytes());
    Ok(())
}

fn send_projection(
    host: &Host,
    binary: bool,
    generation: u64,
    fields: &[String],
    values: &[Option<indicis::Projection>],
    counters: Option<(&indicis::PagedDiagnostics, bool)>,
) -> Result<(), Error> {
    let [field] = fields else {
        return Err(Error::Invalid);
    };
    let magic = if binary { b"IBYT1" } else { b"ISTR1" };
    let mut bytes = Zeroizing::new(Vec::new());
    if let Some((d, extended)) = counters {
        // The timed action prefixes fixed-width counters to an intact IBYT1
        // frame. The Go decoder checks this version before borrowing any data.
        bytes.extend_from_slice(if extended { b"IBYD2" } else { b"IBYD1" });
        for value in [
            d.directory_reads,
            d.directory_hits,
            d.rows_examined,
            d.hits,
            d.misses,
            d.decoded,
            d.primary_bytes as u64,
            d.auxiliary_bytes as u64,
        ] {
            bytes.extend(value.to_le_bytes());
        }
        if extended {
            for value in [
                d.encoded_bytes,
                d.primary_reads,
                d.grouped_blocks,
                d.unmatched_bytes,
                d.locator_bytes,
            ] {
                bytes.extend(value.to_le_bytes());
            }
        }
    }
    bytes.extend_from_slice(magic);
    bytes.extend(generation.to_le_bytes());
    length(&mut bytes, values.len())?;
    for (i, item) in values.iter().enumerate() {
        if i.is_multiple_of(128) && cancelled(host) {
            return Err(Error::Cancelled);
        }
        if let Some(row) = item {
            match row.get(field) {
                None => bytes.push(1),
                Some(indicis::Value::Null) => bytes.push(2),
                Some(indicis::Value::Bytes(data)) if binary => {
                    bytes.push(3);
                    length(&mut bytes, data.len())?;
                    bytes.extend_from_slice(data);
                }
                Some(indicis::Value::Text(text)) if !binary => {
                    bytes.push(3);
                    string(&mut bytes, text)?;
                }
                Some(_) => return Err(Error::Invalid),
            }
        } else {
            bytes.push(0);
        }
    }
    send_bytes(host, &bytes)
}
fn send_cover(host: &Host, page: &indicis::CoverPage) -> Result<(), Error> {
    let mut bytes = Zeroizing::new(b"ICPG1".to_vec());
    bytes.extend_from_slice(&(page.count as u64).to_le_bytes());
    length(&mut bytes, page.hits.len())?;
    string(
        &mut bytes,
        &serde_json::to_string(&page.next).map_err(|_| Error::Invalid)?,
    )?;
    for (i, row) in page.hits.iter().enumerate() {
        if i.is_multiple_of(128) && cancelled(host) {
            return Err(Error::Cancelled);
        }
        string(&mut bytes, &row.namespace)?;
        string(&mut bytes, &row.id)?;
        length(&mut bytes, row.fields.len())?;
        for (k, v) in &row.fields {
            string(&mut bytes, k)?;
            let start = bytes.len();
            bytes.extend_from_slice(&[0; 4]);
            serde_json::to_writer(&mut *bytes, v).map_err(|_| Error::Invalid)?;
            let len = u32::try_from(bytes.len() - start - 4).map_err(|_| Error::Limit)?;
            bytes[start..start + 4].copy_from_slice(&len.to_le_bytes());
        }
        if bytes.len() > 64 << 20 {
            return Err(Error::Limit);
        }
    }
    send_bytes(host, &bytes)
}
fn send_search(host: &Host, report: &impl Serialize) -> Result<(), Error> {
    let bytes = Zeroizing::new(serde_json::to_vec(report).map_err(|_| Error::Invalid)?);
    send_bytes(host, &bytes)
}
fn send_bytes(host: &Host, bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() > 64 << 20 {
        return Err(Error::Limit);
    }
    if host.send(0, "", bytes) != 0 {
        return Err(Error::Unavailable);
    }
    Ok(())
}
struct Restore<'a> {
    slot: &'a Mutex<Option<indicis::PagedReader<FileStore>>>,
    reader: Option<indicis::PagedReader<FileStore>>,
}
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take()
            && let Ok(mut slot) = self.slot.lock()
        {
            *slot = Some(reader);
        }
    }
}

#[derive(Serialize)]
struct UnifiedStats {
    generation: u64,
    residency: indicis::Residency,
    revision: u64,
    #[serde(rename = "chunksReused")]
    chunks_reused: usize,
}

struct RestoreUnified<'a> {
    slot: &'a Mutex<Option<indicis::CollectionReader<FileStore>>>,
    reader: Option<indicis::CollectionReader<FileStore>>,
}
impl Drop for RestoreUnified<'_> {
    fn drop(&mut self) {
        if let Some(reader) = self.reader.take()
            && let Ok(mut slot) = self.slot.lock()
        {
            *slot = Some(reader);
        }
    }
}

#[derive(Serialize)]
struct Report {
    result: indicis::Results,
    diagnostics: indicis::SearchDiagnostics,
}

fn unified(
    host: &Host,
    slot: &Mutex<Option<indicis::CollectionReader<FileStore>>>,
    action: Action,
) -> Result<(), Error> {
    let reader = slot
        .lock()
        .map_err(|_| Error::Unavailable)?
        .take()
        .ok_or(Error::Unavailable)?;
    let mut guard = RestoreUnified {
        slot,
        reader: Some(reader),
    };

    let reader = guard.reader.as_mut().ok_or(Error::Unavailable)?;
    match action {
        Action::FrequencyScratch { path, .. } => {
            reader.set_frequency_scratch(path.as_deref().map(std::path::Path::new))?;
            drop(guard);
            host.reply(&true)
        }
        Action::AttachShards { path, spec, .. } => {
            reader.attach_shards(path.as_ref(), spec, || cancelled(host))?;
            let generation = reader.generation();
            drop(guard);
            host.reply(&generation)
        }
        Action::AttachSecondary {
            path, spec, digest, ..
        } => {
            reader.attach_secondary(path.as_ref(), spec, &digest, || cancelled(host))?;
            let generation = reader.generation();
            drop(guard);
            host.reply(&generation)
        }
        Action::AttachCover {
            path,
            cover,
            digest,
            ..
        } => {
            reader.attach_cover(path.as_ref(), &cover, &digest, || cancelled(host))?;
            let n = reader.generation();
            drop(guard);
            host.reply(&n)
        }
        Action::CoverPage {
            frames,
            label,
            prefix,
            from,
            through,
            scope,
            cursor,
            limit,
            ..
        } => {
            let query = indicis::CoverQuery {
                label: &label,
                prefix,
                from,
                through,
                scope: &scope,
            };
            let polls = std::cell::Cell::new(0usize);
            let out = reader.cover_page(&query, cursor.as_ref(), limit, || {
                let n = polls.get();
                polls.set(n.wrapping_add(1));
                n.is_multiple_of(32) && cancelled(host)
            })?;
            drop(guard);
            if cancelled(host) {
                return Err(Error::Cancelled);
            }
            if frames {
                send_cover(host, &out)
            } else {
                send_search(host, &out)
            }
        }
        other => unified_action(host, guard, other),
    }
}

impl Stats {
    const fn generation(generation: u64) -> Self {
        Self {
            generation,
            revision: 0,
            chunks_reused: 0,
        }
    }
}

fn unified_action(host: &Host, mut guard: RestoreUnified<'_>, action: Action) -> Result<(), Error> {
    let reader = guard.reader.as_mut().ok_or(Error::Unavailable)?;
    let (timed, extended) = match &action {
        Action::LookupBytesDiagnostics { io_counters, .. } => (true, *io_counters),
        _ => (false, false),
    };
    let binary = timed || matches!(action, Action::LookupBytes { .. });
    let strings = matches!(action, Action::LookupStrings { .. });
    match action {
        Action::Stats { .. } => {
            let generation = reader.generation();
            let residency = reader.residency();
            drop(guard);
            host.reply(&UnifiedStats {
                generation,
                residency,
                revision: 0,
                chunks_reused: 0,
            })
        }
        Action::Refresh { .. } => {
            let generation = reader.refresh()?;
            drop(guard);
            host.reply(&Stats::generation(generation))
        }
        Action::PageCache { trim, .. } => {
            if cancelled(host) {
                return Err(Error::Cancelled);
            }
            if trim {
                reader.trim();
            }
            let stats = reader.page_stats().unwrap_or_default();
            drop(guard);
            host.reply(&stats)
        }
        Action::LimitPages {
            primary, auxiliary, ..
        } => {
            reader.limit_pages(primary, auxiliary)?;
            drop(guard);
            host.reply(&true)
        }
        Action::LookupBytesDiagnostics { keys, fields, .. }
        | Action::LookupBytes { keys, fields, .. }
        | Action::LookupStrings { keys, fields, .. }
        | Action::LookupMany { keys, fields, .. } => {
            let (values, counters) = if timed {
                let (values, counters) =
                    reader
                        .lookup_many_with_diagnostics_until(&keys, &fields, || cancelled(host))?;
                (values, Some(counters.unwrap_or_default()))
            } else {
                (
                    reader.lookup_many_until(&keys, &fields, || cancelled(host))?,
                    None,
                )
            };
            let generation = reader.generation();
            drop(guard);
            if strings || binary {
                send_projection(
                    host,
                    binary,
                    generation,
                    &fields,
                    &values,
                    counters.as_ref().map(|c| (c, extended)),
                )
            } else {
                send_search(host, &BatchReply { generation, values })
            }
        }
        Action::Lookup { key, fields, .. } => {
            let values = reader.lookup_until(&key, &fields, || cancelled(host))?;
            let generation = reader.generation();
            drop(guard);
            send_search(host, &LookupResponse { generation, values })
        }
        Action::ReadDiagnostics { query, .. } => {
            let (result, diagnostics) =
                reader.search_with_diagnostics_until(&query, || cancelled(host))?;
            drop(guard);
            send_search(
                host,
                &Report {
                    result,
                    diagnostics,
                },
            )
        }
        Action::Read { query, .. } => {
            let result = reader.search_until(&query, || cancelled(host))?;
            drop(guard);
            let generation = result.generation;
            reply(host, result, Stats::generation(generation))
        }
        _ => Err(Error::Invalid),
    }
}

fn paged(
    host: &Host,
    slot: &Mutex<Option<indicis::PagedReader<FileStore>>>,
    action: Action,
) -> Result<(), Error> {
    let reader = slot
        .lock()
        .map_err(|_| Error::Unavailable)?
        .take()
        .ok_or(Error::Unavailable)?;
    // Never hold the slot mutex across synchronous host callbacks.
    let mut guard = Restore {
        slot,
        reader: Some(reader),
    };
    let reader = guard.reader.as_mut().ok_or(Error::Unavailable)?;
    match action {
        Action::Stats { .. } => {
            let generation = reader.generation();
            drop(guard);
            host.reply(&Stats {
                generation,
                revision: 0,
                chunks_reused: 0,
            })
        }
        Action::Refresh { .. } => {
            let generation = reader.refresh()?;
            drop(guard);
            host.reply(&Stats {
                generation,
                revision: 0,
                chunks_reused: 0,
            })
        }
        Action::PageCache { trim, .. } => {
            if cancelled(host) {
                return Err(Error::Cancelled);
            }
            if trim {
                reader.trim();
            }
            let stats = reader.stats();
            drop(guard);
            host.reply(&stats)
        }
        Action::Read { query, .. } => {
            let result = reader.search_until(&query, |_, _| true, || cancelled(host))?;
            drop(guard);
            let generation = result.generation;
            reply(
                host,
                result,
                Stats {
                    generation,
                    revision: 0,
                    chunks_reused: 0,
                },
            )
        }
        _ => Err(Error::Invalid),
    }
}

#[derive(Serialize)]
struct LookupResponse {
    generation: u64,
    values: Option<std::collections::BTreeMap<String, indicis::Value>>,
}

fn open_snapshot(host: &Host, generation: u64, options: OpenUnifiedReq) -> Result<(), Error> {
    let reader = indicis::CollectionReader::open_with_decoded_limit(
        FileStore::open_snapshot_with_budget(&options.path, options.table_budget)?,
        Some(generation),
        indicis::OpenOptions {
            residency: options.residency,
            engines: options.engines,
            prepare: options.prepare,
            budget: options.budget,
            workspace: options.workspace,
            shared: options.pool.map(super::ranked::Pool::resolve).transpose()?,
        },
        options.resident_decoded_bytes,
        |_, _| true,
    )?;
    store(host, Object::Unified(Box::new(Mutex::new(Some(reader)))))
}

fn commit_indexed(
    host: &Host,
    path: &str,
    expected: u64,
    changes: Changes,
    outputs: &[IndexOutput],
) -> Result<(), Error> {
    let specs = outputs
        .iter()
        .map(|spec| {
            let previous = match (&spec.previous, &spec.digest) {
                (None, None) => None,
                (Some(file), Some(hash)) => Some((file.as_ref(), hash.as_str())),
                _ => return Err(Error::Invalid),
            };
            Ok(indicis::IndexOutput {
                destination: spec.destination.as_ref(),
                fields: &spec.fields,
                previous,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    match indicis::commit_indexed(path.as_ref(), expected, changes, &specs, || cancelled(host)) {
        Ok((generation, digests)) => {
            host.reply(&serde_json::json!({"generation":generation,"digests":digests}))
        }
        Err(e) => reply_ranges(host, Err(e)),
    }
}

fn reply_ranges(host: &Host, result: Result<u64, Error>) -> Result<(), Error> {
    match result {
        Ok(generation) => host.reply(&serde_json::json!({"generation":generation})),
        Err(Error::Cancelled) => failure(host, "busy"),
        Err(Error::Expired) => failure(host, "stale"),
        Err(e) => Err(e),
    }
}

#[derive(Serialize)]
struct BatchReply {
    generation: u64,
    values: Vec<Option<indicis::Projection>>,
}

fn search_packed(
    host: &Host,
    size: u64,
    generation: u64,
    query: &Request,
    workspace: usize,
    table_budget: usize,
    read_ahead: usize,
) -> Result<(), Error> {
    let source =
        indicis::snapshot_with_read_ahead(size, table_budget, read_ahead, |mut offset, buf| {
            for part in buf.chunks_mut(1 << 20) {
                if cancelled(host) {
                    return Err(Error::Cancelled);
                }
                let data = Zeroizing::new(
                    host.file(&format!("{offset}/{}", part.len()))
                        .map_err(|_| Error::Unavailable)?
                        .into_inner(),
                );
                if data.len() != part.len() {
                    return Err(Error::Invalid);
                }
                part.copy_from_slice(&data);
                offset += part.len() as u64;
            }
            Ok(())
        })?;
    let mut reader = indicis::CollectionReader::open_snapshot(
        source,
        generation,
        indicis::OpenOptions {
            residency: indicis::Residency::Lazy,
            workspace,
            ..indicis::OpenOptions::default()
        },
        |_, _| true,
    )?;
    send_search(host, &reader.search_until(query, || cancelled(host))?)
}

impl CheckpointConfig {
    const fn policy(self, background: bool) -> indicis::GroupPolicy {
        let Self {
            batches,
            bytes,
            interval_ns,
            ..
        } = self;
        let interval = std::time::Duration::from_nanos(interval_ns);
        if background {
            indicis::GroupPolicy::AsyncCheckpointed {
                batches,
                bytes,
                interval,
            }
        } else {
            indicis::GroupPolicy::Checkpointed {
                batches,
                bytes,
                interval,
            }
        }
    }
}

fn open_group(
    path: String,
    expected: u64,
    options: indicis::GroupOptions,
    incremental: bool,
    layout: Option<(indicis::CheckpointLayout, JournalMode)>,
) -> Result<indicis::GroupWriter, Error> {
    if let Some((layout, mode)) = layout {
        if matches!(mode, JournalMode::Adaptive) {
            return indicis::GroupWriter::open_adaptive(
                path,
                expected,
                options,
                incremental,
                layout,
            );
        }
        if matches!(mode, JournalMode::Inline) {
            return indicis::GroupWriter::open_inline(path, expected, options, incremental, layout);
        }
        indicis::GroupWriter::open_with_layout(path, expected, options, incremental, layout)
    } else if incremental {
        indicis::GroupWriter::open_incremental(path, expected, options)
    } else {
        indicis::GroupWriter::open(path, expected, options)
    }
}

fn run_group(host: &Host, action: Action) -> Result<(), Error> {
    let background = matches!(action, Action::GroupBackground(_));
    let checkpointed = background || matches!(action, Action::GroupCheckpoint(_));
    let pipeline = matches!(
        action,
        Action::GroupPipeline(_) | Action::GroupPipelineIncremental(_)
    );
    let incremental = matches!(
        action,
        Action::GroupIncremental(_) | Action::GroupPipelineIncremental(_)
    );
    match action {
        Action::GroupOpen(config)
        | Action::GroupCheckpoint(config)
        | Action::GroupBackground(config)
        | Action::GroupPipeline(config)
        | Action::GroupIncremental(config)
        | Action::GroupPipelineIncremental(config) => {
            let GroupConfig {
                path,
                expected,
                requests,
                bytes,
                delay_ns,
                journalled,
                checkpoint,
            } = config;
            if checkpointed != checkpoint.is_some() || (checkpointed && !journalled) {
                return Err(Error::Invalid);
            }
            let layout = checkpoint.as_ref().map(|c| {
                (
                    indicis::CheckpointLayout {
                        parallel: c.parallel,
                        packed: c.packed,
                    },
                    c.journal_mode,
                )
            });
            let incremental = incremental || checkpoint.as_ref().is_some_and(|c| c.incremental);
            if (pipeline || incremental) && !journalled {
                return Err(Error::Invalid);
            }
            let options = indicis::GroupOptions {
                requests,
                bytes,
                delay: std::time::Duration::from_nanos(delay_ns),
                policy: match checkpoint {
                    Some(c) => c.policy(background),
                    None if pipeline => indicis::GroupPolicy::Pipelined,
                    None if journalled => indicis::GroupPolicy::Journalled,
                    None => indicis::GroupPolicy::Published,
                },
            };
            let writer = open_group(path, expected, options, incremental, layout)?;
            store(host, Object::Group(Box::new(writer)))
        }
        Action::GroupTrySubmit {
            id,
            changes,
            timeout_ns,
        } => submit_group(host, id, changes, timeout_ns, true),
        Action::GroupSubmit { id, changes } => submit_group(host, id, changes, 0, false),
        Action::GroupSubmitWait {
            id,
            changes,
            timeout_ns,
        } => submit_group(host, id, changes, timeout_ns, false),
        Action::GroupWait { id } => {
            let obj = object(id)?;
            let Object::Ticket(ticket) = obj.as_ref() else {
                return Err(Error::Invalid);
            };
            let pending = ticket
                .lock()
                .map_err(|_| Error::Unavailable)?
                .take()
                .ok_or(Error::Invalid)?;
            host.reply(&pending.wait()?)
        }
        Action::GroupStats { id } => {
            let obj = object(id)?;
            let Object::Group(writer) = obj.as_ref() else {
                return Err(Error::Invalid);
            };
            host.reply(&writer.stats())
        }
        Action::GroupFlush { id } => {
            let obj = object(id)?;
            let Object::Group(writer) = obj.as_ref() else {
                return Err(Error::Invalid);
            };
            host.reply(&writer.flush()?)
        }
        _ => Err(Error::Invalid),
    }
}

fn submit_group(
    host: &Host,
    id: u64,
    changes: Changes,
    timeout_ns: u64,
    distinguish: bool,
) -> Result<(), Error> {
    let obj = object(id)?;
    let Object::Group(writer) = obj.as_ref() else {
        return Err(Error::Invalid);
    };
    let Some(ticket) =
        writer.try_submit_wait(changes, std::time::Duration::from_nanos(timeout_ns))?
    else {
        if distinguish {
            return host.reply(&0u64);
        }
        return Err(Error::Limit);
    };
    store(host, Object::Ticket(Mutex::new(Some(ticket))))
}
