//! Local write policy. All resulting objects remain ordinary v4 data.
use super::{
    BASE, Database, Error, FileStore, Map, Options, Path, Storage, Writer, binary, hash, latest,
    leaves_for, publish,
};
use std::io::Write;
const POLICY: &str = "range-layout-v1";
pub(super) fn target(store: &FileStore) -> Result<usize, Error> {
    if !store.contains(POLICY)? {
        return Ok(binary::ROWS);
    }
    let data = store.get(POLICY)?;
    let n = u32::from_le_bytes(data.as_slice().try_into().map_err(|_| Error::Invalid)?) as usize;
    if !(1..=binary::ROWS).contains(&n) {
        return Err(Error::Invalid);
    }
    Ok(n)
}

/// Set the maximum independently compressed rows per block for future range
/// writes and stream imports. Use 4096 to restore ordinary packing.
/// # Errors
/// Rejects invalid targets, busy stores and uncertain I/O.
pub fn configure_block_rows(path: impl AsRef<Path>, rows: usize) -> Result<(), Error> {
    if !(1..=binary::ROWS).contains(&rows) {
        return Err(Error::Invalid);
    }
    let store = FileStore::open(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&store.root).map_err(|_| Error::Unavailable)?;
    tmp.write_all(&u32::try_from(rows).map_err(|_| Error::Limit)?.to_le_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|_| Error::Unavailable)?;
    tmp.persist(store.path(POLICY)?)
        .map_err(|_| Error::Unavailable)?;
    store.sync()
}

/// Admission bounds for one host-scheduled maintenance step.
#[derive(Clone, Copy)]
pub struct RepackBudget {
    /// Maximum rows in the selected root.
    pub rows: usize,
    /// Maximum encoded primary bytes read.
    pub bytes: u64,
    /// Limit newly created immutable data and manifest bytes.
    pub write_bytes: u64,
    /// External sort run size in bytes.
    pub workspace: usize,
    /// Target rows per leaf. Smaller targets split hot ranges, larger ones merge cold ranges.
    pub leaf_rows: usize,
}
/// Cost and publication result for one root.
#[derive(serde::Serialize, Default)]
pub struct RepackReport {
    /// Resulting generation. Unchanged when the root was already packed.
    pub generation: u64,
    /// Number of rows rewritten.
    pub rows: usize,
    /// Primary bytes admitted.
    pub bytes: u64,
    /// Newly written object bytes, excluding sort scratch.
    pub written_bytes: u64,
    /// Previous leaf count.
    pub before: usize,
    /// Resulting leaf count.
    pub after: usize,
}

