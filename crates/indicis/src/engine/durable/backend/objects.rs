//! Immutable checkpoint packs and the portable object directory.
pub(super) mod catalog;
use crate::engine::durable::{Digest, Sha256};
use catalog::{Changes, Extent};
mod cluster;
mod compact;
use super::{Error, File, FileStore, Read, Zeroizing, fs, io};
use crate::engine::durable::{directory, pack, ranges, valid_block};
pub use cluster::cluster_keys;
pub use compact::*;
use std::time::Instant;

pub(super) const MAGIC: &[u8; 8] = b"IOBJ0001";
pub(super) const MAX_BYTES: usize = 256 << 10;
const COUNT: usize = 32;

pub(super) fn eligible(name: &str) -> bool {
    valid_block(name) || ranges::valid(name) || directory::valid_dir(name)
}

pub(super) fn packed(file: &mut File) -> Result<bool, Error> {
    let mut prefix = [0; 8];
    file.read_exact(&mut prefix).map_err(io)?;
    Ok(&prefix == MAGIC)
}

pub(super) fn member(file: File, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
    // A concurrent compactor may have swapped the path after the type check.
    let size = file.metadata().map_err(io)?.len();
    pack::Pack::member(file, size, COUNT as u64, MAX_BYTES as u64, name)
}

