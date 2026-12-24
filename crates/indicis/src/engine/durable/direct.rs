//! Exact primary-column execution without reconstructing the application index.
mod paged;
use super::{
    Database, Error, Map, Request, Results, Storage,
    binary::{Page, Row},
};
use crate::{Filter, Hit, Order};
pub use paged::*;
use std::cmp::Reverse;
type Winner = (Reverse<i64>, String, String, usize, u64);
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};

#[derive(Clone, Copy)]
struct Ranked<'a> {
    row: Row<'a>,
    lexical: f64,
    score: f64,
    recent: bool,
    position: (usize, usize),
}
impl Ord for Ranked<'_> {
    fn cmp(&self, b: &Self) -> Ordering {
        let rank = if self.recent {
            Ordering::Equal
        } else {
            b.score.total_cmp(&self.score)
        };
        rank.then_with(|| b.row.time.cmp(&self.row.time))
            .then_with(|| self.row.ns.cmp(b.row.ns))
            .then_with(|| self.row.id.cmp(b.row.id))
    }
}
impl PartialOrd for Ranked<'_> {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl PartialEq for Ranked<'_> {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b).is_eq()
    }
}
impl Eq for Ranked<'_> {}

fn retain<T: Ord>(top: &mut BinaryHeap<T>, row: T, k: usize) {
    if top.len() < k {
        top.push(row);
    } else if let Some(mut worst) = top.peek_mut()
        && row < *worst
    {
        *worst = row;
    }
}
impl<S: Storage> Database<S> {
    pub(super) fn all_binary(&self) -> bool {
        if self.head.version == 2 {
            self.head.directory.values().all(|d| d.all_binary)
        } else {
            self.head.blocks.values().flatten().all(|b| b.binary)
        }
    }
    pub(super) fn direct(&self, q: &Request) -> bool {
        if q.explain || q.subsequence {
            return false;
        }
        if q.vector.is_some() {
            return q.text.trim().is_empty()
                && q.order == Order::Relevance
                && self.head.weights.ranking(q).is_none()
                && !q.highlight
                && !q.syntax
                && q.analyser.is_none()
                && !q.has_output()
                && !q.distinct
                && q.stats.is_none()
                && q.group.is_none()
                && matches!(q.filter, Filter::AnyRecord)
                && self.all_binary();
        }
        let w = &self.head.weights;
        self.all_binary()
            && w.fields.len() == 1
            && w.fields.get("text").is_some_and(|v| *v > 0.)
            && w.policy
                .as_ref()
                .is_none_or(|p| p.get("text").is_none_or(|f| f.analyser.is_none()))
            && w.ranking(q).is_none()
            && matches!(q.order, Order::Relevance | Order::Recent)
            && !q.syntax
            && !q.highlight
            && q.analyser.is_none()
            && q.vector.is_none()
            && q.stats.is_none()
            && q.group.is_none()
    }

