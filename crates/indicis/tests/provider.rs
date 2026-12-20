//! Exercise scanner policy through the public API.
#![cfg(feature = "secrets")]

use indicis::secrets::{Field, Input, Noop, Outcome, Provider};

#[test]
fn requiring_a_clean_scan_rejects_the_placeholder() {
    let provider: &dyn Provider = &Noop;
    let result = provider.scan(Input {
        field: Field::Command,
        bytes: b"git status",
    });
    assert!(!matches!(result, Outcome::Clean));
    assert_eq!(result, Outcome::Disabled);
}
