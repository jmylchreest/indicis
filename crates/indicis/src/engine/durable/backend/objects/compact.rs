//! Recover space after collection without changing a generation or its logical names.
use super::catalog;
use super::pack;
use super::{
    COUNT, Error, File, FileStore, MAGIC, MAX_BYTES, Read, Zeroizing, eligible, fs, io, packed,
};
use crate::engine::durable::{Digest, Set, Sha256, Storage};
use std::path::Path;
const MAX_FILE: usize = MAX_BYTES + COUNT * 80 + 24;

/// File lengths exclude other copies, filesystem overhead and open readers.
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
    usize::try_from(pack::number(data)?).map_err(io)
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
    id: Option<[u8; 32]>,
}
impl Source {
    fn open(store: &FileStore, name: &str) -> Result<Option<Self>, Error> {
        let physical = name
            .strip_prefix("bundle-")
            .and_then(|id| super::directory::parse_hex(id).ok());
        if physical.is_none() && !eligible(name) {
            return Ok(None);
        }
        if !store.contains(name)? {
            return Ok(None);
        }
        let path = store.path(name)?;
        let extent = if path.try_exists().map_err(io)? {
            None
        } else {
            store.extent(name)?
        };
        let id = physical.or_else(|| extent.map(|e| e.id));
        let mut file =
            File::open(extent.map_or(path, |e| store.root.join(e.file()))).map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if meta.len() < 8 || !packed(&mut file)? {
            return if id.is_some() {
                Err(Error::Invalid)
            } else {
                Ok(None)
            };
        }
        let mut data = Zeroizing::new(MAGIC.to_vec());
        file.take((MAX_FILE - 7) as u64)
            .read_to_end(&mut data)
            .map_err(io)?;
        if data.len() > MAX_FILE || data.len() < 104 || !data.ends_with(b"IPACK001") {
            return Err(Error::Invalid);
        }
        if id.is_some_and(|digest| Sha256::digest(&data)[..] != digest) {
            return Err(Error::Invalid);
        }
        Ok(Some(Self { data, id }))
    }

    fn owns(&self, store: &FileStore, name: &str) -> Result<bool, Error> {
        if let Some(id) = self.id {
            return Ok(store.extent(name)?.is_some_and(|e| e.id == id));
        }
        // Legacy files may have been copied to independent paths.
        Ok(Self::open(store, name)?
            .is_some_and(|other| other.id.is_none() && other.data == self.data))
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
            if self.owns(store, &name)? {
                let bytes = &self.data[offset..offset + len];
                if Sha256::digest(bytes)[..] != entry[48..] {
                    return Err(Error::Invalid);
                }
                rows.push((name, bytes));
            }
        }
        if (eligible(seed) && !rows.iter().any(|(name, _)| name == seed))
            || rows.iter().map(|(_, b)| b.len()).sum::<usize>() > MAX_BYTES
        {
            return Err(Error::Invalid);
        }
        rows.sort_by_key(|(_, data)| data.as_ptr());
        Ok(rows)
    }
}

// Bound both the number of pending files and the locator edit size. Only
// names and extents survive staging, never a batch of decoded payloads.
const MAX_RELOCATIONS: usize = 256;

#[derive(Default)]
struct Relocations {
    changes: catalog::Changes,
    retire: Vec<std::path::PathBuf>,
}

