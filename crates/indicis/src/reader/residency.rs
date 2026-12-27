//! A cache belongs to exactly one immutable, authorised publication.
use super::{Analyser, Card, Error, Map, Postings, Publication, Reader};
use crate::{MemoryBudget, memory::Charge as PoolCharge};
use serde::Serialize;
mod flights;
use flights::{Flight, Waiters};
use std::{
    any::{Any, TypeId},
    io::{self, Read},
    sync::{Arc, Mutex},
};

/// Current retention policy. Full snapshots still support explicit trimming.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StaticResidency {
    /// No decoded objects retained.
    #[default]
    Lazy,
    /// Objects admitted on demand, up to the cache limit.
    Budgeted,
    /// All query objects preloaded within the limit.
    Full,
}

/// Cumulative object cache counters. Charges estimate retained payloads, excluding
/// the manifest, allocator overhead and transient query/decoder allocations.
#[derive(Clone, Copy, Default, Serialize)]
pub struct StaticCacheStats {
    /// Effective retention mode, including any downgrade on trim.
    pub mode: StaticResidency,
    /// Charges currently held by live references outside the cache.
    pub pinned: u64,
    /// Decoded bytes of successfully loaded objects, excluding cache hits.
    pub decoded: u64,
    /// Loads served by another concurrent query for this snapshot.
    pub coalesced: u64,
    /// Number of outstanding object loads that another query can join.
    pub loading: usize,
    /// Pending subscriptions to outstanding loads.
    pub waiting: usize,
    /// Total shared charges including other snapshots and resident indexes.
    pub pool_used: usize,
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

/// Per-snapshot cap and optional shared allowance for static object retention.
#[derive(Default, Clone)]
pub struct StaticCacheOptions {
    /// Local cap on retained charges. Zero disables retention.
    pub limit: u64,
    /// Attempt to preload the collection if it fits.
    pub automatic: bool,
    /// Additional host-wide limit. Only charges are shared across snapshots.
    pub shared: Option<Arc<MemoryBudget>>,
}

/// A compiled static manifest with a byte-budgeted object cache.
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
        Self::open_with(
            get,
            name,
            StaticCacheOptions {
                limit,
                ..Default::default()
            },
        )
    }

    /// Prefill the cache when the collection may fit. Zero keeps only the manifest.
    /// If preloading exceeds the budget, keep the admitted prefix for on-demand use.
    /// # Errors
    /// Returns manifest errors and errors encountered reading prefetched objects.
    pub fn open_auto<F, R>(get: F, name: &str, limit: u64) -> Result<Self, Error>
    where
        F: Fn(&str) -> io::Result<R>,
        R: Read,
    {
        Self::open_with(
            get,
            name,
            StaticCacheOptions {
                limit,
                automatic: true,
                shared: None,
            },
        )
    }

    /// Apply both local and shared limits. Each open isolates its data and concurrent loads.
    /// # Errors
    /// Returns manifest errors and errors reading prefetched objects.
    pub fn open_with<F, R>(get: F, name: &str, options: StaticCacheOptions) -> Result<Self, Error>
    where
        F: Fn(&str) -> io::Result<R>,
        R: Read,
    {
        let manifest = Reader::open_manifest(&get, name)?;
        let mut objects = Objects::new(options.limit);
        objects.pool = options.shared;
        let limit = objects.capacity();
        let snapshot = Self {
            publication: manifest.publication,
            analyser: manifest.analyser,
            cache: Arc::new(Mutex::new(objects)),
        };
        if !options.automatic || snapshot.publication.pages.is_some() {
            return Ok(snapshot);
        }
        let reader = snapshot.reader(get);
        // Skip speculative I/O when even one card charge per document is unlikely to fit.
        if limit == 0 || u64::from(reader.document_count()) * OVERHEAD > limit {
            return Ok(snapshot);
        }
        snapshot
            .cache
            .lock()
            .map_err(|_| Error::Unavailable)?
            .warming = true;
        let result = reader.prefill();
        let mut cache = snapshot.cache.lock().map_err(|_| Error::Unavailable)?;
        cache.warming = false;
        match result {
            Ok(()) => cache.stats.mode = StaticResidency::Full,
            Err(Error::Limit) => (),
            Err(err) => return Err(err),
        }
        drop(cache);
        Ok(snapshot)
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
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stats = cache.stats;
        stats.loading = cache.flights.len();
        stats.waiting = cache.flights.values().map(Waiters::len).sum();
        stats.pool_used = cache.pool.as_ref().map_or(0, |pool| pool.used());
        stats.pinned = cache
            .entries
            .values()
            .filter(|entry| Arc::strong_count(&entry.data) > 1)
            .map(|entry| entry.charge)
            .sum();
        stats
    }

    /// Evict idle objects. Active queries retain their referenced objects.
    pub fn trim(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = cache.stats.entries;
        cache.make_room(0, true);
        if cache.stats.entries < before {
            cache.stats.mode = StaticResidency::Budgeted;
        }
    }
}

