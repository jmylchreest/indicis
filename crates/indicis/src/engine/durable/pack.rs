//! One immutable snapshot per file. A fixed-width sorted trailer permits
//! binary search without keeping an object table in each reader.
use super::{Digest, Error, FileStore, LIMIT, Map, Sha256, SnapshotReport, Zeroizing};
use std::{fs::File, io::Write, path::Path};
use tempfile::NamedTempFile;
const MAGIC: &[u8; 8] = b"IPACK001";
const ENTRY: u64 = 80;
fn io<T>(_: T) -> Error {
    Error::Unavailable
}
fn digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub(super) struct Writer {
    file: NamedTempFile,
    offsets: Map<[u8; 32], (u64, u64, [u8; 32])>,
    offset: u64,
}
impl Writer {
    pub(super) fn append(&mut self, name: &str, data: &[u8]) -> Result<bool, Error> {
        let key = digest(name.as_bytes());
        if self.offsets.contains_key(&key) {
            return Ok(false);
        }
        let length = data.len() as u64;
        self.offsets
            .insert(key, (self.offset, length, digest(data)));
        self.file.write_all(data).map_err(io)?;
        self.offset = self.offset.checked_add(length).ok_or(Error::Limit)?;
        Ok(true)
    }
}

/// Write one new immutable pack from a leased plaintext generation.
/// Authenticate the output externally before distribution. Never modify a live pack.
/// # Errors
/// Fails on corruption, cancellation, conflict or uncertain publication.
pub fn pack_snapshot(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    number: u64,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotReport, Error> {
    if number == 0 {
        return Err(Error::Invalid);
    }
    let path = destination.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let store = FileStore::open_readonly(source)?;
    let _lease = store.acquire_lease(number)?;
    let mut writer = Writer {
        file: NamedTempFile::new_in(parent).map_err(io)?,
        offsets: Map::new(),
        offset: 0,
    };
    let report =
        super::snapshot::Transfer::run(store, None, number, None, Some(&mut writer), &cancel)?;
    let mut out = std::io::BufWriter::new(&mut writer.file);
    for (key, (start, len, hash)) in writer.offsets {
        if cancel() {
            return Err(Error::Cancelled);
        }
        out.write_all(&key)
            .and_then(|()| out.write_all(&start.to_le_bytes()))
            .and_then(|()| out.write_all(&len.to_le_bytes()))
            .and_then(|()| out.write_all(&hash))
            .map_err(io)?;
    }
    out.write_all(&writer.offset.to_le_bytes())
        .and_then(|()| out.write_all(MAGIC))
        .and_then(|()| out.flush())
        .map_err(io)?;
    drop(out);
    writer.file.as_file().sync_all().map_err(io)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    writer.file.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::AlreadyExists
        } else {
            Error::Unavailable
        }
    })?;
    #[cfg(unix)]
    File::open(parent).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(report)
}

