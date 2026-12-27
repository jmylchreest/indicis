//! Immutable timeline for strict primary-text queries.
use super::{Error, Filter, Key, Order, Record, Request};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use zeroize::{Zeroize, Zeroizing};
mod format;
pub use format::RecentMerge;
mod rotate;

const DELETED: u32 = u32::MAX;
const MAX_ROWS: usize = 4_000_000;
fn slot(i: usize) -> Result<u32, Error> {
    u32::try_from(i).map_err(|_| Error::Limit)
}

#[derive(Clone, Copy)]
struct Id {
    start: u32,
    end: u32,
}
impl Id {
    fn add(pool: &mut String, value: &str) -> Result<Self, Error> {
        let start = slot(pool.len())?;
        let end = slot(pool.len().checked_add(value.len()).ok_or(Error::Limit)?)?;
        pool.push_str(value);
        Ok(Self { start, end })
    }
    fn get(self, pool: &str) -> &str {
        &pool[self.start as usize..self.end as usize]
    }
}
struct Row {
    rank: u32,
    time: i64,
    ns: u32,
    id: Id,
    text: u32,
    extra: Option<Box<Record>>,
}
impl Drop for Row {
    fn drop(&mut self) {
        self.time.zeroize();
    }
}
#[derive(Default)]
struct Strings {
    // Never grow a filled block. This avoids leaving old copies behind after reallocations.
    blocks: Vec<Zeroizing<String>>,
    entries: Vec<(u32, Id)>,
}
impl Strings {
    fn add(&mut self, value: &str) -> Result<u32, Error> {
        if self
            .blocks
            .last()
            .is_none_or(|b| b.capacity() - b.len() < value.len())
        {
            self.blocks.push(Zeroizing::new(String::with_capacity(
                value.len().max(65536),
            )));
        }
        let ordinal = slot(self.entries.len())?;
        let block = slot(self.blocks.len() - 1)?;
        let id = Id::add(&mut self.blocks[block as usize], value)?;
        self.entries.push((block, id));
        Ok(ordinal)
    }
    fn get(&self, id: u32) -> &str {
        let (block, range) = self.entries[id as usize];
        range.get(&self.blocks[block as usize])
    }
    const fn len(&self) -> usize {
        self.entries.len()
    }
    fn iter(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .map(|(block, range)| range.get(&self.blocks[*block as usize]))
    }
}
#[derive(Default)]
struct Dictionary {
    values: Strings,
    hash: std::hash::RandomState,
    table: hashbrown::HashTable<u32>,
}
impl Dictionary {
    fn intern(&mut self, value: &str) -> Result<u32, Error> {
        use std::hash::BuildHasher;
        let hash = self.hash.hash_one(value);
        if let Some(&id) = self.table.find(hash, |&id| self.values.get(id) == value) {
            return Ok(id);
        }
        let id = self.values.add(value)?;
        self.table
            .insert_unique(hash, id, |&i| self.hash.hash_one(self.values.get(i)));
        Ok(id)
    }
    fn finish(self) -> Strings {
        self.values
    }
}

