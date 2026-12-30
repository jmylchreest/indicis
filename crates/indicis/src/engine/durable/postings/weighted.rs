//! IMFP v1 (inline) and v2 (independently authenticated pages). A bucket-local union of raw trigrams across searchable fields.
//! Keep the sorted dictionary packed even while cached. Each seven-byte entry
//! holds three literal bytes and the absolute end of one delta-varint list.
//! Scores, field boundaries and permissions remain the exact verifier's job.
mod folded;
mod runs;
use super::{
    Cursor, Error, LIMIT, PostingEntry, Storage, Zeroizing, codec, posting_id, read_varint,
    write_varint,
};
use crate::{Record, Weights};
pub(in crate::engine::durable) use folded::Folded;
pub(in crate::engine::durable) use runs::Runs;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

const PAGED: &[u8; 5] = b"IMFP\x02";
pub(in crate::engine::durable) const PAGE: usize = 128 * 1024;

fn page_name(digest: &[u8]) -> String {
    crate::digest_path("plist-", digest, "")
}
pub(in crate::engine::durable) fn is_page(name: &str) -> bool {
    name.strip_prefix("plist-").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}
fn pack(raw: Zeroizing<Vec<u8>>, compression: u32) -> Result<Zeroizing<Vec<u8>>, Error> {
    if compression == 0 {
        Ok(raw)
    } else {
        codec::encode(raw, compression)
    }
}

fn store_page(
    store: &mut impl Storage,
    page: Zeroizing<Vec<u8>>,
    compression: u32,
) -> Result<[u8; 32], Error> {
    let data = pack(page, compression)?;
    let digest = Sha256::digest(&data);
    let name = page_name(&digest);
    match store.create(&name, &data) {
        Ok(()) => (),
        Err(Error::AlreadyExists) => {
            if store.get(&name)?.as_slice() != data.as_slice() {
                return Err(Error::Invalid);
            }
        }
        Err(e) => return Err(e),
    }
    Ok(digest.into())
}

const MAGIC: &[u8; 5] = b"IMFP\x01";
const HEADER: usize = 13;
const STRIDE: usize = 7;

#[derive(Default)]
pub(in crate::engine::durable) struct Builder {
    docs: u32,
    bytes: usize,
    lists: HashMap<[u8; 3], (u32, Vec<u8>)>,
}

impl Builder {
    pub(in crate::engine::durable) fn add(
        &mut self,
        row: &Record,
        w: &Weights,
    ) -> Result<(), Error> {
        self.docs = self.docs.checked_add(1).ok_or(Error::Limit)?;
        for (field, &weight) in &w.fields {
            if weight == 0. {
                continue;
            }
            let Some(value) = (if field == "text" {
                Some(&row.text)
            } else {
                row.fields.get(field)
            }) else {
                continue;
            };
            for g in value.as_bytes().windows(3) {
                let (last, bytes) = self.lists.entry([g[0], g[1], g[2]]).or_default();
                if *last == self.docs {
                    continue;
                }
                let before = bytes.len();
                write_varint(bytes, self.docs - *last);
                self.bytes += bytes.len() - before + if before == 0 { STRIDE } else { 0 };
                if (self.bytes + HEADER) as u64 > LIMIT {
                    return Err(Error::Limit);
                }
                *last = self.docs;
            }
        }
        Ok(())
    }

    pub(in crate::engine::durable) fn publish(
        self,
        store: &mut impl Storage,
        compression: u32,
    ) -> Result<PostingEntry, Error> {
        let mut entries: Vec<_> = self.lists.into_iter().collect();
        entries.sort_unstable_by_key(|e| e.0);
        let term_count = u32::try_from(entries.len()).map_err(|_| Error::Limit)?;
        let dictionary = HEADER + STRIDE * entries.len();
        let payload = self.bytes - STRIDE * entries.len();
        let paged = payload > PAGE;
        let tail = if paged {
            payload.div_ceil(PAGE) * 32
        } else {
            payload
        };
        let mut raw = Zeroizing::new(Vec::with_capacity(dictionary + tail));
        raw.extend_from_slice(if paged { PAGED } else { MAGIC });
        raw.extend_from_slice(&self.docs.to_le_bytes());
        raw.extend_from_slice(&term_count.to_le_bytes());
        let mut end = HEADER + STRIDE * entries.len();
        for (key, (_, bytes)) in &entries {
            end += bytes.len();
            raw.extend_from_slice(key);
            raw.extend_from_slice(&u32::try_from(end).map_err(|_| Error::Limit)?.to_le_bytes());
        }
        // Preserve the concatenated byte stream, including lists that
        // cross page boundaries, without materialising a second full copy.
        let mut page = Zeroizing::new(Vec::new());
        for (_, (_, bytes)) in entries {
            if !paged {
                raw.extend_from_slice(&bytes);
                continue;
            }
            let mut rest = bytes.as_slice();
            while !rest.is_empty() {
                let n = rest.len().min(PAGE - page.len());
                page.extend_from_slice(&rest[..n]);
                rest = &rest[n..];
                if page.len() == PAGE {
                    raw.extend_from_slice(&store_page(
                        store,
                        std::mem::take(&mut page),
                        compression,
                    )?);
                }
            }
        }
        if !page.is_empty() {
            raw.extend_from_slice(&store_page(store, page, compression)?);
        }
        let data = pack(raw, compression)?;
        if data.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        let entry = PostingEntry {
            name: posting_id(&data),
            doc_count: self.docs,
            term_count,
            compressed: compression != 0,
        };
        super::store_segment(store, entry, &data)
    }
}

