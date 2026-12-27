//! Optional immutable candidate lists. The digest covers the resolved root,
//! field specification and ordered entries. Only conjunctive predicates qualify.
use super::{Digest, Error, FileStore, Map, Set, Sha256, Storage, generation, pack, routing};
use crate::{Filter, external::Sort};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

/// An exact keyword, an inclusive numeric range, or their conjunction.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondaryFields {
    /// Keyword field, or empty for a numeric index.
    pub keyword: String,
    /// Numeric field, or empty for a keyword index.
    pub numeric: String,
}
fn io<T>(_: T) -> Error {
    Error::Unavailable
}
fn term(value: &str) -> u64 {
    routing::hash("", value)
}
fn binding(store: &impl Storage, n: u64, fields: &SecondaryFields) -> Result<Sha256, Error> {
    if fields.keyword.is_empty() && fields.numeric.is_empty() {
        return Err(Error::Invalid);
    }
    let mut h = Sha256::new();
    h.update(b"ISEC001");
    h.update(Sha256::digest(store.get(&generation(n))?.as_slice()));
    h.update(serde_json::to_vec(fields).map_err(io)?);
    Ok(h)
}
const WIDTH: u64 = 28;
type Entry = (u64, i64, u64, u32);

/// Build an immutable secondary file for the current v4 generation. Authenticate
/// the returned digest together with the field specification before attaching.
/// # Errors
/// Rejects stale generations, invalid data, cancellation and I/O failures.
pub fn build_secondary(
    path: &Path,
    destination: &Path,
    expected: u64,
    fields: &SecondaryFields,
    cancel: impl Fn() -> bool,
) -> Result<String, Error> {
    let store = FileStore::open(path)?;
    if store.latest_generation()? != expected {
        return Err(Error::Expired);
    }
    let mut hash = binding(&store, expected, fields)?;
    let head = super::paged_root(&store, expected)?;
    if head.version != 4 {
        return Err(Error::Unavailable);
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut sort = Sort::<Entry>::new(parent);

    // A posting ordinal is local to its authenticated leaf. Never expand
    // the complete routing tree just to recover physical row order.
    for item in super::ranges::leaves_for(&head, &store, &cancel, None) {
        let leaf = item?;
        let mut doc = 0_u32;
        for block in super::directory::read_all(&store, &leaf.directory)? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            block.validate()?;
            if !block.binary {
                return Err(Error::Unavailable);
            }
            let data = super::read_block(&store, &block)?;
            for r in super::decode(&data, &block)? {
                head.weights.check_record(&r)?;
                if !super::ranges::belongs(leaf.id, routing::hash(&r.namespace, &r.id)) {
                    return Err(Error::Invalid);
                }
                index_row(&mut sort, fields, &r, leaf.id, doc, &cancel)?;
                doc = doc.checked_add(1).ok_or(Error::Limit)?;
            }
        }
        if doc as usize != leaf.directory.rows {
            return Err(Error::Invalid);
        }
    }
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
    let mut writer = std::io::BufWriter::new(&mut file);
    let mut prior = None;
    for entry in sort.ordered()? {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let row = entry?;
        if prior == Some(row) {
            continue;
        }
        prior = Some(row);
        let (key, value, leaf, id) = row;
        let mut bytes = [0; 28];
        bytes[..8].copy_from_slice(&key.to_le_bytes());
        bytes[8..16].copy_from_slice(&value.to_le_bytes());
        bytes[16..24].copy_from_slice(&leaf.to_le_bytes());
        bytes[24..].copy_from_slice(&id.to_le_bytes());
        hash.update(bytes);
        writer.write_all(&bytes).map_err(io)?;
    }
    writer.flush().map_err(io)?;
    drop(writer);
    file.as_file().sync_all().map_err(io)?;
    if cancel() {
        return Err(Error::Cancelled);
    }
    file.persist_noclobber(destination).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::AlreadyExists
        } else {
            Error::Unavailable
        }
    })?;
    #[cfg(unix)]
    File::open(parent).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(crate::digest_path("", &hash.finalize(), ""))
}