#[derive(Default)]
struct Posting {
    prefix: u32,
    last: u32,
    bytes: Vec<u8>,
    count: usize,
}
impl Drop for Posting {
    fn drop(&mut self) {
        self.bytes.zeroize();
        self.prefix.zeroize();
        self.last.zeroize();
        self.count.zeroize();
    }
}
impl Posting {
    fn add(&mut self, id: u32) {
        if self.count != 0 && self.last == id {
            return;
        }
        if self.bytes.is_empty() && id == self.prefix {
            self.prefix += 1;
            self.count += 1;
            self.last = id;
            return;
        }
        let mut delta = id - self.last;
        while delta >= 128 {
            self.bytes.push((delta.to_le_bytes()[0] & 127) | 128);
            delta >>= 7;
        }
        self.bytes.push(delta.to_le_bytes()[0]);
        self.last = id;
        self.count += 1;
    }
    fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        let mut bytes = self.bytes.iter();
        let mut last = self.prefix.saturating_sub(1);
        (0..self.prefix).chain(std::iter::from_fn(move || {
            let mut delta = 0;
            for shift in (0..=28).step_by(7) {
                let b = *bytes.next()?;
                delta |= u32::from(b & 127) << shift;
                if b < 128 {
                    last += delta;
                    return Some(last);
                }
            }
            None
        }))
    }
}
/// A sealed batch of upserts and deletions ordered by time.
#[derive(Default)]
pub struct Segment {
    ids: String,
    names: Strings,
    texts: Strings,
    rows: Vec<Row>,
    keys: Vec<u32>,
    positions: Vec<u32>,
    offsets: Vec<u32>,
    grams: HashMap<[u8; 3], Posting>,
}
impl Segment {
    /// Build from a stream. The last occurrence of each key wins. Deletions win over writes.
    /// # Errors
    /// Invalid records, keys or oversized batches fail before publication.
    pub fn build(
        records: impl IntoIterator<Item = Record>,
        delete: impl IntoIterator<Item = Key>,
    ) -> Result<Self, Error> {
        let mut ids = String::new();
        let mut names = Dictionary::default();
        let mut texts = Dictionary::default();
        let records = records.into_iter();
        let mut rows = Vec::with_capacity(records.size_hint().0.min(MAX_ROWS));
        for mut r in records {
            if rows.len() >= MAX_ROWS {
                return Err(Error::Limit);
            }
            r.validate()?;
            let ns = names.intern(&r.namespace)?;
            let text = texts.intern(&r.text)?;
            let id = Id::add(&mut ids, &r.id)?;
            r.id.clear();
            let time = r.time;
            let extra = if r.tags.is_empty()
                && r.metrics.is_empty()
                && r.nulls.is_empty()
                && r.fields.is_empty()
                && r.numbers.is_empty()
                && r.vectors.is_empty()
            {
                None
            } else {
                r.text.zeroize();
                r.namespace.clear();
                Some(Box::new(r))
            };
            rows.push(Row {
                rank: 0,
                time,
                ns,
                id,
                text,
                extra,
            });
        }
        for key in delete {
            if key.namespace.is_empty()
                || key.id.is_empty()
                || key.namespace.len() > 256
                || key.id.len() > 1024
            {
                return Err(Error::Invalid);
            }
            if rows.len() >= MAX_ROWS {
                return Err(Error::Limit);
            }
            rows.push(Row {
                rank: 0,
                time: 0,
                ns: names.intern(&key.namespace)?,
                id: Id::add(&mut ids, &key.id)?,
                text: DELETED,
                extra: None,
            });
        }
        let mut seg = Self {
            names: names.finish(),
            ids,
            texts: texts.finish(),
            rows,
            ..Self::default()
        };
        seg.normalise()?;
        seg.build_postings()?;
        Ok(seg)
    }
    fn identity(&self, pos: u32) -> (&str, &str) {
        let row = &self.rows[pos as usize];
        (self.names.get(row.ns), row.id.get(&self.ids))
    }
    fn normalise(&mut self) -> Result<(), Error> {
        // Keep namespace order and the leading ID bytes inline during the sort.
        // Compare full IDs on prefix collisions, including embedded NULs.
        let mut names: Vec<_> = (0..slot(self.names.len())?).collect();
        names.sort_unstable_by_key(|&i| self.names.get(i));
        let mut order = vec![0; names.len()];
        for (rank, n) in names.into_iter().enumerate() {
            order[n as usize] = slot(rank)?;
        }
        let mut keys = Vec::with_capacity(self.rows.len());
        for (i, r) in self.rows.iter().enumerate() {
            let mut prefix = [0; 8];
            let id = r.id.get(&self.ids).as_bytes();
            let n = id.len().min(prefix.len());
            prefix[..n].copy_from_slice(&id[..n]);
            keys.push((order[r.ns as usize], u64::from_be_bytes(prefix), slot(i)?));
        }
        keys.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| self.identity(a.2).1.cmp(self.identity(b.2).1))
                .then_with(|| b.2.cmp(&a.2))
        });
        let mut keep = vec![true; keys.len()];
        for w in keys.windows(2) {
            if w[0].0 == w[1].0
                && w[0].1 == w[1].1
                && self.identity(w[0].2) == self.identity(w[1].2)
            {
                keep[w[1].2 as usize] = false;
            }
        }
        let mut rank = 0;
        for (_, _, i) in keys {
            let pos = i as usize;
            if keep[pos] {
                self.rows[pos].rank = rank;
                rank += 1;
            }
        }
        let mut live = keep.into_iter();
        self.rows.retain(|_| live.next() == Some(true));
        let mut used = vec![DELETED; self.texts.len()];
        for row in &self.rows {
            if row.text != DELETED {
                used[row.text as usize] = 0;
            }
        }
        if used.contains(&DELETED) {
            let mut live_texts = Strings::default();
            for (id, value) in used.iter_mut().zip(self.texts.iter()) {
                if *id != DELETED {
                    *id = live_texts.add(value)?;
                }
            }
            self.texts = live_texts;
            for row in &mut self.rows {
                if row.text != DELETED {
                    row.text = used[row.text as usize];
                }
            }
        }
        self.rows
            .sort_unstable_by(|a, b| b.time.cmp(&a.time).then_with(|| a.rank.cmp(&b.rank)));
        self.reindex()
    }
    fn reindex(&mut self) -> Result<(), Error> {
        let mut keys = vec![DELETED; self.rows.len()];
        for (i, row) in self.rows.iter().enumerate() {
            let entry = keys.get_mut(row.rank as usize).ok_or(Error::Invalid)?;
            if *entry != DELETED {
                return Err(Error::Invalid);
            }
            *entry = slot(i)?;
        }
        if keys
            .windows(2)
            .any(|w| self.identity(w[0]) >= self.identity(w[1]))
        {
            return Err(Error::Invalid);
        }
        self.keys = keys;
        // Prefix sums give a single flat occurrence list instead of one allocation per term.
        self.offsets = vec![0; self.texts.len() + 1];
        for r in &self.rows {
            if r.text != DELETED {
                self.offsets[r.text as usize] += 1;
            }
        }
        let mut total = 0;
        for count in &mut self.offsets {
            total += *count;
            *count = total;
        }
        self.positions = vec![0; total as usize];
        for (i, row) in self.rows.iter().enumerate().rev() {
            if row.text != DELETED {
                let index = &mut self.offsets[row.text as usize];
                *index -= 1;
                self.positions[*index as usize] = slot(i)?;
            }
        }
        Ok(())
    }
    fn occurrences(&self, text: u32) -> &[u32] {
        let n = text as usize;
        &self.positions[self.offsets[n] as usize..self.offsets[n + 1] as usize]
    }
    fn build_postings(&mut self) -> Result<(), Error> {
        // Keep the first gram in each slot hot. Collisions use the full-key map.
        let size = if self.texts.len() >= 1024 { 4096 } else { 64 };
        let mut hot: Vec<Option<([u8; 3], Posting)>> =
            std::iter::repeat_with(|| None).take(size).collect();
        for (i, text) in self.texts.iter().enumerate() {
            let id = slot(i)?;
            for w in text.as_bytes().windows(3) {
                let key = [w[0], w[1], w[2]];
                let n = u32::from_le_bytes([w[0], w[1], w[2], 0]);
                let index = (n.wrapping_mul(2_654_435_769) >> 20) as usize & (size - 1);
                let (cached, posting) = hot[index].get_or_insert_with(|| (key, Posting::default()));
                if *cached == key {
                    posting.add(id);
                } else {
                    self.grams.entry(key).or_default().add(id);
                }
            }
        }
        self.grams.extend(hot.into_iter().flatten());
        Ok(())
    }
    fn candidates(&self, terms: &[&str], cancel: &impl Fn() -> bool) -> Result<Candidates, Error> {
        let mut rare: Option<&Posting> = None;
        for term in terms {
            for gram in term.as_bytes().windows(3) {
                let Some(list) = self.grams.get(gram) else {
                    return Ok(Candidates::empty());
                };
                if rare.is_none_or(|best| list.count < best.count) {
                    rare = Some(list);
                }
            }
        }
        let all = Candidates::All(0..slot(self.rows.len())?);
        let Some(list) = rare else { return Ok(all) };
        if list.count > self.texts.len() / 4 {
            return Ok(all);
        }
        let mut ids = Vec::new();
        for text in list.ids() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let positions = self.occurrences(text);
            if ids.len() + positions.len() > self.rows.len() / 4 {
                return Ok(all);
            }
            ids.extend_from_slice(positions);
        }
        ids.sort_unstable();
        Ok(Candidates::Sparse(ids.into_iter()))
    }
}
enum Candidates {
    All(std::ops::Range<u32>),
    Sparse(std::vec::IntoIter<u32>),
}
impl Candidates {
    const fn empty() -> Self {
        Self::All(0..0)
    }
}
impl Iterator for Candidates {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        match self {
            Self::All(it) => it.next(),
            Self::Sparse(it) => it.next(),
        }
    }
}

