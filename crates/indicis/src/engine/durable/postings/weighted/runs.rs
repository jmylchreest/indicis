//! IMFP3 keeps runs in document order. A run can end inside a document,
//! so repeated hits at adjacent run boundaries must collapse to one ordinal.
use super::{
    Cursor, Digest, Error, HEADER, PAGE, PostingEntry, Record, Segment, Sha256, Storage, Weights,
    Zeroizing, codec, pack, page_name, posting_id, store_page,
};

pub(super) const MAGIC: &[u8; 5] = b"IMFP\x03";
const RUN: usize = 1 << 20;
const PAIR: usize = 5;
const REF: usize = 42;
const ROOT: usize = 1 << 20;

#[derive(Default)]
pub(in crate::engine::durable) struct Runs {
    docs: u32,
    base: u32,
    pairs: Zeroizing<Vec<u64>>,
    seen: Zeroizing<Vec<u64>>,
    terms: u32,
    directory: Zeroizing<Vec<u8>>,
    hashes: Vec<u8>,
    compression: u32,
}

impl Runs {
    pub(in crate::engine::durable) fn new(compression: u32) -> Self {
        Self {
            compression,
            ..Self::default()
        }
    }

    pub(in crate::engine::durable) fn add(
        &mut self,
        store: &mut impl Storage,
        row: &Record,
        weights: &Weights,
    ) -> Result<(), Error> {
        let doc = self.docs;
        self.docs = doc.checked_add(1).ok_or(Error::Limit)?;
        for (field, &weight) in &weights.fields {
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
            for gram in value.as_bytes().windows(3) {
                if self.pairs.len() == RUN || doc - self.base > u32::from(u16::MAX) {
                    self.flush(store)?;
                    self.base = doc;
                }
                let local = u16::try_from(doc - self.base).map_err(|_| Error::Limit)?;
                let key = u32::from_be_bytes([0, gram[0], gram[1], gram[2]]);
                self.pairs.push((u64::from(key) << 16) | u64::from(local));
            }
        }
        Ok(())
    }

    fn directory_page(&mut self, store: &mut impl Storage) -> Result<(), Error> {
        if !self.directory.is_empty() {
            if self.hashes.len() >= ROOT {
                return Err(Error::Limit);
            }
            let hash = store_page(store, std::mem::take(&mut self.directory), self.compression)?;
            self.hashes.extend_from_slice(&hash);
        }
        Ok(())
    }

    fn flush(&mut self, store: &mut impl Storage) -> Result<(), Error> {
        self.pairs.sort_unstable();
        self.pairs.dedup();
        let mut start = 0;
        while start < self.pairs.len() {
            let end = (start + PAGE / PAIR).min(self.pairs.len());
            let mut page = Zeroizing::new(Vec::with_capacity((end - start) * PAIR));
            for &pair in &self.pairs[start..end] {
                let key = usize::try_from(pair >> 16).map_err(|_| Error::Limit)?;
                let bit = 1_u64 << (key % 64);
                if self.seen.len() <= key / 64 {
                    self.seen.resize(key / 64 + 1, 0);
                }
                let word = &mut self.seen[key / 64];
                if *word & bit == 0 {
                    self.terms += 1;
                    *word |= bit;
                }
                page.extend_from_slice(&pair.to_be_bytes()[3..]);
            }
            if self.directory.len() + REF > PAGE {
                self.directory_page(store)?;
            }
            self.directory.extend_from_slice(&self.base.to_le_bytes());
            self.directory.extend_from_slice(&page[..3]);
            self.directory
                .extend_from_slice(&page[page.len() - PAIR..page.len() - 2]);
            self.directory
                .extend_from_slice(&store_page(store, page, self.compression)?);
            start = end;
        }
        self.pairs.clear();
        Ok(())
    }

