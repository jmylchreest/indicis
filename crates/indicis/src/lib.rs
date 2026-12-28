//! Search local records with [`Index`] or read a static website index with [`Reader`].
//!
//! # Search an in-memory collection
//!
//! ```
//! # fn main() -> Result<(), indicis::Error> {
//! use indicis::{Index, Record, Request};
//! let mut index = Index::default();
//! index.upsert(Record::new("work", "deploy", "kubectl logs -n production"))?;
//! let hits = index.search(&Request::literal("prod ctl"), |source, _| source == "work")?;
//! assert_eq!(hits.hits[0].id, "deploy");
//! # Ok(())
//! # }
//! ```
//!
//! Enable the `secrets` feature to supply a pre-indexing provider.
//! The bundled placeholder always reports that scanning is disabled.

#[cfg(feature = "secrets")]
pub mod secrets;

#[cfg(feature = "providers")]
pub mod providers;

mod analysis;
pub mod composition;
mod engine;
mod external;
#[cfg(feature = "durable")]
#[doc(hidden)]
pub mod install;
mod memory;
#[cfg(feature = "static")]
mod reader;
mod spill;
mod unicode17;
pub mod v1;
pub use analysis::{Analyser, Token};
pub use engine::*;
#[cfg(not(feature = "durable"))]
pub use memory::MemoryBudget;
pub use memory::{ResourceLimits, ResourceUsage, StaticQueryLimits};
#[cfg(feature = "static")]
pub use reader::*;
pub use spill::{OffloadOptions, OffloadPool, SpillHandle};

// Keep lower-case content-addressed paths stable across digest crate versions.
fn digest_path(prefix: &str, digest: &[u8], suffix: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut name = String::with_capacity(prefix.len() + digest.len() * 2 + suffix.len());
    name.push_str(prefix);
    for &byte in digest {
        name.push(char::from(HEX[usize::from(byte >> 4)]));
        name.push(char::from(HEX[usize::from(byte & 15)]));
    }
    name.push_str(suffix);
    name
}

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

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid input, schema or index format",
            Self::Limit => "resource limit exceeded",
            Self::AlreadyExists => "the destination already exists",
            Self::Unavailable => "required data or feature unavailable",
            Self::Cancelled => "operation cancelled or superseded",
            Self::Expired => "the snapshot or access revision has expired",
            Self::Blocked => "secret screening did not return a clean verdict",
        })
    }
}

impl std::error::Error for Error {}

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

/// Modules compiled into this binary. Runtime policy may enable a subset.
#[must_use]
pub const fn build_capabilities() -> &'static [&'static str] {
    &[
        "search",
        #[cfg(feature = "trigram")]
        "trigram",
        #[cfg(feature = "equality")]
        "equality",
        #[cfg(feature = "terms")]
        "terms",
        #[cfg(feature = "device-hints")]
        "device-hints",
        #[cfg(feature = "segments")]
        "segments",
        #[cfg(feature = "durable")]
        "durable",
        #[cfg(feature = "static")]
        "static",
        #[cfg(feature = "gzip")]
        "gzip",
        #[cfg(feature = "lz4")]
        "lz4",
        #[cfg(feature = "zstd")]
        "zstd",
        #[cfg(feature = "encrypted")]
        "encrypted",
        #[cfg(feature = "providers")]
        "providers",
        #[cfg(feature = "secrets")]
        "secrets",
    ]
}
