//! Optional, offline scanner interface. No detection engine is bundled.
//! Scan individual fields separately. Never log input or captured values.

use std::ops::Range;

/// Which part of a record is being inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Shell command before expansion.
    Command,
    /// Working directory in the native path encoding.
    Directory,
    /// One attribute associated with a record.
    Metadata,
    /// Unstructured text without shell semantics.
    Text,
}

/// Borrowed input. Deliberately has no `Debug` implementation.
pub struct Input<'a> {
    /// Selects the interpretation of this field.
    pub field: Field,
    /// Original, potentially non-UTF-8 data.
    pub bytes: &'a [u8],
}

/// Map Gitleaks rule IDs or `TruffleHog` detector IDs to stable, non-secret labels.
/// Byte offsets refer to the original field, if known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable rule label that contains no user input.
    pub detector: &'static str,
    /// Half-open byte offsets into the original input when known.
    pub span: Option<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of inspecting one field. Only [`Self::Clean`] indicates a completed negative scan.
#[must_use = "Only Clean means a scan completed without findings"]
pub enum Outcome {
    /// No scanner was configured.
    Disabled,
    /// The provider could not complete the scan.
    Unavailable,
    /// The configured rules completed without a match.
    Clean,
    /// The provider could not determine safe match boundaries.
    Ambiguous,
    /// A first finding and any additional findings, so a positive result is never empty.
    Detected(Finding, Vec<Finding>),
}

/// Implementations must not verify credentials remotely or retain input.
pub trait Provider: Send + Sync {
    /// Inspect one borrowed field without performing network verification.
    fn scan(&self, input: Input<'_>) -> Outcome;
}

/// Placeholder for applications that have no configured detection engine.
#[derive(Debug, Default)]
pub struct Noop;

impl Provider for Noop {
    fn scan(&self, _: Input<'_>) -> Outcome {
        Outcome::Disabled
    }
}

/// Screen primary text, string fields and tag values after extraction.
/// Identifiers and attribute names must already be public.
/// # Errors
/// Reject any result other than an explicit clean verdict.
pub fn screen(record: &crate::Record, provider: &dyn Provider) -> Result<(), crate::Error> {
    for value in std::iter::once(&record.text)
        .chain(record.fields.values())
        .chain(record.tags.values().flatten())
    {
        if provider.scan(Input {
            field: Field::Text,
            bytes: value.as_bytes(),
        }) != Outcome::Clean
        {
            return Err(crate::Error::Blocked);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_never_claims_to_have_scanned() {
        let provider: &dyn Provider = &Noop;
        for field in [
            Field::Command,
            Field::Directory,
            Field::Metadata,
            Field::Text,
        ] {
            for bytes in [b"".as_slice(), b"password=synthetic-canary", b"\xff\n"] {
                let result = provider.scan(Input { field, bytes });
                assert_eq!(result, Outcome::Disabled);
                assert!(!format!("{result:?}").contains("synthetic-canary"));
            }
        }
    }

    #[test]
    fn caller_can_supply_an_offline_provider() {
        struct Fixture;
        impl Provider for Fixture {
            fn scan(&self, input: Input<'_>) -> Outcome {
                Outcome::Detected(
                    Finding {
                        detector: "test-rule",
                        span: Some(0..input.bytes.len()),
                    },
                    vec![],
                )
            }
        }
        let provider: Box<dyn Provider> = Box::new(Fixture);
        let result = provider.scan(Input {
            field: Field::Text,
            bytes: b"synthetic-canary",
        });
        assert!(matches!(result, Outcome::Detected(_, _)));
        assert!(!format!("{result:?}").contains("synthetic-canary"));
    }
}
