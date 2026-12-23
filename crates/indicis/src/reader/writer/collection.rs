//! Publish one document set with independently scored projections.
use super::{
    Analyser, Document, Error, MAX, Map, PublicationOptions, Set, Source, StaticSettings, encode,
};
use crate::{
    composition::Fusion,
    reader::plans::{compile_plans, identifier},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Named engines and query plans for an experimental static v2 publication.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticCollection {
    /// Each engine must participate in at least one plan.
    pub engines: Map<String, StaticEngine>,
    /// Must include a plan named `default`.
    pub plans: Map<String, StaticPlan>,
    /// Public document metadata keys to index for exact comparisons.
    #[serde(default)]
    pub equality: Vec<String>,
}

/// Scoring inputs. Display data always comes from the original documents.
#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum StaticEngine {
    /// Score title and body together.
    #[serde(rename = "bm25-v1")]
    Bm25,
    /// Take the highest weighted score across fields.
    #[serde(rename = "fields-v1")]
    Fields {
        /// One to eight projections with distinct names.
        fields: Vec<StaticField>,
    },
}

/// A named, weighted field.
#[derive(Deserialize)]
pub struct StaticField {
    /// Unique within this engine.
    pub name: String,
    /// Positive multiplier up to 100.
    pub weight: f64,
    /// Input text for scoring.
    #[serde(flatten)]
    pub source: FieldSource,
}

/// Per-document input for a field projection.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "lowercase", deny_unknown_fields)]
pub enum FieldSource {
    /// Original title.
    Title,
    /// Original body.
    Body,
    /// Producer-defined public text, e.g. section headings.
    Custom {
        /// Exactly one entry per document ID. Use empty text for absent fields.
        #[serde(default)]
        text: Map<String, String>,
    },
}

impl FieldSource {
    pub(super) fn text<'a>(&'a self, d: &'a Document) -> Result<&'a str, Error> {
        match self {
            Self::Title => Ok(&d.title),
            Self::Body => Ok(&d.body),
            Self::Custom { text } => text.get(&d.id).map(String::as_str).ok_or(Error::Invalid),
        }
    }
}

/// One engine or an ordered fusion of engines.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StaticPlan {
    /// Engine names in evaluation order.
    pub engines: Vec<String>,
    /// Required for multiple engines only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fusion: Option<Fusion>,
    /// One per engine for weighted rules. Empty for a single engine or RRF.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<f64>,
}

impl StaticCollection {
    pub(super) fn columns<'a>(
        &'a self,
        source: &Source<'a>,
    ) -> Map<&'a str, Map<&'a str, &'a str>> {
        self.equality
            .iter()
            .map(|field| {
                let rows = source
                    .docs
                    .iter()
                    .filter_map(|(&id, d)| d.meta.get(field).map(|v| (id, v.as_str())))
                    .collect();
                (field.as_str(), rows)
            })
            .collect()
    }

    pub(super) fn validate(&self, source: &Source<'_>) -> Result<(), Error> {
        if !(1..=16).contains(&self.engines.len()) || !source.settings.tokens.is_empty() {
            return Err(Error::Invalid);
        }
        let mut keys = Set::new();
        if self.equality.len() > 32
            || self
                .equality
                .iter()
                .any(|k| !identifier(k) || !keys.insert(k))
        {
            return Err(Error::Invalid);
        }
        let mut slots = Map::new();
        for (i, (id, engine)) in self.engines.iter().enumerate() {
            if !identifier(id) || !self.plans.values().any(|p| p.engines.contains(id)) {
                return Err(Error::Invalid);
            }
            slots.insert(id.clone(), i);
            if let StaticEngine::Fields { fields } = engine {
                let mut names = Set::new();
                if !(1..=8).contains(&fields.len()) {
                    return Err(Error::Invalid);
                }
                for f in fields {
                    if !(identifier(&f.name)
                        && names.insert(&f.name)
                        && f.weight > 0.
                        && f.weight <= 100.)
                    {
                        return Err(Error::Invalid);
                    }
                    if let FieldSource::Custom { text } = &f.source {
                        if !text
                            .keys()
                            .map(String::as_str)
                            .eq(source.docs.keys().copied())
                        {
                            return Err(Error::Invalid);
                        }
                        let mut remaining = source.budget;
                        for value in text.values() {
                            if !source.settings.allow_large && value.len() > 1 << 20 {
                                return Err(Error::Limit);
                            }
                            remaining = remaining.checked_sub(value.len()).ok_or(Error::Limit)?;
                        }
                    }
                }
            }
        }
        compile_plans(&json!(self.plans), &slots)?;
        Ok(())
    }
}

#[derive(Serialize)]
struct Published<'a> {
    v: u8,
    #[serde(skip_serializing_if = "Map::is_empty")]
    equality: Map<&'a str, Map<&'a str, &'a str>>,
    analyzer: &'a str,
    engines: Map<&'a str, EngineIndex<'a>>,
    plans: &'a Map<String, StaticPlan>,
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum EngineIndex<'a> {
    #[serde(rename = "bm25-v1")]
    Bm25 {
        ranking: &'static str,
        index: super::Manifest,
    },
    #[serde(rename = "fields-v1")]
    Fields {
        ranking: &'static str,
        fields: Vec<FieldIndex<'a>>,
    },
}

#[derive(Serialize)]
struct FieldIndex<'a> {
    name: &'a str,
    weight: f64,
    index: super::Manifest,
}

/// Publish a v2 collection to a fresh or atomic sink, manifest last.
/// Each original card and optional passage is shared across all scoring inputs.
/// # Errors
/// Rejects invalid plans, mismatched IDs, private token overrides and oversized
/// objects. Discard staged output on any error, including sink failures.
pub fn publish_collection(
    docs: &[Document],
    options: PublicationOptions<'_>,
    analyser: Analyser,
    passages: bool,
    settings: &StaticSettings,
    collection: &StaticCollection,
    mut put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let source = Source::prepare(docs, options, analyser, settings)?;
    collection.validate(&source)?;
    let cards = source.cards(passages, &mut put)?;
    // Identical shards can occur across projections. Emit each content address once.
    let mut written = Set::new();
    let mut remaining = MAX;
    let mut project = |field: Option<&FieldSource>| {
        let m = source.project(&cards, field, &mut |path, data| {
            if written.insert(path.to_owned()) {
                put(path, data)
            } else {
                Ok(())
            }
        })?;
        remaining = remaining
            .checked_sub(encode(&m)?.len())
            .ok_or(Error::Limit)?;
        Ok::<_, Error>(m)
    };
    let mut engines = Map::new();
    for (id, engine) in &collection.engines {
        let spec = match engine {
            StaticEngine::Bm25 => EngineIndex::Bm25 {
                ranking: "bm25-v1",
                index: project(None)?,
            },
            StaticEngine::Fields { fields } => {
                let mut projections = Vec::new();
                for f in fields {
                    projections.push(FieldIndex {
                        name: &f.name,
                        weight: f.weight,
                        index: project(Some(&f.source))?,
                    });
                }
                EngineIndex::Fields {
                    ranking: "best-field-v1",
                    fields: projections,
                }
            }
        };
        engines.insert(id.as_str(), spec);
    }
    let manifest = Published {
        v: 2,
        equality: collection.columns(&source),
        analyzer: source.profile,
        engines,
        plans: &collection.plans,
    };
    put(options.manifest, &encode(&manifest)?)
}
