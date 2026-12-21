# Optional secrets feature

## Current implementation

The [provider interface](../crates/indicis/src/secrets.rs) is behind the optional Cargo feature `secrets`. The core supplies `Noop`, which always returns `Disabled`. The [Kingfisher adapter](../adapters/kingfisher/src/lib.rs) builds separately with Rust 1.99 or newer. It uses the built-in medium-or-higher rules, redacted results, repeated detection and no credential validation. `Index::checked_upsert` requires a clean verdict for the primary text and each string attribute. Ordinary writes, snapshot installation and the CLI assume caller-screened data. Scan sensitive sources before creating embeddings. A caller must distinguish disabled scanning from a completed clean scan. When scanning is required, reject a disabled or unavailable provider. Never report an audit as successful when no scan ran.

The adapter accepts a borrowed field and bytes. Map Gitleaks rule IDs and TruffleHog detector names to static labels with optional byte spans. Do not retain raw matches, verification payloads or input. The remaining sections describe future evaluation.

## Adapter dependency audit

Kingfisher 5.0.2 depends on `kingfisher-rules`, which uses `liquid-core` 0.26.11. Its `anymap2` dependency is [unmaintained](https://rustsec.org/advisories/RUSTSEC-2026-0319.html). The advisory has no patched release. Track the [upstream replacement](https://github.com/cobalt-org/liquid-rust/pull/647) and rerun `cargo deny --manifest-path adapters/kingfisher/Cargo.toml --all-features check advisories` when updating the adapter. The core workspace does not include this dependency.

## Rust candidates reviewed on 20 December 2026

| Candidate | Relationship | Decision |
| --- | --- | --- |
| [MongoDB Kingfisher](https://github.com/mongodb/kingfisher) | Independent Rust implementation. The embeddable package is `kingfisher-scanner`. Validation is optional. | First technical trial in detection-only mode. Measure Vectorscan build requirements, Windows support, size and startup. No assumption of Gitleaks rule parity. |
| [New Relic Rusty Hog](https://github.com/newrelic/rusty-hog) | Derived from the earlier Python TruffleHog | Historical reference. Check maintenance and current detector coverage before any trial. |
| [secret-guard](https://docs.rs/secret-guard/latest/secret_guard/index.html) | Advertises Gitleaks-compatible detectors for model traffic | Compatibility lead only. Adoption, release maturity and handling of shell inputs remain unverified. |
| [Nosey Parker](https://github.com/praetorian-inc/noseyparker) | Independent Rust scanner | Archived upstream in April 2026. Exclude from new dependencies. |

A Linux release probe on 20 December 2026 used Rust 1.100.1 and kingfisher-scanner 5.0.2 with default features disabled. The scanner harness was 459,768 bytes disabled and 20,376,784 bytes enabled. One run took 31.6 seconds to initialise and 11.3 ms for 100 passes over [20 short synthetic lines](../adapters/kingfisher/samples.txt). Four lines per pass triggered findings. The public AWS example identifier alone was missed. A separate generated GitHub-style token triggered twice. These observations measure the harness, exclude real history and say little about recall. Reuse an initialised detector. Do not compile rules on each shell invocation.

```sh
cd adapters/kingfisher
cargo test --locked --release
cargo run --locked --release --no-default-features
cargo run --locked --release
```

Review the native build, bundled rule licences, scanner-internal copies and cache behaviour before redistribution. Require active maintenance, independent usage, a reviewed dependency tree and measurable coverage before selection.

## First experiment

Use [Gitleaks](https://github.com/gitleaks/gitleaks) as the established reference implementation for offline audit and rule conformance. Pin a tested release and its TOML rules. Invoke the official executable through stdin for bulk audit only, with trusted config, redacted results and no raw diagnostics or persisted reports. Verify coverage for streams without filenames and handle tool errors separately from findings. Keep [TruffleHog](https://github.com/trufflesecurity/trufflehog) as a secondary benchmark with verification disabled. Never submit history or suspected credentials to external services.

For capture compare a long-lived local Gitleaks Go library helper against a small in-process Rust implementation of an explicitly supported rule subset. No process launch per command. Prefer the official engine if measured footprint, packaging and startup work across platforms. A Rust subset is independent software, not Gitleaks parity. Check licences and produce a machine-readable report of unsupported rules, patterns, entropy semantics and allowlists. Disable publication when required rules cannot load. Run differential fixtures against the official engine and Aide cases before adopting any subset. Additional shell context checks remain necessary whichever backend wins. No unreviewed third-party scanner port.

Expose an adapter accepting field kind and borrowed input, returning clean, detected, ambiguous or unavailable with static rule IDs and ranges only. Never expose raw matched values through errors or Debug. Allow locally configured extra rules, rule-specific exclusions and in-process custom detectors. Reject invalid or oversized expressions and report unsupported rules. Do not load executable rules or config from shared history.

The shell adapter handles literal quoting, concatenation, flags, header context, URLs and placeholders without evaluation. Scan each field independently, then check for repeated sensitive values across fields in transient memory. Translate ambiguous boundaries into a policy decision for the consumer. Histories skip unsafe or unavailable writes. A retrospective hit requires review before purge. The search library never deletes data.

## Acceptance gates

- Adapt [Aide fixtures](https://github.com/jmylchreest/aide/blob/main/aide/pkg/secrets/redact_test.go) for mixed quoting, multiline values, punctuation, repeated copies, Basic authentication and safe placeholder lookalikes. Include benign commands and false-positive rates.
- Measure added stripped binary size, memory, rule compilation, cold one-shot latency, warm p95 per command and bulk audit throughput. Compare identical corpora and rule coverage. No small or fast claim before measurement.
- Assert no canary in logs, debug output, reports, persisted indexes or crash messages. Verify no network or child process on capture. Confirm a build without this feature has no scanner dependencies.
