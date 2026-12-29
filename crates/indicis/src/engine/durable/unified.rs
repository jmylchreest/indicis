//! Policy-configured reader unifying paged and resident execution behind one surface.
use super::{
    Arc, Database, Engine, Error, MemoryBudget, Options, PageOptions, PageStats, PagedReader,
    Request, Resident, ResidentOptions, Results, Storage, paged_root,
};
use serde::{Deserialize, Serialize};

/// Query-local diagnostics for trusted callers. Contains no query or field values.
/// Paged candidate counts can include unauthorised records.
#[derive(Serialize)]
pub struct SearchDiagnostics {
    /// Effective mode after automatic selection.
    pub residency: Residency,
    /// Paged execution counters for lazy and budgeted readers.
    pub paged: Option<super::PagedDiagnostics>,
    /// Resident engine choices and execution counters for full readers.
    pub resident: Option<super::Diagnostics>,
}

/// Desired retention strategy for a unified collection reader.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Residency {
    /// Stream from storage without retaining decoded pages or derived indexes.
    Lazy,
    /// Retain decoded primary pages within `budget` without materialising a full view.
    #[default]
    Budgeted,
    /// Load the authorised generation into memory with optional derived accelerators.
    Full,
    /// Stream with a zero budget and use budgeted retention otherwise.
    /// Only explicit full residency can load the complete collection.
    Automatic,
}

/// Policy-configured options for opening a durable collection.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    /// Desired retention strategy.
    pub residency: Residency,
    /// Optional derived engines enabled when opening in `Full` mode.
    pub engines: Vec<Engine>,
    /// Cache policy-defined document analysis and offsets when in `Full` mode.
    pub prepare: bool,
    /// Byte ceiling for retained primary pages (paged) or derived structures (resident).
    pub budget: usize,
    /// Per-query workspace estimate for paged exact execution (bytes).
    pub workspace: usize,
    /// Optional aggregate pool shared across readers and collections.
    pub shared: Option<Arc<MemoryBudget>>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            residency: Residency::default(),
            engines: Vec::new(),
            prepare: false,
            budget: 0,
            workspace: 4 << 20,
            shared: None,
        }
    }
}

enum Inner<S: Storage> {
    Paged(Box<PagedReader<S>>),
    Full {
        db: Box<Database<S>>,
        view: Box<Resident>,
    },
}

type Allow = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Unified reader configured by [`OpenOptions`] and [`Residency`].
pub struct CollectionReader<S: Storage> {
    inner: Inner<S>,
    residency: Residency,
    allow: Allow,
    immutable: bool,
    cover: Option<(u64, Arc<super::CoverReader>)>,
    shared: Option<Arc<MemoryBudget>>,
    workspace: usize,
}

impl<S: Storage> CollectionReader<S> {
    /// Open a committed generation using the requested retention policy.
    ///
    /// # Errors
    /// Rejects missing, invalid or inaccessible manifests, invalid engine options,
    /// or resource limit violations.
    pub fn open(
        store: S,
        options: OpenOptions,
        allow: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::open_with_decoded_limit(store, None, options, 0, allow)
    }

    /// Open a fixed generation in a caller-retained immutable store.
    ///
    /// This never lists the store or acquires a lease. The caller must authenticate
    /// the source and retain every referenced object until the reader is dropped.
    /// Refresh stays on this generation. Use a leased reader for a live store.
    ///
    /// # Errors
    /// Rejects zero, missing or invalid generations and unsupported options.
    pub fn open_snapshot(
        store: S,
        generation: u64,
        options: OpenOptions,
        allow: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::open_with_decoded_limit(store, Some(generation), options, 0, allow)
    }

