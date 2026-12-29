//! Synchronous local search with caller-owned access policy.
use crate::{
    Analyser, Error,
    analysis::{fold, fuzzy},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use zeroize::Zeroize;
mod explanation;
mod runs;
pub use explanation::Explanation;
mod analytics;
pub use analytics::*;
#[cfg(feature = "durable")]
mod durable;
#[cfg(feature = "durable")]
pub use durable::*;
#[cfg(any(feature = "segments", feature = "durable"))]
mod dictionary;
mod federation;
mod policy;
mod query;
pub use federation::*;
pub use policy::*;
#[cfg(feature = "segments")]
mod segments;
pub use query::*;
#[cfg(feature = "segments")]
pub use segments::{CandidateQuery, RecentMerge, Segment, Segments};

/// A single occurrence. Keys and attribute names must be non-secret.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Multivalued keyword attributes.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub tags: Map<String, Vec<String>>,
    /// Multivalued numeric attributes.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub metrics: Map<String, Vec<i64>>,
    /// Explicitly null attributes. Omitted fields are missing.
    #[serde(default, skip_serializing_if = "Set::is_empty")]
    pub nulls: Set<String>,
    /// Stable source identity.
    pub namespace: String,
    /// Unique within its namespace.
    pub id: String,
    /// Primary content.
    pub text: String,
    /// Caller timestamp in seconds.
    #[serde(default)]
    pub time: i64,
    /// Searchable fields and keyword attributes.
    #[serde(default)]
    pub fields: Map<String, String>,
    /// Integer metrics, timestamps and durations.
    #[serde(default)]
    pub numbers: Map<String, i64>,
    /// Opaque stored attributes returned only by explicit projection.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub blobs: Map<String, Vec<u8>>,
    /// Named caller-generated embeddings.
    #[serde(default)]
    pub vectors: Map<String, Vec<f32>>,
}
impl Record {
    /// Construct a record with no optional attributes.
    #[must_use]
    pub fn new(
        namespace: impl Into<String>,
        id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        let mut r = Self::default();
        r.namespace = namespace.into();
        r.id = id.into();
        r.text = text.into();
        r
    }
    fn number(&self, key: &str) -> Option<i64> {
        if key == "time" {
            Some(self.time)
        } else {
            self.numbers.get(key).copied()
        }
    }
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.namespace.is_empty() || self.id.is_empty() {
            return Err(Error::Invalid);
        }
        if self.id.len() > 1024 || self.namespace.len() > 256 {
            return Err(Error::Limit);
        }
        self.validate_arrays()?;
        for v in self.vectors.values() {
            validate_vector(v)?;
        }
        Ok(())
    }
}
impl Drop for Record {
    fn drop(&mut self) {
        self.text.zeroize();
        for v in self.blobs.values_mut() {
            v.zeroize();
        }
        for v in self.tags.values_mut() {
            v.zeroize();
        }
        for v in self.metrics.values_mut() {
            v.zeroize();
        }
        for v in self.fields.values_mut() {
            v.zeroize();
        }
        for v in self.vectors.values_mut() {
            v.zeroize();
        }
        for v in self.numbers.values_mut() {
            v.zeroize();
        }
        self.time.zeroize();
    }
}

