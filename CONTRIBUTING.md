# Contributing to Indicis

Work from the repository root. Run `./.aide/bin/aide decision context` first when using Aide. Record architectural changes in this project's Aide store and update the relevant design document in the same pull request. Keep private Aide data out of Git.

## Before review

- Use a focused branch, imperative Conventional Commits and a squash pull request against an up-to-date main. Include the motivation and test results.
- Update the [changelog](CHANGELOG.md) for user-visible changes. Read docs at the same tag as the code. Keep examples synthetic and diagrams in source form.
- Check spelling with `typos`, repository links with `lychee --offline README.md CONTRIBUTING.md CHANGELOG.md 'docs/**/*.md'` and staged content with `gitleaks git --pre-commit --redact --staged`. Never include real shell histories, tokens or raw scanner findings.

Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo nextest run --workspace --all-features`, `cargo test --workspace --doc --all-features` and `cargo deny check`. Test both default and all features on Rust 1.85 and stable. Commit both binary workspace lockfiles. Test the separate scanner workspace on its own compiler floor. Put package guidance beside the crate and cross-cutting design in docs/.

Keep the core synchronous. Use typed errors and tracing when needed. Keep sensitive inputs out of diagnostics. Add property tests for ranking invariants, snapshots for stable structured output and Criterion or Divan baselines when those paths exist. Before publishing, check semver and use release-plz for version and changelog updates. Publishing is currently disabled.

## Repository settings

Protect main with required pull requests, current status checks and stale approval dismissal where the GitHub plan supports it. Pin Actions to full SHAs with version comments. Keep workflow permissions empty and grant minimum per-job access. Use vMAJOR.MINOR.PATCH tags and keep development snapshots distinct from stable releases.

The weekly workflow runs audit, Miri and separate address and thread sanitizer jobs with Rust UB checks. Coverage runs on main. Set the repository variable `CODECOV_ENABLED=true` only after configuring Codecov OIDC for this private repository.
