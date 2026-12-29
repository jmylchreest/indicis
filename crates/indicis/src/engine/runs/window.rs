//! For orders independent of global counts, retain only the competitive
//! window. Merge text counts with the final hit positions to fill frequency.
use super::{
    Accumulator, Candidate, Distribution, Entry, Error, Map, Order, Plan, Request, Results, Sort,
    Weights,
};
use std::path::Path;

type Count = (String, Option<usize>, usize);

pub(super) struct Window<'a> {
    keys: Sort<'a, (String, String)>,
    counts: Sort<'a, Count>,
    pending: Map<String, usize>,
    bytes: usize,
    limit: usize,
    end: usize,
    total: usize,
    values: Distribution<'a>,
    acc: Accumulator,
}

impl<'a> Window<'a> {
    pub(super) fn new(
        path: &'a Path,
        limit: usize,
        q: &Request,
        w: &Weights,
        offset: usize,
    ) -> Option<Box<Self>> {
        if q.distinct
            || q.explain
            || q.group.is_some()
            || w.ranking(q).is_some()
            || !matches!(q.order, Order::Recent | Order::Desc(_) | Order::Relevance)
            || (q.vector.is_some() && !q.text.trim().is_empty())
        {
            return None;
        }
        Some(Box::new(Self {
            keys: Sort::bounded(path, limit),
            counts: Sort::bounded(path, limit),
            pending: Map::new(),
            bytes: 0,
            limit,
            end: offset.saturating_add(q.limit),
            total: 0,
            values: Distribution::new(path, limit),
            acc: Accumulator::new(q),
        }))
    }

    fn flush(&mut self) -> Result<(), Error> {
        for (text, count) in std::mem::take(&mut self.pending) {
            let len = text.len();
            self.counts.push((text, None, count), len)?;
        }
        self.bytes = 0;
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        c: &Candidate<'_>,
        q: &Request,
        w: &Weights,
        top: &mut Sort<'_, Entry>,
    ) -> Result<(), Error> {
        let r = c.r;
        self.keys.push(
            (r.namespace.into(), r.id.into()),
            r.namespace.len() + r.id.len(),
        )?;
        if let Some(n) = self.pending.get_mut(r.text) {
            *n += 1;
        } else {
            self.pending.insert(r.text.into(), 1);
            self.bytes += r.text.len() + 96;
            if self.bytes >= self.limit {
                self.flush()?;
            }
        }
        self.total += 1;
        self.acc.add(r.attrs, q)?;
        if let Some(k) = &q.stats {
            self.values.add(r.measurements(k))?;
        }
        let mut entry = Entry::new(c, q, w);
        entry.order(q, w, 1, 0., false);
        top.push_top(entry, self.end, Entry::heap)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish(
        mut self,
        top: Sort<'_, Entry>,
        q: &Request,
        w: &Weights,
        generation: u64,
        offset: usize,
        plan: &Plan,
        cancel: &impl Fn() -> bool,
    ) -> Result<Results, Error> {
        self.flush()?;
        let mut previous = None;
        for (i, key) in self.keys.ordered()?.enumerate() {
            if i % 1024 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let key = key?;
            if previous.as_ref() == Some(&key) {
                return Err(Error::Invalid);
            }
            previous = Some(key);
        }
        let mut budget = 16 << 20;
        let mut hits = Vec::new();
        for (i, row) in top.ordered()?.take(self.end).enumerate() {
            if i % 256 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let entry = row?;
            if i >= offset {
                let text = &entry.record.text;
                self.counts
                    .push((text.clone(), Some(hits.len()), 0), text.len())?;
                hits.push(entry.candidate().hit(q, w, plan, &mut budget, None)?);
            }
        }
        let mut last = None;
        let mut unique = 0;
        let mut n = 0;
        for (i, row) in self.counts.ordered()?.enumerate() {
            if i % 1024 == 0 && cancel() {
                return Err(Error::Cancelled);
            }
            let (text, pos, count) = row?;
            if last.as_ref() != Some(&text) {
                unique += 1;
                n = 0;
                last = Some(text);
            }
            n += count;
            if let Some(index) = pos {
                hits.get_mut(index).ok_or(Error::Invalid)?.frequency = n;
            }
        }
        let (facets, aggregate) = self.acc.finish_until(cancel)?;
        let summary = self.values.finish(q.width, cancel)?;
        Ok(Results {
            facets,
            aggregate,
            generations: Vec::new(),
            generation,
            total: self.total,
            unique,
            hits,
            summary,
            groups: Map::new(),
        })
    }
}
