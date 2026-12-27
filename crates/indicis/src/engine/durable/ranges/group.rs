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
    /// Sum of JSON edit sizes before merging (1..=63 MiB).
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
#[derive(Default)]
struct Shared {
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
impl GroupWriter {
    /// Acquire the exclusive file writer lease at an existing generation.
    /// # Errors
    /// Rejects invalid bounds, overlays, stale generations and pending recovery.
    pub fn open(
        path: impl AsRef<Path>,
        expected: u64,
        options: GroupOptions,
    ) -> Result<Self, Error> {
        Self::start(path.as_ref(), expected, options, Verification::Full)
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
        Self::start(path.as_ref(), expected, options, Verification::Incremental)
    }

    fn start(
        path: &Path,
        expected: u64,
        options: GroupOptions,
        verification: Verification,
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
        let mut size = Size(0, self.options.bytes);
        serde_json::to_writer(&mut size, &changes).map_err(|e| {
            if e.is_io() {
                Error::Limit
            } else {
                Error::Invalid
            }
        })?;
        let mut q = self.shared.queue.lock().map_err(|_| Error::Unavailable)?;
        let full = |q: &Queue| {
            q.edits.len() >= self.options.requests || size.0 > self.options.bytes - q.bytes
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
        q.bytes += size.0;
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

struct Size(usize, usize);
impl std::io::Write for Size {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.len() > self.1 - self.0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0 += b.len();
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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
        super::write_log(
            store,
            super::log_base(&root),
            &changes,
            false,
            super::LOG,
            &|| false,
        )?;
        if let Some(m) = &store.monitor {
            m.logged(next, start);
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
}
