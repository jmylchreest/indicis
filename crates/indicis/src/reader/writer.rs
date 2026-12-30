//! Deterministic static publication for public documents.
mod paged;
pub use paged::publish_paged;
mod collection;
mod compact;
use super::{Analyser, Card, Doc, Error, Manifest, Map, Params, Set, Shard};
pub use collection::*;
pub use compact::*;
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;

/// Public document. The body supplies search terms and a short excerpt.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// Nonempty stable unique identifier.
    pub id: String,
    /// Display link.
    pub url: String,
    /// Indexed before the body.
    pub title: String,
    /// Plain text.
    pub body: String,
    /// Optional display attributes.
    #[serde(default)]
    pub meta: Map<String, String>,
}

const MAX: usize = 16 << 20;
const SOURCE_BUDGET: usize = 64 << 20;
fn encode(data: &impl Serialize) -> Result<Vec<u8>, Error> {
    let bytes = serde_json::to_vec(data).map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

type Sink<'a> = dyn FnMut(&str, &[u8]) -> Result<(), Error> + 'a;
fn shards<T: Serialize>(
    dir: &str,
    groups: &Map<char, T>,
    put: &mut Sink<'_>,
) -> Result<Vec<Shard>, Error> {
    groups
        .iter()
        .map(|(&c, group)| {
            let file = gzip_object(dir, &encode(group)?, put)?;
            Ok(Shard { lo: c, hi: c, file })
        })
        .collect()
}

/// Emit Colophon v1 objects in deterministic order, publishing manifest.json last.
/// Supply a fresh destination or an atomic sink for content-addressed objects.
/// # Errors
/// Rejects duplicate or empty IDs, excessive input, oversized objects and sink failures.
pub fn write_colophon(
    docs: &[Document],
    fuzzy: bool,
    put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    write_colophon_with(
        docs,
        PublicationOptions {
            fuzzy,
            ..PublicationOptions::default()
        },
        put,
    )
}

/// Settings for public v1 objects. Each fragment exposes up to 1,500 body characters.
#[derive(Clone, Copy)]
pub struct PublicationOptions<'a> {
    /// File name for the deployment manifest, relative to the index root.
    pub manifest: &'a str,
    /// Publish trigram shards for typo fallback.
    pub fuzzy: bool,
}

impl Default for PublicationOptions<'_> {
    fn default() -> Self {
        Self {
            manifest: "manifest.json",
            fuzzy: true,
        }
    }
}

impl PublicationOptions<'_> {
    /// Check the manifest name before creating output.
    /// # Errors
    /// Rejects paths and non-JSON names.
    pub fn validate(self) -> Result<(), Error> {
        if !super::valid_manifest(self.manifest) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

fn card(d: &Document) -> Card {
    // Insert separators only between words, including at the exact cap.
    let text: String = d
        .body
        .split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()))
        .take(1500)
        .collect();
    let mut excerpt: String = text.chars().take(200).collect();
    if text.len() > excerpt.len() {
        if let Some(i) = excerpt.rfind(' ') {
            excerpt.truncate(i);
        }
        excerpt.push('…');
    }
    Card {
        title: d.title.clone(),
        url: d.url.clone(),
        excerpt,
        text: (!text.is_empty()).then_some(text),
        meta: d.meta.clone(),
    }
}

/// Publish public documents to a fresh or atomic sink, writing the manifest last.
/// # Errors
/// Rejects invalid options, duplicate keys, excessive input and sink failures.
pub fn write_colophon_with(
    docs: &[Document],
    options: PublicationOptions<'_>,
    put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    publish_static(docs, options, Analyser::Simple, false, put)
}

/// Publish public v1 documents with optional matching passages beyond the preview.
/// This exposes the rest of each long document as public, addressable text.
/// # Errors
/// Rejects invalid options, duplicate keys, excessive input and sink failures.
pub fn write_colophon_with_passages(
    docs: &[Document],
    options: PublicationOptions<'_>,
    put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    publish_static(docs, options, Analyser::Simple, true, put)
}

#[derive(Serialize)]
struct Passage {
    file: String,
    terms: Set<String>,
}

fn object(
    dir: &str,
    bytes: &[u8],
    seen: &mut Set<String>,
    put: &mut Sink<'_>,
) -> Result<String, Error> {
    let path = crate::digest_path(&format!("{dir}/"), &Sha256::digest(bytes), ".json");
    if seen.insert(path.clone()) {
        put(&path, bytes)?;
    }
    Ok(path)
}