pub(in crate::engine::durable) struct Segment {
    raw: Zeroizing<Vec<u8>>,
    docs: u32,
    terms: usize,
    paged: bool,
    compressed: bool,
    end: usize,
}
impl Segment {
    pub(in crate::engine::durable) fn read(
        store: &impl Storage,
        entry: &PostingEntry,
    ) -> Result<Option<Self>, Error> {
        entry.validate()?;
        let data = store.get(&entry.name)?;
        codec::check_size(data.len())?;
        if posting_id(&data) != entry.name {
            return Err(Error::Invalid);
        }
        Self::from_verified(data, entry)
    }

    pub(in crate::engine::durable) fn from_verified(
        data: Zeroizing<Vec<u8>>,
        entry: &PostingEntry,
    ) -> Result<Option<Self>, Error> {
        let raw = if entry.compressed {
            codec::decode(&data)?
        } else {
            data
        };
        // Older generations only covered the primary field.
        if raw.starts_with(super::MAGIC) {
            return Ok(None);
        }
        let mut c = Cursor(&raw);
        let magic = c.fixed::<5>()?;
        let paged = &magic == PAGED;
        if (!paged && &magic != MAGIC && &magic != runs::MAGIC)
            || c.u32()? != entry.doc_count
            || c.u32()? != entry.term_count
        {
            return Err(Error::Invalid);
        }
        let terms = entry.term_count as usize;
        if &magic == runs::MAGIC {
            let segment = Self {
                raw,
                docs: entry.doc_count,
                paged: false,
                compressed: entry.compressed,
                end: 0,
                terms,
            };
            segment.validate_runs()?;
            return Ok(Some(segment));
        }
        if terms > c.0.len() / STRIDE {
            return Err(Error::Invalid);
        }
        let mut end = HEADER + terms * STRIDE;
        let mut prev = None;
        for _ in 0..terms {
            let key = c.fixed::<3>()?;
            let next = c.u32()? as usize;
            if prev.is_some_and(|p| p >= key) || next <= end || next as u64 > LIMIT {
                return Err(Error::Invalid);
            }
            prev = Some(key);
            end = next;
        }
        let split = HEADER + terms * STRIDE;
        let expected = if paged {
            split + (end - split).div_ceil(PAGE) * 32
        } else {
            end
        };
        if expected != raw.len() {
            return Err(Error::Invalid);
        }
        Ok(Some(Self {
            raw,
            docs: entry.doc_count,
            paged,
            compressed: entry.compressed,
            end,
            terms,
        }))
    }

    pub(in crate::engine::durable) fn approx_bytes(&self) -> usize {
        self.raw.capacity()
    }

    pub(in crate::engine::durable) fn current(&self) -> bool {
        self.runs() || self.paged || self.end - (HEADER + self.terms * STRIDE) <= PAGE
    }

    pub(in crate::engine::durable) fn retain_pages(&self, live: &mut BTreeSet<String>) {
        live.extend(self.page_names());
    }

    pub(in crate::engine::durable) fn page_names(&self) -> impl Iterator<Item = String> {
        let start = if self.paged {
            HEADER + self.terms * STRIDE
        } else {
            self.raw.len()
        };
        self.raw[start..]
            .as_chunks::<32>()
            .0
            .iter()
            .map(|digest| page_name(digest))
    }