impl<F, R> Reader<F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    fn prefill(&self) -> Result<(), Error> {
        let mut budget = 256 << 20;
        let mut lengths = Map::new();
        for (slot, index) in self.publication.indexes.iter().enumerate() {
            self.lengths(slot, &mut lengths, &mut budget)?;
            for shard in &index.shards {
                self.load::<Postings>(&shard.file, &mut budget)?;
            }
            for shard in &index.trigrams {
                self.load::<super::Trigrams>(&shard.file, &mut budget)?;
            }
        }
        let paths = self.fragments(&mut budget)?;
        let cards = self.publication.indexes[0]
            .docs
            .values()
            .map(|doc| &doc.frag)
            .chain(paths.iter().flat_map(|v| v.iter()));
        for path in cards {
            self.cached_card(path, &mut budget)?;
        }
        Ok(())
    }

    pub(super) fn cached_card(&self, path: &str, budget: &mut u64) -> Result<Arc<Card>, Error> {
        Objects::load(
            self.retained.as_ref().ok_or(Error::Invalid)?,
            path,
            budget,
            |remaining| super::parse((self.get)(path).map_err(|_| Error::Unavailable)?, remaining),
        )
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
    _reservation: Option<PoolCharge>,
    data: Arc<dyn Any + Send + Sync>,
    stamp: u64,
    charge: u64,
    decoded: u64,
}

const OVERHEAD: u64 = 192;

pub(super) struct Objects {
    pool: Option<Arc<MemoryBudget>>,
    flights: Map<Key, Waiters>,
    warming: bool,
    stats: StaticCacheStats,
    entries: Map<Key, Entry>,
    order: Map<u64, Key>,
    clock: u64,
}

impl Objects {
    pub(super) fn query(&self) -> Result<Option<crate::memory::QueryCharge>, Error> {
        self.pool.as_ref().map_or(Ok(None), MemoryBudget::query)
    }

    fn new(limit: u64) -> Self {
        Self {
            pool: None,
            flights: Map::new(),
            warming: false,
            stats: StaticCacheStats {
                mode: if limit == 0 {
                    StaticResidency::Lazy
                } else {
                    StaticResidency::Budgeted
                },
                limit,
                ..Default::default()
            },
            entries: Map::new(),
            order: Map::new(),
            clock: 0,
        }
    }

    fn capacity(&self) -> u64 {
        self.pool.as_ref().map_or(self.stats.limit, |pool| {
            self.stats
                .limit
                .min(self.stats.used.saturating_add(pool.available() as u64))
        })
    }

