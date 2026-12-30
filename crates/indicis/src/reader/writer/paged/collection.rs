//! One sort orders all postings by physical projection, term and document.
//! This bounds run memory and open files independently of the engine count.
use super::super::{
    Analyser, CompactOptions, Document, Error, FieldSource, Map, PublicationOptions, Set, Source,
    StaticCollection, StaticField, StaticSettings, encode,
};
use super::{Documents, Frequencies, Row, SOURCE_BUDGET, Sort, projection};
use crate::reader::compact::{PROFILES, translate_plans};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Input<'a> {
    Whole,
    Title,
    Body,
    Custom(&'a str),
}

impl<'a> Input<'a> {
    fn of(field: Option<&'a StaticField>) -> Self {
        field.map_or(Self::Whole, |f| match f.source {
            FieldSource::Title => Self::Title,
            FieldSource::Body => Self::Body,
            FieldSource::Custom { .. } => Self::Custom(&f.name),
        })
    }
}

struct Postings<'dir> {
    sort: Sort<'dir, (usize, Row)>,
    totals: Vec<u64>,
}

impl Postings<'_> {
    fn write(
        &mut self,
        index: usize,
        id: &str,
        terms: &Frequencies,
        remaining: &mut usize,
    ) -> Result<(), Error> {
        terms.charge(id, remaining)?;
        self.totals[index] = self.totals[index]
            .checked_add(u64::from(terms.length))
            .ok_or(Error::Limit)?;
        for (term, &tf) in &terms.terms {
            self.sort.push(
                (index, (term.clone(), id.into(), tf, terms.length)),
                term.len() + id.len(),
            )?;
        }
        Ok(())
    }

    fn add(
        &mut self,
        doc: &Document,
        mut custom: Map<String, String>,
        slots: &Map<Input<'_>, usize>,
        analyser: Analyser,
        allow_large: bool,
    ) -> Result<(), Error> {
        let mut remaining = SOURCE_BUDGET;
        let whole = slots.get(&Input::Whole);
        let mut combined = Frequencies::default();
        for (input, text) in [
            (Input::Title, doc.title.as_str()),
            (Input::Body, doc.body.as_str()),
        ] {
            if let Some(&index) = slots.get(&input) {
                let mut terms = Frequencies::default();
                terms.add(analyser, text)?;
                self.write(index, &doc.id, &terms, &mut remaining)?;
                if whole.is_some() {
                    // Full-document BM25 joins the two fields with a space.
                    // Merge the same frequencies instead of tokenising twice.
                    combined.length = combined
                        .length
                        .checked_add(terms.length)
                        .ok_or(Error::Limit)?;
                    if terms.terms.len() > combined.terms.len() {
                        std::mem::swap(&mut terms.terms, &mut combined.terms);
                    }
                    for (term, tf) in terms.terms {
                        *combined.terms.entry(term).or_default() += tf;
                    }
                }
            } else if whole.is_some() {
                combined.add(analyser, text)?;
            }
        }
        if let Some(&index) = whole {
            self.write(index, &doc.id, &combined, &mut remaining)?;
        }
        drop(combined);
        for (input, &index) in slots {
            if let Input::Custom(name) = input {
                let value = custom.remove(*name).ok_or(Error::Invalid)?;
                if !allow_large && value.len() > 1 << 20 {
                    return Err(Error::Limit);
                }
                let mut terms = Frequencies::default();
                terms.add(analyser, &value)?;
                self.write(index, &doc.id, &terms, &mut remaining)?;
            }
        }
        if custom.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    }
}

impl CompactOptions {
    /// Stream a v5 collection to an idempotent object sink, manifest last.
    /// Define custom sources with empty maps in the collection. Supply one
    /// value per distinct custom field name alongside each document, using
    /// an empty string for a missing value. Equality columns are unsupported.
    /// All metadata is paged, so this ignores the v3 inline byte threshold.
    /// With [`StaticSettings::allow_large`], bodies above one MiB still rank
    /// in full but do not publish passages. Use a private scratch directory.
    ///
    /// Limit expansion to 64 MiB per document across all physical projections
    /// (ID and term bytes plus 16 per posting) and per term (term bytes plus
    /// 12 per distinct trigram when fuzzy is enabled).
    ///
    /// # Errors
    /// Rejects invalid plans, missing or unexpected fields, duplicate IDs,
    /// oversized objects, failed scratch I/O, source errors and sink errors.
    /// Discard staged objects on failure.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_paged(
        &self,
        docs: impl IntoIterator<Item = Result<(Document, Map<String, String>), Error>>,
        options: PublicationOptions<'_>,
        analyser: Analyser,
        settings: &StaticSettings,
        spec: &StaticCollection,
        scratch: &Path,
        put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.publish_paged_with_bm25f(
            docs,
            options,
            analyser,
            settings,
            spec,
            scratch,
            &Set::new(),
            put,
        )
    }

    /// Like [`Self::publish_paged`] with BM25F for the named field engines.
    ///
    /// # Errors
    /// Also rejects unknown engine names and non-field selections.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_paged_with_bm25f(
        &self,
        docs: impl IntoIterator<Item = Result<(Document, Map<String, String>), Error>>,
        options: PublicationOptions<'_>,
        analyser: Analyser,
        settings: &StaticSettings,
        spec: &StaticCollection,
        scratch: &Path,
        bm25f: &Set<String>,
        mut put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !spec.equality.is_empty() {
            return Err(Error::Invalid);
        }
        // Validation against zero documents also rejects preloaded custom maps.
        let source = Source::prepare(&[], options, analyser, settings)?;
        spec.validate(&source)?;
        let mut slots = Map::new();
        let engines = self.engines(spec, settings, bm25f, |field| {
            let index = slots.len();
            *slots.entry(Input::of(field)).or_insert(index)
        })?;
        let mut plans = json!(spec.plans);
        translate_plans(&mut plans, true)?;
        let profile = PROFILES
            .iter()
            .find(|&&(_, id)| source.profile == id)
            .ok_or(Error::Invalid)?
            .0;
        let mut cards = Documents::new(scratch);
        let mut postings = Postings {
            sort: Sort::new(scratch),
            totals: vec![0; slots.len()],
        };
        for item in docs {
            let (doc, custom) = item?;
            cards.add(
                &doc,
                analyser,
                self.passages,
                settings.allow_large,
                &mut put,
            )?;
            postings.add(&doc, custom, &slots, analyser, settings.allow_large)?;
        }
        let count = cards.count;
        let documents = cards.finish(&mut put)?;
        let mut rows = postings.sort.finish()?.peekable();
        let mut projections = Vec::with_capacity(slots.len());
        for (index, total) in postings.totals.into_iter().enumerate() {
            // Never skip a scratch error at a projection boundary.
            let projection_rows = std::iter::from_fn(|| {
                rows.next_if(|row| !matches!(row, Ok((slot, _)) if *slot != index))
                    .map(|item| item.map(|(_, row)| row))
            });
            projections.push(projection(
                projection_rows,
                count,
                total,
                options.fuzzy,
                scratch,
                &mut put,
            )?);
        }
        if rows.next().is_some() {
            return Err(Error::Invalid);
        }
        let root = json!({
            "v": 5,
            "analyzer": profile,
            "docCount": count,
            "documents": documents,
            "projections": projections,
            "engines": engines,
            "plans": plans
        });
        put(options.manifest, &encode(&root)?)
    }
}
