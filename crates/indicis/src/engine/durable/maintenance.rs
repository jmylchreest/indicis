//! Selective online maintenance under the existing exclusive file lease.
use super::{
    Arc, Cache, Changes, Database, Error, FileStore, Manifest, Resident, Storage, Zeroizing,
};
use serde::{Deserialize, Serialize};

/// Old data remains readable until the pin is dropped. Dropping it expires all clones.
pub struct Pinned {
    pub(super) view: Resident,
    pub(super) _access: Arc<()>,
    pub(super) _guard: Arc<()>,
    pub(super) _store: FileStore,
}
impl Pinned {
    /// Borrow this snapshot. Stop using and drop it when authorisation changes.
    #[must_use]
    pub const fn view(&self) -> &Resident {
        &self.view
    }
}

/// Cap both selected input bytes and staged object writes independently.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionBudget {
    /// Maximum whole buckets to rewrite.
    pub buckets: usize,
    /// Maximum bytes per direction.
    pub bytes: u64,
    /// Include already packed buckets.
    pub force: bool,
}

/// Whole bucket estimates and actual progress. Sizes exclude manifests.
#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceStats {
    /// Selected data generation.
    pub generation: u64,
    /// Selected buckets.
    pub buckets: usize,
    /// Total stored input bytes.
    pub input_bytes: u64,
    /// Estimated redundant page bytes.
    pub reclaimable_bytes: u64,
    /// Estimated temporary disk space at the current compression ratio.
    pub scratch_bytes: u64,
    /// Finished buckets.
    pub completed: usize,
    /// Newly created immutable data, excluding deduplicated objects.
    pub written_bytes: u64,
}

struct Stage {
    files: FileStore,
    left: u64,
}
impl Storage for Stage {
    fn compact_columns(&self) -> Result<bool, Error> {
        self.files.compact_columns()
    }
    fn block_row_limit(&self) -> Result<usize, Error> {
        self.files.block_row_limit()
    }
    fn list(&self) -> Result<Vec<String>, Error> {
        self.files.list()
    }
    fn get(&self, key: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.files.get(key)
    }
    fn create(&mut self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        // Already packed buckets usually produce exactly the same content ID.
        if let Ok(existing) = self.files.get(key) {
            return if existing.as_slice() == bytes {
                Ok(())
            } else {
                Err(Error::Invalid)
            };
        }
        let remaining = self
            .left
            .checked_sub(bytes.len() as u64)
            .ok_or(Error::Limit)?;
        self.files.create(key, bytes)?;
        self.left = remaining;
        Ok(())
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Err(Error::Invalid)
    }
}

/// Detached source generation. Keeps both the writer lease and source blocks pinned.
pub struct Compaction {
    db: Database<Stage>,
    slots: Vec<u64>,
    stats: MaintenanceStats,
}

/// Opaque replacement manifest tied to one owner and source generation.
pub struct PreparedCompaction {
    head: Manifest,
    owner: Arc<()>,
    stats: MaintenanceStats,
}

impl Database<FileStore> {
    /// A pin or detached job prevents reclamation while writes can still proceed.
    #[must_use]
    pub fn collection_blocked(&self) -> bool {
        Arc::strong_count(&self.owner) > 1
    }

    /// Rank fragmented buckets by estimated redundant bytes per input byte.
    /// # Errors
    /// Fails on missing blocks or inaccessible storage.
    pub fn plan_compaction(&self, budget: CompactionBudget) -> Result<Compaction, Error> {
        let mut candidates = Vec::new();
        let cap = self.store.block_row_limit()?;
        for (&slot, blocks) in &self.head.blocks {
            let rows = blocks.iter().map(|b| b.count).sum::<usize>();
            let packed = if rows >= 512 {
                1 + (rows - cap.min(64)).div_ceil(cap)
            } else {
                rows.div_ceil(cap)
            };
            let extra = blocks.len().saturating_sub(packed);
            if !budget.force && extra == 0 {
                continue;
            }
            let mut cost = 0_u64;
            for block in blocks {
                cost = cost
                    .checked_add(self.store.size(&block.name)?)
                    .ok_or(Error::Limit)?;
            }
            if cost == 0 {
                continue;
            }
            let score = extra * 10000 / blocks.len();
            candidates.push((std::cmp::Reverse(score), cost, slot));
        }
        candidates.sort_unstable();
        let mut stats = MaintenanceStats {
            generation: self.generation(),
            ..Default::default()
        };
        let mut slots = vec![];
        for (std::cmp::Reverse(score), cost, slot) in candidates {
            if slots.len() == budget.buckets {
                break;
            }
            if cost <= budget.bytes - stats.input_bytes {
                stats.input_bytes += cost;
                stats.reclaimable_bytes += cost.saturating_mul(score as u64) / 10000;
                slots.push(slot);
            }
        }
        stats.buckets = slots.len();
        stats.scratch_bytes = stats.input_bytes;
        let db = Database {
            store: Stage {
                files: self.store.share()?,
                left: budget.bytes,
            },
            head: self.head.clone(),
            owner: self.owner.clone(),
            options: self.options,
            cache: Cache::default(),
            write_keys: super::WriteKeys::default(),
            lease: Arc::new(()),
        };
        Ok(Compaction { db, slots, stats })
    }
}

