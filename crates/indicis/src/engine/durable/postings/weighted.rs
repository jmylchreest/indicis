//! IMFP v1. A bucket-local union of raw trigrams across searchable fields.
//! Keep the sorted dictionary packed even while cached. Each seven-byte entry
//! holds three literal bytes and the absolute end of one delta-varint list.
//! Scores, field boundaries and permissions remain the exact verifier's job.
use super::{
    Cursor, Error, LIMIT, PostingEntry, Storage, Zeroizing, codec, posting_id, read_varint,
    write_varint,
};
use crate::{Record, Weights};
use std::collections::HashMap;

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
        let mut raw = Zeroizing::new(Vec::with_capacity(HEADER + self.bytes));
        raw.extend_from_slice(MAGIC);
        raw.extend_from_slice(&self.docs.to_le_bytes());
        raw.extend_from_slice(&term_count.to_le_bytes());
        let mut end = HEADER + STRIDE * entries.len();
        for (key, (_, bytes)) in &entries {
            end += bytes.len();
            raw.extend_from_slice(key);
            raw.extend_from_slice(&u32::try_from(end).map_err(|_| Error::Limit)?.to_le_bytes());
        }
        for (_, (_, bytes)) in entries {
            raw.extend_from_slice(&bytes);
        }
        let data = if compression == 0 {
            raw
        } else {
            codec::encode(raw, compression)?
        };
        if data.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        let entry = PostingEntry {
            name: posting_id(&data),
            doc_count: self.docs,
            term_count,
            compressed: compression != 0,
        };
        match store.create(&entry.name, &data) {
            Ok(()) | Err(Error::AlreadyExists) => Ok(entry),
            Err(e) => Err(e),
        }
    }
}

pub(in crate::engine::durable) struct Segment {
    raw: Zeroizing<Vec<u8>>,
    docs: u32,
    terms: usize,
}
impl Segment {
    pub(in crate::engine::durable) fn read(
        store: &impl Storage,
        entry: &PostingEntry,
    ) -> Result<Option<Self>, Error> {
        entry.validate()?;
        let data = store.get(&entry.name)?;
        if posting_id(&data) != entry.name {
            return Err(Error::Invalid);
        }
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
        if &c.fixed::<5>()? != MAGIC || c.u32()? != entry.doc_count || c.u32()? != entry.term_count
        {
            return Err(Error::Invalid);
        }
        let terms = entry.term_count as usize;
        if terms > c.0.len() / STRIDE {
            return Err(Error::Invalid);
        }
        let mut end = HEADER + terms * STRIDE;
        let mut prev = None;
        for _ in 0..terms {
            let key = c.fixed::<3>()?;
            let next = c.u32()? as usize;
            if prev.is_some_and(|p| p >= key) || next <= end || next > raw.len() {
                return Err(Error::Invalid);
            }
            prev = Some(key);
            end = next;
        }
        if end != raw.len() {
            return Err(Error::Invalid);
        }
        Ok(Some(Self {
            raw,
            docs: entry.doc_count,
            terms,
        }))
    }

    pub(in crate::engine::durable) fn approx_bytes(&self) -> usize {
        self.raw.capacity()
    }

    fn list(&self, gram: &[u8]) -> Result<&[u8], Error> {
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
                    return self.raw.get(start..end).ok_or(Error::Invalid);
                }
            }
        }
        Ok(&[])
    }

    pub(in crate::engine::durable) fn intersect(
        &self,
        terms: &[&str],
        workspace: usize,
    ) -> Result<Option<Vec<u32>>, Error> {
        let mut lists = Vec::new();
        for gram in terms.iter().flat_map(|t| t.as_bytes().windows(3)) {
            let bytes = self.list(gram)?;
            if bytes.is_empty() {
                return Ok(Some(Vec::new()));
            }
            lists.push(bytes);
        }
        lists.sort_unstable_by_key(|l| l.len());
        let Some(first) = lists.first() else {
            return Ok(None);
        };
        let bound = first.len().min(self.docs as usize);
        if bound > workspace / size_of::<u32>() {
            return Ok(None);
        }
        let mut hits = Vec::with_capacity(bound);
        // A subset of necessary grams is conservative. Bound work on repetitive queries.
        for (i, list) in lists.iter().take(12).enumerate() {
            let (mut pos, mut doc, mut keep, mut index) = (0, 0_u32, 0, 0);
            while pos < list.len() {
                let delta = read_varint(list, &mut pos)?;
                doc = doc.checked_add(delta).ok_or(Error::Invalid)?;
                if delta == 0 || doc > self.docs {
                    return Err(Error::Invalid);
                }
                let id = doc - 1;
                if i == 0 {
                    hits.push(id);
                    continue;
                }
                while index < hits.len() && hits[index] < id {
                    index += 1;
                }
                if index == hits.len() {
                    break;
                }
                if hits[index] == id {
                    hits[keep] = id;
                    keep += 1;
                    index += 1;
                }
            }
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