    fn fetch(
        &self,
        store: &impl Storage,
        range: std::ops::Range<usize>,
        cached: &mut Option<(usize, Zeroizing<Vec<u8>>)>,
        reads: &mut usize,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let split = HEADER + self.terms * STRIDE;
        let first = (range.start - split) / PAGE;
        let last = (range.end - 1 - split) / PAGE;
        let mut out = Zeroizing::new(Vec::with_capacity(range.len()));
        for page in first..=last {
            let base = split + page * PAGE;
            if cached.as_ref().is_none_or(|(index, _)| *index != page) {
                let at = split + page * 32;
                let digest = self.raw.get(at..at + 32).ok_or(Error::Invalid)?;
                let bytes = store.get(&page_name(digest))?;
                if Sha256::digest(&bytes)[..] != *digest {
                    return Err(Error::Invalid);
                }
                let raw = if self.compressed {
                    codec::decode_limited(&bytes, PAGE as u64)?
                } else {
                    bytes
                };
                if raw.len() != (self.end - base).min(PAGE) {
                    return Err(Error::Invalid);
                }
                *cached = Some((page, raw));
                *reads += 1;
            }
            let (_, raw) = cached.as_ref().ok_or(Error::Invalid)?;
            out.extend_from_slice(
                &raw[range.start.saturating_sub(base)..(range.end - base).min(PAGE)],
            );
        }
        Ok(out)
    }

