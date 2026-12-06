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
| `products/glass-core/THIRD_PARTY.md` | 38 | verified-accurate | Read all 38 lines. Verified Dot/MiniDot/Pulse frame provenance comment in glass-tui theme.rs, upstream Charm Bubbles MIT license text and 2020-2026 copyright, web package dependencies Marked/DOMPurify/Highlight.js/KaTeX/Mermaid/PDF.js, pinned web/package-lock.json, generated dist/THIRD_PARTY_NOTICES.txt, and sidecar/not-linked packaging. No inaccurate claim found.|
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
| `products/glass-core/docs/reference/checklist.md` | 155 | updated | Read all 155 lines. Verified /todo modal behavior and status symbols, ownership/workspace-link boundaries, WebUI hiding/expansion behavior, state.todo operation shapes and namespace separation, stable IDs, revision expected/request_id idempotence, 256 retained request IDs, twelve changed rows/32 removed IDs, presentation/persistence/compaction/plan interaction, continuation semantics, and link targets against todo.rs, session records, and web UI code. Confirmed the implemented 256-task/128-KiB storage bounds and clarified that checklist operations share the state tool in a separate namespace.|
| `products/glass-core/docs/reference/durable.md` | 184 | pending | — |
| `products/glass-core/docs/reference/interaction.md` | 107 | verified-accurate | Read all 107 lines. Verified mode-flag ordering and restricted/yolo behavior, workspace-edit port clearing and alias handling, native-read scope, require_escalated schema/justification, exact scrollable approval payload, a/d/Enter/Esc denial behavior, one-call nonpersisted grants recorded in the session, workspace-cwd restriction, 64 KiB refusal, headless/delegated blocker behavior, ask_user_question 1-4 questions/options/custom answer/multiSelect/4096-byte limit/F2 detail/cancellation/batch deferral, and interactive-only advertisement. No inaccurate claim found.|
| `products/glass-core/docs/reference/model-guidance.md` | 61 | verified-accurate | Read all 61 lines. Verified advertised-schema/compact-protocol/recipe layering, checklist instruction and twelve-result once-per-turn in-loop reminder, guidance catalogue/query/topic actions and all listed topics, capabilities search/activate shape, permission/question behavior, interactive-only human tool, 800-byte workflow suffix bound, replacement on resume, read-only planning restriction, non-truncated catalogue behavior, and deterministic fixture scope against guidance.rs, agent.rs, todo.rs, and provider schemas. No inaccurate claim found.|
| `products/glass-core/docs/reference/runtime.md` | 458 | pending | — |
| `products/glass-core/docs/reference/storage.md` | 114 | verified-accurate | Read all 114 lines. Verified XDG config/data split, live_flush_ms default 250/0 disable/60000 cap, 64 KiB partial tail and atomic replacement, log_fsync off/always, foreground 16 KiB inline/4 MiB overflow/final 2 KiB/discarded-byte disclosure/content-addressed dedupe, job/image/prompt-history/neuralnets caps, 200 exposed and 232 physical recall entries with 1 MiB/64 KiB journal bounds and nonblocking regular-file lock, no default full request-body capture or automatic expiration, gc blobs sweep five-minute/reference-scan semantics, overhead measurement commands and fixture scope. No inaccurate claim found.|
| `products/glass-core/docs/reference/workbench.md` | 113 | pending | — |
| `products/glass-core/docs/reference/workspace.md` | 143 | pending | — |
| `products/glass-core/docs/reply-components.md` | 75 | verified-accurate | Read all 75 lines. Verified 35 schema-v1 types and 128 KiB block cap in glass-tui/components.rs, normalization adding v/derived fallback while preserving broken or unclosed blocks, per-turn ClientRender parsing and TUI empty list, unknown-type/schema dropping, prompt catalog and live-data/example instructions, Connect reply-components capability, stored structured+fallback history, and queued prompt preservation in serve.rs. No inaccurate claim found.|
| `products/glass-core/docs/security-confinement.md` | 105 | pending | — |
| `products/glass-core/docs/security.md` | 73 | verified-accurate | Read all 73 lines. Verified unrestricted/Off defaults, profile aliases, read-only /dev/null exception, exact-command approval scope and headless refusal in sandbox.rs/permissions.rs, global policy text matching and dry-run policy explain, admin requirements precedence, workspace trust, Landlock/sandbox-exec behavior including ABI 4 TCP-port limits, credential scrubbing, strict refusal, extension capability validation, and private 0600 session/spill files. No inaccurate claim found.|
| `products/glass-core/docs/sessions.md` | 188 | pending | — |
| `products/glass-core/docs/terminal.md` | 363 | pending | — |
| `products/glass-core/docs/tools.md` | 389 | pending | — |
| `products/glass-core/docs/web-tools.md` | 52 | verified-accurate | Read all 52 lines. Verified native web_search/web_fetch ownership and schemas in provider/mod.rs, Exa endpoint and x-api-key/EXA_API_KEY/GC_WEB_CONFIG/GC_WEB_SEARCH_ENDPOINT handling, count default 8/cap 25, 32,000-character search cap, direct GET behavior, five redirects/20-second total deadline/512 KiB body cap, extraction of text/html/xhtml/text/json/xml, default 20,000/maximum 60,000 returned characters, explicit status/media/network errors, and local fixture tests. External Exa keyless rate-limit statement matches current Exa MCP documentation. No inaccurate claim found.|
| `products/glass-core/docs/workbench.md` | 5 | verified-accurate | Read all 5 lines. Checked both relative reference links resolve and the page is only a router; no factual interface claim requiring correction.|
| `products/glass-core/docs/workflows.md` | 132 | pending | — |
| `products/glass-core/docs/writing.md` | 43 | verified-accurate | Read all 43 lines. Checked style rules against repository documentation layout, internal-docs placement requirement, gc/glass-core naming, and local index link. It is a documentation policy page rather than a behavior contract; no inaccurate claim found.|
| `products/glass-core/extensions/README.md` | 31 | verified-accurate | Read all 31 lines. Verified embedded bundle names/runtimes in addons.rs, browser CDP/Playwright requirement, TypeScript starter as a manual Node component, native web tools replacing the retired web subprocess, companion/structure as explicit helpers, hello.py presence, and links. No inaccurate claim found.|
| `products/glass-core/extensions/adapters/README.md` | 14 | verified-accurate | Read all 14 lines and adapters.py. Verified adapters.json location/GC_ADAPTER_CONFIG, explicit argv arrays, lazy process startup, ACP v1/DAP initialization, separate allow_agent_execution/allow_debug_execution gates, reverse-request refusal, ticketed bounded polling, four-adapter/32-pending/64-event bounds, and process-group cleanup on shutdown. No inaccurate claim found.|
| `products/glass-core/extensions/browser/README.md` | 32 | verified-accurate | Read all 32 lines and browser.py. Verified local loopback CDP validation/default, no browser installation/launch/close, isolated context cleanup, browser_verify url/expected_text schema, DOMContentLoaded result fields, 50-event caps, 8 MiB private screenshot/report artifacts under .gc-artifacts/browser-*, 10/20/10-second timeouts, structured result/is_error replies, artifact registration guidance, and smoke script presence. No inaccurate claim found.|
| `products/glass-core/extensions/cache-warmer/README.md` | 14 | verified-accurate | Read all 14 lines and cache-warmer.py plus host manifest parsing. Verified disabled-by-default bundle, host-owned refresh mechanism, cache_warmer policy handshake, defaults 240 seconds/4,000 bytes, GLASS_CACHE_WARMER_REFRESH_S and GLASS_CACHE_WARMER_MIN_PREFIX_BYTES overrides, no contributed tools/prompt text, and quota/accounting warning. No inaccurate claim found.|
| `products/glass-core/extensions/codemode/README.md` | 48 | updated | Read all 48 lines and codemode.js plus host nested-call dispatch. Verified Node requirement, tools.bash/tools.state host-only restriction, helper names, synchronous host calls, no require/process/timers in the vm context, top-level await wrapper, options parsing/warnings, 120-second/100,000-token caps, spill behavior, console block, labeled items, and lack of image/catalog discovery. Corrected missing defaults: 10 seconds and 10,000 estimated output tokens.|
| `products/glass-core/extensions/companion/README.md` | 13 | verified-accurate | Read all 13 lines and companion.py. Verified explicit gc companion SOCKET [PORT] helper shape, loopback HTTP server, token-in-fragment private URL, observer attach mode, explicit control claim, reconnect-as-observer behavior, loopback origin/authorization checks, input bounds, and SSH-tunnel warning. No inaccurate claim found.|
| `products/glass-core/extensions/hashline/README.md` | 37 | updated | Read all 37 lines and hashline.py plus concurrency scheduling. Verified anchor generation/read output, replace/insert/delete validation against pre-edit content, all-or-nothing stale-anchor rejection, same-directory .hl.tmp write and os.replace, line-ending preservation, manifest parallel/keyed declarations, and external-write race caveat. Corrected the false overlap/key-ordering claim: the current host parses keyed declarations but executes extension calls inline in request order.|
| `products/glass-core/extensions/index/README.md` | 19 | verified-accurate | Read all 19 lines and index.py. Verified Rust/Python/Go/JavaScript/TypeScript variant regex outlines, literal query search with rg and bounded fallback, five query-file result cap, 60/200 outline caps, 262,144-byte scan cap, workspace containment, unsupported-type explanation, comment skipping, and selftest/smoke commands. No inaccurate claim found.|
| `products/glass-core/extensions/lsp/README.md` | 14 | verified-accurate | Read all 14 lines and targeted lsp.py implementation. Verified lsp.json/GC_LSP_CONFIG, explicit command arrays, lazy per-language startup/session retention/shutdown, /lsp status command, introduced/resolved bounded diagnostics, rename/code-action preview tokens, SHA-256 revision checks across every affected file, refusal of server commands/unsupported edits, and final-write race caveat. No inaccurate claim found.|
| `products/glass-core/extensions/mcp-bridge/README.md` | 46 | updated | Read all 46 lines and targeted mcp_bridge.py implementation. Verified config/plugin loading, stdio and streamable-http transports, HTTPS for non-loopback HTTP, refusal of legacy sse transport, server/discover then classic initialize fallback, 40-tool deferred mcp_search/mcp_call threshold, schema preservation, per-server startup failure isolation, non-text placeholders, plugin-qualified names, PLUGIN_ROOT/PLUGIN_DATA handling, 8-second INIT_TIMEOUT/120-second CALL_TIMEOUT, elicitation/URL consent path and headless explicit failure. Added the concrete 8-second startup protocol timeout instead of only an unspecified bound.|
| `products/glass-core/extensions/memory/README.md` | 30 | verified-accurate | Read all 30 lines and memory.py. Verified GC_MEMORY_DIR or ~/.config/glass-core/memory/<project>/ layout, MEMORY.md index injection at session start, 200-line/25,000-byte index caps with marker, 8,000-byte topic read cap, add/read/list/remove actions, sorted replacement index entries, lowercase 1-64 character names, separation from native neuralnets//memory, and selftest/smoke commands. No inaccurate claim found.|
| `products/glass-core/extensions/oracle/README.md` | 13 | verified-accurate | Read all 13 lines and oracle.py. Verified oracle.json/GC_ORACLE_CONFIG/GC_ORACLE_MODEL precedence, optional prompt append, bounded 60,000-character working diff with untracked-file note, read_only run_subagents delegation, active-connection model requirement, provider quota use, command-only extension shape, and separate local review views. No inaccurate claim found.|
| `products/glass-core/extensions/structure/README.md` | 13 | verified-accurate | Read all 13 lines and structure.py. Verified gc structure invokes the helper through native transaction preview/apply, Python AST selected Name/unique-expression transforms preserving unrelated spelling/comments, workspace-relative no-follow regular UTF-8 files up to 512 KiB, ambiguous-expression location requirement, syntax/revision validation before replacement, and non-general-refactoring scope. No inaccurate claim found.|
| `products/glass-core/extensions/subagent/README.md` | 40 | verified-accurate | Read all 40 lines plus subagent.py and host subagent.rs. Verified one-to-eight task validation, up-to-four concurrent host workers, request-order reports, per-slot failure/panic isolation, fresh provider/session/context, writing versus read-only toolsets, no interactive question/approval channel, no automatic parent-history copy, serial extension declaration, missing-runner explicit error, ~/.config/glass-core/agents Markdown frontmatter/personas/model override, and detached HEAD worktree behavior. No inaccurate claim found.|
| `products/glass-core/extensions/todo/README.md` | 15 | verified-accurate | Read all 15 lines and todo.py. Verified compatibility actions add/check/uncheck/remove/list forward to native state.todo, no Python-side task state, write/list return shapes, revision-guarded resolution of legacy 1-based indices, native /todo checklist ownership, explicit snapshot import caveat, and checklist-reference link. No inaccurate claim found.|
| `products/glass-core/extensions/typescript/README.md` | 27 | updated | Read all 27 lines and package/source files. Verified ts_preview and /ts-demo non-mutating native previews/diagnostics, lazy preview.js import retained for the session, extension-sdk usage, serial-mutation guidance, and output viewer behavior. Corrected build commands: there is no root package.json or extension-local lockfile; the working commands use the products/glass-core npm workspace lockfile and @glass-core/typescript-starter workspace.|
| `products/glass-core/extensions/verify/README.md` | 31 | verified-accurate | Read all 31 lines and verify.py. Verified [wrote marker detection, nested host bash invocation retaining policy/timeout/output handling, debounce, 4 KiB head/tail failure preview, first-success recovery notice/quiet successes, verify.json/GC_VERIFY_CONFIG shape, timeout/debounce clamps, Cargo.toml and package.json typecheck autodetection, zero-debounce behavior, /verify status command, and selftest/smoke commands. No inaccurate claim found.|
| `products/glass-core/extensions/web/README.md` | 9 | verified-accurate | Read all 9 lines. Verified the directory contains only the retirement notice, native web_search/web_fetch are reserved core tools, extension registration refuses core-tool name conflicts, and the linked web-tools guide exists. No inaccurate claim found.|
| `products/glass-core/packages/extension-sdk/README.md` | 183 | verified-accurate | Read all 183 lines. Verified product npm workspace ci/build commands, local unpublished package, Node 22 engine, standard-library runtime, protocol 1 handshake, typed tool/command manifest shapes, execute/load lazy singleton semantics with failed-import retry, one persistent process per configured extension, argument validation/ToolError behavior, bash/state-only host bridge, workspace/model/callId/lineage/signal context, custom state namespacing, 16 pending host calls, 4 MiB input/output frame cap, queued callbacks, cancellation/process-stop/SIGTERM/dispose behavior, Markdown preview/diagnostic serialization, authorization_required fail-closed semantics, and real-subprocess npm test coverage. No inaccurate claim found.|
| `products/glass-core/packages/runtime-client/README.md` | 95 | verified-accurate | Read all 95 lines and src/index.ts. Verified gc runtime subprocess construction, Node 22 engine, JSON-RPC correlation, runtimeEvent/toolRequest/diagnostic/runtimeError/closed events, 1 MiB frame bound, 64 pending requests/64 queued writes, toolResult/progress/acknowledgeCancel methods, entries byte-cursor paging, isolated completion API, durable methods through generic request, protocol errors as RuntimeError with code/data, close behavior, and actual-executable test command. GC rather than the client executes no host tool. No inaccurate claim found.|
| `products/glass-core/web/README.md` | 27 | verified-accurate | Read all 27 lines. Verified frontend ownership boundary, independent web package build, dist sidecar output, lazy syntax/math/Mermaid/PDF imports, launch.css inlining, service-worker API exclusion, deterministic icons/compressed assets/license notices in build.mjs, pinned lockfile, startup/connect test files, and link targets. Node 22.16 is the documented support floor for builds. No inaccurate claim found.|

Inventory: 168 files, 35974 lines.
