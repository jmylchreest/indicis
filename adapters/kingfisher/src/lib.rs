//! Optional offline detector.
#![forbid(unsafe_code)]
#[cfg(all(test, feature = "kingfisher"))]
mod tests {
    use indicis::secrets::{Field, Input, Outcome, Provider};
    #[test]
    fn repeat_detection() {
        let scanner = super::Detector::new().expect("compile rules");
        for _ in 0..2 {
            assert!(matches!(
                scanner.scan(Input {
                    field: Field::Command,
                    bytes: format!("export GITHUB_TOKEN=ghp_{}", "z8cT2vX7kF4a".repeat(3))
                        .as_bytes()
                }),
                Outcome::Detected(..)
            ));
        }
    }
}

#[cfg(feature = "kingfisher")]
use indicis::secrets::{Finding, Input, Outcome, Provider};
#[cfg(feature = "kingfisher")]
use kingfisher_scanner::{RulesDatabase, Scanner, ScannerConfig, get_builtin_rules};

/// Reusable, offline scanner. No credential validation.
#[cfg(feature = "kingfisher")]
pub struct Detector(Scanner);
#[cfg(feature = "kingfisher")]
impl Detector {
    /// Compile the bundled rule set once.
    /// # Errors
    /// Returns unavailable on rule or native engine errors.
    pub fn new() -> Result<Self, indicis::Error> {
        let failed = |_| indicis::Error::Unavailable;
        let rules = get_builtin_rules(None).map_err(failed)?;
        let db =
            RulesDatabase::from_rule_collection(rules).map_err(|_| indicis::Error::Unavailable)?;
        Ok(Self(Scanner::with_config(
            std::sync::Arc::new(db),
            ScannerConfig {
                redact_secrets: true,
                enable_dedup: false,
                ..Default::default()
            },
        )))
    }
}
#[cfg(feature = "kingfisher")]
impl Provider for Detector {
    fn scan(&self, input: Input<'_>) -> Outcome {
        if input.bytes.len() > 1 << 20 {
            return Outcome::Unavailable;
        }
        match self.0.scan_bytes(input.bytes) {
            Err(_) => Outcome::Unavailable,
            Ok(v) if v.is_empty() => Outcome::Clean,
            Ok(_) => Outcome::Detected(
                Finding {
                    detector: "kingfisher",
                    span: None,
                },
                Vec::new(),
            ),
        }
    }
}