    fn make_room(&mut self, target: u64, trim: bool) {
        const MAX_PINNED: usize = 64;
        if self.stats.used <= target {
            return;
        }
        // Bound fruitless work under the shared lock. Admission is optional,
        // whereas an explicit trim must visit every idle entry.
        let mut pinned = 0;
        let mut remaining = self.stats.used;
        let mut victims = Vec::new();
        for (&stamp, key) in &self.order {
            let entry = &self.entries[key];
            if Arc::strong_count(&entry.data) > 1 {
                pinned += 1;
                if !trim && pinned >= MAX_PINNED {
                    return;
                }
                continue;
            }
            victims.push(stamp);
            remaining -= entry.charge;
            if remaining <= target {
                break;
            }
        }
        // Do not evict useful objects for an admission that will fail.
        if !trim && remaining > target {
            return;
        }
        for stamp in victims {
            if let Some(key) = self.order.remove(&stamp) {
                self.entries.remove(&key);
                self.stats.evictions += 1;
                self.stats.entries -= 1;
            }
        }
        self.stats.used = remaining;
    }

    pub(super) fn load<T: Payload>(
        cache: &Mutex<Self>,
        path: &str,
        budget: &mut u64,
        read: impl FnOnce(&mut u64) -> Result<T, Error>,
    ) -> Result<Arc<T>, Error> {
        let key = (TypeId::of::<T>(), Arc::<str>::from(path));
        let flight = loop {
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
            if let Some(waiters) = state.flights.get_mut(&key).filter(|_| !Flight::nested()) {
                let rx = waiters.subscribe();
                drop(guard);
                let Ok((data, decoded)) = rx.recv() else {
                    // A failed call may have a different remaining budget or host error.
                    // Retry independently rather than sharing its failure.
                    continue;
                };
                *budget = budget.checked_sub(decoded).ok_or(Error::Limit)?;
                cache
                    .lock()
                    .map_err(|_| Error::Unavailable)?
                    .stats
                    .coalesced += 1;
                return data.downcast().map_err(|_| Error::Invalid);
            }
            state.stats.misses += 1;
            break Flight::begin(cache, state, &key);
        };
        // Never hold a lock across a host callback or a wait.
        let before = *budget;
        let data = Arc::new(read(budget)?);
        let decoded = before - *budget;
        let charge =
            decoded.max((data.bytes() + size_of::<T>()) as u64) + path.len() as u64 + OVERHEAD;
        let mut state = cache.lock().map_err(|_| Error::Unavailable)?;
        let result = state.admit(key, &data, decoded, charge);
        drop(state);
        let result = result?;
        flight.complete(&result, decoded);
        Ok(result)
    }

