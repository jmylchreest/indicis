//! Byte charges shared by mutable and static readers.
use crate::Error;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard};

/// Byte ceilings for a shared pool. Zero disables the corresponding resource.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimits {
    /// Combined primary, static and derived retention including in-progress builds.
    pub retained: usize,
    /// Decoded static objects within the retained allowance.
    pub static_cache: usize,
    /// Optional resident acceleration within the retained allowance.
    pub derived: usize,
    /// Optional admission control for queries on attached static snapshots.
    pub queries: Option<StaticQueryLimits>,
}

/// Each static query reserves its two allowances until it returns or fails.
/// This limits logical input and output, excluding scoring buffers and host copies.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StaticQueryLimits {
    /// Combined concurrent reservations, separate from retained bytes.
    pub workspace: usize,
    /// Decoded object bytes per query including cache hits. At most 64 MiB.
    pub decoded: usize,
    /// Estimated result payload per query before transfer to the caller.
    pub results: usize,
}

/// Point-in-time byte charges shared by all collections in the pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ResourceUsage {
    /// Decoded primary pages retained by paged readers.
    pub primary: usize,
    /// Retained static objects.
    pub static_cache: usize,
    /// Resident acceleration and builds in progress.
    pub derived: usize,
    /// Decoded input reservations for active static queries.
    pub decoded: usize,
    /// Result reservations for active static queries.
    pub results: usize,
}

/// Host-owned limit for optional data. No implicit eviction or worker thread.
#[derive(Debug)]
pub struct MemoryBudget {
    limits: ResourceLimits,
    usage: Mutex<ResourceUsage>,
}
impl MemoryBudget {
    /// Initialise a fixed retention target without additional query limits.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self::with_limits(ResourceLimits {
            retained: limit,
            static_cache: limit,
            derived: limit,
            queries: None,
        })
    }
    /// Set immutable resource ceilings. A query that cannot fit returns `Error::Limit`.
    #[must_use]
    pub const fn with_limits(limits: ResourceLimits) -> Self {
        Self {
            limits,
            usage: Mutex::new(ResourceUsage {
                primary: 0,
                static_cache: 0,
                derived: 0,
                decoded: 0,
                results: 0,
            }),
        }
    }
    fn lock(&self) -> MutexGuard<'_, ResourceUsage> {
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Includes retained builds and snapshots pinned by old readers.
    #[must_use]
    pub fn used(&self) -> usize {
        let usage = self.lock();
        usage.static_cache + usage.derived + usage.primary
    }
    /// Read all categories under the same lock.
    #[must_use]
    pub fn usage(&self) -> ResourceUsage {
        *self.lock()
    }

    const fn free(&self, usage: &ResourceUsage) -> usize {
        self.limits.retained - usage.static_cache - usage.derived - usage.primary
    }
    fn static_free(&self, usage: &ResourceUsage) -> usize {
        self.free(usage)
            .min(self.limits.static_cache - usage.static_cache)
    }
    pub(crate) fn available(&self) -> usize {
        self.static_free(&self.lock())
    }
    pub(crate) fn primary_available(&self) -> usize {
        self.free(&self.lock())
    }
    pub(crate) fn claim_primary(self: &Arc<Self>, bytes: usize) -> Option<Charge> {
        let mut usage = self.lock();
        if bytes > self.free(&usage) {
            return None;
        }
        usage.primary += bytes;
        drop(usage);
        Some(Charge {
            pool: self.clone(),
            bytes,
            kind: Kind::Primary,
        })
    }
    pub(crate) fn claim(self: &Arc<Self>, bytes: usize) -> Option<Charge> {
        let mut usage = self.lock();
        if bytes > self.static_free(&usage) {
            return None;
        }
        usage.static_cache += bytes;
        drop(usage);
        Some(Charge {
            pool: self.clone(),
            bytes,
            kind: Kind::Static,
        })
    }
    pub(crate) fn reserve(self: &Arc<Self>, maximum: usize) -> Option<Charge> {
        let mut usage = self.lock();
        let bytes = maximum
            .min(self.free(&usage))
            .min(self.limits.derived - usage.derived);
        if bytes == 0 {
            return None;
        }
        usage.derived += bytes;
        drop(usage);
        Some(Charge {
            pool: self.clone(),
            bytes,
            kind: Kind::Derived,
        })
    }

    pub(crate) fn query(self: &Arc<Self>) -> Result<Option<QueryCharge>, Error> {
        let Some(mut limits) = self.limits.queries else {
            return Ok(None);
        };
        limits.decoded = limits.decoded.min(64 << 20);
        let mut usage = self.lock();
        let available = limits.workspace - usage.decoded - usage.results;
        if limits.decoded == 0
            || limits.results == 0
            || limits.decoded > available
            || limits.results > available - limits.decoded
        {
            return Err(Error::Limit);
        }
        usage.decoded += limits.decoded;
        usage.results += limits.results;
        drop(usage);
        Ok(Some(QueryCharge {
            pool: self.clone(),
            limits,
        }))
    }
}

pub struct QueryCharge {
    pool: Arc<MemoryBudget>,
    pub(crate) limits: StaticQueryLimits,
}
impl Drop for QueryCharge {
    fn drop(&mut self) {
        let mut usage = self.pool.lock();
        usage.decoded -= self.limits.decoded;
        usage.results -= self.limits.results;
    }
}

enum Kind {
    Primary,
    Static,
    Derived,
}
pub struct Charge {
    pool: Arc<MemoryBudget>,
    pub(crate) bytes: usize,
    kind: Kind,
}
impl Charge {
    pub(crate) fn shrink(&mut self, bytes: usize) {
        let mut usage = self.pool.lock();
        let counter = match self.kind {
            Kind::Primary => &mut usage.primary,
            Kind::Static => &mut usage.static_cache,
            Kind::Derived => &mut usage.derived,
        };
        *counter -= self.bytes - bytes;
        drop(usage);
        self.bytes = bytes;
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.shrink(0);
    }
}
