//! Typed output, facet counts and bounded nested summaries.
use super::{Candidate, Deserialize, Error, Map, Record, Request, Serialize, Set};
use zeroize::Zeroize;

/// Projected data has an explicit allowlist and is absent by default.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    /// A string.
    Text(String),
    /// An integer.
    Integer(i64),
    /// Multiple labels.
    Keywords(Vec<String>),
    /// Multiple measurements.
    Integers(Vec<i64>),
    /// Opaque data. The JSON wrapper distinguishes bytes from numeric arrays.
    Bytes(#[serde(with = "projected_bytes")] Vec<u8>),
    /// Explicit null.
    Null,
}
mod projected_bytes {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Output<'a> {
            bytes: &'a [u8],
        }
        Output { bytes }.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            bytes: Vec<u8>,
        }
        Ok(Input::deserialize(d)?.bytes)
    }
}
impl Drop for Value {
    fn drop(&mut self) {
        match self {
            Self::Text(s) => s.zeroize(),
            Self::Integer(n) => n.zeroize(),
            Self::Keywords(v) => v.zeroize(),
            Self::Integers(v) => v.zeroize(),
            Self::Bytes(v) => v.zeroize(),
            Self::Null => {}
        }
    }
}

/// Hierarchical grouping, evaluated before deduplication and pagination.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Aggregate {
    /// Up to four successive keyword dimensions.
    pub by: Vec<String>,
    /// Optional measurement field.
    pub metric: Option<String>,
}

/// A record can contribute to several siblings, once per unique label.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Bucket {
    /// Eligible occurrences.
    pub count: usize,
    /// Number of observations.
    pub observations: usize,
    /// Sum of all observations.
    pub sum: i128,
    /// Minimum, absent for no observations.
    pub min: Option<i64>,
    /// Maximum, absent for no observations.
    pub max: Option<i64>,
    /// Groups one level deeper.
    pub children: Map<String, Self>,
}

impl Record {
    pub(super) fn validate_arrays(&self) -> Result<(), Error> {
        let mut names = Set::new();
        for name in self
            .fields
            .keys()
            .chain(self.numbers.keys())
            .chain(self.vectors.keys())
            .chain(self.blobs.keys())
            .chain(self.tags.keys())
            .chain(self.metrics.keys())
            .chain(&self.nulls)
        {
            if name.is_empty()
                || name.len() > 256
                || name == "text"
                || name == "time"
                || !names.insert(name)
            {
                return Err(Error::Invalid);
            }
        }
        if names.len() > 256
            || self.blobs.values().map(Vec::len).sum::<usize>() > 1 << 20
            || self.tags.values().map(Vec::len).sum::<usize>()
                + self.metrics.values().map(Vec::len).sum::<usize>()
                > 4096
            || self.text.len()
                + self.fields.values().map(String::len).sum::<usize>()
                + self.tags.values().flatten().map(String::len).sum::<usize>()
                > 1 << 20
        {
            return Err(Error::Limit);
        }
        Ok(())
    }
    pub(crate) fn present(&self, k: &str) -> bool {
        k == "text"
            || self.fields.contains_key(k)
            || self.number(k).is_some()
            || self.vectors.contains_key(k)
            || self.blobs.contains_key(k)
            || self.tags.contains_key(k)
            || self.metrics.contains_key(k)
            || self.nulls.contains(k)
    }
    fn labels(&self, key: &str) -> Set<&str> {
        self.fields
            .get(key)
            .into_iter()
            .chain(self.tags.get(key).into_iter().flatten())
            .map(String::as_str)
            .collect()
    }
    fn selected(&self, k: &str) -> Option<Value> {
        if self.nulls.contains(k) {
            return Some(Value::Null);
        }
        if k == "text" {
            return Some(Value::Text(self.text.clone()));
        }
        self.number(k)
            .map(Value::Integer)
            .or_else(|| self.fields.get(k).cloned().map(Value::Text))
            .or_else(|| self.tags.get(k).cloned().map(Value::Keywords))
            .or_else(|| self.metrics.get(k).cloned().map(Value::Integers))
            .or_else(|| self.blobs.get(k).cloned().map(Value::Bytes))
    }
    pub(super) fn project(
        &self,
        q: &Request,
        budget: &mut usize,
    ) -> Result<Map<String, Value>, Error> {
        self.project_row(self.into(), q, budget)
    }
    pub(super) fn project_row(
        &self,
        row: super::Row<'_>,
        q: &Request,
        budget: &mut usize,
    ) -> Result<Map<String, Value>, Error> {
        let mut fields = Map::new();
        for k in &q.select {
            let value = match k.as_str() {
                "text" if !self.nulls.contains(k) => Some(Value::Text(row.text.into())),
                "time" if !self.nulls.contains(k) => Some(Value::Integer(row.time)),
                _ => self.selected(k),
            };
            if let Some(value) = value {
                let size = match &value {
                    Value::Text(s) => s.len(),
                    Value::Bytes(v) => v.len(),
                    Value::Keywords(v) => v.iter().map(|s| s.len() + 24).sum(),
                    Value::Integers(v) => v.len() * 8,
                    Value::Null | Value::Integer(_) => 8,
                };
                *budget = budget
                    .checked_sub(size + k.len() + 32)
                    .ok_or(Error::Limit)?;
                fields.insert(k.clone(), value);
            }
        }
        Ok(fields)
    }
}

