//! Reuse bounded sort runs for exact global ordering, including frequency
//! and reciprocal ranks that cannot be computed from local top hits.
mod window;
use super::{
    Candidate, Error, Map, Order, Plan, Record, Request, Results, Summary, Weights,
    analytics::Accumulator,
};
use crate::external::Sort;
use serde::{Deserialize, Serialize};
use std::{
    cmp::{Ordering, Reverse},
    path::Path,
};
use window::Window;

pub(super) struct Distribution<'a> {
    values: Sort<'a, i64>,
    count: usize,
}
impl<'a> Distribution<'a> {
    pub(super) const fn new(path: &'a Path, limit: usize) -> Self {
        Self {
            values: Sort::bounded(path, limit),
            count: 0,
        }
    }
    pub(super) fn add(&mut self, values: impl Iterator<Item = i64>) -> Result<(), Error> {
        for v in values {
            self.count = self.count.checked_add(1).ok_or(Error::Limit)?;
            self.values.push(v, 0)?;
        }
        Ok(())
    }
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn finish(
        self,
        width: i64,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Summary>, Error> {
        let count = self.count;
        if count == 0 {
            return Ok(None);
        }
        let mut out = Summary {
            count,
            min: 0,
            max: 0,
            p50: 0,
            p95: 0,
            sum: 0,
            mean: 0.,
            buckets: Map::new(),
        };
        let size = i128::from(width);
        for (i, item) in self.values.ordered()?.enumerate() {
            if i % 1024 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let v = item?;
            if i == 0 {
                out.min = v;
            }
            if i == (count - 1) / 2 {
                out.p50 = v;
            }
            if i == count - 1 - count / 20 {
                out.p95 = v;
            }
            out.sum += i128::from(v);
            out.max = v;
            *out.buckets
                .entry(i128::from(v).div_euclid(size) * size)
                .or_default() += 1;
            if out.buckets.len() > (32 << 20) / 64 {
                return Err(Error::Limit);
            }
        }
        out.mean = out.sum as f64 / count as f64;
        Ok(Some(out))
    }
}

// Encode scores by bits so a spill cannot change ties or explanations.
#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Identity,
    Component(Reverse<u64>),
    Text(String),
    Ranked(Reverse<Option<i64>>, Reverse<u64>, Reverse<i64>),
}

#[derive(Serialize, Deserialize)]
struct Entry {
    key: Key,
    record: Record,
    parts: [Option<u64>; 2],
    proximity: u64,
    score: u64,
    frequency: usize,
    ranks: [u32; 2],
}
impl Ord for Entry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .cmp(&other.key)
            .then_with(|| self.record.namespace.cmp(&other.record.namespace))
            .then_with(|| self.record.id.cmp(&other.record.id))
    }
}
impl PartialOrd for Entry {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl PartialEq for Entry {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b).is_eq()
    }
}
impl Eq for Entry {}

const fn sortable(bits: u64) -> u64 {
    let sign = 1 << 63;
    if bits & sign == 0 { bits ^ sign } else { !bits }
}

impl Entry {
    fn new(c: &Candidate<'_>, q: &Request, w: &Weights) -> Self {
        let attrs = c.r.attrs;
        // Preferences are evaluated after sorting. They can test whether an
        // unselected field exists, but they never inspect opaque bytes.
        let presence = w.ranking(q).is_some_and(|ctx| !ctx.preferences.is_empty());
        let blobs = attrs
            .blobs
            .iter()
            .filter_map(|(key, data)| {
                if q.select.contains(key) {
                    Some((key.clone(), data.clone()))
                } else {
                    presence.then(|| (key.clone(), Vec::new()))
                }
            })
            .collect();
        Self {
            key: Key::Identity,
            record: Record {
                namespace: c.r.namespace.to_owned(),
                id: c.r.id.to_owned(),
                text: c.r.text.to_owned(),
                time: c.r.time,
                fields: attrs.fields.clone(),
                numbers: attrs.numbers.clone(),
                tags: attrs.tags.clone(),
                metrics: attrs.metrics.clone(),
                nulls: attrs.nulls.clone(),
                vectors: attrs.vectors.clone(),
                blobs,
            },
            parts: [c.lexical.map(f64::to_bits), c.similarity.map(f64::to_bits)],
            proximity: c.proximity.to_bits(),
            score: 0,
            frequency: 0,
            ranks: [0; 2],
        }
    }

