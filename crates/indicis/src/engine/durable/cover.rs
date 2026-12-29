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

mod compact;
mod ranked;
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
    names: Option<Vec<String>>,
    label: String,
    number: String,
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
    update_cover(path, expected, destination, spec, None, cancel)
}

/// Reuse projections from unchanged v4 roots of a retained generation.
/// The previous tuple is (generation, file, trusted digest). The output
/// remains standalone and the old file is never modified.
/// # Errors
/// As for [`build_cover`]. Rejects stale, corrupt or mismatched prior files.
pub fn update_cover(
    path: &Path,
    expected: u64,
    destination: &Path,
    spec: &CoverFields,
    previous: Option<(u64, &Path, &str)>,
    cancel: impl Fn() -> bool,
) -> Result<String, Error> {
    update_cover_format(path, expected, destination, spec, previous, false, cancel)
}

/// Build a compact ordered view. Older readers reject this format.
/// The optional prior view can use either encoding.
/// # Errors
/// As for [`update_cover`].
pub fn update_compact_cover(
    path: &Path,
    expected: u64,
    destination: &Path,
    spec: &CoverFields,
    previous: Option<(u64, &Path, &str)>,
    cancel: impl Fn() -> bool,
) -> Result<String, Error> {
    update_cover_format(path, expected, destination, spec, previous, true, cancel)
}
fn update_cover_format(
    path: &Path,
    expected: u64,
    destination: &Path,
    spec: &CoverFields,
    previous: Option<(u64, &Path, &str)>,
    compact: bool,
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
    let mut reused = Set::new();
    if let Some((n, file, digest)) = previous {
        if n >= expected {
            return Err(Error::Expired);
        }
        let old = super::paged_root(&store, n)?;
        let reader = CoverReader::open(&store, n, file, spec, digest, &cancel)?;
        // Identical routing roots bind the entire subtree. A moved record
        // invalidates the root containing its stable identity.
        for (&id, name) in &head.ranges {
            if old.ranges.get(&id) == Some(name) {
                reused.insert(id);
            }
        }
        let mut scan = Scan::new(512);
        for i in 0..reader.count {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (key, pos, len) = reader.scan_key(i, &mut scan)?;
            if reused.contains(&(super::routing::hash(&key.2, &key.3) & 31)) {
                let raw = scan.data.read(&reader.file, pos, len, reader.table)?;
                let data = if let Some(names) = &reader.names {
                    serde_json::to_vec(&compact::decode(raw, names, &key.0, &mut (64 << 20))?)
                        .map_err(io)?
                } else {
                    raw.to_vec()
                };
                let bytes = key.0.len() + key.2.len() + key.3.len() + data.len();
                sort.push(
                    (key, String::from_utf8(data).map_err(|_| Error::Invalid)?),
                    bytes,
                )?;
            }
        }
    }
    for item in head
        .ranges
        .keys()
        .filter(|id| !reused.contains(*id))
        .flat_map(|id| super::ranges::leaves_for(&head, &store, &cancel, Some(*id)))
    {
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
    write_cover(
        sort,
        dir,
        destination,
        binding(&store, expected, spec)?,
        compact
            .then(|| spec.select.iter().cloned().collect::<Vec<_>>())
            .as_deref(),
        &cancel,
    )
}
fn write_cover(
    sort: Sort<'_, (Key, String)>,
    dir: &Path,
    destination: &Path,
    mut digest: Sha256,
    names: Option<&[String]>,
    cancel: &dyn Fn() -> bool,
) -> Result<String, Error> {
    let mut output = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    let mut table = tempfile::tempfile_in(dir).map_err(io)?;
    let mut pos = 0u64;
    let mut labels = compact::Labels::default();
    {
        let mut data = std::io::BufWriter::new(&mut output);
        let mut offsets = std::io::BufWriter::new(&mut table);
        for item in sort.ordered()? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (key, value) = item?;
            let (key, value) = if let Some(names) = names {
                (
                    labels.encode(pos, &key)?,
                    compact::encode(&value, names, &key.0)?,
                )
            } else {
                (serde_json::to_vec(&key).map_err(io)?, value.into_bytes())
            };
            if key.len() + value.len() > 64 << 20 {
                return Err(Error::Limit);
            }
            offsets.write_all(&pos.to_le_bytes()).map_err(io)?;
            for bytes in [&key[..], &value[..]] {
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
    let magic = if names.is_some() {
        compact::MAGIC
    } else {
        MAGIC
    };
    for bytes in [&pos.to_le_bytes()[..], magic] {
        output.write_all(bytes).map_err(io)?;
        digest.update(bytes);
    }
    output.as_file().sync_all().map_err(io)?;
    crate::install::new_file(output, destination).map_err(io)?;
    #[cfg(unix)]
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(crate::digest_path("", &digest.finalize(), ""))
}

// Per-call windows avoid shared seek state. A zero read-ahead keeps binary
// search and count-only queries from reading neighbouring projection bytes.
#[derive(Default)]
struct Window {
    start: u64,
    bytes: Zeroizing<Vec<u8>>,
    ahead: usize,
}
impl Window {
    fn read(&mut self, file: &File, pos: u64, len: usize, end: u64) -> Result<&[u8], Error> {
        let remaining = end.checked_sub(pos).ok_or(Error::Invalid)?;
        if len as u64 > remaining {
            return Err(Error::Invalid);
        }
        let offset = pos
            .checked_sub(self.start)
            .and_then(|n| usize::try_from(n).ok());
        let from = if let Some(offset) = offset
            && offset
                .checked_add(len)
                .is_some_and(|n| n <= self.bytes.len())
        {
            offset
        } else {
            let size = len.max(
                self.ahead
                    .min(usize::try_from(remaining).unwrap_or(usize::MAX)),
            );
            self.start = pos;
            if size > self.bytes.capacity() {
                self.bytes = Zeroizing::new(vec![0; size]);
            } else {
                self.bytes.resize(size, 0);
            }
            pack::read(file, pos, &mut self.bytes)?;
            0
        };
        Ok(&self.bytes[from..from + len])
    }
}
#[derive(Default)]
struct Scan {
    key_limit: Option<u64>,
    labels: compact::Labels,
    offsets: Window,
    data: Window,
}
impl Scan {
    fn new(limit: usize) -> Self {
        let mut scan = Self::default();
        scan.offsets.ahead = if limit == 0 {
            24 * 512
        } else {
            24 * limit.min(512)
        };
        if limit > 8 {
            scan.data.ahead = limit.min(256) * 256;
        }
        scan
    }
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
        let names = match &footer[8..] {
            compact::MAGIC => Some(spec.select.iter().cloned().collect()),
            MAGIC => None,
            _ => return Err(Error::Invalid),
        };
        if table > end || !(end - table).is_multiple_of(24) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            names,
            label: spec.label.clone(),
            number: spec.number.clone(),
            file,
            table,
            count: (end - table) / 24,
            digest: digest.to_owned(),
        })
    }
    // Missing sort keys are omitted at build time, so both predicates must be mandatory.
    pub(super) fn span(&self, filter: &Filter) -> Result<Option<std::ops::Range<u64>>, Error> {
        use super::secondary::required;
        let Some(label) = required(filter, &|f| match f {
            Filter::Eq(k, v) if k == &self.label => Some(v.clone()),
            _ => None,
        }) else {
            return Ok(None);
        };
        let Some((from, through)) = required(filter, &|f| match f {
            Filter::Range(k, a, b) if k == &self.number => Some((*a, *b)),
            _ => None,
        }) else {
            return Ok(None);
        };
        let boundary = |n, inclusive| -> Result<u64, Error> {
            let (mut lo, mut hi) = (0, self.count);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let ((value, num, ..), ..) = self.key(mid)?;
                let order = (value.as_str(), num).cmp(&(label.as_str(), n));
                if order.is_lt() || (inclusive && order.is_eq()) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            Ok(lo)
        };
        Ok(Some(boundary(from, false)?..boundary(through, true)?))
    }
    pub(super) fn identity(&self, i: u64) -> Result<u64, Error> {
        let ((_, _, ns, id), ..) = self.key(i)?;
        Ok(super::routing::hash(&ns, &id))
    }
    fn key(&self, index: u64) -> Result<(Key, u64, usize), Error> {
        self.scan_key(index, &mut Scan::default())
    }
    fn scan_key(&self, index: u64, scan: &mut Scan) -> Result<(Key, u64, usize), Error> {
        if index >= self.count {
            return Err(Error::Invalid);
        }
        let entry = scan.offsets.read(
            &self.file,
            self.table + index * 24,
            24,
            self.table + self.count * 24,
        )?;
        let [start, mid, end] = entry
            .as_chunks::<8>()
            .0
            .first_chunk::<3>()
            .ok_or(Error::Invalid)?
            .map(u64::from_le_bytes);
        if start > mid || mid > end || end > self.table || end - start > 64 << 20 {
            return Err(Error::Invalid);
        }
        if scan.key_limit.is_some_and(|limit| mid - start > limit) {
            return Err(Error::Limit);
        }
        let bytes = scan.data.read(
            &self.file,
            start,
            usize::try_from(mid - start).map_err(io)?,
            self.table,
        )?;
        Ok((
            if self.names.is_some() {
                scan.labels
                    .decode(start, bytes, &self.file, scan.key_limit)?
            } else {
                serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?
            },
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
        let mut scan = Scan::new(limit);
        for i in lo..self.count {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let ((label, n, namespace, id), pos, len) = self.scan_key(i, &mut scan)?;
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
                    .checked_sub(namespace.len() + id.len() + 128)
                    .ok_or(Error::Limit)?;
                if self.names.is_none() {
                    budget = budget.checked_sub(len).ok_or(Error::Limit)?;
                }
                let bytes = scan.data.read(&self.file, pos, len, self.table)?;
                let fields = if let Some(names) = &self.names {
                    compact::decode(bytes, names, &label, &mut budget)?
                } else {
                    serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?
                };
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

#[cfg(test)]
mod tests {
    use super::{Error, Window};
    use std::io::Write;

    #[test]
    fn cover_window_respects_section_bounds_and_rewinds() -> Result<(), Error> {
        let mut file = tempfile::tempfile().expect("cover");
        file.write_all(b"abcdefghijklmnopmore").expect("fixture");
        let mut window = Window {
            ahead: 4,
            ..Window::default()
        };
        assert_eq!(window.read(&file, 1, 2, 16)?, b"bc");
        assert_eq!(window.read(&file, 3, 2, 16)?, b"de");
        assert_eq!(window.start, 1);
        assert_eq!(window.read(&file, 4, 7, 16)?, b"efghijk");
        // Even a cached slice must be inside the requested section.
        assert!(matches!(window.read(&file, 4, 7, 10), Err(Error::Invalid)));
        assert_eq!(window.read(&file, 15, 1, 16)?, b"p");
        assert_eq!(window.bytes.len(), 1);
        assert!(matches!(window.read(&file, 15, 2, 16), Err(Error::Invalid)));
        assert!(matches!(
            window.read(&file, u64::MAX, 1, 16),
            Err(Error::Invalid)
        ));
        assert_eq!(window.read(&file, 0, 2, 16)?, b"ab");
        Ok(())
    }
}
