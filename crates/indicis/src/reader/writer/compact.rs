//! Compact publication. Physical projections are keyed by their input, never by a rank weight.
use super::{
    Analyser, Document, Error, FieldSource, Map, PublicationOptions, Set, Sink, Source,
    StaticCollection, StaticEngine, StaticField, StaticSettings, analyse, encode, gzip_object,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// BM25 settings for one logical engine, independent of its projection.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scoring {
    /// Term saturation (non-negative).
    pub k1: f64,
    /// Length normalisation in the inclusive range from zero to one.
    pub b: f64,
}

/// Opt in to compact v3. Existing publication functions keep their original formats.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactOptions {
    /// Maximum encoded bytes per inline metadata column. Zero selects 64 KiB.
    pub inline_bytes: usize,
    /// Override scoring by engine name. Other engines use the publication settings.
    pub scoring: Map<String, Scoring>,
    /// Make optional matching passages public.
    pub passages: bool,
}

fn column(values: &impl Serialize, threshold: usize, put: &mut Sink<'_>) -> Result<Value, Error> {
    let bytes = encode(values)?;
    if bytes.len() > threshold {
        return gzip_object("metadata", &bytes, put).map(Value::String);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)
}

fn slot<'a>(inputs: &mut Vec<Option<&'a FieldSource>>, input: Option<&'a FieldSource>) -> usize {
    if let Some(i) = inputs.iter().position(|&f| f == input) {
        return i;
    }
    inputs.push(input);
    inputs.len() - 1
}

impl CompactOptions {
    pub(super) fn engines<'a>(
        &self,
        spec: &'a StaticCollection,
        settings: &StaticSettings,
        bm25f: &Set<String>,
        mut slot: impl FnMut(Option<&'a StaticField>) -> usize,
    ) -> Result<Map<String, Value>, Error> {
        if self.scoring.keys().any(|id| !spec.engines.contains_key(id))
            || bm25f
                .iter()
                .any(|name| !matches!(spec.engines.get(name), Some(StaticEngine::Fields { .. })))
        {
            return Err(Error::Invalid);
        }
        let mut engines = Map::new();
        for (name, engine) in &spec.engines {
            let bm25 = self.scoring.get(name).copied().unwrap_or(Scoring {
                k1: settings.k1,
                b: settings.b,
            });
            if !bm25.k1.is_finite() || bm25.k1 < 0. || !(0.0..=1.).contains(&bm25.b) {
                return Err(Error::Invalid);
            }
            let value = match engine {
                StaticEngine::Bm25 => {
                    json!({"type":"bm25","ranking":"bm25","bm25":bm25,"index":slot(None)})
                }
                StaticEngine::Fields { fields } => {
                    let fields: Vec<_> = fields
                        .iter()
                        .map(|f| {
                            let index = slot(Some(f));
                            json!({"name":f.name,"weight":f.weight,"index":index})
                        })
                        .collect();
                    let ranking = if bm25f.contains(name) {
                        "bm25f"
                    } else {
                        "best-field"
                    };
                    json!({"type":"fields","ranking":ranking,"bm25":bm25,"fields":fields})
                }
            };
            engines.insert(name.clone(), value);
        }
        Ok(engines)
    }

