//! One exclusive lease, a bounded waiting queue and one publishing batch.
use super::{
    Arc, Changes, Error, FileStore, Map, Path, Publication, Storage, Verification, binary,
    generation,
};
use std::{
    sync::{Condvar, Mutex, mpsc},
    thread,
    time::Duration,
};

mod metrics;
pub use metrics::GroupStats;
pub(in super::super) use metrics::Monitor;
mod background;
pub(super) use background::{ANCHOR_SIZE, MAGIC, recover_async};
mod checkpoint;
mod pipeline;
pub(super) use pipeline::{FENCE, recover_pipeline};

/// When a group ticket completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupPolicy {
    /// After the generation has been durably published.
    Published,
    /// After syncing the recoverable edit log. Publication follows on the worker.
    Journalled,
    /// Sync one further group while the staged predecessor verifies and publishes.
    Pipelined,
    /// Sync each group separately, publishing several groups together.
    /// Each receipt names the same generation until checkpoint publication.
    Checkpointed {
        /// Maximum durable groups per generation (1..=65536).
        batches: usize,
        /// Replay payload limit, at least the group byte budget and at most 63 MiB.
        bytes: usize,
        /// Maximum accumulation time from the first sync, up to 60 seconds.
        interval: Duration,
    },
    /// Accumulate one further checkpoint while the publisher constructs its predecessor.
    AsyncCheckpointed {
        /// Maximum durable groups per generation (1..=65536).
        batches: usize,
        /// Replay payload limit, at least the group byte budget and at most 63 MiB.
        bytes: usize,
        /// Maximum accumulation time from the first sync, up to 60 seconds.
        interval: Duration,
    },
}

/// Bounds for each of the waiting and active batches.
#[derive(Clone, Copy, Debug)]
pub struct GroupOptions {
    /// Maximum submissions per group (1..=65536).
    pub requests: usize,
    /// Sum of encoded edit sizes before merging (1..=63 MiB).
    pub bytes: usize,
    /// Maximum batching delay once the worker is free (up to 60 seconds).
    pub delay: Duration,
    /// Completion boundary.
    pub policy: GroupPolicy,
}

type Receipt = Result<u64, Error>;
type Reply = mpsc::Sender<Receipt>;
/// Admission alone is volatile. Dropping a ticket does not cancel the edits.
pub struct GroupTicket(mpsc::Receiver<Receipt>);
impl GroupTicket {
    /// Wait for the configured boundary and return the shared generation.
    /// # Errors
    /// On failure inspect the store and recover pending work before retrying.
    pub fn wait(self) -> Receipt {
        self.0.recv().unwrap_or(Err(Error::Unavailable))
    }
}

#[derive(Default)]
struct Queue {
    edits: Vec<(Changes, Reply)>,
    bytes: usize,
    enqueued: Option<std::time::Instant>,
    peak_queue_bytes: usize,
    peak_backlog: u64,
    accepted: u64,
    published: u64,
    generation: u64,
    closing: bool,
    force: bool,
    barrier: u64,
    error: Option<Error>,
}
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Journal {
    #[default]
    Segmented,
    Inline,
    Adaptive,
}

#[derive(Default)]
struct Shared {
    journal: Journal,
    monitor: Arc<Monitor>,
    verification: Verification,
    #[cfg(test)]
    pause: Mutex<Option<mpsc::Receiver<Error>>>,
    queue: Mutex<Queue>,
    ready: Condvar,
    space: Condvar,
}

/// Single v4 writer. Share across producers. Call flush before drop to observe
/// publication failures. Drop drains the queue and joins the worker.
pub struct GroupWriter {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
    weights: crate::Weights,
    options: GroupOptions,
}
/// Physical construction options for bounded checkpoint policies.
#[derive(Clone, Copy, Default)]
pub struct CheckpointLayout {
    /// Split independent top-level ranges between two workers.
    pub parallel: bool,
    /// Bundle small immutable objects in portable, indexed files.
    pub packed: bool,
}
impl GroupWriter {
    /// Acquire the exclusive file writer lease at an existing generation.
    /// # Errors
    /// Rejects invalid bounds, overlays, stale generations and pending recovery.
    pub fn open(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
    ) -> Result<Self, Error> {
        Self::start(
            path.as_ref(),
            expected,
            options,
            Verification::Full,
            CheckpointLayout::default(),
            Journal::Segmented,
        )
    }

