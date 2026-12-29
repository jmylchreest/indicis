//! Segments are immutable. The existing edit marker remains the writer fence
//! so earlier binaries reject a segmented log instead of ignoring it.
use super::super::{Database, Options, PageOptions, PagedReader, Request, Results};
use super::{
    Changes, Digest, Error, FileStore, LOG, LogBuffer, Map, PENDING, Path, Publication, Sha256,
    Storage, Zeroizing, apply_locked, generation, latest, read_log, replace_log, validate_edits,
};

pub(super) const MAGIC: &[u8] = b"IWAL0001";
const HEADER: usize = 80;
/// Admission limits for the current checkpoint interval.
#[derive(Clone, Copy)]
pub struct WalBudget {
    /// Combined encoded payload bytes for all pending batches.
    pub bytes: u64,
    /// Bound both descriptor size and the number of files to replay.
    pub batches: usize,
}
/// Durable acknowledgement. One checkpoint publishes all pending batches.
#[derive(serde::Serialize)]
pub struct WalReceipt {
    /// Reserved generation, still invisible to normal searches.
    pub generation: u64,
    /// Total live log payload bytes.
    pub bytes: u64,
    /// Number of ordered batches.
    pub batches: usize,
}

pub(super) const A: &str = "checkpoint-a-v1";
pub(super) const B: &str = "checkpoint-b-v1";
fn name(log: &str, digest: &[u8]) -> String {
    crate::digest_path(
        match log {
            A => "wal-a-",
            B => "wal-b-",
            _ => "wal-",
        },
        digest,
        "",
    )
}
fn descriptor(data: &[u8]) -> Result<(&[u8], u64, &[u8]), Error> {
    if data.len() < HEADER + 32
        || !(data.len() - HEADER).is_multiple_of(32)
        || !data.starts_with(MAGIC)
        || Sha256::digest(&data[40..])[..] != data[8..40]
    {
        return Err(Error::Invalid);
    }
    Ok((
        &data[40..72],
        u64::from_le_bytes(data[72..80].try_into().map_err(|_| Error::Invalid)?),
        &data[HEADER..],
    ))
}

