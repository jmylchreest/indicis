//! Two disjoint WAL slots. The next slot references the sealed descriptor
//! before the publisher has a root. A synced anchor records the handoff.
use super::super::{
    LOG, PENDING, WalBudget, apply_locked, log_base, publish_staged, replace_log, wal,
};
use super::{
    Error, FileStore, GroupOptions, Publication, Shared, Storage, Verification, generation, mpsc,
    thread,
};
use std::time::Duration;

pub(in super::super) const MAGIC: &[u8] = b"ICKPT001";
pub(in super::super) const ANCHOR_SIZE: u64 = 112;
const STAGED: &str = "checkpoint-root-v1";
pub(super) const fn slot(n: u64) -> &'static str {
    if n % 2 == 0 { wal::A } else { wal::B }
}

fn empty(store: &FileStore) -> Result<(), Error> {
    for name in [wal::A, wal::B, STAGED, PENDING] {
        if store.contains(name)? {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

struct Anchor {
    head: u64,
    binding: [u8; 32],
}
impl Anchor {
    fn encode(&self, root: &[u8]) -> Vec<u8> {
        let mut data = MAGIC.to_vec();
        data.extend(self.head.to_le_bytes());
        data.extend(log_base(root));
        data.extend(self.binding);
        data.extend(log_base(&data));
        data
    }
    fn read(store: &FileStore) -> Result<Self, Error> {
        let data = store.get(LOG)?;
        if data.len() as u64 != ANCHOR_SIZE
            || !data.starts_with(MAGIC)
            || log_base(&data[..80]) != data[80..]
        {
            return Err(Error::Invalid);
        }
        let head = u64::from_le_bytes(data[8..16].try_into().map_err(|_| Error::Invalid)?);
        if head == 0 || log_base(&store.get(&generation(head))?) != data[16..48] {
            return Err(Error::Expired);
        }
        Ok(Self {
            head,
            binding: data[48..80].try_into().map_err(|_| Error::Invalid)?,
        })
    }
    fn retire(&self, store: &mut FileStore) -> Result<(), Error> {
        let log = slot(self.head);
        if store.contains(log)? {
            let data = store.get(log)?;
            if log_base(&data) != self.binding {
                return Err(Error::Invalid);
            }
            wal::retire(store, log, &data)?;
        }
        store.remove(STAGED)
    }
    fn advance(
        &mut self,
        store: &mut FileStore,
        current: u64,
        verification: Verification,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let next = self.head.checked_add(1).ok_or(Error::Limit)?;
        let log = slot(next);
        let descriptor = store.get(log)?;
        // The descriptor stays immutable until the anchor is durable. Verify
        // the binding even on restart with an already staged root.
        let changes = wal::replay_from(store, log, &self.binding, &descriptor, cancel)?;
        if !store.contains(STAGED)? {
            if current != self.head {
                return Err(Error::Expired);
            }
            apply_locked(
                store.share()?,
                self.head,
                next,
                changes,
                Publication::Stage(STAGED),
                cancel,
                |_, _| Ok(()),
            )?;
        } else if super::super::super::parse_root(&store.get(STAGED)?)?.generation != next {
            return Err(Error::Expired);
        }
        let published = publish_staged(store, current, verification, cancel, STAGED, |_| Ok(()))?;
        if published != next {
            return Err(Error::Invalid);
        }
        self.head = next;
        self.binding = log_base(&descriptor);
        replace_log(
            store,
            LOG,
            &self.encode(&store.get(&generation(next))?),
            cancel,
        )?;
        self.retire(store)
    }
}

pub(in super::super) fn recover_async(
    mut store: FileStore,
    mut current: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    let mut anchor = Anchor::read(&store)?;
    if store.base.is_some()
        || store.contains(PENDING)?
        || !(current == anchor.head || anchor.head.checked_add(1) == Some(current))
    {
        return Err(Error::Expired);
    }
    if store.contains(STAGED)?
        && super::super::super::parse_root(&store.get(STAGED)?)?.generation == anchor.head
    {
        if current != anchor.head {
            return Err(Error::Expired);
        }
        publish_staged(
            &mut store,
            current,
            Verification::Full,
            cancel,
            STAGED,
            |_| Ok(()),
        )?;
        anchor.retire(&mut store)?;
    }
    for _ in 0..2 {
        if !store.contains(slot(anchor.head ^ 1))? {
            break;
        }
        anchor.advance(&mut store, current, Verification::Full, cancel)?;
        current = anchor.head;
    }
    if current != anchor.head {
        return Err(Error::Expired);
    }
    empty(&store)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    store.remove(LOG)?;
    Ok(current)
}

impl Shared {
    fn publish_jobs(
        &self,
        mut store: FileStore,
        mut anchor: Anchor,
        jobs: mpsc::Receiver<(u64, u64)>,
    ) -> Result<(), Error> {
        for (base, target) in jobs {
            if base != anchor.head {
                return Err(Error::Expired);
            }
            #[cfg(test)]
            let gate = self.pause.lock().expect("gate").take();
            #[cfg(test)]
            if let Some(gate) = gate {
                return Err(gate
                    .recv_timeout(Duration::from_secs(90))
                    .unwrap_or(Error::Unavailable));
            }
            anchor.advance(&mut store, base, self.verification, &|| false)?;
            self.published(anchor.head, target)?;
        }
        Ok(())
    }

    pub(super) fn background(
        &self,
        mut store: FileStore,
        options: GroupOptions,
        budget: WalBudget,
        interval: Duration,
    ) -> Result<(), Error> {
        empty(&store)?;
        let head = self
            .queue
            .lock()
            .map_err(|_| Error::Unavailable)?
            .generation;
        let root = store.get(&generation(head))?;
        let anchor = Anchor {
            head,
            binding: log_base(&root),
        };
        store.create(LOG, &anchor.encode(&root))?;
        drop(root);
        let publisher = store.share()?;
        thread::scope(|scope| {
            let (send, jobs) = mpsc::sync_channel(0);
            let worker = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.publish_jobs(publisher, anchor, jobs)
                    }))
                    .unwrap_or(Err(Error::Unavailable));
                    if let Err(e) = result {
                        self.queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .error = Some(e);
                        self.ready.notify_all();
                        self.space.notify_all();
                    }
                    result
                })
                .map_err(|_| Error::Unavailable)?;
            let result = self.accumulate(&mut store, options, budget, interval, Some(&send));
            drop(send);
            worker.join().map_err(|_| Error::Unavailable)??;
            result
        })?;
        empty(&store)?;
        store.remove(LOG)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Journal;
    use super::*;
    use crate::{
        Changes, Database, GroupPolicy, GroupWriter, Options, Record, Weights, import_stream,
        recover_ranges,
    };
    fn interrupted(mode: Journal) -> Result<tempfile::TempDir, Error> {
        let dir = tempfile::tempdir().expect("store");
        let scratch = tempfile::tempdir().expect("scratch");
        let path = dir.path();
        import_stream(
            path,
            Weights::default(),
            [Ok(Record::new("n", "0", "base"))],
            scratch.path(),
            || false,
        )?;
        let options = GroupOptions {
            requests: 1,
            bytes: 65536,
            delay: Duration::ZERO,
            policy: GroupPolicy::AsyncCheckpointed {
                batches: 2,
                bytes: 131_072,
                interval: Duration::from_secs(60),
            },
        };
        let writer = if mode == Journal::Adaptive {
            GroupWriter::open_adaptive(path, 1, options, true, crate::CheckpointLayout::default())?
        } else if mode == Journal::Inline {
            GroupWriter::open_inline(path, 1, options, true, crate::CheckpointLayout::default())?
        } else {
            GroupWriter::open_incremental(path, 1, options)?
        };
        let (tx, rx) = mpsc::channel();
        *writer.shared.pause.lock().expect("gate") = Some(rx);
        for (id, n) in [("1", 2), ("2", 2), ("1", 3), ("3", 3)] {
            let edit = Changes {
                records: vec![Record::new(
                    "n",
                    id,
                    if mode == Journal::Adaptive && n == 2 {
                        "x".repeat(40000)
                    } else {
                        "same".to_string()
                    },
                )],
                delete: vec![],
            };
            let t = writer.submit(edit)?;
            assert_eq!(t.0.recv_timeout(Duration::from_secs(30)), Ok(Ok(n)));
        }
        if mode == Journal::Adaptive {
            assert_eq!(writer.stats().journal_promotions, 1);
            assert_eq!(writer.stats().inline_groups, 3);
        }
        assert!(!path.join(STAGED).exists());
        assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
        let queued = writer.submit(Changes::default())?;
        assert!(
            writer
                .try_submit_wait(Changes::default(), Duration::ZERO)?
                .is_none()
        );
        assert!(matches!(
            writer.try_submit_wait(
                Changes {
                    records: vec![Record::new("n", "id", "x".repeat(70000))],
                    delete: vec![]
                },
                Duration::ZERO
            ),
            Err(Error::Limit)
        ));
        tx.send(Error::Cancelled).expect("release");
        assert_eq!(writer.flush(), Err(Error::Cancelled));
        assert_eq!(queued.wait(), Err(Error::Cancelled));
        assert!(matches!(
            writer.try_submit_wait(Changes::default(), Duration::ZERO),
            Err(Error::Cancelled)
        ));
        drop(writer);
        assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
        Ok(dir)
    }
    fn interrupt_after(store: &mut FileStore, step: u8) -> Result<(), Error> {
        if step == 0 {
            return Ok(());
        }
        let mut anchor = Anchor::read(store)?;
        let first = store.get(wal::A)?;
        let edits = wal::replay_from(store, wal::A, &anchor.binding, &first, &|| false)?;
        apply_locked(
            store.share()?,
            1,
            2,
            edits,
            Publication::Stage(STAGED),
            &|| false,
            |_, _| Ok(()),
        )?;
        if step >= 2 {
            store.create(&generation(2), &store.get(STAGED)?)?;
        }
        if step >= 3 {
            anchor.head = 2;
            anchor.binding = log_base(&first);
            replace_log(store, LOG, &anchor.encode(&store.get(STAGED)?), &|| false)?;
        }
        if step >= 4 {
            wal::unlink_segments(store, wal::A, &first)?;
            store.sync()?;
        }
        if step >= 5 {
            store.remove(wal::A)?;
        }
        if step >= 6 {
            store.remove(STAGED)?;
        }
        Ok(())
    }
    #[test]
    fn recover_two_slots_at_each_handoff() -> Result<(), Error> {
        for (mode, step) in [Journal::Inline, Journal::Segmented, Journal::Adaptive]
            .into_iter()
            .flat_map(|inline| (0..=6).map(move |step| (inline, step)))
        {
            let d = interrupted(mode)?;
            let path = d.path();
            interrupt_after(&mut FileStore::lock_for_recovery(path)?, step)?;
            assert_eq!(recover_ranges(path, || false), Ok(3), "step {step}");
            assert_eq!(recover_ranges(path, || false), Ok(3));
            let store = FileStore::open(path)?;
            empty(&store)?;
            let mut db = Database::open(store, Options::default())?;
            let mut ids = Vec::new();
            db.walk_records(
                3,
                || false,
                |r| {
                    if mode == Journal::Adaptive && r.id != "0" {
                        if r.id == "2" {
                            assert_eq!(r.text, "x".repeat(40000));
                        } else {
                            assert_eq!(r.text, "same");
                        }
                    }
                    ids.push(r.id.clone());
                    Ok(())
                },
            )?;
            ids.sort();
            assert_eq!(ids, ["0", "1", "2", "3"]);
        }
        Ok(())
    }
    #[test]
    fn lost_descriptor_unlink_order_preserves_next_slot() -> Result<(), Error> {
        let dir = interrupted(Journal::Segmented)?;
        let path = dir.path();
        let mut store = FileStore::lock_for_recovery(path)?;
        interrupt_after(&mut store, 3)?;
        // Model a crash before the shared barrier. Only the descriptor
        // deletion reached disk. Its staged root still fences the store.
        store.remove(wal::A)?;
        let orphans: Vec<_> = store
            .list()?
            .into_iter()
            .filter(|n| n.starts_with("wal-a-"))
            .collect();
        assert_eq!(orphans.len(), 2);
        drop(store);
        assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
        assert_eq!(recover_ranges(path, || false)?, 3);
        assert_eq!(recover_ranges(path, || false)?, 3);
        let mut db = Database::open(FileStore::open(path)?, Options::default())?;
        db.collect(3, 1, true)?;
        assert!(orphans.iter().all(|name| !path.join(name).exists()));
        drop(db);
        crate::verify_snapshot(path, 3, || false)?;
        Ok(())
    }

    #[test]
    fn corrupt_tail_stays_fenced() -> Result<(), Error> {
        let d = interrupted(Journal::Segmented)?;
        let p = d.path();
        let tail = p.join(wal::B);
        let original = std::fs::read(&tail).expect("tail");
        std::fs::write(&tail, b"broken").expect("damage");
        assert_eq!(recover_ranges(p, || false), Err(Error::Invalid));
        assert_eq!(FileStore::open_readonly(p)?.latest_generation()?, 2);
        assert!(matches!(FileStore::open(p), Err(Error::Cancelled)));
        std::fs::write(&tail, original).expect("restore");
        assert_eq!(recover_ranges(p, || false), Ok(3));
        Ok(())
    }
}
