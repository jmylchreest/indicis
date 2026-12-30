//! Local write policy. All resulting objects remain ordinary v4 data.
use super::{
    BASE, Database, Error, FileStore, Map, Options, Path, Storage, Writer, binary, hash, latest,
    leaves_for, publish,
};
use std::io::Write;
const POLICY: &str = "range-layout-v1";
pub(in crate::engine::durable) fn rows(store: &FileStore) -> Result<usize, Error> {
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

const COLUMNS: &str = "string-columns-v1";
pub(in crate::engine::durable) fn compact_columns(store: &FileStore) -> Result<bool, Error> {
    if !store.contains(COLUMNS)? {
        return Ok(false);
    }
    match store.get(COLUMNS)?.as_slice() {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(Error::Invalid),
    }
}

/// Opt in to IRB7 for future file-backed bucket and range writes.
///
/// Upgrade all readers and recovery tools before enabling it. Disabling
/// does not rewrite existing blocks or change the outer compression codec.
/// # Errors
/// Rejects busy stores or filesystem failures.
pub fn configure_compact_columns(path: impl AsRef<Path>, enabled: bool) -> Result<(), Error> {
    persist(path.as_ref(), COLUMNS, &[u8::from(enabled)])
}

const PAGES: &str = "range-pages-v1";
/// Local packing hints. Routing and record identities stay independent of clustering.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageLayout {
    /// Estimated uncompressed bytes per independent block. Zero uses the existing limit.
    pub bytes: usize,
    /// Group scalar string values within a routing leaf. Empty disables grouping.
    pub cluster: String,
    /// Optional numeric secondary sort field.
    pub number: String,
}
impl PageLayout {
    fn label<'a>(&self, r: &'a super::Record) -> Option<&'a String> {
        match self.cluster.as_str() {
            "" => None,
            "text" => Some(&r.text),
            _ => r.fields.get(&self.cluster),
        }
    }
    const fn check(&self) -> Result<(), Error> {
        if self.bytes > super::super::CHUNK || self.cluster.len() > 256 || self.number.len() > 256 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[derive(Clone)]
pub(super) struct Packing {
    rows: usize,
    pages: PageLayout,
}
pub(super) fn target(store: &FileStore) -> Result<Packing, Error> {
    let pages: PageLayout = if store.contains(PAGES)? {
        serde_json::from_slice(&store.get(PAGES)?).map_err(|_| Error::Invalid)?
    } else {
        PageLayout::default()
    };
    pages.check()?;
    Ok(Packing {
        rows: rows(store)?,
        pages,
    })
}
impl Packing {
    // The ordered edit map determines group membership only under this policy.
    pub(super) fn fixed_rows(&self) -> Option<usize> {
        let p = &self.pages;
        (self.rows < binary::ROWS && p.bytes == 0 && p.cluster.is_empty() && p.number.is_empty())
            .then_some(self.rows)
    }
    pub(super) fn groups<'a>(&self, records: &mut [&'a super::Record]) -> bool {
        let p = &self.pages;
        if p.bytes == 0 && p.cluster.is_empty() && p.number.is_empty() && self.rows == binary::ROWS
        {
            return false;
        }
        if !p.cluster.is_empty() || !p.number.is_empty() {
            let key = |r: &'a super::Record| {
                let label = p.label(r);
                (
                    label,
                    if p.number.is_empty() {
                        None
                    } else {
                        r.number(&p.number)
                    },
                )
            };
            records.sort_by_key(|r| key(r));
        }
        true
    }
    pub(super) fn end(&self, rows: &[&super::Record]) -> usize {
        let max = self.rows.min(rows.len());
        if self.pages.bytes == 0 {
            return max;
        }
        let mut n = 0usize;
        let mut boundary = None;
        for (i, r) in rows[..max].iter().enumerate() {
            // Avoid splitting a cluster when the previous page is already
            // at least three quarters full. Oversize clusters still split.
            if i > 0
                && !self.pages.cluster.is_empty()
                && n >= self.pages.bytes - self.pages.bytes / 4
                && self.pages.label(rows[i - 1]) != self.pages.label(r)
            {
                boundary = Some(i);
            }
            n = n.saturating_add(binary::estimated_size(r));
            if n > self.pages.bytes {
                return boundary.unwrap_or_else(|| i.max(1));
            }
        }
        max
    }
}
/// Configure byte sizing and clustering for future imports, repacks and edits.
/// # Errors
/// Rejects unsupported sizes, busy stores and filesystem failures.
pub fn configure_pages(path: impl AsRef<Path>, pages: &PageLayout) -> Result<(), Error> {
    pages.check()?;
    persist(
        path.as_ref(),
        PAGES,
        &serde_json::to_vec(pages).map_err(|_| Error::Invalid)?,
    )
}

