//! Authorised immutable chunks. Only cross-chunk counts are snapshot-specific.
use super::super::{Candidate, finish};
use super::{
    Arc, Block, Database, Error, Index, Map, Record, Request, Results, Storage, Weights, Zeroizing,
    binary::Page, fragments::Fragments, read_block,
};
use crate::{Batch, Filter, Order};
use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    sync::Weak,
};
mod planner;
mod updates;
use super::super::Row;
pub use planner::*;

#[derive(Clone, Copy)]
struct Span(u32, u32);
impl Span {
    fn get(self, pool: &str) -> &str {
        &pool[self.0 as usize..self.1 as usize]
    }
}
fn intern<'a>(
    value: &'a str,
    pool: &mut String,
    map: &mut HashMap<&'a str, Span>,
) -> Result<Span, Error> {
    if let Some(span) = map.get(value) {
        return Ok(*span);
    }
    let span = append(value, pool)?;
    map.insert(value, span);
    Ok(span)
}
fn append(value: &str, pool: &mut String) -> Result<Span, Error> {
    let start = u32::try_from(pool.len()).map_err(|_| Error::Limit)?;
    pool.push_str(value);
    Ok(Span(
        start,
        u32::try_from(pool.len()).map_err(|_| Error::Limit)?,
    ))
}
struct Entry {
    ns: Span,
    id: Span,
    text: Span,
    time: i64,
}
struct Chunk {
    source: Option<(u64, Block)>,
    bytes: usize,
    pool: Zeroizing<String>,
    rows: Vec<Entry>,
    extra: HashMap<usize, Record>,
    fragments: Fragments,
    dense: Option<Dense>,
}
impl Chunk {
    fn new(
        mut rows: Vec<Record>,
        loaded: Option<((u64, Block), Fragments)>,
        bytes: usize,
    ) -> Result<Self, Error> {
        if loaded.is_none() {
            rows.sort_unstable_by(newest);
        }
        let dense = Dense::build(&rows);
        let (source, fragments) = if let Some((block, fragments)) = loaded {
            (Some(block), fragments)
        } else {
            (
                None,
                Fragments::build(&rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>()),
            )
        };
        // Unique keys rarely share storage. Only intern text when the sample
        // shows repetition. This choice never changes equality semantics.
        let sample = rows.len().min(64);
        let pool_text = rows
            .iter()
            .take(sample)
            .map(|r| r.text.as_str())
            .collect::<HashSet<_>>()
            .len()
            < sample;
        let size = rows
            .iter()
            .map(|r| r.namespace.len() + r.id.len() + r.text.len())
            .sum();
        let mut pool = Zeroizing::new(String::with_capacity(size));
        let mut names = HashMap::new();
        let mut entries = Vec::with_capacity(rows.len());
        for r in &rows {
            entries.push(Entry {
                ns: intern(&r.namespace, &mut pool, &mut names)?,
                id: append(&r.id, &mut pool)?,
                text: if pool_text {
                    intern(&r.text, &mut pool, &mut names)?
                } else {
                    append(&r.text, &mut pool)?
                },
                time: r.time,
            });
        }
        drop(names);
        let mut extra = HashMap::new();
        for (i, mut r) in rows.into_iter().enumerate() {
            if !(r.fields.is_empty()
                && r.numbers.is_empty()
                && r.tags.is_empty()
                && r.metrics.is_empty()
                && r.nulls.is_empty()
                && r.vectors.is_empty()
                && r.blobs.is_empty())
            {
                r.namespace = String::new();
                r.id = String::new();
                drop(Zeroizing::new(std::mem::take(&mut r.text)));
                extra.insert(i, r);
            }
        }
        Ok(Self {
            source,
            bytes,
            pool,
            rows: entries,
            extra,
            fragments,
            dense,
        })
    }
    fn key(&self, i: usize) -> (Reverse<i64>, &str, &str) {
        let r = &self.rows[i];
        (Reverse(r.time), r.ns.get(&self.pool), r.id.get(&self.pool))
    }
    fn row(&self, i: usize) -> Row<'_> {
        static EMPTY: std::sync::LazyLock<Record> = std::sync::LazyLock::new(Record::default);
        let r = &self.rows[i];
        Row {
            namespace: r.ns.get(&self.pool),
            id: r.id.get(&self.pool),
            text: r.text.get(&self.pool),
            time: r.time,
            attrs: self.extra.get(&i).unwrap_or(&EMPTY),
            prepared: None,
        }
    }
    fn record(&self, i: usize) -> Record {
        let row = &self.rows[i];
        let mut r = self.extra.get(&i).cloned().unwrap_or_default();
        r.namespace = row.ns.get(&self.pool).into();
        r.id = row.id.get(&self.pool).into();
        r.text = row.text.get(&self.pool).into();
        r.time = row.time;
        r
    }
}
fn newest(a: &Record, b: &Record) -> std::cmp::Ordering {
    b.time
        .cmp(&a.time)
        .then_with(|| a.namespace.cmp(&b.namespace))
        .then_with(|| a.id.cmp(&b.id))
}
struct Part {
    chunk: Arc<Chunk>,
    first: Vec<u64>,
    sizes: Vec<(usize, usize)>,
    freq: Vec<usize>,
}
/// Bound to the records authorised at creation. Drop before locking.
#[derive(Clone)]
pub struct Resident {
    decoded_limit: usize,
    lease: Option<Weak<()>>,
    owner: Weak<()>,
    parts: Arc<Vec<Part>>,
    acceleration: Arc<planner::Acceleration>,
    weights: Weights,
    generation: u64,
    total: usize,
    unique: usize,
}
impl<S: Storage> Database<S> {
    /// Load one generation for an authorised scope.
    /// # Errors
    /// Fails on an unreadable block, invalid data or resource limits.
    pub fn resident(&self, allow: impl Fn(&str, &str) -> bool) -> Result<Resident, Error> {
        Ok(self.load_view(None, 0, allow)?.0)
    }
    /// Load one generation for an authorised scope with selective engine
    /// configuration and an optional shared memory budget.
    /// # Errors
    /// Fails on unreadable blocks, invalid options, data or resource limits.
    pub fn resident_with(
        &self,
        options: ResidentOptions,
        budget: Option<Arc<MemoryBudget>>,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Resident, Error> {
        self.resident_budgeted(options, budget, 0, allow)
    }
    pub(super) fn resident_budgeted(
        &self,
        options: ResidentOptions,
        budget: Option<Arc<MemoryBudget>>,
        decoded_limit: usize,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Resident, Error> {
        let base = self.load_view(None, decoded_limit, allow)?.0;
        let attached = match budget {
            Some(pool) => base.with_budget(pool),
            None => base,
        };
        attached.configured(options)
    }
    pub(super) fn refresh_full(
        &mut self,
        view: &mut Resident,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<u64, Error> {
        let result = (|| {
            let latest = super::versions(&self.store)?
                .pop()
                .ok_or(Error::Unavailable)?;
            if latest == self.generation() && view.lease.as_ref().and_then(Weak::upgrade).is_some()
            {
                return Ok(latest);
            }
            let next = super::manifest(&self.store, latest)?;
            let previous = std::mem::replace(&mut self.head, next);
            let staged = self
                .load_view(Some(view), view.decoded_limit, &allow)
                .and_then(|(mut replacement, _)| {
                    replacement.rebuild(view, &|| false)?;
                    Ok(replacement)
                });
            match staged {
                Ok(replacement) => {
                    *view = replacement;
                    self.clear_cache();
                    Ok(latest)
                }
                Err(err) => {
                    self.head = previous;
                    Err(err)
                }
            }
        })();
        // A failed rebuild cannot extend access to revoked rows in the prior view.
        if result.is_err()
            && view.parts.iter().any(|part| {
                let c = &part.chunk;
                c.rows
                    .iter()
                    .any(|r| !allow(r.ns.get(&c.pool), r.id.get(&c.pool)))
            })
        {
            view.lease = Some(Weak::new());
        }
        result
    }

    /// Replace a view, rechecking authorisation and retaining unchanged complete chunks.
    /// Returns the number reused. A failed refresh leaves the view invalid.
    /// # Errors
    /// Returns the same errors as resident construction.
    pub fn refresh(
        &self,
        view: &mut Resident,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<usize, Error> {
        view.lease = Some(Weak::new());
        let (mut updated, reused) = self.load_view(Some(view), view.decoded_limit, allow)?;
        updated.rebuild(view, &|| false)?;
        *view = updated;
        Ok(reused)
    }
    fn load_view(
        &self,
        prior: Option<&Resident>,
        decoded_limit: usize,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<(Resident, usize), Error> {
        let mut chunks = Vec::new();
        let mut reused = 0;
        let mut remaining = if decoded_limit == 0 {
            512usize << 20
        } else {
            decoded_limit
        };
        let old: HashMap<_, _> = prior
            .into_iter()
            .filter(|v| {
                v.owner.ptr_eq(&Arc::downgrade(&self.owner)) && v.weights == self.head.weights
            })
            .flat_map(|v| v.parts.iter())
            .filter_map(|p| {
                let (slot, block) = p.chunk.source.as_ref()?;
                Some(((*slot, block.name.as_str()), &p.chunk))
            })
            .collect();
        for (key, blocks) in &self.head.blocks {
            for b in blocks {
                // An unchanged block can move on split or merge. Only reuse
                // the validation performed under the same routing prefix.
                if let Some(c) = old.get(&(*key, b.name.as_str())) {
                    if c.rows.len() != b.count {
                        return Err(Error::Invalid);
                    }
                    remaining = remaining.checked_sub(c.bytes).ok_or(Error::Limit)?;
                    let allowed: Vec<_> = c
                        .rows
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| allow(r.ns.get(&c.pool), r.id.get(&c.pool)))
                        .map(|(i, _)| i)
                        .collect();
                    if allowed.len() == c.rows.len() {
                        chunks.push(Arc::clone(c));
                        reused += 1;
                    } else if !allowed.is_empty() {
                        let records = allowed.into_iter().map(|i| c.record(i)).collect();
                        chunks.push(Arc::new(Chunk::new(records, None, c.bytes)?));
                    }
                    continue;
                }
                let data = read_block(&self.store, b)?;
                let bytes = super::binary::materialised_size(&data)?;
                remaining = remaining.checked_sub(bytes).ok_or(Error::Limit)?;
                let (mut records, loaded) = if b.binary {
                    let page = Page::open(&data, b.count)?;
                    (
                        page.materialise()?,
                        page.ordered.then(|| ((*key, b.clone()), page.fragments)),
                    )
                } else {
                    (
                        serde_json::from_slice(&data).map_err(|_| Error::Invalid)?,
                        None,
                    )
                };
                if records.len() != b.count {
                    return Err(Error::Invalid);
                }
                for r in &records {
                    self.head.weights.check_record(r)?;
                    if self.head.route(&r.namespace, &r.id) != *key {
                        return Err(Error::Invalid);
                    }
                }
                records.retain(|r| allow(&r.namespace, &r.id));
                let loaded = loaded.filter(|_| records.len() == b.count);
                if !records.is_empty() {
                    chunks.push(Arc::new(Chunk::new(records, loaded, bytes)?));
                }
            }
        }
        let unique = self
            .head
            .catalogue
            .as_ref()
            .is_some_and(|catalogue| catalogue.ids.is_none());
        let mut view = Resident::assemble::<false>(
            &chunks,
            self.head.weights.clone(),
            self.generation(),
            unique,
        )?;
        view.decoded_limit = decoded_limit;
        view.lease = Some(Arc::downgrade(&self.lease));
        view.owner = Arc::downgrade(&self.owner);
        Ok((view, reused))
    }
}
impl Resident {
    fn assemble<const DEDUPLICATED: bool>(
        chunks: &[Arc<Chunk>],
        weights: Weights,
        generation: u64,
        unique_texts: bool,
    ) -> Result<Self, Error> {
        let total = chunks
            .iter()
            .try_fold(0usize, |n, c| n.checked_add(c.rows.len()))
            .ok_or(Error::Limit)?;
        let mut counts = HashMap::with_capacity(if unique_texts || DEDUPLICATED {
            0
        } else {
            total
        });
        // Batch and streamed rows are already sorted and deduplicated.
        // Preserve full duplicate checks for untrusted storage and edits.
        let mut keys = HashSet::with_capacity(if DEDUPLICATED { 0 } else { total });
        let mut parts = Vec::with_capacity(chunks.len());
        for c in chunks {
            let mut first = vec![0; c.rows.len().div_ceil(64)];
            for (i, r) in c.rows.iter().enumerate() {
                let key = (r.ns.get(&c.pool), r.id.get(&c.pool));
                if !DEDUPLICATED && !keys.insert(key) {
                    return Err(Error::Invalid);
                }
                if unique_texts {
                    first[i / 64] |= 1 << (i % 64);
                    continue;
                }
                let n = counts.entry(r.text.get(&c.pool)).or_insert(0usize);
                if *n == 0 {
                    first[i / 64] |= 1 << (i % 64);
                }
                *n += 1;
            }
            let sizes = c
                .fragments
                .lists
                .iter()
                .map(|(_, bits)| {
                    let n = bits.iter().map(|v| v.count_ones() as usize).sum();
                    let distinct = if unique_texts {
                        n
                    } else {
                        bits.iter()
                            .zip(&first)
                            .map(|(v, f)| (v & f).count_ones() as usize)
                            .sum()
                    };
                    (n, distinct)
                })
                .collect();
            parts.push(Part {
                sizes,
                chunk: Arc::clone(c),
                first,
                freq: Vec::new(),
            });
        }
        drop(keys);
        let unique = if unique_texts { total } else { counts.len() };
        if unique != total {
            for part in &mut parts {
                let c = &part.chunk;
                part.freq = c.rows.iter().map(|r| counts[r.text.get(&c.pool)]).collect();
            }
        }
        Ok(Self {
            decoded_limit: 0,
            lease: None,
            owner: Weak::new(),
            weights,
            generation,
            parts: Arc::new(parts),
            acceleration: Arc::default(),
            total,
            unique,
        })
    }
    /// Build from pre-authorised records. Duplicate keys keep the last record.
    /// # Errors
    /// Rejects unsupported batches, embedded queries and invalid records.
    pub fn from_batch(batch: Batch) -> Result<Self, Error> {
        if batch.version != 1 || !batch.queries.is_empty() {
            return Err(Error::Invalid);
        }
        if batch.records.len() > 65536 {
            return Self::from_stream(
                batch.weights,
                batch.records.into_iter().map(Ok),
                &std::env::temp_dir(),
                || false,
            );
        }
        Index::new(batch.weights.clone())?;
        let generation = batch.records.len() as u64;
        let mut live = Map::new();
        for r in batch.records {
            batch.weights.check_record(&r)?;
            live.insert((r.namespace.clone(), r.id.clone()), r);
        }
        Self::collect_chunks(
            batch.weights,
            generation,
            live.into_values().map(Ok),
            &|| false,
        )
    }

    /// Stage pre-authorised rows in private plaintext scratch files. The
    /// completed snapshot and its derived indexes must fit in memory.
    /// # Errors
    /// Rejects invalid rows, cancellation or scratch failures.
    pub fn from_stream(
        weights: super::Weights,
        input: impl IntoIterator<Item = Result<Record, Error>>,
        scratch: &std::path::Path,
        cancel: impl Fn() -> bool,
    ) -> Result<Self, Error> {
        let (generation, rows) = super::ranges::stage(&weights, input, scratch, false, &cancel)?;
        Self::collect_chunks(
            weights,
            generation,
            rows.map(|item| item.map(|(_, r)| r)),
            &cancel,
        )
    }

    fn collect_chunks(
        weights: super::Weights,
        generation: u64,
        rows: impl Iterator<Item = Result<Record, Error>>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self, Error> {
        let mut chunks = Vec::new();
        let mut buffer = Vec::new();
        let mut bytes = 0usize;
        for item in rows {
            let row = item?;
            bytes = bytes.saturating_add(super::binary::estimated_size(&row));
            buffer.push(row);
            if buffer.len() == super::binary::ROWS || bytes >= 4 << 20 {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                chunks.push(Arc::new(Chunk::new(std::mem::take(&mut buffer), None, 0)?));
                bytes = 0;
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        if !buffer.is_empty() {
            chunks.push(Arc::new(Chunk::new(buffer, None, 0)?));
        }
        Self::assemble::<true>(&chunks, weights, generation, false)
    }
    /// Evaluate a bounded set of requests with independent posting selection.
    /// # Errors
    /// Rejects invalid batches without partial results.
    pub fn search_batch(&self, queries: &[Request]) -> Result<Vec<Results>, Error> {
        super::super::validate_batch(queries)?;
        queries.iter().map(|q| self.search(q)).collect()
    }
    /// Search the fixed authorised snapshot.
    /// # Errors
    /// Rejects invalid requests, unsupported source floors and resource exhaustion.
    pub fn search(&self, q: &Request) -> Result<Results, Error> {
        self.search_until(q, || false)
    }
    fn primary(&self, q: &Request) -> bool {
        let w = &self.weights;
        !q.subsequence
            && !q.syntax
            && q.analyser.is_none()
            && q.vector.is_none()
            && w.fields.len() == 1
            && w.fields.get("text").is_some_and(|v| *v > 0.)
            && w.policy
                .as_ref()
                .is_none_or(|p| p.get("text").is_none_or(|f| f.analyser.is_none()))
    }
    /// Search with cooperative cancellation and no partial results.
    /// # Errors
    /// Fails if the scope expired, the request is invalid or execution is cancelled.
    pub fn search_until(&self, q: &Request, cancel: impl Fn() -> bool) -> Result<Results, Error> {
        let cancel = || cancel() || self.lease.as_ref().is_some_and(|w| w.strong_count() == 0);
        if cancel() {
            return Err(Error::Cancelled);
        }
        let plan = q.plan_for(&self.weights)?;
        if !q.minimum_revisions.is_empty() {
            return Err(Error::Unavailable);
        }
        if self.acceleration.enabled() {
            return self.execute(q, &plan, &Selection::default(), None, &cancel);
        }
        let simple = !q.explain
            && matches!(q.filter, Filter::AnyRecord)
            && q.namespaces.is_none()
            && !q.distinct
            && q.group.is_none()
            && q.stats.is_none()
            && !q.has_output();
        if let Some(v) = &q.vector
            && simple
            && q.text.trim().is_empty()
            && q.order == Order::Relevance
            && self.weights.ranking(q).is_none()
            && self
                .parts
                .iter()
                .all(|p| p.chunk.dense.as_ref().is_some_and(|d| d.name == v.field))
        {
            return self.nearest(q, v, &cancel);
        }
        if !self.primary(q) {
            return self.execute(q, &plan, &Selection::default(), None, &cancel);
        }
        let terms: Vec<_> = q.text.split_whitespace().collect();
        let fast = simple && q.order == Order::Recent;
        let (records, freq, total, unique) = self.select(q, &terms, fast, &cancel)?;
        let mut candidates = Vec::new();
        for r in &records {
            if cancel() {
                return Err(Error::Cancelled);
            }
            Candidate::append_row(&mut candidates, *r, q, &self.weights, &plan)?;
        }
        let mut result = finish(
            candidates,
            q,
            &self.weights,
            self.generation,
            if fast { 0 } else { q.offset },
            &plan,
        )?;
        if fast {
            result.total = total;
            result.unique = unique;
            for (hit, n) in result.hits.iter_mut().zip(freq) {
                hit.frequency = n;
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(result)
    }
}
// Keep only a homogeneous, complete vector column. Sparse and mixed collections
// retain the general evaluator and its per-record eligibility checks.
struct Dense {
    name: String,
    width: usize,
    values: Zeroizing<Vec<[f32; 4]>>,
    len: usize,
}
impl Dense {
    fn build(rows: &[Record]) -> Option<Self> {
        let (name, first) = rows.first()?.vectors.first_key_value()?;
        let width = first.len();
        let n = width.checked_mul(rows.len())?;
        if n > 64 << 20 {
            return None;
        }
        let mut values = Zeroizing::new(vec![[0.; 4]; rows.len().div_ceil(4) * width]);
        for (i, r) in rows.iter().enumerate() {
            let v = r.vectors.get(name)?;
            if v.len() != width {
                return None;
            }
            for (j, &x) in v.iter().enumerate() {
                values[i / 4 * width + j][i % 4] = x;
            }
        }
        Some(Self {
            name: name.clone(),
            width,
            values,
            len: rows.len(),
        })
    }

    // Vectorise across rows so each dot product retains scalar addition order.
    // A binary32 product fits exactly in binary64. L2 still needs fused adds.
    #[allow(clippy::suboptimal_flops)] // f32 products are exact in f64 and permit packed multiply.
    fn score(
        &self,
        vector: &crate::Vector,
        cancel: &impl Fn() -> bool,
        mut push: impl FnMut(usize, f64),
    ) -> Result<(), Error> {
        use crate::Metric;
        if vector.values.len() != self.width {
            return Err(Error::Invalid);
        }
        let norm = if matches!(vector.metric, Metric::Cosine) {
            vector
                .values
                .iter()
                .map(|&x| f64::from(x))
                .fold(0., |s, x| x.mul_add(x, s))
        } else {
            0.
        };
        for (i, tile) in self.values.chunks_exact(self.width).enumerate() {
            if i % 64 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let mut sums = [0f64; 4];
            let mut norms = [0f64; 4];
            match vector.metric {
                Metric::L2 => {
                    for (&x, ys) in vector.values.iter().zip(tile) {
                        for lane in 0..4 {
                            let d = f64::from(x) - f64::from(ys[lane]);
                            sums[lane] = d.mul_add(d, sums[lane]);
                        }
                    }
                }
                _ => {
                    for (&x, ys) in vector.values.iter().zip(tile) {
                        for lane in 0..4 {
                            let y = f64::from(ys[lane]);
                            sums[lane] += f64::from(x) * y;
                            if matches!(vector.metric, Metric::Cosine) {
                                norms[lane] += y * y;
                            }
                        }
                    }
                }
            }
            for lane in 0..4.min(self.len - 4 * i) {
                let s = match vector.metric {
                    Metric::Dot => sums[lane],
                    Metric::L2 => -sums[lane].sqrt(),
                    Metric::Cosine if norm * norms[lane] > 0. => {
                        sums[lane] / (norm * norms[lane]).sqrt()
                    }
                    Metric::Cosine => return Err(Error::Invalid),
                };
                push(4 * i + lane, s);
            }
        }
        Ok(())
    }
}
impl Resident {
    fn nearest(
        &self,
        q: &Request,
        vector: &crate::Vector,
        cancel: &impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let k = q.limit.saturating_add(q.offset).min(self.total);
        let compare = |&(a, i, x): &(usize, usize, f64), &(b, j, y): &(usize, usize, f64)| {
            let w = self.weights.vector;
            y.mul_add(w, 0.)
                .total_cmp(&x.mul_add(w, 0.))
                .then_with(|| self.parts[a].chunk.key(i).cmp(&self.parts[b].chunk.key(j)))
        };
        let mut best = Vec::with_capacity(k.min(10000) + 1024);
        for (p, part) in self.parts.iter().enumerate() {
            let dense = part.chunk.dense.as_ref().ok_or(Error::Invalid)?;
            dense.score(vector, cancel, |i, similarity| {
                best.push((p, i, similarity));
                if best.len() >= k.saturating_mul(2).max(1024) {
                    best.select_nth_unstable_by(k, compare);
                    best.truncate(k);
                }
            })?;
        }
        if best.len() > k {
            best.select_nth_unstable_by(k, compare);
            best.truncate(k);
        }
        best.sort_unstable_by(compare);
        let hits = best
            .into_iter()
            .skip(q.offset)
            .map(|(p, i, s)| {
                let part = &self.parts[p];
                let (_, ns, id) = part.chunk.key(i);
                crate::Hit {
                    explanation: None,
                    fields: Map::new(),
                    spans: Vec::new(),
                    context: None,
                    namespace: ns.into(),
                    id: id.into(),
                    score: s.mul_add(self.weights.vector, 0.),
                    lexical: None,
                    similarity: Some(s),
                    frequency: part.freq.get(i).copied().unwrap_or(1),
                }
            })
            .collect();
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(Results {
            facets: Map::new(),
            aggregate: None,
            generations: Vec::new(),
            generation: self.generation,
            total: self.total,
            unique: self.unique,
            hits,
            summary: None,
            groups: Map::new(),
        })
    }
}

impl Part {
    fn matches(
        &self,
        terms: &[&str],
        fast: bool,
        total: &mut usize,
        unique: &mut usize,
    ) -> Cow<'_, [u64]> {
        let c = &self.chunk;
        if let [term] = terms
            && term.len() <= 4
        {
            let k = super::fragments::key(term.as_bytes());
            if let Ok(i) = c.fragments.lists.binary_search_by_key(&k, |v| v.0) {
                if fast {
                    *total += self.sizes[i].0;
                    *unique += self.sizes[i].1;
                }
                return Cow::Borrowed(&c.fragments.lists[i].1);
            }
        }
        let (mut bits, exact) = c.fragments.restrict(terms, c.rows.len());
        for (j, mask) in bits.iter_mut().enumerate() {
            if !exact {
                let mut pending = *mask;
                while pending != 0 {
                    let bit = pending.trailing_zeros() as usize;
                    let text = c.rows[j * 64 + bit].text.get(&c.pool);
                    if !terms.iter().all(|t| text.contains(t)) {
                        *mask &= !(1 << bit);
                    }
                    pending &= pending - 1;
                }
            }
            if fast {
                *total += mask.count_ones() as usize;
                *unique += (*mask & self.first[j]).count_ones() as usize;
            }
        }

        Cow::Owned(bits)
    }
}

type Selected<'a> = (Vec<Row<'a>>, Vec<usize>, usize, usize);
impl Resident {
    fn select(
        &self,
        q: &Request,
        terms: &[&str],
        fast: bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<Selected<'_>, Error> {
        let mut records = Vec::new();
        let mut best = BinaryHeap::new();
        let mut total = 0;
        let mut unique = 0;
        let k = q.offset.saturating_add(q.limit);
        for (p, part) in self.parts.iter().enumerate() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let c = &part.chunk;
            if c.source
                .as_ref()
                .is_some_and(|(_, b)| !b.possible(q, &self.weights))
            {
                continue;
            }
            let bits = part.matches(terms, fast, &mut total, &mut unique);
            'rows: for (j, mut mask) in bits.iter().copied().enumerate() {
                if cancel() {
                    return Err(Error::Cancelled);
                }
                while mask != 0 {
                    let i = j * 64 + mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let key = c.key(i);
                    if fast {
                        if k == 0
                            || best.len() == k && best.peek().is_some_and(|v| *v <= (key, p, i))
                        {
                            break 'rows;
                        }
                        if best.len() == k {
                            best.pop();
                        }
                        best.push((key, p, i));
                    } else if q.namespaces.as_ref().is_none_or(|s| s.contains(key.1)) {
                        records.push(c.row(i));
                    }
                }
            }
        }
        let mut freq = Vec::new();
        if fast {
            for (_, p, i) in best.into_sorted_vec().into_iter().skip(q.offset) {
                records.push(self.parts[p].chunk.row(i));
                freq.push(self.parts[p].freq.get(i).copied().unwrap_or(1));
            }
        } else {
            records.sort_unstable_by(|a, b| (a.namespace, a.id).cmp(&(b.namespace, b.id)));
        }

        Ok((records, freq, total, unique))
    }
}

impl Database<super::FileStore> {
    /// Keep an authorised view across data commits while its database owner lives.
    /// # Errors
    /// Rejects unrelated or obsolete views.
    pub fn pin(&self, view: &Resident) -> Result<super::Pinned, Error> {
        if !view.owner.ptr_eq(&Arc::downgrade(&self.owner))
            || !view
                .lease
                .as_ref()
                .is_some_and(|lease| lease.ptr_eq(&Arc::downgrade(&self.lease)))
        {
            return Err(Error::Cancelled);
        }
        let mut copy = view.clone();
        let owner = Arc::new(());
        copy.lease = Some(Arc::downgrade(&owner));
        Ok(super::Pinned {
            view: copy,
            _guard: self.owner.clone(),
            _access: owner,
            _store: self.store.share()?,
        })
    }
}

impl Resident {
    pub(super) fn lookup_batch(
        &self,
        head: &super::Manifest,
        batch: &mut super::unified::Lookup<'_>,
        positions: Vec<usize>,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        self.weights.check_query(batch.q)?;
        if self.lease.as_ref().is_some_and(|w| w.strong_count() == 0) {
            return Err(Error::Expired);
        }
        if positions.is_empty() {
            return Ok(());
        }
        let slots: HashSet<_> = positions
            .iter()
            .map(|&i| head.route(&batch.keys[i].namespace, &batch.keys[i].id))
            .collect();
        let targets = super::unified::wanted(batch.keys, positions);
        for part in self.parts.iter() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let chunk = &part.chunk;
            // Database loading validates every record in a chunk against one route.
            let first = chunk.row(0);
            if !slots.contains(&head.route(first.namespace, first.id)) {
                continue;
            }
            for (i, row) in chunk.rows.iter().enumerate() {
                if let Some(indices) =
                    targets.get(&(row.ns.get(&chunk.pool), row.id.get(&chunk.pool)))
                {
                    batch.project(&chunk.record(i), indices)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "equality"))]
#[test]
fn resident_byte_fields_are_charged_and_indexed_by_presence() -> Result<(), Error> {
    let mut a = Record::new("ns", "a", "needle");
    let mut b = Record::new("ns", "b", "needle");
    let c = Record::new("ns", "c", "needle");
    a.blobs.insert("payload".into(), vec![255; 32768]);
    b.blobs.insert("payload".into(), Vec::new());
    let resident = Resident::from_batch(Batch {
        version: 1,
        weights: Weights::default(),
        records: vec![a, b, c],
        queries: vec![],
    })?
    .configured(ResidentOptions {
        engines: vec![Engine::Equality],
        budget: 65536,
        ..ResidentOptions::default()
    })?;
    assert!(resident.memory().base >= 32768);
    let selection = Selection {
        engines: vec![Engine::Equality],
        ..Selection::default()
    };
    for (filter, expected) in [
        (Filter::Exists("payload".into()), 2),
        (Filter::Missing("payload".into()), 1),
    ] {
        let mut q = Request::literal("needle");
        q.filter = filter;
        let mut stats = Diagnostics::default();
        assert_eq!(
            resident
                .search_with(&q, &selection, Some(&mut stats))?
                .total,
            expected
        );
        assert_eq!(stats.filter_rows, expected);
    }
    Ok(())
}
