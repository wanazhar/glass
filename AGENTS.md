# Repository Guidelines

## Project Structure & Module Organization

This is a Rust 2024 workspace. `crates/glass-browser` contains the reusable browser library and standalone browser binary, while `crates/glass-dev` contains the complete development workspace. Runtime code is grouped by concern:

- `crates/glass-browser/src/browser/`: browser lifecycle, raw CDP/WebSocket calls, DOM/accessibility parsing, native backend adapters, mouse events, and profiles.
- `crates/glass-browser/src/cli/`: browser CLI argument definitions and dispatch/session orchestration.
- `crates/glass-browser/src/mcp/`: JSON-RPC/MCP stdio server.
- `crates/glass-browser/src/tui/`: standalone browser Ratatui terminal interface.
- `crates/glass-dev/src/development/`: project files, PTYs, events, actors, graphs, replay, and experiments.
- `crates/glass-dev/src/tui/`: Glass Development Workspace terminal interface.
- `crates/glass-browser/tests/fixtures/` and `crates/glass-browser/tests/browser_smoke.rs`: local browser fixture coverage; the smoke test is opt-in with `GLASS_E2E=1`.
- `Cargo.toml` and `Cargo.lock`: workspace dependency and reproducible-build metadata.

Focused unit tests live beside the module under test; use crate-level `tests/` directories for end-to-end behavior and `crates/glass-browser/examples/` for repeatable local browser tools.

### Resident agent harness

Resident agents run on the `glass-core` engine. The wiring is:

- `crates/glass-dev/src/resident_harness.rs` adapts resident options for the
  sole supported engine, Glass Core.
- `crates/glass-dev/src/core_runtime.rs` drives `glass-core runtime` over its
  documented JSON-RPC 2.0 host protocol and executes every `tool/execute` call
  through the governed router.
- `crates/glass-dev/tests/fixtures/fake_glass_core_runtime.py` is an offline
  stand-in for the engine. Adapter tests use it, so they need no provider
  account; they skip when `python3` is unavailable.

Glass is collaboration-first. Keep product copy focused on what a human and an
agent can do together, and keep safety text about legibility, revisions,
attribution, and reversibility rather than about limiting a trusted
collaborator.

## Build, Test, and Development Commands

- `cargo check -p glass-browser --lib --locked` and `cargo check -p glass-dev --lib --bins --locked` are the fast package-scoped edit checks.
- `cargo check -p glass-core --locked` checks the separately installable Core package from the shared root workspace.
- `cargo test -p glass-dev --lib core_runtime --locked` and `cargo test -p glass-dev --lib resident_harness --locked` run the resident harness adapter tests, including the offline fake-engine fixture. Cargo accepts only one test-name filter per invocation.
- `cargo build -p glass-dev --bin glass --locked` builds the development TUI without examples or integration-test binaries.
- `cargo build` compiles the workspace default members; use an explicit package and binary when iterating.
- `cargo build --profile core-release -p glass-core --bin glass-core --locked` builds the Core binary with its size-oriented full-LTO profile.
- `cargo run -p glass-dev --bin glass -- --help` lists the implemented CLI options and subcommands. A bare workspace `cargo run` is ambiguous because the workspace has several binaries.
- `cargo run -p glass-dev --bin glass -- install-chromium` downloads the managed Chromium build; Chromium-backed flows otherwise require Chrome/Chromium and use CDP port `9222` by default.
- `cargo run -p glass-dev --bin glass -- "navigate to https://example.com"` runs a one-shot browser prompt; subcommands include `navigate`, `click`, `type`, `screenshot`, `text`, `dom`, `observe`, `scroll`, and `evaluate`.
- `cargo run -p glass-dev --bin glass -- profiles` and `cargo run -p glass-dev --bin glass -- delete-profile NAME` manage profiles; `cargo run -p glass-dev --bin glass -- --mcp` starts the real MCP server over stdio; `cargo run -p glass-dev --bin glass` starts the TUI.
- `--interaction human` (default) sends bounded smooth pointer paths; `--interaction fast` sends direct pointer events for throughput tests.
- `cargo test` tests the workspace default members; `cargo test --workspace --all-targets --locked` is the full workspace target validation; coverage has no enforced threshold.
- `GLASS_E2E=1 cargo test -p glass-browser --test browser_smoke -- --nocapture` runs the local-Chrome end-to-end smoke test.
- `cargo fmt --all -- --check` verifies formatting; `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` checks lint cleanliness.
- `cargo build --release` builds the performance-oriented default-member release; `cargo build --profile release-size` builds the stripped default-member size-oriented profile.
- `scripts/ci-local.sh` runs the Linux fmt, clippy, nextest, deny/audit, and Glass Core smoke gates locally, using mold and sccache when they are available.
- `GLASS_BENCH_ITERATIONS=50 cargo run -p glass-browser --release --example benchmark` measures warm-session operations; see benchmarks/README.md for Playwright comparison.

## Coding Style & Naming Conventions

Use `rustfmt` defaults, four-space indentation, `snake_case` for functions/modules, `UpperCamelCase` for types, and `SCREAMING_SNAKE_CASE` for constants. Prefer typed structs and `Result`-based error propagation. Use `tracing` for diagnostics and reserve `println!` for intentional CLI output.

## Testing Guidelines

Name tests after the behavior they verify, such as `parse_accessibility_tree_handles_empty_nodes`. Cover parser, profile, and command-dispatch logic with deterministic tests; keep Chrome/network smoke tests explicit and isolated.

## Commit & Pull Request Guidelines

Use short, imperative, focused conventional commits, for example
`fix: handle CDP timeouts`. Pull requests should explain the behavior change,
list validation commands, link the relevant issue, and include a terminal
screenshot or recording for TUI changes.

For documentation changes, follow the versioned [maintainer
handbook](docs/maintainers/README.md). Public Markdown outside `internal-docs/`
is covered by the repository documentation inventory; current guides must be
routed from `docs/INDEX.md`, and generated material must keep its scope
explicit. Update the [documentation index](docs/INDEX.md) and regenerate
`docs/documentation-catalog.json` in the same change. Run
`python3 scripts/check-documentation-wiki.py --base <base-sha>` to review page,
heading, anchor, and body-only changes; this reports structure, not semantic
freshness.

Keep the workspace and worktrees clean. Internal working documents, including
plans, reviews, handoffs, status notes, audits, and verification reports, must
be written and stored only in `internal-docs/` at the repository root. Commit
internal documents only in that folder; never write them anywhere else in the
repository.

## Security & Configuration Tips

CDP provides control over the browser. Use `--incognito` for disposable sessions, avoid committing screenshots or profile data, and do not log cookies, page secrets, or evaluated user input. Set `RUST_LOG` when debugging tracing output.