/// Set the maximum independently compressed rows per block for new file-backed
/// bucket and range writes, including imports. Use 4096 to restore ordinary packing.
/// # Errors
/// Rejects invalid targets, busy stores and uncertain I/O.
pub fn configure_block_rows(path: impl AsRef<Path>, rows: usize) -> Result<(), Error> {
    if !(1..=binary::ROWS).contains(&rows) {
        return Err(Error::Invalid);
    }
    persist(
        path.as_ref(),
        POLICY,
        &u32::try_from(rows).map_err(|_| Error::Limit)?.to_le_bytes(),
    )
}
fn persist(path: &Path, name: &str, data: &[u8]) -> Result<(), Error> {
    let store = FileStore::open(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&store.root).map_err(|_| Error::Unavailable)?;
    tmp.write_all(data)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|_| Error::Unavailable)?;
    tmp.persist(store.path(name)?)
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
    let mut sorted = crate::external::frames::Frames::bounded(scratch, &cancel, budget.workspace);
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
                sorted.push(bits.reverse_bits(), 0, &row)?;
            }
        }
        if count != leaf.directory.rows {
            return Err(Error::Invalid);
        }
    }
    let mut input = sorted.ordered_unique()?.peekable();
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

/// Return the stable v4 routing root for grouping independent changes.
/// Leaf splits preserve the root. This hint does not validate a key or
/// authorise reordering changes across visibility boundaries.
#[must_use]
pub fn range_root(namespace: &str, id: &str) -> u64 {
    hash(namespace, id) % BASE
}

impl RangeHeat {
    /// Charge a key to its exact v4 root and return the slot.
    pub fn record(&mut self, namespace: &str, id: &str, cost: u64) -> u64 {
        let slot = range_root(namespace, id);
        #[allow(clippy::cast_possible_truncation)] // The routing root uses only five bits.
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

/// A complete replay of one layout, including opens, reads and maintenance.
#[derive(Clone, Default)]
pub struct LayoutTrial {
    /// Physical ordering and target size used in the replay.
    pub pages: PageLayout,
    /// Whether the replay used a primary locator.
    pub locator: bool,
    /// Count of requested records, including misses.
    pub keys: u64,
    /// Total elapsed nanoseconds. Include locator preparation if appropriate.
    pub elapsed_ns: u64,
    /// Peak memory charge measured consistently across trials.
    pub peak_bytes: u64,
    /// Total host traffic, including the locator and writes.
    pub transfer_bytes: u64,
}
/// Choose the fastest measured layout within a memory ceiling.
///
/// Replay the
/// same keys and verify result parity before comparing. Ties prefer fewer
/// transferred bytes, then lower memory usage. No store settings are changed.
/// # Errors
/// Invalid or incomparable input returns Invalid. No fitting layout returns Limit.
pub fn recommend_layout(trials: &[LayoutTrial], budget: u64) -> Result<&LayoutTrial, Error> {
    if budget == 0 || trials.is_empty() {
        return Err(Error::Invalid);
    }
    for t in trials {
        t.pages.check()?;
        if t.keys == 0 || t.keys != trials[0].keys || t.peak_bytes == 0 || t.elapsed_ns == 0 {
            return Err(Error::Invalid);
        }
    }
    trials
        .iter()
        .filter(|t| t.peak_bytes <= budget)
        .min_by_key(|t| (t.elapsed_ns, t.transfer_bytes, t.peak_bytes))
        .ok_or(Error::Limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avoid_splitting_clusters_only_near_capacity() {
        let records: Vec<_> = (0..10)
            .map(|i| {
                let mut row = super::super::Record::new("n", i.to_string(), "payload");
                row.fields
                    .insert("path".into(), if i < 7 { "a" } else { "b" }.into());
                row
            })
            .collect();
        let refs = records.iter().collect::<Vec<_>>();
        let unit = binary::estimated_size(refs[0]);
        let mut layout = Packing {
            rows: 100,
            pages: PageLayout {
                cluster: "path".into(),
                bytes: unit * 9,
                ..Default::default()
            },
        };
        assert_eq!(layout.end(&refs), 7);
        layout.pages.cluster.clear();
        assert_eq!(layout.end(&refs), 9);
        layout.pages.bytes = 1;
        assert_eq!(layout.end(&refs), 1);
    }
}