/// Repack one of 32 v4 root slots while preserving untouched roots.
///
/// The host selects slots and schedules work. Sorted runs use private scratch.
/// # Errors
/// Rejects stale generations, damaged objects, exhausted budgets or cancellation.
pub fn repack_range(
    path: &Path,
    expected: u64,
    slot: u64,
    budget: RepackBudget,
    scratch: &Path,
    cancel: impl Fn() -> bool,
) -> Result<RepackReport, Error> {
    if slot >= BASE || !(1..=binary::ROWS).contains(&budget.leaf_rows) || expected == 0 {
        return Err(Error::Invalid);
    }
    let store = FileStore::open(path)?;
    if latest(&store, &cancel)? != expected {
        return Err(Error::Expired);
    }
    let head = super::super::paged_root(&store, expected)?;
    if head.version != 4 {
        return Err(Error::Unavailable);
    }
    let mut stats = RepackReport {
        generation: expected,
        ..RepackReport::default()
    };
    let mut writer = Writer {
        block_rows: target(&store)?,
        leaf_rows: budget.leaf_rows,
        db: Database::from_manifest(store.share()?, head.clone(), Options::default()),
        cancel: &cancel,
    };
    writer.db.store.remaining = Some(budget.write_bytes);
    let mut sorted = crate::external::Sort::bounded(scratch, budget.workspace);
    for item in leaves_for(&head, &store, &cancel, Some(slot)) {
        let leaf = item?;
        stats.before += 1;
        let mut count = 0;
        for block in super::super::directory::read_all(&store, &leaf.directory)? {
            writer.check()?;
            block.validate()?;
            stats.bytes = stats
                .bytes
                .checked_add(store.size(&block.name)?)
                .filter(|&b| b <= budget.bytes)
                .ok_or(Error::Limit)?;
            stats.rows = stats
                .rows
                .checked_add(block.count)
                .filter(|&n| n <= budget.rows)
                .ok_or(Error::Limit)?;
            let raw = super::super::read_block(&store, &block)?;
            let rows = super::decode(&raw, &block)?;
            if super::super::fingerprint(rows.iter().map(AsRef::as_ref), &head.weights)
                != block.grams
            {
                return Err(Error::Invalid);
            }
            count += rows.len();
            for row in rows {
                head.weights.check_record(&row)?;
                let bits = hash(&row.namespace, &row.id);
                if !super::belongs(leaf.id, bits) {
                    return Err(Error::Invalid);
                }
                let bytes = serde_json::to_vec(&*row).map_err(|_| Error::Invalid)?;
                let size = bytes.len();
                sorted.push((bits.reverse_bits(), bytes), size)?;
            }
        }
        if count != leaf.directory.rows {
            return Err(Error::Invalid);
        }
    }
    let mut input = sorted
        .ordered()?
        .map(|item| {
            let (key, bytes) = item?;
            Ok((
                key.reverse_bits(),
                serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?,
            ))
        })
        .peekable();
    let Some(name) = writer.consume(slot, Map::new(), budget.leaf_rows, &mut input)? else {
        return Ok(stats);
    };
    if input.next().is_some() {
        return Err(Error::Invalid);
    }
    writer.db.head.ranges.insert(slot, name.clone());
    let mut total = 0;
    for item in leaves_for(&writer.db.head, &store, &cancel, Some(slot)) {
        total += item?.directory.rows;
        stats.after += 1;
    }
    if total != stats.rows {
        return Err(Error::Invalid);
    }
    if head.ranges.get(&slot) != Some(&name) {
        writer.check()?;
        stats.generation = expected.checked_add(1).ok_or(Error::Limit)?;
        writer.db.head.generation = stats.generation;
        publish(&mut writer.db.store, &writer.db.head)?;
    }
    stats.written_bytes = budget.write_bytes - writer.db.store.remaining.ok_or(Error::Invalid)?;
    Ok(stats)
}

/// Host-owned heat samples. Call step once per scheduling interval.
/// Each interval halves prior activity. A successful split remains in effect
/// until the score falls to the cold threshold.
#[derive(Default)]
pub struct RangeHeat {
    scores: [u64; 32],
    split: [bool; 32],
}

/// Thresholds for adapting leaf sizes. Use a smaller leaf size in the repack
/// budget for hot roots. Cold roots return to the maximum leaf size.
#[derive(Clone, Copy)]
pub struct HeatThresholds {
    /// Minimum score for splitting.
    pub hot: u64,
    /// Maximum score for merging. Must be strictly less than hot.
    pub cold: u64,
}

impl RangeHeat {
    /// Charge a key to its exact v4 root and return the slot.
    pub fn record(&mut self, namespace: &str, id: &str, cost: u64) -> u64 {
        let slot = hash(namespace, id) % BASE;
        let value = &mut self.scores[slot as usize];
        *value = value.saturating_add(cost);
        slot
    }

    /// Current decaying scores in root order.
    #[must_use]
    pub const fn scores(&self) -> &[u64; 32] {
        &self.scores
    }

    /// Run at most one eligible split or merge. Prioritise hot roots.
    /// Failed steps keep their previous scores for retry.
    /// # Errors
    /// Rejects invalid thresholds and propagates repack errors.
    pub fn step(
        &mut self,
        path: &Path,
        expected: u64,
        thresholds: HeatThresholds,
        mut budget: RepackBudget,
        scratch: &Path,
        cancel: impl Fn() -> bool,
    ) -> Result<Option<(u64, RepackReport)>, Error> {
        if thresholds.hot <= thresholds.cold
            || budget.leaf_rows == 0
            || budget.leaf_rows >= binary::ROWS
        {
            return Err(Error::Invalid);
        }
        let choice = (0..32)
            .filter(|&i| !self.split[i] && self.scores[i] >= thresholds.hot)
            .max_by_key(|&i| self.scores[i])
            .or_else(|| {
                (0..32)
                    .filter(|&i| self.split[i] && self.scores[i] <= thresholds.cold)
                    .min_by_key(|&i| self.scores[i])
            });
        let result = if let Some(i) = choice {
            if self.split[i] {
                budget.leaf_rows = binary::ROWS;
            }
            let report = repack_range(path, expected, i as u64, budget, scratch, cancel)?;
            self.split[i] = !self.split[i];
            Some((i as u64, report))
        } else {
            None
        };
        for score in &mut self.scores {
            *score /= 2;
        }
        Ok(result)
    }
}
