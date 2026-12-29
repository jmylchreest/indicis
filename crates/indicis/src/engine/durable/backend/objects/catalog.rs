//! Bounded copy-on-write radix pages map logical digests to immutable pack extents.
//! A reader can race a split or relocation. Publish children before replacing
//! the parent and retry the mapping when an old file has already been retired.
use super::{Error, File, FileStore, MAX_BYTES, Zeroizing, directory, fs, io, pack};
use crate::engine::durable::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::PathBuf,
};

const MAGIC: &[u8; 8] = b"ILOC0001";
const BRANCH: &[u8; 8] = b"IFAN0002";
pub(super) const MAX: usize = 2048;
const HEADER: usize = 8 + 257 * 2;
const WIDTH: usize = 73;
const PREFIX: [&str; 3] = ["block-", "dir-", "range-"];
pub(super) type Key = [u8; 33];
type Row = [u8; WIDTH];
pub(in crate::engine::durable::backend) type Changes = BTreeMap<Key, Option<Extent>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine::durable::backend) struct Extent {
    pub id: [u8; 32],
    pub start: u32,
    pub len: u32,
}
impl Extent {
    fn parse(row: &Row) -> Result<Self, Error> {
        let id = row[33..65].try_into().map_err(io)?;
        let start = u32::from_le_bytes(row[65..69].try_into().map_err(io)?);
        let len = u32::from_le_bytes(row[69..73].try_into().map_err(io)?);
        if start < 8 || u64::from(start) + u64::from(len) > MAX_BYTES as u64 + 8 {
            return Err(Error::Invalid);
        }
        Ok(Self { id, start, len })
    }
    pub fn file(self) -> String {
        crate::digest_path("bundle-", &self.id, "")
    }
    pub fn read(self, file: &File, key: &Key) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mut out = Zeroizing::new(vec![0; self.len as usize]);
        pack::read(file, u64::from(self.start), &mut out)?;
        if Sha256::digest(&out)[..] != key[..32] {
            return Err(Error::Invalid);
        }
        Ok(out)
    }
}
pub(in crate::engine::durable::backend) fn key(name: &str) -> Result<Key, Error> {
    let kind = PREFIX
        .iter()
        .position(|p| name.starts_with(p))
        .ok_or(Error::Invalid)?;
    let mut bytes = [0; 33];
    bytes[..32].copy_from_slice(&directory::parse_hex(&name[PREFIX[kind].len()..])?);
    bytes[32] = u8::try_from(kind).map_err(io)?;
    Ok(bytes)
}
fn name(k: &[u8]) -> Result<String, Error> {
    Ok(crate::digest_path(
        PREFIX.get(k[32] as usize).ok_or(Error::Invalid)?,
        &k[..32],
        "",
    ))
}
const fn digit(k: &[u8], n: usize) -> u8 {
    (k[n / 2] >> (4 * (1 - n % 2))) & 15
}
fn child(prefix: &str, d: u8) -> String {
    format!("{prefix}{d:x}")
}
fn path(store: &FileStore, prefix: &str) -> PathBuf {
    store.root.join(format!("locator-{prefix}"))
}

struct Page {
    branch: bool,
    data: Vec<u8>,
}
impl Page {
    fn load(store: &FileStore, prefix: &str) -> Result<Self, Error> {
        let file = match File::open(path(store, prefix)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && prefix.is_empty() => {
                return Ok(Self {
                    branch: false,
                    data: Vec::new(),
                });
            }
            Err(e) => return Err(io(e)),
        };
        let mut buf = Vec::with_capacity(
            usize::try_from(file.metadata().map_err(io)?.len())
                .map_err(io)?
                .min(MAX * WIDTH + HEADER + 33),
        );
        file.take((MAX * WIDTH + HEADER + 33) as u64)
            .read_to_end(&mut buf)
            .map_err(io)?;
        let branch = buf.starts_with(BRANCH) && prefix.len() < 64;
        if buf.len() < HEADER + 32
            || buf.len() > MAX * WIDTH + HEADER + 32
            || !(buf.len() - HEADER - 32).is_multiple_of(WIDTH)
            || (!branch && !buf.starts_with(MAGIC))
        {
            return Err(Error::Invalid);
        }
        let end = buf.len() - 32;
        if Sha256::digest(&buf[..end])[..] != buf[end..] {
            return Err(Error::Invalid);
        }
        buf.truncate(end);
        Ok(Self { branch, data: buf })
    }
}
fn rows(buf: &[u8]) -> &[Row] {
    buf.get(HEADER..).unwrap_or_default().as_chunks::<WIDTH>().0
}

