//! Recover space after collection without changing a generation or its logical names.
use super::{
    COUNT, Error, File, FileStore, MAGIC, MAX_BYTES, Read, Zeroizing, eligible, fs, io, pack,
    packed,
};
use crate::engine::durable::{Digest, Set, Sha256};
use std::path::Path;
const MAX_FILE: usize = MAX_BYTES + COUNT * 80 + 24;

/// File lengths exclude other hard links, filesystem overhead and open readers.
#[derive(Debug, Default, serde::Serialize, PartialEq, Eq)]
pub struct PackCompaction {
    /// Distinct partial packs selected.
    pub packs: u64,
    /// Surviving names moved to new packs.
    pub members: u64,
    /// Combined input pack lengths.
    pub before_bytes: u64,
    /// Combined replacement lengths.
    pub after_bytes: u64,
}

fn number(data: &[u8]) -> Result<usize, Error> {
    usize::try_from(u64::from_le_bytes(data.try_into().map_err(io)?)).map_err(io)
}

fn member_name(entry: &[u8]) -> Result<String, Error> {
    for prefix in ["block-", "dir-", "range-"] {
        let name = crate::digest_path(prefix, &entry[48..], "");
        if Sha256::digest(name.as_bytes())[..] == entry[..32] {
            return Ok(name);
        }
    }
    Err(Error::Invalid)
}

struct Source {
    data: Zeroizing<Vec<u8>>,
    #[cfg(unix)]
    meta: fs::Metadata,
}
impl Source {
    fn open(store: &FileStore, name: &str) -> Result<Option<Self>, Error> {
        if !store.contains(name)? {
            return Ok(None);
        }
        let mut file = File::open(store.path(name)?).map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if meta.len() < 8 || !packed(&mut file)? {
            return Ok(None);
        }
        let mut data = Zeroizing::new(MAGIC.to_vec());
        file.take((MAX_FILE - 7) as u64)
            .read_to_end(&mut data)
            .map_err(io)?;
        if data.len() > MAX_FILE || data.len() < 104 || !data.ends_with(b"IPACK001") {
            return Err(Error::Invalid);
        }
        Ok(Some(Self {
            data,
            #[cfg(unix)]
            meta,
        }))
    }

    fn linked(&self, store: &FileStore, name: &str) -> Result<bool, Error> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = match fs::symlink_metadata(store.path(name)?) {
                Ok(m) if m.is_file() => m,
                Ok(_) => return Err(Error::Invalid),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(io(e)),
            };
            Ok(m.dev() == self.meta.dev() && m.ino() == self.meta.ino())
        }
        #[cfg(not(unix))]
        Ok(Self::open(store, name)?.is_some_and(|other| other.data == self.data))
    }

    fn live<'a>(&'a self, store: &FileStore, seed: &str) -> Result<Vec<(String, &'a [u8])>, Error> {
        let end = self.data.len() - 16;
        let table = number(&self.data[end..end + 8])?;
        if !(8..=MAX_BYTES + 8).contains(&table)
            || table >= end
            || end - table > 80 * COUNT
            || !(end - table).is_multiple_of(80)
        {
            return Err(Error::Invalid);
        }
        let mut rows = Vec::new();
        let mut last = None;
        for entry in self.data[table..end].as_chunks::<80>().0 {
            if last.is_some_and(|k: &[u8]| k >= &entry[..32]) {
                return Err(Error::Invalid);
            }
            last = Some(&entry[..32]);
            let name = member_name(entry)?;
            let offset = number(&entry[32..40])?;
            let len = number(&entry[40..48])?;
            if offset < 8 || offset > table || len > table - offset {
                return Err(Error::Invalid);
            }
            if self.linked(store, &name)? {
                let bytes = &self.data[offset..offset + len];
                if Sha256::digest(bytes)[..] != entry[48..] {
                    return Err(Error::Invalid);
                }
                rows.push((name, bytes));
            }
        }
        if !rows.iter().any(|(name, _)| name == seed)
            || rows.iter().map(|(_, b)| b.len()).sum::<usize>() > MAX_BYTES
        {
            return Err(Error::Invalid);
        }
        Ok(rows)
    }
}

fn replace(
    store: &FileStore,
    rows: &[(String, &[u8])],
    cancel: &dyn Fn() -> bool,
) -> Result<(), Error> {
    let mut out = pack::Writer::new(&store.root, MAGIC)?;
    for (name, bytes) in rows {
        if !out.append(name, bytes)? {
            return Err(Error::Invalid);
        }
    }
    let file = out.finish(cancel)?;
    file.as_file().sync_all().map_err(io)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    // Once the first name moves, finish this bounded pack before observing
    // cancellation. Either inode supplies identical bytes for every live name.
    let first = store.path(&rows[0].0)?;
    file.persist(&first).map_err(io)?;
    for (name, _) in &rows[1..] {
        let link = tempfile::Builder::new()
            .prefix(super::ranges::LOG_STAGE)
            .rand_bytes(16)
            .make_in(&store.root, |p| fs::hard_link(&first, p))
            .map_err(io)?;
        link.into_temp_path()
            .persist(store.path(name)?)
            .map_err(io)?;
    }
    store.sync()
}