    pub(super) fn literal(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        q.plan_for(&self.head.weights)?;
        if !q.minimum_revisions.is_empty() {
            return Err(Error::Unavailable);
        }
        if let Some(vector) = &q.vector {
            return self.vectors(q, vector, allow, cancel);
        }
        let terms: Vec<_> = q.text.split_whitespace().collect();
        let recent = q.order == Order::Recent;
        let k = if q.limit == 0 {
            0
        } else {
            q.offset.saturating_add(q.limit)
        };
        let buffers = self.buffers(q, &cancel)?;
        let w = &self.head.weights;
        let estimated = buffers.iter().map(|(_, n)| n).sum::<usize>().min(4_000_000);
        let mut acc = super::super::analytics::Accumulator::new(q);
        let mut top = BinaryHeap::<Ranked<'_>>::new();
        let mut counts = HashMap::new();
        let mut distinct = HashMap::new();
        let mut total = 0;
        for (block, (bytes, count)) in buffers.iter().enumerate() {
            let page = Page::open(bytes, *count)?;
            let mask = page.mask(&terms);
            if mask == 0 {
                continue;
            }
            let (bits, exact) = page.fragments.restrict(&terms, *count);
            let attrs = attributes(&page, q)?;
            for (i, row) in page.rows.into_iter().enumerate() {
                if i % 64 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                if bits[i / 64] >> (i % 64) & 1 == 0
                    || !Page::selected(mask, i)
                    || q.namespaces.as_ref().is_some_and(|s| !s.contains(row.ns))
                    || !allow(row.ns, row.id)
                {
                    continue;
                }
                if !exact && !terms.iter().all(|t| row.text.contains(t)) {
                    continue;
                }
                if let Some(records) = &attrs {
                    let r = &records[i];
                    if !q.filter.accepts_text(r, row.text) {
                        continue;
                    }
                    acc.add(r, q)?;
                }
                total += 1;
                if total > 4_000_000 {
                    return Err(Error::Limit);
                }
                if total == 4096 && counts.len() > 3072 && block < 2 {
                    counts.reserve(estimated.saturating_sub(counts.len()));
                }
                *counts.entry(row.text).or_insert(0usize) += 1;
                if k == 0
                    || recent
                        && !q.distinct
                        && top.len() == k
                        && top.peek().is_some_and(|v| v.row.time > row.time)
                {
                    continue;
                }
                let rank = ranked(row, &terms, w, recent, (block, i));
                if q.distinct {
                    let best = distinct.entry(row.text).or_insert(rank);
                    *best = rank.min(*best);
                } else {
                    retain(&mut top, rank, k);
                }
            }
        }
        if q.distinct {
            for best in distinct.values() {
                retain(&mut top, *best, k);
            }
        }
        let hits = collect_hits(top, q, &buffers, &counts, &cancel)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(Results {
            facets: acc.facets,
            aggregate: acc.root,
            generations: Vec::new(),
            generation: self.generation(),
            total,
            unique: counts.len(),
            hits,
            summary: None,
            groups: Map::new(),
        })
    }

    fn vectors(
        &mut self,
        q: &Request,
        v: &crate::Vector,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let buffers = self.buffers(q, &cancel)?;
        let mut counts = HashMap::new();
        let mut total = 0;
        let mut top = BinaryHeap::new();
        let k = q.offset.saturating_add(q.limit);
        let weight = self.head.weights.vector;
        for (raw, n) in &buffers {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let page = Page::open(raw, *n)?;
            page.column(&v.field, |i, values| {
                if i % 64 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                let row = page.rows[i];
                if q.namespaces.as_ref().is_some_and(|s| !s.contains(row.ns))
                    || !allow(row.ns, row.id)
                {
                    return Ok(());
                }
                if values.iter().any(|x| !x.is_finite()) {
                    return Err(Error::Invalid);
                }
                let similarity = v.score_slice(values)?;
                total += 1;
                if total > 4_000_000 {
                    return Err(Error::Limit);
                }
                *counts.entry(row.text).or_insert(0usize) += 1;
                retain(
                    &mut top,
                    Ranked {
                        row,
                        lexical: similarity,
                        score: similarity.mul_add(weight, 0.),
                        recent: false,
                        position: (0, i),
                    },
                    k,
                );
                Ok(())
            })?;
        }
        let hits = top
            .into_sorted_vec()
            .into_iter()
            .skip(q.offset)
            .map(|r| Hit {
                explanation: None,
                fields: Map::new(),
                spans: Vec::new(),
                context: None,
                namespace: r.row.ns.into(),
                id: r.row.id.into(),
                score: r.score,
                lexical: None,
                similarity: Some(r.lexical),
                frequency: counts[r.row.text],
            })
            .collect();
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(Results {
            facets: Map::new(),
            aggregate: None,
            generations: Vec::new(),
            generation: self.generation(),
            total,
            unique: counts.len(),
            hits,
            summary: None,
            groups: Map::new(),
        })
    }