pub(super) struct Secondary {
    file: File,
    fields: SecondaryFields,
    count: u64,
}
pub(super) struct Selection {
    pub docs: Map<u64, Vec<u32>>,
    pub paths: Set<u64>,
    pub bytes: usize,
}
fn required<T>(filter: &Filter, test: &impl Fn(&Filter) -> Option<T>) -> Option<T> {
    if let Filter::All(parts) = filter {
        parts.iter().find_map(|p| required(p, test))
    } else {
        test(filter)
    }
}
impl Secondary {
    pub(super) fn open(
        store: &impl Storage,
        n: u64,
        path: &Path,
        fields: SecondaryFields,
        digest: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<Self, Error> {
        let mut hash = binding(store, n, &fields)?;
        let mut file = File::open(path).map_err(io)?;
        let meta = file.metadata().map_err(io)?;
        if !meta.is_file() {
            return Err(Error::Invalid);
        }
        let len = meta.len();
        if !len.is_multiple_of(WIDTH) {
            return Err(Error::Invalid);
        }
        let mut buf = vec![0; 65536];
        loop {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let size = file.read(&mut buf).map_err(io)?;
            if size == 0 {
                break;
            }
            hash.update(&buf[..size]);
        }
        if crate::digest_path("", &hash.finalize(), "") != digest {
            return Err(Error::Invalid);
        }
        Ok(Self {
            file,
            fields,
            count: len / WIDTH,
        })
    }
    fn read(&self, pos: u64) -> Result<Entry, Error> {
        let mut b = [0; 28];
        pack::read(&self.file, pos * WIDTH, &mut b)?;
        Ok((
            u64::from_le_bytes(b[..8].try_into().map_err(io)?),
            i64::from_le_bytes(b[8..16].try_into().map_err(io)?),
            u64::from_le_bytes(b[16..24].try_into().map_err(io)?),
            u32::from_le_bytes(b[24..].try_into().map_err(io)?),
        ))
    }
    fn bounds(&self, q: &Filter) -> Option<(u64, i64, i64)> {
        let key = if self.fields.keyword.is_empty() {
            0
        } else {
            required(q, &|f| match f {
                Filter::Eq(k, v) if k == &self.fields.keyword => Some(term(v)),
                _ => None,
            })?
        };
        let (a, b) = if self.fields.numeric.is_empty() {
            (0, 0)
        } else {
            required(q, &|f| match f {
                Filter::Range(k, a, b) if k == &self.fields.numeric => Some((*a, *b)),
                _ => None,
            })?
        };
        Some((key, a, b))
    }
    pub(super) fn select(
        &self,
        filter: &Filter,
        budget: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Selection>, Error> {
        let Some((key, lower, upper)) = self.bounds(filter) else {
            return Ok(None);
        };
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (k, v, ..) = self.read(mid)?;
            if (k, v) < (key, lower) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut out = Selection {
            docs: Map::new(),
            paths: Set::new(),
            bytes: 0,
        };
        for i in lo..self.count {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (k, v, slot, id) = self.read(i)?;
            if k != key || v > upper {
                break;
            }
            if !out.docs.contains_key(&slot) {
                out.bytes += 192;
                let mut next = Some(slot);
                while let Some(node) = next {
                    if !out.paths.insert(node) {
                        break;
                    }
                    out.bytes += 64;
                    next = routing::parent(node);
                }
            }
            out.bytes += 16;
            if out.bytes > budget {
                return Ok(None);
            }
            out.docs.entry(slot).or_default().push(id);
        }
        for ids in out.docs.values_mut() {
            ids.sort_unstable();
            ids.dedup();
        }
        Ok(Some(out))
    }
}

fn index_row(
    sort: &mut Sort<'_, Entry>,
    fields: &SecondaryFields,
    r: &crate::Record,
    slot: u64,
    doc: u32,
    cancel: &impl Fn() -> bool,
) -> Result<(), Error> {
    let mut add = |key| {
        if fields.numeric.is_empty() {
            sort.push((key, 0, slot, doc), 0)?;
        } else {
            for number in super::super::Row::from(r).measurements(&fields.numeric) {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                sort.push((key, number, slot, doc), 0)?;
            }
        }
        Ok::<_, Error>(())
    };
    let field = &fields.keyword;
    if field.is_empty() {
        add(0)?;
    } else if field == "text" {
        add(term(&r.text))?;
    } else {
        if let Some(value) = r.fields.get(field) {
            add(term(value))?;
        }
        for value in r.tags.get(field).into_iter().flatten() {
            add(term(value))?;
        }
    }

    Ok(())
}
