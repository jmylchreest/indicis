//! A cache belongs to exactly one immutable, authorised publication.
use super::{Analyser, Card, Error, Map, Postings, Publication, Reader};
use serde::Serialize;
use std::{
    any::{Any, TypeId},
    io::{self, Read},
    sync::{Arc, Mutex},
};

/// Cumulative object cache counters. Charges estimate retained payloads, excluding
/// the manifest, allocator overhead and transient query/decoder allocations.
#[derive(Clone, Copy, Default, Serialize)]
pub struct StaticCacheStats {
    /// Configured retention limit in charged bytes.
    pub limit: u64,
    /// Bytes currently retained.
    pub used: u64,
    /// Number of decoded objects retained.
    pub entries: usize,
    /// Cache lookups satisfied without opening an object.
    pub hits: u64,
    /// Lookups requiring the backing store, including failed attempts.
    pub misses: u64,
    /// Objects removed to make room for another object.
    pub evictions: u64,
    /// Loads too large to retain or blocked by active queries.
    pub bypasses: u64,
}

/// A compiled static manifest with an initially empty, byte-budgeted object cache.
///
/// Keep the backing files immutable and available until all readers have finished.
/// Open a separate snapshot for every publication or change in access rights.
pub struct StaticSnapshot {
    publication: Arc<Publication>,
    analyser: Analyser,
    cache: Arc<Mutex<Objects>>,
}

impl StaticSnapshot {
    /// Open a manifest from a trusted, confined source. Zero disables retention.
    /// # Errors
    /// Returns the same manifest errors as [`Reader::open_manifest`].
    pub fn open<F, R>(get: F, name: &str, limit: u64) -> Result<Self, Error>
    where
        F: Fn(&str) -> io::Result<R>,
        R: Read,
    {
        let reader = Reader::open_manifest(get, name)?;
        Ok(Self {
            publication: reader.publication,
            analyser: reader.analyser,
            cache: Arc::new(Mutex::new(Objects::new(limit))),
        })
    }

    /// Bind the same immutable source for one or more queries. The snapshot
    /// retains no host callback, so bindings can supply a call-scoped loader.
    pub fn reader<F, R>(&self, get: F) -> Reader<F>
    where
        F: Fn(&str) -> io::Result<R>,
        R: Read,
    {
        Reader {
            get,
            publication: self.publication.clone(),
            analyser: self.analyser,
            eager: None,
            retained: Some(self.cache.clone()),
        }
    }

    /// Inspect charges without touching the backing store.
    #[must_use]
    pub fn stats(&self) -> StaticCacheStats {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats
    }

    /// Evict idle objects. Active queries retain their referenced objects.
    pub fn trim(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.make_room(0);
    }
}

pub(super) trait Payload: Any + Send + Sync {
    fn bytes(&self) -> usize;
}

fn strings(rows: &[String]) -> usize {
    size_of_val(rows) + rows.iter().map(String::capacity).sum::<usize>()
}
impl Payload for Vec<u32> {
    fn bytes(&self) -> usize {
        self.capacity() * size_of::<u32>()
    }
}
impl Payload for Vec<String> {
    fn bytes(&self) -> usize {
        strings(self)
    }
}
impl Payload for Postings {
    fn bytes(&self) -> usize {
        self.iter()
            .map(|(term, rows)| {
                term.capacity()
                    + 64
                    + rows.capacity() * size_of::<(String, u32)>()
                    + rows.iter().map(|(id, _)| id.capacity()).sum::<usize>()
            })
            .sum()
    }
}
impl Payload for Map<String, Vec<String>> {
    fn bytes(&self) -> usize {
        self.iter()
            .map(|(gram, terms)| gram.capacity() + 64 + strings(terms))
            .sum()
    }
}
impl Payload for Card {
    fn bytes(&self) -> usize {
        self.title.capacity()
            + self.url.capacity()
            + self.excerpt.capacity()
            + self.text.as_ref().map_or(0, String::capacity)
            + self
                .meta
                .iter()
                .map(|(k, v)| 64 + k.capacity() + v.capacity())
                .sum::<usize>()
    }
}

// Include the decoder type because external data can reuse a path in different roles.
type Key = (TypeId, Arc<str>);
struct Entry {
    data: Arc<dyn Any + Send + Sync>,
    stamp: u64,
    charge: u64,
    decoded: u64,
}

pub(super) struct Objects {
    stats: StaticCacheStats,
    entries: Map<Key, Entry>,
    order: Map<u64, Key>,
    clock: u64,
}

impl Objects {
    fn new(limit: u64) -> Self {
        Self {
            stats: StaticCacheStats {
                limit,
                ..Default::default()
            },
            entries: Map::new(),
            order: Map::new(),
            clock: 0,
        }
    }

    fn make_room(&mut self, target: u64) {
        let mut pinned = Vec::new();
        while self.stats.used > target {
            let Some((stamp, key)) = self.order.pop_first() else {
                break;
            };
            if Arc::strong_count(&self.entries[&key].data) > 1 {
                pinned.push((stamp, key));
            } else if let Some(entry) = self.entries.remove(&key) {
                self.stats.used -= entry.charge;
                self.stats.evictions += 1;
                self.stats.entries -= 1;
            }
        }
        self.order.extend(pinned);
    }

    pub(super) fn load<T: Payload>(
        cache: &Mutex<Self>,
        path: &str,
        budget: &mut u64,
        read: impl FnOnce(&mut u64) -> Result<T, Error>,
    ) -> Result<Arc<T>, Error> {
        let key = (TypeId::of::<T>(), Arc::<str>::from(path));
        {
            let mut guard = cache.lock().map_err(|_| Error::Unavailable)?;
            let state = &mut *guard;
            if let Some(entry) = state.entries.get_mut(&key) {
                // Hits consume the same logical query budget as misses.
                *budget = budget.checked_sub(entry.decoded).ok_or(Error::Limit)?;
                state.stats.hits += 1;
                state.clock += 1;
                state.order.remove(&entry.stamp);
                entry.stamp = state.clock;
                state.order.insert(entry.stamp, key);
                return entry.data.clone().downcast().map_err(|_| Error::Invalid);
            }
            state.stats.misses += 1;
            drop(guard);
        }
        // Never hold a lock across a host callback. A competing miss may win admission.
        let before = *budget;
        let data = Arc::new(read(budget)?);
        let decoded = before - *budget;
        let charge = decoded.max((data.bytes() + size_of::<T>()) as u64) + path.len() as u64 + 192;
        let mut state = cache.lock().map_err(|_| Error::Unavailable)?;
        if let Some(entry) = state.entries.get(&key) {
            return entry.data.clone().downcast().map_err(|_| Error::Invalid);
        }
        if let Some(target) = state.stats.limit.checked_sub(charge) {
            state.make_room(target);
            if state.stats.used <= target {
                state.clock += 1;
                let stamp = state.clock;
                state.order.insert(stamp, key.clone());
                state.entries.insert(
                    key,
                    Entry {
                        data: data.clone(),
                        stamp,
                        charge,
                        decoded,
                    },
                );
                state.stats.used += charge;
                state.stats.entries += 1;
                return Ok(data);
            }
        }
        state.stats.bypasses += 1;
        drop(state);
        Ok(data)
    }
}
