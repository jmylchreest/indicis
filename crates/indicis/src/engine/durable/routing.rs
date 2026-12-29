//! Low hash bits preserve the original bucket assignment at depth five.
//! Encode a prefix as `(marker | low_bits) - 32` so legacy IDs stay unchanged.
use super::{Database, Digest, Error, Manifest, Serialize, Sha256, Storage, decode, read_block};

const BASE: u64 = 32;
pub(super) const MAX_DEPTH: u32 = 62;

pub(super) fn hash(ns: &str, id: &str) -> u64 {
    let mut h = Sha256::new();
    h.update((ns.len() as u64).to_le_bytes());
    h.update(ns.as_bytes());
    h.update(id.as_bytes());
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&h.finalize()[..8]);
    u64::from_le_bytes(bytes)
}

pub(super) const fn marker(id: u64) -> u64 {
    1 << (id + BASE).ilog2()
}

pub(super) fn parent(id: u64) -> Option<u64> {
    let bit = marker(id);
    (bit > BASE).then(|| ((bit / 2) | ((id + BASE) & (bit / 2 - 1))) - BASE)
}

pub(super) const fn children(id: u64) -> [u64; 2] {
    let bit = marker(id);
    [id + bit, id + 2 * bit]
}

impl Manifest {
    fn split(&self, id: u64) -> bool {
        self.splits.binary_search(&id).is_ok()
    }

    fn leaf(&self, id: u64) -> bool {
        id <= (1 << (MAX_DEPTH + 1)) - 1 - BASE
            && parent(id).is_none_or(|p| self.split(p))
            && !self.split(id)
    }

    pub(super) fn validate_routing(&self) -> Result<(), Error> {
        if (self.version != 4 && (self.version == 3) == self.splits.is_empty())
            || self.splits.windows(2).any(|pair| pair[0] >= pair[1])
            || self.splits.iter().any(|&id| {
                id >= (1 << MAX_DEPTH) - BASE || parent(id).is_some_and(|p| !self.split(p))
            })
            || self
                .blocks
                .keys()
                .chain(self.directory.keys())
                .chain(self.postings.keys())
                .any(|&id| !self.leaf(id))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn route(&self, ns: &str, id: &str) -> u64 {
        let bits = hash(ns, id);
        let mut bit = BASE;
        loop {
            let slot = (bit | (bits & (bit - 1))) - BASE;
            if !self.split(slot) {
                return slot;
            }
            bit <<= 1;
        }
    }
}

/// One logical leaf. Placement belongs to the host.
#[derive(Debug, Serialize)]
pub struct Partition {
    /// Stable ID of this hash prefix.
    pub id: u64,
    /// Parent ID for a sibling merge, absent for legacy buckets.
    pub parent: Option<u64>,
    /// Number of low hash bits used for this leaf.
    pub depth: u32,
    /// Live records in this leaf.
    pub rows: usize,
    /// Primary block count.
    pub blocks: usize,
}

/// A routing map pinned to a committed generation.
#[derive(Debug, Serialize)]
pub struct Routing {
    /// Expected generation for the next operation.
    pub generation: u64,
    /// Stored manifest version.
    pub version: u8,
    /// All disjoint leaves, including empty ranges.
    pub partitions: Vec<Partition>,
}

/// Logical owner of a key within a particular snapshot.
#[derive(Debug, Serialize)]
pub struct PartitionLocation {
    /// Snapshot used to resolve the key.
    pub generation: u64,
    /// Leaf ID, independent of record existence.
    pub partition: u64,
}

impl<S: Storage> Database<S> {
    /// Attribute key traffic to a logical leaf without looking up the record.
    #[must_use]
    pub fn locate(&self, key: &super::Key) -> PartitionLocation {
        PartitionLocation {
            generation: self.generation(),
            partition: self.head.route(&key.namespace, &key.id),
        }
    }