#[derive(Default)]
pub(super) struct Batch {
    changes: Changes,
    entries: Vec<(String, Zeroizing<Vec<u8>>)>,
    bytes: usize,
}
impl Batch {
    pub(super) fn get(&self, name: &str) -> Option<&Zeroizing<Vec<u8>>> {
        self.entries.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

impl FileStore {
    pub(super) fn buffer_object(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        let batch = self.pending.as_ref().ok_or(Error::Invalid)?;
        if batch.get(name).is_some() {
            return Err(Error::AlreadyExists);
        }
        if batch.entries.len() == COUNT || batch.bytes + data.len() > MAX_BYTES {
            self.seal()?;
        }
        let batch = self.pending.as_mut().ok_or(Error::Invalid)?;
        batch
            .entries
            .push((name.to_owned(), Zeroizing::new(data.to_vec())));
        batch.bytes += data.len();
        Ok(())
    }

    pub(in crate::engine::durable) fn flush_objects(&mut self) -> Result<bool, Error> {
        self.seal()?;
        if let Some(batch) = self.pending.take()
            && !batch.changes.is_empty()
        {
            catalog::apply(self, batch.changes)?;
            // The final catalog barrier also covers loose files and parallel workers.
            return Ok(true);
        }
        Ok(false)
    }
    fn seal(&mut self) -> Result<(), Error> {
        let Some(mut batch) = self.pending.take() else {
            return Ok(());
        };
        if !batch.entries.is_empty() {
            let rows: Vec<_> = batch
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.as_slice()))
                .collect();
            self.install_pack(&rows, &mut batch.changes, &|| false)?;
            batch.entries.clear();
            batch.bytes = 0;
        }
        if batch.changes.len() >= catalog::MAX {
            catalog::apply(self, std::mem::take(&mut batch.changes))?;
        }
        self.pending = Some(batch);
        Ok(())
    }
    fn install_pack(
        &self,
        rows: &[(String, &[u8])],
        changes: &mut Changes,
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, Error> {
        let start = Instant::now();
        let mut writer = pack::Writer::new(&self.root, MAGIC)?;
        for (name, data) in rows {
            if !writer.append(name, data)? {
                return Err(Error::Invalid);
            }
        }
        let file = writer.finish(cancel)?;
        let mut data = Zeroizing::new(vec![
            0;
            usize::try_from(
                file.as_file().metadata().map_err(io)?.len()
            )
            .map_err(io)?
        ]);
        pack::read(file.as_file(), 0, &mut data)?;
        let id = Sha256::digest(&data).into();
        let mut offset = 8;
        for (name, bytes) in rows {
            let len = u32::try_from(bytes.len()).map_err(io)?;
            changes.insert(
                catalog::key(name)?,
                Some(Extent {
                    id,
                    start: offset,
                    len,
                }),
            );
            offset += len;
        }
        let elapsed = self.sync_file(file.as_file(), "objects")?;
        let name = crate::digest_path("bundle-", &id, "");
        let path = self.root.join(&name);
        if let Err(e) = crate::install::new_file(file, &path) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(io(e));
            }
            let mut existing = Zeroizing::new(Vec::new());
            File::open(path)
                .map_err(io)?
                .take(data.len() as u64 + 1)
                .read_to_end(&mut existing)
                .map_err(io)?;
            if data != existing {
                return Err(Error::Invalid);
            }
        }
        if let Some(m) = &self.monitor {
            m.installed(start, elapsed, offset as usize - 8, rows.len() as u64);
        }
        #[cfg(test)]
        super::tests::interrupt("bundle");
        Ok(name)
    }
    pub(super) fn extent(&self, name: &str) -> Result<Option<Extent>, Error> {
        let Ok(key) = catalog::key(name) else {
            return Ok(None);
        };
        self.lookup_extent(&key)
    }
    fn lookup_extent(&self, key: &catalog::Key) -> Result<Option<Extent>, Error> {
        if let Some(batch) = &self.pending
            && let Some(e) = batch.changes.get(key)
        {
            return Ok(*e);
        }
        catalog::lookup(self, key)
    }
    pub(super) fn read_member(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let key = catalog::key(name)?;
        for _ in 0..3 {
            let e = self.lookup_extent(&key)?.ok_or(Error::Unavailable)?;
            match File::open(self.root.join(e.file())) {
                Ok(f) => return e.read(&f, &key),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                Err(err) => return Err(io(err)),
            }
        }
        Err(Error::Unavailable)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Storage;
    use crate::engine::durable::object;
    use sha2::{Digest, Sha256};

    fn staging(path: &std::path::Path) -> Result<FileStore, Error> {
        let mut store = FileStore::open(path)?;
        store.begin_packed();
        Ok(store)
    }

    #[test]
    fn framing_and_independent_members() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = staging(dir.path())?;
        let a = object(b"abc");
        let b = object(b"defg");
        store.create(&a, b"abc")?;
        store.create(&b, b"defg")?;
        assert_eq!(store.create(&a, b"abc"), Err(Error::AlreadyExists));
        assert_eq!(store.get(&b)?.as_slice(), b"defg");
        store.finish_objects(true)?;
        // Construct the byte vector independently of the pack writer.
        let mut vector = b"IOBJ0001abcdefg".to_vec();
        let mut entries = [
            (&a, 8u64, b"abc".as_slice()),
            (&b, 11u64, b"defg".as_slice()),
        ];
        entries.sort_by_key(|(name, _, _)| Sha256::digest(name.as_bytes()));
        for (name, start, data) in entries {
            vector.extend(Sha256::digest(name.as_bytes()));
            vector.extend(start.to_le_bytes());
            vector.extend((data.len() as u64).to_le_bytes());
            vector.extend(Sha256::digest(data));
        }
        vector.extend(15u64.to_le_bytes());
        vector.extend(b"IPACK001");
        let path = store.root.join(store.extent(&a)?.expect("extent").file());
        assert_eq!(fs::read(&path).expect("pack"), vector);
        assert_eq!(store.size(&b)?, 4);
        assert!(!store.path(&a)?.exists() && !store.path(&b)?.exists());
        let mut forged = vector.clone();
        forged[8] ^= 1;
        fs::write(&path, forged).expect("damage");
        assert!(store.get(&a).is_err());
        assert_eq!(store.get(&b)?.as_slice(), b"defg");
        store.remove(&a)?;
        assert!(store.get(&a).is_err());
        assert_eq!(store.get(&b)?.as_slice(), b"defg");
        fs::write(path, &vector[..9]).expect("truncate");
        assert!(store.get(&b).is_err());
        Ok(())
    }

    #[test]
    fn retirement_after_interrupted_migration() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = staging(dir.path())?;
        let name = object(b"first");
        store.create(&name, b"first")?;
        store.finish_objects(true)?;
        let bundle = dir
            .path()
            .join(store.extent(&name)?.expect("mapped").file());
        fs::write(store.path(&name)?, b"first").map_err(io)?;
        assert_eq!(store.list()?.iter().filter(|n| **n == name).count(), 1);
        store.remove(&name)?;
        assert!(!store.contains(&name)?);
        let mut reader = FileStore::open_readonly(dir.path())?;
        assert_eq!(reader.retire(&[], &[]), Err(Error::Unavailable));
        assert!(bundle.exists());
        store.retire(&[], &[])?;
        assert!(!bundle.exists());
        Ok(())
    }

    #[test]
    fn interrupted_directory_publication_reuses_durable_pack() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("temp");
        let mut store = staging(dir.path())?;
        let a = object(b"first");
        store.create(&a, b"first")?;
        store.seal()?;
        drop(store);
        let mut retry = staging(dir.path())?;
        assert!(!retry.contains(&a)?);
        retry.create(&a, b"first")?;
        retry.finish_objects(true)?;
        assert_eq!(retry.get(&a)?.as_slice(), b"first");
        assert_eq!(
            retry
                .list()?
                .iter()
                .filter(|n| n.starts_with("bundle-"))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn payload_limit_and_loose_fallback() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = staging(dir.path())?;
        for len in [MAX_BYTES, 1, MAX_BYTES + 1] {
            let data = vec![42; len];
            store.create(&object(&data), &data)?;
        }
        store.finish_objects(true)?;
        for len in [MAX_BYTES, 1, MAX_BYTES + 1] {
            let data = vec![42; len];
            let name = object(&data);
            assert_eq!(*store.get(&name)?, data);
            assert_eq!(store.size(&name)?, len as u64);
            assert_eq!(store.extent(&name)?.is_some(), len <= MAX_BYTES);
        }
        Ok(())
    }

    #[test]
    fn interrupted_spill_preserves_parent_and_removes_duplicate_mappings() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = FileStore::open(dir.path())?;
        let root = dir.path().join("locator-");
        let append = |store: &mut FileStore, range: std::ops::Range<u32>| -> Result<(), Error> {
            store.begin_packed();
            for n in range {
                let bytes = n.to_le_bytes();
                let name = object(&bytes);
                if !store.contains(&name)? {
                    store.create(&name, &bytes)?;
                }
            }
            store.finish_objects(true)
        };
        append(&mut store, 0..2100)?;
        append(&mut store, 2100..4100)?;
        let parent = fs::read(&root).map_err(io)?;
        append(&mut store, 4100..4300)?;
        // Recreate a crash after child publication but before parent replacement.
        fs::write(root, parent).map_err(io)?;
        drop(store);
        let mut store = FileStore::open(dir.path())?;
        append(&mut store, 4100..4300)?;
        let mut retired = Vec::new();
        for n in 0..4300u32 {
            let bytes = n.to_le_bytes();
            let name = object(&bytes);
            assert_eq!(store.get(&name)?.as_slice(), bytes);
            if (2100..4100).contains(&n) {
                retired.push(name);
            }
        }
        store.retire(&[], &retired)?;
        for name in retired {
            assert!(!store.contains(&name)?);
        }
        assert_eq!(
            store
                .list()?
                .iter()
                .filter(|n| n.starts_with("block-"))
                .count(),
            2300
        );
        Ok(())
    }

    #[test]
    fn split_reopen_and_collect_without_link_identity() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = staging(dir.path())?;
        for n in 0..2100u32 {
            let bytes = n.to_le_bytes();
            store.create(&object(&bytes), &bytes)?;
        }
        store.finish_objects(true)?;
        drop(store);
        let mut store = FileStore::open(dir.path())?;
        assert!(
            fs::read(dir.path().join("locator-"))
                .map_err(io)?
                .starts_with(b"IFAN0002")
        );
        let mut retired = Vec::new();
        for n in 0..2100u32 {
            let bytes = n.to_le_bytes();
            let name = object(&bytes);
            assert_eq!(store.get(&name)?.as_slice(), bytes);
            if n < 2048 {
                retired.push(name);
            }
        }
        store.retire(&[], &retired)?;
        assert_eq!(
            store
                .list()?
                .iter()
                .filter(|n| n.starts_with("bundle-"))
                .count(),
            2
        );
        assert!(store.get(&retired[0]).is_err());
        assert_eq!(
            store.get(&object(&2099u32.to_le_bytes()))?.as_slice(),
            2099u32.to_le_bytes()
        );
        fs::write(dir.path().join("locator-0"), b"truncated").map_err(io)?;
        assert!(store.list().is_err());
        assert!(catalog::sweep(&store).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod churn;