    fn list(&self, gram: &[u8]) -> Result<std::ops::Range<usize>, Error> {
        let mut lo = 0;
        let mut hi = self.terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let at = HEADER + mid * STRIDE;
            match self.raw[at..at + 3].cmp(gram) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let start = if mid == 0 {
                        HEADER + self.terms * STRIDE
                    } else {
                        Cursor(&self.raw[at - 4..]).u32()? as usize
                    };
                    let end = Cursor(&self.raw[at + 3..]).u32()? as usize;
                    return Ok(start..end);
                }
            }
        }
        Ok(0..0)
    }

    fn visit_list(
        &self,
        store: &impl Storage,
        range: std::ops::Range<usize>,
        cached: &mut Option<(usize, Zeroizing<Vec<u8>>)>,
        reads: &mut usize,
        mut visit: impl FnMut(u32) -> bool,
    ) -> Result<(), Error> {
        let loaded;
        let list = if self.paged {
            loaded = self.fetch(store, range, cached, reads)?;
            loaded.as_slice()
        } else {
            self.raw.get(range).ok_or(Error::Invalid)?
        };

        let (mut pos, mut doc) = (0, 0_u32);
        while pos < list.len() {
            let delta = read_varint(list, &mut pos)?;
            doc = doc.checked_add(delta).ok_or(Error::Invalid)?;
            if delta == 0 || doc > self.docs {
                return Err(Error::Invalid);
            }
            if !visit(doc - 1) {
                break;
            }
        }
        Ok(())
    }

    pub(in crate::engine::durable) fn intersect(
        &self,
        store: &impl Storage,
        terms: &[&str],
        workspace: usize,
        reads: &mut usize,
    ) -> Result<Option<Vec<u32>>, Error> {
        if self.runs() {
            let Some(gram) = terms.iter().find_map(|t| t.as_bytes().first_chunk::<3>()) else {
                return Ok(None);
            };
            return self.candidates(store, std::slice::from_ref(gram), workspace, reads);
        }
        let mut lists = Vec::new();
        for gram in terms.iter().flat_map(|t| t.as_bytes().windows(3)) {
            let bytes = self.list(gram)?;
            if bytes.is_empty() {
                return Ok(Some(Vec::new()));
            }
            lists.push(bytes);
        }
        lists.sort_unstable_by_key(|l| (l.len(), l.start));
        lists.dedup();
        let Some(first) = lists.first() else {
            return Ok(None);
        };
        let bound = first.len().min(self.docs as usize);
        if bound > workspace / size_of::<u32>() {
            return Ok(None);
        }
        let mut hits = Vec::with_capacity(bound);
        // Nearby grams often share a page. Keep one verified page for this bucket only.
        let mut cached = None;
        // A subset of necessary grams is conservative. Bound work on repetitive queries.
        for (i, range) in lists.into_iter().take(12).enumerate() {
            // Verification checks every term. Once candidates are sparse, avoid
            // reading more independent pages to eliminate a handful of rows.
            if self.paged && i > 0 && hits.len() <= 4 {
                break;
            }
            let (mut keep, mut index) = (0, 0);
            self.visit_list(store, range, &mut cached, reads, |id| {
                if i == 0 {
                    hits.push(id);
                    return true;
                }
                while index < hits.len() && hits[index] < id {
                    index += 1;
                }
                if index == hits.len() {
                    return false;
                }
                if hits[index] == id {
                    hits[keep] = id;
                    keep += 1;
                    index += 1;
                }
                true
            })?;
            if i != 0 {
                hits.truncate(keep);
            }
            if hits.is_empty() {
                break;
            }
        }
        Ok(Some(hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileStore;

    #[test]
    fn only_needed_pages_are_read_and_verified() {
        for compression in [0, 1, codec::LZ4, codec::ZSTD]
            .into_iter()
            .filter(|&c| codec::check(c).is_ok())
        {
            let dir = tempfile::tempdir().expect("dir");
            let mut store = FileStore::open(dir.path()).expect("store");
            let docs = u32::try_from(PAGE + 8).expect("size");
            let mut builder = Builder {
                docs,
                bytes: PAGE + 8 + 2 + 2 * STRIDE,
                ..Default::default()
            };
            builder.lists.insert(*b"abc", (docs, vec![1; PAGE + 8]));
            builder.lists.insert(*b"xyz", (3, vec![1, 2]));
            let entry = builder.publish(&mut store, compression).expect("publish");
            let segment = Segment::read(&store, &entry)
                .expect("read")
                .expect("weighted");
            let mut live = BTreeSet::new();
            segment.retain_pages(&mut live);
            assert_eq!(live.len(), 2);
            let query = |text: &str| segment.intersect(&store, &[text], 2 << 20, &mut 0);
            assert_eq!(
                query("abc").expect("cross-page").expect("candidates").len(),
                PAGE + 8
            );
            let plan = crate::Request::literal("ABC").plan().expect("plan");
            let folded = Folded::new(&plan, false).expect("folded probes");
            let union = |workspace| segment.folded_candidates(&store, &folded, workspace, &mut 0);
            assert_eq!(union(4).expect("insufficient workspace"), None);
            assert_eq!(
                union(2 << 20)
                    .expect("cross-page union")
                    .expect("candidates")
                    .len(),
                PAGE + 8
            );
            let first = page_name(&segment.raw[HEADER + 2 * STRIDE..][..32]);
            std::fs::write(dir.path().join(first), b"corrupt").expect("corrupt");
            assert_eq!(query("xyz").expect("unrelated page"), Some(vec![0, 2]));
            assert_eq!(query("absent").expect("miss"), Some(vec![]));
            assert!(matches!(query("abc"), Err(Error::Invalid)));
            assert!(matches!(union(2 << 20), Err(Error::Invalid)));
        }
    }

    #[test]
    fn collection_keeps_leased_pages_then_reclaims_them() {
        use crate::{Changes, Database, Options};
        let dir = tempfile::tempdir().expect("dir");
        let storage = FileStore::open(dir.path()).expect("open");
        let mut weights = Weights::default();
        weights.fields.insert("title".into(), 1.);
        let slot = super::super::super::bucket("ns", "a");
        let rows = (0..)
            .map(|n| n.to_string())
            .filter(|id| super::super::super::bucket("ns", id) == slot)
            .take(256)
            .map(|id| {
                let value = (0..1024)
                    .flat_map(|i| [i / 676, i / 26 % 26, i % 26])
                    .map(|v| char::from(b'a' + u8::try_from(v).expect("letter")))
                    .collect::<String>();
                Record::new("ns", id, value)
            })
            .collect::<Vec<_>>();
        let mut db = Database::import(storage, weights, Options::default(), rows).expect("import");
        let generation = db.publish_postings().expect("publish");
        let pages = |db: &Database<FileStore>| {
            db.store
                .list()
                .expect("list")
                .iter()
                .filter(|k| is_page(k))
                .count()
        };
        assert!(pages(&db) > 0);
        {
            use crate::{CollectionReader, OpenOptions, Request, Residency};
            let mut reader = CollectionReader::open(
                FileStore::open_readonly(dir.path()).expect("reader store"),
                OpenOptions {
                    residency: Residency::Budgeted,
                    budget: 4 << 20,
                    ..Default::default()
                },
                |_, _| true,
            )
            .expect("reader");
            for expected in [2, 1] {
                let (hits, diag) = reader
                    .search_with_diagnostics(&Request::literal("aaa aab"))
                    .expect("search");
                assert_eq!(hits.total, 256);
                assert_eq!(diag.paged.expect("paged").posting_reads, expected);
            }
        }
        let copy = tempfile::tempdir().expect("destination");
        let copied =
            crate::export_snapshot(dir.path(), copy.path(), generation, || false).expect("copy");
        let lease = db.store.acquire_lease(generation).expect("lease");
        let next = db
            .commit(
                generation,
                Changes {
                    records: vec![Record::new("ns", "a", "other")],
                    delete: vec![],
                },
            )
            .expect("commit");
        db.collect(next, 1, true).expect("collect leased");
        assert!(pages(&db) > 0);
        drop(lease);
        db.collect(next, 1, true).expect("collect retired");
        assert_eq!(pages(&db), 0);
        let verified =
            crate::verify_snapshot(copy.path(), generation, || false).expect("verify copy");
        assert_eq!(copied.root_digest, verified.root_digest);
        let files = FileStore::open_readonly(copy.path()).expect("open copy");
        let page = files
            .list()
            .expect("list")
            .into_iter()
            .find(|name| is_page(name))
            .expect("list page");
        std::fs::write(copy.path().join(page), b"damaged").expect("corrupt");
        assert!(matches!(
            crate::verify_snapshot(copy.path(), generation, || false),
            Err(Error::Invalid)
        ));
    }
}