    fn admit<T: Payload>(
        &mut self,
        key: Key,
        data: &Arc<T>,
        decoded: u64,
        charge: u64,
    ) -> Result<Arc<T>, Error> {
        let state = self;
        state.stats.decoded = state.stats.decoded.saturating_add(decoded);
        // During automatic open, stop at the first object that cannot fit.
        // Evicting earlier entries would turn a failed preload into a full scan.
        if state.warming && charge > state.capacity() - state.stats.used {
            state.stats.bypasses += 1;
            return Err(Error::Limit);
        }
        if let Some(entry) = state.entries.get(&key) {
            return entry.data.clone().downcast().map_err(|_| Error::Invalid);
        }
        if let Some(target) = state.capacity().checked_sub(charge) {
            state.make_room(target, false);
            if state.stats.used <= target {
                let reservation = if let Some(pool) = &state.pool {
                    let Some(ticket) =
                        pool.claim(usize::try_from(charge).map_err(|_| Error::Limit)?)
                    else {
                        if state.warming {
                            return Err(Error::Limit);
                        }
                        state.stats.bypasses += 1;
                        return Ok(data.clone());
                    };
                    Some(ticket)
                } else {
                    None
                };
                state.clock += 1;
                let stamp = state.clock;
                state.order.insert(stamp, key.clone());
                state.entries.insert(
                    key,
                    Entry {
                        _reservation: reservation,
                        data: data.clone(),
                        stamp,
                        charge,
                        decoded,
                    },
                );
                state.stats.used += charge;
                state.stats.entries += 1;
                return Ok(data.clone());
            }
        }
        state.stats.bypasses += 1;
        if state.warming {
            return Err(Error::Limit);
        }
        Ok(data.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn load(cache: &Mutex<Objects>, path: &str) -> Result<Arc<Vec<u32>>, Error> {
        Objects::load(cache, path, &mut 1024, |_| Ok(vec![1]))
    }

    #[test]
    fn nested_load_and_unwind() -> Result<(), Error> {
        let cache = Mutex::new(Objects::new(0));
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Objects::load(&cache, "x", &mut 10, |_| -> Result<Vec<u32>, Error> {
                panic!("loader")
            })
        }));
        assert!(failed.is_err());
        assert!(cache.lock().expect("cache mutex").flights.is_empty());
        let result = Objects::load(&cache, "x", &mut 10, |_| {
            Ok(load(&cache, "x")?.as_ref().clone())
        })?;
        assert_eq!(*result, vec![1]);
        Ok(())
    }

    #[test]
    fn joining_query_has_its_own_limit() {
        let cache = Mutex::new(Objects::new(0));
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let cache = &cache;
            let leader = scope.spawn(move || {
                Objects::load(cache, "x", &mut 10, |budget| {
                    tx.send(()).expect("notify follower");
                    let start = std::time::Instant::now();
                    while !cache
                        .lock()
                        .expect("cache mutex")
                        .flights
                        .values()
                        .any(|w| w.len() == 1)
                    {
                        assert!(start.elapsed().as_secs() < 10);
                        std::thread::yield_now();
                    }
                    *budget -= 2;
                    Ok(vec![1_u32])
                })
            });
            rx.recv().expect("leader started");
            let result = Objects::load(cache, "x", &mut 1, |_| -> Result<Vec<u32>, Error> {
                panic!("duplicate")
            });
            assert!(matches!(result, Err(Error::Limit)));
            assert!(leader.join().expect("leader exited").is_ok());
        });
    }

    #[test]
    fn pinned_admission_and_trim() -> Result<(), Error> {
        let mut cache = Mutex::new(Objects::new(u64::MAX));
        drop(load(&cache, "old")?);
        let pins = (0..64)
            .map(|i| load(&cache, &format!("{i:03}")))
            .collect::<Result<Vec<_>, _>>()?;
        drop(load(&cache, "new")?);
        let stats = &mut cache.get_mut().expect("exclusive access").stats;
        stats.limit = stats.used;
        drop(load(&cache, "larger")?);
        let objects = cache.get_mut().expect("exclusive access");
        assert_eq!(objects.stats.bypasses, 1);
        assert_eq!(objects.stats.evictions, 0);
        objects.make_room(0, true);
        assert_eq!(objects.stats.entries, pins.len());
        assert_eq!(objects.stats.evictions, 2);
        drop(pins);
        objects.make_room(0, true);
        assert_eq!(objects.stats.used, 0);
        Ok(())
    }

    #[test]
    #[ignore = "contention benchmark, run with --release --ignored --nocapture"]
    fn pinned_contention() -> Result<(), Error> {
        let mut cache = Mutex::new(Objects::new(u64::MAX));
        let pins = (0..1024)
            .map(|i| load(&cache, &format!("{i:04}")))
            .collect::<Result<Vec<_>, _>>()?;
        let stats = &mut cache.get_mut().expect("exclusive access").stats;
        stats.limit = stats.used;
        let start = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..500 {
                        load(&cache, "miss").expect("bypass");
                    }
                });
            }
        });
        println!(
            "2000 misses, four workers, 1024 pinned entries in {:?}",
            start.elapsed()
        );
        let stats = cache.into_inner().expect("workers joined").stats;
        assert_eq!(stats.bypasses + stats.coalesced, 2000);
        assert_eq!(stats.entries, pins.len());
        Ok(())
    }
}
