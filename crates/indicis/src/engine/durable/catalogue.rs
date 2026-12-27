//! Generation-wide summaries are only valid for a fully authorised collection.
use super::{
    Database, Deserialize, Error, Manifest, Map, Serialize, Storage, Zeroizing, binary::Page,
    codec, fragments::Fragments, read_block, valid_block,
};
use std::collections::HashMap;

// A text ID is its first row ordinal within this generation. Its first slot
// holds the frequency with the high bit set. Subsequent slots reference it.
const FIRST: u32 = 1 << 31;
// A duplicate-frequency slot is four bytes. The entire optional column
// must fit one decoded object and leave the high bit free for FIRST.
// Larger generations still work without the catalogue.
const MAX_CATALOGUE_ROWS: usize = (super::LIMIT / 4) as usize;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalogue {
    pub totals: Map<u64, [usize; 2]>,
    pub ids: Option<String>,
}

impl Catalogue {
    pub fn validate(&self, m: &Manifest) -> Result<(), Error> {
        let n = m
            .blocks
            .values()
            .flatten()
            .try_fold(0usize, |sum, b| sum.checked_add(b.count))
            .ok_or(Error::Limit)?;
        if n > MAX_CATALOGUE_ROWS
            || self.ids.as_ref().is_some_and(|s| !valid_block(s))
            || self.totals.len() > 49
            || self.totals.get(&0).is_none_or(|counts| counts[0] != n)
            || self.totals.values().any(|&[total, unique]| {
                total > n || unique > total || (self.ids.is_none() && total != unique)
            })
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn build(texts: &[&str]) -> Result<(Self, Zeroizing<Vec<u8>>), Error> {
        let mut ids = Zeroizing::new(Vec::<u32>::with_capacity(texts.len()));
        // Repeated histories may have millions of rows but only a handful of texts.
        let mut seen = HashMap::with_capacity(texts.len().min(4096));
        let mut first = vec![0u64; texts.len().div_ceil(64)];
        for (i, &text) in texts.iter().enumerate() {
            let origin = *seen.entry(text).or_insert(i);
            if origin == i {
                ids.push(FIRST + 1);
                first[i / 64] |= 1 << (i % 64);
            } else {
                ids[origin] += 1;
                ids.push(u32::try_from(origin).map_err(|_| Error::Limit)?);
            }
        }
        let unique = seen.len();
        drop(seen);
        let mut bytes = Zeroizing::new(Vec::new());
        if unique != texts.len() {
            bytes.reserve_exact(texts.len() * 4);
            for id in ids.iter() {
                bytes.extend(id.to_le_bytes());
            }
        }
        let mut totals = Map::new();
        totals.insert(0, [texts.len(), unique]);
        let fragments = Fragments::build(texts);
        for (key, list) in &fragments.lists {
            let total = list.iter().map(|v| v.count_ones() as usize).sum();
            let unique = list
                .iter()
                .zip(&first)
                .map(|(a, b)| (a & b).count_ones() as usize)
                .sum();
            totals.insert(*key, [total, unique]);
        }
        Ok((Self { totals, ids: None }, bytes))
    }
    fn load(
        &self,
        store: &impl Storage,
        compression: Option<u32>,
    ) -> Result<Zeroizing<Vec<u8>>, Error> {
        let Some(name) = &self.ids else {
            return Ok(Zeroizing::default());
        };
        let data = store.get(name)?;
        codec::check_size(data.len())?;
        if store.block_id(&data) != *name {
            return Err(Error::Invalid);
        }
        // Historical catalogues always wrote gzip. New ones follow the manifest.
        let expected = self.totals[&0][0].checked_mul(4).ok_or(Error::Limit)?;
        let raw = if compression == Some(0) {
            data
        } else {
            codec::decode_limited(&data, expected as u64)?
        };
        if raw.len() != expected {
            return Err(Error::Invalid);
        }
        Ok(raw)
    }
    pub fn frequency<S: Storage>(
        &self,
        store: &S,
        compression: Option<u32>,
    ) -> Result<impl Fn(usize) -> Result<usize, Error> + use<S>, Error> {
        let ids = self.load(store, compression)?;
        Ok(move |i: usize| {
            if ids.is_empty() {
                return Ok(1);
            }
            let slot = |j: usize| -> Result<u32, Error> {
                let start = j.checked_mul(4).ok_or(Error::Invalid)?;
                let raw = ids
                    .get(start..)
                    .and_then(|v| v.get(..4))
                    .ok_or(Error::Invalid)?;
                Ok(u32::from_le_bytes(
                    raw.try_into().map_err(|_| Error::Invalid)?,
                ))
            };
            let v = slot(i)?;
            let head = if v < FIRST { slot(v as usize)? } else { v };
            if head <= FIRST || (head - FIRST) as usize > ids.len() / 4 {
                return Err(Error::Invalid);
            }
            Ok((head - FIRST) as usize)
        })
    }
}

type Built = Option<(Catalogue, Zeroizing<Vec<u8>>)>;
impl<S: Storage> Database<S> {
    fn build_catalogue(&self, m: &Manifest) -> Result<Built, Error> {
        let mut slots = MAX_CATALOGUE_ROWS;
        for b in m.blocks.values().flatten() {
            let Some(left) = slots.checked_sub(b.count) else {
                return Ok(None);
            };
            slots = left;
        }
        let mut budget = 512usize << 20;
        let mut buffers = Vec::new();
        for b in m.blocks.values().flatten() {
            if !b.binary {
                return Ok(None);
            }
            let raw = read_block(&self.store, b)?;
            let Some(left) = budget.checked_sub(raw.len()) else {
                return Ok(None);
            };
            budget = left;
            buffers.push((raw, b.count));
        }
        let mut texts = Vec::new();
        for (raw, count) in &buffers {
            texts.extend(Page::open(raw, *count)?.rows.into_iter().map(|r| r.text));
        }
        Ok(Some(Catalogue::build(&texts)?))
    }
    pub(super) fn summarise(&mut self, m: &mut Manifest) -> Result<(), Error> {
        m.catalogue = None;
        if let Some((mut catalogue, ids)) = self.build_catalogue(m)? {
            if !ids.is_empty() {
                let bytes = match codec::encode(ids, self.compression()) {
                    Ok(data) => data,
                    // A complete optional summary must also fit after compression.
                    Err(Error::Limit) => return Ok(()),
                    Err(e) => return Err(e),
                };
                let name = self.store.block_id(&bytes);
                if let Err(e) = self.store.create(&name, &bytes)
                    && (e != Error::AlreadyExists || self.store.get(&name)? != bytes)
                {
                    return Err(e);
                }
                catalogue.ids = Some(name);
            }
            m.catalogue = Some(catalogue);
        }
        Ok(())
    }
    pub(super) fn check_catalogue(&self, m: &Manifest) -> Result<(), Error> {
        if let Some(c) = &m.catalogue {
            let (expected, ids) = self.build_catalogue(m)?.ok_or(Error::Invalid)?;
            if expected.totals != c.totals || ids != c.load(&self.store, m.compression)? {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
