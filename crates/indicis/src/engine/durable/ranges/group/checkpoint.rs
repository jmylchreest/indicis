//! A checkpoint keeps either immutable receipt segments or a single
//! atomically replaced journal bound to its predecessor.
use super::super::{LOG, WalBudget, log_base, recover_locked, wal};
use super::{Batch, Error, FileStore, GroupOptions, Journal, Receipt, Shared, Storage, generation};
use std::time::{Duration, Instant};

// Limit replacement size even when early groups are unrepresentative.
// Allow four samples before charging amplification against admitted bytes.
const INLINE_LIMIT: usize = 64 << 10;

#[derive(Default)]
struct Progress {
    batches: usize,
    bytes: u64,
    written: u64,
    live: usize,
    segmented: bool,
}

impl Progress {
    fn append(
        &mut self,
        store: &mut FileStore,
        log: &str,
        next: u64,
        digest: &[u8; 32],
        batch: &Batch,
        config: (Journal, WalBudget),
    ) -> Result<(), Error> {
        use super::super::{coalesce, decode_inline, write_log};
        let (mode, budget) = config;
        let adaptive_limit = self.live.saturating_add(batch.bytes) > INLINE_LIMIT
            || (self.batches >= 4 && self.written > 3 * self.bytes);
        if self.segmented
            || mode == Journal::Segmented
            || (mode == Journal::Adaptive && adaptive_limit)
        {
            let promote = mode == Journal::Adaptive && !self.segmented && self.batches != 0;
            let input = if promote {
                wal::Input::Promote(&batch.changes)
            } else {
                wal::Input::Append(&batch.changes)
            };
            let receipt = wal::append_locked(store, log, next, digest, input, budget, &|| false)?;
            if mode == Journal::Segmented {
                self.batches = receipt.batches;
                self.bytes = receipt.bytes;
                return Ok(());
            }
            if promote && let Some(m) = &store.monitor {
                m.transition();
            }
            self.segmented = true;
        } else {
            let start = Instant::now();
            let merged;
            let changes = if self.batches > 0 {
                let old = decode_inline(&store.get(log)?, digest)?;
                merged = coalesce(old, &batch.changes);
                &merged
            } else {
                &batch.changes
            };
            self.live = write_log(store, *digest, changes, self.batches > 0, log, &|| false)?;
            self.written += self.live as u64;
            if let Some(m) = &store.monitor {
                m.logged(next, start, 1, self.live);
                m.inline();
            }
        }
        // Promotion collapses several groups into one physical segment.
        // Keep charging the original admissions for the checkpoint limits.
        self.bytes += batch.bytes as u64;
        self.batches += 1;
        Ok(())
    }
}

impl Shared {
    fn following(
        &self,
        mut options: GroupOptions,
        deadline: Instant,
    ) -> Result<Option<Batch>, Error> {
        let (waiting, _) = self
            .ready
            .wait_timeout_while(
                self.queue.lock().map_err(|_| Error::Unavailable)?,
                deadline.saturating_duration_since(Instant::now()),
                |s| {
                    s.error.is_none()
                        && s.edits.is_empty()
                        && !s.closing
                        && s.barrier <= s.published
                },
            )
            .map_err(|_| Error::Unavailable)?;
        if let Some(e) = waiting.error {
            return Err(e);
        }
        if waiting.closing
            || waiting.barrier > waiting.published
            || waiting.edits.is_empty()
            || Instant::now() >= deadline
        {
            return Ok(None);
        }
        drop(waiting);
        // No other consumer can remove the queued edits.
        options.delay = options
            .delay
            .min(deadline.saturating_duration_since(Instant::now()));
        self.take(options)
    }

    fn finish(&self, store: &FileStore, base: u64, target: u64) -> Receipt {
        let next = recover_locked(store.share()?, base, self.verification, &|| false)?;
        if base.checked_add(1) != Some(next) {
            return Err(Error::Invalid);
        }
        self.published(next, target)?;
        Ok(next)
    }

    pub(super) fn accumulate(
        &self,
        store: &mut FileStore,
        options: GroupOptions,
        budget: WalBudget,
        interval: Duration,
        jobs: Option<&std::sync::mpsc::SyncSender<(u64, u64)>>,
    ) -> Result<(), Error> {
        let mut base = self
            .queue
            .lock()
            .map_err(|_| Error::Unavailable)?
            .generation;
        let mut digest = log_base(&store.get(&generation(base))?);
        let mut next_batch = self.take(options)?;
        while let Some(mut batch) = next_batch.take() {
            let next = base.checked_add(1).ok_or(Error::Limit)?;
            let log = if jobs.is_some() {
                super::background::slot(next)
            } else {
                LOG
            };
            let mut deadline = None;
            let mut progress = Progress::default();
            let through = loop {
                let logged =
                    progress.append(store, log, next, &digest, &batch, (self.journal, budget));
                for reply in batch.replies {
                    let _ = reply.send(logged.map(|()| next));
                }
                logged?;
                drop(batch.changes);
                let target = batch.target;
                let end = *deadline.get_or_insert_with(|| Instant::now() + interval);
                if progress.batches == budget.batches || progress.bytes == budget.bytes {
                    break target;
                }
                let Some(following) = self.following(options, end)? else {
                    break target;
                };
                // Admission counts bytes before coalescing. Leave room for
                // the whole next group before handing it to the WAL.
                if Instant::now() >= end || following.bytes as u64 > budget.bytes - progress.bytes {
                    next_batch = Some(following);
                    break target;
                }
                batch = following;
            };
            if let Some(send) = jobs {
                digest = log_base(&store.get(log)?);
                // Rendezvous only after the previous slot has been retired.
                let start = Instant::now();
                send.send((base, through)).map_err(|_| Error::Unavailable)?;
                self.monitor.add(start, |s| &mut s.publisher_wait_ns);
                base = next;
            } else {
                base = self.finish(store, base, through)?;
                digest = log_base(&store.get(&generation(base))?);
            }
            if next_batch.is_none() {
                next_batch = self.take(options)?;
            }
        }
        Ok(())
    }
}