    fn buffers(&mut self, q: &Request, cancel: &impl Fn() -> bool) -> Result<Vec<Buffer>, Error> {
        let w = &self.head.weights;
        let mut buffers = Vec::new();
        let mut budget = 512usize << 20;
        for b in self
            .head
            .blocks
            .values()
            .flatten()
            .filter(|b| b.possible(q, w))
        {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let data = self.cache.get(&self.store, b, self.options.cache_blocks)?;
            budget = budget.checked_sub(data.len()).ok_or(Error::Limit)?;
            buffers.push((data, b.count));
        }

        Ok(buffers)
    }
}
type Buffer = (super::Bytes, usize);
fn literal_score(text: &str, terms: &[&str], w: &super::Weights) -> f64 {
    terms
        .iter()
        .map(|t| {
            w.fields["text"]
                * w.prefix.mul_add(
                    f64::from(text.starts_with(t)),
                    w.exact.mul_add(f64::from(text == *t), 1.),
                )
        })
        .sum()
}
impl Ranked<'_> {
    fn hit_from_page(
        self,
        page: &Page<'_>,
        q: &Request,
        frequency: usize,
        budget: &mut usize,
    ) -> Result<Hit, Error> {
        let mut record = page
            .attributes(Some(self.position.1))?
            .pop()
            .ok_or(Error::Invalid)?;
        if q.select.contains("text") {
            record.text.push_str(self.row.text);
        }
        Ok(Hit {
            explanation: None,
            fields: record.project(q, budget)?,
            spans: Vec::new(),
            context: None,
            namespace: self.row.ns.into(),
            id: self.row.id.into(),
            score: self.score,
            lexical: Some(self.lexical),
            similarity: None,
            frequency,
        })
    }
    fn hit(
        self,
        q: &Request,
        buffers: &[Buffer],
        frequency: usize,
        budget: &mut usize,
    ) -> Result<Hit, Error> {
        if q.select.is_empty() {
            return Ok(Hit {
                explanation: None,
                fields: Map::new(),
                spans: Vec::new(),
                context: None,
                namespace: self.row.ns.into(),
                id: self.row.id.into(),
                score: self.score,
                lexical: Some(self.lexical),
                similarity: None,
                frequency,
            });
        }
        let (b, _) = self.position;
        let (raw, count) = &buffers[b];
        let page = Page::open(raw, *count)?;
        self.hit_from_page(&page, q, frequency, budget)
    }
}

fn attributes(page: &Page<'_>, q: &Request) -> Result<Option<Vec<super::Record>>, Error> {
    if matches!(q.filter, Filter::AnyRecord) && q.facets.is_empty() && q.aggregate.is_none() {
        Ok(None)
    } else {
        page.attributes(None).map(Some)
    }
}
#[allow(clippy::cast_precision_loss)] // Match the scan score. Ties use exact timestamps.
fn ranked<'a>(
    row: Row<'a>,
    terms: &[&str],
    w: &super::Weights,
    recent: bool,
    position: (usize, usize),
) -> Ranked<'a> {
    let lexical = literal_score(row.text, terms, w);
    let score = if recent {
        row.time as f64
    } else {
        lexical * w.lexical
    };
    Ranked {
        row,
        lexical,
        score,
        recent,
        position,
    }
}

