//! Optional exact candidate restrictions over authorised resident chunks.
use super::{
    Arc, Candidate, Chunk, Error, Filter, HashMap, Request, Resident, Results, Weights, finish,
};
use crate::engine::query::{Plan, Prepared};
use serde::{Deserialize, Serialize};
use std::{
    hash::{BuildHasher, RandomState},
    time::Instant,
};

/// Stable retrieval identifiers. All plans use the same final scorer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// Exhaustive reference, bypassing derived data.
    Scan,
    /// Three-byte windows across weighted fields.
    Trigram,
    /// Exact keyword and multivalue equality predicates.
    Equality,
}

/// Compiled resident engine metadata.
#[derive(Serialize)]
pub struct Capability {
    /// Stable engine identifier.
    pub engine: Engine,
    /// Supported field classes.
    pub fields: &'static str,
    /// Supported operators.
    pub operators: &'static str,
    /// Whether final results equal exhaustive evaluation.
    pub exact: bool,
    /// In-memory schema revision. No on-disk migration required.
    pub version: u8,
}
/// Discover engines independently of an individual collection.
#[must_use]
pub fn capabilities() -> [Capability; 3] {
    [
        (Engine::Scan, "all", "all"),
        (Engine::Trigram, "weighted text", "substring, token prefix"),
        (Engine::Equality, "keyword, tags, text", "eq, all, any"),
    ]
    .map(|(engine, fields, operators)| Capability {
        engine,
        fields,
        operators,
        exact: true,
        version: 1,
    })
}

/// Optional data built before replacing a collection snapshot.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResidentOptions {
    /// Optional accelerators. Scan is always available.
    pub engines: Vec<Engine>,
    /// Cache policy-defined document analysis and original offsets.
    pub prepare: bool,
    /// Maximum accounted bytes for derived data. Zero disables allocation.
    pub budget: usize,
}

/// Selection for one request. Empty engines allow automatic fallback.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Selection {
    /// Explicit subset of the enabled engines, or scan alone.
    pub engines: Vec<Engine>,
    /// Union candidate sets. The default intersects mandatory restrictions.
    pub union: bool,
    /// Optional generation precondition for a previously explained plan.
    pub generation: Option<u64>,
}

/// Data-free diagnostics for a single request. Timings are nanoseconds.
#[derive(Default, Serialize)]
pub struct Diagnostics {
    /// Restrictions actually applied.
    pub engines: Vec<Engine>,
    /// Reasons an automatic restriction could not be used.
    pub fallback: Vec<&'static str>,
    /// Collection generation.
    pub generation: u64,
    /// Retained derived data charge.
    pub index_bytes: usize,
    /// Derived chunks retained from the prior snapshot.
    pub chunks_reused: usize,
    /// Chunks with no candidates.
    pub chunks_skipped: usize,
    /// Candidate rows visited before scope and final verification.
    pub rows_visited: usize,
    /// Owned records reconstructed during search.
    pub records_materialised: usize,
    /// Document fields analysed during matching.
    pub fields_tokenised: usize,
    /// Cache entries used during matching.
    pub prepared_fields: usize,
    /// Posting entries read.
    pub postings_read: usize,
    /// Verified candidates passed to ranking.
    pub candidates_scored: usize,
    /// Hits returned after pagination.
    pub hits_returned: usize,
    /// Time spent preparing the plan and selecting rows.
    pub selection_ns: u64,
    /// Verification time.
    pub matching_ns: u64,
    /// Ranking and projection time.
    pub ranking_ns: u64,
}

#[derive(Default)]
pub(super) struct Acceleration {
    options: ResidentOptions,
    reused: usize,
    chunks: Vec<Option<Arc<Derived>>>,
    bytes: usize,
}
impl Acceleration {
    pub(super) const fn enabled(&self) -> bool {
        self.options.prepare || !self.options.engines.is_empty()
    }
}

