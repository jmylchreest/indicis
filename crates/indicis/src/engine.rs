//! Synchronous local search with caller-owned access policy.
use crate::{
    Analyzer, Error,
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
mod query;
mod segments;
pub use query::*;
pub use segments::{Segment, Segments};

/// A single occurrence. Keys and attribute names must be non-secret.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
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
    fn validate(&self) -> Result<(), Error> {
        if self.id.is_empty()
            || self.namespace.is_empty()
            || self.fields.contains_key("text")
            || self.numbers.contains_key("time")
            || self
                .fields
                .keys()
                .any(|k| self.numbers.contains_key(k) || self.vectors.contains_key(k))
            || self.numbers.keys().any(|k| self.vectors.contains_key(k))
        {
            return Err(Error::Invalid);
        }
        if self.id.len() > 1024
            || self.namespace.len() > 256
            || self.fields.len() + self.vectors.len() + self.numbers.len() > 256
            || self.text.len() + self.fields.values().map(String::len).sum::<usize>() > 1 << 20
        {
            return Err(Error::Limit);
        }
        for v in self.vectors.values() {
            validate_vector(v)?;
        }
        Ok(())
    }
}
impl Drop for Record {
    fn drop(&mut self) {
        self.text.zeroize();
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
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Weights {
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
        r.validate()?;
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
        use crate::secrets::{Field, Input, Outcome};
        r.validate()?;
        for value in std::iter::once(&r.text).chain(r.fields.values()) {
            if provider.scan(Input {
                field: Field::Text,
                bytes: value.as_bytes(),
            }) != Outcome::Clean
            {
                return Err(Error::Blocked);
            }
        }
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
        let check = || {
            if cancel() || !self.current(self.generation) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        check()?;
        self.require_fresh(q)?;
        let plan = q.plan()?;
        let mut rows = Vec::new();
        for (ns, data) in self.data.iter() {
            if q.namespaces.as_ref().is_some_and(|s| !s.contains(ns)) {
                continue;
            }
            for (id, r) in data {
                check()?;
                if !allow(ns, id) || !q.filter.accepts(r) {
                    continue;
                }
                let lexical = plan.score(q, r, &self.weights);
                let similarity = q.vector.as_ref().map(|v| v.score(r)).transpose()?.flatten();
                if lexical.is_some() || similarity.is_some() {
                    rows.push(Candidate {
                        r,
                        lexical,
                        similarity,
                        score: 0.,
                        frequency: 0,
                    });
                }
            }
        }
        let result = finish(rows, q, &self.weights, self.generation);
        check()?;
        Ok(result)
    }
}

struct Candidate<'a> {
    r: &'a Record,
    lexical: Option<f64>,
    similarity: Option<f64>,
    score: f64,
    frequency: usize,
}
fn tie(a: &Candidate<'_>, b: &Candidate<'_>) -> std::cmp::Ordering {
    a.r.namespace
        .cmp(&b.r.namespace)
        .then_with(|| a.r.id.cmp(&b.r.id))
}
fn rank(rows: &mut [Candidate<'_>], weight: f64, k: f64, value: fn(&Candidate<'_>) -> Option<f64>) {
    rows.sort_unstable_by(|a, b| {
        value(b)
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&value(a).unwrap_or(f64::NEG_INFINITY))
            .then_with(|| tie(a, b))
    });
    let mut pos = 0.;
    for c in rows {
        if value(c).is_none() {
            break;
        }
        pos += 1.;
        c.score += weight / (pos + k);
    }
}
#[allow(clippy::cast_precision_loss)] // Floating metrics are approximate. Counts, order keys and sums stay integral.
fn summary(mut values: Vec<i64>, width: i64) -> Option<Summary> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let count = values.len();
    let sum = values.iter().copied().map(i128::from).sum::<i128>();
    let mut buckets = Map::new();
    let size = i128::from(width);
    for &n in &values {
        *buckets
            .entry(i128::from(n).div_euclid(size) * size)
            .or_default() += 1;
    }
    Some(Summary {
        count,
        sum,
        mean: sum as f64 / count as f64,
        min: values[0],
        max: values[count - 1],
        p50: values[(count - 1) / 2],
        p95: values[count - 1 - count / 20],
        buckets,
    })
}
#[allow(clippy::cast_precision_loss)] // Exponential decay and display scores use f64.
fn finish(mut rows: Vec<Candidate<'_>>, q: &Request, w: &Weights, generation: u64) -> Results {
    let mut counts = std::collections::HashMap::new();
    let mut groups = Map::new();
    let mut values = vec![];
    for c in &rows {
        let pair = counts
            .entry(c.r.text.as_str())
            .or_insert((0usize, 0., None::<usize>));
        pair.0 += 1;
        if let Order::Frecency(now) = q.order {
            pair.1 += (-(now.saturating_sub(c.r.time).max(0) as f64) / w.half_life).exp2();
        }
        if let Some(n) = q.stats.as_ref().and_then(|s| c.r.number(s)) {
            values.push(n);
        }
        if let Some(v) = q.group.as_ref().and_then(|s| c.r.fields.get(s)) {
            *groups.entry(v.clone()).or_default() += 1;
        }
    }
    let hybrid = q.vector.is_some() && !q.text.trim().is_empty();
    if hybrid && q.order == Order::Relevance {
        rank(&mut rows, w.lexical, w.fusion, |c| c.lexical);
        rank(&mut rows, w.vector, w.fusion, |c| c.similarity);
    }
    for c in &mut rows {
        let (n, decay, _) = counts[c.r.text.as_str()];
        c.frequency = n;
        c.score = match &q.order {
            Order::Relevance if hybrid => c.score,
            Order::Relevance => c
                .similarity
                .unwrap_or_default()
                .mul_add(w.vector, c.lexical.unwrap_or_default() * w.lexical),
            Order::Recent => c.r.time as f64,
            Order::Desc(key) => c.r.number(key).unwrap_or_default() as f64,
            Order::Frequency => n as f64,
            Order::Frecency(_) => decay,
        };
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
            let Some((_, _, best)) = counts.get_mut(rows[i].r.text.as_str()) else {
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
    if q.offset >= rows.len() || q.limit == 0 {
        rows.clear();
    }
    let end = q.offset.saturating_add(q.limit);
    if end < rows.len() {
        rows.select_nth_unstable_by(end, compare);
        rows.truncate(end);
    }
    rows.sort_unstable_by(compare);
    let hits = rows
        .into_iter()
        .skip(q.offset)
        .take(q.limit)
        .map(|c| Hit {
            namespace: c.r.namespace.clone(),
            id: c.r.id.clone(),
            frequency: c.frequency,
            score: c.score,
            lexical: c.lexical,
            similarity: c.similarity,
        })
        .collect();
    Results {
        generation,
        total,
        unique: counts.len(),
        hits,
        summary: summary(values, q.width),
        groups,
    }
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
        if q.order != Order::Recent || q.vector.is_some() || q.group.is_some() || q.stats.is_some()
        {
            return Err(Error::Invalid);
        }
        self.require_fresh(q)?;
        let plan = q.plan()?;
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
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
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
            r.validate()?;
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