impl<S: Storage> Database<S> {
    /// Return newest keys without computing frequencies or global counts.
    /// # Errors
    /// Rejects unsupported output, non-recent order, invalid requests or cancellation.
    pub fn recent(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<crate::Key>, Error> {
        q.plan_for(&self.head.weights)?;
        if q.order != Order::Recent
            || q.has_output()
            || q.explain
            || q.highlight
            || q.context.is_some()
            || q.vector.is_some()
            || q.group.is_some()
            || q.stats.is_some()
        {
            return Err(Error::Invalid);
        }
        if !q.minimum_revisions.is_empty() {
            return Err(Error::Unavailable);
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        if q.limit == 0 {
            return Ok(Vec::new());
        }
        let k = q.offset.saturating_add(q.limit);
        if !self.direct(q) || q.distinct || !matches!(q.filter, Filter::AnyRecord) || k > 10000 {
            return Ok(self
                .search_until(q, allow, cancel)?
                .hits
                .into_iter()
                .map(|h| crate::Key {
                    namespace: h.namespace,
                    id: h.id,
                })
                .collect());
        }
        Ok(self
            .newest(q, allow, cancel, false)?
            .into_iter()
            .map(|(_, namespace, id, _, _)| crate::Key { namespace, id })
            .collect())
    }

    /// Search a fully authorised collection. Use search for any scoped access.
    /// # Errors
    /// Rejects invalid requests, damaged summaries or unavailable data.
    pub fn search_all(&mut self, q: &Request) -> Result<Results, Error> {
        if !self.direct(q)
            || q.order != Order::Recent
            || q.distinct
            || q.has_output()
            || q.namespaces.is_some()
            || !q.minimum_revisions.is_empty()
            || !matches!(q.filter, Filter::AnyRecord)
            || q.offset.saturating_add(q.limit) > 10000
        {
            return self.search(q, |_, _| true);
        }
        q.plan_for(&self.head.weights)?;
        let mut terms = q.text.split_whitespace();
        let key = match (terms.next(), terms.next()) {
            (None, None) => 0,
            (Some(t), None) if t.len() <= 4 => super::fragments::key(t.as_bytes()),
            _ => return self.search(q, |_, _| true),
        };
        let Some(summary) = self.head.catalogue.as_ref() else {
            return self.search(q, |_, _| true);
        };
        let Some(&[total, unique]) = summary.totals.get(&key) else {
            return self.search(q, |_, _| true);
        };
        let mut hits = Vec::new();
        if total > q.offset && q.limit != 0 {
            let frequency = summary.frequency(&self.store, self.head.compression)?;
            for (Reverse(time), namespace, id, ordinal, lexical) in
                self.newest(q, |_, _| true, || false, true)?
            {
                #[allow(clippy::cast_precision_loss)]
                // Match ranked time scores, preserving integer ordering.
                let score = time as f64;
                hits.push(Hit {
                    explanation: None,
                    fields: Map::new(),
                    spans: Vec::new(),
                    context: None,
                    namespace,
                    id,
                    lexical: Some(f64::from_bits(lexical)),
                    similarity: None,
                    frequency: frequency(ordinal)?,
                    score,
                });
            }
            if hits.len() != (total - q.offset).min(q.limit) {
                return Err(Error::Invalid);
            }
        }
        Ok(Results {
            facets: Map::new(),
            aggregate: None,
            generations: Vec::new(),
            generation: self.generation(),
            total,
            unique,
            hits,
            summary: None,
            groups: Map::new(),
        })
    }
    fn newest(
        &mut self,
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
        score: bool,
    ) -> Result<Vec<Winner>, Error> {
        let k = q.offset.saturating_add(q.limit);
        let terms: Vec<_> = q.text.split_whitespace().collect();
        let mut start = 0usize;
        let mut blocks = Vec::new();
        for b in self.head.blocks.values().flatten() {
            if b.possible(q, &self.head.weights) {
                blocks.push((b, start));
            }
            start = start.checked_add(b.count).ok_or(Error::Limit)?;
        }
        blocks.sort_unstable_by_key(|(b, _)| Reverse(b.latest.unwrap_or(i64::MAX)));
        let mut top = BinaryHeap::<Winner>::new();
        for (b, base) in blocks {
            if cancel() {
                return Err(Error::Cancelled);
            }
            if top.len() == k
                && b.latest
                    .is_some_and(|t| top.peek().is_some_and(|v| Reverse(t) > v.0))
            {
                break;
            }
            let data = self.cache.get(&self.store, b, self.options.cache_blocks)?;
            let page = Page::open(&data, b.count)?;
            let mask = page.mask(&terms);
            let (bits, _) = page.fragments.restrict(&terms, b.count);
            for (i, row) in page.rows.iter().enumerate() {
                if i % 64 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                if top.len() == k
                    && top.peek().is_some_and(|(time, ns, id, ..)| {
                        (Reverse(row.time), row.ns, row.id) >= (*time, ns.as_str(), id.as_str())
                    })
                {
                    if b.latest.is_some() {
                        break;
                    }
                    continue;
                }
                if bits[i / 64] >> (i % 64) & 1 == 0
                    || !Page::selected(mask, i)
                    || q.namespaces.as_ref().is_some_and(|s| !s.contains(row.ns))
                    || !allow(row.ns, row.id)
                    || !terms.iter().all(|t| row.text.contains(t))
                {
                    continue;
                }
                if top.len() == k {
                    top.pop();
                }
                let lexical = if score {
                    literal_score(row.text, &terms, &self.head.weights)
                } else {
                    0.
                };
                top.push((
                    Reverse(row.time),
                    row.ns.into(),
                    row.id.into(),
                    base + i,
                    lexical.to_bits(),
                ));
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(top.into_sorted_vec().into_iter().skip(q.offset).collect())
    }
}

fn collect_hits(
    top: BinaryHeap<Ranked<'_>>,
    q: &Request,
    buffers: &[Buffer],
    counts: &HashMap<&str, usize>,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<Hit>, Error> {
    let mut budget = 16 << 20;
    top.into_sorted_vec()
        .into_iter()
        .skip(q.offset)
        .map(|item| {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let count = counts[item.row.text];
            item.hit(q, buffers, count, &mut budget)
        })
        .collect()
}
