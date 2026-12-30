//! Immutable object contract and single-process local writer lease.
use super::{Arc, Error, LIMIT, overlay::Base};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
mod objects;
use objects::catalog;
pub use objects::{
    PackCompaction, PackCompactionStep, cluster_keys, compact_packs, compact_packs_step,
    replicate_pack,
};

/// Exclusive storage lease. Names are flat ASCII object IDs. Implementations
/// must provide consistent listings and durable atomic create-if-absent.
pub trait Storage {
    /// Opt in to adaptive IRB7 strings for new blocks. Upgrade readers first.
    /// # Errors
    /// Propagates unavailable or malformed local write policies.
    fn compact_columns(&self) -> Result<bool, Error> {
        Ok(false)
    }
    /// Maximum rows per independently compressed block for bucket writes.
    /// Existing blocks keep their layout until rewritten.
    /// # Errors
    /// Rejects unavailable or malformed local packing policies.
    fn block_row_limit(&self) -> Result<usize, Error> {
        Ok(super::binary::ROWS)
    }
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
    /// Find the current generation. Backends may stream their listings.
    /// # Errors
    /// Rejects malformed names, incomplete listings and empty stores.
    fn latest_generation(&self) -> Result<u64, Error>
    where
        Self: Sized,
    {
        super::versions(self)?.pop().ok_or(Error::Unavailable)
    }
    /// Fetch a bounded immutable object. Stop at 64 MiB of payload before
    /// returning it to the engine, including for uncompressed objects.
    /// # Errors
    /// Fail on missing objects or I/O errors.
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error>;
    /// Optionally return a contiguous prefix of encoded objects in request order.
    /// The caller checks every identity. Empty means use individual reads.
    /// # Errors
    /// Rejects damaged extents or failed I/O.
    fn adjacent(&self, _names: &[&str], _budget: usize) -> Result<Vec<Zeroizing<Vec<u8>>>, Error> {
        Ok(Vec::new())
    }
    /// Create and sync an immutable object. Never overwrite an existing name.
    /// # Errors
    /// Fail on conflict or uncertain durability.
    /// Return `Error::AlreadyExists` only on an immutable name collision.
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error>;
    /// Remove a retired object.
    /// # Errors
    /// Fail on I/O errors.
    fn remove(&mut self, name: &str) -> Result<(), Error>;
    /// Retire old generations before reclaiming their unreachable objects.
    /// Overrides must durably retire every listed manifest before removing
    /// any objects. No ordering is required among unreachable objects.
    /// # Errors
    /// Stop on the first failure. A partial collection requires a fresh listing.
    fn retire(&mut self, generations: &[u64], objects: &[String]) -> Result<(), Error> {
        for &n in generations {
            self.remove(&super::generation(n))?;
        }
        for name in objects {
            self.remove(name)?;
        }
        Ok(())
    }
    /// Return generation numbers pinned by live external reader leases.
    /// # Errors
    /// Fail if lease tracking state cannot be inspected.
    fn leased_generations(&self) -> Result<Vec<u64>, Error> {
        Ok(Vec::new())
    }
}

/// Advisory-locked reader lease pinning a durable generation against GC.
///
/// The lock is held on a dedicated `.lock` sidecar so Windows mandatory byte-range
/// locking never blocks a writer from reading the pinned generation in the sibling
/// `.gen` file. The OS releases the lock automatically if the owning process exits
/// or crashes, allowing [`FileStore::leased_generations`] to prune stale files.
pub struct ReaderLease {
    _lock: File,
    lock_path: PathBuf,
    gen_path: PathBuf,
}

impl ReaderLease {
    // Keep both generations pinned until the caller has rechecked the head.
    pub(super) fn successor(&self, current: u64, generation: u64) -> Result<Self, Error> {
        let recorded = fs::read_to_string(&self.gen_path).map_err(io)?;
        if recorded.trim() != current.to_string() {
            return Err(Error::Unavailable);
        }
        let root = self
            .lock_path
            .parent()
            .and_then(Path::parent)
            .ok_or(Error::Invalid)?;
        FileStore::open_readonly(root)?.acquire_lease(generation)
    }