/// Search settings fixed on client creation.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Weights {
    /// Optional strict field allowlist. Missing capabilities are denied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<Map<String, FieldPolicy>>,
    /// Optional default relevance preferences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    /// Named field boosts. Primary content uses the name text.
    pub fields: Map<String, f64>,
    /// Whole value match bonus.
    pub exact: f64,
    /// Leading match bonus.
    pub prefix: f64,
    /// Text rank weight.
    pub lexical: f64,
    /// Vector rank weight.
    pub vector: f64,
    /// Reciprocal rank fusion constant.
    pub fusion: f64,
    /// Half-life in seconds for decayed occurrence counts.
    pub half_life: f64,
}
impl Default for Weights {
    fn default() -> Self {
        Self {
            policy: None,
            context: None,
            fields: Map::from([("text".into(), 1.)]),
            exact: 2.,
            prefix: 1.,
            lexical: 1.,
            vector: 1.,
            fusion: 60.,
            half_life: 604_800.,
        }
    }
}
/// A result without any raw field content.
#[derive(Serialize, Deserialize)]
pub struct Hit {
    /// Opt-in description of this hit's ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Box<Explanation>>,
    /// Explicitly requested public field values.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    /// Original byte offsets of the best matching fragments when requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<Span>,
    /// Additive context scores when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Contributions>,
    /// Source key.
    pub namespace: String,
    /// Record key.
    pub id: String,
    /// Ranking value.
    pub score: f64,
    /// Unfused text score.
    pub lexical: Option<f64>,
    /// Raw similarity, negated for distance.
    pub similarity: Option<f64>,
    /// Matching occurrences of the same primary text.
    pub frequency: usize,
}
/// Aggregates over matching occurrences before pagination or collapsing.
#[derive(Serialize, Deserialize)]
pub struct Summary {
    /// Nonmissing values.
    pub count: usize,
    /// Exact total.
    pub sum: i128,
    /// Smallest.
    pub min: i64,
    /// Largest.
    pub max: i64,
    /// Mean.
    pub mean: f64,
    /// Nearest-rank median.
    pub p50: i64,
    /// Nearest-rank 95th percentile.
    pub p95: i64,
    /// Integer buckets by lower edge.
    pub buckets: Map<i128, usize>,
}
/// Search response tied to the source generation.
#[derive(Serialize, Deserialize)]
pub struct Results {
    /// Public facet counts over all matching occurrences.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub facets: Map<String, Map<String, usize>>,
    /// Nested aggregate over eligible records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate: Option<Bucket>,
    /// Generations in request order for federated queries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generations: Vec<u64>,
    /// Generation to check before displaying results.
    pub generation: u64,
    /// Matching occurrences.
    pub total: usize,
    /// Distinct primary texts.
    pub unique: usize,
    /// Requested page.
    pub hits: Vec<Hit>,
    /// Optional metric distribution.
    pub summary: Option<Summary>,
    /// Counts by caller-selected public keyword.
    pub groups: Map<String, usize>,
}
type Data = Map<String, Map<String, Arc<Record>>>;
/// Clone for a cheap read snapshot. A mutation invalidates all older views.
#[derive(Clone, Default)]
pub struct Index {
    data: Arc<Data>,
    timeline: Arc<Set<Occurrence>>,
    revisions: Map<String, u64>,
    weights: Weights,
    epoch: Arc<AtomicU64>,
    generation: u64,
}
impl Index {
    /// Configure the client.
    /// # Errors
    /// Rejects negative, nonfinite and excessive weights.
    pub fn new(weights: Weights) -> Result<Self, Error> {
        weights.validate_policy()?;
        if weights
            .fields
            .values()
            .copied()
            .chain([
                weights.exact,
                weights.prefix,
                weights.lexical,
                weights.vector,
                weights.fusion,
                weights.half_life,
            ])
            .any(|w| !(0.0..=1e12).contains(&w))
            || weights.half_life == 0.0
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            weights,
            ..Self::default()
        })
    }
    /// Check again before presenting an asynchronous response.
    #[must_use]
    pub fn current(&self, generation: u64) -> bool {
        self.generation == generation && self.epoch.load(Ordering::Acquire) == generation
    }
    fn advance(&mut self) -> Result<(), Error> {
        let next = self.generation.checked_add(1).ok_or(Error::Limit)?;
        self.epoch
            .compare_exchange(self.generation, next, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Cancelled)?;
        self.generation = next;
        Ok(())
    }
    /// Add or replace one authorised record.
    /// # Errors
    /// Invalid records and writes from stale snapshots fail.
    pub fn upsert(&mut self, r: Record) -> Result<(), Error> {
        self.weights.check_record(&r)?;
        if self.revisions.contains_key(&r.namespace) {
            return Err(Error::Invalid);
        }
        self.advance()?;
        let entry = Arc::new(r);
        let timeline = Arc::make_mut(&mut self.timeline);
        if let Some(old) = Arc::make_mut(&mut self.data)
            .entry(entry.namespace.clone())
            .or_default()
            .insert(entry.id.clone(), entry.clone())
        {
            timeline.remove(&Occurrence(old));
        }
        timeline.insert(Occurrence(entry));
        Ok(())
    }
    /// Fail closed unless all text values pass the provided detector.
    /// # Errors
    /// Returns blocked for any inconclusive scan or detection.
    #[cfg(feature = "secrets")]
    pub fn checked_upsert(
        &mut self,
        r: Record,
        provider: &dyn crate::secrets::Provider,
    ) -> Result<(), Error> {
        self.weights.check_record(&r)?;
        crate::secrets::screen(&r, provider)?;
        self.upsert(r)
    }
    /// Remove one mutable entry. Returns false for stale, immutable or absent entries.
    pub fn purge(&mut self, namespace: &str, id: &str) -> bool {
        if self.revisions.contains_key(namespace)
            || !self.data.get(namespace).is_some_and(|m| m.contains_key(id))
            || self.advance().is_err()
        {
            return false;
        }
        let data = Arc::make_mut(&mut self.data);
        if let Some(rows) = data.get_mut(namespace) {
            if let Some(old) = rows.remove(id) {
                Arc::make_mut(&mut self.timeline).remove(&Occurrence(old));
            }
            if rows.is_empty() {
                data.remove(namespace);
            }
        }
        true
    }
    /// Drop a locked source. All outstanding views become obsolete.
    /// # Errors
    /// Stale writes fail.
    pub fn lock(&mut self, namespace: &str) -> Result<(), Error> {
        self.advance()?;
        self.detach(namespace);
        Ok(())
    }
    fn detach(&mut self, namespace: &str) {
        if let Some(rows) = Arc::make_mut(&mut self.data).remove(namespace) {
            let timeline = Arc::make_mut(&mut self.timeline);
            for old in rows.into_values() {
                timeline.remove(&Occurrence(old));
            }
        }
    }
    /// Query all permitted namespaces. Access is checked before content inspection.
    /// # Errors
    /// Returns an error on invalid input, cancellation or incompatible dimensions.
    pub fn search(
        &self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Results, Error> {
        self.search_until(q, allow, || false)
    }
    /// As search, with cooperative cancellation.
    /// # Errors
    /// Rejects stale, cancelled or malformed requests.
    pub fn search_until(
        &self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        Self::ranked(&[self], q, allow, cancel, q.offset)
    }
}

