//! Work on an authorised candidate page, before resolving application data.
use crate::{Error, Hit, Results, Span};
use std::ops::Range;

/// A second pass over an already authorised, bounded candidate set.
pub trait Reranker {
    /// Return one finite score per candidate in input order.
    /// # Errors
    /// Propagate scoring failures without returning partial scores.
    fn scores(&self, candidates: &[Hit]) -> Result<Vec<f64>, Error>;
}

/// Batch lookup scoped to one collection and access revision. Recheck access
/// and source freshness at lookup time. Return one slot per hit in input order.
pub trait PayloadResolver {
    /// Application-owned representation, for example a typed card or JSON.
    type Payload;
    /// # Errors
    /// Fail on a stale generation, changed access or lookup failure.
    fn resolve(&self, generation: u64, hits: &[Hit]) -> Result<Vec<Option<Self::Payload>>, Error>;
}

impl Results {
    /// Reorder a candidate page before final truncation. Ties keep engine order.
    /// Overall counts still describe the original search.
    /// # Errors
    /// Reject missing or non-finite scores before mutating the page.
    pub fn rerank(&mut self, provider: &impl Reranker, limit: usize) -> Result<(), Error> {
        let scores = provider.scores(&self.hits)?;
        if scores.len() != self.hits.len() || scores.iter().any(|score| !score.is_finite()) {
            return Err(Error::Invalid);
        }
        for (hit, score) in self.hits.iter_mut().zip(scores) {
            hit.score = score;
        }
        self.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        self.hits.truncate(limit);
        Ok(())
    }

    /// Resolve only the final winners. Omit this call for keys and scores.
    /// # Errors
    /// Reject federated generations or a provider returning the wrong number of slots.
    pub fn resolve<P: PayloadResolver>(
        &self,
        provider: &P,
    ) -> Result<Vec<Option<P::Payload>>, Error> {
        if !self.generations.is_empty() {
            return Err(Error::Invalid);
        }
        if self.hits.is_empty() {
            return Ok(Vec::new());
        }
        let values = provider.resolve(self.generation, &self.hits)?;
        if values.len() != self.hits.len() {
            return Err(Error::Invalid);
        }
        Ok(values)
    }
}

/// Borrowed passage and its byte offset within the original field.
pub struct Snippet<'a> {
    /// Plain text with no markup.
    pub text: &'a str,
    /// Start in the original UTF-8 text.
    pub start: usize,
}
/// Select an excerpt from a field the caller may display.
pub trait SnippetProvider {
    /// Return a byte range or no preview.
    /// # Errors
    /// Reject invalid spans.
    fn passage(
        &self,
        text: &str,
        focus: Option<Range<usize>>,
    ) -> Result<Option<Range<usize>>, Error>;
}
/// At most this many Unicode scalar values, centred on the first match.
pub struct Window(pub usize);
impl SnippetProvider for Window {
    fn passage(
        &self,
        text: &str,
        focus: Option<Range<usize>>,
    ) -> Result<Option<Range<usize>>, Error> {
        if self.0 == 0 || text.is_empty() {
            return Ok(None);
        }
        let focus = focus.unwrap_or(0..0);
        let matched = text.get(focus.clone()).ok_or(Error::Invalid)?;
        let before = self.0.saturating_sub(matched.chars().take(self.0).count()) / 2;
        let start = if before == 0 {
            focus.start
        } else {
            text[..focus.start]
                .char_indices()
                .rev()
                .nth(before - 1)
                .map_or(0, |(i, _)| i)
        };
        let end = text[start..]
            .char_indices()
            .nth(self.0)
            .map_or(text.len(), |(i, _)| start + i);
        Ok(Some(start..end))
    }
}
/// Use only spans for the selected field. With no match a provider may show a summary.
/// # Errors
/// Reject out-of-bounds and split-code-point ranges from either side.
pub fn snippet<'a>(
    provider: &impl SnippetProvider,
    field: &str,
    text: &'a str,
    spans: &[Span],
) -> Result<Option<Snippet<'a>>, Error> {
    let focus = spans
        .iter()
        .filter(|s| s.field == field)
        .min_by_key(|s| s.start)
        .map(|s| s.start..s.end);
    if focus
        .as_ref()
        .is_some_and(|r| text.get(r.clone()).is_none())
    {
        return Err(Error::Invalid);
    }
    provider
        .passage(text, focus)?
        .map(|range| {
            Ok(Snippet {
                start: range.start,
                text: text.get(range).ok_or(Error::Invalid)?,
            })
        })
        .transpose()
}
