//! A checkpoint keeps either immutable receipt segments or a single
//! atomically replaced journal bound to its predecessor.
use super::super::{LOG, WalBudget, log_base, recover_locked, wal};
use super::{Batch, Error, FileStore, GroupOptions, Receipt, Shared, Storage, generation};
use std::time::{Duration, Instant};

impl Shared {
    fn inline_group(
        &self,
        store: &mut FileStore,
        log: &str,
        next: u64,
        digest: &[u8; 32],
        batch: &Batch,
        previous: Option<&super::super::WalReceipt>,
    ) -> Result<super::super::WalReceipt, Error> {
        use super::super::{WalReceipt, coalesce, decode_inline, write_log};
        let start = Instant::now();
        let merged;
        let (changes, bytes, batches) = if let Some(prior) = previous {
            let old = decode_inline(&store.get(log)?, digest)?;
            merged = coalesce(old, &batch.changes);
            (&merged, prior.bytes, prior.batches)
        } else {
            (&batch.changes, 0, 0)
        };
        let installed = write_log(store, *digest, changes, previous.is_some(), log, &|| false)?;
        self.monitor.logged(next, start, 1, installed);
        // Charge pre-merge admission bytes, even when a replacement cancels
        // earlier work. The ordinary checkpoint bounds still force progress.
        Ok(WalReceipt {
            generation: next,
            bytes: bytes + batch.bytes as u64,
            batches: batches + 1,
        })
    }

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
            let mut previous = None;
            let through = loop {
                let logged = if self.inline {
                    self.inline_group(store, log, next, &digest, &batch, previous.as_ref())
                } else {
                    wal::append_locked(store, log, next, &digest, &batch.changes, budget, &|| false)
                };
                for reply in batch.replies {
                    let _ = reply.send(logged.as_ref().map(|r| r.generation).map_err(|e| *e));
                }
                let receipt = logged?;
                drop(batch.changes);
                let target = batch.target;
                let end = *deadline.get_or_insert_with(|| Instant::now() + interval);
                if receipt.batches == budget.batches || receipt.bytes == budget.bytes {
                    break target;
                }
                let Some(following) = self.following(options, end)? else {
                    break target;
                };
                // Admission counts bytes before coalescing. Leave room for
                // the whole next group before handing it to the WAL.
                if Instant::now() >= end || following.bytes as u64 > budget.bytes - receipt.bytes {
                    next_batch = Some(following);
                    break target;
                }
                previous = Some(receipt);
                batch = following;
            };
            if let Some(send) = jobs {
                digest = log_base(&store.get(log)?);
                // Rendezvous only after the previous slot has been retired.
                send.send((base, through)).map_err(|_| Error::Unavailable)?;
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