impl Relocations {
    fn stage(
        &mut self,
        store: &FileStore,
        rows: &[(String, &[u8])],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, Error> {
        let name = store.install_pack(rows, &mut self.changes, cancel)?;
        // A legacy alias can still shadow a locator after interrupted migration.
        for (key, _) in rows {
            let path = store.path(key)?;
            if path.try_exists().map_err(io)? {
                self.retire.push(path);
            }
        }
        Ok(name)
    }

    fn publish(&mut self, store: &FileStore, cancel: &dyn Fn() -> bool) -> Result<(), Error> {
        if self.changes.is_empty() {
            return Ok(());
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        // apply fences the new bundles before editing locators, then fences
        // every edit before any source can disappear. A partial edit leaves
        // both copies readable. Collection can reclaim abandoned bundles.
        catalog::apply(store, std::mem::take(&mut self.changes))?;
        if !self.retire.is_empty() {
            for path in self.retire.drain(..) {
                fs::remove_file(path).map_err(io)?;
            }
            store.sync()?;
        }
        Ok(())
    }
}

pub(super) fn replace(
    store: &FileStore,
    rows: &[(String, &[u8])],
    cancel: &dyn Fn() -> bool,
) -> Result<String, Error> {
    let mut batch = Relocations::default();
    let name = batch.stage(store, rows, cancel)?;
    batch.publish(store, cancel)?;
    Ok(name)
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
    /// Bytes written to locator pages, in addition to replacement pack lengths.
    pub locator_bytes: u64,
    /// Successful file syncs for replacement packs and locator pages.
    pub file_syncs: u64,
    /// Successful directory syncs on platforms supporting them.
    pub directory_syncs: u64,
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
    let mut store = FileStore::open(path)?;
    if apply {
        store.monitor = Some(std::sync::Arc::default());
    }
    if store.base.is_some() {
        return Err(Error::Unavailable);
    }
    let mut seen = Set::new();
    let mut batch = Relocations::default();
    let mut stats = PackCompaction::default();
    let mut consumed = 0;
    for name in names {
        consumed += 1;
        if cancel() {
            return Err(Error::Cancelled);
        }
        if seen.contains(name) {
            continue;
        }
        let Some(source) = Source::open(&store, name)? else {
            continue;
        };
        if source.id.is_none() {
            // Legacy ownership depends on the files visible at logical paths.
            batch.publish(&store, cancel)?;
        }
        let rows = source.live(&store, name)?;
        if rows.is_empty() {
            continue;
        }
        if let Some(id) = source.id {
            seen.insert(crate::digest_path("bundle-", &id, ""));
        }
        let size = 24 + rows.iter().map(|(_, data)| 80 + data.len()).sum::<usize>();
        if size < source.data.len() {
            if apply {
                if let Some(id) = source.id {
                    if batch.changes.len() + rows.len() > catalog::MAX {
                        batch.publish(&store, cancel)?;
                    }
                    batch.stage(&store, &rows, cancel)?;
                    batch
                        .retire
                        .push(store.root.join(crate::digest_path("bundle-", &id, "")));
                    if batch.retire.len() >= MAX_RELOCATIONS {
                        batch.publish(&store, cancel)?;
                    }
                } else {
                    replace(&store, &rows, cancel)?;
                }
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
    batch.publish(&store, cancel)?;
    let io = store
        .monitor
        .as_ref()
        .map(|m| m.snapshot())
        .unwrap_or_default();
    Ok(PackCompactionStep {
        consumed,
        report: stats,
        locator_bytes: io.locator_bytes,
        file_syncs: io.file_syncs,
        directory_syncs: io.directory_syncs,
    })
}

/// Replicate an intact, fully live pack into a dedicated trusted replica.
///
/// Only the object data is installed. The host publishes routing separately.
/// Every record in the selected blocks must be authorised for the destination.
///
/// # Errors
/// Rejects partial packs, invalid identities, damaged data and conflicting files.
pub fn replicate_pack(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    name: &str,
    cancel: impl Fn() -> bool,
) -> Result<(), Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    if !crate::engine::durable::content_name(name, "bundle-") {
        return Err(Error::Invalid);
    }
    let from = FileStore::open_readonly(source)?;
    let to = FileStore::open(destination)?;
    if from.root == to.root || from.base.is_some() || to.base.is_some() {
        return Err(Error::Invalid);
    }
    let pack = Source::open(&from, name)?.ok_or(Error::Unavailable)?;
    let rows = pack.live(&from, name)?;
    if rows.is_empty()
        || 24 + rows.iter().map(|(_, b)| 80 + b.len()).sum::<usize>() != pack.data.len()
    {
        return Err(Error::Expired);
    }
    let mut existing = Vec::new();
    for (n, bytes) in &rows {
        if to.contains(n)? {
            if to.get(n)?.as_slice() != *bytes {
                return Err(Error::Invalid);
            }
            existing.push(catalog::key(n)?);
        }
    }
    if existing.len() == rows.len()
        && let Some(other) = Source::open(&to, name)?
        && other.data == pack.data
    {
        return to.sync();
    }
    let mut changes = catalog::Changes::new();
    if to.install_pack(&rows, &mut changes, &cancel)? != name {
        return Err(Error::Invalid);
    }
    for key in existing {
        changes.remove(&key);
    }
    if cancel() {
        return Err(Error::Cancelled);
    }
    catalog::apply(&to, changes)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Storage;
    use crate::engine::durable::object;

    fn partial_packs(path: &Path) -> Result<[String; 3], Error> {
        let mut store = FileStore::open(path)?;
        store.begin_packed();
        let mut retired = Vec::new();
        for i in 0..COUNT * 3 {
            let data = i.to_le_bytes();
            let name = object(&data);
            store.create(&name, &data)?;
            if i % COUNT != 0 {
                retired.push(name);
            }
        }
        store.finish_objects(true)?;
        store.retire(&[], &retired)?;
        Ok(std::array::from_fn(|i| object(&(i * COUNT).to_le_bytes())))
    }

    #[test]
    fn batched_relocation_respects_limits_and_retries() -> Result<(), Error> {
        let dir = tempfile::tempdir().map_err(io)?;
        let path = dir.path();
        let live = partial_packs(path)?;
        let reader = FileStore::open_readonly(path)?;
        let _lease = reader.acquire_lease(1)?;
        let old = live
            .each_ref()
            .map(|key| reader.extent(key).expect("lookup").expect("extent").file());
        let names = [
            "ignored".to_owned(),
            old[0].clone(),
            live[0].clone(),
            old[1].clone(),
            live[2].clone(),
        ];
        let plan = compact_packs(path, &names, false, || false)?;
        assert_eq!((plan.packs, plan.members), (3, 3));
        let verify = || -> Result<(), Error> {
            for (i, key) in live.iter().enumerate() {
                assert_eq!(reader.get(key)?.as_slice(), (i * COUNT).to_le_bytes());
            }
            Ok(())
        };
        // Cancel with two new files already installed, before changing locators.
        let cancel = || {
            reader
                .list()
                .expect("list")
                .iter()
                .filter(|s| s.starts_with("bundle-"))
                .count()
                == 5
        };
        assert_eq!(
            compact_packs_step(path, &names, 2, cancel),
            Err(Error::Cancelled)
        );
        verify()?;
        assert_eq!(compact_packs(path, &names, false, || false)?, plan);
        let step = compact_packs_step(path, &names, 2, || false)?;
        assert_eq!((step.consumed, step.report.packs), (4, 2));
        // Two new files share one locator rewrite and a single retirement barrier.
        assert_eq!(step.file_syncs, 3);
        assert_eq!(
            step.locator_bytes,
            fs::metadata(path.join("locator-")).map_err(io)?.len()
        );
        #[cfg(unix)]
        assert_eq!(step.directory_syncs, 3);
        assert!(!path.join(&old[0]).exists() && !path.join(&old[1]).exists());
        assert!(path.join(&old[2]).exists());
        verify()?;
        let last = compact_packs(path, &names[step.consumed..], true, || false)?;
        assert_eq!(last.packs, 1);
        assert_eq!(step.report.after_bytes + last.after_bytes, plan.after_bytes);
        let retry = compact_packs_step(path, &names, 2, || false)?;
        assert_eq!(retry.consumed, names.len());
        assert_eq!(
            (
                retry.report.packs,
                retry.file_syncs,
                retry.directory_syncs,
                retry.locator_bytes
            ),
            (0, 0, 0, 0)
        );
        verify()
    }

    #[test]
    fn relocation_spans_locator_pages_and_batches() -> Result<(), Error> {
        let dir = tempfile::tempdir().map_err(io)?;
        let path = dir.path();
        let mut store = FileStore::open(path)?;
        store.begin_packed();
        let mut retired = Vec::new();
        let mut live = Vec::new();
        for i in 0..(catalog::MAX + 8 * COUNT) {
            let bytes = i.to_le_bytes();
            let key = object(&bytes);
            store.create(&key, &bytes)?;
            if i % COUNT == 0 {
                retired.push(key);
            } else {
                live.push(key);
            }
        }
        store.finish_objects(true)?;
        store.retire(&[], &retired)?;
        drop(store);
        let report = compact_packs(path, &live, true, || false)?;
        assert_eq!(report.packs, retired.len() as u64);
        assert_eq!(report.members, live.len() as u64);
        let reader = FileStore::open_readonly(path)?;
        for name in live {
            assert_eq!(object(&reader.get(&name)?), name);
        }
        assert_eq!(
            reader
                .list()?
                .iter()
                .filter(|n| n.starts_with("bundle-"))
                .count(),
            retired.len()
        );
        Ok(())
    }

    #[test]
    fn interrupted_batch_retirement_is_collectible() -> Result<(), Error> {
        let dir = tempfile::tempdir().map_err(io)?;
        let path = dir.path();
        let live = partial_packs(path)?;
        let store = FileStore::open(path)?;
        let mut batch = Relocations::default();
        for key in &live {
            let bytes = store.get(key)?;
            batch.stage(&store, &[(key.clone(), &bytes)], &|| false)?;
        }
        catalog::apply(&store, batch.changes)?;
        // Simulate losing the entire retirement list after locator publication.
        drop(store);
        assert_eq!(compact_packs(path, &live, true, || false)?.packs, 0);
        let mut store = FileStore::open(path)?;
        let count = |store: &FileStore| {
            store
                .list()
                .expect("list")
                .iter()
                .filter(|s| s.starts_with("bundle-"))
                .count()
        };
        assert_eq!(count(&store), 6);
        store.retire(&[], &[])?;
        assert_eq!(count(&store), 3);
        for key in live {
            assert_eq!(object(&store.get(&key)?), key);
        }
        Ok(())
    }

    #[test]
    fn interrupted_legacy_replacement_converges() -> Result<(), Error> {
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
        fs::copy(path.join(&names[0]), path.join(&names[1])).map_err(io)?;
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
