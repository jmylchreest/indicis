//! Shared accounting for retained optional indexes.
use super::{Acceleration, Arc, Derived, Prepared, Resident};
pub use crate::memory::MemoryBudget;
use serde::Serialize;

// Reserve once per chunk. Error, cancellation and unwinding release the
// reservation. Successful chunks transfer ownership to their last reader.
pub(super) fn build(
    pool: Option<&Arc<MemoryBudget>>,
    left: usize,
    make: impl FnOnce(usize) -> Option<Derived>,
) -> Option<Arc<Derived>> {
    let Some(pool) = pool else {
        return make(left).map(Arc::new);
    };
    let mut charge = pool.reserve(left)?;
    let mut data = make(charge.bytes)?;
    charge.shrink(data.bytes);
    data.charge_guard = Some(charge);
    Some(Arc::new(data))
}

/// Estimates use retained payload capacities and index charges, excluding allocator overhead.
#[derive(Default, Serialize)]
pub struct ResidentMemory {
    /// Pooled values, row metadata, sparse payloads and resident bitmaps.
    pub base: usize,
    /// Portion of base bytes shared with another snapshot.
    pub shared_base: usize,
    /// Prepared token and offset charge.
    pub prepared: usize,
    /// Posting lists and derived chunk overhead.
    pub postings: usize,
    /// Portion of prepared and posting bytes shared with another snapshot.
    pub shared_derived: usize,
    /// All reservations in the attached pool, including other collections.
    pub pool_used: usize,
}

impl Resident {
    /// Attach to a host budget. Attaching a different pool drops indexes
    /// from the new snapshot. Existing snapshots keep their original charge.
    #[must_use]
    pub fn with_budget(&self, pool: Arc<MemoryBudget>) -> Self {
        let mut next = self.clone();
        if !self
            .acceleration
            .pool
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(p, &pool))
        {
            next.acceleration = Arc::new(Acceleration {
                pool: Some(pool),
                ..Acceleration::default()
            });
        }
        next
    }

    /// Inspect estimated retained bytes without exposing field values.
    #[must_use]
    pub fn memory(&self) -> ResidentMemory {
        let mut out = ResidentMemory::default();
        let acc = &self.acceleration;
        out.pool_used = acc.pool.as_ref().map_or(0, |p| p.used());
        for part in self.parts.iter() {
            let chunk = &part.chunk;
            let bytes = chunk.pool.capacity()
                + chunk.rows.capacity() * size_of::<super::super::Entry>()
                + chunk
                    .fragments
                    .lists
                    .iter()
                    .map(|(_, v)| v.capacity() * 8)
                    .sum::<usize>()
                + chunk.dense.as_ref().map_or(0, |d| d.values.capacity() * 16)
                + chunk.extra.values().map(sparse_bytes).sum::<usize>();
            let counts = part.first.capacity() * 8
                + part.freq.capacity() * size_of::<usize>()
                + part.sizes.capacity() * size_of::<(usize, usize)>();
            out.base += bytes + counts;
            if Arc::strong_count(&self.parts) > 1 {
                out.shared_base += bytes + counts;
            } else if Arc::strong_count(chunk) > 1 {
                out.shared_base += bytes;
            }
        }
        for data in acc.chunks.iter().flatten() {
            if Arc::strong_count(acc) > 1 || Arc::strong_count(data) > 1 {
                out.shared_derived += data.bytes;
            }
            out.prepared += data
                .prepared
                .iter()
                .map(|v| {
                    size_of::<Vec<Option<Prepared>>>()
                        + v.len() * size_of::<Option<Prepared>>()
                        + v.iter().flatten().map(Prepared::bytes).sum::<usize>()
                })
                .sum::<usize>();
        }
        out.postings = acc.bytes - out.prepared;
        out
    }
}
fn sparse_bytes(r: &crate::Record) -> usize {
    size_of::<crate::Record>()
        + r.fields
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity())
            .sum::<usize>()
        + r.tags
            .iter()
            .map(|(k, v)| k.capacity() + v.iter().map(String::capacity).sum::<usize>())
            .sum::<usize>()
        + r.vectors
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity() * 4)
            .sum::<usize>()
        + r.metrics
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity() * 8)
            .sum::<usize>()
        + r.numbers.keys().map(|k| k.capacity() + 8).sum::<usize>()
        + r.nulls.iter().map(String::capacity).sum::<usize>()
}
