//! Optional, offline scanner interface. No detection engine is bundled.
//! Scan individual fields separately. Never log input or captured values.

use std::ops::Range;

/// Which part of a record is being inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Command,
    Directory,
    Metadata,
    Text,
}

/// Borrowed input. Deliberately has no Debug implementation.
pub struct Input<'a> {
    pub field: Field,
    pub bytes: &'a [u8],
}

/// Map Gitleaks rule IDs or TruffleHog detector IDs to stable, non-secret labels.
/// Byte offsets refer to the original field, if known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub detector: &'static str,
    pub span: Option<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "Only Clean means a scan completed without findings"]
pub enum Outcome {
    Disabled,
    Unavailable,
    Clean,
    Ambiguous,
    Detected(Finding, Vec<Finding>),
}

/// Implementations must not verify credentials remotely or retain input.
pub trait Provider: Send + Sync {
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