#[derive(Clone)]
struct Layer {
    seg: Arc<Segment>,
    visible: Arc<Vec<bool>>,
}
impl Layer {
    fn new(seg: Arc<Segment>) -> Self {
        let visible = Arc::new(seg.rows.iter().map(|r| r.text != DELETED).collect());
        Self { seg, visible }
    }
    fn hide(&mut self, newer: &Segment, mut hidden: impl FnMut(u32)) {
        let old = &self.seg;
        for &key in &newer.keys {
            let id = newer.identity(key);
            if let Ok(k) = old.keys.binary_search_by(|&n| old.identity(n).cmp(&id)) {
                let pos = old.keys[k];
                if self.visible[pos as usize] {
                    Arc::make_mut(&mut self.visible)[pos as usize] = false;
                    hidden(pos);
                }
            }
        }
    }
    fn records(&self) -> impl Iterator<Item = Record> + '_ {
        let seg = &self.seg;
        seg.rows
            .iter()
            .zip(self.visible.iter())
            .filter(|(_, live)| **live)
            .map(|(row, _)| {
                let mut record = Record::new(
                    seg.names.get(row.ns),
                    row.id.get(&seg.ids),
                    seg.texts.get(row.text),
                );
                record.time = row.time;
                if let Some(extra) = &row.extra {
                    record.fields.clone_from(&extra.fields);
                    record.tags.clone_from(&extra.tags);
                    record.metrics.clone_from(&extra.metrics);
                    record.nulls.clone_from(&extra.nulls);
                    record.numbers.clone_from(&extra.numbers);
                    record.vectors.clone_from(&extra.vectors);
                }
                record
            })
    }
}
/// Unranked matching against the complete primary text. Empty queries match all rows.
#[derive(Clone, Copy, Debug)]
pub enum CandidateQuery<'a> {
    /// Literal, case-sensitive prefix, preserving whitespace.
    Prefix(&'a str),
    /// Ordered ASCII subsequence ignoring case. Pass through non-ASCII inputs
    /// so the caller's Unicode folding and smart-case rules cannot lose matches.
    Subsequence(&'a str),
}

impl CandidateQuery<'_> {
    pub(super) fn matcher(self) -> impl Fn(&str) -> bool {
        let unicode_query = matches!(self, Self::Subsequence(q) if !q.is_ascii());
        move |text| match self {
            Self::Prefix(prefix) => text.starts_with(prefix),
            Self::Subsequence(query) => {
                let mut bytes = text.bytes();
                unicode_query
                    || !text.is_ascii()
                    || query
                        .bytes()
                        .all(|q| bytes.any(|b| b.eq_ignore_ascii_case(&q)))
            }
        }
    }
}

