//! Reuse only a verified block that the current packing policy would emit intact.
use super::super::{Block, Record, Rows};
use super::{Edits, Error, Map, Storage, Writer, belongs, decode, directory, hash};
use std::{collections::HashMap, ptr, sync::Arc};

#[derive(Default)]
pub(in super::super) struct Reuse {
    // Hold the original Arcs through packing. Replacements get fresh allocations,
    // so even a same-key edit can never match a discarded record's address.
    originals: HashMap<*const Record, (Block, Rows, u64)>,
    // Positions count materialised rows only. Fully reused neighbours can
    // have the same position and are consumed in original directory order.
    pub(super) skipped: std::collections::VecDeque<(usize, Block, Boundary)>,
    pub(super) prior: Option<String>,
}

impl Reuse {
    pub(super) fn remember(&mut self, block: Block, rows: &Rows, level: u32, bytes: u64) {
        if block.binary
            && block.codec == Some(level)
            && block.latest == rows.first().map(|r| r.time)
            && let Some(first) = rows.first()
        {
            self.originals
                .insert(Arc::as_ptr(first), (block, rows.clone(), bytes));
        }
    }

    pub(in super::super) fn take(&mut self, rows: &[&Record]) -> Option<(Block, u64)> {
        let (block, original, bytes) = self.originals.remove(&ptr::from_ref(*rows.first()?))?;
        (original.len() == rows.len()
            && original
                .iter()
                .zip(rows)
                .all(|(a, b)| ptr::eq(a.as_ref(), *b)))
        .then_some((block, bytes))
    }
}

/// The upper key is taken before chronological sorting within a block.
/// The sum covers every original row, including fields outside the key.
pub(super) struct Boundary {
    pub(super) upper: (String, String),
    pub(super) bytes: usize,
}
pub(super) struct Bounds {
    pub(super) name: String,
    pub(super) rows: usize,
    pub(super) ends: Box<[Boundary]>,
}

impl Bounds {
    fn charge(&self) -> usize {
        // Include space for the routing map node and string allocations.
        256 + self.name.capacity()
            + self
                .ends
                .iter()
                .map(|end| {
                    size_of::<Boundary>() + 64 + end.upper.0.capacity() + end.upper.1.capacity()
                })
                .sum::<usize>()
    }
}

#[derive(Default)]
pub(super) struct Routes {
    entries: Map<u64, Bounds>,
    bytes: usize,
}

impl Routes {
    pub(super) fn take(&mut self, id: u64) -> Option<Bounds> {
        let old = self.entries.remove(&id)?;
        self.bytes -= old.charge();
        Some(old)
    }

    pub(super) fn retain(&mut self, id: u64, bounds: Bounds) -> usize {
        self.take(id);
        let charge = bounds.charge();
        // No payload cache. Untracked leaves take the ordinary verified path.
        if self.bytes + charge <= 4 << 20 {
            self.bytes += charge;
            self.entries.insert(id, bounds);
        }
        self.bytes
    }
}

// The same record, route and fingerprint checks apply on cold and warm paths.
impl Writer<'_> {
    pub(super) fn fetch_stored(&self, block: &Block) -> Result<super::Zeroizing<Vec<u8>>, Error> {
        let data = self.db.store.get(&block.name)?;
        if let Some(m) = &self.db.store.monitor {
            m.count(1, |s| &mut s.leaf_block_reads);
            m.count(data.len() as u64, |s| &mut s.leaf_read_bytes);
        }
        Ok(data)
    }

    pub(super) fn load_rows(
        &self,
        id: u64,
        block: Block,
        rows: &mut Edits,
        reuse: Option<&mut Reuse>,
    ) -> Result<usize, Error> {
        block.validate()?;
        let raw = super::super::decode_block(&self.db.store, &block, self.fetch_stored(&block)?)?;
        let decoded = raw.len() as u64;
        if let Some(m) = &self.db.store.monitor {
            m.count(decoded, |s| &mut s.leaf_decoded_bytes);
        }
        let batch = decode(&raw, &block)?;
        drop(raw);
        if super::super::fingerprint(batch.iter().map(AsRef::as_ref), &self.db.head.weights)
            != block.grams
        {
            return Err(Error::Invalid);
        }
        if let Some(reuse) = reuse {
            reuse.remember(block, &batch, self.db.compression(), decoded);
        }
        let mut bytes = 0usize;
        for row in batch {
            self.db.head.weights.check_record(&row)?;
            if !belongs(id, hash(&row.namespace, &row.id)) {
                return Err(Error::Invalid);
            }
            bytes = bytes.saturating_add(super::binary::estimated_size(&row));
            if rows
                .insert((row.namespace.clone(), row.id.clone()), Some(row))
                .is_some()
            {
                return Err(Error::Invalid);
            }
        }
        Ok(bytes)
    }

    // Each interval ends at the largest exact key assigned to the block.
    // A net insert/delete shifts later groups until alignment is restored.
    pub(super) fn rewrite_indexed(
        &mut self,
        id: u64,
        entry: &directory::DirEntry,
        bounds: Bounds,
        edits: Edits,
    ) -> Result<Option<String>, Error> {
        let reading = self.db.store.clock();
        let blocks = directory::read_all(&self.db.store, entry)?;
        let mut edits = edits.into_iter().peekable();
        let mut rows = Edits::new();
        let mut reuse = Reuse::default();
        for (i, (block, end)) in blocks.into_iter().zip(bounds.ends).enumerate() {
            self.check()?;
            let last = i + 1 == entry.count;
            let touches = |key: &(String, String)| last || key <= &end.upper;
            if rows.len().is_multiple_of(bounds.rows)
                && !edits.peek().is_some_and(|(key, _)| touches(key))
            {
                reuse.skipped.push_back((rows.len(), block, end));
                continue;
            }
            self.load_rows(id, block, &mut rows, Some(&mut reuse))?;
            while let Some((key, value)) = edits.next_if(|(key, _)| touches(key)) {
                if value.is_some() {
                    rows.insert(key, value);
                } else {
                    rows.remove(&key);
                }
            }
        }
        if let Some((m, start)) = reading {
            m.add(start, |s| &mut s.leaf_read_ns);
            let skipped = reuse.skipped.len() as u64;
            if skipped != 0 {
                m.count(skipped, |s| &mut s.leaf_skipped_blocks);
                m.count(skipped, |s| &mut s.reused_blocks);
                reuse.prior = Some(bounds.name);
            }
        }
        self.build_with(id, rows, reuse)
    }
}
