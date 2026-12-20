//! Local search interfaces for Indicis.
//!
//! Enable the `secrets` feature to supply a pre-indexing provider.
//! The bundled placeholder always reports that scanning is disabled.

#[cfg(feature = "secrets")]
pub mod secrets;

mod analysis;
mod engine;
mod reader;
pub use analysis::{Analyzer, Token};
pub use engine::*;
pub use reader::*;

/// Errors intentionally carry no user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Input violates the format or schema.
    Invalid,
    /// Resource budget exceeded.
    Limit,
    /// Required data unavailable.
    Unavailable,
    /// Query cancelled or obsolete.
    Cancelled,
    /// Scan did not return a clean verdict.
    Blocked,
}
