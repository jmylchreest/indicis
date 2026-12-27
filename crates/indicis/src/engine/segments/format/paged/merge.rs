//! Release partition handles immediately. Only generation pins and the
//! winners (or sorted scratch runs for deep pages) survive each input.
use super::{
    Collector, Error, Key, Position, Request, Segments, Selected, Winners, jump, validate,
};
use crate::external::Sort;
use std::{
    cmp::Reverse,
    io::{Read, Seek},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use zeroize::Zeroizing;

pub(super) struct Deep<'a> {
    groups: Sort<'a, (String, Position)>,
    ranked: Sort<'a, Position>,
}
impl<'a> Deep<'a> {
    pub(super) const fn new(dir: &'a Path) -> Self {
        Self {
            groups: Sort::new(dir),
            ranked: Sort::new(dir),
        }
    }
    pub(super) fn finish(
        mut self,
        q: &Request,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<Key>, Error> {
        let mut previous = None;
        for group in self.groups.ordered()? {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (text, pos) = group?;
            let text = Zeroizing::new(text);
            if previous.as_ref() != Some(&text) {
                let bytes = pos.1.len() + pos.2.len();
                self.ranked.push(pos, bytes)?;
                previous = Some(text);
            }
        }
        let mut out = Vec::new();
        for (i, row) in self
            .ranked
            .ordered()?
            .take(q.offset.saturating_add(q.limit))
            .enumerate()
        {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let (_, namespace, id) = row?;
            if i >= q.offset {
                out.push(Key { namespace, id });
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(out)
    }
}
impl Collector for Deep<'_> {
    fn unordered(&self) -> bool {
        true
    }
    fn push(&mut self, q: &Request, item: &Selected<'_>) -> Result<bool, Error> {
        let pos = (Reverse(item.time), item.ns.to_owned(), item.id.to_owned());
        let bytes = item.ns.len() + item.id.len();
        if q.distinct {
            self.groups
                .push((item.text.into(), pos), bytes + item.text.len())?;
        } else {
            self.ranked.push(pos, bytes)?;
        }
        Ok(false)
    }
}

/// Incremental merge over disjoint key partitions. Deep pages may write
/// plaintext anonymous files under the supplied private scratch directory.
pub struct RecentMerge<'a> {
    query: &'a Request,
    pins: Vec<(Arc<AtomicU64>, u64)>,
    winners: Winners,
    deep: Option<Deep<'a>>,
    failed: bool,
}
impl<'a> RecentMerge<'a> {
    /// Begin an ordered merge.
    /// # Errors
    /// Rejects unsupported recent queries.
    pub fn new(query: &'a Request, dir: &'a Path) -> Result<Self, Error> {
        validate(query)?;
        Ok(Self {
            query,
            pins: Vec::new(),
            winners: Winners::default(),
            deep: (query.offset.saturating_add(query.limit) > 10000).then(|| Deep::new(dir)),
            failed: false,
        })
    }
    /// Scan one authorised partition including its overlays.
    /// # Errors
    /// A failed read, cancellation or stale view invalidates the whole merge.
    pub fn add(
        &mut self,
        view: &Segments,
        input: impl Read + Seek,
        allow: impl Fn(&str, &str) -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Cancelled);
        }
        self.failed = true;
        self.pins.push((view.epoch.clone(), view.generation));
        if let Some(deep) = &mut self.deep {
            view.scan_pages(input, self.query, allow, cancel, jump, deep)?;
        } else {
            view.scan_pages(input, self.query, allow, cancel, jump, &mut self.winners)?;
        }
        self.failed = false;
        Ok(())
    }
    /// Return the global page after rechecking every generation.
    /// # Errors
    /// Fails on scratch errors, failed inputs, invalidation or cancellation.
    pub fn finish(mut self, cancel: impl Fn() -> bool) -> Result<Vec<Key>, Error> {
        if self.failed || cancel() {
            return Err(Error::Cancelled);
        }
        let out = if let Some(deep) = self.deep {
            deep.finish(self.query, &cancel)?
        } else {
            std::mem::take(&mut self.winners.rows)
                .into_keys()
                .skip(self.query.offset)
                .map(|(_, namespace, id)| Key { namespace, id })
                .collect()
        };
        if cancel()
            || self
                .pins
                .iter()
                .any(|(epoch, generation)| epoch.load(Ordering::Acquire) != *generation)
        {
            return Err(Error::Cancelled);
        }
        Ok(out)
    }
}
