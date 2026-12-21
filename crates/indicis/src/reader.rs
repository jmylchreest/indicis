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
/// A scored v1 match.
#[derive(Serialize)]
pub struct Match {
    /// Document key.
    pub id: String,
    /// Reference BM25 score.
    pub score: f64,
    /// Display metadata.
    pub card: Card,
}
/// Lazy Colophon v1 reader over caller-owned, confined object access.
pub struct Reader<F> {
    get: F,
    m: Manifest,
    analyser: Analyser,
    eager: Option<Box<Loaded>>,
}

#[derive(Default)]
struct Loaded {
    lex: Map<String, Postings>,
    tri: Map<String, Map<String, Vec<String>>>,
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
type Postings = Map<String, Vec<(String, u32)>>;
struct Cache<'a, F> {
    reader: &'a Reader<F>,
    budget: u64,
    lex: Map<String, Postings>,
    tri: Map<String, Map<String, Vec<String>>>,
}
impl<F, R> Cache<'_, F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    fn terms(&mut self, t: &str) -> Result<Option<&Postings>, Error> {
        let Some(path) = shard(
            &self.reader.m.shards,
            t.chars().next().ok_or(Error::Invalid)?,
        ) else {
            return Ok(None);
        };
        if let Some(index) = &self.reader.eager {
            return Ok(index.lex.get(path));
        }
        if !self.lex.contains_key(path) {
            let data = self.reader.load(path, &mut self.budget)?;
            self.lex.insert(path.into(), data);
        }
        Ok(self.lex.get(path))
    }
    fn expand(&mut self, q: &str, typos: bool, matched: &mut Set<String>) -> Result<(), Error> {
        let mut found = false;
        if let Some(terms) = self.terms(q)? {
            for (t, _) in terms
                .range::<str, _>((std::ops::Bound::Included(q), std::ops::Bound::Unbounded))
                .take_while(|(t, _)| t.starts_with(q))
            {
                matched.insert(t.clone());
                found = true;
            }
        }
        if found || !typos || self.reader.m.trigrams.is_empty() {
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
            let Some(path) = shard(&self.reader.m.trigrams, gram[0]) else {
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
        let m: Manifest = parse(get(name).map_err(|_| Error::Unavailable)?, &mut (16 << 20))?;
        let analyser = Analyser::from_static_id(&m.analyser).ok_or(Error::Invalid)?;
        if m.v != 1
            || m.count as usize != m.docs.len()
            || m.bm25.k1 < 0.0
            || !(0.0..=1.0).contains(&m.bm25.b)
            || m.docs.values().any(|d| !safe(&d.frag))
            || m.avgdl < 0.0
        {
            return Err(Error::Invalid);
        }
        for list in [&m.shards, &m.trigrams] {
            if list.iter().any(|s| s.lo > s.hi || !safe(&s.file))
                || list.windows(2).any(|w| w[0].hi >= w[1].lo)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(Self {
            get,
            m,
            analyser,
            eager: None,
        })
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
        let mut index = Loaded::default();
        let mut budget = 256 << 20;
        for s in &self.m.shards {
            let data: Postings = self.load(&s.file, &mut budget)?;
            for (id, n) in data.values().flatten() {
                if *n == 0 || self.m.docs.get(id).is_none_or(|d| *n > d.len) {
                    return Err(Error::Invalid);
                }
            }
            index.lex.insert(s.file.clone(), data);
        }
        for s in &self.m.trigrams {
            index
                .tri
                .insert(s.file.clone(), self.load(&s.file, &mut budget)?);
        }
        // The host caches the bytes for re-publication. Visit each referenced
        // object once, under the same path and aggregate limits as the cards.
        let mut directories = Set::new();
        let mut texts = Set::new();
        for d in self.m.docs.values() {
            if !index.cards.contains_key(&d.frag) {
                let Fragment { card, passages } = parse(
                    (self.get)(&d.frag).map_err(|_| Error::Unavailable)?,
                    &mut budget,
                )?;
                index.cards.insert(d.frag.clone(), card);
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
            m: self.m,
            analyser: self.analyser,
            eager: Some(Box::new(index)),
        })
    }
    fn load<T: DeserializeOwned>(&self, path: &str, budget: &mut u64) -> Result<T, Error> {
        let r = (self.get)(path).map_err(|_| Error::Unavailable)?;
        parse(GzDecoder::new(r.take(16 << 20)), budget)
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
        let mut paths = Vec::new();
        for token in self.query_tokens(q)? {
            if let Some(path) = token
                .term
                .chars()
                .next()
                .and_then(|c| shard(&self.m.shards, c))
                && !paths.contains(&path)
            {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    /// Match prefixes with optional per-token fallback. Zero limit returns all hits.
    /// # Errors
    /// Rejects corrupt or missing objects and queries exceeding the read or token budget.
    #[allow(clippy::suboptimal_flops)] // Preserve reference floating point operation order.
    pub fn search(&self, q: &str, limit: usize, typos: bool) -> Result<Vec<Match>, Error> {
        let terms = self.query_tokens(q)?;
        self.search_terms(terms.iter().map(|t| t.term.as_str()), limit, typos)
    }

    /// Search with terms supplied by an in-memory host analyser.
    /// # Errors
    /// Rejects malformed postings and unavailable objects.
    #[allow(clippy::suboptimal_flops)]
    pub fn search_terms<'a>(
        &self,
        terms: impl IntoIterator<Item = &'a str>,
        limit: usize,
        typos: bool,
    ) -> Result<Vec<Match>, Error> {
        let mut cache = Cache {
            reader: self,
            budget: 64 << 20,
            lex: Map::new(),
            tri: Map::new(),
        };
        let mut matched = Set::new();
        for term in terms {
            cache.expand(term, typos, &mut matched)?;
        }
        let mut scores = Map::<String, f64>::new();
        let Params { k1, b } = self.m.bm25;
        for term in matched {
            let postings = cache
                .terms(&term)?
                .and_then(|m| m.get(&term))
                .ok_or(Error::Invalid)?;
            let df = f64::from(u32::try_from(postings.len()).map_err(|_| Error::Limit)?);
            if df > f64::from(self.m.count) || self.m.avgdl <= 0.0 {
                return Err(Error::Invalid);
            }
            let idf = ((f64::from(self.m.count) + 1.0) / (df + 0.5)).ln();
            let mut seen = Set::new();
            for (id, n) in postings {
                let d = self.m.docs.get(id).ok_or(Error::Invalid)?;
                if *n == 0 || *n > d.len || !seen.insert(id) {
                    return Err(Error::Invalid);
                }
                let tf = f64::from(*n);
                let score = scores.entry(id.clone()).or_default();
                *score += idf * tf * (k1 + 1.0)
                    / (tf + k1 * (1.0 - b + b * f64::from(d.len) / self.m.avgdl));
                if !score.is_finite() {
                    return Err(Error::Invalid);
                }
            }
        }
        let mut rows: Vec<_> = scores.into_iter().collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if limit > 0 {
            rows.truncate(limit);
        }
        rows.into_iter()
            .map(|(id, score)| {
                let card = if let Some(index) = &self.eager {
                    index
                        .cards
                        .get(&self.m.docs[&id].frag)
                        .ok_or(Error::Invalid)?
                        .clone()
                } else {
                    parse(
                        (self.get)(&self.m.docs[&id].frag).map_err(|_| Error::Unavailable)?,
                        &mut cache.budget,
                    )?
                };
                Ok(Match { id, score, card })
            })
            .collect()
    }
}
