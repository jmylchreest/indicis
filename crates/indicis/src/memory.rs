//! Byte charges shared by mutable and static readers.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Host-owned limit for optional data. No implicit eviction or worker thread.
pub struct MemoryBudget {
    limit: usize,
    used: AtomicUsize,
}
impl MemoryBudget {
    /// Initialise a fixed target in charged bytes.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
        }
    }
    /// Includes builds in progress and snapshots pinned by old readers.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
    pub(crate) fn available(&self) -> usize {
        self.limit - self.used()
    }

    pub(crate) fn claim(self: &Arc<Self>, bytes: usize) -> Option<Charge> {
        self.reserve(bytes).filter(|charge| charge.bytes == bytes)
    }

    pub(crate) fn reserve(self: &Arc<Self>, maximum: usize) -> Option<Charge> {
        let mut used = self.used();
        loop {
            let bytes = maximum.min(self.limit - used);
            if bytes == 0 {
                return None;
            }
            match self.used.compare_exchange_weak(
                used,
                used + bytes,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Charge {
                        pool: self.clone(),
                        bytes,
                    });
                }
                Err(current) => used = current,
            }
        }
    }
}

pub struct Charge {
    pool: Arc<MemoryBudget>,
    pub(crate) bytes: usize,
}
impl Charge {
    pub(crate) fn shrink(&mut self, bytes: usize) {
        self.pool
            .used
            .fetch_sub(self.bytes - bytes, Ordering::AcqRel);
        self.bytes = bytes;
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.shrink(0);
    }
}