    fn candidate(&self) -> Candidate<'_> {
        Candidate {
            r: (&self.record).into(),
            lexical: self.parts[0].map(f64::from_bits),
            similarity: self.parts[1].map(f64::from_bits),
            proximity: f64::from_bits(self.proximity),
            score: f64::from_bits(self.score),
            frequency: self.frequency,
            ranks: self.ranks,
        }
    }
    fn heap(&self) -> usize {
        super::estimated_size(&self.record)
    }
    fn send(self, to: &mut Sort<'_, Self>) -> Result<(), Error> {
        let size = self.heap();
        to.push(self, size)
    }
    fn order(&mut self, q: &Request, w: &Weights, n: usize, decay: f64, hybrid: bool) {
        self.frequency = n;
        let mut c = self.candidate();
        c.set_score(q, w, hybrid, n, decay);
        let key = match &q.order {
            Order::Recent => (Some(c.r.time), 0, 0),
            Order::Desc(field) => (c.r.number(field), 0, 0),
            _ => (None, sortable(c.score.to_bits()), c.r.time),
        };
        self.score = c.score.to_bits();
        self.key = Key::Ranked(Reverse(key.0), Reverse(key.1), Reverse(key.2));
    }
}

pub(super) struct Ranking<'a> {
    path: &'a Path,
    limit: usize,
    rows: Sort<'a, Entry>,
    window: Option<Box<Window<'a>>>,
}

impl<'a> Ranking<'a> {
    pub(super) fn new(
        path: &'a Path,
        limit: usize,
        q: &Request,
        w: &Weights,
        offset: usize,
    ) -> Self {
        Self {
            window: Window::new(path, limit, q, w, offset),
            path,
            limit,
            rows: Sort::bounded(path, limit),
        }
    }
    pub(super) fn push(
        &mut self,
        c: &Candidate<'_>,
        q: &Request,
        w: &Weights,
    ) -> Result<(), Error> {
        if let Some(window) = &mut self.window {
            return window.push(c, q, w, &mut self.rows);
        }
        Entry::new(c, q, w).send(&mut self.rows)
    }
    fn pass(
        &mut self,
        cancel: &impl Fn() -> bool,
        mut update: impl FnMut(&mut Entry) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let input = std::mem::replace(&mut self.rows, Sort::bounded(self.path, self.limit));
        for (i, row) in input.ordered()?.enumerate() {
            if i % 256 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let mut row = row?;
            update(&mut row)?;
            row.send(&mut self.rows)?;
        }
        Ok(())
    }
    fn component(
        &mut self,
        slot: usize,
        weight: f64,
        k: f64,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        let mut pos = 0_u32;
        self.pass(cancel, |row| {
            if row.parts[slot].is_some() {
                pos = pos.checked_add(1).ok_or(Error::Limit)?;
                row.ranks[slot] = pos;
                row.score = (f64::from_bits(row.score) + weight / (f64::from(pos) + k)).to_bits();
            }
            row.key = if slot == 0 {
                component_key(row.parts[1])
            } else {
                Key::Text(row.record.text.clone())
            };
            Ok(())
        })
    }