impl Compaction {
    /// Preview the selected work without writing.
    #[must_use]
    pub const fn stats(&self) -> MaintenanceStats {
        self.stats
    }

    /// Rewrite immutable blocks without borrowing the live writer. Return true to stop.
    /// # Errors
    /// On cancellation, invalid data or an exhausted budget only unreachable blocks may remain.
    pub fn prepare(
        mut self,
        stop: impl Fn(MaintenanceStats) -> bool,
    ) -> Result<PreparedCompaction, Error> {
        let limit = self.db.store.left;
        if stop(self.stats) {
            return Err(Error::Cancelled);
        }
        if self.slots.is_empty() {
            return Err(Error::Limit);
        }
        for slot in self.slots {
            let blocks = self.db.rewrite(slot, Changes::default())?;
            self.db.head.blocks.insert(slot, blocks);
            if self
                .db
                .head
                .directory
                .get(&slot)
                .is_some_and(|entry| entry.codec != Some(self.db.compression()))
            {
                self.db.head.directory.remove(&slot);
            }
            // Compaction may reorder or merge blocks; invalidate bucket postings.
            self.db.head.postings.remove(&slot);
            self.stats.completed += 1;
            self.stats.written_bytes = limit - self.db.store.left;
            if stop(self.stats) {
                return Err(Error::Cancelled);
            }
        }
        self.db.head.compression = Some(self.db.compression());
        self.db.head.catalogue = None;
        Ok(PreparedCompaction {
            head: self.db.head,
            owner: self.db.owner,
            stats: self.stats,
        })
    }
}
impl PreparedCompaction {
    /// Actual rewrite totals.
    #[must_use]
    pub const fn stats(&self) -> MaintenanceStats {
        self.stats
    }
}
impl<S: Storage> Database<S> {
    /// Publish only if this job still describes the current generation.
    /// # Errors
    /// Rejects stale or unrelated jobs. Reopen after uncertain publication.
    pub fn publish_compaction(&mut self, prepared: PreparedCompaction) -> Result<u64, Error> {
        if !Arc::ptr_eq(&self.owner, &prepared.owner) {
            return Err(Error::Cancelled);
        }
        self.check(prepared.head.generation)?;
        self.advance(prepared.head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, Record, Weights};
    #[test]
    fn detached_compaction_keeps_the_file_layout() -> Result<(), Error> {
        check_file_layout(false)?;
        check_file_layout(true)
    }
    fn check_file_layout(ranges: bool) -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("directory");
        crate::configure_block_rows(dir.path(), 8)?;
        crate::configure_compact_columns(dir.path(), true)?;
        let rows = (0..)
            .map(|i| i.to_string())
            .filter(|id| super::super::bucket("n", id) == 0)
            .take(24)
            .map(|id| Record::new("n", id, "match"));
        let mut db = if ranges {
            let scratch = tempfile::tempdir().expect("scratch");
            crate::import_stream(
                dir.path(),
                Weights::default(),
                rows.map(Ok),
                scratch.path(),
                || false,
            )?;
            Database::open(FileStore::open(dir.path())?, Options::default())?
        } else {
            Database::import(
                FileStore::open(dir.path())?,
                Weights::default(),
                Options::default(),
                rows.collect(),
            )?
        };
        assert_eq!(db.head.blocks[&0].len(), 3);
        let mut budget = CompactionBudget {
            buckets: 1,
            bytes: 1 << 20,
            force: false,
        };
        assert_eq!(db.plan_compaction(budget)?.stats().buckets, 0);
        budget.force = true;
        let job = db.plan_compaction(budget)?.prepare(|_| false)?;
        assert_eq!(job.head.blocks[&0].len(), 3);
        assert_eq!(job.stats().written_bytes, 0);
        let generation = db.publish_compaction(job)?;
        db.compact(generation)?;
        assert_eq!(db.head.blocks[&0].len(), 3);
        assert_eq!(db.verify()?, 24);
        Ok(())
    }
    #[test]
    fn compact_only_fragmented_bucket() {
        let dir = tempfile::tempdir().expect("directory");
        let mut db = Database::import(
            FileStore::open(dir.path()).expect("open"),
            Weights::default(),
            Options::default(),
            (0..200)
                .map(|i| Record::new("n", i.to_string(), "text"))
                .collect(),
        )
        .expect("import");
        let (&slot, blocks) = db
            .head
            .blocks
            .iter()
            .find(|(_, blocks)| blocks[0].count >= 2)
            .expect("full bucket");
        let block = blocks[0].clone();
        let rows = db.load(&block).expect("read");
        let rows: Vec<_> = rows.iter().map(AsRef::as_ref).collect();
        let mut fragmented = db.head.clone();
        fragmented.blocks.insert(
            slot,
            vec![
                db.write_chunk(&rows[..1]).expect("first"),
                db.write_chunk(&rows[1..]).expect("second"),
            ],
        );
        db.advance(fragmented).expect("fragment");
        let budget = CompactionBudget {
            buckets: 32,
            bytes: 1 << 20,
            force: false,
        };
        let job = db.plan_compaction(budget).expect("plan");
        assert_eq!(job.stats().buckets, 1);
        assert!(job.stats().reclaimable_bytes > 0);
        let ready = job.prepare(|_| false).expect("stage");
        for (k, v) in &db.head.blocks {
            if *k != slot {
                assert_eq!(v[0].name, ready.head.blocks[k][0].name);
            }
        }
        db.publish_compaction(ready).expect("publish");
        assert_eq!(db.head.blocks[&slot].len(), 1);
        assert_eq!(db.verify().expect("verify"), 200);
    }
    struct Interrupt(FileStore, bool);
    impl Storage for Interrupt {
        fn list(&self) -> Result<Vec<String>, Error> {
            self.0.list()
        }
        fn get(&self, key: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
            self.0.get(key)
        }
        fn create(&mut self, key: &str, data: &[u8]) -> Result<(), Error> {
            if self.1 {
                self.0.create(key, data)?;
            }
            Err(Error::Unavailable)
        }
        fn remove(&mut self, key: &str) -> Result<(), Error> {
            self.0.remove(key)
        }
    }
    #[test]
    fn publication_failure_before_and_after_sync() {
        for published in [false, true] {
            let dir = tempfile::tempdir().expect("directory");
            let open = || FileStore::open(dir.path()).expect("lease");
            let mut db = Database::import(
                open(),
                Weights::default(),
                Options::default(),
                (0..200)
                    .map(|i| Record::new("n", i.to_string(), "text"))
                    .collect(),
            )
            .expect("import");
            let budget = CompactionBudget {
                buckets: 1,
                bytes: 1 << 20,
                force: true,
            };
            let prepare = |db: &Database<FileStore>| {
                db.plan_compaction(budget)
                    .expect("plan")
                    .prepare(|_| false)
                    .expect("stage")
            };
            let stale = prepare(&db);
            db.commit(1, Changes::default()).expect("write");
            assert!(matches!(
                db.publish_compaction(stale),
                Err(Error::Cancelled)
            ));
            let job = prepare(&db);
            let selected = job.stats();
            assert_eq!(selected.buckets, 1);
            assert!(
                job.head
                    .blocks
                    .iter()
                    .filter(|(key, blocks)| blocks[0].name == db.head.blocks[key][0].name)
                    .count()
                    + 1
                    >= db.head.blocks.len()
            );
            let mut broken = Database {
                store: Interrupt(db.store, published),
                owner: db.owner,
                head: db.head,
                cache: db.cache,
                write_keys: db.write_keys,
                options: db.options,
                lease: db.lease,
            };
            assert!(matches!(
                broken.publish_compaction(job),
                Err(Error::Unavailable)
            ));
            drop(broken);
            let mut restored = Database::open(open(), Options::default()).expect("recover");
            assert_eq!(restored.generation(), 2 + u64::from(published));
            assert_eq!(restored.verify().expect("valid"), 200);
        }
    }
}