    /// Open a live reader (None) or a caller-retained snapshot (Some).
    /// For snapshots the authentication and retention rules of
    /// [`Self::open_snapshot`] apply. In full mode the limit counts decoded
    /// block bytes at open and refresh, including reused chunks. Zero preserves
    /// the 512 MiB default. Paged modes ignore this setting. This is independent
    /// of the accelerator budget and does not bound process memory.
    ///
    /// # Errors
    /// As for [`Self::open`] and [`Self::open_snapshot`].
    pub fn open_with_decoded_limit(
        store: S,
        snapshot: Option<u64>,
        options: OpenOptions,
        decoded_limit: usize,
        allow: impl Fn(&str, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let immutable = snapshot.is_some();
        let generation = match snapshot {
            Some(0) => return Err(Error::Invalid),
            Some(n) => n,
            None => store.latest_generation()?,
        };
        let allow: Allow = Arc::new(allow);
        let root = paged_root(&store, generation)?;
        let shared = options.shared.clone();
        let effective = match options.residency {
            Residency::Automatic if options.budget == 0 => Residency::Lazy,
            Residency::Automatic => Residency::Budgeted,
            other => other,
        };
        let inner = match effective {
            Residency::Lazy | Residency::Budgeted => {
                let cache = if effective == Residency::Lazy {
                    0
                } else {
                    options.budget
                };
                let reader = PagedReader::from_database(
                    Database::from_manifest(store, root, Options::default()),
                    PageOptions {
                        cache,
                        workspace: options.workspace,
                        shared: options.shared,
                    },
                );
                Inner::Paged(Box::new(reader))
            }
            Residency::Full => {
                let root = super::ranges::expand(root, |name| store.get(name))?;
                let head = super::hydrate(&store, root)?;
                let db = Database::from_manifest(store, head, Options::default());
                let resident_opts = ResidentOptions {
                    engines: options.engines,
                    trigram_fields: Vec::new(),
                    prepare: options.prepare,
                    budget: options.budget,
                };
                let allow_ref = Arc::clone(&allow);
                let view = db.resident_budgeted(
                    resident_opts,
                    options.shared,
                    decoded_limit,
                    move |ns, id| allow_ref(ns, id),
                )?;
                Inner::Full {
                    db: Box::new(db),
                    view: Box::new(view),
                }
            }
            Residency::Automatic => unreachable!("resolved above"),
        };
        Ok(Self {
            inner,
            cover: None,
            shared,
            workspace: options.workspace,
            residency: effective,
            immutable,
            allow,
        })
    }

    /// Use bounded external sorting for exact frequencies of non-distinct
    /// paged top hits. Pass None to return to in-memory counting. The private
    /// scratch filesystem must have space for the matching texts and merges.
    /// # Errors
    /// Rejects resident readers or a missing scratch directory.
    pub fn set_frequency_scratch(&mut self, dir: Option<&std::path::Path>) -> Result<(), Error> {
        let Inner::Paged(reader) = &mut self.inner else {
            return Err(Error::Unavailable);
        };
        if dir.is_some_and(|p| !p.is_dir()) {
            return Err(Error::Invalid);
        }
        reader.frequency_scratch = dir.map(std::path::Path::to_path_buf);
        Ok(())
    }

    /// Effective residency strategy selected for this reader.
    #[must_use]
    pub const fn residency(&self) -> Residency {
        self.residency
    }

    /// Committed generation currently pinned by this reader.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        match &self.inner {
            Inner::Paged(reader) => reader.generation(),
            Inner::Full { db, .. } => db.generation(),
        }
    }

    /// Execute a query against the pinned generation using the active strategy.
    ///
    /// # Errors
    /// Propagates query validation, cancellation, unsupported-plan or resource errors.
    pub fn search(&mut self, request: &Request) -> Result<Results, Error> {
        self.search_until(request, || false)
    }

    /// Execute a query with periodic cancellation polling.
    ///
    /// # Errors
    /// Propagates query validation, cancellation, unsupported-plan or resource errors.
    pub fn search_until(
        &mut self,
        request: &Request,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let _permit = self
            .shared
            .as_ref()
            .map(|pool| pool.reserve_collection(self.workspace))
            .transpose()?;
        match &mut self.inner {
            Inner::Paged(reader) => {
                let allow = Arc::clone(&self.allow);
                reader.search_until(request, |ns, id| allow(ns, id), cancel)
            }
            Inner::Full { view, .. } => view.search_until(request, cancel),
        }
    }

    /// Run once and return per-query planner diagnostics.
    /// # Errors
    /// Propagates planning and search errors.
    pub fn search_with_diagnostics(
        &mut self,
        q: &Request,
    ) -> Result<(Results, SearchDiagnostics), Error> {
        self.search_with_diagnostics_until(q, || false)
    }

    /// Cancellable variant of [`Self::search_with_diagnostics`].
    /// # Errors
    /// No partial results or counters are returned on failure.
    pub fn search_with_diagnostics_until(
        &mut self,
        q: &Request,
        cancel: impl Fn() -> bool,
    ) -> Result<(Results, SearchDiagnostics), Error> {
        let _permit = self
            .shared
            .as_ref()
            .map(|pool| pool.reserve_collection(self.workspace))
            .transpose()?;
        let mut d = SearchDiagnostics {
            residency: self.residency,
            paged: None,
            resident: None,
        };
        let results = match &mut self.inner {
            Inner::Paged(reader) => {
                let (r, p) = reader.search_with_diagnostics_until(
                    q,
                    |ns, id| (self.allow)(ns, id),
                    cancel,
                )?;
                d.paged = Some(p);
                r
            }
            Inner::Full { view, .. } => {
                let mut counters = super::Diagnostics::default();
                let r = view.search_with_until(
                    q,
                    &super::Selection::default(),
                    Some(&mut counters),
                    cancel,
                )?;
                d.resident = Some(counters);
                r
            }
        };
        Ok((results, d))
    }

    /// Refresh the reader to the latest committed generation, reusing unchanged
    /// pages or chunks. Returns the new generation.
    ///
    /// # Errors
    /// Leaves the generation unchanged on error. Full readers retain the old
    /// view only if still authorised. A revoked view fails closed until rebuilt.
    pub fn refresh(&mut self) -> Result<u64, Error> {
        if self.immutable {
            return Ok(self.generation());
        }
        match &mut self.inner {
            Inner::Paged(reader) => reader.refresh(),
            Inner::Full { db, view } => db.refresh_full(view, |ns, id| (self.allow)(ns, id)),
        }
    }

    /// Current page cache counters when running in paged mode.
    #[must_use]
    pub const fn page_stats(&self) -> Option<PageStats> {
        match &self.inner {
            Inner::Paged(reader) => Some(reader.stats()),
            Inner::Full { .. } => None,
        }
    }

    /// Attach an advisory-locked reader lease when running in paged mode so the
    /// pinned generation is protected from concurrent GC and advances on refresh.
    ///
    /// In [`Residency::Full`] mode the snapshot is already resident in memory,
    /// so the lease is released immediately upon return.
    #[must_use]
    pub fn with_lease(mut self, lease: super::backend::ReaderLease) -> Self {
        if let Inner::Paged(reader) = &mut self.inner {
            reader.set_lease(lease);
        }
        self
    }

    /// Release retained cached pages where supported by the active strategy.
    pub fn trim(&mut self) {
        if let Inner::Paged(reader) = &mut self.inner {
            reader.trim();
        }
    }
}