/// Compact newest-first reader over caller-authorised immutable segments.
/// Append in publication order. Replacing or compacting invalidates older clones.
#[derive(Clone, Default)]
pub struct Segments {
    layers: Vec<Layer>,
    epoch: Arc<AtomicU64>,
    generation: u64,
}
const MAX_LAYERS: usize = 256;

impl Segments {
    /// Open independent layers in publication order, checking each key once.
    /// Keys include tombstones. For overlapping updates use [`Self::append`].
    /// The temporary set borrows identifiers and is discarded before returning.
    /// # Errors
    /// Returns [`Error::Invalid`] for a repeated namespace and ID across layers,
    /// or [`Error::Limit`] for a failed key reservation.
    pub fn from_disjoint(segments: impl IntoIterator<Item = Segment>) -> Result<Self, Error> {
        Self::from_disjoint_shared(segments.into_iter().map(Arc::new))
    }
    /// Like [`Self::from_disjoint`] with shared immutable segments.
    /// # Errors
    /// The same validation and generation checks apply.
    pub fn from_disjoint_shared(
        segments: impl IntoIterator<Item = Arc<Segment>>,
    ) -> Result<Self, Error> {
        let mut layers = Vec::new();
        for segment in segments {
            layers.push(Layer::new(segment));
        }
        let size = layers.iter().try_fold(0usize, |n, layer| {
            n.checked_add(layer.seg.keys.len()).ok_or(Error::Limit)
        })?;
        let mut seen = HashSet::new();
        seen.try_reserve(size).map_err(|_| Error::Limit)?;
        for layer in &layers {
            for &key in &layer.seg.keys {
                if !seen.insert(layer.seg.identity(key)) {
                    return Err(Error::Invalid);
                }
            }
        }
        drop(seen);
        let generation = layers.len() as u64;
        let mut view = Self {
            layers,
            epoch: Arc::new(AtomicU64::new(generation)),
            generation,
        };
        if view.layers.len() >= MAX_LAYERS {
            view.layers = view.repack()?;
        }
        Ok(view)
    }

