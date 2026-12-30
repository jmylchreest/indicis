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
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondaryFields {
    /// Keyword field, or empty for a numeric index.
    pub keyword: String,
    /// Numeric field, or empty for a keyword index.
    pub numeric: String,
}
impl SecondaryFields {
    /// A direct primary key locator. Hash collisions are resolved against the
    /// original authorised namespace and ID after loading candidate pages.
    #[must_use]
    pub const fn keys() -> Self {
        Self {
            keyword: String::new(),
            numeric: String::new(),
        }
    }
    pub(super) const fn primary(&self) -> bool {
        self.keyword.is_empty() && self.numeric.is_empty()
    }
}
fn io<T>(_: T) -> Error {
    Error::Unavailable
}
fn term(value: &str) -> u64 {
    routing::hash("", value)
}
fn binding(root: &[u8], fields: &SecondaryFields) -> Result<Sha256, Error> {
    let mut h = Sha256::new();
    h.update(b"ISEC001");
    h.update(Sha256::digest(root));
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
    let head = super::paged_root(&store, expected)?;
    build(
        &store,
        &head,
        &store.get(&generation(expected))?,
        destination,
        fields,
        None,
        &cancel,
    )
}

/// One immutable output for a coordinated commit. Supply a trusted prior file
/// and digest to reuse postings under unchanged routing roots.
pub struct IndexOutput<'a> {
    /// Fresh destination, outside the data directory.
    pub destination: &'a Path,
    /// Fields to index.
    pub fields: &'a SecondaryFields,
    /// Optional file and trusted digest for the expected generation.
    pub previous: Option<(&'a Path, &'a str)>,
}