    #[allow(clippy::cast_precision_loss)]
    fn score(
        self,
        q: &Request,
        w: &Weights,
        hybrid: bool,
        window: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<(usize, Sort<'a, Entry>), Error> {
        let mut ranked = Sort::bounded(self.path, self.limit);
        let mut input = self.rows.ordered()?.peekable();
        let mut unique = 0;
        while let Some(item) = input.next() {
            let first = item?;
            let text = first.record.text.clone();
            unique += 1;
            let mut group = Sort::bounded(self.path, self.limit);
            let mut n = 0;
            let mut decay = 0.;
            let mut next = Some(first);
            while let Some(mut row) = next {
                if n % 256 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                n += 1;
                if let Order::Frecency(now) = q.order {
                    decay +=
                        (-(now.saturating_sub(row.record.time).max(0) as f64) / w.half_life).exp2();
                }
                // Frequency and decay are constant within one primary text.
                // Context can change the relative ordering, so defer it.
                if w.ranking(q).is_none() {
                    row.order(q, w, 1, 0., hybrid);
                    group.push_top(row, if q.distinct { 1 } else { window }, Entry::heap)?;
                } else {
                    row.key = Key::Identity;
                    row.send(&mut group)?;
                }
                next = input
                    .next_if(|r| r.as_ref().is_ok_and(|e| e.record.text == text))
                    .transpose()?;
            }
            let mut best = None;
            for (i, item) in group.ordered()?.enumerate() {
                if i % 256 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                let mut row = item?;
                row.order(q, w, n, decay, hybrid);
                if !q.distinct {
                    ranked.push_top(row, window, Entry::heap)?;
                } else if best.as_ref().is_none_or(|b| &row < b) {
                    best = Some(row);
                }
            }
            if let Some(row) = best {
                ranked.push_top(row, window, Entry::heap)?;
            }
        }
        Ok((unique, ranked))
    }

    pub(super) fn finish(
        mut self,
        q: &Request,
        w: &Weights,
        generation: u64,
        offset: usize,
        plan: &Plan,
        cancel: &impl Fn() -> bool,
    ) -> Result<Results, Error> {
        if let Some(window) = self.window.take() {
            return window.finish(self.rows, q, w, generation, offset, plan, cancel);
        }
        let hybrid = q.order == Order::Relevance && q.vector.is_some() && !q.text.trim().is_empty();
        let mut acc = Accumulator::new(q);
        let mut groups = Map::new();
        let mut group_bytes = 32usize << 20;
        let mut values = Distribution::new(self.path, self.limit);
        let mut total = 0;
        let mut last = None;
        self.pass(cancel, |row| {
            let r = &row.record;
            let id = (r.namespace.clone(), r.id.clone());
            if last.as_ref() == Some(&id) {
                return Err(Error::Invalid);
            }
            last = Some(id);
            total += 1;
            acc.add(r, q)?;
            if let Some(k) = &q.stats {
                values.add(super::Row::from(r).measurements(k))?;
            }
            if let Some(v) = q.group.as_ref().and_then(|s| r.fields.get(s)) {
                if !groups.contains_key(v) {
                    group_bytes = group_bytes.checked_sub(v.len() + 64).ok_or(Error::Limit)?;
                }
                *groups.entry(v.clone()).or_default() += 1;
            }
            row.key = if hybrid {
                component_key(row.parts[0])
            } else {
                Key::Text(r.text.clone())
            };
            Ok(())
        })?;
        let (facets, aggregate) = acc.finish_until(cancel)?;
        let summary = values.finish(q.width, cancel)?;
        if hybrid {
            self.component(0, w.lexical, w.fusion, cancel)?;
            self.component(1, w.vector, w.fusion, cancel)?;
        }
        let (unique, ranked) = self.score(q, w, hybrid, offset.saturating_add(q.limit), cancel)?;
        let mut budget = 16 << 20;
        let mut hits = Vec::new();
        let mut previous = None;
        for (i, item) in ranked
            .ordered()?
            .enumerate()
            .take(offset.saturating_add(q.limit))
        {
            if i % 256 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let row = item?;
            if i >= offset {
                hits.push(row.candidate().hit(
                    q,
                    w,
                    plan,
                    &mut budget,
                    previous.as_ref().map(Entry::candidate).as_ref(),
                )?);
            }
            previous = Some(row);
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(Results {
            facets,
            aggregate,
            generations: Vec::new(),
            generation,
            total,
            unique,
            hits,
            summary,
            groups,
        })
    }
}
fn component_key(value: Option<u64>) -> Key {
    Key::Component(Reverse(sortable(
        value.unwrap_or(f64::NEG_INFINITY.to_bits()),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Context, Filter, Preference};

    #[test]
    fn forced_runs_keep_only_projected_bytes_and_presence_for_preferences() -> Result<(), Error> {
        let scratch = tempfile::tempdir().expect("scratch");
        let w: Weights = serde_json::from_str(
            r#"{"policy":{
            "text":{"kind":"text"},
            "hidden":{"kind":"bytes","filter":true},
            "visible":{"kind":"bytes","project":true}
        }}"#,
        )
        .expect("weights");
        let mut row = Record::new("n", "z", "needle");
        row.blobs.insert("hidden".into(), vec![255; 65536]);
        row.blobs.insert("visible".into(), vec![0, 255]);
        let mut second = Record::new("n", "a", "needle");
        second.blobs.insert("visible".into(), Vec::new());
        for project in [false, true] {
            for context in [false, true] {
                let mut q = Request::literal("needle");
                if project {
                    q.select.insert("visible".into());
                }
                if context {
                    q.context = Some(Context {
                        preferences: vec![Preference {
                            filter: Filter::Exists("hidden".into()),
                            weight: 3.,
                        }],
                        ..Context::default()
                    });
                }
                let plan = q.plan_for(&w)?;
                let mut rows = Vec::new();
                Candidate::append(&mut rows, &row, &q, &w, &plan)?;
                Candidate::append(&mut rows, &second, &q, &w, &plan)?;
                let entry = Entry::new(&rows[0], &q, &w);
                assert_eq!(entry.record.blobs.contains_key("hidden"), context);
                assert_eq!(
                    entry.record.blobs.values().map(Vec::len).sum::<usize>(),
                    if project { 2 } else { 0 }
                );
                let mut sort = Ranking::new(scratch.path(), 1, &q, &w, 0);
                assert_eq!(sort.window.is_some(), !context);
                for c in &rows {
                    sort.push(c, &q, &w)?;
                }
                let spilled = sort.finish(&q, &w, 1, 0, &plan, &|| false)?;
                let oracle = super::super::finish(rows, &q, &w, 1, 0, &plan)?;
                assert_eq!(
                    serde_json::to_value(spilled).expect("spill"),
                    serde_json::to_value(oracle).expect("oracle")
                );
            }
        }
        Ok(())
    }
}