    pub(in crate::engine::durable) fn publish(
        mut self,
        store: &mut impl Storage,
    ) -> Result<PostingEntry, Error> {
        self.flush(store)?;
        self.directory_page(store)?;
        let mut raw = Zeroizing::new(Vec::with_capacity(HEADER + self.hashes.len()));
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&self.docs.to_le_bytes());
        raw.extend_from_slice(&self.terms.to_le_bytes());
        raw.extend_from_slice(&self.hashes);
        let data = pack(raw, self.compression)?;
        let entry = PostingEntry {
            name: posting_id(&data),
            doc_count: self.docs,
            term_count: self.terms,
            compressed: self.compression != 0,
        };
        super::super::store_segment(store, entry, &data)
    }
}

impl Segment {
    pub(in crate::engine::durable) fn runs(&self) -> bool {
        self.raw.starts_with(MAGIC)
    }

    pub(super) fn validate_runs(&self) -> Result<(), Error> {
        let n = self.raw.len() - HEADER;
        if !n.is_multiple_of(32)
            || n > ROOT
            || (n == 0) != (self.terms == 0)
            || self.terms > 1 << 24
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn page(
        &self,
        hash: &[u8],
        read: &mut impl FnMut(&str) -> Result<Zeroizing<Vec<u8>>, Error>,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let bytes = read(&page_name(hash))?;
        if Sha256::digest(&bytes)[..] != *hash {
            return Err(Error::Invalid);
        }
        let raw = if self.compressed {
            codec::decode_limited(&bytes, PAGE as u64)?
        } else {
            bytes
        };
        if raw.is_empty() || raw.len() > PAGE {
            return Err(Error::Invalid);
        }
        Ok(raw)
    }

    pub(in crate::engine::durable) fn visit_runs(
        &self,
        grams: Option<&[[u8; 3]]>,
        mut read: impl FnMut(&str) -> Result<Zeroizing<Vec<u8>>, Error>,
        mut hit: impl FnMut(u32) -> bool,
    ) -> Result<(), Error> {
        if !self.runs() {
            return Ok(());
        }
        let mut previous = 0;
        for hash in self.raw[HEADER..].as_chunks::<32>().0 {
            let directory = self.page(hash, &mut read)?;
            if !directory.len().is_multiple_of(REF) {
                return Err(Error::Invalid);
            }
            for entry in directory.as_chunks::<REF>().0 {
                let base = Cursor(entry).u32()?;
                let (lo, hi) = (&entry[4..7], &entry[7..10]);
                if base < previous || base >= self.docs || lo > hi {
                    return Err(Error::Invalid);
                }
                previous = base;
                // Each page starts a fresh merge with the sorted alternatives.
                // A single gram can span pages and a new run can restart at a lower key.
                let mut wanted = grams.unwrap_or_default();
                if grams.is_some() {
                    wanted = &wanted[wanted.partition_point(|g| g.as_slice() < lo)..];
                    if wanted.first().is_none_or(|g| g.as_slice() > hi) {
                        continue;
                    }
                }
                let page = self.page(&entry[10..], &mut read)?;
                let (pairs, tail) = page.as_chunks::<PAIR>();
                if !tail.is_empty()
                    || page[..3] != *lo
                    || page[page.len() - PAIR..page.len() - 2] != *hi
                {
                    return Err(Error::Invalid);
                }
                let mut last = None;
                for pair in pairs {
                    let doc = base
                        .checked_add(u32::from(u16::from_be_bytes([pair[3], pair[4]])))
                        .ok_or(Error::Invalid)?;
                    if doc >= self.docs || last.is_some_and(|p| p >= pair) {
                        return Err(Error::Invalid);
                    }
                    last = Some(pair);
                    let key = &pair[..3];
                    while let Some((first, rest)) = wanted.split_first()
                        && first.as_slice() < key
                    {
                        wanted = rest;
                    }
                    if wanted.first().is_some_and(|g| g.as_slice() == key) && !hit(doc) {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn candidates(
        &self,
        store: &impl Storage,
        grams: &[[u8; 3]],
        workspace: usize,
        reads: &mut usize,
    ) -> Result<Option<Vec<u32>>, Error> {
        if grams.is_empty() || !grams.is_sorted() {
            return Ok(None);
        }
        let union = grams.len() > 1;
        let cap = workspace / size_of::<u32>();
        let mut hits = Vec::new();
        let mut sorted = 0;
        let mut overflow = false;
        self.visit_runs(
            Some(grams),
            |name| {
                *reads += 1;
                store.get(name)
            },
            |doc| {
                if hits.last() == Some(&doc) {
                    return true;
                }
                // One list is already in document order. Alternatives can
                // repeat a row across lists, so reclaim duplicates in place
                // before falling back and keep that prefix free of repeats.
                if union && hits.len() == cap && sorted < cap {
                    hits.sort_unstable();
                    hits.dedup();
                    sorted = hits.len();
                }
                if sorted != 0 && hits[..sorted].binary_search(&doc).is_ok() {
                    return true;
                }
                if hits.len() == cap || (!union && hits.last().is_some_and(|&prev| prev > doc)) {
                    overflow = true;
                    return false;
                }
                if hits.len() == hits.capacity() {
                    hits.reserve_exact((cap - hits.len()).min(hits.len().max(32)));
                }
                hits.push(doc);
                true
            },
        )?;
        if overflow {
            return Ok(None);
        }
        if union && sorted < hits.len() {
            hits.sort_unstable();
            hits.dedup();
        }
        Ok(Some(hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileStore;

    #[test]
    fn raw_vector_and_local_bounds() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("dir");
        let mut store = FileStore::open(dir.path())?;
        let mut runs = Runs::new(0);
        runs.add(
            &mut store,
            &Record::new("n", "a", "abc"),
            &Weights::default(),
        )?;
        let entry = runs.publish(&mut store)?;
        assert_eq!(
            entry.name,
            "post-3e338b9acd7a8bb8d01fa6c9a471a783734efbaae84225295dd8b4d2a6018fa9"
        );
        let mut malformed = Runs::new(0);
        malformed.docs = 1;
        malformed.pairs.push(1);
        let invalid = malformed.publish(&mut store)?;
        let segment = Segment::read(&store, &invalid)?.expect("segment");
        assert_eq!(
            segment.intersect(&store, &["\0\0\0"], RUN, &mut 0),
            Err(Error::Invalid)
        );
        Ok(())
    }

    #[test]
    fn alternatives_share_pages_and_return_unique_ordinals() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("dir");
        let mut store = FileStore::open(dir.path())?;
        let weights = Weights::default();
        let mut runs = Runs::new(0);
        // AAA gives 1, 2 and aaa gives 0, 2 in the same page.
        for (id, text) in ["aaa", "AAA", "AAAaaa"].into_iter().enumerate() {
            runs.add(
                &mut store,
                &Record::new("n", id.to_string(), text),
                &weights,
            )?;
        }
        runs.flush(&mut store)?;
        runs.add(&mut store, &Record::new("n", "3", "zzz"), &weights)?;
        let entry = runs.publish(&mut store)?;
        let segment = Segment::read(&store, &entry)?.expect("segment");
        let grams = [*b"AAA", *b"aaa"];
        let mut reads = 0;
        assert_eq!(
            segment.candidates(&store, &grams, 12, &mut reads)?,
            Some(vec![0, 1, 2])
        );
        assert_eq!(reads, 2, "one directory and one matching data page");
        let mut overflow_reads = 0;
        assert_eq!(
            segment.candidates(&store, &[*b"AAA", *b"aaa", *b"zzz"], 8, &mut overflow_reads)?,
            None
        );
        assert_eq!(overflow_reads, 2, "stop reading once a scan is required");
        assert_eq!(segment.candidates(&store, &[], 12, &mut 0)?, None);
        assert_eq!(
            segment.candidates(&store, &[*b"AAA", *b"aaa", *b"zzz"], 16, &mut 0)?,
            Some(vec![0, 1, 2, 3])
        );
        let mut all = 0;
        segment.visit_runs(
            None,
            |name| {
                all += 1;
                store.get(name)
            },
            |_| panic!("validation must not emit ordinals"),
        )?;
        assert_eq!(all, 3, "full validation must read both data pages");
        Ok(())
    }

    #[test]
    fn hot_list_and_split_row() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("dir");
        let mut store = FileStore::open(dir.path())?;
        let weights = Weights::default();
        let mut runs = Runs::new(0);
        let row = Record::new("n", "a", "aaa");
        for _ in 0..65537 {
            runs.add(&mut store, &row, &weights)?;
        }
        runs.add(
            &mut store,
            &Record::new("n", "b", "a".repeat(RUN + 3)),
            &weights,
        )?;
        let entry = runs.publish(&mut store)?;
        assert_eq!(entry.term_count, 1);
        let segment = Segment::read(&store, &entry)?.expect("segment");
        assert_eq!(segment.intersect(&store, &["aaa"], 4, &mut 0)?, None);
        assert_eq!(
            segment.intersect(&store, &["aaa"], RUN, &mut 0)?,
            Some((0..65538).collect())
        );
        assert_eq!(
            segment.intersect(&store, &["bbb"], 0, &mut 0)?,
            Some(vec![])
        );
        Ok(())
    }

    // Concatenating Lyndon words of lengths one and three gives every
    // 64-symbol trigram once. Close the cycle with its first two bytes.
    fn corpus() -> String {
        let mut text = String::new();
        for a in 32_u8..96 {
            text.push(char::from(a));
            for b in a..96 {
                for c in a + 1..96 {
                    text.extend([a, b, c].map(char::from));
                }
            }
        }
        text.push_str("  ");
        text
    }

    #[test]
    #[ignore = "writes hundreds of MiB of generated postings"]
    fn weighted_boundary() -> Result<(), Error> {
        let weights = Weights::default();
        for (docs, trim) in [(32, 0), (249, 14), (249, 13), (249, 12), (320, 0)] {
            let dir = tempfile::tempdir().expect("dir");
            let mut store = FileStore::open(dir.path())?;
            let mut runs = Runs::new(0);
            let mut row = Record::new("n", "a", corpus());
            let start = std::time::Instant::now();
            for i in 0..docs {
                if i + 1 == docs {
                    row.text.truncate(row.text.len() - trim);
                }
                runs.add(&mut store, &row, &weights)?;
            }
            let allocation = runs.pairs.capacity() * 8
                + runs.seen.capacity() * 8
                + runs.directory.capacity()
                + runs.hashes.capacity();
            let entry = runs.publish(&mut store)?;
            assert_eq!(entry.term_count, 1 << 18);
            let build = start.elapsed();
            drop(store);
            let store = FileStore::open(dir.path())?;
            let sizes: Vec<_> = store
                .list()?
                .iter()
                .filter(|n| n.starts_with("plist-") || n.starts_with("post-"))
                .map(|n| store.get(n).expect("data").len())
                .collect();
            let legacy = 13 + (docs + 7) * (1 << 18) - trim;
            eprintln!(
                "legacy={legacy} build={build:?} buffers={allocation} stored={} objects={}",
                sizes.iter().sum::<usize>(),
                sizes.len()
            );
            for _ in 0..2 {
                let start = std::time::Instant::now();
                let segment = Segment::read(&store, &entry)?.expect("segment");
                let mut reads = 0;
                assert_eq!(
                    segment.intersect(&store, &["   "], RUN, &mut reads)?,
                    Some((0..entry.doc_count).collect())
                );
                eprintln!("lookup={:?} reads={}", start.elapsed(), reads + 1);
            }
        }
        Ok(())
    }
}