// Namespace, text and time can live outside the sparse attribute record.
// Keep the projection borrowed through ranking, including highlight generation.
#[derive(Clone, Copy)]
struct Row<'a> {
    namespace: &'a str,
    id: &'a str,
    text: &'a str,
    time: i64,
    attrs: &'a Record,
    prepared: Option<&'a [Option<query::Prepared>]>,
}
impl<'a> From<&'a Record> for Row<'a> {
    fn from(r: &'a Record) -> Self {
        Self {
            namespace: &r.namespace,
            id: &r.id,
            text: &r.text,
            time: r.time,
            attrs: r,
            prepared: None,
        }
    }
}
impl Row<'_> {
    fn number(self, key: &str) -> Option<i64> {
        if key == "time" {
            Some(self.time)
        } else {
            self.attrs.number(key)
        }
    }
    fn measurements(&self, key: &str) -> impl Iterator<Item = i64> + '_ {
        self.number(key)
            .into_iter()
            .chain(self.attrs.metrics.get(key).into_iter().flatten().copied())
    }
}
struct Candidate<'a> {
    r: Row<'a>,
    ranks: [u32; 2],
    proximity: f64,
    lexical: Option<f64>,
    similarity: Option<f64>,
    score: f64,
    frequency: usize,
}
impl Candidate<'_> {
    #[allow(clippy::cast_precision_loss)]
    fn set_score(&mut self, q: &Request, w: &Weights, hybrid: bool, n: usize, decay: f64) {
        self.score = match &q.order {
            Order::Relevance if hybrid => self.score,
            Order::Relevance => self
                .similarity
                .unwrap_or_default()
                .mul_add(w.vector, self.lexical.unwrap_or_default() * w.lexical),
            Order::Recent => self.r.time as f64,
            Order::Desc(key) => self.r.number(key).unwrap_or_default() as f64,
            Order::Frequency => n as f64,
            Order::Frecency(_) => decay,
        };
        if let Some(ctx) = w.ranking(q) {
            self.score += ctx
                .contributions(self.r, n, w.half_life, self.proximity)
                .total();
        }
    }

    fn hit(
        &self,
        q: &Request,
        w: &Weights,
        plan: &query::Plan,
        budget: &mut usize,
        previous: Option<&Self>,
    ) -> Result<Hit, Error> {
        let spans = if (q.highlight || q.explain) && self.lexical.is_some() {
            plan.evaluate(q, self.r, w, true)
                .map_or_else(Vec::new, |e| e.spans)
        } else {
            Vec::new()
        };
        let context = w
            .ranking(q)
            .map(|ctx| ctx.contributions(self.r, self.frequency, w.half_life, self.proximity));
        Ok(Hit {
            explanation: q
                .explain
                .then(|| Box::new(self.explain(q, w, context.as_ref(), &spans, previous))),
            fields: self.r.attrs.project_row(self.r, q, budget)?,
            spans: if q.highlight { spans } else { Vec::new() },
            context,
            namespace: self.r.namespace.into(),
            id: self.r.id.into(),
            frequency: self.frequency,
            score: self.score,
            lexical: self.lexical,
            similarity: self.similarity,
        })
    }
}

