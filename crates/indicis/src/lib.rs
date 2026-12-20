//! Local search interfaces for Indicis.
//!
//! Enable the `secrets` feature to supply a pre-indexing provider.
//! The bundled placeholder always reports that scanning is disabled.

#[cfg(feature = "secrets")]
pub mod secrets;