/// Reclaim retired members of packs identified by a bounded batch of directory
/// names.
///
/// Pass one or more surviving names per pack. Non-object entries and
/// collected names are ignored. Preview with `apply=false`. Each successful
/// replacement preserves reader leases, checksums and generation identities.
/// # Errors
/// Fails on pending recovery, overlays, corrupt members, cancellation or I/O.
/// A partial run is safe to retry with the same names.
pub fn compact_packs(
    path: impl AsRef<Path>,
    names: &[String],
    apply: bool,
    cancel: impl Fn() -> bool,
) -> Result<PackCompaction, Error> {
    Ok(scan(path.as_ref(), names, apply, u64::MAX, &cancel)?.report)
}

/// Progress through the supplied slice, including skipped names.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct PackCompactionStep {
    /// Resume at this offset in the same slice after a successful call.
    pub consumed: usize,
    /// Replacements completed before releasing the writer lease.
    pub report: PackCompaction,
}

/// Reclaim at most `max_packs` partial packs, releasing the lease on return.
///
/// Limit scan work separately by passing a bounded slice of candidate names.
/// Each pack is installed in full before yielding. Refresh the listing after
/// concurrent changes to discover newly eligible packs.
/// # Errors
/// Rejects a zero budget or any failure of [`compact_packs`]. Retry the
/// same slice after interruption, including cancellation.
pub fn compact_packs_step(
    path: impl AsRef<Path>,
    names: &[String],
    max_packs: u64,
    cancel: impl Fn() -> bool,
) -> Result<PackCompactionStep, Error> {
    if max_packs == 0 {
        return Err(Error::Invalid);
    }
    scan(path.as_ref(), names, true, max_packs, &cancel)
}

fn scan(
    path: &Path,
    names: &[String],
    apply: bool,
    max_packs: u64,
    cancel: &dyn Fn() -> bool,
) -> Result<PackCompactionStep, Error> {
    let store = FileStore::open(path)?;
    if store.base.is_some() {
        return Err(Error::Unavailable);
    }
    let mut seen = Set::new();
    let mut stats = PackCompaction::default();
    let mut consumed = 0;
    for name in names {
        consumed += 1;
        if cancel() {
            return Err(Error::Cancelled);
        }
        if !eligible(name) || seen.contains(name) {
            continue;
        }
        let Some(source) = Source::open(&store, name)? else {
            continue;
        };
        let rows = source.live(&store, name)?;
        let size = 24 + rows.iter().map(|(_, data)| 80 + data.len()).sum::<usize>();
        if size < source.data.len() {
            if apply {
                replace(&store, &rows, cancel)?;
            }
            stats.packs += 1;
            stats.members += rows.len() as u64;
            stats.before_bytes += source.data.len() as u64;
            stats.after_bytes += size as u64;
            if stats.packs == max_packs {
                break;
            }
        }
        seen.extend(rows.into_iter().map(|(key, _)| key));
    }
    Ok(PackCompactionStep {
        consumed,
        report: stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Storage;
    use crate::engine::durable::object;

    #[test]
    fn interrupted_link_replacement_converges() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let path = dir.path();
        let names = [object(b"a"), object(b"b"), object(b"c")];
        let write = |count: usize| -> Result<(), Error> {
            let mut writer = pack::Writer::new(path, MAGIC)?;
            for (name, value) in names.iter().zip(b"abc").take(count) {
                writer.append(name, &[*value])?;
            }
            let file = writer.finish(&|| false)?;
            file.as_file().sync_all().map_err(io)?;
            file.persist(path.join(&names[0])).map_err(io)?;
            Ok(())
        };
        write(3)?;
        fs::hard_link(path.join(&names[0]), path.join(&names[1])).map_err(io)?;
        // Collection already removed c. Interrupt after only a switches.
        write(2)?;
        let check = || -> Result<(), Error> {
            let store = FileStore::open_readonly(path)?;
            assert_eq!(store.get(&names[0])?.as_slice(), b"a");
            assert_eq!(store.get(&names[1])?.as_slice(), b"b");
            assert!(!path.join(&names[2]).exists());
            Ok(())
        };
        check()?;
        let report = compact_packs(path, &names, false, || false)?;
        assert_eq!((report.packs, report.members), (2, 2));
        assert_eq!(
            compact_packs_step(path, &names, 0, || false),
            Err(Error::Invalid)
        );
        assert_eq!(
            compact_packs_step(path, &names, 1, || true),
            Err(Error::Cancelled)
        );
        let candidates = [
            names[2].clone(),
            names[0].clone(),
            names[0].clone(),
            names[1].clone(),
        ];
        let first = compact_packs_step(path, &candidates, 1, || false)?;
        assert_eq!((first.consumed, first.report.packs), (2, 1));
        check()?;
        let lease = FileStore::open(path)?;
        assert_eq!(
            compact_packs_step(path, &candidates, 1, || false),
            Err(Error::Cancelled)
        );
        drop(lease);
        let second = compact_packs_step(path, &candidates[first.consumed..], 1, || false)?;
        assert_eq!((second.consumed, second.report.packs), (2, 1));
        assert_eq!(
            first.report.after_bytes + second.report.after_bytes,
            report.after_bytes
        );
        let retry = compact_packs_step(path, &candidates, 1, || false)?;
        assert_eq!((retry.consumed, retry.report.packs), (candidates.len(), 0));
        assert_eq!(compact_packs(path, &names, true, || false)?.packs, 0);
        check()?;
        fs::write(path.join(&names[1]), MAGIC).map_err(io)?;
        assert_eq!(
            compact_packs(path, &names, true, || false),
            Err(Error::Invalid)
        );
        Ok(())
    }
}
