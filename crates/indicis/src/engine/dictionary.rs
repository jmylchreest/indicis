//! Exact string interning shared by timeline builders and paged search.
use super::Error;
use zeroize::Zeroizing;
pub(super) fn slot(i: usize) -> Result<u32, Error> {
    u32::try_from(i).map_err(|_| Error::Limit)
}

#[derive(Clone, Copy)]
pub(super) struct Id {
    start: u32,
    end: u32,
}
impl Id {
    pub(super) fn add(pool: &mut String, value: &str) -> Result<Self, Error> {
        let start = slot(pool.len())?;
        let end = slot(pool.len().checked_add(value.len()).ok_or(Error::Limit)?)?;
        pool.push_str(value);
        Ok(Self { start, end })
    }
    pub(super) fn get(self, pool: &str) -> &str {
        &pool[self.start as usize..self.end as usize]
    }
}
#[derive(Default)]
pub(super) struct Strings {
    // Never grow a filled block. This avoids leaving old copies behind after reallocations.
    blocks: Vec<Zeroizing<String>>,
    entries: Vec<(u32, Id)>,
}
impl Strings {
    #[cfg(feature = "segments")]
    pub(super) fn add(&mut self, value: &str) -> Result<u32, Error> {
        self.append(value, 65536)
    }
    fn append(&mut self, value: &str, capacity: usize) -> Result<u32, Error> {
        if self
            .blocks
            .last()
            .is_none_or(|b| b.capacity() - b.len() < value.len())
        {
            self.blocks.push(Zeroizing::new(String::with_capacity(
                value.len().max(capacity),
            )));
        }
        let ordinal = slot(self.entries.len())?;
        let block = slot(self.blocks.len() - 1)?;
        let id = Id::add(&mut self.blocks[block as usize], value)?;
        self.entries.push((block, id));
        Ok(ordinal)
    }
    pub(super) fn get(&self, id: u32) -> &str {
        let (block, range) = self.entries[id as usize];
        range.get(&self.blocks[block as usize])
    }
    #[cfg(feature = "segments")]
    pub(super) const fn len(&self) -> usize {
        self.entries.len()
    }
    #[cfg(feature = "segments")]
    pub(super) fn iter(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .map(|(block, range)| range.get(&self.blocks[*block as usize]))
    }
}
#[derive(Default)]
pub(super) struct Dictionary {
    values: Strings,
    hash: std::hash::RandomState,
    table: hashbrown::HashTable<u32>,
}
impl Dictionary {
    #[cfg(feature = "segments")]
    pub(super) fn intern(&mut self, value: &str) -> Result<u32, Error> {
        let mut budget = usize::MAX;
        self.intern_charged(value, &mut budget)
    }
    pub(super) fn intern_charged(&mut self, value: &str, left: &mut usize) -> Result<u32, Error> {
        use std::hash::BuildHasher;
        let hash = self.hash.hash_one(value);
        if let Some(&id) = self.table.find(hash, |&id| self.values.get(id) == value) {
            return Ok(id);
        }
        // Budget a 12-byte location, frequency slot and hash table slack.
        // Charge pooled string capacity when allocated, including spare bytes.
        let mut remaining = left.checked_sub(40).ok_or(Error::Limit)?;
        let capacity = value.len().max((remaining / 8).min(65536));
        if self
            .values
            .blocks
            .last()
            .is_none_or(|b| b.capacity() - b.len() < value.len())
        {
            remaining = remaining.checked_sub(capacity).ok_or(Error::Limit)?;
        }
        let id = self.values.append(value, capacity)?;
        *left = remaining;
        self.table
            .insert_unique(hash, id, |&i| self.hash.hash_one(self.values.get(i)));
        Ok(id)
    }
    #[cfg(feature = "segments")]
    pub(super) fn finish(self) -> Strings {
        self.values
    }
}