pub(in crate::engine::durable::backend) fn lookup(
    store: &FileStore,
    k: &Key,
) -> Result<Option<Extent>, Error> {
    let mut prefix = String::new();
    // Lookup reads one fence table and only the selected run. A positive
    // result is always verified against the logical object digest. Editors
    // and collectors additionally validate the complete page checksum.
    loop {
        let f = match File::open(path(store, &prefix)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && prefix.is_empty() => {
                return Ok(None);
            }
            Err(e) => return Err(io(e)),
        };
        let mut header = [0; HEADER];
        (&f).read_exact(&mut header).map_err(io)?;
        let branch = &header[..8] == BRANCH && prefix.len() < 64;
        if !branch && &header[..8] != MAGIC {
            return Err(Error::Invalid);
        }
        let pos = 8 + 2 * usize::from(k[prefix.len() / 2]);
        let word = |i: usize| usize::from(u16::from_le_bytes([header[i], header[i + 1]]));
        let (lo, hi) = (word(pos), word(pos + 2));
        if hi < lo || hi > MAX {
            return Err(Error::Invalid);
        }
        if hi > lo {
            let mut buf = vec![0; (hi - lo) * WIDTH];
            pack::read(&f, (HEADER + lo * WIDTH) as u64, &mut buf)?;
            let table = buf.as_chunks::<WIDTH>().0;
            if let Ok(i) = table.binary_search_by(|r| r[..33].cmp(k)) {
                return Extent::parse(&table[i]).map(Some);
            }
        }
        if !branch {
            return Ok(None);
        }
        prefix = child(&prefix, digit(k, prefix.len()));
    }
}
fn write(store: &FileStore, prefix: &str, data: &[u8]) -> Result<(), Error> {
    let mut temp = super::ranges::staged_file(&store.root).map_err(io)?;
    temp.write_all(data).map_err(io)?;
    store.sync_file(temp.as_file(), "objects")?;
    temp.persist(path(store, prefix)).map_err(io)?;
    if let Some(m) = &store.monitor {
        m.count(data.len() as u64, |s| &mut s.locator_bytes);
    }
    Ok(())
}
fn save(
    store: &FileStore,
    prefix: &str,
    items: &[(Key, Extent)],
    branch: bool,
) -> Result<(), Error> {
    if items.len() > MAX {
        if prefix.len() >= 64 {
            return Err(Error::Invalid);
        }
        for d in 0..16 {
            let start = items.partition_point(|(k, _)| digit(k, prefix.len()) < d);
            let end = items.partition_point(|(k, _)| digit(k, prefix.len()) <= d);
            save(store, &child(prefix, d), &items[start..end], false)?;
        }
        store.sync()?;
        return save(store, prefix, &[], true);
    }
    let mut data = Vec::with_capacity(HEADER + 32 + WIDTH * items.len());
    data.extend(if branch { BRANCH } else { MAGIC });
    let mut n = 0usize;
    for d in 0..=256 {
        while n < items.len() && usize::from(items[n].0[prefix.len() / 2]) < d {
            n += 1;
        }
        data.extend(u16::try_from(n).map_err(io)?.to_le_bytes());
    }
    for (k, e) in items {
        data.extend(k);
        data.extend(e.id);
        data.extend(e.start.to_le_bytes());
        data.extend(e.len.to_le_bytes());
    }
    data.extend(Sha256::digest(&data));
    write(store, prefix, &data)
}
// A small checkpoint usually touches every child. Keep fresh names together
// at the parent and spill the busiest prefixes only when the page fills.
// Deletion and relocation must also reach children, since an interrupted
// spill can leave the same logical name at two levels.
fn edit(store: &FileStore, prefix: &str, changes: Changes, fresh: bool) -> Result<(), Error> {
    let page = Page::load(store, prefix)?;
    let mut all = BTreeMap::<Key, Extent>::new();
    for row in rows(&page.data) {
        all.insert(row[..33].try_into().map_err(io)?, Extent::parse(row)?);
    }
    let mut parts = BTreeMap::<u8, Changes>::new();
    let mut dirty = false;
    for (k, v) in changes {
        if page.branch && !fresh {
            dirty |= all.remove(&k).is_some();
            parts
                .entry(digit(&k, prefix.len()))
                .or_default()
                .insert(k, v);
        } else if let Some(e) = v {
            dirty |= all.insert(k, e) != Some(e);
        } else {
            dirty |= all.remove(&k).is_some();
        }
    }
    if page.branch && all.len() > MAX {
        let mut counts = [0usize; 16];
        for k in all.keys() {
            counts[usize::from(digit(k, prefix.len()))] += 1;
        }
        let mut order = std::array::from_fn::<_, 16, _>(|i| i);
        order.sort_unstable_by_key(|&d| std::cmp::Reverse(counts[d]));
        let mut retained = all.len();
        for d in order {
            if retained <= MAX {
                break;
            }
            parts.entry(u8::try_from(d).map_err(io)?).or_default();
            retained -= counts[d];
        }
        all.retain(|k, &mut e| {
            let Some(batch) = parts.get_mut(&digit(k, prefix.len())) else {
                return true;
            };
            batch.insert(*k, Some(e));
            false
        });
    }
    if !parts.is_empty() {
        for (d, part) in parts {
            edit(store, &child(prefix, d), part, fresh)?;
        }
        if dirty {
            // Children must survive a crash before their parent drops any entry.
            store.sync()?;
        }
    }
    if dirty {
        save(
            store,
            prefix,
            &all.into_iter().collect::<Vec<_>>(),
            page.branch,
        )?;
    }
    Ok(())
}
pub(in crate::engine::durable::backend) fn apply(
    store: &FileStore,
    changes: Changes,
) -> Result<(), Error> {
    if changes.is_empty() {
        return Ok(());
    }
    let _guard = store.catalog.lock().map_err(io)?;
    store.sync_directory("objects")?;
    edit(store, "", changes, store.staging_objects)?;
    #[cfg(test)]
    super::super::tests::interrupt("locator");
    store.sync_directory("objects")
}
fn visit(
    store: &FileStore,
    prefix: &str,
    f: &mut impl FnMut(&Row) -> Result<(), Error>,
) -> Result<(), Error> {
    let page = Page::load(store, prefix)?;
    for row in rows(&page.data) {
        f(row)?;
    }
    if page.branch {
        for d in 0..16 {
            visit(store, &child(prefix, d), f)?;
        }
    }
    Ok(())
}
pub(in crate::engine::durable::backend) fn list(
    store: &FileStore,
    out: &mut Vec<String>,
) -> Result<(), Error> {
    visit(store, "", &mut |row| {
        out.push(name(row)?);
        Ok(())
    })
}
pub(in crate::engine::durable::backend) fn sweep(store: &FileStore) -> Result<(), Error> {
    let mut live = BTreeSet::new();
    visit(store, "", &mut |row| {
        live.insert(Extent::parse(row)?.file());
        Ok(())
    })?;
    let mut removing = false;
    for item in fs::read_dir(&store.root).map_err(io)? {
        let item = item.map_err(io)?;
        let name = item.file_name();
        if let Some(s) = name.to_str()
            && s.strip_prefix("bundle-")
                .is_some_and(|id| directory::parse_hex(id).is_ok())
            && !live.contains(s)
        {
            if !removing {
                // Fence all prior mapping changes even after a failed directory sync.
                store.sync()?;
                removing = true;
            }
            fs::remove_file(item.path()).map_err(io)?;
        }
    }
    if removing {
        store.sync()?;
    }
    Ok(())
}
