//! Immutable object contract and single-process local writer lease.
use super::{Error, LIMIT};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

/// Exclusive storage lease. Names are flat ASCII object IDs. Implementations
/// must provide consistent listings and durable atomic create-if-absent.
pub trait Storage {
    /// Discard any retained objects before verification. Uncached stores need no action.
    fn clear_cache(&self) {}
    /// Stable content identifier. Confidential backends should key it.
    fn block_id(&self, bytes: &[u8]) -> String {
        super::object(bytes)
    }
    /// List immutable objects.
    /// # Errors
    /// Fail on incomplete listings.
    fn list(&self) -> Result<Vec<String>, Error>;
    /// Fetch a bounded immutable object.
    /// # Errors
    /// Fail on missing objects or I/O errors.
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error>;
    /// Create and sync an immutable object. Never overwrite an existing name.
    /// # Errors
    /// Fail on conflict or uncertain durability.
    /// Return `Error::AlreadyExists` only on an immutable name collision.
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error>;
    /// Remove a retired object.
    /// # Errors
    /// Fail on I/O errors.
    fn remove(&mut self, name: &str) -> Result<(), Error>;
}

/// File-backed exclusive lease on a trusted private directory.
pub struct FileStore {
    root: PathBuf,
    lease: File,
}

fn io<T>(_: T) -> Error {
    Error::Unavailable
}

impl FileStore {
    pub(super) fn share(&self) -> Result<Self, Error> {
        Ok(Self {
            root: self.root.clone(),
            lease: self.lease.try_clone().map_err(io)?,
        })
    }
    pub(super) fn size(&self, name: &str) -> Result<u64, Error> {
        let m = fs::symlink_metadata(self.path(name)?).map_err(io)?;
        if !m.is_file() {
            return Err(Error::Invalid);
        }
        Ok(m.len())
    }
    /// Acquire an exclusive lock. The caller must own the directory.
    /// # Errors
    /// Fails when a lease is held or the directory is unavailable.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, Error> {
        let root = root.as_ref().canonicalize().map_err(io)?;
        let lease = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".indicis-lock"))
            .map_err(io)?;
        lease.try_lock().map_err(|_| Error::Cancelled)?;
        Ok(Self { root, lease })
    }
    fn path(&self, name: &str) -> Result<PathBuf, Error> {
        if name.is_empty()
            || name.len() > 100
            || !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err(Error::Invalid);
        }
        Ok(self.root.join(name))
    }
    fn sync(&self) -> Result<(), Error> {
        #[cfg(unix)]
        File::open(&self.root)
            .and_then(|dir| dir.sync_all())
            .map_err(io)?;
        Ok(())
    }
}
impl Storage for FileStore {
    fn list(&self) -> Result<Vec<String>, Error> {
        fs::read_dir(&self.root)
            .map_err(io)?
            .map(|entry| entry.map_err(io)?.file_name().into_string().map_err(io))
            .collect()
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let path = self.path(name)?;
        if !fs::symlink_metadata(&path).map_err(io)?.is_file() {
            return Err(Error::Invalid);
        }
        let mut data = Zeroizing::new(Vec::new());
        File::open(path)
            .map_err(io)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)
            .map_err(io)?;
        if data.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        Ok(data)
    }
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        let path = self.path(name)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.root).map_err(io)?;
        file.write_all(bytes).map_err(io)?;
        file.as_file().sync_all().map_err(io)?;
        file.persist_noclobber(path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::AlreadyExists
            } else {
                io(e)
            }
        })?;
        self.sync()
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        fs::remove_file(self.path(name)?).map_err(io)?;
        self.sync()
    }
}
