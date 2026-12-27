//! Optional ordered, covering view over a trusted immutable generation.
use super::{Digest, Error, FileStore, Map, Request, Set, Sha256, Storage, generation, pack};
use crate::{Filter, Order, Value, external::Sort};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"ICOV0001";

/// A scalar label followed by a signed scalar sort key and namespace/ID.
#[derive(Serialize, Deserialize)]
pub struct CoverFields {
    /// Filterable string field.
    pub label: String,
    /// Filterable, sortable integer field.
    pub number: String,
    /// Allowlisted fields to duplicate for late retrieval.
    pub select: Set<String>,
}

/// An exact label or prefix, with an inclusive numeric interval.
#[derive(Serialize)]
pub struct CoverQuery<'a> {
    /// Exact label or prefix.
    pub label: &'a str,
    /// Include all labels beginning with the provided string.
    pub prefix: bool,
    /// Lower bound.
    pub from: i64,
    /// Upper bound.
    pub through: i64,
    /// Host-owned permission epoch. Change it after access changes.
    pub scope: &'a str,
}

/// A continuation for one immutable query. Keep with the authorised reader.
#[derive(Serialize, Deserialize)]
pub struct CoverCursor {
    signature: [u8; 32],
    position: u64,
}
/// One matching authorised row.
#[derive(Serialize)]
pub struct CoverHit {
    /// Namespace.
    pub namespace: String,
    /// Key.
    pub id: String,
    /// Explicitly selected attributes.
    pub fields: Map<String, Value>,
}
/// Host-owned immutable covering file. Reopen on generation or policy change.
pub struct CoverReader {
    file: File,
    table: u64,
    count: u64,
    digest: String,
}

/// An ordered page. Count-only mode returns an empty hit list.
#[derive(Serialize)]
pub struct CoverPage {
    /// Authorised projected rows.
    pub hits: Vec<CoverHit>,
    /// Authorised matches consumed on this page.
    pub count: usize,
    /// Resume after the last match.
    pub next: Option<CoverCursor>,
}

fn io<T>(_: T) -> Error {
    Error::Unavailable
}
fn binding(store: &FileStore, n: u64, spec: &CoverFields) -> Result<Sha256, Error> {
    let mut h = Sha256::new();
    h.update(MAGIC);
    h.update(Sha256::digest(store.get(&generation(n))?.as_slice()));
    h.update(serde_json::to_vec(spec).map_err(io)?);
    Ok(h)
}

type Key = (String, i64, String, String);

/// Write an immutable covering file outside the store. Keep its digest in
/// trusted generation metadata. Rows missing either sort attribute are omitted.
/// # Errors
/// Rejects unsupported policies, multivalued sort keys, stale data and I/O errors.
pub fn build_cover(
    path: &Path,
    expected: u64,
    destination: &Path,
    spec: &CoverFields,
    cancel: impl Fn() -> bool,
) -> Result<String, Error> {
    let store = FileStore::open(path)?;
    if store.latest_generation()? != expected {
        return Err(Error::Expired);
    }
    let head = super::paged_root(&store, expected)?;
    if head.version != 4 || spec.label.is_empty() || spec.number.is_empty() {
        return Err(Error::Invalid);
    }
    let q = projection(&head.weights, spec)?;
    let dir = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if dir.canonicalize().map_err(io)? == store.root {
        return Err(Error::Invalid);
    }
    let mut sort = Sort::new(dir);
    for item in super::ranges::leaves_for(&head, &store, &cancel, None) {
        let leaf = item?;
        for block in super::directory::read_all(&store, &leaf.directory)? {
            block.validate()?;
            for row in super::decode(&super::read_block(&store, &block)?, &block)? {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                head.weights.check_record(&row)?;
                if !super::ranges::belongs(leaf.id, super::routing::hash(&row.namespace, &row.id)) {
                    return Err(Error::Invalid);
                }
                if row.tags.contains_key(&spec.label) || row.metrics.contains_key(&spec.number) {
                    return Err(Error::Invalid);
                }
                let label = if spec.label == "text" {
                    Some(&row.text)
                } else {
                    row.fields.get(&spec.label)
                };
                let (Some(label), Some(number)) = (label, row.number(&spec.number)) else {
                    continue;
                };
                let key = (label.clone(), number, row.namespace.clone(), row.id.clone());
                let value =
                    serde_json::to_string(&row.project(&q, &mut (16 << 20))?).map_err(io)?;
                let bytes = label.len() + row.namespace.len() + row.id.len() + value.len();
                sort.push((key, value), bytes)?;
            }
        }
    }
    let mut digest = binding(&store, expected, spec)?;
    let mut output = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    let mut table = tempfile::tempfile_in(dir).map_err(io)?;
    let mut pos = 0u64;
    {
        let mut data = std::io::BufWriter::new(&mut output);
        let mut offsets = std::io::BufWriter::new(&mut table);
        for item in sort.ordered()? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (key, value) = item?;
            let key = serde_json::to_vec(&key).map_err(io)?;
            if key.len() + value.len() > 64 << 20 {
                return Err(Error::Limit);
            }
            offsets.write_all(&pos.to_le_bytes()).map_err(io)?;
            for bytes in [&key[..], value.as_bytes()] {
                data.write_all(bytes).map_err(io)?;
                digest.update(bytes);
                pos = pos.checked_add(bytes.len() as u64).ok_or(Error::Limit)?;
                offsets.write_all(&pos.to_le_bytes()).map_err(io)?;
            }
        }
        offsets.flush().map_err(io)?;
        data.flush().map_err(io)?;
    }
    table.rewind().map_err(io)?;
    let mut buffer = [0; 8192];
    loop {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let n = table.read(&mut buffer).map_err(io)?;
        if n == 0 {
            break;
        }
        output.write_all(&buffer[..n]).map_err(io)?;
        digest.update(&buffer[..n]);
    }
    for bytes in [&pos.to_le_bytes()[..], MAGIC] {
        output.write_all(bytes).map_err(io)?;
        digest.update(bytes);
    }
    output.as_file().sync_all().map_err(io)?;
    output.persist_noclobber(destination).map_err(io)?;
    #[cfg(unix)]
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(crate::digest_path("", &digest.finalize(), ""))
}

