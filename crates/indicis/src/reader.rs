mod bm25f;
mod pages;
mod residency;
mod streaming;
use residency::{Objects, Payload};
pub use residency::{StaticCacheOptions, StaticCacheStats, StaticResidency, StaticSnapshot};
mod compact;
use compact::Column;
use std::sync::Arc;
mod plans;
use crate::composition::Candidate;
use plans::Publication;
mod writer;
use crate::{Analyser, Error, analysis::fuzzy};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    io::{self, Read},
};
pub use writer::*;
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
struct Manifest {
    v: u32,
    #[serde(rename = "analyzer")]
    analyser: String,
    bm25: Params,
    #[serde(rename = "docCount")]
    count: u32,
    avgdl: f64,
    docs: Map<String, Doc>,
    shards: Vec<Shard>,
    #[serde(default)]
    trigrams: Vec<Shard>,
}
#[derive(Serialize, Deserialize)]
struct Params {
    k1: f64,
    b: f64,
}
#[derive(Serialize, Deserialize)]
struct Doc {
    len: u32,
    frag: String,
}
#[derive(Serialize, Deserialize)]
struct Shard {
    lo: char,
    hi: char,
    file: String,
}
/// V1 result metadata, fetched only for the requested page.
#[derive(Clone, Serialize, Deserialize)]
pub struct Card {
    /// Display label.
    pub title: String,
    /// Untrusted destination.
    pub url: String,
    /// Precomputed snippet.
    pub excerpt: String,
    /// Optional public body for query-aware snippets, capped by the publisher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional attributes.
    #[serde(default)]
    pub meta: Map<String, String>,
}
/// A scored static search match.
#[derive(Serialize)]
pub struct Match {
    /// Document key.
    pub id: String,
    /// Score within the selected search plan.
    pub score: f64,
    /// Display metadata.
    pub card: Card,
}
/// Lazy v1 through v5 static reader over caller-owned, confined object access.
pub struct Reader<F> {
    get: F,
    publication: Arc<Publication>,
    retained: Option<Arc<std::sync::Mutex<Objects>>>,
    analyser: Analyser,
    eager: Option<Box<Loaded>>,
}

#[derive(Default)]
struct Loaded {
    lengths: Map<String, Arc<Vec<u32>>>,
    fragments: Option<Arc<Vec<String>>>,
    lex: Map<String, Arc<Postings>>,
    tri: Map<String, Arc<Trigrams>>,
    cards: Map<String, Card>,
}

/// An immutable reader that owns all decoded objects.
pub type LoadedReader = Reader<fn(&str) -> io::Result<io::Empty>>;

fn valid_manifest(name: &str) -> bool {
    safe(name)
        && !name.contains('/')
        && name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("json"))
}
fn safe(name: &str) -> bool {
    name.len() <= 512
        && name.split('/').all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}