    /// Update the pinned generation recorded in this lease.
    /// # Errors
    /// Fail on I/O errors.
    pub fn update(&self, generation: u64) -> Result<(), Error> {
        if generation == 0 {
            return Err(Error::Invalid);
        }
        // A collector must see a complete old or new number, never a
        // truncated prefix that pins an unrelated generation.
        let dir = self.gen_path.parent().ok_or(Error::Invalid)?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        file.write_all(generation.to_string().as_bytes())
            .map_err(io)?;
        file.as_file().sync_all().map_err(io)?;
        file.persist(&self.gen_path).map_err(io)?;
        Ok(())
    }
}

impl Drop for ReaderLease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.gen_path);
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// File-backed exclusive writer lease (or lock-free read-only handle) on a trusted private directory.
pub struct FileStore {
    compact_columns: std::sync::OnceLock<bool>,
    block_rows: std::sync::OnceLock<usize>,
    catalog: Arc<std::sync::Mutex<()>>,
    pub(super) monitor: Option<Arc<super::ranges::Monitor>>,
    pub(super) pack: Option<Arc<super::pack::Pack>>,
    pub(super) root: PathBuf,
    pub(super) base: Option<Arc<Base>>,
    lease: Option<File>,
    pub(super) remaining: Option<u64>,
    read_only: bool,
    staging_objects: bool,
    pending: Option<Box<objects::Batch>>,
}

fn io<T>(_: T) -> Error {
    Error::Unavailable
}

