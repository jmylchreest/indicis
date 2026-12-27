//! Each logical name links to one bounded, synced pack. Existing reachability
//! and reader leases protect its inode through the final surviving name.
mod compact;
use super::{Error, File, FileStore, Read, Zeroizing, fs, io};
use crate::engine::durable::{directory, pack, ranges, valid_block};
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
    entries: Vec<(String, Zeroizing<Vec<u8>>)>,
    bytes: usize,
}
impl Batch {
    pub(super) fn get(&self, name: &str) -> Option<&Zeroizing<Vec<u8>>> {
        self.entries.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

impl FileStore {
    // Probe the actual volume before admitting edits. Network and removable
    // volumes can differ from the platform's usual hard-link support.
    pub(in crate::engine::durable) fn check_object_links(&self) -> Result<(), Error> {
        if !cfg!(any(unix, windows)) {
            return Err(Error::Unavailable);
        }
        let probe = tempfile::tempdir_in(&self.root).map_err(io)?;
        let original = probe.path().join("a");
        File::create(&original).map_err(io)?;
        fs::hard_link(original, probe.path().join("b")).map_err(io)?;
        probe.close().map_err(io)
    }

    pub(super) fn buffer_object(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        let batch = self.pending.as_ref().ok_or(Error::Invalid)?;
        if batch.get(name).is_some() {
            return Err(Error::AlreadyExists);
        }
        if batch.entries.len() == COUNT || batch.bytes + data.len() > MAX_BYTES {
            self.flush_objects()?;
            self.pending = Some(Box::default());
        }
        let batch = self.pending.as_mut().ok_or(Error::Invalid)?;
        batch
            .entries
            .push((name.to_owned(), Zeroizing::new(data.to_vec())));
        batch.bytes += data.len();
        Ok(())
    }

    pub(in crate::engine::durable) fn flush_objects(&mut self) -> Result<(), Error> {
        let Some(batch) = self.pending.take() else {
            return Ok(());
        };
        let Some((first, _)) = batch.entries.first() else {
            return Ok(());
        };
        let start = Instant::now();
        let mut writer = pack::Writer::new(&self.root, MAGIC)?;
        for (name, data) in &batch.entries {
            if !writer.append(name, data)? {
                return Err(Error::Invalid);
            }
        }
        let file = writer.finish(&|| false)?;
        let sync = Instant::now();
        file.as_file().sync_all().map_err(io)?;
        let elapsed = sync.elapsed();
        // An interruption can leave a subset of the links. Each member is
        // already durable and independently verified on retry.
        let path = self.path(first)?;
        file.persist_noclobber(&path).map_err(io)?;
        for (name, _) in &batch.entries[1..] {
            fs::hard_link(&path, self.path(name)?).map_err(io)?;
        }
        if let Some(m) = &self.monitor {
            m.installed(start, elapsed, batch.bytes, batch.entries.len() as u64);
        }
        Ok(())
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
        store.begin_objects();
        store.pending = Some(Box::default());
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
        assert_eq!(fs::read(store.path(&a)?).expect("pack"), vector);
        assert_eq!(store.size(&b)?, 4);
        let mut forged = vector.clone();
        forged[8] ^= 1;
        let forged_digest = Sha256::digest(&forged[8..11]);
        let entry = forged[15..175]
            .as_chunks_mut::<80>()
            .0
            .iter_mut()
            .find(|row| row[32] == 8)
            .expect("entry");
        entry[48..].copy_from_slice(&forged_digest);
        fs::write(store.path(&a)?, forged).expect("replace digest");
        assert!(store.get(&a).is_err());
        vector[8] ^= 1;
        fs::write(store.path(&b)?, &vector).expect("damage");
        assert!(store.get(&a).is_err());
        assert_eq!(store.get(&b)?.as_slice(), b"defg");
        store.remove(&a)?;
        assert_eq!(store.get(&b)?.as_slice(), b"defg");
        fs::write(store.path(&b)?, &vector[..30]).expect("truncate");
        assert!(store.get(&b).is_err());
        Ok(())
    }

    #[test]
    fn incomplete_links_reuse_only_installed_members() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = staging(dir.path())?;
        let a = object(b"first");
        let b = object(b"last");
        store.create(&a, b"first")?;
        store.create(&b, b"last")?;
        fs::create_dir(store.path(&b)?).expect("block second link");
        assert!(store.finish_objects(true).is_err());
        fs::remove_dir(store.path(&b)?).expect("unblock");
        drop(store);
        let mut retry = staging(dir.path())?;
        assert_eq!(retry.create(&a, b"first"), Err(Error::AlreadyExists));
        assert_eq!(retry.get(&a)?.as_slice(), b"first");
        retry.create(&b, b"last")?;
        retry.finish_objects(true)?;
        assert_eq!(retry.get(&b)?.as_slice(), b"last");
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
            assert_eq!(
                packed(&mut File::open(store.path(&name)?).expect("object"))?,
                len <= MAX_BYTES
            );
        }
        Ok(())
    }
}