fn fragment(
    d: &Document,
    analyser: Analyser,
    passages: bool,
    seen: &mut Set<String>,
    put: &mut Sink<'_>,
) -> Result<String, Error> {
    #[derive(Serialize)]
    struct Extended {
        #[serde(flatten)]
        card: Card,
        passages: String,
    }
    let card = card(d);
    if !passages || d.body.len() <= 1500 {
        return object("fragment", &encode(&card)?, seen, put);
    }
    let body: Vec<_> = d
        .body
        .split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()))
        .collect();
    let mut entries = Vec::new();
    let mut end = 1500;
    while end < body.len() {
        let start = end - 200;
        end = (start + 1500).min(body.len());
        let text: String = body[start..end].iter().collect();
        let terms = analyser
            .tokens(&text)
            .into_iter()
            .map(|mut t| std::mem::take(&mut t.term))
            .collect();
        let file = object("passage", &encode(&text)?, seen, put)?;
        entries.push(Passage { file, terms });
    }
    let bytes = if entries.is_empty() {
        encode(&card)?
    } else {
        let passages = object("passage", &encode(&entries)?, seen, put)?;
        encode(&Extended { card, passages })?
    };
    object("fragment", &bytes, seen, put)
}

/// Publish a static index with a named analyser. Passages expose the full public body.
/// Existing Colophon publication helpers continue to select simple-1.
/// # Errors
/// Rejects non-static analysers, invalid options, duplicate IDs, excess input or sink errors.
pub fn publish_static(
    docs: &[Document],
    options: PublicationOptions<'_>,
    analyser: Analyser,
    passages: bool,
    put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    publish_configured(
        docs,
        options,
        analyser,
        passages,
        &StaticSettings::default(),
        put,
    )
}

/// Additional settings for hosts building in-memory or public indexes.
pub struct StaticSettings {
    /// Term frequency saturation.
    pub k1: f64,
    /// Length normalisation.
    pub b: f64,
    /// Allow large documents, omitting passages above one MiB.
    pub allow_large: bool,
    /// Host-supplied tokens by document ID for private in-memory indexes only.
    pub tokens: Map<String, Vec<String>>,
}
impl Default for StaticSettings {
    fn default() -> Self {
        Self {
            k1: 1.2,
            b: 0.75,
            allow_large: false,
            tokens: Map::new(),
        }
    }
}

impl StaticSettings {
    fn terms(&self, d: &Document, analyser: Analyser) -> Vec<String> {
        self.tokens.get(&d.id).map_or_else(
            || {
                analyser
                    .tokens(&format!("{} {}", d.title, d.body))
                    .into_iter()
                    .map(|mut t| std::mem::take(&mut t.term))
                    .collect()
            },
            Clone::clone,
        )
    }
}

/// Build a static index with explicit scoring and size settings.
/// # Errors
/// Rejects invalid parameters and the same errors as [`publish_static`].
pub fn publish_configured(
    docs: &[Document],
    options: PublicationOptions<'_>,
    analyser: Analyser,
    passages: bool,
    settings: &StaticSettings,
    mut put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let source = Source::prepare(docs, options, analyser, settings)?;
    let cards = source.cards(passages, &mut put)?;
    let m = source.project(&cards, None, &mut put)?;
    put(options.manifest, &encode(&m)?)
}

struct Source<'a> {
    docs: Map<&'a str, &'a Document>,
    settings: &'a StaticSettings,
    analyser: Analyser,
    profile: &'static str,
    fuzzy: bool,
    budget: usize,
}

