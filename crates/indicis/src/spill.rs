//! Opt-in, private, quota-bounded ephemeral scratch storage for disk offload and spill.
//!
//! Files written through [`OffloadPool`] are strictly disposable, created inside the
//! caller-supplied private directory (never `/tmp`), restricted to mode `0600` on Unix,
//! accounted against `max_bytes`, and removed automatically when their [`SpillHandle`] drops.
use crate::Error;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Opt-in configuration for private ephemeral disk offload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OffloadOptions {
    /// Existing caller-owned private directory. Never falls back to `/tmp`.
    pub dir: PathBuf,
    /// Hard ceiling on bytes stored in `dir` across all active handles. Zero disables offload.
    pub max_bytes: u64,
}

/// Shared quota tracker and scratch file factory for disposable offload/spill files.
pub struct OffloadPool {
    dir: PathBuf,
    max_bytes: u64,
    used: AtomicU64,
    next_id: AtomicU64,
    prefix: String,
}

impl std::fmt::Debug for OffloadPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffloadPool")
            .field("max_bytes", &self.max_bytes)
            .field("used", &self.used())
            .finish_non_exhaustive()
    }
}

/// RAII handle to a single private scratch file. Dropping removes the file and
/// releases its byte charge back to the owning [`OffloadPool`].
pub struct SpillHandle {
    pool: Arc<OffloadPool>,
    path: PathBuf,
    bytes: u64,
}

impl std::fmt::Debug for SpillHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpillHandle")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl Drop for SpillHandle {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        self.pool.release(self.bytes);
    }
}

impl SpillHandle {
    /// Charged byte size of this scratch file.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Read the full scratch file back into memory.
    ///
    /// # Errors
    /// Returns [`Error::Unavailable`] if the scratch file cannot be read.
    pub fn read(&self) -> Result<Vec<u8>, Error> {
        fs::read(&self.path).map_err(|_| Error::Unavailable)
    }

    /// Read the scratch file back into memory, rejecting cancelled callers.
    ///
    /// # Errors
    /// Returns [`Error::Cancelled`] if `cancel()` reports true, or
    /// [`Error::Unavailable`] if the scratch file cannot be read.
    pub fn read_until(&self, cancel: impl Fn() -> bool) -> Result<Vec<u8>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let data = self.read()?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(data)
    }
}

impl OffloadPool {
    /// Create a pool rooted in an existing caller-supplied directory.
    ///
    /// # Errors
    /// Returns [`Error::Invalid`] if `options.dir` does not exist or is not a directory.
    pub fn new(options: OffloadOptions) -> Result<Arc<Self>, Error> {
        static POOL_SEQ: AtomicU64 = AtomicU64::new(1);
        let meta = fs::metadata(&options.dir).map_err(|_| Error::Invalid)?;
        if !meta.is_dir() {
            return Err(Error::Invalid);
        }
        let seq = POOL_SEQ.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(Self {
            dir: options.dir,
            max_bytes: options.max_bytes,
            used: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            prefix: format!("indicis-spill-{}-{seq}-", std::process::id()),
        }))
    }

    /// Configured hard disk ceiling in bytes.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.max_bytes
    }

    /// Live bytes currently accounted across active [`SpillHandle`]s.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// Private root directory path.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn reserve(&self, bytes: u64) -> Result<(), Error> {
        if bytes > self.max_bytes {
            return Err(Error::Limit);
        }
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            let next = current.checked_add(bytes).ok_or(Error::Limit)?;
            if next > self.max_bytes {
                return Err(Error::Limit);
            }
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(actual) => current = actual,
            }
        }
    }

    fn release(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::AcqRel);
    }

    /// Persist `data` to a new private `0600` scratch file within the pool quota.
    /// Rolls back quota and deletes any partial file on error or cancellation.
    ///
    /// # Errors
    /// Returns [`Error::Limit`] when the quota would be exceeded, [`Error::Cancelled`]
    /// if `cancel()` fires, or [`Error::Unavailable`] on I/O failure.
    pub fn write_until(
        self: &Arc<Self>,
        data: &[u8],
        cancel: impl Fn() -> bool,
    ) -> Result<Arc<SpillHandle>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let bytes = u64::try_from(data.len()).map_err(|_| Error::Limit)?;
        self.reserve(bytes)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let path = self.dir.join(format!("{}{id}.bin", self.prefix));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let result = (|| {
            let mut file = opts.open(&path).map_err(|_| Error::Unavailable)?;
            file.write_all(data).map_err(|_| Error::Unavailable)?;
            if cancel() {
                return Err(Error::Cancelled);
            }
            Ok(())
        })();
        if let Err(err) = result {
            let _ = fs::remove_file(&path);
            self.release(bytes);
            return Err(err);
        }
        Ok(Arc::new(SpillHandle {
            pool: Arc::clone(self),
            path,
            bytes,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn quota_enforcement_and_raii_cleanup() {
        let dir = tempfile::tempdir().expect("dir");
        let pool = OffloadPool::new(OffloadOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 16,
        })
        .expect("pool");
        assert_eq!(pool.limit(), 16);
        assert_eq!(pool.used(), 0);

        let a = pool.write_until(b"0123456789", || false).expect("write a");
        assert_eq!(pool.used(), 10);
        assert_eq!(a.read().expect("read a"), b"0123456789");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&a.path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Second write exceeds quota and leaves no scratch file behind.
        assert!(matches!(
            pool.write_until(b"abcdefg", || false),
            Err(Error::Limit)
        ));
        assert_eq!(pool.used(), 10);

        let b = pool.write_until(b"abcdef", || false).expect("write exact");
        assert_eq!(pool.used(), 16);
        let path_a = a.path.clone();
        let path_b = b.path.clone();
        drop(a);
        assert!(!path_a.exists());
        assert_eq!(pool.used(), 6);
        drop(b);
        assert!(!path_b.exists());
        assert_eq!(pool.used(), 0);
    }

    #[test]
    fn cancel_rolls_back_quota_and_removes_file() {
        let dir = tempfile::tempdir().expect("dir");
        let pool = OffloadPool::new(OffloadOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64,
        })
        .expect("pool");
        let calls = Cell::new(0u8);
        let res = pool.write_until(b"secret payload", || {
            let n = calls.get();
            calls.set(n + 1);
            n >= 1
        });
        assert!(matches!(res, Err(Error::Cancelled)));
        assert_eq!(pool.used(), 0);
        assert_eq!(fs::read_dir(dir.path()).expect("ls").count(), 0);
    }

    #[test]
    fn invalid_dir_rejected() {
        let res = OffloadPool::new(OffloadOptions {
            dir: PathBuf::from("/nonexistent-indicis-spill-dir-check"),
            max_bytes: 64,
        });
        assert!(matches!(res, Err(Error::Invalid)));
    }
}