    /// Verify the entire base under the lease, then verify changed paths and
    /// all objects referenced by changed leaves. Requires immutable files
    /// protected from external modification for the lifetime of the writer.
    /// Restart recovery still verifies full successors.
    /// # Errors
    /// Rejects non-journal policies, damaged bases and all errors of [`Self::open`].
    pub fn open_incremental(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
    ) -> Result<Self, Error> {
        if options.policy == GroupPolicy::Published {
            return Err(Error::Invalid);
        }
        Self::start(
            path.as_ref(),
            expected,
            options,
            Verification::Incremental,
            CheckpointLayout::default(),
            Journal::Segmented,
        )
    }

    /// Build up to two independent ranges concurrently under one lease.
    /// The incremental option has the same requirements as [`Self::open_incremental`].
    /// # Errors
    /// Rejects policies without checkpoint limits and all errors of [`Self::open`].
    pub fn open_parallel(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
        incremental: bool,
    ) -> Result<Self, Error> {
        Self::open_with_layout(
            path,
            expected,
            options,
            incremental,
            CheckpointLayout {
                parallel: true,
                packed: false,
            },
        )
    }

    /// Configure checkpoint construction. Packed stores require compatible
    /// readers. The incremental option
    /// has the same contract as [`Self::open_incremental`].
    /// # Errors
    /// Rejects non-checkpoint policies and all errors of [`Self::open`].
    pub fn open_with_layout(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
        incremental: bool,
        layout: CheckpointLayout,
    ) -> Result<Self, Error> {
        Self::checkpoint(
            path.as_ref(),
            expected,
            options,
            incremental,
            layout,
            Journal::Segmented,
        )
    }

    /// Atomically replace a single coalesced journal per checkpoint slot.
    /// Best for small groups. The same bounds and verification contract
    /// apply as for [`Self::open_with_layout`].
    /// # Errors
    /// Rejects non-checkpoint policies and all errors of [`Self::open`].
    pub fn open_inline(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
        incremental: bool,
        layout: CheckpointLayout,
    ) -> Result<Self, Error> {
        Self::checkpoint(
            path.as_ref(),
            expected,
            options,
            incremental,
            layout,
            Journal::Inline,
        )
    }

    /// Start small checkpoints inline and switch to segments as rewrite costs grow.
    /// Each new checkpoint selects independently. Verification and layout
    /// follow [`Self::open_with_layout`].
    /// # Errors
    /// Rejects non-checkpoint policies and all errors of [`Self::open`].
    pub fn open_adaptive(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
        incremental: bool,
        layout: CheckpointLayout,
    ) -> Result<Self, Error> {
        Self::checkpoint(
            path.as_ref(),
            expected,
            options,
            incremental,
            layout,
            Journal::Adaptive,
        )
    }

    fn checkpoint(
        path: &Path,
        expected: u64,
        options: GroupOptions,
        incremental: bool,
        layout: CheckpointLayout,
        journal: Journal,
    ) -> Result<Self, Error> {
        if !matches!(
            options.policy,
            GroupPolicy::Checkpointed { .. } | GroupPolicy::AsyncCheckpointed { .. }
        ) {
            return Err(Error::Invalid);
        }
        let verification = if incremental {
            Verification::Incremental
        } else {
            Verification::Full
        };
        Self::start(path, expected, options, verification, layout, journal)
    }