impl Hit {
    /// Split a caller-owned field into unmarked and highlighted UTF-8 slices.
    /// Adjacent and overlapping matches are joined. Escape slices before HTML rendering.
    /// # Errors
    /// Rejects invalid offsets. Supply the exact field from the scored snapshot.
    pub fn highlights<'a>(
        &self,
        field: &str,
        original: &'a str,
    ) -> Result<Vec<(&'a str, bool)>, Error> {
        let mut ranges: Vec<_> = self
            .spans
            .iter()
            .filter(|s| s.field == field)
            .map(|s| (s.start, s.end))
            .collect();
        ranges.sort_unstable();
        let mut result = Vec::new();
        let mut last = 0;
        let mut it = ranges.into_iter().peekable();
        while let Some((start, mut end)) = it.next() {
            if start >= end || original.get(start..end).is_none() {
                return Err(Error::Invalid);
            }
            while let Some((a, b)) = it.next_if(|(a, _)| *a <= end) {
                if a >= b || original.get(a..b).is_none() {
                    return Err(Error::Invalid);
                }
                end = end.max(b);
            }
            if start > last {
                result.push((&original[last..start], false));
            }
            result.push((&original[start..end], true));
            last = end;
        }
        if last < original.len() {
            result.push((&original[last..], false));
        }
        Ok(result)
    }
}
fn tie(a: &Candidate<'_>, b: &Candidate<'_>) -> std::cmp::Ordering {
    a.r.namespace
        .cmp(b.r.namespace)
        .then_with(|| a.r.id.cmp(b.r.id))
}
fn rank(
    rows: &mut [Candidate<'_>],
    weight: f64,
    k: f64,
    slot: usize,
    value: fn(&Candidate<'_>) -> Option<f64>,
) -> Result<(), Error> {
    rows.sort_unstable_by(|a, b| {
        value(b)
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&value(a).unwrap_or(f64::NEG_INFINITY))
            .then_with(|| tie(a, b))
    });
    let mut pos = 0_u32;
    for c in rows {
        if value(c).is_none() {
            break;
        }
        pos = pos.checked_add(1).ok_or(Error::Limit)?;
        c.ranks[slot] = pos;
        c.score += weight / (f64::from(pos) + k);
    }
    Ok(())
}
#[allow(clippy::cast_precision_loss)] // Exponential decay and display scores use f64.
fn finish(
    mut rows: Vec<Candidate<'_>>,
    q: &Request,
    w: &Weights,
    generation: u64,
    offset: usize,
    plan: &query::Plan,
) -> Result<Results, Error> {
    let (facets, aggregate) = analytics::compute(&rows, q)?;
    let mut counts = std::collections::HashMap::new();
    let mut groups = Map::new();
    let scratch = std::env::temp_dir();
    let mut values = runs::Distribution::new(&scratch, 8 << 20);
    for c in &rows {
        let pair = counts
            .entry(c.r.text)
            .or_insert((0usize, 0., None::<usize>));
        pair.0 += 1;
        if let Order::Frecency(now) = q.order {
            pair.1 += (-(now.saturating_sub(c.r.time).max(0) as f64) / w.half_life).exp2();
        }
        if let Some(k) = &q.stats {
            values.add(c.r.measurements(k))?;
        }
        if let Some(v) = q.group.as_ref().and_then(|s| c.r.attrs.fields.get(s)) {
            *groups.entry(v.clone()).or_default() += 1;
        }
    }
    let hybrid = q.vector.is_some() && !q.text.trim().is_empty();
    if hybrid && q.order == Order::Relevance {
        rank(&mut rows, w.lexical, w.fusion, 0, |c| c.lexical)?;
        rank(&mut rows, w.vector, w.fusion, 1, |c| c.similarity)?;
    }
    for c in &mut rows {
        let (n, decay, _) = counts[c.r.text];
        c.frequency = n;
        c.set_score(q, w, hybrid, n, decay);
    }
    let compare = |a: &Candidate<'_>, b: &Candidate<'_>| {
        (match &q.order {
            Order::Recent => b.r.time.cmp(&a.r.time),
            Order::Desc(k) => b.r.number(k).cmp(&a.r.number(k)),
            _ => b
                .score
                .total_cmp(&a.score)
                .then_with(|| b.r.time.cmp(&a.r.time)),
        })
        .then_with(|| tie(a, b))
    };
    let total = rows.len();
    if q.distinct && total != counts.len() {
        // Compact in place. Every retained position is at or before the read cursor.
        let mut kept = 0;
        for i in 0..total {
            let Some((_, _, best)) = counts.get_mut(rows[i].r.text) else {
                continue;
            };
            if let Some(existing) = *best {
                if compare(&rows[i], &rows[existing]).is_lt() {
                    rows.swap(i, existing);
                }
            } else {
                *best = Some(kept);
                rows.swap(i, kept);
                kept += 1;
            }
        }
        rows.truncate(kept);
    }
    paginate(&mut rows, offset, q.limit, compare);
    let mut budget = 16 << 20;
    let hits = rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(q.limit)
        .map(|(i, c)| {
            let previous = i.checked_sub(1).and_then(|j| rows.get(j));
            c.hit(q, w, plan, &mut budget, previous)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Results {
        facets,
        aggregate,
        generations: Vec::new(),
        generation,
        total,
        unique: counts.len(),
        hits,
        summary: values.finish(q.width, &|| false)?,
        groups,
    })
}

#[derive(Clone)]
struct Occurrence(Arc<Record>);
impl Ord for Occurrence {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .0
            .time
            .cmp(&self.0.time)
            .then_with(|| self.0.namespace.cmp(&other.0.namespace))
            .then_with(|| self.0.id.cmp(&other.0.id))
    }
}
impl PartialOrd for Occurrence {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Occurrence {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Occurrence {}

/// Identifier for a recent result. No plaintext or approximate counts.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    /// Source.
    pub namespace: String,
    /// Source-local identifier.
    pub id: String,
}
impl Index {
    /// Page newest-first without computing totals or sorting candidates.
    /// # Errors
    /// Requires recent ordering and no vector, grouping or metric request.
    /// Cancellation and stale snapshots return no partial page.
    pub fn recent(
        &self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        if q.has_output()
            || q.explain
            || q.highlight
            || q.context.is_some()
            || q.order != Order::Recent
            || q.vector.is_some()
            || q.group.is_some()
            || q.stats.is_some()
        {
            return Err(Error::Invalid);
        }
        self.require_fresh(q)?;
        let plan = q.plan_for(&self.weights)?;
        let mut seen = Set::new();
        let mut out = Vec::new();
        let mut skip = q.offset;
        for Occurrence(r) in self.timeline.iter() {
            if out.len() == q.limit {
                break;
            }
            if cancel() || !self.current(self.generation) {
                return Err(Error::Cancelled);
            }
            if q.namespaces
                .as_ref()
                .is_some_and(|set| !set.contains(&r.namespace))
                || !allow(&r.namespace, &r.id)
                || !q.filter.accepts(r)
                || !plan.matches(q, r, &self.weights)
                || q.distinct && !seen.insert(&r.text)
            {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            out.push(Key {
                namespace: r.namespace.clone(),
                id: r.id.clone(),
            });
        }
        if cancel() || !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        Ok(out)
    }
}

/// Type of an optional user attribute in a replicated collection.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Multiple keyword labels.
    Keywords,
    /// Multiple integer measurements.
    Integers,
    /// Free text.
    Text,
    /// Exact label.
    Keyword,
    /// Caller-normalised path.
    Path,
    /// Signed count or other integer.
    Integer,
    /// Epoch seconds.
    Timestamp,
    /// Nonnegative elapsed time.
    Duration,
    /// Opaque bytes with no text or numeric interpretation.
    Bytes,
    /// Fixed embedding dimensions.
    Vector(usize),
}
/// Strict allowlist for caller-authenticated snapshots. Content and time are built in.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    /// Allowed optional attributes and types.
    pub fields: Map<String, Kind>,
}
impl Schema {
    fn accepts(&self, r: &Record) -> bool {
        r.tags.keys().all(|k| matches!(self.fields.get(k), Some(Kind::Keywords))) &&
        r.metrics.keys().all(|k| matches!(self.fields.get(k), Some(Kind::Integers))) &&
        r.blobs.keys().all(|k| matches!(self.fields.get(k), Some(Kind::Bytes))) &&
        r.nulls.iter().all(|k|self.fields.contains_key(k)) &&
        r.fields.keys().all(|name|matches!(self.fields.get(name),Some(Kind::Text|Kind::Keyword|Kind::Path)))&&
 r.numbers.iter().all(|(name,n)|match self.fields.get(name){Some(Kind::Integer|Kind::Timestamp)=>true,Some(Kind::Duration)=>*n>=0,_=>false})&&
 r.vectors.iter().all(|(name,v)|matches!(self.fields.get(name),Some(Kind::Vector(dim)) if *dim==v.len()))
    }
}
impl Index {
    fn require_fresh(&self, q: &Request) -> Result<(), Error> {
        for (ns, min) in &q.minimum_revisions {
            if q.namespaces.as_ref().is_some_and(|set| !set.contains(ns))
                || !self.data.contains_key(ns)
                || self.revisions.get(ns).is_none_or(|rev| rev < min)
            {
                return Err(Error::Unavailable);
            }
        }
        Ok(())
    }
    /// Atomically replace a read-only namespace with authenticated, pre-screened records.
    /// Callers own the durable revision floor, trust, key unwrapping and decryption.
    /// # Errors
    /// Rejects mixed sources, invalid attributes, duplicate IDs, stale writes or rollback.
    pub fn install(
        &mut self,
        namespace: &str,
        revision: u64,
        schema: &Schema,
        records: Vec<Record>,
    ) -> Result<(), Error> {
        if namespace.is_empty()
            || namespace.len() > 256
            || self.revisions.get(namespace).is_some_and(|prev| {
                revision < *prev || revision == *prev && self.data.contains_key(namespace)
            })
            || self.data.contains_key(namespace) && !self.revisions.contains_key(namespace)
        {
            return Err(Error::Invalid);
        }
        let mut rows = Map::new();
        for r in records {
            self.weights.check_record(&r)?;
            if r.namespace != namespace
                || !schema.accepts(&r)
                || rows.insert(r.id.clone(), Arc::new(r)).is_some()
            {
                return Err(Error::Invalid);
            }
        }
        self.advance()?;
        self.detach(namespace);
        Arc::make_mut(&mut self.timeline).extend(rows.values().cloned().map(Occurrence));
        Arc::make_mut(&mut self.data).insert(namespace.into(), rows);
        self.revisions.insert(namespace.into(), revision);
        Ok(())
    }
}

fn validate_batch(queries: &[Request]) -> Result<(), Error> {
    if queries.len() > 128
        || queries.iter().map(|q| q.limit.min(10001)).sum::<usize>() > 10000
        || queries
            .iter()
            .filter(|q| q.group.is_some() || q.stats.is_some() || q.has_output())
            .count()
            > 1
    {
        return Err(Error::Limit);
    }
    Ok(())
}

/// Validated execution strategy without query terms, identifiers or values.
#[derive(Serialize)]
#[allow(clippy::struct_excessive_bools)] // Independent stages.
pub struct QueryPlan {
    /// Ranking order.
    pub order: &'static str,
    /// Lexical matching enabled.
    pub lexical: bool,
    /// Vector scoring enabled.
    pub vector: bool,
    /// Context scoring enabled.
    pub context: bool,
    /// Collapse identical text after access checks.
    pub distinct: bool,
    /// Requested page size.
    pub limit: usize,
    /// Immutable generation.
    pub generation: u64,
}
impl Index {
    /// Validate and describe a request without executing it.
    /// # Errors
    /// Rejects invalid, expired and unavailable requests.
    pub fn explain(&self, q: &Request) -> Result<QueryPlan, Error> {
        self.require_fresh(q)?;
        q.plan_for(&self.weights)?;
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        Ok(QueryPlan {
            order: match q.order {
                Order::Recent => "recent",
                Order::Desc(_) => "desc",
                Order::Relevance => "relevance",
                Order::Frecency(_) => "frecency",
                Order::Frequency => "frequency",
            },
            lexical: !q.text.trim().is_empty(),
            vector: q.vector.is_some(),
            context: self.weights.ranking(q).is_some(),
            distinct: q.distinct,
            limit: q.limit,
            generation: self.generation,
        })
    }
    /// Evaluate a batch with one access decision per eligible key.
    /// # Errors
    /// Fails atomically on invalid input, excess candidates or a stale snapshot.
    pub fn search_batch(
        &self,
        queries: &[Request],
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Vec<Results>, Error> {
        self.search_batch_until(queries, allow, || false)
    }
    /// Execute a batch with cooperative cancellation. No partial results escape.
    /// # Errors
    /// Returns the same errors as `search_batch`, including `Error::Cancelled`.
    pub fn search_batch_until(
        &self,
        queries: &[Request],
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Results>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        validate_batch(queries)?;
        let plans = queries
            .iter()
            .map(|q| {
                self.require_fresh(q)?;
                q.plan_for(&self.weights)
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Share access decisions across requests, never their match vectors.
        let mut authorised = Vec::new();
        for (ns, data) in self.data.iter() {
            if !queries
                .iter()
                .any(|q| q.namespaces.as_ref().is_none_or(|set| set.contains(ns)))
            {
                continue;
            }
            for (id, r) in data {
                if cancel() || !self.current(self.generation) {
                    return Err(Error::Cancelled);
                }
                if allow(ns, id) {
                    authorised.push(r.as_ref());
                }
            }
        }
        let scratch = std::env::temp_dir();
        let out = queries
            .iter()
            .zip(&plans)
            .map(|(q, plan)| {
                let mut rows = Vec::new();
                let mut spilled = None;
                for &r in &authorised {
                    if cancel() || !self.current(self.generation) {
                        return Err(Error::Cancelled);
                    }
                    if q.namespaces
                        .as_ref()
                        .is_some_and(|set| !set.contains(&r.namespace))
                    {
                        continue;
                    }
                    Candidate::append(&mut rows, r, q, &self.weights, plan)?;
                    if rows.len() >= 32768 {
                        let runs = spilled.get_or_insert_with(|| {
                            runs::Ranking::new(&scratch, 8 << 20, q, &self.weights, q.offset)
                        });
                        for row in std::mem::take(&mut rows) {
                            runs.push(&row, q, &self.weights)?;
                        }
                    }
                }
                if let Some(mut runs) = spilled {
                    for row in &rows {
                        runs.push(row, q, &self.weights)?;
                    }
                    runs.finish(q, &self.weights, self.generation, q.offset, plan, &cancel)
                } else {
                    finish(rows, q, &self.weights, self.generation, q.offset, plan)
                }
            })
            .collect();
        if cancel() || !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        out
    }
}

fn paginate<T>(
    rows: &mut Vec<T>,
    offset: usize,
    limit: usize,
    compare: impl Fn(&T, &T) -> std::cmp::Ordering + Copy,
) {
    if offset >= rows.len() || limit == 0 {
        rows.clear();
    }
    let end = offset.saturating_add(limit);
    if end < rows.len() {
        rows.select_nth_unstable_by(end, compare);
        rows.truncate(end);
    }
    rows.sort_unstable_by(compare);
}

fn estimated_size(r: &Record) -> usize {
    let base = 32 + r.namespace.len() + r.id.len() + r.text.len() * 2;
    base + r
        .fields
        .iter()
        .map(|(k, v)| 16 + k.len() + v.len())
        .sum::<usize>()
        + r.blobs
            .iter()
            .map(|(k, v)| 16 + k.len() + v.len())
            .sum::<usize>()
        + r.numbers.keys().map(|k| 20 + k.len()).sum::<usize>()
        + r.tags
            .iter()
            .map(|(k, v)| k.len() + v.iter().map(|s| s.len() + 4).sum::<usize>())
            .sum::<usize>()
        + r.metrics
            .iter()
            .map(|(k, v)| k.len() + v.len() * 21)
            .sum::<usize>()
        + r.nulls.iter().map(|s| s.len() + 4).sum::<usize>()
        + r.vectors
            .iter()
            .map(|(k, v)| k.len() + v.len() * 4 + 8)
            .sum::<usize>()
}