fn charge(budget: &mut usize, size: usize) -> Result<(), Error> {
    *budget = budget.checked_sub(size).ok_or(Error::Limit)?;
    Ok(())
}
impl Bucket {
    fn merge(&mut self, other: Self) {
        self.count = self.count.saturating_add(other.count);
        self.observations = self.observations.saturating_add(other.observations);
        self.sum = self.sum.saturating_add(other.sum);
        self.min = match (self.min, other.min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        for (k, child) in other.children {
            self.children.entry(k).or_default().merge(child);
        }
    }
    fn add(
        &mut self,
        r: super::Row<'_>,
        dims: &[String],
        metric: Option<&str>,
        budget: &mut usize,
    ) -> Result<(), Error> {
        charge(budget, 1)?;
        self.count += 1;
        if let Some(k) = metric {
            for n in r.measurements(k) {
                charge(budget, 1)?;
                self.observations += 1;
                self.sum += i128::from(n);
                self.min = Some(self.min.map_or(n, |v| v.min(n)));
                self.max = Some(self.max.map_or(n, |v| v.max(n)));
            }
        }
        if let Some((field, rest)) = dims.split_first() {
            for label in r.attrs.labels(field) {
                if !self.children.contains_key(label) {
                    charge(budget, label.len() + 128)?;
                }
                self.children
                    .entry(label.into())
                    .or_default()
                    .add(r, rest, metric, budget)?;
            }
        }
        Ok(())
    }
}
pub(super) type Facets = Map<String, Map<String, usize>>;

#[derive(Serialize, Deserialize)]
struct SpilledAnalytics {
    facets: Facets,
    root: Option<Bucket>,
}

pub(super) struct Accumulator {
    budget: usize,
    spill: Option<std::sync::Arc<crate::OffloadPool>>,
    spilled: Vec<std::sync::Arc<crate::SpillHandle>>,
    facet_keys: Vec<String>,
    has_aggregate: bool,
    charged: usize,
    pub facets: Facets,
    pub root: Option<Bucket>,
}
impl Accumulator {
    pub fn new(q: &Request) -> Self {
        Self::with_spill(q, None)
    }
    pub fn with_spill(q: &Request, spill: Option<std::sync::Arc<crate::OffloadPool>>) -> Self {
        Self {
            budget: 32 << 20,
            spill,
            spilled: Vec::new(),
            facet_keys: q.facets.iter().cloned().collect(),
            has_aggregate: q.aggregate.is_some(),
            charged: 0,
            facets: q.facets.iter().map(|k| (k.clone(), Map::new())).collect(),
            root: q.aggregate.as_ref().map(|_| Bucket::default()),
        }
    }
    pub fn add(&mut self, r: &Record, q: &Request) -> Result<(), Error> {
        self.add_row(r.into(), q)
    }
    /// Accumulate analytics while charging newly allocated state against an external
    /// workspace budget. When an [`crate::OffloadPool`] is attached, flushes the
    /// in-memory state to private scratch storage before retrying.
    pub fn add_charged(
        &mut self,
        r: &Record,
        q: &Request,
        budget: &mut usize,
    ) -> Result<(), Error> {
        let before = self.budget;
        let res = self.add_row(r.into(), q);
        let spent = before.saturating_sub(self.budget);
        if res.is_ok()
            && let Some(left) = budget.checked_sub(spent)
        {
            *budget = left;
            self.charged = self.charged.saturating_add(spent);
            return Ok(());
        }
        let Some(pool) = self.spill.clone() else {
            return Err(res.err().unwrap_or(Error::Limit));
        };
        if self.facets.values().all(Map::is_empty)
            && self.root.as_ref().is_none_or(|b| b.count == 0)
        {
            return Err(res.err().unwrap_or(Error::Limit));
        }
        self.flush(&pool, budget, &|| false)?;
        if res.is_ok() {
            // The row was already folded into the flushed run; do not double-count it.
            return Ok(());
        }
        let before = self.budget;
        self.add_row(r.into(), q)?;
        let spent = before.saturating_sub(self.budget);
        if let Some(left) = budget.checked_sub(spent) {
            *budget = left;
            self.charged = self.charged.saturating_add(spent);
        }
        Ok(())
    }
    fn flush(
        &mut self,
        pool: &std::sync::Arc<crate::OffloadPool>,
        budget: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        let snap = SpilledAnalytics {
            facets: std::mem::take(&mut self.facets),
            root: self.root.take(),
        };
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&snap).map_err(|_| Error::Invalid)?);
        let handle = pool.write_until(&bytes, cancel)?;
        self.spilled.push(handle);
        self.facets = self
            .facet_keys
            .iter()
            .map(|k| (k.clone(), Map::new()))
            .collect();
        self.root = self.has_aggregate.then(Bucket::default);
        self.budget = 32 << 20;
        *budget = budget.saturating_add(self.charged);
        self.charged = 0;
        Ok(())
    }
    /// Merge any spilled analytics runs back into exact final facets and aggregate bucket.
    pub fn finish_until(
        mut self,
        cancel: impl Fn() -> bool,
    ) -> Result<(Facets, Option<Bucket>), Error> {
        let runs = std::mem::take(&mut self.spilled);
        for handle in runs {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let raw = zeroize::Zeroizing::new(handle.read_until(&cancel)?);
            let part: SpilledAnalytics =
                serde_json::from_slice(&raw).map_err(|_| Error::Invalid)?;
            drop(handle);
            for (name, counts) in part.facets {
                let dst = self.facets.entry(name).or_default();
                for (label, count) in counts {
                    *dst.entry(label).or_default() += count;
                }
            }
            match (&mut self.root, part.root) {
                (Some(dst), Some(src)) => dst.merge(src),
                (slot @ None, Some(src)) => *slot = Some(src),
                _ => {}
            }
        }
        Ok((self.facets, self.root))
    }
    fn add_row(&mut self, r: super::Row<'_>, q: &Request) -> Result<(), Error> {
        for (name, counts) in &mut self.facets {
            for v in r.attrs.labels(name) {
                if !counts.contains_key(v) {
                    charge(&mut self.budget, v.len() + 64)?;
                }
                *counts.entry(v.into()).or_default() += 1;
            }
        }
        if let (Some(a), Some(root)) = (&q.aggregate, &mut self.root) {
            root.add(r, &a.by, a.metric.as_deref(), &mut self.budget)?;
        }
        Ok(())
    }
}
pub(super) fn compute(
    rows: &[Candidate<'_>],
    q: &Request,
) -> Result<(Facets, Option<Bucket>), Error> {
    let mut acc = Accumulator::new(q);
    if !q.facets.is_empty() || q.aggregate.is_some() {
        for c in rows {
            acc.add_row(c.r, q)?;
        }
    }
    Ok((acc.facets, acc.root))
}