impl<S: Storage> CollectionReader<S> {
    /// Project a key directly from a resident or paged v4 binary snapshot.
    ///
    /// Missing and unauthorised keys both return None. The projection uses
    /// the same field permissions as search. An empty projection tests existence.
    ///
    /// # Errors
    /// Returns an error for incompatible layouts, disallowed fields, corrupt
    /// dependencies, cancellation or exhausted projection budget.
    pub fn lookup_until(
        &mut self,
        key: &crate::Key,
        fields: &[String],
        cancel: impl Fn() -> bool,
    ) -> Result<Option<super::Map<String, crate::Value>>, Error> {
        Ok(self
            .lookup_many_until(std::slice::from_ref(key), fields, cancel)?
            .pop()
            .flatten())
    }
    /// Project a batch once, returning query-local page counters to trusted callers.
    /// Full readers have no paged counters. For paged lookups, rows examined
    /// counts exact key checks after any negative hints.
    /// # Errors
    /// Returns the same errors as [`Self::lookup_many_until`] without partial output.
    pub fn lookup_many_with_diagnostics_until(
        &mut self,
        keys: &[crate::Key],
        fields: &[String],
        cancel: impl Fn() -> bool,
    ) -> Result<(Vec<Option<Projection>>, Option<super::PagedDiagnostics>), Error> {
        let mut counters = match &self.inner {
            Inner::Paged(reader) => Some(reader.start_diagnostics()),
            Inner::Full { .. } => None,
        };
        let values = self.lookup_many_until(keys, fields, cancel)?;
        if let (Inner::Paged(reader), Some(d)) = (&self.inner, &mut counters) {
            reader.finish_diagnostics(d);
            d.blocks_visited =
                usize::try_from(d.hits.saturating_add(d.misses)).unwrap_or(usize::MAX);
        }
        Ok((values, counters))
    }

