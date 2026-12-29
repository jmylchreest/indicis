//! Optional exact candidate restrictions over authorised resident chunks.
mod codec;
mod memory;
mod predicates;
mod terms;
use super::{
    Arc, Candidate, Chunk, Error, Filter, HashMap, Request, Resident, Results, Weights, finish,
};
use crate::engine::query::{Plan, Prepared};
pub use memory::{MemoryBudget, ResidentMemory};
use serde::{Deserialize, Serialize};
use std::time::Instant;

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
    /// Field-local analysed token prefixes.
    Terms,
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
impl Engine {
    const fn compiled(self) -> bool {
        match self {
            Self::Scan => true,
            Self::Trigram => cfg!(feature = "trigram"),
            Self::Equality => cfg!(feature = "equality"),
            Self::Terms => cfg!(feature = "terms"),
        }
    }
}
const ENGINE_COUNT: usize = 1
    + cfg!(feature = "trigram") as usize
    + cfg!(feature = "equality") as usize
    + cfg!(feature = "terms") as usize;

/// Discover engines independently of an individual collection.
#[must_use]
pub fn capabilities() -> [Capability; ENGINE_COUNT] {
    [
        (Engine::Scan, "all", "all"),
        #[cfg(feature = "trigram")]
        (
            Engine::Trigram,
            "weighted text",
            "substring, token prefix, long fuzzy prefix",
        ),
        #[cfg(feature = "equality")]
        (
            Engine::Equality,
            "labels, integers, attributes",
            "eq, prefix, contains, exists, missing, null, range, all, any, not",
        ),
        #[cfg(feature = "terms")]
        (Engine::Terms, "analysed text", "token prefix"),
    ]
    .map(|(engine, fields, operators)| Capability {
        engine,
        fields,
        operators,
        exact: true,
        version: if engine == Engine::Equality { 2 } else { 1 },
    })
}

/// Optional data built before replacing a collection snapshot.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResidentOptions {
    /// Optional accelerators. Scan is always available.
    pub engines: Vec<Engine>,
    /// Separate grams for these weighted fields. Empty combines all fields.
    pub trigram_fields: Vec<String>,
    /// Cache policy-defined document analysis and original offsets.
    pub prepare: bool,
    /// Maximum accounted bytes for derived data. Zero disables allocation.
    pub budget: usize,
}

impl ResidentOptions {
    /// Enable every optional resident accelerator and prepared token caching
    /// within the supplied byte budget.
    #[must_use]
    pub fn all(budget: usize) -> Self {
        Self {
            engines: capabilities()
                .into_iter()
                .skip(1)
                .map(|cap| cap.engine)
                .collect(),
            trigram_fields: Vec::new(),
            prepare: true,
            budget,
        }
    }
    /// Enable a caller-selected subset of resident engines within the supplied
    /// byte budget.
    #[must_use]
    pub fn with_engines(engines: impl Into<Vec<Engine>>, budget: usize) -> Self {
        Self {
            engines: engines.into(),
            trigram_fields: Vec::new(),
            prepare: false,
            budget,
        }
    }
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
    /// Chunk traversal mode, or mixed for multiple modes.
    pub strategy: &'static str,
    /// Upper bound on rows sent to the verifier across chunks.
    pub estimated_rows: usize,
    /// Positions inspected while combining and traversing dense masks.
    pub mask_positions_examined: usize,
    /// Local predicate matches before scope and scoring in indexed chunks.
    pub filter_rows: usize,
    /// Sparse intersections seeded from predicate postings.
    pub filter_first_chunks: usize,
    /// Sparse intersections seeded from lexical postings.
    pub lexical_first_chunks: usize,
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
    /// Live scratch bytes offloaded to disk in the attached [`crate::OffloadPool`].
    pub offload_bytes: u64,
    /// Cumulative derived chunks offloaded to scratch storage.
    pub offloads: u64,
    /// Cumulative derived chunk reloads from scratch storage.
    pub reloads: u64,
    /// Cumulative fallback-to-scan events caused by offload quota or I/O errors.
    pub offload_fallbacks: u64,
}

#[derive(Default)]
pub(super) struct Acceleration {
    pool: Option<Arc<MemoryBudget>>,
    offload: Option<Arc<crate::OffloadPool>>,
    options: ResidentOptions,
    reused: usize,
    chunks: Vec<Option<Arc<Derived>>>,
    spilled: Vec<Option<Arc<crate::SpillHandle>>>,
    offloads: std::sync::atomic::AtomicU64,
    reloads: std::sync::atomic::AtomicU64,
    offload_fallbacks: std::sync::atomic::AtomicU64,
    bytes: usize,
}
impl Acceleration {
    fn lexical(&self) -> bool {
        self.options
            .engines
            .iter()
            .any(|e| matches!(e, Engine::Trigram | Engine::Terms))
    }