// Hash collisions can only admit extra candidates. Never use hashes to
// exclude rows under NOT, or to decide final eligibility.
#[derive(Default)]
struct Derived {
    hash: RandomState,
    lists: HashMap<u64, Vec<u16>>,
    prepared: Vec<Vec<Option<Prepared>>>,
    bytes: usize,
}
impl Derived {
    fn charge(&mut self, n: usize, left: usize) -> Option<()> {
        self.bytes = self.bytes.checked_add(n)?;
        (self.bytes <= left).then_some(())
    }
    fn post(&mut self, hash: u64, row: u16, left: usize) -> Option<()> {
        if !self.lists.contains_key(&hash) {
            self.charge(96, left)?;
        }
        let list = self.lists.entry(hash).or_default();
        if list.last() != Some(&row) {
            list.push(row);
            self.charge(4, left)?;
        }
        Some(())
    }
    fn grams(&mut self, text: &str, row: u16, left: usize) -> Option<()> {
        for gram in text.as_bytes().windows(3) {
            self.post(self.hash.hash_one(gram), row, left)?;
        }
        Some(())
    }
    fn build(
        c: &Chunk,
        w: &Weights,
        options: &ResidentOptions,
        left: usize,
        cancel: &mut impl FnMut() -> bool,
    ) -> Option<Self> {
        let mut derived = Self::default();
        derived.charge(size_of::<Self>(), left)?;
        let grams = options.engines.contains(&Engine::Trigram);
        for i in 0..c.rows.len() {
            if i % 64 == 0 && cancel() {
                return None;
            }
            let row = c.row(i);
            let pos = u16::try_from(i).ok()?;
            if options.engines.contains(&Engine::Equality) {
                derived.post(derived.hash.hash_one(("text", row.text)), pos, left)?;
                for (k, v) in &row.attrs.fields {
                    derived.post(derived.hash.hash_one((k.as_str(), v.as_str())), pos, left)?;
                }
                for (k, values) in &row.attrs.tags {
                    for v in values {
                        derived.post(derived.hash.hash_one((k.as_str(), v.as_str())), pos, left)?;
                    }
                }
            }
            let mut fields = Vec::new();
            if options.prepare {
                derived.charge(
                    size_of::<Vec<Option<Prepared>>>()
                        + w.fields.len() * size_of::<Option<Prepared>>(),
                    left,
                )?;
                fields.reserve_exact(w.fields.len());
            }
            if grams || options.prepare {
                for (key, weight) in &w.fields {
                    let raw = if key == "text" {
                        Some(row.text)
                    } else {
                        row.attrs.fields.get(key).map(String::as_str)
                    };
                    let mut data = None;
                    if *weight > 0.
                        && let Some(raw) = raw
                    {
                        if let Some(a) = w
                            .policy
                            .as_ref()
                            .and_then(|p| p.get(key))
                            .and_then(|f| f.analyser)
                        {
                            let analysed = Prepared::new(a, raw);
                            if grams {
                                for token in analysed.tokens() {
                                    derived.grams(&token.term, pos, left)?;
                                }
                            }
                            if options.prepare {
                                derived.charge(analysed.bytes(), left)?;
                                data = Some(analysed);
                            }
                        } else if grams {
                            derived.grams(raw, pos, left)?;
                        }
                    }
                    if options.prepare {
                        fields.push(data);
                    }
                }
            }
            if options.prepare {
                derived.prepared.push(fields);
            }
        }
        Some(derived)
    }
    fn list(
        &self,
        key: u64,
        n: usize,
        reads: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<bool>, Error> {
        let mut mask = vec![false; n];
        if let Some(list) = self.lists.get(&key) {
            *reads += list.len();
            for (offset, &i) in list.iter().enumerate() {
                if offset % 64 == 0 && cancel() {
                    return Err(Error::Cancelled);
                }
                mask[usize::from(i)] = true;
            }
        }
        Ok(mask)
    }
    fn lexical(
        &self,
        groups: &[Vec<Vec<&str>>],
        n: usize,
        reads: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<bool>, Error> {
        let mut any = vec![false; n];
        for group in groups {
            let mut all = vec![true; n];
            for choices in group {
                if choices.iter().any(|s| s.len() < 3) {
                    continue;
                }
                let mut alternatives = vec![false; n];
                for choice in choices {
                    // The rarest gram alone is a lossless restriction. The
                    // complete term is verified against the original field.
                    if let Some(key) = choice
                        .as_bytes()
                        .windows(3)
                        .map(|g| self.hash.hash_one(g))
                        .min_by_key(|k| self.lists.get(k).map_or(0, Vec::len))
                    {
                        combine(&mut alternatives, &self.list(key, n, reads, cancel)?, true);
                    }
                }
                combine(&mut all, &alternatives, false);
            }
            combine(&mut any, &all, true);
        }
        Ok(any)
    }
    fn filter(
        &self,
        f: &Filter,
        n: usize,
        reads: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Vec<bool>>, Error> {
        Ok(match f {
            Filter::Eq(k, v) => Some(self.list(
                self.hash.hash_one((k.as_str(), v.as_str())),
                n,
                reads,
                cancel,
            )?),
            Filter::All(fs) | Filter::Any(fs) => {
                let union = matches!(f, Filter::Any(_));
                let mut mask = None;
                for sub in fs {
                    if let Some(bits) = self.filter(sub, n, reads, cancel)? {
                        combine(mask.get_or_insert_with(|| vec![!union; n]), &bits, union);
                    } else if union {
                        return Ok(None);
                    }
                }
                mask
            }
            _ => None,
        })
    }
}
fn combine(a: &mut [bool], b: &[bool], union: bool) {
    for (x, y) in a.iter_mut().zip(b) {
        *x = if union { *x || *y } else { *x && *y };
    }
}

fn validate(engines: &[Engine]) -> Result<(), Error> {
    if engines.len() > 3
        || engines
            .iter()
            .enumerate()
            .any(|(i, e)| engines[..i].contains(e))
        || engines.len() > 1 && engines.contains(&Engine::Scan)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

impl Resident {
    /// Prepare a replacement snapshot. Existing readers may finish on the old view.
    /// # Errors
    /// Rejects invalid engine sets and expired views.
    pub fn configured(&self, options: ResidentOptions) -> Result<Self, Error> {
        self.configured_until(options, || false)
    }
    /// Prepare a replacement, polling before work, during builds and before return.
    /// # Errors
    /// Invalid options, an expired lease or cancellation discard the replacement.
    pub fn configured_until(
        &self,
        options: ResidentOptions,
        cancel: impl Fn() -> bool,
    ) -> Result<Self, Error> {
        validate(&options.engines)?;
        let mut options = options;
        options.engines.retain(|engine| *engine != Engine::Scan);
        let cancel = || cancel() || self.lease.as_ref().is_some_and(|l| l.strong_count() == 0);
        if cancel() {
            return Err(Error::Cancelled);
        }
        let mut next = self.clone();
        next.build_acceleration(self, options, &cancel)?;
        Ok(next)
    }
    pub(super) fn rebuild(&mut self, prior: &Self) -> Result<(), Error> {
        self.build_acceleration(prior, prior.acceleration.options.clone(), &|| false)
    }
    fn build_acceleration(
        &mut self,
        prior: &Self,
        options: ResidentOptions,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        let old = &prior.acceleration;
        let mut next = Acceleration {
            options,
            ..Default::default()
        };
        if next.enabled() && next.options.budget > 0 {
            let mut reuse = HashMap::new();
            if old.options == next.options && self.weights == prior.weights {
                for (part, data) in prior.parts.iter().zip(&old.chunks) {
                    if let Some(data) = data {
                        reuse.insert(Arc::as_ptr(&part.chunk), data);
                    }
                }
            }
            for part in self.parts.iter() {
                let left = next.options.budget - next.bytes;
                let mut aborted = false;
                let data = reuse
                    .get(&Arc::as_ptr(&part.chunk))
                    .filter(|d| d.bytes <= left)
                    .map(|d| {
                        next.reused += 1;
                        Arc::clone(d)
                    })
                    .or_else(|| {
                        // A budget miss permits scan fallback. Cancellation aborts the whole build.
                        Derived::build(&part.chunk, &self.weights, &next.options, left, &mut || {
                            aborted = cancel();
                            aborted
                        })
                        .map(Arc::new)
                    });
                if aborted {
                    return Err(Error::Cancelled);
                }
                if let Some(d) = &data {
                    next.bytes += d.bytes;
                }
                next.chunks.push(data);
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        self.acceleration = Arc::new(next);
        Ok(())
    }
}

fn elapsed(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}
fn equality(f: &Filter) -> bool {
    match f {
        Filter::Eq(..) => true,
        Filter::All(v) => v.iter().any(equality),
        Filter::Any(v) => !v.is_empty() && v.iter().all(equality),
        _ => false,
    }
}
impl Resident {
    /// Explain a plan without reading document contents or scoring rows.
    /// # Errors
    /// Rejects expired views, incompatible queries and unavailable selections.
    pub fn explain(&self, q: &Request, selection: &Selection) -> Result<Diagnostics, Error> {
        if self.lease.as_ref().is_some_and(|w| w.strong_count() == 0) {
            return Err(Error::Cancelled);
        }
        if !q.minimum_revisions.is_empty() {
            return Err(Error::Unavailable);
        }
        let plan = q.plan_for(&self.weights)?;
        let mut diagnostics = Diagnostics {
            generation: self.generation,
            index_bytes: self.acceleration.bytes,
            chunks_reused: self.acceleration.reused,
            ..Diagnostics::default()
        };
        self.resolve(q, selection, &plan.restrictions(), Some(&mut diagnostics))?;
        Ok(diagnostics)
    }

    /// Run an explicit plan or choose automatically. Diagnostics contain no input values.
    /// # Errors
    /// Explicit unsupported restrictions return [`Error::Unavailable`].
    pub fn search_with(
        &self,
        q: &Request,
        selection: &Selection,
        diagnostics: Option<&mut Diagnostics>,
    ) -> Result<Results, Error> {
        self.search_with_until(q, selection, diagnostics, || false)
    }

    /// Like [`Self::search_with`] with cooperative cancellation and lease checks.
    /// # Errors
    /// No partial results are returned on cancellation or planning failure.
    pub fn search_with_until(
        &self,
        q: &Request,
        selection: &Selection,
        mut diagnostics: Option<&mut Diagnostics>,
        cancel: impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let start = diagnostics.as_ref().map(|_| Instant::now());
        let cancel = || cancel() || self.lease.as_ref().is_some_and(|w| w.strong_count() == 0);
        if cancel() {
            return Err(Error::Cancelled);
        }
        if !q.minimum_revisions.is_empty() {
            return Err(Error::Unavailable);
        }
        let mut plan = q.plan_for(&self.weights)?;
        if let Some(d) = &mut diagnostics {
            plan.track();
            **d = Diagnostics {
                generation: self.generation,
                index_bytes: self.acceleration.bytes,
                chunks_reused: self.acceleration.reused,
                ..Diagnostics::default()
            };
        }
        let results = self.execute(q, &plan, selection, diagnostics.as_deref_mut(), &cancel)?;
        if let (Some(d), Some(t)) = (diagnostics, start) {
            (d.fields_tokenised, d.prepared_fields) = plan.counts();
            d.selection_ns = elapsed(t)
                .saturating_sub(d.matching_ns)
                .saturating_sub(d.ranking_ns);
            d.hits_returned = results.hits.len();
        }
        Ok(results)
    }

    fn resolve(
        &self,
        q: &Request,
        selection: &Selection,
        groups: &[Vec<Vec<&str>>],
        mut stats: Option<&mut Diagnostics>,
    ) -> Result<Vec<Engine>, Error> {
        validate(&selection.engines)?;
        if selection.generation.is_some_and(|g| g != self.generation) {
            return Err(Error::Cancelled);
        }
        let auto = selection.engines.is_empty();
        let enabled = &self.acceleration.options.engines;
        let mut used = Vec::new();
        let partial = self.acceleration.enabled()
            && (self.acceleration.chunks.len() != self.parts.len()
                || self.acceleration.chunks.iter().any(Option::is_none));
        for &engine in if auto { enabled } else { &selection.engines } {
            if engine == Engine::Scan {
                continue;
            }
            let reason = if !enabled.contains(&engine) {
                Some("disabled")
            } else if engine == Engine::Trigram && q.vector.is_some() {
                Some("hybrid")
            } else if engine == Engine::Trigram
                && (q.fuzzy || q.analyser.is_some() || q.syntax && self.weights.policy.is_some())
            {
                Some("analysis")
            } else if engine == Engine::Trigram
                && groups
                    .iter()
                    .any(|g| !g.iter().any(|v| v.iter().all(|s| s.len() >= 3)))
            {
                Some("short_or_optional")
            } else if engine == Engine::Equality && !equality(&q.filter) {
                Some("filter")
            } else {
                None
            };
            if let Some(reason) = reason {
                if !auto {
                    return Err(Error::Unavailable);
                }
                if let Some(d) = &mut stats {
                    d.fallback.push(reason);
                }
            } else {
                if !auto && partial {
                    return Err(Error::Unavailable);
                }
                if self.acceleration.chunks.iter().any(Option::is_some) {
                    used.push(engine);
                }
            }
        }
        if let Some(d) = stats {
            if partial && !selection.engines.contains(&Engine::Scan) {
                d.fallback.push("budget");
            }
            if auto && !self.acceleration.enabled() {
                d.fallback.push("no_indexes");
            }
            d.engines = if used.is_empty() {
                vec![Engine::Scan]
            } else {
                used.clone()
            };
        }
        Ok(used)
    }

    pub(super) fn execute(
        &self,
        q: &Request,
        plan: &Plan,
        selection: &Selection,
        mut stats: Option<&mut Diagnostics>,
        cancel: &impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let groups = if self.acceleration.options.engines.contains(&Engine::Trigram) {
            plan.restrictions()
        } else {
            Vec::new()
        };
        let engines = self.resolve(q, selection, &groups, stats.as_deref_mut())?;
        let mut candidates = Vec::new();
        let mut reads = 0;
        for (index, part) in self.parts.iter().enumerate() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let c = &part.chunk;
            let n = c.rows.len();
            let data = self
                .acceleration
                .chunks
                .get(index)
                .and_then(Option::as_deref)
                .filter(|_| !selection.engines.contains(&Engine::Scan));
            let mut mask = None;
            if let Some(d) = data {
                for engine in &engines {
                    let bits = match engine {
                        Engine::Trigram => d.lexical(&groups, n, &mut reads, cancel)?,
                        Engine::Equality => d
                            .filter(&q.filter, n, &mut reads, cancel)?
                            .ok_or(Error::Invalid)?,
                        Engine::Scan => continue,
                    };
                    combine(
                        mask.get_or_insert_with(|| vec![!selection.union; n]),
                        &bits,
                        selection.union,
                    );
                }
            }
            if mask.as_ref().is_some_and(|bits| !bits.contains(&true)) {
                if let Some(d) = &mut stats {
                    d.chunks_skipped += 1;
                }
                continue;
            }
            let start = stats.as_ref().map(|_| Instant::now());
            for i in 0..n {
                if mask.as_ref().is_some_and(|bits| !bits[i]) {
                    continue;
                }
                if cancel() {
                    return Err(Error::Cancelled);
                }
                if let Some(d) = &mut stats {
                    d.rows_visited += 1;
                }
                let mut r = c.row(i);
                if q.namespaces
                    .as_ref()
                    .is_some_and(|ns| !ns.contains(r.namespace))
                {
                    continue;
                }
                r.prepared = data.and_then(|d| d.prepared.get(i)).map(Vec::as_slice);
                Candidate::append_row(&mut candidates, r, q, &self.weights, plan)?;
            }
            if let (Some(d), Some(t)) = (&mut stats, start) {
                d.matching_ns += elapsed(t);
            }
        }
        if let Some(d) = &mut stats {
            d.candidates_scored = candidates.len();
            d.postings_read = reads;
        }
        let start = stats.as_ref().map(|_| Instant::now());
        candidates.sort_unstable_by(super::super::super::tie);
        let out = finish(
            candidates,
            q,
            &self.weights,
            self.generation,
            q.offset,
            plan,
        )?;
        if let (Some(d), Some(t)) = (stats, start) {
            d.ranking_ns = elapsed(t);
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(out)
    }
}