fn parse<T: DeserializeOwned>(r: impl Read, budget: &mut u64) -> Result<T, Error> {
    let mut buf = Zeroizing::new(Vec::new());
    let max = (*budget).min(16 << 20);
    r.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(|_| Error::Invalid)?;
    if buf.len() as u64 > max {
        return Err(Error::Limit);
    }
    *budget -= buf.len() as u64;
    serde_json::from_slice(&buf).map_err(|_| Error::Invalid)
}
fn shard(shards: &[Shard], c: char) -> Option<&str> {
    shards
        .get(shards.partition_point(|s| s.hi < c))
        .filter(|s| s.lo <= c)
        .map(|s| s.file.as_str())
}
type Trigrams = Map<String, Vec<String>>;
type Postings = Map<String, Vec<(String, u32)>>;
struct Cache<'a, F> {
    reader: &'a Reader<F>,
    pages: Map<usize, Arc<pages::Input>>,
    lengths: Map<String, Arc<Vec<u32>>>,
    budget: u64,
    lex: Map<String, Arc<Postings>>,
    tri: Map<String, Arc<Trigrams>>,
}
impl<F, R> Cache<'_, F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    // Every engine in a query uses the same tokens and typo policy.
    fn page_input(
        &mut self,
        slot: usize,
        terms: &[&str],
        typos: bool,
    ) -> Result<Arc<pages::Input>, Error> {
        if let Some(input) = self.pages.get(&slot) {
            return Ok(Arc::clone(input));
        }
        let pages = self
            .reader
            .publication
            .pages
            .as_ref()
            .and_then(|v| v.get(slot))
            .ok_or(Error::Invalid)?;
        let input = Arc::new(
            self.reader
                .page_matches(pages, terms, typos, &mut self.budget)?,
        );
        self.pages.insert(slot, Arc::clone(&input));
        Ok(input)
    }

    fn terms(&mut self, m: &Manifest, t: &str) -> Result<Option<&Postings>, Error> {
        let Some(path) = shard(&m.shards, t.chars().next().ok_or(Error::Invalid)?) else {
            return Ok(None);
        };
        if let Some(index) = &self.reader.eager {
            return Ok(index.lex.get(path).map(AsRef::as_ref));
        }
        if !self.lex.contains_key(path) {
            let data = self.reader.load(path, &mut self.budget)?;
            self.lex.insert(path.into(), data);
        }
        Ok(self.lex.get(path).map(AsRef::as_ref))
    }
    fn expand(
        &mut self,
        m: &Manifest,
        q: &str,
        typos: bool,
        matched: &mut Set<String>,
    ) -> Result<(), Error> {
        let mut found = false;
        if let Some(terms) = self.terms(m, q)? {
            for (t, _) in terms
                .range::<str, _>((std::ops::Bound::Included(q), std::ops::Bound::Unbounded))
                .take_while(|(t, _)| t.starts_with(q))
            {
                matched.insert(t.clone());
                found = true;
            }
        }
        if found || !typos || m.trigrams.is_empty() {
            return Ok(());
        }
        let padded = Zeroizing::new(
            std::iter::once('$')
                .chain(q.chars())
                .chain(['$'])
                .collect::<Vec<_>>(),
        );
        let mut seen = Set::new();
        for gram in padded.windows(3) {
            let Some(path) = shard(&m.trigrams, gram[0]) else {
                continue;
            };
            if self.reader.eager.is_none() && !self.tri.contains_key(path) {
                let data = self.reader.load(path, &mut self.budget)?;
                self.tri.insert(path.into(), data);
            }
            let key = Zeroizing::new(gram.iter().collect::<String>());
            let tri = self
                .reader
                .eager
                .as_ref()
                .map_or(&self.tri, |index| &index.tri);
            if let Some(terms) = tri[path].get(key.as_str()) {
                for t in terms {
                    if seen.insert(t.clone()) {
                        if seen.len() > 10_000 {
                            return Err(Error::Limit);
                        }
                        if fuzzy(q, t) {
                            matched.insert(t.clone());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
impl<F, R> Reader<F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    /// Read the manifest. The callback must confine reads to a trusted root, including symlinks.
    /// # Errors
    /// Rejects unsupported versions, unsafe object keys and invalid ranges.
    pub fn open(get: F) -> Result<Self, Error> {
        Self::open_manifest(get, "manifest.json")
    }
    /// Open a named deployment using the same confined object callback as [`Self::open`].
    /// # Errors
    /// Rejects unsafe manifest names and invalid publications.
    pub fn open_manifest(get: F, name: &str) -> Result<Self, Error> {
        if !valid_manifest(name) {
            return Err(Error::Invalid);
        }
        let data = parse(get(name).map_err(|_| Error::Unavailable)?, &mut (16 << 20))?;
        let (publication, analyser) = Publication::parse(data)?;
        Ok(Self {
            get,
            publication: Arc::new(publication),
            retained: None,
            analyser,
            eager: None,
        })
    }

    /// Number of documents in the shared collection.
    pub fn document_count(&self) -> u32 {
        self.publication.indexes[0].count
    }

    fn lengths(
        &self,
        slot: usize,
        cache: &mut Map<String, Arc<Vec<u32>>>,
        budget: &mut u64,
    ) -> Result<Option<Arc<Vec<u32>>>, Error> {
        let Some(layout) = &self.publication.layout else {
            return Ok(None);
        };
        let column = &layout.lengths[slot];
        if let Column::External(path) = column {
            if let Some(rows) = cache
                .get(path)
                .or_else(|| self.eager.as_ref()?.lengths.get(path))
            {
                return Ok(Some(Arc::clone(rows)));
            }
            let rows = column.resolve(
                layout.ordinals.len(),
                |_| true,
                |name| self.load(name, budget),
            )?;
            cache.insert(path.clone(), Arc::clone(&rows));
            return Ok(Some(rows));
        }
        column
            .resolve(
                layout.ordinals.len(),
                |_| true,
                |name| self.load(name, budget),
            )
            .map(Some)
    }

    fn fragments(&self, budget: &mut u64) -> Result<Option<Arc<Vec<String>>>, Error> {
        let Some(layout) = &self.publication.layout else {
            return Ok(None);
        };
        if let Some(loaded) = &self.eager {
            return Ok(loaded.fragments.clone());
        }
        layout
            .fragments
            .resolve(
                layout.ordinals.len(),
                |s| safe(s),
                |path| self.load(path, budget),
            )
            .map(Some)
    }

    fn length(&self, m: &Manifest, id: &str, lengths: Option<&Vec<u32>>) -> Result<u32, Error> {
        match (&self.publication.layout, lengths) {
            (Some(layout), Some(rows)) => Ok(rows[layout.ordinal(id)?]),
            _ => m.docs.get(id).map(|d| d.len).ok_or(Error::Invalid),
        }
    }

    /// Decode all objects and detach from the source filesystem.
    /// # Errors
    /// Rejects missing or invalid objects and excessive decoded input.
    pub fn into_eager(self) -> Result<LoadedReader, Error> {
        #[derive(Deserialize)]
        struct Fragment {
            #[serde(flatten)]
            card: Card,
            #[serde(default)]
            passages: Option<String>,
        }
        #[derive(Deserialize)]
        struct Entry {
            file: String,
        }
        if self.publication.pages.is_some() {
            return Err(Error::Unavailable);
        }
        let mut index = Loaded::default();
        let mut budget = 256 << 20;
        for (slot, m) in self.publication.indexes.iter().enumerate() {
            let lengths = self.lengths(slot, &mut index.lengths, &mut budget)?;
            for s in &m.shards {
                if !index.lex.contains_key(&s.file) {
                    index
                        .lex
                        .insert(s.file.clone(), self.load(&s.file, &mut budget)?);
                }

                let data = &index.lex[&s.file];
                for (id, n) in data.values().flatten() {
                    if *n == 0 || *n > self.length(m, id, lengths.as_deref())? {
                        return Err(Error::Invalid);
                    }
                }
            }
            for s in &m.trigrams {
                if !index.tri.contains_key(&s.file) {
                    index
                        .tri
                        .insert(s.file.clone(), self.load(&s.file, &mut budget)?);
                }
            }
        }
        // The host caches the bytes for re-publication. Visit each referenced
        // object once, under the same path and aggregate limits as the cards.
        let mut directories = Set::new();
        let mut texts = Set::new();
        index.fragments = self.fragments(&mut budget)?;
        let paths = self.publication.indexes[0]
            .docs
            .values()
            .map(|d| &d.frag)
            .chain(index.fragments.iter().flat_map(|v| v.iter()));
        for path in paths {
            if !index.cards.contains_key(path) {
                let Fragment { card, passages } = parse(
                    (self.get)(path).map_err(|_| Error::Unavailable)?,
                    &mut budget,
                )?;
                index.cards.insert(path.clone(), card);
                if let Some(path) = passages {
                    if !safe(&path) || !path.starts_with("passage/") {
                        return Err(Error::Invalid);
                    }
                    if directories.insert(path.clone()) {
                        let entries: Vec<Entry> = parse(
                            (self.get)(&path).map_err(|_| Error::Unavailable)?,
                            &mut budget,
                        )?;
                        for entry in entries {
                            if !safe(&entry.file) || !entry.file.starts_with("passage/") {
                                return Err(Error::Invalid);
                            }
                            if texts.insert(entry.file.clone()) {
                                let _: String = parse(
                                    (self.get)(&entry.file).map_err(|_| Error::Unavailable)?,
                                    &mut budget,
                                )?;
                            }
                        }
                    }
                }
            }
        }
        Ok(Reader {
            get: |_| Err(io::ErrorKind::NotFound.into()),
            publication: self.publication,
            retained: None,
            analyser: self.analyser,
            eager: Some(Box::new(index)),
        })
    }
    fn load<T: DeserializeOwned + Payload>(
        &self,
        path: &str,
        budget: &mut u64,
    ) -> Result<Arc<T>, Error> {
        let read = |remaining: &mut u64| {
            let r = (self.get)(path).map_err(|_| Error::Unavailable)?;
            parse(GzDecoder::new(r.take(16 << 20)), remaining)
        };
        if let Some(cache) = &self.retained {
            Objects::load(cache, path, budget, read)
        } else {
            read(budget).map(Arc::new)
        }
    }
    fn query_tokens(&self, q: &str) -> Result<Vec<crate::Token>, Error> {
        if q.len() > 4096 {
            return Err(Error::Limit);
        }
        let tokens = self.analyser.tokens(q);
        if tokens.len() > 64 || tokens.iter().any(|t| t.term.chars().count() > 128) {
            return Err(Error::Limit);
        }
        Ok(tokens)
    }

    /// Initial posting paths in query order for optional host-side prefetch.
    /// Performs no I/O and omits typo and result objects.
    /// # Errors
    /// Rejects queries exceeding the search token budget.
    pub fn posting_files(&self, q: &str) -> Result<Vec<&str>, Error> {
        self.posting_files_for_plan(q, "default")
    }

    /// Initial posting paths for every projection used by a named plan.
    /// # Errors
    /// Rejects unknown plans and excessive queries.
    pub fn posting_files_for_plan(&self, q: &str, plan: &str) -> Result<Vec<&str>, Error> {
        let mut paths = Vec::new();
        let indexes = self.publication.routes(plan)?;
        let tokens = self.query_tokens(q)?;
        for token in tokens {
            for &slot in &indexes {
                let path = self.publication.pages.as_ref().map_or_else(
                    || {
                        token
                            .term
                            .chars()
                            .next()
                            .and_then(|c| shard(&self.publication.indexes[slot].shards, c))
                    },
                    |pages| pages[slot].terms.as_ref().map(|t| t.file.as_str()),
                );
                if let Some(path) = path
                    && !paths.contains(&path)
                {
                    paths.push(path);
                }
            }
        }
        Ok(paths)
    }

    /// Match the default plan with optional per-token typo fallback.
    /// # Errors
    /// Rejects corrupt or missing objects and queries exceeding the read or token budget.
    pub fn search(&self, q: &str, limit: usize, typos: bool) -> Result<Vec<Match>, Error> {
        self.search_plan(q, limit, typos, "default")
    }

    /// Execute a named plan with typo fallback when available. Zero returns all hits.
    /// # Errors
    /// Rejects unknown plans, corrupt objects and excessive queries.
    pub fn query(&self, q: &str, limit: usize, plan: &str) -> Result<Vec<Match>, Error> {
        self.search_plan(q, limit, true, plan)
    }

    /// Execute a named plan with explicit control over typo fallback.
    /// # Errors
    /// Rejects unknown plans, corrupt objects and excessive queries.
    pub fn search_plan(
        &self,
        q: &str,
        limit: usize,
        typos: bool,
        plan: &str,
    ) -> Result<Vec<Match>, Error> {
        let tokens = self.query_tokens(q)?;
        self.execute(
            tokens.iter().map(|t| t.term.as_str()),
            limit,
            typos,
            plan,
            &[],
        )
    }

    /// Require all exact metadata matches before scoring and fusion. Statistics
    /// remain collection-wide. Missing values never match, even an empty string.
    /// # Errors
    /// Rejects empty predicates, unindexed fields and ordinary query errors.
    pub fn query_equal(
        &self,
        q: &str,
        limit: usize,
        plan: &str,
        equality: &Map<String, String>,
    ) -> Result<Vec<Match>, Error> {
        if equality.is_empty() || equality.len() > self.publication.equality.len() {
            return Err(Error::Invalid);
        }
        let predicates = equality
            .iter()
            .map(|(key, value)| {
                Ok((
                    self.publication.equality.get(key).ok_or(Error::Invalid)?,
                    value.as_str(),
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let tokens = self.query_tokens(q)?;
        self.execute(
            tokens.iter().map(|t| t.term.as_str()),
            limit,
            true,
            plan,
            &predicates,
        )
    }

    /// Search with terms supplied by an in-memory host analyser.
    /// # Errors
    /// Rejects malformed postings, unavailable objects and excessive analysed input.
    pub fn search_terms<'a>(
        &self,
        terms: impl IntoIterator<Item = &'a str>,
        limit: usize,
        typos: bool,
    ) -> Result<Vec<Match>, Error> {
        self.execute(terms, limit, typos, "default", &[])
    }

    fn execute<'a>(
        &self,
        terms: impl IntoIterator<Item = &'a str>,
        limit: usize,
        typos: bool,
        plan: &str,
        predicates: &[(&Map<String, String>, &str)],
    ) -> Result<Vec<Match>, Error> {
        let stage = self.publication.plan(plan)?;
        let reservation = self
            .retained
            .as_ref()
            .map(|cache| cache.lock().map_err(|_| Error::Unavailable)?.query())
            .transpose()?
            .flatten();
        let mut results = reservation.as_ref().map(|r| r.limits.results);
        let terms: Vec<_> = terms.into_iter().take(65).collect();
        if terms.len() > 64 || terms.iter().any(|t| t.chars().nth(128).is_some()) {
            return Err(Error::Limit);
        }
        let mut cache = Cache {
            reader: self,
            pages: Map::new(),
            lengths: Map::new(),
            budget: reservation
                .as_ref()
                .map_or(64 << 20, |r| r.limits.decoded as u64),
            lex: Map::new(),
            tri: Map::new(),
        };
        // All branches share one byte budget and immutable object cache.
        // Keep every candidate until the outermost fusion has completed.
        let mut rows = stage.run(|engine| {
            if let plans::Stage::Bm25f(fields) = &self.publication.engines[engine] {
                return cache.rank_bm25f(fields, engine, &terms, typos, predicates);
            }
            let single = matches!(stage, plans::Stage::Single(_))
                && matches!(self.publication.engines[engine], plans::Stage::Single(_));
            let top = if single { limit } else { 0 };
            self.publication.engines[engine]
                .run(|slot| Self::rank(slot, engine, &mut cache, &terms, typos, predicates, top))
        })?;
        let docs = &self.publication.indexes[0].docs;
        if limit > 0 {
            rows.truncate(limit);
        }
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let fragments = self.fragments(&mut cache.budget)?;
        let paths = self
            .publication
            .pages
            .as_ref()
            .and_then(|p| p.first())
            .map(|p| self.page_cards(p, &rows, &mut cache.budget))
            .transpose()?;
        rows.into_iter()
            .map(|Candidate { id, score }| {
                let path = match (&self.publication.layout, &fragments) {
                    (Some(layout), Some(paths)) => &paths[layout.ordinal(&id)?],
                    _ => {
                        if let Some(paths) = &paths {
                            paths.get(&id).ok_or(Error::Invalid)?
                        } else {
                            &docs[&id].frag
                        }
                    }
                };
                let card = if let Some(index) = &self.eager {
                    index.cards.get(path).ok_or(Error::Invalid)?.clone()
                } else if self.retained.is_some() {
                    let card = self.cached_card(path, &mut cache.budget)?;
                    if let Some(left) = &mut results {
                        let charge = size_of::<Match>() + id.len() + card.bytes();
                        *left = left.checked_sub(charge).ok_or(Error::Limit)?;
                    }
                    card.as_ref().clone()
                } else {
                    parse(
                        (self.get)(path).map_err(|_| Error::Unavailable)?,
                        &mut cache.budget,
                    )?
                };
                Ok(Match { id, score, card })
            })
            .collect()
    }

    fn rank(
        slot: usize,
        engine: usize,
        cache: &mut Cache<'_, F>,
        terms: &[&str],
        typos: bool,
        predicates: &[(&Map<String, String>, &str)],
        top: usize,
    ) -> Result<Vec<Candidate>, Error> {
        struct Score {
            value: f64,
            length: u32,
            last_term: usize,
            eligible: bool,
        }
        let reader = cache.reader;
        let m = &reader.publication.indexes[slot];
        let params = reader.publication.scoring.get(engine).unwrap_or(&m.bm25);
        if reader.publication.pages.is_some() {
            return cache.page_input(slot, terms, typos)?.rank(m, params, top);
        }
        let mut matched = Set::new();
        for term in terms {
            cache.expand(m, term, typos, &mut matched)?;
        }
        let mut scores = std::collections::HashMap::<String, Score>::new();
        if matched.is_empty() {
            return Ok(Vec::new());
        }
        let lengths = reader.lengths(slot, &mut cache.lengths, &mut cache.budget)?;
        let document = |id: &str| -> Result<_, Error> {
            let len = reader.length(m, id, lengths.as_deref())?;
            Ok((
                len,
                predicates
                    .iter()
                    .all(|(column, value)| column.get(id).map(String::as_str) == Some(*value)),
            ))
        };
        if top > 0 && top < m.count as usize && matched.len() <= 256 {
            // Prefix and typo expansion may discover terms from other shards.
            for term in &matched {
                cache.terms(m, term)?;
            }
            let lex = reader.eager.as_ref().map_or(&cache.lex, |index| &index.lex);
            let lists = matched
                .iter()
                .map(|term| {
                    let path = shard(&m.shards, term.chars().next().ok_or(Error::Invalid)?)
                        .ok_or(Error::Invalid)?;
                    lex.get(path)
                        .and_then(|shard| shard.get(term))
                        .map(Vec::as_slice)
                        .ok_or(Error::Invalid)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if lists
                .iter()
                .all(|list| list.windows(2).all(|pair| pair[0].0 < pair[1].0))
            {
                return streaming::rank(&lists, m, params, top, document);
            }
        }
        for (index, term) in matched.into_iter().enumerate() {
            let postings = cache
                .terms(m, &term)?
                .and_then(|m| m.get(&term))
                .ok_or(Error::Invalid)?;
            let idf = m.idf(postings.len())?;
            for (id, n) in postings {
                // A term visits its postings consecutively. Keep the last term even
                // for filtered documents so duplicate IDs still fail validation.
                let row = if let Some(row) = scores.get_mut(id) {
                    row
                } else {
                    let (length, eligible) = document(id)?;
                    scores.entry(id.clone()).or_insert(Score {
                        value: 0.0,
                        length,
                        last_term: usize::MAX,
                        eligible,
                    })
                };
                if *n == 0 || *n > row.length || row.last_term == index {
                    return Err(Error::Invalid);
                }
                row.last_term = index;
                if !row.eligible {
                    continue;
                }
                params.add(&mut row.value, idf, *n, row.length, m.avgdl)?;
            }
        }
        let mut rows: Vec<_> = scores
            .into_iter()
            .filter(|(_, row)| row.eligible)
            .map(|(id, row)| Candidate {
                id,
                score: row.value,
            })
            .collect();
        rows.sort_unstable_by(streaming::compare);
        Ok(rows)
    }
}

impl Manifest {
    fn idf(&self, count: usize) -> Result<f64, Error> {
        let df = f64::from(u32::try_from(count).map_err(|_| Error::Limit)?);
        if df > f64::from(self.count) || self.avgdl <= 0.0 {
            return Err(Error::Invalid);
        }
        Ok(((f64::from(self.count) + 1.0) / (df + 0.5)).ln())
    }
}
impl Params {
    #[allow(clippy::suboptimal_flops)] // Preserve reference floating point operation order.
    fn add(&self, score: &mut f64, idf: f64, n: u32, len: u32, avgdl: f64) -> Result<(), Error> {
        let &Self { k1, b } = self;
        let tf = f64::from(n);
        *score += idf * tf * (k1 + 1.0) / (tf + k1 * (1.0 - b + b * f64::from(len) / avgdl));
        if !score.is_finite() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
