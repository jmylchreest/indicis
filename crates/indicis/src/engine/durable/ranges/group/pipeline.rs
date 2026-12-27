//! LOG fences older writers. Each slot is bound to the exact synced root of
//! its predecessor. Only the publisher retires a slot, after durable visibility.
use super::super::{LOG, PENDING, Verification, log_base, recover_one, write_log};
use super::{Error, FileStore, GroupOptions, Shared, Storage, generation, mpsc, thread};

pub(in super::super) const FENCE: &[u8] = b"IGROUP01";
const STAGED: &str = "group-root-v1";
const EVEN: &str = "group-even-v1";
const ODD: &str = "group-odd-v1";

const fn slot(next: u64) -> &'static str {
    if next % 2 == 0 { EVEN } else { ODD }
}

fn empty(store: &FileStore) -> Result<(), Error> {
    for name in [STAGED, EVEN, ODD, PENDING] {
        if store.contains(name)? {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

pub(in super::super) fn recover_pipeline(
    mut store: FileStore,
    mut current: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<u64, Error> {
    if current == 0 || store.contains(PENDING)? || store.base.is_some() {
        return Err(Error::Invalid);
    }
    // A crash after publishing the root can leave its slot, just its marker,
    // or neither. Finish that cleanup before interpreting the other slot.
    if store.contains(STAGED)? {
        let n = super::super::super::parse_root(&store.get(STAGED)?)?.generation;
        current = recover_one(
            store.share()?,
            current,
            Verification::Full,
            cancel,
            slot(n),
            STAGED,
            |_| Ok(()),
        )?;
    }
    if let Some(next) = current.checked_add(1)
        && store.contains(slot(next))?
    {
        current = recover_one(
            store.share()?,
            current,
            Verification::Full,
            cancel,
            slot(next),
            STAGED,
            |_| Ok(()),
        )?;
    }
    empty(&store)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    store.remove(LOG)?;
    Ok(current)
}

impl Shared {
    fn checkpoint(
        &self,
        checkpoint: &FileStore,
        work: mpsc::Receiver<(u64, u64)>,
        staged: &mpsc::Sender<[u8; 32]>,
    ) -> Result<(), Error> {
        for (base, target) in work {
            let next = base.checked_add(1).ok_or(Error::Limit)?;
            let published = recover_one(
                checkpoint.share()?,
                base,
                self.verification,
                &|| false,
                slot(next),
                STAGED,
                |bytes| {
                    staged
                        .send(log_base(bytes))
                        .map_err(|_| Error::Unavailable)?;
                    #[cfg(test)]
                    let gate = self.pause.lock().expect("lock").take();
                    #[cfg(test)]
                    if let Some(pause) = gate {
                        return Err(pause
                            .recv_timeout(std::time::Duration::from_secs(120))
                            .unwrap_or(Error::Unavailable));
                    }
                    Ok(())
                },
            )?;
            if published != next {
                return Err(Error::Invalid);
            }
            self.published(next, target)?;
        }
        Ok(())
    }

    pub(super) fn pipeline(
        &self,
        mut store: FileStore,
        options: GroupOptions,
    ) -> Result<(), Error> {
        empty(&store)?;
        let mut current = self
            .queue
            .lock()
            .map_err(|_| Error::Unavailable)?
            .generation;
        let mut digest = log_base(&store.get(&generation(current))?);
        store.create(LOG, FENCE)?;
        let checkpoint = store.share()?;
        thread::scope(|scope| {
            let (jobs, work) = mpsc::channel::<(u64, u64)>();
            let (staged, roots) = mpsc::channel();
            let worker = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.checkpoint(&checkpoint, work, &staged)
                    }))
                    .unwrap_or(Err(Error::Unavailable));
                    if let Err(e) = result {
                        // Wake an idle producer as well as callers waiting on flush.
                        self.queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .error = Some(e);
                        self.ready.notify_all();
                    }
                    result
                })
                .map_err(|_| Error::Unavailable)?;
            let result = (|| {
                while let Some(batch) = self.take(options)? {
                    let next = current.checked_add(1).ok_or(Error::Limit)?;
                    let start = std::time::Instant::now();
                    let logged = write_log(
                        &mut store,
                        digest,
                        &batch.changes,
                        false,
                        slot(next),
                        &|| false,
                    );
                    if let Ok(bytes) = logged {
                        self.monitor.logged(next, start, 1, bytes);
                    }
                    for reply in batch.replies {
                        let _ = reply.send(logged.map(|_| next));
                    }
                    logged?;
                    drop(batch.changes);
                    jobs.send((current, batch.target))
                        .map_err(|_| Error::Unavailable)?;
                    current = next;
                    // Waiting for staging bounds the queue to two synced groups.
                    // Verification and publication are still in progress.
                    digest = roots.recv().map_err(|_| Error::Unavailable)?;
                }
                Ok(())
            })();
            drop(jobs);
            worker.join().map_err(|_| Error::Unavailable)??;
            result
        })?;
        empty(&store)?;
        store.remove(LOG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Changes, Database, GroupPolicy, GroupWriter, Options, Record, Weights, import_stream,
        recover_ranges,
    };
    use std::time::Duration;

    #[test]
    fn acknowledge_during_verification() -> Result<(), Error> {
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
        let w = GroupWriter::open(
            path,
            1,
            GroupOptions {
                policy: GroupPolicy::Pipelined,
                requests: 1,
                bytes: 4096,
                delay: Duration::ZERO,
            },
        )?;
        let (pause, rx) = mpsc::channel();
        *w.shared.pause.lock().expect("gate") = Some(rx);
        for n in 2..=3 {
            let ticket = w.submit(Changes {
                records: vec![Record::new("n", n.to_string(), "durable")],
                delete: vec![],
            })?;
            assert_eq!(ticket.0.recv_timeout(Duration::from_secs(90)), Ok(Ok(n)));
        }
        assert_eq!(FileStore::open_readonly(path)?.latest_generation()?, 1);
        let queued = w.submit(Changes::default())?;
        assert!(matches!(
            w.submit_wait(Changes::default(), Duration::from_millis(10)),
            Err(Error::Limit)
        ));
        pause.send(Error::Cancelled).expect("release");
        assert_eq!(w.flush(), Err(Error::Cancelled));
        assert_eq!(queued.wait(), Err(Error::Cancelled));
        drop(w);
        assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
        // Recreate each interruption point after the first root becomes visible.
        for step in 0..=3 {
            let copy = tempfile::tempdir().expect("copy");
            for entry in std::fs::read_dir(path).expect("files") {
                let entry = entry.expect("entry");
                if entry.path().is_file() {
                    std::fs::copy(entry.path(), copy.path().join(entry.file_name()))
                        .expect("copy file");
                }
            }
            let p = copy.path();
            if step >= 1 {
                std::fs::copy(p.join(STAGED), p.join(generation(2))).expect("publish");
            }
            if step >= 2 {
                std::fs::remove_file(p.join(EVEN)).expect("retire");
            }
            if step >= 3 {
                std::fs::remove_file(p.join(STAGED)).expect("clear");
            }
            assert_eq!(recover_ranges(p, || false), Ok(3));
            assert_eq!(recover_ranges(p, || false), Ok(3));
            let mut db = Database::open(FileStore::open(p)?, Options::default())?;
            let mut ids = Vec::new();
            db.walk_records(
                3,
                || false,
                |row| {
                    ids.push(row.id.clone());
                    Ok(())
                },
            )?;
            ids.sort();
            assert_eq!(ids, ["0", "2", "3"]);
        }
        let tail = path.join(ODD);
        let data = std::fs::read(&tail).expect("tail");
        std::fs::write(&tail, b"broken").expect("damage");
        assert_eq!(recover_ranges(path, || false), Err(Error::Invalid));
        assert!(matches!(FileStore::open(path), Err(Error::Cancelled)));
        std::fs::write(&tail, data).expect("restore");
        assert_eq!(recover_ranges(path, || false), Ok(3));
        Ok(())
    }
}