impl FileStore {
    // Changing the local layout requires the exclusive writer lease. A single
    // successful read per handle suffices even for highly subdivided leaves.
    fn layout_setting<T: Copy>(
        &self,
        cached: &std::sync::OnceLock<T>,
        read: impl FnOnce(&Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if let Some(&value) = cached.get() {
            return Ok(value);
        }
        let value = read(self)?;
        let _ = cached.set(value);
        Ok(value)
    }
    pub(super) fn clock(&self) -> Option<(Arc<super::ranges::Monitor>, std::time::Instant)> {
        self.monitor
            .as_ref()
            .map(|m| (m.clone(), std::time::Instant::now()))
    }
    pub(super) fn share(&self) -> Result<Self, Error> {
        let lease = match &self.lease {
            Some(f) => Some(f.try_clone().map_err(io)?),
            None => None,
        };
        Ok(Self {
            compact_columns: self.compact_columns.clone(),
            block_rows: self.block_rows.clone(),
            catalog: self.catalog.clone(),
            root: self.root.clone(),
            pack: self.pack.clone(),
            base: self.base.clone(),
            lease,
            remaining: None,
            monitor: self.monitor.clone(),
            staging_objects: false,
            pending: None,
            read_only: self.read_only,
        })
    }
    pub(super) fn read_path(&self, name: &str) -> Result<PathBuf, Error> {
        if let Some(base) = &self.base
            && super::overlay::shared(name)
            && !self.contains(name)?
        {
            return base.files.path(name);
        }
        self.path(name)
    }
    pub(super) fn size(&self, name: &str) -> Result<u64, Error> {
        let path = self.read_path(name)?;
        let packed_size = || Ok(u64::from(self.extent(name)?.ok_or(Error::Unavailable)?.len));
        let m = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return packed_size(),
            Err(e) => return Err(io(e)),
        };
        if !m.is_file() {
            return Err(Error::Invalid);
        }
        if objects::eligible(name) && m.len() >= 8 {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return packed_size(),
                Err(e) => return Err(io(e)),
            };
            if objects::packed(&mut file)? {
                return Ok(objects::member(file, name)?.len() as u64);
            }
        }
        Ok(m.len())
    }
    /// Acquire an exclusive writer lock. The caller must own the directory.
    /// # Errors
    /// Fails when a lease is held or the directory is unavailable.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, Error> {
        let store = Self::lock_for_recovery(root.as_ref())?;
        if store.contains(super::ranges::PENDING)? || store.contains(super::ranges::LOG)? {
            return Err(Error::Cancelled);
        }
        Ok(store)
    }
    pub(super) fn lock_for_recovery(root: &Path) -> Result<Self, Error> {
        let root = root.canonicalize().map_err(io)?;
        let lease = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".indicis-lock"))
            .map_err(io)?;
        lease.try_lock().map_err(|_| Error::Cancelled)?;
        Ok(Self {
            base: Base::load(&root)?,
            compact_columns: std::sync::OnceLock::new(),
            block_rows: std::sync::OnceLock::new(),
            catalog: Arc::default(),
            pack: None,
            root,
            lease: Some(lease),
            remaining: None,
            monitor: None,
            staging_objects: false,
            pending: None,
            read_only: false,
        })
    }
    /// Open the directory read-only without acquiring the exclusive writer lock.
    ///
    /// Mutations (`create` / `remove`) return `Error::Unavailable`. Multiple
    /// independent reader processes may open the same store concurrently while
    /// a writer commits, compacts, and collects.
    /// # Errors
    /// Fails when the directory does not exist or cannot be canonicalised.
    pub fn open_readonly(root: impl AsRef<Path>) -> Result<Self, Error> {
        let root = root.as_ref().canonicalize().map_err(io)?;
        if !root.is_dir() {
            return Err(Error::Invalid);
        }
        let base = Base::load(&root)?;
        Ok(Self {
            base,
            ..Self::plain(root)
        })
    }
    pub(super) fn plain(root: PathBuf) -> Self {
        Self {
            base: None,
            compact_columns: std::sync::OnceLock::new(),
            block_rows: std::sync::OnceLock::new(),
            catalog: Arc::default(),
            pack: None,
            root,
            lease: None,
            remaining: None,
            monitor: None,
            staging_objects: false,
            pending: None,
            read_only: true,
        }
    }
    /// Register a lightweight advisory-locked lease pinning `generation`
    /// against garbage collection by a concurrent writer process.
    /// # Errors
    /// Fail if the `leases/` directory cannot be created or locked.
    pub fn acquire_lease(&self, generation: u64) -> Result<ReaderLease, Error> {
        if generation == 0 {
            return Err(Error::Invalid);
        }
        let dir = self.root.join("leases");
        fs::create_dir_all(&dir).map_err(io)?;
        // Publish the lock only after acquiring it. A concurrent scan
        // must never reap a new reader as an unlocked stale lease.
        let file = tempfile::NamedTempFile::new_in(&dir).map_err(io)?;
        file.as_file().try_lock().map_err(|_| Error::Cancelled)?;
        let id = file
            .path()
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(Error::Invalid)?;
        let lock_path = dir.join(format!("lease-{id}.lock"));
        let gen_path = dir.join(format!("lease-{id}.gen"));
        let lock = crate::install::new_file(file, &lock_path).map_err(io)?;
        let lease = ReaderLease {
            _lock: lock,
            lock_path,
            gen_path,
        };
        lease.update(generation)?;
        Ok(lease)
    }
    pub(super) fn contains(&self, name: &str) -> Result<bool, Error> {
        if self.pending.as_ref().is_some_and(|b| b.get(name).is_some()) {
            return Ok(true);
        }
        match fs::symlink_metadata(self.path(name)?) {
            Ok(m) if m.is_file() => Ok(true),
            Ok(_) => Err(Error::Invalid),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(self.extent(name)?.is_some()),
            Err(e) => Err(io(e)),
        }
    }

    pub(super) fn path(&self, name: &str) -> Result<PathBuf, Error> {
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
    // Only the private range writer can enter this state. Each file is
    // synced before installation. Group the names under one directory
    // barrier before a root or recovery descriptor can reference them.
    pub(super) fn begin_objects(&mut self) {
        if self.monitor.as_ref().is_some_and(|m| m.packed()) {
            self.begin_packed();
        }
        self.staging_objects = true;
    }
    pub(super) fn begin_packed(&mut self) {
        self.pending = Some(Box::default());
        self.staging_objects = true;
    }
    pub(super) fn finish_objects(&mut self, changed: bool) -> Result<(), Error> {
        let synced = self.flush_objects()?;
        // A retry may reuse every object left by an interrupted writer.
        // Compare roots, not the number of newly created files.
        if changed && !synced {
            self.sync_directory("objects")?;
        }
        self.staging_objects = false;
        Ok(())
    }
    fn retire_with(
        &self,
        generations: &[u64],
        objects: &[String],
        mut barrier: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if generations.is_empty() && objects.is_empty() {
            return Ok(());
        }
        for &n in generations {
            self.unlink(&super::generation(n))?;
        }
        // A retry can see a previous manifest unlink whose directory sync
        // failed. Establish the barrier even if this listing has no old roots.
        barrier()?;
        #[cfg(test)]
        tests::interrupt("retire");
        for batch in objects.chunks(256) {
            self.unlink_batch(batch)?;
            barrier()?;
        }
        Ok(())
    }
    fn unlink_batch(&self, names: &[String]) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::Unavailable);
        }
        let mut changes = catalog::Changes::new();
        let packed = self.root.join("locator-").try_exists().map_err(io)?;
        for name in names {
            // Interrupted migration can leave both representations in place.
            if packed && self.extent(name)?.is_some() {
                changes.insert(catalog::key(name)?, None);
                if !self.path(name)?.try_exists().map_err(io)? {
                    continue;
                }
            }
            self.unlink(name)?;
        }
        catalog::apply(self, changes)
    }
    fn unlink(&self, name: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::Unavailable);
        }
        // Temporary journal names have a mixed-case random suffix. Keep
        // ordinary object lookup restricted to canonical lower-case names.
        let path = if super::ranges::journal_object(name) {
            self.root.join(name)
        } else {
            self.path(name)?
        };
        fs::remove_file(path).map_err(io)
    }
    pub(super) fn sync_file(
        &self,
        file: &File,
        kind: &'static str,
    ) -> Result<std::time::Duration, Error> {
        let start = self.monitor.as_ref().map(|_| std::time::Instant::now());
        file.sync_all().map_err(io)?;
        if let (Some(m), Some(at)) = (&self.monitor, start) {
            let elapsed = at.elapsed();
            m.synced(elapsed, kind, false);
            return Ok(elapsed);
        }
        Ok(std::time::Duration::ZERO)
    }
    pub(super) fn sync(&self) -> Result<(), Error> {
        self.sync_directory("other")
    }
    pub(super) fn sync_directory(&self, kind: &'static str) -> Result<(), Error> {
        #[cfg(unix)]
        {
            let dir = File::open(&self.root).map_err(io)?;
            let start = self.monitor.as_ref().map(|_| std::time::Instant::now());
            dir.sync_all().map_err(io)?;
            if let (Some(m), Some(at)) = (&self.monitor, start) {
                m.synced(at.elapsed(), kind, true);
            }
        }
        #[cfg(not(unix))]
        let _ = kind;
        Ok(())
    }
}
impl Storage for FileStore {
    fn compact_columns(&self) -> Result<bool, Error> {
        self.layout_setting(&self.compact_columns, super::ranges::compact_columns)
    }
    fn block_row_limit(&self) -> Result<usize, Error> {
        self.layout_setting(&self.block_rows, super::ranges::rows)
    }
    fn adjacent(&self, names: &[&str], budget: usize) -> Result<Vec<Zeroizing<Vec<u8>>>, Error> {
        if let Some(pack) = &self.pack {
            return pack.group(names, budget);
        }
        if names.len() < 2 || self.base.is_some() {
            return Ok(Vec::new());
        }
        let Some(first) = self.extent(names[0])? else {
            return Ok(Vec::new());
        };
        let mut len = first.len;
        let mut sizes = vec![len as usize];
        for &name in names.iter().skip(1).take(31) {
            let Some(e) = self.extent(name)? else { break };
            if e.id != first.id
                || e.start != first.start + len
                || (len + e.len) as usize > budget / 2
            {
                break;
            }
            sizes.push(e.len as usize);
            len += e.len;
        }
        if sizes.len() == 1 {
            return Ok(Vec::new());
        }
        let file = match File::open(self.root.join(first.file())) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io(e)),
        };
        let mut buf = Zeroizing::new(vec![0; len as usize]);
        super::pack::read(&file, u64::from(first.start), &mut buf)?;
        let mut start = 0;
        Ok(sizes
            .into_iter()
            .map(|n| {
                let out = Zeroizing::new(buf[start..start + n].to_vec());
                start += n;
                out
            })
            .collect())
    }
    fn latest_generation(&self) -> Result<u64, Error> {
        match super::ranges::latest(self, &|| false)? {
            0 => Err(Error::Unavailable),
            n => Ok(n),
        }
    }
    fn list(&self) -> Result<Vec<String>, Error> {
        let mut out: Vec<String> = fs::read_dir(&self.root)
            .map_err(io)?
            .map(|entry| entry.map_err(io)?.file_name().into_string().map_err(io))
            .collect::<Result<_, _>>()?;
        let physical = out.len();
        catalog::list(self, &mut out)?;
        if physical != out.len() {
            out.sort_unstable();
            out.dedup();
        }
        Ok(out)
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        if let Some(pack) = &self.pack {
            return pack.get(name);
        }
        if let Some(data) = self.pending.as_ref().and_then(|b| b.get(name)) {
            return Ok(data.clone());
        }
        let path = self.read_path(name)?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && objects::eligible(name) => {
                return self.read_member(name);
            }
            Err(e) => return Err(io(e)),
        };
        if !meta.is_file() {
            return Err(Error::Invalid);
        }
        let mut data = Zeroizing::new(Vec::new());
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && objects::eligible(name) => {
                return self.read_member(name);
            }
            Err(e) => return Err(io(e)),
        };
        if objects::eligible(name) && meta.len() >= 8 {
            data.resize(8, 0);
            file.read_exact(&mut data).map_err(io)?;
            if data.as_slice() == objects::MAGIC {
                return objects::member(file, name);
            }
        }
        file.take(LIMIT + 1 - data.len() as u64)
            .read_to_end(&mut data)
            .map_err(io)?;
        if data.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        if let Some(base) = &self.base
            && name.starts_with("commit-")
        {
            return base.expand(&data);
        }
        Ok(data)
    }
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::Unavailable);
        }
        if self.staging_objects && !super::overlay::shared(name) {
            return Err(Error::Invalid);
        }
        let encoded;
        let bytes = if let Some(base) = &self.base {
            if name.starts_with("commit-") {
                encoded = base.delta(bytes)?;
                encoded.as_slice()
            } else {
                if super::overlay::shared(name) && base.files.contains(name)? {
                    return if base.files.get(name)?.as_slice() == bytes {
                        Err(Error::AlreadyExists)
                    } else {
                        Err(Error::Invalid)
                    };
                }
                bytes
            }
        } else {
            bytes
        };
        let path = self.path(name)?;
        // Immutable objects often survive a sparse rewrite. The caller verifies
        // existing content. Keep no-replace publication for races after this check.
        if self.contains(name)? {
            return Err(Error::AlreadyExists);
        }
        if let Some(remaining) = &mut self.remaining {
            *remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or(Error::Limit)?;
        }
        if self.pending.is_some() && objects::eligible(name) && bytes.len() <= objects::MAX_BYTES {
            return self.buffer_object(name, bytes);
        }
        let installing = self.staging_objects.then(|| self.clock()).flatten();
        let mut file = tempfile::NamedTempFile::new_in(&self.root).map_err(io)?;
        file.write_all(bytes).map_err(io)?;
        let kind = if self.staging_objects {
            "objects"
        } else if name.starts_with("commit-") {
            "publish"
        } else if name.starts_with("wal-") {
            "segment"
        } else {
            "create"
        };
        let duration = self.sync_file(file.as_file(), kind)?;
        crate::install::new_file(file, path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::AlreadyExists
            } else {
                io(e)
            }
        })?;
        #[cfg(test)]
        tests::interrupt(if self.staging_objects { "object" } else { name });
        if let Some((m, start)) = installing {
            m.installed(start, duration, bytes.len(), 1);
        }
        if self.staging_objects {
            Ok(())
        } else {
            self.sync_directory(kind)
        }
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.unlink_batch(&[name.to_owned()])?;
        self.sync_directory("remove")
    }
    fn retire(&mut self, generations: &[u64], objects: &[String]) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::Unavailable);
        }
        self.retire_with(generations, objects, || self.sync())?;
        // An interrupted first checkpoint may leave a pack before any locator exists.
        catalog::sweep(self)
    }
    fn leased_generations(&self) -> Result<Vec<u64>, Error> {
        let dir = self.root.join("leases");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io(e)),
        };
        let mut pinned = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io)?;
            let name = entry.file_name();
            let Some(s) = name.to_str() else {
                continue;
            };
            let Some(stem) = s
                .strip_prefix("lease-")
                .and_then(|v| v.strip_suffix(".lock"))
            else {
                continue;
            };
            let lock_path = entry.path();
            let gen_path = dir.join(format!("lease-{stem}.gen"));
            let file = match File::options().read(true).write(true).open(&lock_path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e)),
            };
            match file.try_lock() {
                Ok(()) => {
                    // Owning process is gone; safe to reap stale lease files.
                    drop(file);
                    let _ = fs::remove_file(&gen_path);
                    let _ = fs::remove_file(&lock_path);
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    // A concurrent open/close can leave the sidecar briefly
                    // unavailable. Abort this collection and retry later.
                    let buf = fs::read_to_string(&gen_path).map_err(io)?;
                    let generation = buf.trim().parse::<u64>().map_err(io)?;
                    if generation == 0 {
                        return Err(Error::Unavailable);
                    }
                    pinned.push(generation);
                }
                Err(std::fs::TryLockError::Error(_)) => return Err(Error::Unavailable),
            }
        }
        Ok(pinned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINT: &str = "INDICIS_TEST_INTERRUPT";
    const ROOT: &str = "INDICIS_TEST_INTERRUPT_ROOT";

    pub(super) fn interrupt(point: &str) {
        if std::env::var(POINT).as_deref() == Ok(point) && std::env::var_os(ROOT).is_some() {
            // Bypass destructors, including temporary-file and lease cleanup.
            std::process::exit(81);
        }
    }

    fn checkpoint_for_interrupt(path: &Path, change: crate::Changes) -> Result<(), Error> {
        use crate::{CheckpointLayout, GroupOptions, GroupPolicy, GroupWriter};
        let writer = GroupWriter::open_with_layout(
            path,
            1,
            GroupOptions {
                requests: 1,
                bytes: 8192,
                delay: std::time::Duration::ZERO,
                policy: GroupPolicy::Checkpointed {
                    batches: 4,
                    bytes: 8192,
                    interval: std::time::Duration::from_secs(60),
                },
            },
            false,
            CheckpointLayout {
                parallel: false,
                packed: true,
            },
        )?;
        writer.commit(change)?;
        writer.flush()?;
        Ok(())
    }

    #[test]
    #[ignore = "run in isolation because fork can temporarily inherit unrelated writer leases"]
    fn interrupted_checkpoint_and_collection() -> Result<(), Error> {
        use crate::{
            Changes, Database, Options, Record, WalBudget, Weights, append_ranges, import_stream,
            recover_ranges,
        };
        let change = || Changes {
            records: vec![Record::new("n", "1", "new")],
            delete: vec![],
        };
        let packed = |point: &str| matches!(point, "bundle" | "locator");
        if let Some(path) = std::env::var_os(ROOT) {
            if packed(&std::env::var(POINT).expect("point")) {
                checkpoint_for_interrupt(Path::new(&path), change())?;
                panic!("missed packed interruption");
            }
            recover_ranges(&path, || false)?;
            let mut db = Database::open(FileStore::open(path)?, Options::default())?;
            db.collect(2, 1, true)?;
            panic!("missed interruption");
        }
        for point in [
            "object",
            "bundle",
            "locator",
            super::super::ranges::PENDING,
            "commit-2",
            "retire",
        ] {
            let dir = tempfile::tempdir().expect("store");
            let tmp = tempfile::tempdir().expect("scratch");
            let path = dir.path();
            import_stream(
                path,
                Weights::default(),
                [Ok(Record::new("n", "1", "old"))],
                tmp.path(),
                || false,
            )?;
            if !packed(point) {
                append_ranges(
                    path,
                    1,
                    &change(),
                    WalBudget {
                        bytes: 8192,
                        batches: 2,
                    },
                    || false,
                )?;
            }
            let status = std::process::Command::new(std::env::current_exe().expect("test"))
                .args([
                    "--ignored",
                    "--exact",
                    concat!(module_path!(), "::interrupted_checkpoint_and_collection")
                        .split_once("::")
                        .expect("module")
                        .1,
                ])
                .env(POINT, point)
                .env(ROOT, path)
                .status()
                .expect("child");
            assert_eq!(status.code(), Some(81), "{point}");
            assert_eq!(recover_ranges(path, || false)?, 2);
            assert_eq!(recover_ranges(path, || false)?, 2);
            let mut db = Database::open(FileStore::open(path)?, Options::default())?;
            db.collect(2, 1, true)?;
            assert_eq!(db.collect(2, 1, false)?, 0);
            if point == "bundle" {
                assert!(!db.store.list()?.iter().any(|n| n.starts_with("bundle-")));
            }
            assert_eq!(
                db.walk_records(
                    2,
                    || false,
                    |row| {
                        assert_eq!(row.text, "new");
                        Ok(())
                    }
                )?,
                1
            );
        }
        Ok(())
    }

    #[test]
    fn retirement_sync_failure_preserves_data_until_retry() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = FileStore::open(dir.path())?;
        let root = super::super::generation(1);
        store.create(&root, b"old")?;
        let objects: Vec<_> = (0..257).map(|n| format!("block-{n}")).collect();
        for name in &objects {
            fs::write(dir.path().join(name), b"payload").expect("object");
        }
        assert_eq!(
            store.retire_with(&[1], &objects, || Err(Error::Unavailable)),
            Err(Error::Unavailable)
        );
        assert!(!dir.path().join(root).exists());
        let mut remaining = Vec::new();
        store.retire_with(&[], &objects, || {
            remaining.push(
                objects
                    .iter()
                    .filter(|name| dir.path().join(name).exists())
                    .count(),
            );
            store.sync()
        })?;
        assert_eq!(remaining, [257, 1, 0]);
        Ok(())
    }

    #[test]
    fn staged_objects_cannot_publish_before_directory_barrier() {
        let dir = tempfile::tempdir().expect("dir");
        let mut store = FileStore::open(dir.path()).expect("writer");
        store.begin_objects();
        store.create("block-test", b"payload").expect("object");
        for name in ["commit-1", super::super::ranges::PENDING] {
            assert_eq!(store.create(name, b"early"), Err(Error::Invalid));
            assert!(!dir.path().join(name).exists());
        }
        #[cfg(unix)]
        {
            let path = store.root.clone();
            store.root = path.join("missing");
            assert_eq!(store.finish_objects(true), Err(Error::Unavailable));
            store.root = path;
            assert_eq!(store.create("commit-1", b"early"), Err(Error::Invalid));
        }
        store.finish_objects(true).expect("sync");
        store.create("commit-1", b"published").expect("publish");
    }

    #[test]
    fn uncertain_lease_state_blocks_reclamation() {
        let dir = tempfile::tempdir().expect("dir");
        let store = FileStore::open(dir.path()).expect("writer");
        let leases = dir.path().join("leases");
        fs::write(&leases, b"not a directory").expect("bad directory");
        assert!(store.leased_generations().is_err());
        fs::remove_file(leases).expect("remove");
        let lease = store.acquire_lease(42).expect("pin");
        fs::write(&lease.gen_path, b"invalid").expect("corrupt");
        assert!(store.leased_generations().is_err());
        fs::remove_file(&lease.gen_path).expect("remove");
        assert!(store.leased_generations().is_err());
        lease.update(43).expect("repair");
        assert_eq!(store.leased_generations().expect("read"), vec![43]);
    }

    #[test]
    fn readonly_open_and_mvcc_leases_allow_concurrent_reader() {
        let dir = tempfile::tempdir().expect("dir");
        let mut writer = FileStore::open(dir.path()).expect("writer");
        writer.create("commit-1", b"one").expect("write");

        // Second exclusive writer is still rejected.
        assert!(matches!(FileStore::open(dir.path()), Err(Error::Cancelled)));

        // Lock-free read-only open succeeds while writer lock is held.
        let mut reader = FileStore::open_readonly(dir.path()).expect("reader");
        assert_eq!(reader.get("commit-1").expect("read").as_slice(), b"one");
        assert!(matches!(
            reader.create("commit-2", b"two"),
            Err(Error::Unavailable)
        ));
        assert!(matches!(reader.remove("commit-1"), Err(Error::Unavailable)));

        // Active reader lease pins generation 1.
        let lease = reader.acquire_lease(1).expect("lease");
        assert_eq!(writer.leased_generations().expect("leased"), vec![1]);

        // Advancing lease updates pinned generation.
        lease.update(2).expect("update");
        assert_eq!(writer.leased_generations().expect("leased 2"), vec![2]);

        // Dropping lease clears it immediately.
        drop(lease);
        assert_eq!(writer.leased_generations().expect("empty"), [] as [u64; 0]);
    }
}