pub(super) fn read(file: &File, mut offset: u64, mut data: &mut [u8]) -> Result<(), Error> {
    while !data.is_empty() {
        #[cfg(unix)]
        let next = std::os::unix::fs::FileExt::read_at(file, data, offset);
        #[cfg(windows)]
        let next = std::os::windows::fs::FileExt::seek_read(file, data, offset);
        #[cfg(not(any(unix, windows)))]
        let next: Result<usize, std::io::Error> = Err(std::io::ErrorKind::Unsupported.into());
        let n = match next {
            Ok(0) => return Err(Error::Invalid),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::Unavailable),
        };
        offset += n as u64;
        data = &mut data[n..];
    }
    Ok(())
}
pub(super) struct Pack<F = File> {
    file: F,
    fetch: fn(&F, u64, &mut [u8]) -> Result<(), Error>,
    start: u64,
    count: u64,
}
fn number(bytes: &[u8]) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(bytes.try_into().map_err(io)?))
}
impl Pack {
    fn open(path: &Path) -> Result<Self, Error> {
        if !path.symlink_metadata().map_err(io)?.is_file() {
            return Err(Error::Invalid);
        }
        let file = File::open(path).map_err(io)?;
        let size = file.metadata().map_err(io)?.len();
        Self::from_source(file, size, read)
    }
}
impl<F> Pack<F> {
    fn from_source(
        file: F,
        size: u64,
        fetch: fn(&F, u64, &mut [u8]) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let end = size.checked_sub(16).ok_or(Error::Invalid)?;
        let mut footer = [0; 16];
        fetch(&file, end, &mut footer)?;
        let start = number(&footer[..8])?;
        if &footer[8..] != MAGIC || start >= end || !(end - start).is_multiple_of(ENTRY) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            file,
            fetch,
            start,
            count: (end - start) / ENTRY,
        })
    }
    pub(super) fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let key = digest(name.as_bytes());
        let (mut lo, mut hi) = (0, self.count);
        // Once the remaining table fits in one window, finish in memory.
        let mut window = [0; 40 * 80];
        let mut base = None;
        while lo < hi {
            if base.is_none() && hi - lo <= 40 {
                let size = usize::try_from((hi - lo) * ENTRY).map_err(io)?;
                (self.fetch)(&self.file, self.start + lo * ENTRY, &mut window[..size])?;
                base = Some(lo);
            }
            let pos = lo + (hi - lo) / 2;
            let mut e = [0; 80];
            if let Some(first) = base {
                let i = usize::try_from((pos - first) * ENTRY).map_err(io)?;
                e.copy_from_slice(&window[i..i + 80]);
            } else {
                (self.fetch)(&self.file, self.start + pos * ENTRY, &mut e)?;
            }
            match e[..32].cmp(&key) {
                std::cmp::Ordering::Less => lo = pos + 1,
                std::cmp::Ordering::Greater => hi = pos,
                std::cmp::Ordering::Equal => {
                    let start = number(&e[32..40])?;
                    let len = number(&e[40..48])?;
                    if len > LIMIT || start > self.start || len > self.start - start {
                        return Err(Error::Invalid);
                    }
                    let mut buf = Zeroizing::new(vec![0; usize::try_from(len).map_err(io)?]);
                    (self.fetch)(&self.file, start, &mut buf)?;
                    if digest(&buf) != e[48..] {
                        return Err(Error::Invalid);
                    }
                    return Ok(buf);
                }
            }
        }
        Err(Error::Unavailable)
    }
}
impl FileStore {
    /// Open a trusted immutable directory or pack for a fixed-generation reader.
    /// # Errors
    /// Rejects inaccessible files and malformed pack footers.
    pub fn open_snapshot_source(path: impl AsRef<Path>) -> Result<Self, Error> {
        let p = path.as_ref();
        if p.is_dir() {
            return Self::open_readonly(p);
        }
        let mut store = Self::plain(p.to_owned());
        store.pack = Some(std::sync::Arc::new(Pack::open(p)?));
        Ok(store)
    }
}

/// Advisory local I/O facts. Missing or virtualised attributes are common.
#[derive(Default, serde::Serialize)]
pub struct StorageHints {
    /// Whether the platform has a positioned pack reader.
    pub positioned: bool,
    /// Reported queue rotation flag, when available. Never a durability guarantee.
    pub rotational: Option<bool>,
}
/// Query the backing queue without benchmarking or changing the file system.
/// Unsupported platforms, missing paths and inaccessible devices return unknown rotation.
#[must_use]
pub fn storage_hints(path: impl AsRef<Path>) -> StorageHints {
    StorageHints {
        positioned: cfg!(any(unix, windows)),
        rotational: rotation(path.as_ref()),
    }
}
#[cfg(all(target_os = "linux", feature = "device-hints"))]
fn rotation(path: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let dev = path.metadata().ok()?.dev();
    let node = std::path::PathBuf::from(format!(
        "/sys/dev/block/{}:{}",
        libc::major(dev),
        libc::minor(dev)
    ))
    .canonicalize()
    .ok()?;
    let device = if node.join("partition").is_file() {
        node.parent()?
    } else {
        node.as_path()
    };
    match std::fs::read_to_string(device.join("queue/rotational"))
        .ok()?
        .trim()
    {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}
#[cfg(not(all(target_os = "linux", feature = "device-hints")))]
const fn rotation(_: &Path) -> Option<bool> {
    None
}

/// Open a host-managed immutable pack for [`crate::CollectionReader::open_snapshot`].
///
/// The callback fills the entire requested range or returns an error. It may
/// read from a pinned read-only mapping or a caller-owned positioned I/O provider.
/// # Errors
/// Rejects short or malformed packs. Objects are checked when read.
pub fn snapshot_from_ranges(
    size: u64,
    fetch: impl Fn(u64, &mut [u8]) -> Result<(), Error>,
) -> Result<impl super::Storage, Error> {
    Pack::from_source(fetch, size, |source, pos, buf| source(pos, buf))
}
impl<F> super::Storage for Pack<F> {
    fn list(&self) -> Result<Vec<String>, Error> {
        Err(Error::Unavailable)
    }
    fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        Self::get(self, name)
    }
}