    /// Inspect the current logical ranges before selecting a split or merge.
    #[must_use]
    pub fn routing(&self) -> Routing {
        let partitions = (0..BASE)
            .chain(self.head.splits.iter().flat_map(|&p| children(p)))
            .filter(|&id| !self.head.split(id))
            .map(|id| {
                let blocks = self.head.blocks.get(&id).map_or(&[][..], Vec::as_slice);
                Partition {
                    id,
                    parent: parent(id),
                    depth: marker(id).ilog2(),
                    rows: blocks.iter().map(|b| b.count).sum(),
                    blocks: blocks.len(),
                }
            })
            .collect();
        Routing {
            generation: self.generation(),
            version: self.head.version,
            partitions,
        }
    }

    /// Split one leaf under the exclusive writer lease. Preserves version 4 or opts into version 3.
    /// # Errors
    /// Rejects stale generations, non-leaves, excessive depth and failed validation or I/O.
    pub fn split_partition(&mut self, expected: u64, id: u64) -> Result<u64, Error> {
        self.check(expected)?;
        if !self.head.leaf(id) {
            return Err(Error::Invalid);
        }
        if marker(id).ilog2() >= MAX_DEPTH {
            return Err(Error::Limit);
        }
        let mut next = self.head.clone();
        let at = next.splits.partition_point(|&s| s < id);
        next.splits.insert(at, id);
        self.migrate(next, &[id], &children(id))
    }

    /// Merge two leaf siblings by parent ID. The final version 3 merge returns to version 2.
    /// # Errors
    /// Rejects stale generations, missing or subdivided siblings and failed validation or I/O.
    pub fn merge_partition(&mut self, expected: u64, id: u64) -> Result<u64, Error> {
        self.check(expected)?;
        let at = self
            .head
            .splits
            .binary_search(&id)
            .map_err(|_| Error::Invalid)?;
        let pair = children(id);
        if pair.iter().any(|&child| self.head.split(child)) {
            return Err(Error::Invalid);
        }
        let mut next = self.head.clone();
        next.splits.remove(at);
        self.migrate(next, &pair, &[id])
    }

    fn migrate(
        &mut self,
        mut next: Manifest,
        sources: &[u64],
        targets: &[u64],
    ) -> Result<u64, Error> {
        if next.version != 4 {
            next.version = if next.splits.is_empty() { 2 } else { 3 };
        }
        // Catalogue ordinals span the collection. Posting ordinals are local.
        next.catalogue = None;
        let mut keys = std::collections::HashSet::new();
        for &source in sources {
            next.postings.remove(&source);
            next.directory.remove(&source);
            for block in next.blocks.remove(&source).unwrap_or_default() {
                let rows = decode(&read_block(&self.store, &block)?, &block)?;
                let mut groups = [Vec::new(), Vec::new()];
                for row in &rows {
                    self.head.weights.check_record(row)?;
                    if self.head.route(&row.namespace, &row.id) != source
                        || !keys.insert((row.namespace.clone(), row.id.clone()))
                    {
                        return Err(Error::Invalid);
                    }
                    let target = next.route(&row.namespace, &row.id);
                    let i = targets
                        .iter()
                        .position(|&t| t == target)
                        .ok_or(Error::Invalid)?;
                    groups[i].push(row.as_ref());
                }
                for (&target, group) in targets.iter().zip(groups) {
                    let blocks = next.blocks.entry(target).or_default();
                    if group.len() == block.count {
                        blocks.push(block.clone());
                    } else {
                        self.pack_rows(
                            target,
                            blocks,
                            group,
                            false,
                            None,
                            &mut super::ranges::Reuse::default(),
                        )?;
                    }
                }
            }
        }
        next.blocks.retain(|_, blocks| !blocks.is_empty());
        next.validate_routing()?;
        // Read staged bytes back before cutover. A key must occur exactly once
        // and visit_checked verifies its new route and pruning metadata.
        let mut untouched = std::mem::take(&mut next.blocks);
        for id in targets {
            if let Some(blocks) = untouched.remove(id) {
                next.blocks.insert(*id, blocks);
            }
        }
        self.clear_cache();
        self.visit_checked(&next, &[], usize::MAX, &|| false, |_, row| {
            if !keys.remove(&(row.namespace.clone(), row.id.clone())) {
                return Err(Error::Invalid);
            }
            Ok(())
        })?;
        if !keys.is_empty() {
            return Err(Error::Invalid);
        }
        next.blocks.append(&mut untouched);
        self.advance(next)
    }
}