/// Append one immutable batch to a v4 plaintext store.
///
/// Checkpoint with [`crate::recover_ranges`] when the budget is reached.
/// Use a single ordered producer. Inspect pending state after uncertain I/O.
/// # Errors
/// Rejects a stale generation, invalid records, exhausted budgets, conflicting
/// journal modes, cancellation and storage errors.
pub fn append_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    changes: &Changes,
    budget: WalBudget,
    cancel: impl Fn() -> bool,
) -> Result<WalReceipt, Error> {
    let mut store = FileStore::lock_for_recovery(path.as_ref())?;
    if expected == 0 || latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let generation_next = expected.checked_add(1).ok_or(Error::Limit)?;
    if store.contains(PENDING)? {
        return Err(Error::Cancelled);
    }
    let root = store.get(&generation(expected))?;
    let head = super::super::decode_root(&root, expected)?;
    if head.version != 4 || store.base.is_some() {
        return Err(Error::Unavailable);
    }
    validate_edits(&head.weights, changes, &cancel)?;
    let base = Sha256::digest(root.as_slice());
    append_locked(
        &mut store,
        LOG,
        generation_next,
        &base.into(),
        Input::Append(changes),
        budget,
        &cancel,
    )
}

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Append(&'a Changes),
    Promote(&'a Changes),
}

pub(super) fn append_locked(
    store: &mut FileStore,
    log: &str,
    generation_next: u64,
    base: &[u8; 32],
    input: Input<'_>,
    budget: WalBudget,
    cancel: &dyn Fn() -> bool,
) -> Result<WalReceipt, Error> {
    let exists = store.contains(log)?;
    let mut header = Zeroizing::new(vec![0; HEADER]);
    header[..8].copy_from_slice(MAGIC);
    header[40..72].copy_from_slice(base);
    let mut bytes = 0;
    let merged;
    let changes = match input {
        Input::Promote(batch) => {
            // The complete old journal remains reachable until both the
            // merged segment and its replacement descriptor have been synced.
            let prior = super::decode_inline(&store.get(log)?, base)?;
            merged = super::coalesce(prior, batch);
            &merged
        }
        Input::Append(batch) => {
            if exists {
                let prior = store.get(log)?;
                if !prior.starts_with(MAGIC) {
                    return Err(Error::Cancelled);
                }
                let (binding, total, entries) = descriptor(&prior)?;
                if binding != base.as_slice() {
                    return Err(Error::Expired);
                }
                bytes = total;
                header.extend_from_slice(entries);
            }
            batch
        }
    };
    let batches = (header.len() - HEADER) / 32 + 1;
    if batches > budget.batches || (header.len() + 32) as u64 > super::super::LIMIT {
        return Err(Error::Limit);
    }
    let mut payload = Zeroizing::new(Vec::new());
    super::encoding::write_changes(LogBuffer(&mut payload), changes, None)?;
    bytes = bytes
        .checked_add(payload.len() as u64)
        .filter(|&n| n <= budget.bytes)
        .ok_or(Error::Limit)?;
    let id = Sha256::digest(payload.as_slice());
    header.extend_from_slice(&id);
    header[72..80].copy_from_slice(&bytes.to_le_bytes());
    let checksum = Sha256::digest(&header[40..]);
    header[8..40].copy_from_slice(&checksum);
    if cancel() {
        return Err(Error::Cancelled);
    }
    let start = store.clock();
    let key = name(log, &id);
    let installed = match store.create(&key, &payload) {
        Ok(()) => payload.len(),
        Err(Error::AlreadyExists) if store.get(&key)?.as_slice() == payload.as_slice() => {
            store.sync()?;
            0
        }
        Err(e) => return Err(e),
    };
    if exists {
        replace_log(store, log, &header, cancel)?;
    } else {
        store.create(log, &header)?;
    }
    if let Some((m, at)) = start {
        m.logged(
            generation_next,
            at,
            1 + u64::from(installed > 0),
            header.len() + installed,
        );
    }
    Ok(WalReceipt {
        generation: generation_next,
        bytes,
        batches,
    })
}

pub(super) fn replay(
    store: &FileStore,
    root: &[u8],
    data: &[u8],
    cancel: &dyn Fn() -> bool,
) -> Result<Changes, Error> {
    replay_from(store, LOG, &super::log_base(root), data, cancel)
}

pub(super) fn replay_from(
    store: &FileStore,
    log: &str,
    binding: &[u8; 32],
    data: &[u8],
    cancel: &dyn Fn() -> bool,
) -> Result<Changes, Error> {
    if matches!(log, A | B) && !data.starts_with(MAGIC) {
        if cancel() {
            return Err(Error::Cancelled);
        }
        return super::decode_inline(data, binding);
    }
    let (base, mut remaining, entries) = descriptor(data)?;
    if base != binding {
        return Err(Error::Expired);
    }
    let mut state = Map::new();
    for id in entries.as_chunks::<32>().0 {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let raw = store.get(&name(log, id))?;
        remaining = remaining
            .checked_sub(raw.len() as u64)
            .ok_or(Error::Invalid)?;
        if Sha256::digest(raw.as_slice()).as_slice() != id {
            return Err(Error::Invalid);
        }
        let batch = super::encoding::read_changes(&raw, None)?;
        for row in batch.records {
            state.insert((row.namespace.clone(), row.id.clone()), Some(row));
        }
        for key in batch.delete {
            state.insert((key.namespace, key.id), None);
        }
    }
    if remaining != 0 {
        return Err(Error::Invalid);
    }
    let mut out = Changes::default();
    for ((namespace, id), row) in state {
        if let Some(row) = row {
            out.records.push(row);
        } else {
            out.delete.push(crate::Key { namespace, id });
        }
    }
    Ok(out)
}

// Only after durable publication. The staged root stays in place until
// remove syncs the descriptor and segment unlinks together. After a crash
// any surviving descriptor can be retired without reading its payloads.
// Unreferenced segments are safe for generation collection.
pub(super) fn retire(store: &mut FileStore, log: &str, data: &[u8]) -> Result<(), Error> {
    unlink_segments(store, log, data)?;
    store.remove(log)
}
pub(super) fn unlink_segments(store: &FileStore, log: &str, data: &[u8]) -> Result<(), Error> {
    if data.starts_with(MAGIC) {
        for id in descriptor(data)?.2.as_chunks::<32>().0 {
            let key = name(log, id);
            if store.contains(&key)? {
                std::fs::remove_file(store.path(&key)?).map_err(|_| Error::Unavailable)?;
            }
        }
    }
    Ok(())
}

/// Rank unpublished edits together with their base under the writer lease.
///
/// Rewrites touched paths privately and runs the ordinary authorisation and
/// scoring pipeline. The returned generation is provisional. Do not cache it.
/// # Errors
/// Rejects stale heads, missing edits, unsupported queries and storage errors.
pub fn search_pending_ranges(
    path: impl AsRef<Path>,
    expected: u64,
    q: &Request,
    options: PageOptions,
    allow: impl Fn(&str, &str) -> bool,
    cancel: impl Fn() -> bool,
) -> Result<Results, Error> {
    let store = FileStore::lock_for_recovery(path.as_ref())?;
    if expected == 0 || latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let next = expected.checked_add(1).ok_or(Error::Limit)?;
    let root = if store.contains(PENDING)? {
        super::super::parse_root(&store.get(PENDING)?)?
    } else {
        if !store.contains(LOG)? {
            return Err(Error::Unavailable);
        }
        let edits = read_log(&store, &store.get(&generation(expected))?, &cancel)?;
        let mut preview = None;
        apply_locked(
            store.share()?,
            expected,
            next,
            edits,
            Publication::Preview,
            &cancel,
            |_, head| {
                preview = Some(head.clone());
                Ok(())
            },
        )?;
        preview.ok_or(Error::Invalid)?
    };
    if root.generation != next || root.version != 4 {
        return Err(Error::Expired);
    }
    let db = Database::from_manifest(store, root, Options::default());
    PagedReader::from_database(db, options).search_until(q, allow, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_promotion_preserves_receipt() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        let mut store = FileStore::open(dir.path())?;
        let base = [7; 32];
        let prior = Changes {
            records: vec![crate::Record::new("n", "1", "accepted")],
            delete: vec![],
        };
        let remove = Changes {
            records: vec![],
            delete: vec![crate::Key {
                namespace: "n".into(),
                id: "1".into(),
            }],
        };
        super::super::write_log(&mut store, base, &prior, false, LOG, &|| false)?;
        let budget = WalBudget {
            batches: 8,
            bytes: 65536,
        };
        let segment = dir.path().join(name(
            LOG,
            &Sha256::digest(serde_json::to_vec(&remove).expect("payload")),
        ));
        assert!(matches!(
            append_locked(
                &mut store,
                LOG,
                2,
                &base,
                Input::Promote(&remove),
                budget,
                &|| segment.exists()
            ),
            Err(Error::Cancelled)
        ));
        assert!(segment.exists());
        let retained = super::super::decode_inline(&store.get(LOG)?, &base)?;
        assert_eq!(retained.records[0].text, "accepted");
        append_locked(
            &mut store,
            LOG,
            2,
            &base,
            Input::Promote(&remove),
            budget,
            &|| false,
        )?;
        let replayed = replay_from(&store, LOG, &base, &store.get(LOG)?, &|| false)?;
        assert!(replayed.records.is_empty());
        assert_eq!(replayed.delete[0].id, "1");
        Ok(())
    }

    #[test]
    fn raw_segments_and_inline_updates_survive_reopen() -> Result<(), Error> {
        use crate::{Weights, extend_ranges, import_stream, pending_edits, recover_ranges};
        let dir = tempfile::tempdir().expect("store");
        let tmp = tempfile::tempdir().expect("scratch");
        let p = dir.path();
        let edits = |data: &[u8]| {
            let mut row = crate::Record::new("n", "id", "value");
            row.blobs.insert("raw".into(), data.to_vec());
            Changes {
                records: vec![row],
                delete: vec![],
            }
        };
        import_stream(
            p,
            Weights::default(),
            [Ok(crate::Record::new("n", "id", "old"))],
            tmp.path(),
            || false,
        )?;
        let older = edits(&[0, 255]);
        let newer = edits(&[0, 128, 254]);
        let text = Changes {
            records: vec![crate::Record::new("n", "id", "no blob")],
            delete: vec![],
        };
        for (generation, segmented) in [(1, false), (2, true)] {
            let mut bytes = 0;
            for batch in [&older, &text, &newer] {
                if segmented {
                    bytes += super::super::encoding::changes_size(batch, 4096)? as u64;
                    let mut budget = WalBudget {
                        bytes: bytes - 1,
                        batches: 3,
                    };
                    assert!(matches!(
                        append_ranges(p, generation, batch, budget, || false),
                        Err(Error::Limit)
                    ));
                    budget.bytes = bytes;
                    assert_eq!(
                        append_ranges(p, generation, batch, budget, || false)?.bytes,
                        bytes
                    );
                } else {
                    assert_eq!(
                        extend_ranges(p, generation, batch, || false)?,
                        generation + 1
                    );
                }
                let pending = pending_edits(p, generation)?;
                assert_eq!(
                    pending.lookup("n", "id").flatten().expect("present").blobs,
                    batch.records[0].blobs
                );
            }
            assert_eq!(recover_ranges(p, || true), Err(Error::Cancelled));
            assert_eq!(recover_ranges(p, || false)?, generation + 1);
            let mut db = Database::open(FileStore::open(p)?, Options::default())?;
            assert_eq!(
                db.walk_records(
                    generation + 1,
                    || false,
                    |r| {
                        assert_eq!(r.blobs, newer.records[0].blobs);
                        Ok(())
                    }
                )?,
                1
            );
        }
        Ok(())
    }
}