pub(super) fn stage(
    store: &FileStore,
    head: &super::Manifest,
    outputs: &[IndexOutput<'_>],
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<String>, Error> {
    let bytes = super::encode_root(head)?;
    let old = super::paged_root(store, head.generation - 1)?;
    outputs
        .iter()
        .map(|output| {
            let previous = output
                .previous
                .map(|(path, digest)| {
                    Secondary::open(
                        store,
                        old.generation,
                        path,
                        output.fields.clone(),
                        digest,
                        cancel,
                    )
                })
                .transpose()?;
            build(
                store,
                head,
                &bytes,
                output.destination,
                output.fields,
                previous.map(|index| (index, &old)),
                cancel,
            )
        })
        .collect()
}

fn build(
    store: &FileStore,
    head: &super::Manifest,
    root: &[u8],
    destination: &Path,
    fields: &SecondaryFields,
    previous: Option<(Secondary, &super::Manifest)>,
    cancel: &dyn Fn() -> bool,
) -> Result<String, Error> {
    let mut hash = binding(root, fields)?;
    if head.version != 4 {
        return Err(Error::Unavailable);
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // A sidecar named commit-N or pending-edits-v1 in the store could
    // otherwise become visible as storage metadata before publication.
    if parent.canonicalize().map_err(io)? == store.root {
        return Err(Error::Invalid);
    }
    let mut sort = Sort::<Entry>::new(parent);

    // A posting ordinal is local to its authenticated leaf. Never expand
    // the complete routing tree just to recover physical row order.
    let mut reused = Set::new();
    if let Some((index, old)) = previous {
        for (&id, name) in &head.ranges {
            if old.ranges.get(&id) == Some(name) {
                reused.insert(id);
            }
        }
        index.visit(0, index.count, cancel, |row| {
            if reused.contains(&(row.2 & 31)) {
                sort.push(row, 0)?;
            }
            Ok(true)
        })?;
    }
    for item in head
        .ranges
        .keys()
        .filter(|id| !reused.contains(*id))
        .flat_map(|id| super::ranges::leaves_for(head, store, cancel, Some(*id)))
    {
        let leaf = item?;
        let mut doc = 0_u32;
        for block in super::directory::read_all(store, &leaf.directory)? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            block.validate()?;
            if !block.binary {
                return Err(Error::Unavailable);
            }
            let data = super::read_block(store, &block)?;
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
    crate::install::new_file(file, destination).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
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
    pub(super) fields: SecondaryFields,
    count: u64,
}
pub(super) struct Selection {
    pub covering: bool,
    pub docs: Map<u64, Vec<u32>>,
    pub paths: Set<u64>,
    pub bytes: usize,
}
pub(super) fn required<T>(filter: &Filter, test: &impl Fn(&Filter) -> Option<T>) -> Option<T> {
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
        Self::verified(&store.get(&generation(n))?, path, fields, digest, &cancel)
    }
    fn verified(
        root: &[u8],
        path: &Path,
        fields: SecondaryFields,
        digest: &str,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self, Error> {
        let mut hash = binding(root, &fields)?;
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
        Self::decode(&b)
    }
    fn decode(b: &[u8]) -> Result<Entry, Error> {
        Ok((
            u64::from_le_bytes(b[..8].try_into().map_err(io)?),
            i64::from_le_bytes(b[8..16].try_into().map_err(io)?),
            u64::from_le_bytes(b[16..24].try_into().map_err(io)?),
            u32::from_le_bytes(b[24..].try_into().map_err(io)?),
        ))
    }
    pub(super) fn positions<'a>(
        &self,
        keys: impl Iterator<Item = (&'a str, &'a str)>,
        cancel: &dyn Fn() -> bool,
        traffic: &mut u64,
    ) -> Result<Vec<u32>, Error> {
        let mut docs = Vec::new();
        for (namespace, id) in keys {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let key = routing::hash(namespace, id);
            let start = self.boundary_counted(key, 0, false, traffic)?;
            let mut at = start;
            while at < self.count {
                let (k, _, _, row) = self.read(at)?;
                *traffic = traffic.saturating_add(WIDTH);
                if k != key {
                    break;
                }
                docs.push(row);
                at += 1;
            }
        }
        docs.sort_unstable();
        docs.dedup();
        Ok(docs)
    }
    fn bounds(&self, q: &Filter) -> Option<(u64, i64, i64)> {
        if self.fields.primary() {
            return None;
        }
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
    fn visit(
        &self,
        mut start: u64,
        end: u64,
        cancel: &dyn Fn() -> bool,
        mut f: impl FnMut(Entry) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let mut buf = [0; 28 * 256];
        while start < end {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let n = (end - start).min(256);
            let slice = &mut buf[..usize::try_from(n * WIDTH).map_err(io)?];
            pack::read(&self.file, start * WIDTH, slice)?;
            for chunk in slice.as_chunks::<28>().0 {
                if !f(Self::decode(chunk)?)? {
                    return Ok(());
                }
            }
            start += n;
        }
        Ok(())
    }
    fn boundary(&self, key: u64, value: i64, inclusive: bool) -> Result<u64, Error> {
        self.boundary_counted(key, value, inclusive, &mut 0)
    }
    fn boundary_counted(
        &self,
        key: u64,
        value: i64,
        inclusive: bool,
        traffic: &mut u64,
    ) -> Result<u64, Error> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (k, v, ..) = self.read(mid)?;
            *traffic = traffic.saturating_add(WIDTH);
            if (k, v) < (key, value) || (inclusive && (k, v) == (key, value)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}

pub(super) struct Attached {
    pub fields: SecondaryFields,
    pub parts: Map<u64, Secondary>,
    pub directory: Option<std::path::PathBuf>,
    roots: Map<u64, String>,
}
impl Attached {
    // Only retain handles verified against exactly the same immutable subtree.
    // On failure the caller discards the entire attachment.
    pub fn refresh(&mut self, head: &super::Manifest) -> Result<(), Error> {
        let dir = self.directory.as_ref().ok_or(Error::Unavailable)?;
        if head.version != 4 {
            return Err(Error::Unavailable);
        }
        self.parts.retain(|id, _| head.ranges.contains_key(id));
        for (&id, name) in &head.ranges {
            if self.roots.get(&id) != Some(name) {
                let path = shard(dir, name, &self.fields)?;
                self.parts
                    .insert(id, open_part(&path, name, self.fields.clone(), &|| false)?);
            }
        }
        self.roots.clone_from(&head.ranges);
        Ok(())
    }

    pub fn single(index: Secondary) -> Self {
        Self {
            fields: index.fields.clone(),
            parts: Map::from([(0, index)]),
            directory: None,
            roots: Map::new(),
        }
    }
    pub fn positions<'a>(
        &self,
        keys: impl Iterator<Item = (&'a str, &'a str)>,
        cancel: &dyn Fn() -> bool,
        traffic: &mut u64,
    ) -> Result<Vec<u32>, Error> {
        let mut iter = keys.peekable();
        let Some(&(ns, id)) = iter.peek() else {
            return Ok(Vec::new());
        };
        let part = if self.directory.is_some() {
            routing::hash(ns, id) & 31
        } else {
            0
        };
        self.parts
            .get(&part)
            .ok_or(Error::Invalid)?
            .positions(iter, cancel, traffic)
    }
}
pub(super) fn select(
    indexes: &[Attached],
    cover: Option<&super::CoverReader>,
    filter: &Filter,
    budget: usize,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<Selection>, Error> {
    let mut best = None;
    for index in indexes {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let Some((key, lower, upper)) = index.parts.values().next().and_then(|i| i.bounds(filter))
        else {
            continue;
        };
        let mut spans = Vec::new();
        let mut total = 0u64;
        for part in index.parts.values() {
            let lo = part.boundary(key, lower, false)?;
            let hi = part.boundary(key, upper, true)?;
            total = total.saturating_add(hi.saturating_sub(lo));
            if hi > lo {
                spans.push((part, lo, hi));
            }
        }
        if best.as_ref().is_none_or(|(n, _)| total < *n) {
            best = Some((total, spans));
        }
        if total == 0 {
            break;
        }
    }
    let mut out = Selection {
        covering: false,
        docs: Map::new(),
        paths: Set::new(),
        bytes: 0,
    };
    // Each cover hit requires a second binary search in the locator. Prefer
    // sequential field postings for comparable spans, and scans for broad joins.
    if let Some(cover) = cover
        && let Some(locator) = indexes.iter().find(|idx| idx.fields.primary())
        && let Some(span) = cover.span(filter)?
    {
        let count = span.end.saturating_sub(span.start);
        let rows = locator.parts.values().map(|p| p.count).sum::<u64>();
        let cost = count.saturating_mul(16);
        if cost <= rows
            && cost <= best.as_ref().map_or(u64::MAX, |(n, _)| *n)
            && cost <= budget as u64
        {
            out.covering = true;
            for i in span {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                let hash = cover.identity(i)?;
                let part = if locator.directory.is_some() {
                    hash & 31
                } else {
                    0
                };
                let index = locator.parts.get(&part).ok_or(Error::Invalid)?;
                let start = index.boundary(hash, 0, false)?;
                let end = index.boundary(hash, 0, true)?;
                if start == end {
                    return Err(Error::Invalid);
                }
                index.visit(start, end, cancel, |(_, _, slot, id)| {
                    Ok(out.add(slot, id, budget))
                })?;
                if out.bytes > budget {
                    return Ok(None);
                }
            }
            return Ok(Some(out.sorted()));
        }
    }
    let Some((total, spans)) = best else {
        return Ok(None);
    };
    if total.saturating_mul(16) > budget as u64 {
        return Ok(None);
    }
    for (index, lo, hi) in spans {
        index.visit(lo, hi, cancel, |(_, _, slot, id)| {
            Ok(out.add(slot, id, budget))
        })?;
        if out.bytes > budget {
            return Ok(None);
        }
    }
    Ok(Some(out.sorted()))
}
impl Selection {
    fn add(&mut self, slot: u64, id: u32, budget: usize) -> bool {
        if !self.docs.contains_key(&slot) {
            self.bytes += 192;
            let mut next = Some(slot);
            while let Some(node) = next {
                if !self.paths.insert(node) {
                    break;
                }
                self.bytes += 64;
                next = routing::parent(node);
            }
        }
        self.bytes += 16;
        if self.bytes > budget {
            return false;
        }
        self.docs.entry(slot).or_default().push(id);
        true
    }
    fn sorted(mut self) -> Self {
        for ids in self.docs.values_mut() {
            ids.sort_unstable();
            ids.dedup();
        }
        self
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
    if fields.primary() {
        return sort.push((routing::hash(&r.namespace, &r.id), 0, slot, doc), 0);
    }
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

fn shard(dir: &Path, name: &str, fields: &SecondaryFields) -> Result<std::path::PathBuf, Error> {
    let hash = binding(name.as_bytes(), fields)?.finalize();
    Ok(dir.join(crate::digest_path("field-", &hash, "")))
}
fn open_part(
    path: &Path,
    name: &str,
    fields: SecondaryFields,
    cancel: &dyn Fn() -> bool,
) -> Result<Secondary, Error> {
    let mut bytes = [0; 64];
    let mut meta = File::open(path.with_extension("sha")).map_err(io)?;
    if meta.metadata().map_err(io)?.len() != 64 {
        return Err(Error::Invalid);
    }
    meta.read_exact(&mut bytes).map_err(io)?;
    Secondary::verified(
        name.as_bytes(),
        path,
        fields,
        std::str::from_utf8(&bytes).map_err(io)?,
        cancel,
    )
}
pub(super) fn attach(
    head: &super::Manifest,
    dir: &Path,
    fields: SecondaryFields,
    cancel: &dyn Fn() -> bool,
) -> Result<Attached, Error> {
    if head.version != 4 {
        return Err(Error::Unavailable);
    }
    let mut parts = Map::new();
    let dir = dir.canonicalize().map_err(io)?;
    for (&id, name) in &head.ranges {
        let path = shard(&dir, name, &fields)?;
        parts.insert(id, open_part(&path, name, fields.clone(), cancel)?);
    }
    Ok(Attached {
        fields,
        parts,
        directory: Some(dir),
        roots: head.ranges.clone(),
    })
}

fn populate(
    store: &FileStore,
    head: &super::Manifest,
    dir: &Path,
    fields: &SecondaryFields,
    cancel: &dyn Fn() -> bool,
) -> Result<usize, Error> {
    if head.version != 4 {
        return Err(Error::Unavailable);
    }
    if dir.canonicalize().map_err(io)? == store.root {
        return Err(Error::Invalid);
    }
    let mut created = 0;
    for (&id, name) in &head.ranges {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let path = shard(dir, name, fields)?;
        let meta = path.with_extension("sha");
        if meta.try_exists().map_err(io)? {
            open_part(&path, name, fields.clone(), cancel)?;
            continue;
        }
        let mut part = head.clone();
        part.ranges.retain(|&key, _| key == id);
        // A crash between publishing a payload and its checksum may leave
        // an orphan. Recompute it from the authenticated tree before reuse.
        let temp = tempfile::tempdir_in(dir).map_err(io)?;
        let staging = temp.path().join("data");
        let digest = build(
            store,
            &part,
            name.as_bytes(),
            &staging,
            fields,
            None,
            cancel,
        )?;
        match crate::install::move_new(&staging, &path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Secondary::verified(name.as_bytes(), &path, fields.clone(), &digest, cancel)?;
            }
            Err(e) => return Err(io(e)),
        }
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        file.write_all(digest.as_bytes()).map_err(io)?;
        file.as_file().sync_all().map_err(io)?;
        crate::install::new_file(file, meta).map_err(io)?;
        created += 1;
    }
    #[cfg(unix)]
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(created)
}

/// Build missing field shards in a trusted, private host directory.
/// Returns the number of new files excluding checksum metadata.
/// # Errors
/// Rejects stale or unsupported data, conflicting files and uncertain I/O.
pub fn build_shards(
    path: &Path,
    expected: u64,
    dir: &Path,
    fields: &SecondaryFields,
    cancel: impl Fn() -> bool,
) -> Result<usize, Error> {
    let store = FileStore::open(path)?;
    if super::ranges::latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let head = super::paged_root(&store, expected)?;
    populate(&store, &head, dir, fields, &cancel)
}

/// Publish new data only after all requested field shards are durable.
/// Returns the new generation and number of rebuilt parts across fields.
/// # Errors
/// Propagates commit, staging, cancellation and storage errors.
pub fn commit_sharded(
    path: &Path,
    expected: u64,
    changes: super::Changes,
    dir: &Path,
    fields: &[SecondaryFields],
    cancel: impl Fn() -> bool,
) -> Result<(u64, usize), Error> {
    let store = FileStore::open(path)?;
    if expected == 0 || super::ranges::latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let next = expected.checked_add(1).ok_or(Error::Limit)?;
    let mut parts = 0;
    super::ranges::apply_locked(
        store,
        expected,
        next,
        changes,
        super::ranges::Publication::Commit(super::binary::ROWS),
        &cancel,
        |s, h| {
            for spec in fields {
                parts += populate(s, h, dir, spec, &cancel)?;
            }
            Ok(())
        },
    )?;
    Ok((next, parts))
}