    /// Add a delta, hiding any replaced keys regardless of event timestamp.
    /// # Errors
    /// Rejects stale writers and failed compaction before updating the lineage.
    pub fn append(&mut self, segment: Segment) -> Result<(), Error> {
        self.append_shared(Arc::new(segment))
    }
    /// Like [`Self::append`] with shared immutable segments.
    /// # Errors
    /// The same validation and generation checks apply.
    pub fn append_shared(&mut self, segment: Arc<Segment>) -> Result<(), Error> {
        self.append_tracking(segment, None)
    }

    /// Append and report newly hidden slots in the original flattened execution
    /// order. Slots include earlier hidden keys and reset on compaction.
    /// # Errors
    /// Like [`Self::append_shared`], rejects stale or full views.
    pub fn append_projected(&mut self, segment: Arc<Segment>) -> Result<Vec<usize>, Error> {
        let mut hidden = Vec::new();
        self.append_tracking(segment, Some(&mut hidden))?;
        Ok(hidden)
    }

    fn append_tracking(
        &mut self,
        segment: Arc<Segment>,
        mut hidden: Option<&mut Vec<usize>>,
    ) -> Result<(), Error> {
        let rebuilt = if self.layers.len() >= MAX_LAYERS - 1 {
            // Incremental host projections require a full key export when
            // compaction renumbers slots. Signal that boundary before mutation.
            if hidden.is_some() {
                return Err(Error::Limit);
            }
            Some(self.repack()?)
        } else {
            None
        };
        self.advance()?;
        if let Some(layers) = rebuilt {
            self.layers = layers;
        }
        let mut base = 0;
        for layer in &mut self.layers {
            let seg = Arc::clone(&layer.seg);
            layer.hide(&segment, |pos| {
                if let Some(slots) = &mut hidden {
                    let text = seg.rows[pos as usize].text;
                    // reindex groups occurrences in increasing row order.
                    let offset = seg.occurrences(text).partition_point(|&p| p < pos);
                    slots.push(base + seg.offsets[text as usize] as usize + offset);
                }
            });
            base += seg.positions.len();
        }
        self.layers.push(Layer::new(segment));
        Ok(())
    }
    fn advance(&mut self) -> Result<(), Error> {
        let next = self.generation.checked_add(1).ok_or(Error::Limit)?;
        self.epoch
            .compare_exchange(self.generation, next, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Cancelled)?;
        self.generation = next;
        Ok(())
    }
    /// Generation for validating asynchronous responses.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
    /// Check against the same in-memory lineage before displaying a page.
    #[must_use]
    pub fn current(&self, generation: u64) -> bool {
        self.generation == generation && self.epoch.load(Ordering::Acquire) == generation
    }
    /// Combine all visible records into one new base. Old files remain caller-owned.
    /// # Errors
    /// Rejects stale views and oversized output.
    pub fn compact(&mut self) -> Result<(), Error> {
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        let merged = Segment::build(self.layers.iter().flat_map(Layer::records), [])?;
        self.advance()?;
        self.layers = vec![Layer::new(Arc::new(merged))];
        Ok(())
    }
    /// The sole segment after compaction, if the view is still current.
    #[must_use]
    pub fn single(&self) -> Option<&Segment> {
        if self.layers.len() == 1 && self.current(self.generation) {
            Some(&self.layers[0].seg)
        } else {
            None
        }
    }
    /// Number of visible occurrences across all layers.
    /// # Errors
    /// Stale views have no readable counts.
    pub fn count(&self) -> Result<usize, Error> {
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        Ok(self
            .layers
            .iter()
            .map(|l| l.visible.iter().filter(|&&v| v).count())
            .sum())
    }
    /// Stream borrowed (namespace, ID) pairs in unspecified order, without paging
    /// or collapsing repeated text. Only visible keys accepted by `allow` are yielded.
    /// Recheck subsequence matches before ranking. Discard partial results on
    /// [`Error::Cancelled`], yielded once if cancelled or the generation changes.
    /// For asynchronous use, check [`Self::current`] before publishing results.
    pub fn candidates<'a>(
        &'a self,
        query: CandidateQuery<'a>,
        mut allow: impl FnMut(&str, &str) -> bool + 'a,
        mut cancel: impl FnMut() -> bool + 'a,
    ) -> impl Iterator<Item = Result<(&'a str, &'a str), Error>> + 'a {
        // Match each distinct text once per layer, then expand its execution list.
        let matches = query.matcher();
        let mut layers = self.layers.iter().peekable();
        let mut text = 0_u32;
        let mut positions = std::slice::Iter::default();
        let mut verified = false;
        let mut done = false;
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            loop {
                if cancel() || !self.current(self.generation) {
                    done = true;
                    return Some(Err(Error::Cancelled));
                }
                let layer = *layers.peek()?;
                let seg = &layer.seg;
                if let Some(&pos) = positions.next() {
                    if layer.visible[pos as usize] {
                        let (ns, id) = seg.identity(pos);
                        if !allow(ns, id) {
                            continue;
                        }
                        // Defer reading the shared text until an execution is eligible.
                        if !verified {
                            if !matches(seg.texts.get(seg.rows[pos as usize].text)) {
                                positions = std::slice::Iter::default();
                                continue;
                            }
                            verified = true;
                        }
                        return Some(Ok((ns, id)));
                    }
                } else if text as usize == seg.texts.len() {
                    layers.next();
                    text = 0;
                } else {
                    verified = false;
                    positions = seg.occurrences(text).iter();
                    text += 1;
                }
            }
        })
        .fuse()
    }

    /// Borrow visible execution keys in the group order used by
    /// [`Self::candidate_batches`]. A group may be empty after replacement.
    /// Only use this mapping for the same generation of a pre-authorised view.
    pub fn execution_groups(&self) -> impl Iterator<Item = impl Iterator<Item = (&str, &str)>> {
        self.groups_from(0)
    }

    /// Visible groups added by the most recent append, in scan order.
    pub fn latest_execution_groups(
        &self,
    ) -> impl Iterator<Item = impl Iterator<Item = (&str, &str)>> {
        self.groups_from(self.layers.len().saturating_sub(1))
    }

    fn groups_from(
        &self,
        start: usize,
    ) -> impl Iterator<Item = impl Iterator<Item = (&str, &str)>> {
        self.layers.iter().skip(start).flat_map(|layer| {
            (0..layer.seg.texts.len()).map(move |i| {
                let seg = &layer.seg;
                seg.positions[seg.offsets[i] as usize..seg.offsets[i + 1] as usize]
                    .iter()
                    .filter(|&&p| layer.visible[p as usize])
                    .map(|&p| seg.identity(p))
            })
        })
    }

    /// Match groups in windows of at most 1024 for hosts with costly callback
    /// crossings. Set one byte per group with an eligible execution. The second
    /// callback receives a mask of matching groups over that same window.
    /// Hosts must still check each execution before delivery. Return false to stop.
    /// # Errors
    /// A concurrent update invalidates all masks and returns [`Error::Cancelled`].
    pub fn candidate_batches(
        &self,
        query: CandidateQuery<'_>,
        mut allow: impl FnMut(&mut [u8]) -> bool,
        mut emit: impl FnMut(&[u8]) -> bool,
    ) -> Result<(), Error> {
        let matches = query.matcher();
        let mut mask = [0; 1024];
        'layers: for layer in &self.layers {
            let texts = &layer.seg.texts;
            for start in (0..texts.len()).step_by(mask.len()) {
                if !self.current(self.generation) {
                    return Err(Error::Cancelled);
                }
                let size = mask.len().min(texts.len() - start);
                let flags = &mut mask[..size];
                flags.fill(0);
                if !allow(flags) {
                    break 'layers;
                }
                if !self.current(self.generation) {
                    return Err(Error::Cancelled);
                }
                for (i, flag) in flags.iter_mut().enumerate() {
                    if *flag != 0 {
                        *flag = u8::from(matches(texts.get(slot(start + i)?)));
                    }
                }
                if flags.contains(&1) && !emit(flags) {
                    break 'layers;
                }
            }
        }
        if self.current(self.generation) {
            Ok(())
        } else {
            Err(Error::Cancelled)
        }
    }

    /// Find literal fragments in the primary text, newest first.
    /// # Errors
    /// Rejects other query profiles, revision requirements, stale views and cancellation.
    pub fn recent(
        &self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        Ok(self
            .selected(q, &allow, &cancel, q.offset, q.limit)?
            .into_iter()
            .map(|hit| Key {
                namespace: hit.ns.into(),
                id: hit.id.into(),
            })
            .collect())
    }
    fn selected(
        &self,
        q: &Request,
        allow: &impl Fn(&str, &str) -> bool,
        cancel: &impl Fn() -> bool,
        mut skip: usize,
        limit: usize,
    ) -> Result<Vec<Selected<'_>>, Error> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        self.visit_selected(q, allow, cancel, |hit| {
            if q.distinct && !seen.insert(hit.text) {
                return Ok(false);
            }
            if skip > 0 {
                skip -= 1;
                return Ok(false);
            }
            out.push(hit);
            Ok(out.len() >= limit)
        })?;
        Ok(out)
    }
    fn visit_selected<'a>(
        &'a self,
        q: &Request,
        allow: &impl Fn(&str, &str) -> bool,
        cancel: &impl Fn() -> bool,
        mut visit: impl FnMut(Selected<'a>) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        validate(q)?;
        let stop = || cancel() || !self.current(self.generation);
        if stop() {
            return Err(Error::Cancelled);
        }

        let terms: Vec<_> = q.text.split_whitespace().collect();
        let mut cursors = Vec::new();
        let mut heap = BinaryHeap::new();
        let priority = |layer: usize, n: u32| {
            let seg = &self.layers[layer].seg;
            let (ns, id) = seg.identity(n);
            Reverse((Reverse(seg.rows[n as usize].time), ns, id, layer, n))
        };
        for (i, layer) in self.layers.iter().enumerate() {
            let mut iter = layer.seg.candidates(&terms, &stop)?;
            if let Some(n) = iter.next() {
                heap.push(priority(i, n));
            }
            cursors.push(iter);
        }
        if q.limit == 0 {
            return Ok(());
        }
        while let Some(Reverse((_, ns, id, i, n))) = heap.pop() {
            if stop() {
                return Err(Error::Cancelled);
            }
            if let Some(next) = cursors[i].next() {
                heap.push(priority(i, next));
            }
            let layer = &self.layers[i];
            if !layer.visible[n as usize]
                || q.namespaces.as_ref().is_some_and(|s| !s.contains(ns))
                || !allow(ns, id)
            {
                continue;
            }
            let r = &layer.seg.rows[n as usize];
            let text = layer.seg.texts.get(r.text);
            if !matches!(q.filter, Filter::AnyRecord)
                && !r.extra.as_ref().map_or_else(
                    || {
                        let mut empty = Record::default();
                        empty.time = r.time;
                        q.filter.accepts_text(&empty, text)
                    },
                    |extra| q.filter.accepts_text(extra, text),
                )
            {
                continue;
            }

            if !terms.iter().all(|t| text.contains(t)) {
                continue;
            }
            if visit(Selected {
                ns,
                id,
                time: r.time,
                text,
            })? {
                break;
            }
        }
        if stop() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

fn validate(q: &Request) -> Result<(), Error> {
    if q.has_output()
        || q.order != Order::Recent
        || q.context.is_some()
        || q.explain
        || q.highlight
        || q.vector.is_some()
        || q.group.is_some()
        || q.stats.is_some()
        || q.subsequence
        || q.syntax
        || q.analyser.is_some()
    {
        return Err(Error::Invalid);
    }
    if !q.minimum_revisions.is_empty() {
        return Err(Error::Unavailable);
    }
    q.plan()?;
    Ok(())
}

struct Selected<'a> {
    ns: &'a str,
    id: &'a str,
    text: &'a str,
    time: i64,
}
impl Segments {
    fn shadows(&self, ns: &str, id: &str) -> bool {
        self.layers.iter().rev().any(|l| {
            l.seg
                .keys
                .binary_search_by(|&n| l.seg.identity(n).cmp(&(ns, id)))
                .is_ok()
        })
    }
    /// Merge an ordered suffix, retaining deletes that must still mask an older base.
    /// # Errors
    /// Rejects stale views and oversized merged output.
    pub fn merged_delta(&self) -> Result<Segment, Error> {
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        let deletes = self.deletions();
        let merged = Segment::build(self.layers.iter().flat_map(Layer::records), deletes)?;
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        Ok(merged)
    }
    fn deletions(&self) -> impl Iterator<Item = Key> + '_ {
        self.layers
            .iter()
            .enumerate()
            .flat_map(move |(index, layer)| {
                layer
                    .seg
                    .rows
                    .iter()
                    .filter(|r| r.text == DELETED)
                    .filter_map(move |row| {
                        let ns = layer.seg.names.get(row.ns);
                        let id = row.id.get(&layer.seg.ids);
                        if self.layers[index + 1..].iter().any(|l| {
                            l.seg
                                .keys
                                .binary_search_by(|&n| l.seg.identity(n).cmp(&(ns, id)))
                                .is_ok()
                        }) {
                            return None;
                        }
                        Some(Key {
                            namespace: ns.into(),
                            id: id.into(),
                        })
                    })
            })
    }
}