    /// Read in input order, including duplicates. Missing and denied rows return None.
    /// # Errors
    /// Rejects invalid keys, unavailable projections, cancellation, corruption or budget exhaustion.
    pub fn lookup_many_until(
        &mut self,
        keys: &[crate::Key],
        fields: &[String],
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Option<Projection>>, Error> {
        let _permit = self
            .shared
            .as_ref()
            .map(|pool| pool.reserve_collection(self.workspace))
            .transpose()?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        let mut budget = self
            .workspace
            .min(16 << 20)
            .checked_sub(keys.len().saturating_mul(192))
            .ok_or(Error::Limit)?;
        let mut positions = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            if k.namespace.is_empty()
                || k.namespace.len() > 256
                || k.id.is_empty()
                || k.id.len() > 1024
            {
                return Err(Error::Invalid);
            }
            if (self.allow)(&k.namespace, &k.id) {
                positions.push(i);
            }
        }
        let mut q = Request::literal("");
        q.select = fields.iter().cloned().collect();
        let mut output: Vec<_> = (0..keys.len()).map(|_| None).collect();
        let mut batch = Lookup {
            keys,
            q: &q,
            output: &mut output,
            budget: &mut budget,
        };
        match &mut self.inner {
            Inner::Paged(reader) => reader.lookup_batch(&mut batch, positions, &cancel)?,
            Inner::Full { view, db } => {
                view.lookup_batch(&db.head, &mut batch, positions, &cancel)?;
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(output)
    }
}
/// Authorised fields of a matched record.
pub type Projection = super::Map<String, crate::Value>;
pub(super) struct Lookup<'a> {
    pub keys: &'a [crate::Key],
    pub q: &'a Request,
    pub output: &'a mut [Option<Projection>],
    pub budget: &'a mut usize,
}
pub(super) fn wanted(
    keys: &[crate::Key],
    positions: Vec<usize>,
) -> super::Map<(&str, &str), Vec<usize>> {
    let mut map = super::Map::<_, Vec<_>>::new();
    for i in positions {
        map.entry((keys[i].namespace.as_str(), keys[i].id.as_str()))
            .or_default()
            .push(i);
    }
    map
}
impl Lookup<'_> {
    pub fn project(&mut self, record: &crate::Record, indices: &[usize]) -> Result<(), Error> {
        for &i in indices {
            if self.output[i].is_some() {
                return Err(Error::Invalid);
            }
            self.output[i] = Some(record.project(self.q, self.budget)?);
        }
        Ok(())
    }
}

impl<S: Storage> CollectionReader<S> {
    /// Attach a complete set of immutable shards from a trusted directory.
    /// Refresh automatically reopens matching shards or detaches an incomplete set.
    /// # Errors
    /// Rejects unverified, incomplete, cancelled or unsupported attachments.
    pub fn attach_shards(
        &mut self,
        dir: &std::path::Path,
        fields: crate::SecondaryFields,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        let Inner::Paged(reader) = &mut self.inner else {
            return Err(Error::Unavailable);
        };
        reader.attach_shards(dir, fields, cancel)
    }

    /// Verify one trusted immutable field index and enable it until generation refresh.
    /// Keep the file unchanged for the entire reader lifetime.
    /// # Errors
    /// Rejects incompatible readers, incorrect digests, cancellation and I/O errors.
    pub fn attach_secondary(
        &mut self,
        path: &std::path::Path,
        fields: crate::SecondaryFields,
        digest: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        let Inner::Paged(reader) = &mut self.inner else {
            return Err(Error::Unavailable);
        };
        reader.attach_secondary(path, fields, digest, cancel)
    }
}

impl<S: Storage> CollectionReader<S> {
    /// Trim retained pages and cap primary and auxiliary residency independently.
    /// The open-time aggregate limit still applies. Zero disables that class.
    /// # Errors
    /// Full readers manage derived structures separately.
    pub fn limit_pages(&mut self, primary: usize, auxiliary: usize) -> Result<(), Error> {
        let Inner::Paged(reader) = &mut self.inner else {
            return Err(Error::Unavailable);
        };
        reader.limit_pages(primary, auxiliary);
        Ok(())
    }
}

impl CollectionReader<super::FileStore> {
    /// Verify and retain one ordered index for the current generation.
    /// # Errors
    /// Fails on invalid binding, cancellation, or unavailable files.
    pub fn attach_cover(
        &mut self,
        path: &std::path::Path,
        spec: &super::CoverFields,
        digest: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<(), Error> {
        let store = match &self.inner {
            Inner::Full { db, .. } => &db.store,
            Inner::Paged(reader) => &reader.db.store,
        };
        let n = self.generation();
        let cover = super::CoverReader::open(store, n, path, spec, digest, cancel)?;
        let cover = Arc::new(cover);
        if let Inner::Paged(reader) = &mut self.inner {
            reader.cover = Some(cover.clone());
        }
        self.cover = Some((n, cover));
        Ok(())
    }
    /// Page through the attached ordered index under this reader's permissions.
    /// # Errors
    /// Rejects absent or stale indexes, mismatched cursors and invalid queries.
    pub fn cover_page(
        &self,
        query: &super::CoverQuery<'_>,
        cursor: Option<&super::CoverCursor>,
        limit: usize,
        cancel: impl Fn() -> bool,
    ) -> Result<super::CoverPage, Error> {
        let (n, reader) = self.cover.as_ref().ok_or(Error::Unavailable)?;
        if *n != self.generation() {
            return Err(Error::Expired);
        }
        let _permit = self
            .shared
            .as_ref()
            .map(|pool| pool.reserve_collection(16 << 20))
            .transpose()?;
        reader.page(query, cursor, limit, |ns, id| (self.allow)(ns, id), cancel)
    }
}
