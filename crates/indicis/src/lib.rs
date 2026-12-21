//! Local search interfaces for Indicis.
//!
//! Enable the `secrets` feature to supply a pre-indexing provider.
//! The bundled placeholder always reports that scanning is disabled.

#[cfg(feature = "secrets")]
pub mod secrets;

#[cfg(feature = "providers")]
pub mod providers;

mod analysis;
mod engine;
mod reader;
pub mod v1;
pub use analysis::{Analyser, Token};
pub use engine::*;
pub use reader::*;

/// Errors intentionally carry no user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Input violates the format or schema.
    Invalid,
    /// Resource budget exceeded.
    Limit,
    /// Immutable object already exists.
    AlreadyExists,
    /// Required data unavailable.
    Unavailable,
    /// Query cancelled or obsolete.
    Cancelled,
    /// An in-process cursor lost its snapshot or access revision.
    Expired,
    /// Scan did not return a clean verdict.
    Blocked,
}

/// Stable version-one JSON exchange used by the CLI and native bindings.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    /// Wire format. Must be one.
    pub version: u8,
    #[serde(default)]
    /// Client policy and ranking.
    pub weights: Weights,
    /// Pre-screened input, last upsert wins.
    pub records: Vec<Record>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Ordered requests.
    pub queries: Vec<Request>,
}

impl Batch {
    /// Execute requests over caller-authorised records in input query order.
    /// # Errors
    /// Rejects unsupported versions, invalid records and invalid batches.
    pub fn execute(self) -> Result<Vec<Results>, Error> {
        if self.version != 1 {
            return Err(Error::Invalid);
        }
        let mut index = Index::new(self.weights)?;
        for r in self.records {
            index.upsert(r)?;
        }
        index.search_batch(&self.queries, |_, _| true)
    }
}