impl CoverReader {
    /// Verify the whole file once against a trusted digest and pinned generation.
    /// Keep the file immutable and the authorisation epoch current.
    /// # Errors
    /// Rejects mismatched roots, invalid lengths, cancellation and I/O failures.
    pub fn open(
        store: &FileStore,
        n: u64,
        path: &Path,
        spec: &CoverFields,
        digest: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<Self, Error> {
        let mut hash = binding(store, n, spec)?;
        let mut file = File::open(path).map_err(io)?;
        let end = file
            .metadata()
            .map_err(io)?
            .len()
            .checked_sub(16)
            .ok_or(Error::Invalid)?;
        let mut buffer = vec![0; 65536];
        loop {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let len = file.read(&mut buffer).map_err(io)?;
            if len == 0 {
                break;
            }
            hash.update(&buffer[..len]);
        }
        if crate::digest_path("", &hash.finalize(), "") != digest {
            return Err(Error::Invalid);
        }
        let mut footer = [0; 16];
        pack::read(&file, end, &mut footer)?;
        let table = u64::from_le_bytes(footer[..8].try_into().map_err(io)?);
        if &footer[8..] != MAGIC || table > end || !(end - table).is_multiple_of(24) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            file,
            table,
            count: (end - table) / 24,
            digest: digest.to_owned(),
        })
    }
    fn key(&self, index: u64) -> Result<(Key, u64, usize), Error> {
        let mut entry = [0; 24];
        pack::read(&self.file, self.table + index * 24, &mut entry)?;
        let [start, mid, end] = entry
            .as_chunks::<8>()
            .0
            .first_chunk::<3>()
            .ok_or(Error::Invalid)?
            .map(u64::from_le_bytes);
        if start > mid || mid > end || end > self.table || end - start > 64 << 20 {
            return Err(Error::Invalid);
        }
        let mut bytes = Zeroizing::new(vec![0; usize::try_from(mid - start).map_err(io)?]);
        pack::read(&self.file, start, &mut bytes)?;
        Ok((
            serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?,
            mid,
            usize::try_from(end - mid).map_err(io)?,
        ))
    }
    /// Scan in label, number and identity order. A zero limit counts all
    /// remaining authorised matches without fetching any projection values.
    /// # Errors
    /// Rejects mismatched continuations, cancellation, invalid data and oversized pages.
    pub fn page(
        &self,
        query: &CoverQuery<'_>,
        cursor: Option<&CoverCursor>,
        limit: usize,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<CoverPage, Error> {
        if query.scope.is_empty() || query.from > query.through || limit > 10000 {
            return Err(Error::Invalid);
        }
        let signature: [u8; 32] =
            Sha256::digest(serde_json::to_vec(&(&self.digest, query)).map_err(io)?).into();
        let mut lo = 0;
        let mut hi = self.count;
        if let Some(cur) = cursor {
            if cur.signature != signature {
                return Err(Error::Expired);
            }
            lo = cur.position;
        } else {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let ((label, n, ..), ..) = self.key(mid)?;
                if (label.as_str(), n) < (query.label, query.from) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
        }
        let mut page = CoverPage {
            hits: Vec::new(),
            count: 0,
            next: None,
        };
        let mut budget = 16usize << 20;
        for i in lo..self.count {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let ((label, n, namespace, id), pos, len) = self.key(i)?;
            if !(label == query.label || query.prefix && label.starts_with(query.label))
                || (!query.prefix && n > query.through)
            {
                break;
            }
            if n < query.from || n > query.through || !allow(&namespace, &id) {
                continue;
            }
            if limit != 0 {
                if page.count == limit {
                    page.next = Some(CoverCursor {
                        signature,
                        position: i,
                    });
                    break;
                }
                budget = budget
                    .checked_sub(len + namespace.len() + id.len() + 128)
                    .ok_or(Error::Limit)?;
                let mut bytes = Zeroizing::new(vec![0; len]);
                pack::read(&self.file, pos, &mut bytes)?;
                let fields = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
                page.hits.push(CoverHit {
                    namespace,
                    id,
                    fields,
                });
            }
            page.count += 1;
        }
        Ok(page)
    }
}

fn projection(weights: &crate::Weights, spec: &CoverFields) -> Result<Request, Error> {
    let mut q = Request::literal("");
    q.filter = Filter::All(vec![
        Filter::Eq(spec.label.clone(), String::new()),
        Filter::Range(spec.number.clone(), i64::MIN, i64::MAX),
    ]);
    q.order = Order::Desc(spec.number.clone());
    q.select.clone_from(&spec.select);
    weights.check_query(&q)?;
    Ok(q)
}