    /// Write a compact v3 snapshot to fresh staging storage. Switch readers only after success.
    /// # Errors
    /// Rejects invalid scoring overrides, unsupported inputs, oversize objects and sink errors.
    pub fn publish(
        &self,
        docs: &[Document],
        options: PublicationOptions<'_>,
        analyser: Analyser,
        settings: &StaticSettings,
        spec: &StaticCollection,
        sink: impl FnMut(&str, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.publish_with_bm25f(docs, options, analyser, settings, spec, &Set::new(), sink)
    }

    /// Publish a compact snapshot with BM25F scoring for the named field engines.
    /// Each query token combines weighted length-normalised frequencies before
    /// saturation and uses the number of distinct matching documents across spellings and fields.
    /// Unselected field engines retain best-field scoring. Readers must support the
    /// new ranking before opening a manifest that requests it.
    /// # Errors
    /// Rejects unknown or non-field engine names and errors from [`Self::publish`].
    #[allow(clippy::too_many_arguments)]
    pub fn publish_with_bm25f(
        &self,
        docs: &[Document],
        options: PublicationOptions<'_>,
        analyser: Analyser,
        settings: &StaticSettings,
        spec: &StaticCollection,
        bm25f: &Set<String>,
        mut sink: impl FnMut(&str, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let source = Source::prepare(docs, options, analyser, settings)?;
        spec.validate(&source)?;
        let mut inputs = Vec::new();
        let engines = self.engines(spec, settings, bm25f, |field| {
            slot(&mut inputs, field.map(|f| &f.source))
        })?;
        let cards = source.cards(self.passages, &mut sink)?;
        let mut written = Set::new();
        let mut put = |path: &str, bytes: &[u8]| {
            if written.insert(path.to_owned()) {
                sink(path, bytes)
            } else {
                Ok(())
            }
        };
        let threshold = if self.inline_bytes == 0 {
            64 << 10
        } else {
            self.inline_bytes
        };
        let documents: Vec<_> = cards.keys().copied().collect();
        let fragments = column(&cards.values().collect::<Vec<_>>(), threshold, &mut put)?;
        let mut projections = Vec::new();
        let mut analysis = Analysis::new(&inputs, analyser);
        let mut remaining = super::MAX;
        for input in inputs {
            let m = source.project_with(&cards, |doc| analysis.terms(doc, input), &mut put)?;
            let lengths = column(
                &m.docs.values().map(|d| d.len).collect::<Vec<_>>(),
                threshold,
                &mut put,
            )?;
            let index =
                json!({"lengths":lengths,"avgdl":m.avgdl,"shards":m.shards,"trigrams":m.trigrams});
            remaining = remaining
                .checked_sub(encode(&index)?.len())
                .ok_or(Error::Limit)?;
            projections.push(index);
        }
        let profile_name = super::super::compact::PROFILES
            .iter()
            .find(|&&(_, id)| source.profile == id)
            .ok_or(Error::Invalid)?
            .0;
        let mut plans = json!(spec.plans);
        super::super::compact::translate_plans(&mut plans, true)?;
        let mut manifest = json!({"v":3,"analyzer":profile_name,"documents":documents,"fragments":fragments,"projections":projections,"engines":engines,"plans":plans});
        if !spec.equality.is_empty() {
            manifest["equality"] = json!(spec.columns(&source));
        }
        sink(options.manifest, &encode(&manifest)?)
    }
}

// All static profiles split on whitespace. Joining the title and body with a space
// therefore preserves term frequencies. Never assume a custom field is a slice of either.
struct Analysis {
    analyser: Analyser,
    title: Option<Map<String, Vec<String>>>,
    body: Option<Map<String, Vec<String>>>,
}
impl Analysis {
    fn new(inputs: &[Option<&FieldSource>], analyser: Analyser) -> Self {
        let shared = |field: &FieldSource| {
            (inputs.contains(&None) && inputs.contains(&Some(field))).then(Map::new)
        };
        Self {
            analyser,
            title: shared(&FieldSource::Title),
            body: shared(&FieldSource::Body),
        }
    }
    fn terms(&mut self, d: &Document, input: Option<&FieldSource>) -> Result<Vec<String>, Error> {
        let tokens = |cache: &mut Option<Map<String, Vec<String>>>, text: &str| {
            if let Some(cache) = cache {
                if let Some(tokens) = cache.remove(&d.id) {
                    return tokens;
                }
                let tokens = analyse(self.analyser, text);
                cache.insert(d.id.clone(), tokens.clone());
                tokens
            } else {
                analyse(self.analyser, text)
            }
        };
        Ok(match input {
            Some(FieldSource::Title) => tokens(&mut self.title, &d.title),
            Some(FieldSource::Body) => tokens(&mut self.body, &d.body),
            Some(custom) => analyse(self.analyser, custom.text(d)?),
            None => {
                let mut all = tokens(&mut self.title, &d.title);
                all.extend(tokens(&mut self.body, &d.body));
                all
            }
        })
    }
}