    pub(super) const fn enabled(&self) -> bool {
        self.options.prepare || !self.options.engines.is_empty()
    }
}

// Hash collisions can only admit extra candidates. Never use hashes to
// exclude rows under NOT, or to decide final eligibility.
#[derive(Default)]
struct Derived {
    dictionary: terms::Dictionary,
    field_count: usize,
    hash: codec::SeededHash,
    lists: HashMap<u64, Vec<u16>>,
    columns: HashMap<String, predicates::Column>,
    prepared: Vec<Vec<Option<Prepared>>>,
    charge_guard: Option<crate::memory::Charge>,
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
    fn grams(&mut self, field: usize, text: &str, row: u16, left: usize) -> Option<()> {
        for gram in text.as_bytes().windows(3) {
            self.post(self.hash.hash_one((field, gram)), row, left)?;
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
        let mut derived = Self {
            field_count: options.trigram_fields.len(),
            ..Self::default()
        };
        derived.charge(size_of::<Self>(), left)?;
        let terms = Engine::Terms.compiled() && options.engines.contains(&Engine::Terms);
        let grams = Engine::Trigram.compiled() && options.engines.contains(&Engine::Trigram);
        for i in 0..c.rows.len() {
            if i % 64 == 0 && cancel() {
                return None;
            }
            let row = c.row(i);
            let pos = u16::try_from(i).ok()?;
            if Engine::Equality.compiled() && options.engines.contains(&Engine::Equality) {
                derived.index_fields(row, w, pos, c.rows.len(), left)?;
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
            if grams || terms || options.prepare {
                for (index, (key, weight)) in w.fields.iter().enumerate() {
                    let raw = if key == "text" {
                        Some(row.text)
                    } else {
                        row.attrs.fields.get(key).map(String::as_str)
                    };
                    let mut data = None;
                    if *weight > 0.
                        && let Some(raw) = raw
                    {
                        let field = if derived.field_count == 0 {
                            Some(0)
                        } else {
                            options.trigram_fields.iter().position(|v| v == key)
                        };
                        // Unindexed values may satisfy any positive term.
                        if grams && field.is_none() && !raw.is_empty() {
                            derived.post(derived.hash.hash_one("uncovered"), pos, left)?;
                        }
                        if let Some(a) = w
                            .policy
                            .as_ref()
                            .and_then(|p| p.get(key))
                            .and_then(|f| f.analyser)
                        {
                            let analysed = Prepared::new(a, raw);
                            if terms {
                                for t in analysed.tokens() {
                                    derived.token(index, &t.term, pos, left)?;
                                }
                            }
                            if grams && let Some(field) = field {
                                for token in analysed.tokens() {
                                    derived.grams(field, &token.term, pos, left)?;
                                }
                            }
                            if options.prepare {
                                derived.charge(analysed.bytes(), left)?;
                                data = Some(analysed);
                            }
                        } else {
                            if terms {
                                derived.uncovered(pos, left)?;
                            }
                            if grams && let Some(field) = field {
                                derived.grams(field, raw, pos, left)?;
                            }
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
    fn list(&self, key: u64) -> &[u16] {
        self.lists.get(&key).map_or(&[], Vec::as_slice)
    }

    fn lexical(&self, groups: &[Vec<Vec<&str>>]) -> Restriction<'_> {
        let mut branches = Vec::new();
        for group in groups {
            let mut terms = Vec::new();
            for choices in group {
                if choices.iter().any(|s| s.len() < 3) {
                    continue;
                }
                let mut alternatives = Vec::new();
                if self.field_count > 0 {
                    alternatives.push(Restriction::List(
                        self.list(self.hash.hash_one("uncovered")),
                    ));
                    for field in 0..self.field_count {
                        for choice in choices {
                            // Bound planning for long fragments. Verification still checks all bytes.
                            let grams = choice
                                .as_bytes()
                                .windows(3)
                                .take(16)
                                .map(|g| {
                                    Restriction::List(self.list(self.hash.hash_one((field, g))))
                                })
                                .collect();
                            alternatives.push(Restriction::combine(grams, false));
                        }
                    }
                    terms.push(Restriction::combine(alternatives, true));
                    continue;
                }
                for choice in choices {
                    // A rarest gram suffices. Whole terms and positions are
                    // still verified against the original fields.
                    let list = choice
                        .as_bytes()
                        .windows(3)
                        .map(|g| self.list(self.hash.hash_one((0usize, g))))
                        .min_by_key(|l| l.len())
                        .unwrap_or_default();
                    if !alternatives
                        .iter()
                        .any(|r| matches!(r, Restriction::List(other) if std::ptr::eq(*other,list)))
                    {
                        alternatives.push(Restriction::List(list));
                    }
                }
                terms.push(Restriction::combine(alternatives, true));
            }
            branches.push(Restriction::combine(terms, false));
        }
        Restriction::combine(branches, true)
    }
}

enum Restriction<'a> {
    List(&'a [u16]),
    Owned(Vec<u16>),
    Group {
        children: Vec<Self>,
        union: bool,
        estimate: usize,
    },
}

impl Restriction<'_> {
    fn combine(mut children: Vec<Self>, union: bool) -> Self {
        if children.len() == 1 {
            return children.remove(0);
        }
        let estimate = if union {
            children.iter().map(Self::estimate).sum()
        } else {
            children.sort_unstable_by_key(Self::estimate);
            children.first().map_or(usize::MAX, Self::estimate)
        };
        Self::Group {
            children,
            union,
            estimate,
        }
    }

    const fn estimate(&self) -> usize {
        match self {
            Self::List(ids) => ids.len(),
            Self::Owned(ids) => ids.len(),
            Self::Group { estimate, .. } => *estimate,
        }
    }

    fn contains(&self, id: u16, reads: &mut usize) -> bool {
        match self {
            Self::Owned(ids) => Restriction::List(ids).contains(id, reads),
            Self::List(ids) => ids
                .binary_search_by(|v| {
                    *reads += 1;
                    v.cmp(&id)
                })
                .is_ok(),
            Self::Group {
                children,
                union: true,
                ..
            } => children.iter().any(|c| c.contains(id, reads)),
            Self::Group { children, .. } => children.iter().all(|c| c.contains(id, reads)),
        }
    }

    fn sparse(
        &self,
        reads: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<std::borrow::Cow<'_, [u16]>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(match self {
            Self::Owned(ids) => {
                *reads += ids.len();
                std::borrow::Cow::Borrowed(ids.as_slice())
            }
            Self::List(ids) => {
                *reads += ids.len();
                std::borrow::Cow::Borrowed(ids)
            }
            Self::Group {
                children,
                union: true,
                estimate,
            } => {
                let mut ids = Vec::with_capacity(*estimate);
                for child in children {
                    ids.extend_from_slice(&child.sparse(reads, cancel)?);
                }
                ids.sort_unstable();
                ids.dedup();
                ids.into()
            }
            Self::Group { children, .. } => {
                let source = children[0].sparse(reads, cancel)?;
                let mut ids = Vec::with_capacity(source.len());
                for (i, &id) in source.iter().enumerate() {
                    if i % 64 == 0 && cancel() {
                        return Err(Error::Cancelled);
                    }
                    if children[1..].iter().all(|c| c.contains(id, reads)) {
                        ids.push(id);
                    }
                }
                ids.into()
            }
        })
    }

    fn dense(
        &self,
        n: usize,
        reads: &mut usize,
        positions: &mut usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<bool>, Error> {
        if cancel() {
            return Err(Error::Cancelled);
        }
        Ok(match self {
            Self::Owned(ids) => Restriction::List(ids).dense(n, reads, positions, cancel)?,
            Self::List(ids) => {
                let mut bits = vec![false; n];
                *reads += ids.len();
                for (index, &id) in ids.iter().enumerate() {
                    if index % 64 == 0 && cancel() {
                        return Err(Error::Cancelled);
                    }
                    bits[usize::from(id)] = true;
                }
                bits
            }
            Self::Group {
                children, union, ..
            } => {
                let mut bits = children[0].dense(n, reads, positions, cancel)?;
                for child in &children[1..] {
                    let other = child.dense(n, reads, positions, cancel)?;
                    *positions += n;
                    for (a, b) in bits.iter_mut().zip(other) {
                        *a = if *union { *a || b } else { *a && b };
                    }
                }
                bits
            }
        })
    }
}

struct ChunkPlan<'a> {
    restriction: Option<Restriction<'a>>,
    strategy: &'static str,
}

impl<'a> ChunkPlan<'a> {
    fn new(
        data: Option<&'a Derived>,
        n: usize,
        engines: &[Engine],
        groups: &[Vec<Vec<&str>>],
        q: &Request,
        selection: &Selection,
        stats: Option<&mut Diagnostics>,
    ) -> Self {
        let mut restrictions = Vec::new();
        let mut predicate = None;
        if let Some(d) = data {
            for engine in engines {
                if !engine.compiled() {
                    continue;
                }
                match engine {
                    Engine::Trigram => restrictions.push(d.lexical(groups)),
                    Engine::Terms => restrictions.extend(d.dictionary.candidates(groups)),
                    Engine::Equality => {
                        let filter = d.filter(&q.filter, n);
                        predicate = Some((restrictions.len(), filter.estimate()));
                        restrictions.push(filter);
                    }
                    Engine::Scan => {}
                }
            }
        }
        let filter_leads = predicate
            .is_some_and(|(i, count)| restrictions[..i].iter().all(|r| r.estimate() > count));
        let restriction =
            (!restrictions.is_empty()).then(|| Restriction::combine(restrictions, selection.union));
        let estimate = restriction.as_ref().map_or(n, Restriction::estimate).min(n);
        let broad = restriction.is_some() && selection.engines.is_empty() && estimate * 4 >= n * 3;
        let strategy = if restriction.is_none() || broad {
            "scan"
        } else if estimate * 4 <= n {
            "sparse"
        } else {
            "dense"
        };
        if let Some(d) = stats {
            if let Some((_, count)) = predicate {
                d.filter_rows += count;
                if strategy == "sparse" && engines.len() > 1 && !selection.union {
                    if count == estimate && filter_leads {
                        d.filter_first_chunks += 1;
                    } else {
                        d.lexical_first_chunks += 1;
                    }
                }
            }
            d.strategy = match d.strategy {
                "" => strategy,
                s if s == strategy => s,
                _ => "mixed",
            };
            d.estimated_rows += if strategy == "scan" { n } else { estimate };
            if broad && !d.fallback.contains(&"broad") {
                d.fallback.push("broad");
            }
            let applied = if strategy == "scan" {
                &[Engine::Scan][..]
            } else {
                engines
            };
            for &engine in applied {
                if !d.engines.contains(&engine) {
                    d.engines.push(engine);
                }
            }
        }
        Self {
            restriction: restriction.filter(|_| !broad),
            strategy,
        }
    }
}
fn validate(engines: &[Engine]) -> Result<(), Error> {
    if engines.iter().any(|e| !e.compiled()) {
        return Err(Error::Unavailable);
    }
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
        if !options.trigram_fields.is_empty()
            && (!options.engines.contains(&Engine::Trigram)
                || options.trigram_fields.len() > 16
                || options.trigram_fields.iter().enumerate().any(|(i, f)| {
                    !self.weights.fields.contains_key(f) || options.trigram_fields[..i].contains(f)
                }))
        {
            return Err(Error::Invalid);
        }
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
    pub(super) fn rebuild(
        &mut self,
        prior: &Self,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        self.build_acceleration(prior, prior.acceleration.options.clone(), cancel)
    }
    fn build_acceleration(
        &mut self,
        prior: &Self,
        options: ResidentOptions,
        cancel: &impl Fn() -> bool,
    ) -> Result<(), Error> {
        let old = &prior.acceleration;
        let mut next = Acceleration {
            pool: old.pool.clone(),
            offload: old.offload.clone(),
            options,
            ..Default::default()
        };
        if next.enabled() {
            let mut reuse = HashMap::new();
            let mut reuse_spill = HashMap::new();
            if old.options == next.options && self.weights == prior.weights {
                for (i, part) in prior.parts.iter().enumerate() {
                    if let Some(data) = old.chunks.get(i).and_then(Option::as_ref) {
                        reuse.insert(Arc::as_ptr(&part.chunk), data);
                    }
                    if let Some(handle) = old.spilled.get(i).and_then(Option::as_ref) {
                        reuse_spill.insert(Arc::as_ptr(&part.chunk), handle);
                    }
                }
            }
            for part in self.parts.iter() {
                let left = next.options.budget.saturating_sub(next.bytes);
                let mut aborted = false;
                let data = if left > 0 {
                    reuse
                        .get(&Arc::as_ptr(&part.chunk))
                        .filter(|d| d.bytes <= left)
                        .map(|d| {
                            next.reused += 1;
                            Arc::clone(d)
                        })
                        .or_else(|| {
                            memory::build(next.pool.as_ref(), left, |limit| {
                                Derived::build(
                                    &part.chunk,
                                    &self.weights,
                                    &next.options,
                                    limit,
                                    &mut || {
                                        aborted = cancel();
                                        aborted
                                    },
                                )
                            })
                        })
                } else {
                    None
                };
                if aborted {
                    return Err(Error::Cancelled);
                }
                let mut spill = None;
                if let Some(d) = &data {
                    next.bytes += d.bytes;
                } else if let Some(offload) = next.offload.as_ref().filter(|p| p.limit() > 0) {
                    if let Some(existing) = reuse_spill.get(&Arc::as_ptr(&part.chunk)) {
                        next.reused += 1;
                        spill = Some(Arc::clone(existing));
                    } else if let Some(temp) = Derived::build(
                        &part.chunk,
                        &self.weights,
                        &next.options,
                        64 << 20,
                        &mut || {
                            aborted = cancel();
                            aborted
                        },
                    ) {
                        if aborted {
                            return Err(Error::Cancelled);
                        }
                        if let Ok(encoded) = codec::encode(&temp)
                            && let Ok(handle) = offload.write_until(&encoded, cancel)
                        {
                            next.offloads
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            spill = Some(handle);
                        } else {
                            if cancel() {
                                return Err(Error::Cancelled);
                            }
                            next.offload_fallbacks
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    } else if aborted {
                        return Err(Error::Cancelled);
                    }
                }
                next.chunks.push(data);
                next.spilled.push(spill);
            }
        }
        if cancel() {
            return Err(Error::Cancelled);
        }
        self.acceleration = Arc::new(next);
        Ok(())
    }
}

// The verifier allows at most two scalar edits to a token prefix. At
// least one of three disjoint triples therefore survives. A short spelling
// makes its entire alternative optional. Never drop just that spelling.
fn restrictions<'a>(plan: &'a Plan, q: &Request) -> Vec<Vec<Vec<&'a str>>> {
    let mut groups = plan.restrictions();
    if q.fuzzy {
        for group in &mut groups {
            for choices in group.iter_mut() {
                let mut grams = Vec::new();
                for word in choices.iter() {
                    let mut chars = word.char_indices();
                    let mut start = 0;
                    for _ in 0..3 {
                        let Some((offset, ch)) = chars.nth(2) else {
                            grams.clear();
                            break;
                        };
                        let end = offset + ch.len_utf8();
                        grams.push(&word[start..end]);
                        start = end;
                    }
                    if grams.is_empty() {
                        break;
                    }
                }
                grams.sort_unstable();
                grams.dedup();
                *choices = grams;
            }
            group.retain(|choices| !choices.is_empty());
        }
    }
    groups
}

fn elapsed(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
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
        let groups = restrictions(&plan, q);
        let engines = self.resolve(q, selection, &plan, &groups, Some(&mut diagnostics))?;
        for (index, part) in self.parts.iter().enumerate() {
            ChunkPlan::new(
                self.acceleration
                    .chunks
                    .get(index)
                    .and_then(Option::as_deref),
                part.chunk.rows.len(),
                &engines,
                &groups,
                q,
                selection,
                Some(&mut diagnostics),
            );
        }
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
                offload_bytes: self.acceleration.offload.as_ref().map_or(0, |p| p.used()),
                offloads: self
                    .acceleration
                    .offloads
                    .load(std::sync::atomic::Ordering::Relaxed),
                reloads: self
                    .acceleration
                    .reloads
                    .load(std::sync::atomic::Ordering::Relaxed),
                offload_fallbacks: self
                    .acceleration
                    .offload_fallbacks
                    .load(std::sync::atomic::Ordering::Relaxed),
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
            d.reloads = self
                .acceleration
                .reloads
                .load(std::sync::atomic::Ordering::Relaxed);
            d.offload_fallbacks = self
                .acceleration
                .offload_fallbacks
                .load(std::sync::atomic::Ordering::Relaxed);
        }
        Ok(results)
    }

    fn resolve(
        &self,
        q: &Request,
        selection: &Selection,
        plan: &Plan,
        groups: &[Vec<Vec<&str>>],
        mut stats: Option<&mut Diagnostics>,
    ) -> Result<Vec<Engine>, Error> {
        let raw_match = plan.requires_raw_match();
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
            } else if matches!(engine, Engine::Trigram | Engine::Terms) && q.vector.is_some() {
                Some("hybrid")
            } else if matches!(engine, Engine::Trigram | Engine::Terms)
                && (q.subsequence
                    || (q.fuzzy && engine == Engine::Terms)
                    || q.analyser.is_some()
                    || (q.syntax && self.weights.policy.is_some() && raw_match))
            {
                Some("analysis")
            } else if engine == Engine::Trigram
                && groups
                    .iter()
                    .any(|g| !g.iter().any(|v| v.iter().all(|s| s.len() >= 3)))
            {
                Some("short_or_optional")
            } else if engine == Engine::Terms
                && (raw_match || groups.is_empty() || groups.iter().any(Vec::is_empty))
            {
                Some("analysis")
            } else if engine == Engine::Equality && matches!(q.filter, Filter::AnyRecord) {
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
                if self.acceleration.chunks.iter().any(Option::is_some)
                    || self.acceleration.spilled.iter().any(Option::is_some)
                {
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
            if self.parts.is_empty() {
                d.strategy = "scan";
                d.engines = if used.is_empty() {
                    vec![Engine::Scan]
                } else {
                    used.clone()
                };
            }
        }
        Ok(used)
    }

    fn reload_spilled(
        &self,
        selection: &Selection,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<Option<Derived>>, Error> {
        let mut out = Vec::with_capacity(self.parts.len());
        if selection.engines.contains(&Engine::Scan) || self.acceleration.spilled.is_empty() {
            return Ok(out);
        }
        for index in 0..self.parts.len() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let hot = self
                .acceleration
                .chunks
                .get(index)
                .is_some_and(Option::is_some);
            let loaded = if hot {
                None
            } else if let Some(handle) = self
                .acceleration
                .spilled
                .get(index)
                .and_then(Option::as_ref)
            {
                match handle
                    .read_until(cancel)
                    .and_then(|raw| codec::decode(&raw))
                {
                    Ok(d) => {
                        self.acceleration
                            .reloads
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        Some(d)
                    }
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => {
                        self.acceleration
                            .offload_fallbacks
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        None
                    }
                }
            } else {
                None
            };
            out.push(loaded);
        }
        Ok(out)
    }

    fn chunk_data<'a>(
        &'a self,
        index: usize,
        reloaded: &'a [Option<Derived>],
        selection: &Selection,
    ) -> Option<&'a Derived> {
        if selection.engines.contains(&Engine::Scan) {
            return None;
        }
        self.acceleration
            .chunks
            .get(index)
            .and_then(Option::as_deref)
            .or_else(|| reloaded.get(index).and_then(Option::as_ref))
    }

    pub(super) fn execute(
        &self,
        q: &Request,
        plan: &Plan,
        selection: &Selection,
        mut stats: Option<&mut Diagnostics>,
        cancel: &impl Fn() -> bool,
    ) -> Result<Results, Error> {
        let groups = if self.acceleration.lexical() {
            restrictions(plan, q)
        } else {
            Vec::new()
        };
        let engines = self.resolve(q, selection, plan, &groups, stats.as_deref_mut())?;
        let mut candidates = Vec::new();
        let mut reads = 0;
        let reloaded_chunks = self.reload_spilled(selection, cancel)?;
        for (index, part) in self.parts.iter().enumerate() {
            if cancel() {
                return Err(Error::Cancelled);
            }
            let c = &part.chunk;
            let n = c.rows.len();
            let data = self.chunk_data(index, &reloaded_chunks, selection);
            let chunk = ChunkPlan::new(
                data,
                n,
                &engines,
                &groups,
                q,
                selection,
                stats.as_deref_mut(),
            );
            let mut ids = std::borrow::Cow::Borrowed(&[][..]);
            let mut mask = None;
            let mut positions = 0;
            if let Some(r) = &chunk.restriction {
                if chunk.strategy == "sparse" {
                    ids = r.sparse(&mut reads, cancel)?;
                } else {
                    mask = Some(r.dense(n, &mut reads, &mut positions, cancel)?);
                    positions += n;
                }
            }
            if let Some(d) = &mut stats {
                d.mask_positions_examined += positions;
            }
            let range = if chunk.strategy == "sparse" {
                0..0
            } else {
                0..n
            };
            let rows = ids
                .iter()
                .copied()
                .map(usize::from)
                .chain(range.filter(|&i| mask.as_ref().is_none_or(|m| m[i])));
            let start = stats.as_ref().map(|_| Instant::now());
            let mut skipped = true;
            for i in rows {
                skipped = false;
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
                d.chunks_skipped += usize::from(skipped);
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

#[cfg(all(test, feature = "trigram"))]
mod cold_start;
