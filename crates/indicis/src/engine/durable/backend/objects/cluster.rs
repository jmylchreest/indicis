//! Move exact primary blocks into a bounded pack while keeping logical roots stable.
use super::{COUNT, Error, FileStore, MAX_BYTES, compact, directory, ranges};
use crate::{
    Key, Storage,
    engine::durable::{binary, decode_block, paged_root, unified},
};

/// Group the blocks containing selected hot keys into one portable pack.
///
/// Accept at most 32 keys, 256 KiB of encoded blocks and the caller's scan
/// budget. Blocks may contain other records. The result is a physical pack
/// name for replication. Collect and compact old packs separately.
///
/// # Errors
/// Fails for stale heads, missing keys, overlays, invalid blocks, exhausted
/// encoded scan bytes or cancellation. Retrying preserves the logical root.
pub fn cluster_keys(
    path: impl AsRef<std::path::Path>,
    expected: u64,
    keys: &[Key],
    mut scan_bytes: u64,
    cancel: impl Fn() -> bool,
) -> Result<String, Error> {
    if keys.is_empty() || keys.len() > COUNT || expected == 0 {
        return Err(Error::Invalid);
    }
    let store = FileStore::open(path)?;
    if store.base.is_some() {
        return Err(Error::Unavailable);
    }
    if ranges::latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let root = paged_root(&store, expected)?;
    let mut walk = ranges::LookupWalk::new(&root, keys, (0..keys.len()).collect())?;
    let mut selected = Vec::new();
    let mut found = vec![false; keys.len()];
    let mut total = 0;
    while let Some((dir, group)) = walk.next(&cancel, |id, name| {
        ranges::read_node(&root, &store, id, name)
    })? {
        let wanted = unified::wanted(keys, group);
        for block in directory::read_all(&store, &dir)? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            block.validate()?;
            if !block.binary {
                return Err(Error::Unavailable);
            }
            let len = store.size(&block.name)?;
            scan_bytes = scan_bytes.checked_sub(len).ok_or(Error::Limit)?;
            let encoded = store.get(&block.name)?;
            let raw = decode_block(&store, &block, encoded.clone())?;
            let page = binary::Page::open(&raw, block.count)?;
            let mut hit = false;
            for row in page.rows {
                if let Some(ids) = wanted.get(&(row.ns, row.id)) {
                    for &id in ids {
                        if std::mem::replace(&mut found[id], true) {
                            return Err(Error::Invalid);
                        }
                    }
                    hit = true;
                }
            }
            if hit {
                total += encoded.len();
                if total > MAX_BYTES {
                    return Err(Error::Limit);
                }
                selected.push((block.name, encoded));
            }
        }
    }
    if found.contains(&false) {
        return Err(Error::Invalid);
    }
    let rows: Vec<_> = selected
        .iter()
        .map(|(n, b)| (n.clone(), b.as_slice()))
        .collect();
    compact::replace(&store, &rows, &cancel)
}
