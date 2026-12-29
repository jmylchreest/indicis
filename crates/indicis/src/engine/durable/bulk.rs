//! Explicit ingestion batches. Dropping a writer discards buffered edits.
use super::{Changes, Database, Error, Key, Record, Storage};
use std::collections::{BTreeMap, BTreeSet};

/// Bounds on pending operations and their summed encoded payload sizes.
#[derive(Clone, Copy)]
pub struct BulkOptions {
    /// Maximum operations per commit.
    pub records: usize,
    /// Maximum summed item bytes, including a separator per operation.
    pub bytes: usize,
}
impl Default for BulkOptions {
    fn default() -> Self {
        Self {
            records: 50_000,
            bytes: 16 << 20,
        }
    }
}

/// Each flush is independently atomic. Call flush before dropping the writer.
/// After a publication error reopen the database and reconcile the generation.
#[must_use]
pub struct BulkWriter<'a, S: Storage> {
    db: &'a mut Database<S>,
    options: BulkOptions,
    pending: Changes,
    deleted: BTreeMap<String, BTreeSet<String>>,
    bytes: usize,
    failed: Option<Error>,
}

impl<S: Storage> Database<S> {
    /// Buffer ordered edits against this generation. Use `publish_directory` once
    /// before ingestion to keep subsequent roots paged.
    /// # Errors
    /// Rejects zero limits.
    pub fn bulk_writer(&mut self, options: BulkOptions) -> Result<BulkWriter<'_, S>, Error> {
        if options.records == 0 || options.bytes == 0 {
            return Err(Error::Invalid);
        }
        Ok(BulkWriter {
            db: self,
            options,
            pending: Changes::default(),
            deleted: BTreeMap::new(),
            bytes: 0,
            failed: None,
        })
    }
}
impl<S: Storage> BulkWriter<'_, S> {
    /// Last confirmed generation, excluding buffered edits.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.db.generation()
    }
    fn reserve(&mut self, size: usize, conflict: bool) -> Result<(), Error> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        if size > self.options.bytes {
            return Err(Error::Limit);
        }
        // Changes processes deletes last. Split only for a later upsert of the same key.
        if conflict || size > self.options.bytes - self.bytes {
            self.flush()?;
        }
        self.bytes += size;
        Ok(())
    }
    fn check_limit(&mut self) -> Result<(), Error> {
        if self.pending.records.len() + self.pending.delete.len() >= self.options.records
            || self.bytes == self.options.bytes
        {
            self.flush()?;
        }
        Ok(())
    }
    /// Buffer a complete replacement, flushing when a limit is reached.
    /// # Errors
    /// Rejects oversized items and propagates commit failures.
    pub fn upsert(&mut self, record: Record) -> Result<(), Error> {
        if !record.blobs.is_empty() {
            record.validate_arrays()?;
        }
        self.reserve(
            record
                .frame_size(self.options.bytes)?
                .checked_add(1)
                .ok_or(Error::Limit)?,
            self.deleted
                .get(&record.namespace)
                .is_some_and(|ids| ids.contains(&record.id)),
        )?;
        self.pending.records.push(record);
        self.check_limit()
    }
    /// Remove a key in stream order.
    /// # Errors
    /// Rejects oversized items and propagates commit failures.
    pub fn delete(&mut self, key: Key) -> Result<(), Error> {
        self.reserve(
            serde_json::to_vec(&key).map_err(|_| Error::Invalid)?.len() + 1,
            false,
        )?;
        self.deleted
            .entry(key.namespace.clone())
            .or_default()
            .insert(key.id.clone());
        self.pending.delete.push(key);
        self.check_limit()
    }
    /// Publish remaining edits. Empty flushes leave the generation unchanged.
    /// # Errors
    /// Returns the first publication error on this and subsequent calls.
    pub fn flush(&mut self) -> Result<u64, Error> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        if self.bytes == 0 {
            return Ok(self.generation());
        }
        self.bytes = 0;
        self.deleted.clear();
        let result = self
            .db
            .commit(self.generation(), std::mem::take(&mut self.pending));
        self.failed = result.err();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileStore, Options, Weights};
    #[test]
    fn ordered_edits_and_explicit_flush() {
        let dir = tempfile::tempdir().expect("test fixture");
        let mut db = Database::create(
            FileStore::open(dir.path()).expect("test fixture"),
            Weights::default(),
            Options::default(),
        )
        .expect("test fixture");
        {
            let mut w = db
                .bulk_writer(BulkOptions {
                    records: 3,
                    bytes: 1024,
                })
                .expect("test fixture");
            w.upsert(Record::new("a", "1", "old"))
                .expect("test fixture");
            w.delete(Key {
                namespace: "a".into(),
                id: "1".into(),
            })
            .expect("test fixture");
            assert_eq!(w.generation(), 1);
            w.upsert(Record::new("a", "1", "new"))
                .expect("test fixture");
            assert_eq!(w.generation(), 2);
            assert_eq!(w.flush(), Ok(3));
            assert_eq!(w.flush(), Ok(3));
            for _ in 0..3 {
                w.upsert(Record::new("a", "2", "item"))
                    .expect("test fixture");
            }
            assert_eq!(w.generation(), 4);
            w.upsert(Record::new("a", "3", "discard"))
                .expect("test fixture");
        }
        assert_eq!(db.verify(), Ok(2));
        let mut w = db
            .bulk_writer(BulkOptions {
                records: 3,
                bytes: 1,
            })
            .expect("test fixture");
        assert_eq!(w.upsert(Record::new("a", "4", "large")), Err(Error::Limit));
    }

    #[test]
    fn disjoint_deletes_share_a_batch_until_conflict_or_limit() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut db = Database::create(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
        )?;
        let key = || Key {
            namespace: "a".into(),
            id: "x".into(),
        };
        let row = Record::new("b", "x", "kept");
        {
            let mut w = db.bulk_writer(BulkOptions::default())?;
            for i in 0..1000 {
                w.delete(Key {
                    namespace: "a".into(),
                    id: i.to_string(),
                })?;
                w.upsert(Record::new("b", i.to_string(), "kept"))?;
            }
            assert_eq!(w.flush()?, 2);
            w.delete(key())?;
            w.delete(key())?;
            w.upsert(row.clone())?;
            assert_eq!(w.generation(), 2);
            w.upsert(Record::new("a", "x", "kept"))?;
            assert_eq!(w.generation(), 3);
            assert_eq!(w.flush()?, 4);
        }
        assert_eq!(db.verify()?, 1002);
        let bytes = serde_json::to_vec(&key()).expect("key").len()
            + serde_json::to_vec(&row).expect("row").len()
            + 2;
        {
            let mut w = db.bulk_writer(BulkOptions {
                bytes,
                ..BulkOptions::default()
            })?;
            w.delete(key())?;
            w.upsert(row)?;
            assert_eq!(w.generation(), 5);
            assert!(w.deleted.is_empty());
        }
        assert_eq!(db.verify()?, 1001);
        Ok(())
    }

    #[test]
    fn bulk_admission_counts_raw_blob_bytes() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut db = Database::create(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
        )?;
        let mut row = Record::new("ns", "id", "item");
        row.blobs.insert("data".into(), vec![255; 8192]);
        let bytes = row.encode_frame()?.len() + 1;
        assert!(bytes < 8500);
        let mut w = db.bulk_writer(BulkOptions { records: 2, bytes })?;
        w.upsert(row.clone())?;
        assert_eq!(w.generation(), 2);
        row.blobs.get_mut("data").expect("field").push(1);
        assert_eq!(w.upsert(row), Err(Error::Limit));
        Ok(())
    }
}