    fn start(
        path: &Path,
        expected: u64,
        options: GroupOptions,
        verification: Verification,
        layout: CheckpointLayout,
        journal: Journal,
    ) -> Result<Self, Error> {
        if expected == 0
            || !(1..=65536).contains(&options.requests)
            || !(1..=63 << 20).contains(&options.bytes)
            || options.delay > Duration::from_secs(60)
        {
            return Err(Error::Invalid);
        }
        if let GroupPolicy::Checkpointed {
            batches,
            bytes,
            interval,
        }
        | GroupPolicy::AsyncCheckpointed {
            batches,
            bytes,
            interval,
        } = options.policy
            && (!(1..=65536).contains(&batches)
                || !(options.bytes..=63 << 20).contains(&bytes)
                || interval.is_zero()
                || interval > Duration::from_secs(60))
        {
            return Err(Error::Invalid);
        }
        let mut store = FileStore::open(path)?;
        if super::latest(&store, &|| false)? != expected {
            return Err(Error::Expired);
        }
        let head = super::super::decode_root(&store.get(&generation(expected))?, expected)?;
        if head.version != 4 || store.base.is_some() {
            return Err(Error::Unavailable);
        }
        if verification == Verification::Incremental {
            super::super::snapshot::verify_pending(store.share()?, head.clone(), None, &|| false)?;
        }
        let shared = Arc::new(Shared {
            journal,
            monitor: Arc::new(Monitor::new(
                layout,
                verification == Verification::Incremental,
            )),
            verification,
            queue: Mutex::new(Queue {
                generation: expected,
                ..Queue::default()
            }),
            ..Shared::default()
        });
        store.monitor = Some(shared.monitor.clone());
        let state = shared.clone();
        let worker = thread::Builder::new()
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    state.run(store, options)
                }));
                if let Err(error) = result.unwrap_or(Err(Error::Unavailable)) {
                    let mut q = state
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    q.error = Some(error);
                    for (_, reply) in q.edits.drain(..) {
                        let _ = reply.send(Err(error));
                    }
                    drop(q);
                    state.ready.notify_all();
                    state.space.notify_all();
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            shared,
            worker: Some(worker),
            weights: head.weights,
            options,
        })
    }

    /// Queue edits in admission order. Last edit wins, deletes follow records.
    /// # Errors
    /// Rejects invalid edits, an exhausted waiting budget or a failed worker.
    pub fn submit(&self, changes: Changes) -> Result<GroupTicket, Error> {
        self.submit_wait(changes, Duration::ZERO)
    }

    /// Wait up to one minute for capacity after validation. Waiting callers
    /// retain their own edits until admitted. Ordering starts at admission.
    /// # Errors
    /// Returns [`Error::Limit`] on timeout or oversized input. Other failures
    /// match [`Self::submit`]. A timed out submission has not entered the queue.
    pub fn submit_wait(&self, changes: Changes, timeout: Duration) -> Result<GroupTicket, Error> {
        self.try_submit_wait(changes, timeout)?.ok_or(Error::Limit)
    }

    /// Return None only for temporary saturation. The edits have not been admitted.
    /// # Errors
    /// Oversized edits return [`Error::Limit`]. Never retry a failed ticket automatically.
    pub fn try_submit_wait(
        &self,
        changes: Changes,
        timeout: Duration,
    ) -> Result<Option<GroupTicket>, Error> {
        if timeout > Duration::from_secs(60) {
            return Err(Error::Invalid);
        }
        super::validate_edits(&self.weights, &changes, &|| false)?;
        let size = super::encoding::changes_size(&changes, self.options.bytes)?;
        let mut q = self.shared.queue.lock().map_err(|_| Error::Unavailable)?;
        let full = |q: &Queue| {
            q.edits.len() >= self.options.requests || size > self.options.bytes - q.bytes
        };
        if !timeout.is_zero() && full(&q) && q.error.is_none() {
            // A byte-limited group may never fill exactly. Seal it now.
            q.force = true;
            self.shared.ready.notify_all();
            q = self
                .shared
                .space
                .wait_timeout_while(q, timeout, |s| s.error.is_none() && full(s))
                .map_err(|_| Error::Unavailable)?
                .0;
        }
        if let Some(e) = q.error {
            return Err(e);
        }
        if full(&q) {
            return Ok(None);
        }
        q.accepted = q.accepted.checked_add(1).ok_or(Error::Limit)?;
        let (tx, rx) = mpsc::channel();
        q.bytes += size;
        q.peak_queue_bytes = q.peak_queue_bytes.max(q.bytes);
        q.peak_backlog = q.peak_backlog.max(q.accepted - q.published);
        q.enqueued.get_or_insert_with(std::time::Instant::now);
        q.edits.push((changes, tx));
        drop(q);
        self.shared.ready.notify_all();
        Ok(Some(GroupTicket(rx)))
    }

    /// Submit and wait for the configured acknowledgement.
    /// # Errors
    /// Propagates admission and commit failures.
    pub fn commit(&self, changes: Changes) -> Receipt {
        self.submit(changes)?.wait()
    }

    /// Force publication through all submissions accepted before this barrier.
    /// # Errors
    /// Reports worker failures including those after a journal acknowledgement.
    pub fn flush(&self) -> Receipt {
        let mut q = self.shared.queue.lock().map_err(|_| Error::Unavailable)?;
        let target = q.accepted;
        if q.published < target {
            q.barrier = target;
            q.force |= !q.edits.is_empty();
            self.shared.ready.notify_all();
        }
        while q.published < target && q.error.is_none() {
            q = self.shared.ready.wait(q).map_err(|_| Error::Unavailable)?;
        }
        q.error.map_or(Ok(q.generation), Err)
    }
}
impl Drop for GroupWriter {
    fn drop(&mut self) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closing = true;
        self.shared.ready.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Shared {
    fn run(&self, mut store: FileStore, options: GroupOptions) -> Result<(), Error> {
        if let GroupPolicy::Checkpointed {
            batches,
            bytes,
            interval,
        } = options.policy
        {
            return self.accumulate(
                &mut store,
                options,
                super::WalBudget {
                    batches,
                    bytes: bytes as u64,
                },
                interval,
                None,
            );
        }
        if let GroupPolicy::AsyncCheckpointed {
            batches,
            bytes,
            interval,
        } = options.policy
        {
            return self.background(
                store,
                options,
                super::WalBudget {
                    bytes: bytes as u64,
                    batches,
                },
                interval,
            );
        }
        if options.policy == GroupPolicy::Pipelined {
            return self.pipeline(store, options);
        }
        while let Some(Batch {
            target,
            changes,
            mut replies,
            ..
        }) = self.take(options)?
        {
            let current = self
                .queue
                .lock()
                .map_err(|_| Error::Unavailable)?
                .generation;
            let mut respond = |result: Receipt| {
                for reply in std::mem::take(&mut replies) {
                    let _ = reply.send(result);
                }
            };
            let result = publish(
                &mut store,
                current,
                changes,
                options.policy,
                self.verification,
                &mut respond,
            );
            respond(result);
            let next = result?;
            self.published(next, target)?;
        }
        Ok(())
    }
    fn published(&self, next: u64, target: u64) -> Result<(), Error> {
        let mut q = self.queue.lock().map_err(|_| Error::Unavailable)?;
        q.generation = next;
        q.published = target;
        drop(q);
        self.ready.notify_all();
        Ok(())
    }
    fn take(&self, options: GroupOptions) -> Result<Option<Batch>, Error> {
        let q = self.queue.lock().map_err(|_| Error::Unavailable)?;
        let (mut q, _) = self
            .ready
            .wait_timeout_while(
                self.ready
                    .wait_while(q, |s| s.edits.is_empty() && !s.closing && s.error.is_none())
                    .map_err(|_| Error::Unavailable)?,
                options.delay,
                |s| {
                    !s.closing
                        && s.error.is_none()
                        && !s.force
                        && s.edits.len() < options.requests
                        && s.bytes < options.bytes
                },
            )
            .map_err(|_| Error::Unavailable)?;
        if let Some(e) = q.error {
            return Err(e);
        }
        if q.edits.is_empty() {
            return Ok(None);
        }
        let target = q.accepted;
        if let Some(at) = q.enqueued.take() {
            self.monitor.add(at, |s| &mut s.queue_ns);
        }
        let group = std::mem::take(&mut q.edits);
        let bytes = std::mem::take(&mut q.bytes);
        q.force = false;
        drop(q);
        self.space.notify_all();
        let mut replies = Vec::with_capacity(group.len());
        let mut edits = Map::new();
        for (changes, reply) in group {
            replies.push(reply);
            for row in changes.records {
                edits.insert((row.namespace.clone(), row.id.clone()), Some(row));
            }
            for key in changes.delete {
                edits.insert((key.namespace, key.id), None);
            }
        }
        Ok(Some(Batch {
            target,
            bytes,
            changes: super::merge_map(edits),
            replies,
        }))
    }
}
struct Batch {
    bytes: usize,
    target: u64,
    changes: Changes,
    replies: Vec<Reply>,
}
fn publish(
    store: &mut FileStore,
    current: u64,
    changes: Changes,
    policy: GroupPolicy,
    verification: Verification,
    respond: &mut dyn FnMut(Receipt),
) -> Receipt {
    let next = current.checked_add(1).ok_or(Error::Limit)?;
    if policy == GroupPolicy::Journalled {
        let root = store.get(&generation(current))?;
        let start = std::time::Instant::now();
        let bytes = super::write_log(
            store,
            super::log_base(&root),
            &changes,
            false,
            super::LOG,
            &|| false,
        )?;
        if let Some(m) = &store.monitor {
            m.logged(next, start, 1, bytes);
        }
        respond(Ok(next));
        super::recover_locked(store.share()?, current, verification, &|| false)
    } else {
        super::apply_locked(
            store.share()?,
            current,
            next,
            changes,
            Publication::Commit(binary::ROWS),
            &|| false,
            |_, _| Ok(()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{paged_root, parse_root, snapshot::verify_pending};
    use super::super::{PENDING, expand_since, hash};
    use super::*;
    use crate::{Record, Weights, import_stream_with_leaf_rows, journal_ranges, recover_ranges};

    #[test]
    fn parallel_roots_match_serial_and_failed_half_recovers() -> Result<(), Error> {
        let keys: Vec<_> = (0..4u64)
            .map(|bits| {
                (0..10000)
                    .map(|i| i.to_string())
                    .find(|id| hash("n", id) & 31 == bits)
                    .expect("key")
            })
            .collect();
        let options = GroupOptions {
            requests: 1,
            bytes: 4096,
            delay: Duration::ZERO,
            policy: GroupPolicy::Checkpointed {
                batches: 1,
                bytes: 4096,
                interval: Duration::from_secs(1),
            },
        };
        let mut expected = None;
        for fail in [None, Some(0), Some(3), None] {
            let dir = tempfile::tempdir().expect("store");
            let scratch = tempfile::tempdir().expect("scratch");
            let p = dir.path();
            import_stream_with_leaf_rows(
                p,
                Weights::default(),
                keys.iter().map(|id| Ok(Record::new("n", id, "old"))),
                scratch.path(),
                16,
                || false,
            )?;
            let broken = if let Some(id) = fail {
                let store = FileStore::open_readonly(p)?;
                let root = paged_root(&store, 1)?;
                let name = &root.ranges[&id];
                let data = store.get(name)?;
                std::fs::write(p.join(name), b"bad").expect("damage");
                Some((name.clone(), data))
            } else {
                None
            };
            let writer = if expected.is_none() {
                GroupWriter::open(p, 1, options)?
            } else {
                GroupWriter::open_parallel(p, 1, options, fail.is_none())?
            };
            assert_eq!(
                writer.commit(Changes {
                    records: vec![Record::new("n", &keys[0], "changed")],
                    delete: vec![crate::Key {
                        namespace: "n".into(),
                        id: keys[3].clone()
                    }],
                })?,
                2
            );
            if let Some((name, data)) = broken {
                assert!(writer.flush().is_err());
                drop(writer);
                assert_eq!(FileStore::open_readonly(p)?.latest_generation()?, 1);
                std::fs::write(p.join(name), data.as_slice()).expect("restore");
                assert_eq!(recover_ranges(p, || false)?, 2);
            } else {
                assert_eq!(writer.flush()?, 2);
                let stats = writer.stats();
                assert!(stats.objects > 0 && stats.object_bytes > 0);
                assert!(stats.object_ns >= stats.object_sync_ns);
                drop(writer);
            }
            let root = FileStore::open_readonly(p)?.get(&generation(2))?;
            if let Some(reference) = &expected {
                assert_eq!(&root, reference);
            } else {
                expected = Some(root);
            }
        }
        Ok(())
    }

    #[test]
    fn only_skip_verified_siblings() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let scratch = tempfile::tempdir().expect("scratch");
        let p = dir.path();
        let key = |bits| {
            (0..10000)
                .map(|i| i.to_string())
                .find(|id| hash("n", id) & 63 == bits)
                .expect("key")
        };
        let a = key(0);
        let b = key(32);
        import_stream_with_leaf_rows(
            p,
            Weights::default(),
            [
                Ok(Record::new("n", &a, "one")),
                Ok(Record::new("n", &b, "two")),
            ],
            scratch.path(),
            1,
            || false,
        )?;
        let store = FileStore::open_readonly(p)?;
        let prior = paged_root(&store, 1)?;
        assert_eq!(prior.ranges.len(), 1);
        let options = GroupOptions {
            policy: GroupPolicy::Journalled,
            requests: 1,
            bytes: 4096,
            delay: Duration::ZERO,
        };
        let edits = || Changes {
            records: vec![Record::new("n", &a, "replacement")],
            delete: vec![],
        };
        let writer = GroupWriter::open_incremental(p, 1, options)?;
        assert_eq!(writer.commit(edits())?, 2);
        assert_eq!(writer.flush()?, 2);
        drop(writer);
        let root = paged_root(&store, 2)?;
        let all = expand_since(root.clone(), None, |name| store.get(name))?;
        let changed = expand_since(root.clone(), Some(&prior), |name| store.get(name))?;
        assert_eq!(all.directory.len(), 2);
        assert_eq!(changed.directory.len(), 1);
        let mut same = root.clone();
        same.generation += 1;
        assert!(
            expand_since(same, Some(&root), |_| Err(Error::Invalid))?
                .directory
                .is_empty()
        );
        let sibling = all
            .directory
            .iter()
            .find(|(id, _)| !changed.directory.contains_key(id))
            .expect("sibling")
            .1;
        let damage = |name: &str| {
            let bytes = store.get(name).expect("directory");
            std::fs::write(p.join(name), b"broken").expect("damage");
            bytes
        };
        let name = &changed.directory.values().next().expect("changed").name;
        let saved = damage(name);
        assert_eq!(
            verify_pending(store.share()?, root.clone(), Some(&prior), &|| false),
            Err(Error::Invalid)
        );
        std::fs::write(p.join(name), saved.as_slice()).expect("restore");
        let saved = damage(&sibling.name);
        assert!(matches!(
            GroupWriter::open_incremental(p, 2, options),
            Err(Error::Invalid)
        ));
        verify_pending(store.share()?, root, Some(&prior), &|| false)?;
        std::fs::write(p.join(&sibling.name), saved.as_slice()).expect("restore");
        journal_ranges(p, 2, edits(), || false)?;
        let staged = parse_root(&store.get(PENDING)?)?;
        assert_eq!(staged.generation, 3);
        let saved = damage(&sibling.name);
        assert_eq!(recover_ranges(p, || false), Err(Error::Invalid));
        assert_eq!(store.latest_generation()?, 2);
        std::fs::write(p.join(&sibling.name), saved.as_slice()).expect("restore");
        assert_eq!(recover_ranges(p, || false), Ok(3));
        Ok(())
    }

    #[test]
    fn asynchronous_admission_and_inline_promotion_preserve_bytes() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("scratch");
        let p = dir.path();
        import_stream_with_leaf_rows(
            p,
            Weights::default(),
            [Ok(Record::new("n", "1", "old"))],
            tmp.path(),
            16,
            || false,
        )?;
        let change = |id: &str, n: usize| {
            let mut row = Record::new("n", id, "value");
            row.blobs.insert("data".into(), vec![255; n]);
            Changes {
                records: vec![row],
                delete: vec![],
            }
        };
        let size = 40 << 10;
        let bytes = super::super::encoding::changes_size(&change("1", size), 41 << 10)?;
        let options = GroupOptions {
            requests: 1,
            bytes,
            delay: Duration::ZERO,
            policy: GroupPolicy::AsyncCheckpointed {
                batches: 2,
                bytes: bytes * 2,
                interval: Duration::from_secs(30),
            },
        };
        let writer = GroupWriter::open_adaptive(
            p,
            1,
            options,
            true,
            CheckpointLayout {
                packed: true,
                parallel: false,
            },
        )?;
        assert_eq!(writer.commit(change("1", size + 1)), Err(Error::Limit));
        for id in ["1", "2", "3", "4"] {
            writer.commit(change(id, size))?;
        }
        assert_eq!(writer.flush()?, 3);
        let stats = writer.stats();
        assert_eq!(stats.peak_queue_bytes, bytes);
        assert_eq!(stats.journal_promotions, 2);
        drop(writer);
        assert_eq!(recover_ranges(p, || false)?, 3);
        let mut db = crate::Database::open(FileStore::open(p)?, crate::Options::default())?;
        assert_eq!(
            db.walk_records(
                3,
                || false,
                |r| {
                    assert_eq!(r.blobs["data"], vec![255; size]);
                    Ok(())
                }
            )?,
            4
        );
        Ok(())
    }
}
