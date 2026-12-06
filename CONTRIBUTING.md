# Contributing to Glass

## Before you start

Install stable Rust with `rustfmt` and Clippy. Install Chrome or Chromium when
you need to run browser tests.

Read the [documentation style](docs/documentation-style.md) before you edit a
user guide. Read the [maintainer handbook](docs/maintainers/README.md) before
you add or classify a Markdown document. Keep commands, field names, and
status statements exact. Update the [documentation index](docs/INDEX.md) and
regenerate its catalog whenever a Markdown page or its section structure
changes.

## Build and test

Use the package-scoped loop while editing. It avoids compiling examples and
integration-test binaries on every save:

```console
scripts/check-rust-workspace.sh fast-check
scripts/check-rust-workspace.sh fast-build
```

To run unit tests without building the complete target inventory:

```console
scripts/check-rust-workspace.sh fast-test
```

Native release binaries are an opt-in workflow because they are not current
release deliverables and consume one runner on each supported OS. Dispatch the
workflow manually when platform binary artifacts or release-mode smoke tests
are needed:

```console
gh workflow run native-binaries.yml --ref <branch>
```

The workflow builds both `glass-dev` entry points (`glass` and
`glass-browser`) for Linux, macOS, and Windows, then uploads short-lived
validation artifacts. It is not part of the normal CI or crates release gate.

While GitHub Actions is unavailable, or before opening a PR, run the local
Linux gates. The script uses `cargo-nextest`, `cargo-deny`, and `cargo-audit`
(installing prebuilt copies when needed) and will use mold and sccache if they
are on `PATH`. See `scripts/cargo-config.local.toml.example` for the mold
linker flags. macOS, Windows, Playwright connect smokes, fuzz, and native
certification are not covered:

```console
scripts/ci-local.sh
scripts/ci-local.sh --build-core smokes
```

Run the full certification before merging or releasing:

```console
cargo test --all-targets --locked
cargo fmt --all -- --check
python3 scripts/check-feature-parity.py
cargo clippy --all-targets --all-features --locked -- -D warnings
```

Run the browser test only when a supported browser is available:

```console
GLASS_E2E=1 cargo test --test browser_smoke -- --nocapture
```

The test uses a local fixture. It does not use a public site.

## Code rules

- Keep each change focused.
- Use four spaces for indentation and the default `rustfmt` format.
- Use typed structures and `Result` for fallible operations.
- Use `tracing` for diagnostics.
- Write intentional CLI results to stdout.
- Keep network and browser tests explicit.
- Put unit tests beside the module under test.
- Put end-to-end tests in `tests/`.
- Update the relevant guide and changelog for user-visible behavior.
- Do not add a platform to the support contract without release evidence.

## Documentation rules

Use short sentences and active voice. State the default, limit, failure result,
and recovery action. Do not use internal planning text in user guides. Do not
make claims that the current tests do not support.

Check documentation changes with:

```console
git diff --check
scripts/release-certify.sh
```

For source changes, the common certification command runs the full source,
documentation, packaging, and fuzz-workspace gates used by CI. Markdown-only
pull requests use the dedicated Documentation wiki workflow, which checks the
catalog, routes, package README metadata, and local links, then reports page and
section changes. Mixed source and documentation changes still run full source
CI. Platform fixtures, client smokes, and dependency audits remain CI-owned
checks.

Build both debug binaries before the coverage check. Update the complete CLI,
MCP, example, or Rust module reference in the same change that alters its
inventory. Internal delivery evidence belongs in the tracked `internal-docs/`
folder; commit internal documents only there, and amend current behavior in
the role-based guides linked from `docs/INDEX.md`.

## Commit and review

Use a short conventional commit subject. Examples:

```text
docs(cli): clarify target selection
fix(browser): reject stale target references
test(daemon): cover lease expiry
```

A change request must include:

- the behavior and reason for the change;
- the validation commands;
- the related issue; and
- a terminal screenshot or recording for a TUI change.

## Sensitive data

Do not commit browser profiles, cookies, screenshots with private data,
credentials, or logs from an authenticated session.
