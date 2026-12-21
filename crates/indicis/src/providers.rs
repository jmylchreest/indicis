//! Optional, synchronous extension points. Providers are trusted application code.
//! Keep the same analyser and embedding configuration for ingestion and queries.

#[cfg(doctest)]
#[doc = include_str!("../../../docs/extraction.md")]
mod guide {}

mod objects;
mod results;
pub use crate::Storage;
#[cfg(feature = "secrets")]
pub use crate::secrets::Provider as SecretScanner;
pub use objects::*;
pub use results::*;

use crate::{Analyser, Changes, Error, Filter, Metric, Record, Request, Token, Vector};
use zeroize::Zeroizing;

/// One input can produce zero or more records. Propagate sink failures immediately.
pub trait Extractor<Input> {
    /// Emit records in stable order.
    /// # Errors
    /// Reject malformed input and propagate cancellation and sink errors.
    fn extract(
        &self,
        input: Input,
        emit: impl FnMut(Record) -> Result<(), Error>,
    ) -> Result<(), Error>;
}

/// A UTF-8 document with caller-assigned identity.
pub struct PlainText<'a> {
    /// Source namespace.
    pub namespace: &'a str,
    /// Stable document identifier.
    pub id: &'a str,
}

impl Extractor<&[u8]> for PlainText<'_> {
    fn extract(
        &self,
        input: &[u8],
        mut emit: impl FnMut(Record) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if input.len() > 1 << 20 {
            return Err(Error::Limit);
        }
        emit(Record::new(
            self.namespace,
            self.id,
            std::str::from_utf8(input).map_err(|_| Error::Invalid)?,
        ))
    }
}

/// Stage one source for a single database commit. The preparation callback can
/// add derived fields or cancel extraction. Use a final screening step if needed.
/// # Errors
/// Discards all staged records on failure, duplicate identity or exceeding the record budget.
pub fn stage<I>(
    extractor: &impl Extractor<I>,
    input: I,
    limit: usize,
    mut prepare: impl FnMut(&mut Record) -> Result<(), Error>,
) -> Result<Changes, Error> {
    let mut batch = Changes::default();
    let mut keys = std::collections::BTreeSet::new();
    let mut status = Ok(());
    extractor.extract(input, |mut record| {
        status = status.and_then(|()| {
            if batch.records.len() >= limit {
                return Err(Error::Limit);
            }
            prepare(&mut record)?;
            record.validate()?;
            if !keys.insert((record.namespace.clone(), record.id.clone())) {
                return Err(Error::Invalid);
            }
            batch.records.push(record);
            Ok(())
        });
        status
    })?;
    status?;
    Ok(batch)
}

/// Versioned terms for an exact, precomputed keyword field.
pub trait TextAnalyser {
    /// Return terms with byte spans in the original input.
    /// # Errors
    /// Reject excessive input or unsupported text.
    fn analyse(&self, text: &str) -> Result<Vec<Token>, Error>;
}
impl TextAnalyser for Analyser {
    fn analyse(&self, text: &str) -> Result<Vec<Token>, Error> {
        Ok(self.tokens(text))
    }
}

/// Use a versioned attribute name to keep distinct tokenisation profiles separate.
pub struct Terms<A> {
    /// Attribute name, for example `identifiers-v1`.
    pub field: String,
    /// Shared document and query analyser.
    pub analyser: A,
}
impl<A: TextAnalyser> Terms<A> {
    fn values(&self, text: &str) -> Result<Vec<String>, Error> {
        if text.len() > 1 << 20 {
            return Err(Error::Limit);
        }
        let mut values = Zeroizing::new(Vec::new());
        let mut bytes = 0usize;
        for mut token in self.analyser.analyse(text)? {
            if token.term.is_empty()
                || token.start >= token.end
                || text.get(token.start..token.end).is_none()
            {
                return Err(Error::Invalid);
            }
            bytes = bytes.saturating_add(token.term.len());
            if bytes > 1 << 20 || values.len() >= 4096 {
                return Err(Error::Limit);
            }
            values.push(std::mem::take(&mut token.term));
        }
        values.sort_unstable();
        values.dedup();
        Ok(std::mem::take(&mut *values))
    }

    /// Precompute distinct terms from primary text once.
    /// # Errors
    /// Fails on invalid terms or an existing attribute.
    pub fn index(&self, record: &mut Record) -> Result<(), Error> {
        if self.field.is_empty() || self.field.len() > 256 || record.present(&self.field) {
            return Err(Error::Invalid);
        }
        record
            .tags
            .insert(self.field.clone(), self.values(&record.text)?);
        Ok(())
    }
}

/// Parse a host query into the engine's validated request model.
pub trait QueryParser {
    /// # Errors
    /// Reject malformed or unsupported input.
    fn parse(&self, text: &str) -> Result<Request, Error>;
}
/// Use the built-in explicit expression syntax.
pub struct Syntax;
impl QueryParser for Syntax {
    fn parse(&self, text: &str) -> Result<Request, Error> {
        Request::parse(text)
    }
}
impl<A: TextAnalyser> QueryParser for Terms<A> {
    fn parse(&self, text: &str) -> Result<Request, Error> {
        if text.len() > 4096 {
            return Err(Error::Limit);
        }
        let values = self.values(text)?;
        if values.len() > 127 {
            return Err(Error::Limit);
        }
        if values.is_empty() {
            return Err(Error::Invalid);
        }
        let mut q = Request::default();
        q.filter = Filter::All(
            values
                .into_iter()
                .map(|v| Filter::Eq(self.field.clone(), v))
                .collect(),
        );
        Ok(q)
    }
}

/// An application-owned model. Returning a vector does not grant access to it.
pub trait EmbeddingProvider {
    /// Produce coordinates in one fixed embedding space.
    /// # Errors
    /// Fail if the model is unavailable.
    fn embed(&self, text: &str) -> Result<Vec<f32>, Error>;
}
/// A named vector field with a fixed dimension and model.
pub struct Embeddings<P> {
    /// Versioned vector attribute.
    pub field: String,
    /// Expected number of coordinates.
    pub dimensions: usize,
    /// Host model.
    pub provider: P,
}
impl<P: EmbeddingProvider> Embeddings<P> {
    fn values(&self, text: &str) -> Result<Vec<f32>, Error> {
        if !(1..=16384).contains(&self.dimensions)
            || self.field.is_empty()
            || self.field.len() > 256
            || matches!(self.field.as_str(), "text" | "time")
        {
            return Err(Error::Invalid);
        }
        let mut values = Zeroizing::new(self.provider.embed(text)?);
        if values.len() != self.dimensions || values.iter().any(|x| !x.is_finite()) {
            return Err(Error::Invalid);
        }
        Ok(std::mem::take(&mut *values))
    }
    /// Embed already screened primary text.
    /// # Errors
    /// Rejects invalid coordinates or a conflicting attribute.
    pub fn index(&self, record: &mut Record) -> Result<(), Error> {
        if record.present(&self.field) {
            return Err(Error::Invalid);
        }
        record
            .vectors
            .insert(self.field.clone(), self.values(&record.text)?);
        Ok(())
    }
    /// Build a vector for a semantic or hybrid request.
    /// # Errors
    /// Rejects invalid coordinates or model failure.
    pub fn query(&self, text: &str, metric: Metric) -> Result<Vector, Error> {
        Ok(Vector {
            field: self.field.clone(),
            values: self.values(text)?,
            metric,
        })
    }
}