impl<'a> Source<'a> {
    fn prepare(
        docs: &'a [Document],
        options: PublicationOptions<'_>,
        analyser: Analyser,
        settings: &'a StaticSettings,
    ) -> Result<Self, Error> {
        if !settings.k1.is_finite() || settings.k1 < 0.0 || !(0.0..=1.0).contains(&settings.b) {
            return Err(Error::Invalid);
        }
        let id = match analyser {
            Analyser::Simple => "simple-1",
            Analyser::Identifier => "identifier-1",
            Analyser::Simple2 => "simple-2",
            Analyser::Simple2Full => "simple-2-full",
            _ => return Err(Error::Invalid),
        };
        options.validate()?;
        let mut sorted = Map::new();
        let mut budget = SOURCE_BUDGET;
        for d in docs {
            if d.id.is_empty() || sorted.insert(d.id.as_str(), d).is_some() {
                return Err(Error::Invalid);
            }
            budget = budget
                .checked_sub(d.title.len() + d.body.len() + d.id.len() + d.url.len() + 128)
                .ok_or(Error::Limit)?;
        }
        if !settings.allow_large && docs.iter().any(|d| d.body.len() + d.title.len() > 1 << 20) {
            return Err(Error::Limit);
        }
        Ok(Self {
            docs: sorted,
            settings,
            analyser,
            profile: id,
            fuzzy: options.fuzzy,
            budget,
        })
    }
    fn cards(&self, passages: bool, put: &mut Sink<'_>) -> Result<Map<&'a str, String>, Error> {
        let mut seen = Set::new();
        self.docs
            .iter()
            .map(|(&id, &d)| {
                Ok((
                    id,
                    fragment(
                        d,
                        self.analyser,
                        passages && d.body.len() <= 1 << 20,
                        &mut seen,
                        put,
                    )?,
                ))
            })
            .collect()
    }
    fn project(
        &self,
        cards: &Map<&str, String>,
        field: Option<&FieldSource>,
        put: &mut Sink<'_>,
    ) -> Result<Manifest, Error> {
        self.project_with(
            cards,
            |d| match field {
                None => Ok(self.settings.terms(d, self.analyser)),
                Some(source) => Ok(analyse(self.analyser, source.text(d)?)),
            },
            put,
        )
    }
    fn project_with(
        &self,
        cards: &Map<&str, String>,
        mut terms: impl FnMut(&Document) -> Result<Vec<String>, Error>,
        put: &mut Sink<'_>,
    ) -> Result<Manifest, Error> {
        let settings = self.settings;
        let mut budget = self.budget;
        let count = u32::try_from(self.docs.len()).map_err(|_| Error::Limit)?;
        let mut metadata = Map::new();
        let mut postings = Map::<char, Map<String, Vec<(&str, u32)>>>::new();
        let mut total = 0u32;
        let mut terms_left = 4_000_000usize;
        for (&id, &d) in &self.docs {
            let tokens = terms(d)?;
            terms_left = terms_left.checked_sub(tokens.len()).ok_or(Error::Limit)?;
            let len = u32::try_from(tokens.len()).map_err(|_| Error::Limit)?;
            total = total.checked_add(len).ok_or(Error::Limit)?;
            let mut freq = Map::new();
            for t in tokens {
                *freq.entry(t).or_insert(0u32) += 1;
            }
            for (term, n) in freq {
                budget = budget
                    .checked_sub(id.len() + term.len() + 16)
                    .ok_or(Error::Limit)?;
                let c = term.chars().next().ok_or(Error::Invalid)?;
                postings
                    .entry(c)
                    .or_default()
                    .entry(term)
                    .or_default()
                    .push((id, n));
            }
            let frag = cards[id].clone();
            metadata.insert(id.into(), Doc { len, frag });
        }
        let mut grams = Map::<char, Map<String, Vec<&str>>>::new();
        if self.fuzzy {
            let mut remaining = 4_000_000usize;
            for term in postings.values().flat_map(|p| p.keys()) {
                let padded: Vec<_> = std::iter::once('$')
                    .chain(term.chars())
                    .chain(['$'])
                    .collect();
                remaining = remaining
                    .checked_sub(padded.len() - 2)
                    .ok_or(Error::Limit)?;
                let mut seen = Set::new();
                for gram in padded.windows(3) {
                    if !seen.insert(gram) {
                        continue;
                    }
                    let list = grams
                        .entry(gram[0])
                        .or_default()
                        .entry(gram.iter().collect())
                        .or_default();
                    budget = budget.checked_sub(term.len() + 8).ok_or(Error::Limit)?;
                    list.push(term);
                }
            }
        }
        let m = Manifest {
            v: 1,
            analyser: self.profile.into(),
            bm25: Params {
                k1: settings.k1,
                b: settings.b,
            },
            count,
            avgdl: f64::from(total) / f64::from(count.max(1)),
            docs: metadata,
            shards: shards("index", &postings, put)?,
            trigrams: shards("trigram", &grams, put)?,
        };
        Ok(m)
    }
}

fn gzip_object(dir: &str, raw: &[u8], put: &mut Sink<'_>) -> Result<String, Error> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(raw).map_err(|_| Error::Unavailable)?;
    let bytes = gzip.finish().map_err(|_| Error::Unavailable)?;
    if bytes.len() > MAX {
        return Err(Error::Limit);
    }
    let file = crate::digest_path(&format!("{dir}/"), &Sha256::digest(&bytes), ".json.gz");
    put(&file, &bytes)?;
    Ok(file)
}
fn analyse(analyser: Analyser, text: &str) -> Vec<String> {
    analyser
        .tokens(text)
        .into_iter()
        .map(|mut t| std::mem::take(&mut t.term))
        .collect()
}
