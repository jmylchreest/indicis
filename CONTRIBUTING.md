# Contributing to Indicis

Run the example and tests from the repository root with Rust 1.89 or newer.

```sh
cargo run --locked -p indicis --example search
cargo test --locked --workspace --all-features
```

For changes to the Rust engine or native ABI, [rebuild the embedded libraries](crates/native/README.md#updating-libraries) before testing Go. Run `(cd go && CGO_ENABLED=0 go test ./... && go test -race ./...)`. The Go module ships the five compressed libraries in `go/internal/native/lib`. Run `./scripts/package-purego --check` on the pinned Linux builder before tagging. CI compares all five archives and runs the Go suite on stable and the minimum Go version.

Edit browser sources in `js/src/`. Install Bun 1.4.5 and run `bun install --frozen-lockfile --ignore-scripts`, `bun run build` and `bun run test` at the repository root. Commit the generated JavaScript and matching Go and Rust copies. For changes to static search, also run the [Go and JavaScript checks](docs/static.md#verification). Explain architectural changes in the relevant guide. If you use Aide, run `./.aide/bin/aide decision context` first and record decisions locally. Keep private Aide data out of Git.

## Git hooks

`cargo test --locked -p indicis-cli --no-run` builds the development dependency `husky-rs` and sets this checkout’s Git hooks path to `.husky`. If you build outside the checkout, run `git config --local core.hooksPath .husky` instead. Install Gitleaks, rustfmt and Clippy before committing.

The pre-commit hook exports and stages [Aide decisions](.aide/shared/decisions/DECISIONS.md), scans the staged changes for secrets and checks Rust formatting and lints. **Decisions become public when pushed.** Keep sensitive details out of them. Memories and local databases stay private.

After initial Aide setup, run `./scripts/aide-share import` once. Branch changes, merges and rebases repeat the import. Without Aide the sharing steps are skipped. Set `AIDE_HOOKS=0` to skip sharing for one command while keeping the other checks.

## Before review

- Use a focused branch, imperative Conventional Commits and a squash pull request against an up-to-date main. Include the motivation and test results.
- Update the [changelog](CHANGELOG.md) for user-visible changes. Read docs at the same tag as the code. Keep examples synthetic and diagrams in source form.
- Check spelling with `typos`, repository links with `lychee --offline README.md CONTRIBUTING.md CHANGELOG.md 'docs/**/*.md'` and staged content with `gitleaks git --pre-commit --redact --staged`. Never include real shell histories, tokens or raw scanner findings.

Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo nextest run --workspace --all-features`, `cargo test --workspace --doc --all-features` and `cargo deny --all-features check`. Test both default and all features on Rust 1.89 and stable. Commit both binary workspace lockfiles. Test the separate scanner workspace on its own compiler floor. Put package guidance beside the crate and cross-cutting design in docs/.

Keep the core synchronous. Use typed errors and tracing when needed. Keep sensitive inputs out of diagnostics. Add property tests for ranking invariants, snapshots for stable structured output and Criterion or Divan baselines when those paths exist. Before publishing, check semver and use release-plz for version and changelog updates. Only the `indicis` library allows publication to crates.io. The CLI and native bindings remain private to the workspace.

## Verify the crates.io package

Run `cargo publish --dry-run --locked --registry crates-io -p indicis` from a clean checkout. CI also extracts the archive and tests it outside the checkout with every feature enabled. Neither step uploads the package.

## Publish a release

Create `go/vX.Y.Z`, `embed/go/vX.Y.Z` and `vX.Y.Z` at the same tested commit.
Push all three together with `git push --atomic origin go/vX.Y.Z embed/go/vX.Y.Z vX.Y.Z`.
Publication checks that the Go tags match the root tag. Historical commits
without `embed/go/go.mod` require only the original two tags.

Pushing a stable `vX.Y.Z` tag at the tip of `main` starts [the publishing workflow](.github/workflows/publish.yml). It checks the tagged commit against main CI, packages the crate and tests the extracted archive with all features. For a registered crate it then publishes through OIDC. Go tags, pre-releases and tag deletions do not publish. A new crate requires a manual first upload.

For a manual release, dispatch [the publishing workflow](.github/workflows/publish.yml) on `main` with the version number without the `v` prefix. By default the release tag must point at the dispatch commit and main CI must have passed for that commit. Restrict the GitHub environment `crates-io` to the `main` branch.

To publish a skipped release after `main` has advanced, select `historical` and enter its version. The workflow resolves the tag once and uses the same commit for verification and upload. It requires a commit on the history of `main`, a successful main CI run for that commit and a manifest that permits crates.io publication. Tags through 0.0.4 are ineligible. Keep existing tags intact. An [already published version](https://doc.rust-lang.org/cargo/reference/publishing.html) cannot be overwritten.

For the first upload, choose a new version and select `first_upload`. Only this job uses the `CRATE_IO_API_INDICIS` environment secret. Keep personal credentials out of GitHub Actions.

Once the crate exists, add a [trusted publisher](https://crates.io/docs/trusted-publishing) in its settings. Select GitHub, owner `jmylchreest`, repository `indicis`, workflow filename `publish.yml` and environment `crates-io-trusted`. Restrict that separate, secret-free environment to the `main` branch and `v*` tags. Remove the initial environment secret and revoke its token after switching. Leave `first_upload` unchecked for subsequent releases. The default job uses OIDC and stops if authentication fails.

Verify both modules outside the checkout. No Go registry token is needed.

```sh
GOPROXY=https://proxy.golang.org go list -m github.com/jmylchreest/indicis/go@vX.Y.Z github.com/jmylchreest/indicis/embed/go@vX.Y.Z
```


## Repository settings

Protect main with required pull requests, current status checks and stale approval dismissal where the GitHub plan supports it. Pin Actions to full SHAs with version comments. Keep workflow permissions empty and grant minimum per-job access. Use vMAJOR.MINOR.PATCH tags and keep development snapshots distinct from stable releases.

The weekly workflow runs audit, Miri and separate address and thread sanitiser jobs with Rust UB checks. Coverage runs on main. Set the repository variable `CODECOV_ENABLED=true` only after configuring Codecov OIDC for this repository.
