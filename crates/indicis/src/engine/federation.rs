//! Global scoring over independent, already authorised in-memory indexes.
use super::{Candidate, Error, Index, Map, Request, Results, Set, finish};

/// An in-process continuation. It borrows the original query and immutable
/// views, never serialising query data, access predicates or score boundaries.
pub struct Cursor<'a, F> {
    views: Vec<&'a Index>,
    query: &'a Request,
    allow: F,
    access_revision: Option<u64>,
    offset: usize,
    done: bool,
}

impl<F: Fn(&str, &str) -> bool> Cursor<'_, F> {
    /// Fetch a page. Change the access revision whenever authorisation changes.
    /// # Errors
    /// Returns expired if the access revision or any source generation changed.
    pub fn next_page(&mut self, access_revision: u64) -> Result<Option<Results>, Error> {
        if Some(access_revision) != self.access_revision
            || self.views.iter().any(|db| !db.current(db.generation))
        {
            self.access_revision = None;
            return Err(Error::Expired);
        }
        if self.done {
            return Ok(None);
        }
        let page = Index::ranked(&self.views, self.query, &self.allow, || false, self.offset)
            .map_err(|e| {
                if e == Error::Cancelled {
                    Error::Expired
                } else {
                    e
                }
            })?;
        self.offset = self.offset.saturating_add(page.hits.len());
        self.done = page.hits.is_empty()
            || self.offset
                >= if self.query.distinct {
                    page.unique
                } else {
                    page.total
                };
        Ok(Some(page))
    }
}

impl Index {
    /// Start a ranked cursor on one or more independent snapshots.
    /// # Errors
    /// Rejects incompatible, empty, unavailable or stale collections.
    pub fn cursor<'a, F: Fn(&str, &str) -> bool>(
        views: Vec<&'a Self>,
        query: &'a Request,
        allow: F,
        access_revision: u64,
    ) -> Result<Cursor<'a, F>, Error> {
        Self::compatible(&views, query)?;
        query.plan_for(&views[0].weights)?;
        Ok(Cursor {
            views,
            query,
            allow,
            access_revision: Some(access_revision),
            offset: query.offset,
            done: false,
        })
    }

    /// Score all eligible records across disjoint namespaces in one ranking pass.
    /// # Errors
    /// Rejects missing required revisions, overlapping namespaces, incompatible
    /// client settings and stale inputs. No partial results are returned.
    pub fn search_many(
        views: &[&Self],
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Result<Results, Error> {
        Self::ranked(views, q, allow, || false, q.offset)
    }

    /// Cancellable global search over independent snapshots.
    /// # Errors
    /// Same as `search_many`, including cancellation before returning.
    pub fn search_many_until(
        views: &[&Self],
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        Self::ranked(views, q, allow, cancel, q.offset)
    }

    fn compatible<'a>(views: &[&'a Self], q: &Request) -> Result<Map<&'a String, &'a Self>, Error> {
        let first = views.first().ok_or(Error::Invalid)?;

        let mut owners = Map::new();
        let mut sources = Set::new();
        for db in views {
            if !db.current(db.generation) {
                return Err(Error::Cancelled);
            }
            if db.weights != first.weights || !sources.insert(std::sync::Arc::as_ptr(&db.epoch)) {
                return Err(Error::Invalid);
            }
            for ns in db.data.keys() {
                if owners.insert(ns, *db).is_some() {
                    return Err(Error::Invalid);
                }
            }
        }
        for (ns, min) in &q.minimum_revisions {
            if q.namespaces.as_ref().is_some_and(|set| !set.contains(ns))
                || owners
                    .get(ns)
                    .and_then(|db| db.revisions.get(ns))
                    .is_none_or(|rev| rev < min)
            {
                return Err(Error::Unavailable);
            }
        }
        Ok(owners)
    }

    pub(super) fn ranked(
        views: &[&Self],
        q: &Request,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
        offset: usize,
    ) -> Result<Results, Error> {
        let owners = Self::compatible(views, q)?;
        let w = &views[0].weights;
        let plan = q.plan_for(w)?;
        let mut rows = Vec::new();
        let scratch = std::env::temp_dir();
        let mut runs = (views.len() >= 256)
            .then(|| super::runs::Ranking::new(&scratch, 8 << 20, q, w, offset));
        // Match a unified index's accumulation order even for floating-point
        // frecency sums. Caller partition order must not affect ties.
        for (ns, db) in owners {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let data = db.data.get(ns).ok_or(Error::Unavailable)?;
            if q.namespaces.as_ref().is_some_and(|s| !s.contains(ns)) {
                continue;
            }
            for (id, r) in data {
                if cancel() || !db.current(db.generation) {
                    return Err(Error::Cancelled);
                }
                if allow(ns, id) {
                    Candidate::append(&mut rows, r, q, w, &plan)?;
                    if let Some(sort) = &mut runs
                        && let Some(row) = rows.pop()
                    {
                        sort.push(&row, q, w)?;
                    }
                }
            }
        }
        let mut result = if let Some(sort) = runs {
            sort.finish(q, w, views[0].generation, offset, &plan, &cancel)?
        } else {
            finish(rows, q, w, views[0].generation, offset, &plan)?
        };
        if views.len() > 1 {
            result.generations = views.iter().map(|db| db.generation).collect();
        }
        if cancel() || views.iter().any(|db| !db.current(db.generation)) {
            return Err(Error::Cancelled);
        }
        Ok(result)
    }
}

impl<'a> Candidate<'a> {
    pub(super) fn append(
        rows: &mut Vec<Self>,
        r: &'a super::Record,
        q: &Request,
        w: &super::Weights,
        plan: &super::query::Plan,
    ) -> Result<(), Error> {
        Self::append_row(rows, r.into(), q, w, plan)
    }

    pub(super) fn append_row(
        rows: &mut Vec<Self>,
        r: super::Row<'a>,
        q: &Request,
        w: &super::Weights,
        plan: &super::query::Plan,
    ) -> Result<(), Error> {
        if !q.filter.accepts_row(r) {
            return Ok(());
        }
        let evidence = plan.evaluate(q, r, w, false);
        let similarity = q
            .vector
            .as_ref()
            .map(|v| v.score(r.attrs))
            .transpose()?
            .flatten();
        if evidence.is_some() || similarity.is_some() {
            rows.push(Self {
                r,
                ranks: [0; 2],
                lexical: evidence.as_ref().map(|e| e.score),
                proximity: evidence.map_or(0., |e| e.proximity),
                similarity,
                score: 0.,
                frequency: 0,
            });
        }
        Ok(())
    }
}
