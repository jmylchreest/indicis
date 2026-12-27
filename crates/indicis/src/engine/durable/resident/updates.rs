//! Copy-on-write edits for pre-authorised, host-owned collections.
use super::{Arc, Chunk, Error, Resident};
use crate::Changes;
use std::collections::HashSet;
const SIZE: usize = super::super::binary::ROWS;

impl Resident {
    /// Build a replacement for a standalone view, returning its reused chunk count.
    /// Last upsert wins and deletes take precedence. The caller must serialise
    /// publication and track the authoritative source revision separately.
    /// # Errors
    /// Rejects leased views, invalid edits, cancellation or resource exhaustion.
    pub fn edited_until(
        &self,
        changes: Changes,
        cancel: impl Fn() -> bool,
    ) -> Result<(Self, usize), Error> {
        if self.lease.is_some() {
            return Err(Error::Invalid);
        }
        let mut keys = HashSet::new();
        for k in changes.delete {
            if k.namespace.is_empty()
                || k.id.is_empty()
                || k.namespace.len() > 256
                || k.id.len() > 1024
            {
                return Err(Error::Invalid);
            }
            keys.insert((k.namespace, k.id));
        }
        let mut rows = Vec::new();
        for r in changes.records.into_iter().rev() {
            self.weights.check_record(&r)?;
            if keys.insert((r.namespace.clone(), r.id.clone())) {
                rows.push(r);
            }
        }
        let touched: HashSet<_> = keys
            .iter()
            .map(|(ns, id)| (ns.as_str(), id.as_str()))
            .collect();
        let mut chunks = Vec::new();
        for part in self.parts.iter() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let c = &part.chunk;
            let keep = |i: usize| {
                let r = c.row(i);
                !touched.contains(&(r.namespace, r.id))
            };
            // Repack partial chunks so a stream of inserts cannot create one chunk per row.
            if c.rows.len() == SIZE && (0..SIZE).all(keep) {
                chunks.push(Arc::clone(c));
            } else {
                rows.extend((0..c.rows.len()).filter(|&i| keep(i)).map(|i| c.record(i)));
            }
        }
        let reused = chunks.len();
        let mut rows = rows.into_iter();
        while rows.len() > 0 {
            if cancel() {
                return Err(Error::Cancelled);
            }
            chunks.push(Arc::new(Chunk::new(
                rows.by_ref().take(SIZE).collect(),
                None,
                0,
            )?));
        }
        let mut next = Self::assemble::<false>(
            &chunks,
            self.weights.clone(),
            self.generation.checked_add(1).ok_or(Error::Limit)?,
            false,
        )?;
        next.rebuild(self, &cancel)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok((next, reused))
    }
}
