# Public documentation audit ledger — 2026-12

Branch: `docs/audit-current-codebase`. Scope: every tracked Markdown file outside `internal-docs/`.

Statuses: pending, verified-accurate, updated, rewritten. Each completed entry must name concrete claims checked and changes made.

| File | Lines | Status | Claims checked / changes |
|---|---:|---|---|
| `AGENTS.md` | 89 | updated | Checked module paths, resident harness files, Cargo workspace/default members/profiles, cargo test filter arity, bare cargo run behavior, browser smoke package, benchmark example package, fmt/clippy/ci commands. Corrected invalid two-filter cargo test command, ambiguous cargo run invocations, missing package/binary selectors, default-member-vs-workspace scope, smoke test package, and benchmark example selector.|
| `CHANGELOG.md` | 1215 | updated | Read all 1,215 lines across the Unreleased native/runtime entries and every versioned section back to 0.1.0. Verified there are no duplicate release headings, versions descend from Unreleased/0.3.14 to 0.1.0, and all local Markdown links resolve. Treated versioned entries as historical. In Unreleased, corrected Glass/Core tool ownership, normalized repeated Added/Changed/Fixed type sections without dropping any of the 33 entries, removed the superseded Pi SDK 0.84.4 update because current source has no Pi runtime and docs/INDEX.md states Glass Dev has none, and confirmed `.glass/todos/session.json` plus `--tui-live-backend/--tui-live-quality/--tui-live-fit` still exist in source. Mechanical hits for `tool/execute` and `[/]` are method/UI text, not filesystem paths.|
| `CONTRIBUTING.md` | 130 | updated | Checked fast-check/build/test modes, native-binaries workflow, ci-local arguments, browser smoke ownership, documentation rules, and scripts/release-certify.sh. Replaced the incomplete manual full-certification command list with scripts/release-certify.sh and corrected browser_smoke package selection.|
| `README.md` | 110 | updated | Checked package/binary ownership including glass-native-content-worker, native-vs-Chromium runtime boundary, cargo-binstall release assets with gh (v0.3.14 has no assets), Cargo install commands, Glass/Core responsibility boundary, docs links, version marker, and release-status wording. Corrected overbroad claim that Glass owns all tool execution: Core owns native coding tools while Glass executes workspace integrations.|
| `SECURITY.md` | 167 | updated | Checked mixed tool mode in core_runtime/runtime.rs, policy capabilities/presets, hardened host pinning implementation, runtime validation, native/Chromium split, raw CDP confirmation restriction, daemon lease/workspace constraints, and remote-loopback wording. Corrected stale host-tool-mode claim, scoped CDP/profile/attach text to Chromium, added native trust-boundary behavior, fixed the hardened example to select Chromium explicitly, and documented that native networking is not equivalent host pinning.|
| `benchmarks/README.md` | 538 | updated | Read all 538 lines. Verified terminal renderer env/frames/profiles, scorecard corpus and wrong-target mode, acceptance pins and four required adapters, prerequisite evidence enforcement, benchmark modes/iteration caps/statistical evidence/page classes/attach opt-in/latency-path names/network exclusion, popup benchmark bounds, capture env vars, fixture/schema paths, and current MCP schema measurements. Corrected the Glass MCP section: run-acceptance.mjs does not execute glass-mcp, no GLASS_E2E gate exists there, and the adapter report lacks required metrics.compact_observe_bytes, so it is standalone diagnostic evidence only. Corrected CdpBrowserSession startup wording, the normally absent crate-local binary-size fallback, and added the active 26,901-byte merged-schema budget exception.|
| `benchmarks/adapters/README.md` | 36 | updated | Read all 36 lines. Verified the adapter contract against report-schema.json, checkpoint handling, resource-null rules, dependency placement, and acceptance runner behavior. Because the present glass-scorecard.mjs diagnostic lacks metrics.compact_observe_bytes and is not executed by run-acceptance.mjs, added an explicit warning that it is not conforming acceptance evidence.|
| `clients/python/README.md` | 121 | updated | Checked constructor, daemon socket, frame parser and 4 MiB cap, initialize manifest, lease injection, close behavior, smoke/package metadata, browser helper names against the 104-tool fixture, and development helper names against live glass --mcp. Confirmed only eight project.* compatibility routes are negotiated and project.inspect/files plus agent.* fail. Corrected the overstated complete-runtime helper claim and documented the exact legacy compatibility boundary.|
| `clients/typescript/README.md` | 117 | updated | Read fully. Checked package metadata/scripts, constructor and daemon socket, newline/Content-Length frames and 4 MiB cap, initialize/capability methods, lease methods, close semantics, browser helper names against fixtures, and development helper names against the full 346-tool fixture. Confirmed the same legacy boundary as Python: only eight project.* compatibility routes are negotiated, while most project.* and all agent.* helpers are absent. Corrected the overstated complete-runtime helper claim and documented the exact boundary.|
| `crates/glass-browser-core/README.md` | 22 | verified-accurate | Checked crate feature defaults in Cargo.toml, native-engine feature contents, private implementation role, distinction from glass-core resident engine, rustdoc/package metadata, and architecture-guide link; no change needed.|
| `crates/glass-browser/README.md` | 172 | rewritten | Rewrote the incoherent 669-line file into a 172-line current package guide. Verified Cargo bins/features, BrowserSession/BrowserRuntimeSession alias, native constructors/no CDP fallback, CdpBrowserSession boundary, Firefox/Safari portable slice, CLI persistent native session help, full browser MCP count 104, measured agent-profile counts 28 native/31 Chromium, native console/network/dialog omissions, runtime support matrix, package-scoped checks, docs.rs and permanent repository links.|
| `crates/glass-core/README.md` | 48 | updated | Read fully. Verified runtime accepts protocolVersion 1 or 2, mixed/host/local tool ownership in runtime.rs, textBlockBoundaries opt-in and text_block_start emission, provider adapter kinds anthropic/openai/openai-responses in provider/mod.rs and runtime validation, workspace package/version, product installer symlink behavior, and distinction from glass-browser-core. Corrected the overbroad host-execution claim and the implication that Cargo itself builds the gc alias.|
| `crates/glass-dev/README.md` | 289 | updated | Checked installed bin inventory, update-owner implementation, package collision behavior, layout breakpoints/enums, browser-start implementation and TUI command tests, native storage/incognito behavior, Chromium attach options, MCP framing, client helper surface, resident Core mixed mode, standard tool bounds, and native one-shot defaults. Corrected helper omission, browser-only package wording, Chrome requirement, stale headed browser-start description, host-tool-mode claim, overbroad confirmation claim, and invalid --incognito native one-shot example.|
| `crates/glass-dev/assets/glass-core-system.md` | 129 | verified-accurate | Read fully. Verified resident mixed ownership, finite native bash job guidance, glass.process.start scope, dynamically registered resident glass.tools.search/call and nativeRoutes behavior in core_runtime.rs, glass.browser state/start/navigate/act/attach names and backend selection, desktop_* native tool names/descriptions in provider/mod.rs, human input lease wording, web_search/web_fetch presence, teammate completion guidance, and schema-driven catalog instruction. No inaccurate claim found.|
| `crates/glass-marble/README.md` | 272 | updated | Read all 272 lines. Verified CLI help with the built binary, mixed protocol/tool ownership, workspace/crate tools, memory/suggestion/edit behavior, two-lane routine queue and missed-run catch-up, notifications including MAX_RE_ALERTS=5, on-device voice shaping, model selection, durable atomic state plus seven daily backups, live interrupted-turn journals, prism blocked recovery, lock/health/ETag/connection/token/origin/body bounds, optimistic-send errors, Everyone retry/paging semantics, and adapter fixture requirements. Corrected backup count/location, optional build metadata, re-alert bound, and rewrote the structural text-block section because the host does not stream visible answer text or emit text_reset even though web and iOS clients accept it.|
| `crates/glass-mod-api/README.md` | 13 | verified-accurate | Checked crate has zero dependencies, is a workspace API package rather than executable, src/lib.rs exists, and extension/customization guide links resolve; no change needed.|
| `crates/glass-runtime-client/README.md` | 72 | verified-accurate | Read fully. Verified newline JSON-RPC framing, 1 MiB frame cap, child drop behavior, protocolVersion 1 acceptance, typed protocol module types/unknown events, ToolMode::Mixed requirements, resume_session expected mode, session entries cursor methods, shutdown method, convenience operation coverage, protocol reference and Python host links, and the ignored runtime subprocess test command. No inaccurate claim found.|
| `crates/glass-tui/README.md` | 12 | verified-accurate | Checked crate role/dependencies, internal workspace status, editor/layout/transcript/Markdown/syntax/terminal modules, and linked architecture/product docs; no change needed.|
| `docs/INDEX.md` | 429 | pending | Read fully. Checked package-role diagram, route tables, release/history classification, generated-catalog explanation, workspace-member links, Core/Glass boundary text, and major topic routes. Confirmed a concrete defect: glass-marble is linked twice in the workspace implementation package list, making the list internally inconsistent. Several feature claims depend on destination guides and require targeted code verification before this index can be closed.|
| `docs/action-contract.md` | 104 | pending | — |
| `docs/actions.md` | 180 | pending | — |
| `docs/architecture/README.md` | 112 | pending | — |
| `docs/architecture/automation.md` | 254 | pending | — |
| `docs/architecture/browser-connection.md` | 215 | pending | — |
| `docs/architecture/browser-core.md` | 125 | pending | — |
| `docs/architecture/browser-workspace.md` | 162 | pending | — |
| `docs/architecture/browser.md` | 243 | pending | — |
| `docs/architecture/connection-presentation.md` | 184 | pending | — |
| `docs/architecture/core-action-presentation.md` | 63 | pending | — |
| `docs/architecture/development-tui.md` | 1393 | pending | — |
| `docs/architecture/experience.md` | 67 | pending | — |
| `docs/architecture/mobile-cockpit.md` | 258 | pending | — |
| `docs/architecture/native-engine.md` | 5005 | pending | — |
| `docs/architecture/native-journey-corpus.md` | 156 | pending | — |
| `docs/architecture/product-workspace.md` | 208 | pending | — |
| `docs/architecture/semantic-core-hardening.md` | 65 | pending | — |
| `docs/architecture/semantic-resource-budgets.md` | 57 | pending | — |
| `docs/architecture/tui.md` | 183 | pending | — |
| `docs/bot-protection.md` | 76 | pending | — |
| `docs/browser-host-rfc.md` | 596 | pending | — |
| `docs/category-metric.md` | 69 | pending | — |
| `docs/ci-platform-certification.md` | 81 | pending | — |
| `docs/cli.md` | 900 | pending | Read fully. Checked inventory/nested-family structure against docs/cli-inventory.json, global defaults against clap definitions, native/external runtime sections, browser/session/project/agent/git/workflow/task/daemon/update/profile/prompt/output contracts. Confirmed glass.agent.delegate exists in the 346-tool fixture. Issues requiring correction/verification: --headed row conflicts with clap-owned-browser wording by saying visible Chromium requires explicit attach; portable Firefox/Safari command forms and native command inventory need live-help verification; project mutation flag placement and exact nested Git/GitHub routes need live-help verification.|
| `docs/cli/experience.md` | 130 | pending | — |
| `docs/credits-and-inspiration.md` | 23 | pending | — |
| `docs/customization-governance.md` | 73 | pending | — |
| `docs/daemon.md` | 225 | pending | — |
| `docs/debugger.md` | 136 | pending | — |
| `docs/demo.md` | 49 | pending | — |
| `docs/detection-surface.md` | 196 | pending | — |
| `docs/development-graph.md` | 74 | pending | — |
| `docs/development-runtime.md` | 332 | pending | — |
| `docs/documentation-style.md` | 105 | pending | — |
| `docs/examples.md` | 115 | pending | — |
| `docs/experimental-capabilities.md` | 641 | pending | — |
| `docs/experiments.md` | 54 | pending | — |
| `docs/extensions.md` | 106 | pending | — |
| `docs/feature-parity.md` | 40 | pending | — |
| `docs/features.md` | 998 | pending | — |
| `docs/full-suite-reliability.md` | 66 | pending | — |
| `docs/getting-started.md` | 405 | pending | — |
| `docs/glass-core-harness.md` | 247 | pending | — |
| `docs/glass-core-product.md` | 90 | pending | — |
| `docs/harness-architecture.md` | 187 | pending | — |
| `docs/installation.md` | 513 | pending | — |
| `docs/intent-resolution.md` | 125 | pending | — |
| `docs/kernels.md` | 88 | pending | — |
| `docs/knowledge.md` | 136 | pending | — |
| `docs/maintainers/README.md` | 193 | pending | — |
| `docs/marble.md` | 1024 | pending | — |
| `docs/mcp-schema-budget.md` | 167 | pending | — |
| `docs/mcp-tools.md` | 301 | pending | — |
| `docs/mcp.md` | 640 | pending | — |
| `docs/migration/0.3.10.md` | 15 | pending | — |
| `docs/migration/0.3.11.md` | 48 | pending | — |
| `docs/migration/0.3.12.md` | 73 | pending | — |
| `docs/migration/0.3.13.md` | 207 | pending | — |
| `docs/migration/0.3.14.md` | 199 | pending | — |
| `docs/migration/0.3.5.md` | 96 | pending | — |
| `docs/migration/0.3.6.md` | 35 | pending | — |
| `docs/migration/0.3.7.md` | 20 | pending | — |
| `docs/migration/0.3.8.md` | 20 | pending | — |
| `docs/migration/0.3.9.md` | 20 | pending | — |
| `docs/migration/issue-31.md` | 31 | pending | — |
| `docs/migration/pi-sdk-runtime.md` | 13 | pending | — |
| `docs/migration/workspace-trust.md` | 16 | pending | — |
| `docs/mobile-remote.md` | 236 | pending | — |
| `docs/ownership.md` | 63 | pending | — |
| `docs/plan/native-engine-browser-profile.md` | 2096 | pending | — |
| `docs/policy.md` | 117 | pending | — |
| `docs/positioning.md` | 102 | pending | — |
| `docs/production-canary.md` | 88 | pending | — |
| `docs/profile-ergonomics.md` | 122 | pending | — |
| `docs/protocol.md` | 85 | pending | — |
| `docs/release-checklist.md` | 248 | pending | — |
| `docs/releases/0.3.10.md` | 75 | pending | — |
| `docs/releases/0.3.11.md` | 75 | pending | — |
| `docs/releases/0.3.12.md` | 86 | pending | — |
| `docs/releases/0.3.13.md` | 123 | pending | — |
| `docs/releases/0.3.14.md` | 127 | pending | — |
| `docs/releases/0.3.5.md` | 54 | pending | — |
| `docs/releases/0.3.6.md` | 65 | pending | — |
| `docs/releases/0.3.7.md` | 66 | pending | — |
| `docs/releases/0.3.8.md` | 65 | pending | — |
| `docs/releases/0.3.9.md` | 64 | pending | — |
| `docs/reliability-metrics.md` | 77 | pending | — |
| `docs/reliability-real-site.md` | 175 | pending | — |
| `docs/reliability.md` | 155 | pending | — |
| `docs/rust-sdk.md` | 991 | pending | — |
| `docs/schema-compatibility.md` | 89 | pending | — |
| `docs/semantic-execution.md` | 173 | pending | — |
| `docs/semantic-observation.md` | 168 | pending | — |
| `docs/site-smoke.md` | 247 | pending | — |
| `docs/task-dag.md` | 241 | pending | — |
| `docs/workflow-authoring.md` | 94 | pending | — |
| `docs/workflows.md` | 225 | pending | — |
| `fuzz/README.md` | 23 | verified-accurate | Checked all six fuzz target filenames (mcp_frame, cdp_message, ax_dom, locator, url_policy, semantic_contracts), pull-request 512-run smoke, and scheduled 120-second workflow in .github/workflows/fuzz.yml; no change needed.|
| `products/glass-core/README.md` | 155 | pending | Read all 155 lines. Pending final verification: installer/workspace ownership matches known install.sh and Cargo facts; need verify Ctrl+P/Ctrl+G/Ctrl+T/Alt+Enter shortcuts, three main destinations, native tool inventory, connect/runtime/client claims, links, and permission defaults before closure.|
| `products/glass-core/THIRD_PARTY.md` | 38 | pending | — |
| `products/glass-core/docs/INDEX.md` | 57 | pending | Read all 57 lines. Pending final verification: page links and connect.md anchors need resolution; command-help claims and per-page summaries need comparison after those pages are audited.|
| `products/glass-core/docs/agents.md` | 153 | updated | Read all 153 lines. Verified TUI/CLI teammate controls against team.rs, help.rs, command_menus.rs, team/flow.rs, subagent.rs, workspace.rs, advisor.rs, main.rs, and the bundled subagent/oracle extensions. Corrected stale claims that reviewers are read-only by default, that the tree has a 200,000-token allowance, and that automatic root follow-ups have 24-round/16,000-token ceilings: current defaults are parent tool access, unlimited shared/worker token accounting, parent output/reasoning settings, and no round ceiling, with explicit configurable limits. Verified explicit inspection-only capabilities, four active/32 retained/depth 3, 16 tree and 8 per-worker activations, output/reasoning/round ranges, human-only workflow resume semantics, restart parking, one-to-eight/up-to-four one-shot delegation, personas/worktrees, code-review/advisor, and oracle configuration.|
| `products/glass-core/docs/automation.md` | 122 | pending | — |
| `products/glass-core/docs/configuration.md` | 182 | pending | Read all 182 lines. Pending final verification: adapter names/openai-compatible examples, XDG config split, image_input behavior, model fallback/cache/pricing/budget/pacing constants (200 ms, 2–60 s, eight successes, five minutes, 24-hour cooldown, five attempts) against config/provider code.|
| `products/glass-core/docs/connect.md` | 1034 | pending | — |
| `products/glass-core/docs/development.md` | 131 | pending | — |
| `products/glass-core/docs/extending.md` | 130 | pending | — |
| `products/glass-core/docs/getting-started.md` | 106 | pending | Read all 106 lines. Pending final verification: installer and core-release commands match known facts; CLI help output confirms gc help/run/keys and resume shapes. Need verify Linux/macOS platform claim, unrestricted default, provider adapters/login/storage/retry, image_input behavior, output command inventory, and terminal/no-color claims.|
| `products/glass-core/docs/integrations.md` | 137 | pending | — |
| `products/glass-core/docs/knowledge.md` | 142 | pending | — |
| `products/glass-core/docs/reference/checklist.md` | 155 | pending | — |
| `products/glass-core/docs/reference/durable.md` | 184 | pending | — |
| `products/glass-core/docs/reference/interaction.md` | 107 | pending | — |
| `products/glass-core/docs/reference/model-guidance.md` | 61 | pending | — |
| `products/glass-core/docs/reference/runtime.md` | 458 | pending | — |
| `products/glass-core/docs/reference/storage.md` | 114 | pending | — |
| `products/glass-core/docs/reference/workbench.md` | 113 | pending | — |
| `products/glass-core/docs/reference/workspace.md` | 143 | pending | — |
| `products/glass-core/docs/reply-components.md` | 75 | pending | — |
| `products/glass-core/docs/security-confinement.md` | 105 | pending | — |
| `products/glass-core/docs/security.md` | 73 | pending | — |
| `products/glass-core/docs/sessions.md` | 188 | pending | — |
| `products/glass-core/docs/terminal.md` | 363 | pending | — |
| `products/glass-core/docs/tools.md` | 389 | pending | — |
| `products/glass-core/docs/web-tools.md` | 52 | pending | — |
| `products/glass-core/docs/workbench.md` | 5 | pending | — |
| `products/glass-core/docs/workflows.md` | 132 | pending | — |
| `products/glass-core/docs/writing.md` | 43 | pending | — |
| `products/glass-core/extensions/README.md` | 31 | pending | — |
| `products/glass-core/extensions/adapters/README.md` | 14 | pending | — |
| `products/glass-core/extensions/browser/README.md` | 32 | pending | — |
| `products/glass-core/extensions/cache-warmer/README.md` | 14 | pending | — |
| `products/glass-core/extensions/codemode/README.md` | 48 | pending | — |
| `products/glass-core/extensions/companion/README.md` | 13 | pending | — |
| `products/glass-core/extensions/hashline/README.md` | 37 | pending | — |
| `products/glass-core/extensions/index/README.md` | 19 | pending | — |
| `products/glass-core/extensions/lsp/README.md` | 14 | pending | — |
| `products/glass-core/extensions/mcp-bridge/README.md` | 46 | pending | — |
| `products/glass-core/extensions/memory/README.md` | 30 | pending | — |
| `products/glass-core/extensions/oracle/README.md` | 13 | pending | — |
| `products/glass-core/extensions/structure/README.md` | 13 | pending | — |
| `products/glass-core/extensions/subagent/README.md` | 40 | pending | — |
| `products/glass-core/extensions/todo/README.md` | 15 | pending | — |
| `products/glass-core/extensions/typescript/README.md` | 27 | pending | — |
| `products/glass-core/extensions/verify/README.md` | 31 | pending | — |
| `products/glass-core/extensions/web/README.md` | 9 | pending | — |
| `products/glass-core/packages/extension-sdk/README.md` | 183 | pending | — |
| `products/glass-core/packages/runtime-client/README.md` | 95 | pending | — |
| `products/glass-core/web/README.md` | 27 | pending | — |

Inventory: 168 files, 35974 lines.
