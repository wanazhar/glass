# Rust SDK

Status: Current 0.3.14 source behavior (including current-source work in this checkout)

The workspace has two user-facing Rust packages and one engine implementation
crate:

* `glass-browser` (`glass_browser`) is the browser-control library and
  browser-only CLI product.
* `glass-dev` (`glass_dev`) is the development runtime, resident-agent
  integration, project/editor/process tools, and the `glass` CLI product.
* `glass-browser-core` contains the native browser engine and shared bounded
  data contracts. Most applications should use `glass-browser` instead.

The public `browser_workspace` module provides the bounded, revision-safe
controller, state, intent, action, capability, entity, target, layout, focus,
ownership, and presentation contracts used by the browser and development
terminal products.

The `glass-browser` package exports the `glass_browser` library. It owns the
policy, revision, semantic, workflow, workspace, and result contracts used by
the browser CLI, browser TUI, MCP server, daemon, and Rust callers.

The focused browser API is documented at
[`docs.rs/glass-browser`](https://docs.rs/glass-browser). The development
runtime API is documented at
[`docs.rs/glass-dev`](https://docs.rs/glass-dev).

docs.rs renders published Rust API artifacts. This guide follows the checked-in
source, which is version `0.3.14` with current-source work. Published docs.rs
pages currently match crate `0.3.14`. Verify newer source-level surfaces,
including `todos` and `AgentTurnMode`, against this checkout rather than
assuming they were part of the last published API page. Some benchmark-style
Cargo examples use
development-only dependencies and are not all listed in the docs.rs example
index; the checked-in examples catalog remains the source-level inventory.


## Dependency and features

Use the focused browser crate when embedding browser control:

```toml
[dependencies]
glass = { package = "glass-browser", version = "0.3" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
serde_json = "1" # only needed when your application reads/writes JSON contracts
```

Cargo aliases the package to `glass`, so Rust imports use `glass::…`. Without
the alias, imports use `glass_browser::…`. The development runtime is a
separate package:

```toml
glass-dev = "0.3"
```

Use `glass_dev::…` for project, editor, process, LSP, resident-agent, harness,
collaboration, workspace-local Agent todos, and TUI APIs. Glass Core is the
sole resident engine and owns native coding tools and their permissions.
`glass-dev` depends on `glass-browser`; the browser crate does not depend on
`glass-dev`, so browser-only embeddings do not acquire the development runtime.

| `glass-browser` feature | Default | Purpose |
|---|---:|---|
| `visual-compare` | no | PNG comparison helpers for explicit screenshot checks |
| `fuzzing` | no | Fuzz-only hooks; do not enable in normal applications |
| `native-engine` | yes | Glass-owned native runtime and canonical public `BrowserSession`; enabled by default |

docs.rs builds all features. `glass-browser` provides the public session and
backend adapter. `glass-browser-core` owns the native browser implementation.
Development dependencies such as PTY integration belong to `glass-dev`.

### Native engine

The native engine is the default local backend for feature-enabled
`glass-browser` builds. The public session API lives in `glass-browser`; the
engine implementation lives in `glass-browser-core`. `BrowserSession` is the
standard name for `BrowserRuntimeSession`.

`BrowserSession::start(config)` and `BrowserSession::start_default()` construct
the native backend directly. They do not probe for Chrome, connect to CDP, or
fall back to another runtime. `BrowserRuntimeSession::connect_native` is the
equivalent explicit constructor.

The native implementation supports `about:blank`, bounded `data:text/html`,
registered `fixture://` documents, configured-root `file:` documents, and
external HTTP(S) navigation. It also supports fragment navigation, per-entry
scroll restoration, Rust history traversal, semantic link activation, target
and frame topology, storage, scripts, workers, revisioned actions, bounded
evidence, and PNG capture. A feature-enabled binary exposes the same backend
through `--browser-runtime native`.

Native presentation is deliberately limited. The engine implements normal-flow
layout, a bounded subset of flexbox, text flow and wrapping, colors, borders,
rounded corners, clipping, opacity, root scrolling, and point hit-testing. Its
CSS support covers selected box, border, overflow, display, visibility, text,
and flex properties, with bounded cascade, inheritance, reset, `!important`,
and `revert-layer` behavior. It does not claim full CSS, Web Platform Tests,
or production browser conformance. Use
[Native browser engine](architecture/native-engine.md) for the current capability
contract, exclusions, and issue #40 promotion status.

`CdpBrowserSession` is the explicit Chromium/CDP migration API. Its
`SessionOptions` configure Chrome launch, attach, headed/headless mode, and
persistent or disposable Chrome profiles. Choosing this type is explicit; the
native `BrowserSession` never falls back to it:

```rust,no_run
use glass_browser::BrowserSession;
use glass_browser::browser::NativeEngineConfig;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let session = BrowserSession::start(NativeEngineConfig::default()).await?;
let page = session.navigate("https://example.com").await?;
println!("{}", page.url);
session.close().await?;
# Ok(())
# }
```

### Modal JavaScript dialogs

Process-backed native dialogs are opt-in so a caller without an independent
controller cannot deadlock inside synchronous page JavaScript. Embedders that
can run a navigation or evaluation future alongside a host prompt may use
`BrowserSession::connect_native_with_modal_dialogs(config)` and then call
`session.native_dialog_controller()`.

The cloneable controller's `pending_dialog()` reads the pending dialog without
taking the page-operation lock. `resolve_dialog(id, NativeDialogResolution {
accepted, prompt_value })` accepts or dismisses only that dialog identity. For
an accepted prompt, `prompt_value: None` submits its default value. Ordinary
`start`, `start_default`, and `connect_native` constructors keep the
nonblocking event-queue behavior. CLI, MCP, and TUI dialog presentation remains
part of the issue #40 integration work.
## Session ownership

`BrowserSession::start` and `start_default` create an independent Glass-owned
native runtime directly. Call `close(self)` to end that runtime and release its
owned work; dropping is not a substitute for an explicit lifecycle boundary.
The native constructor never launches or attaches to Chrome. Firefox and
Safari connections are explicit externally managed endpoints through
`BrowserRuntimeSession::connect`. The separate `CdpBrowserSession` type owns a
Chrome process and profile only when its `SessionOptions` launch one; attach
mode controls an existing browser without owning its process. These session
types do not silently switch backends or share an implicit browser context.

## Explicit Chromium/CDP migration session

`CdpBrowserSession` is one owned or attached Chrome/Chromium control session. Methods take
`&self` because operation serialization and mutable browser state are internal.
The session owns target/frame selection, revision counters, bounded caches,
policy interception, presentation state, and an optional Chrome child.

```rust,no_run
use glass_browser::{CdpBrowserSession, SessionOptions};

# async fn run() -> glass_browser::BrowserResult<()> {
let options = SessionOptions::builder()
    .incognito(true)
    .headed(false)
    .port(9222)
    .build()?;
let session = CdpBrowserSession::start(&options).await?;
let page = session.navigate("https://example.com").await?;
println!("{}", page.url);
session.close().await?;
# Ok(())
# }
```

Call `close` for owned sessions. It sends `Browser.close` before process
fallback so named-profile state can flush. Dropping is a fallback, not the
preferred persistence boundary. An attached session never owns or closes the
external Chrome process.

`SessionOptions::validate` rejects incompatible attach settings before
connection. An explicit target ID is required when the endpoint exposes
multiple page targets.

## Structured observation and guarded actions

`BrowserSession::observe()` returns the bounded structured native semantic
observation. Use `semantic_observe(level)` for an explicit projection, plus
`inspect_page()` and `observe_bootstrap()` for their corresponding revisioned
inspection envelopes. Region expansion is revision-checked. The explicit
`CdpBrowserSession` migration API retains its separate compact and semantic
observation methods. These semantic APIs return a typed unsupported-operation
error for an externally connected non-native runtime; they never switch to
CDP.

```rust,no_run
use glass_browser::browser::session::SemanticObservationLevel;
use glass_browser::browser_backend::SemanticAction;
use glass_browser::BrowserSession;

# async fn run() -> glass_browser::BrowserResult<()> {
let session = BrowserSession::start_default().await?;
session
    .navigate("data:text/html,%3Cmain%3E%3Cbutton%3ESave%3C%2Fbutton%3E%3C%2Fmain%3E")
    .await?;
let structured = session.observe().await?;
println!("structured revision={}", structured.revision);
let semantic = session
    .semantic_observe(SemanticObservationLevel::Interactive)
    .await?;
println!("revision={} regions={}", semantic.revision, semantic.regions.len());

let target = semantic
    .regions
    .iter()
    .flat_map(|region| region.targets.iter())
    .find(|target| target.role == "button")
    .expect("the fixture contains one button");
session
    .action_with_revision(
        SemanticAction::Click {
            target: target.reference.clone(),
        },
        semantic.revision,
    )
    .await?;
session.close().await
# }
```

Do not retain a revisioned browser reference across navigation or unverified
page drift. Re-observe and resolve again. Unique resolution, actionable state,
policy, and expected revision are preconditions; failure occurs before input
when those preconditions cannot be proven.

For an explicit native primary-click modifier state, use
`SemanticAction::ClickWithModifiers { target, modifiers }` with a
`ClickModifiers` value. The native runtime exposes the flags to page listeners
and applies the GCWP hyperlink context rule; browser UI keys and desktop tab
activation are not inferred.

## Target and frame topology

The canonical native `BrowserSession` lists page targets and the selected
target's frames through `list_targets()` and `list_frames()`. `create_target()`
opens a parked page without changing selection; use `select_target()` to route
subsequent operations, and `close_target()` for explicit cleanup. Use
`select_frame()` only with an ID returned by `list_frames()`. These methods
operate on the native target/frame registry. A Firefox or Safari endpoint
session returns a typed unsupported-operation error; it never switches to
another transport. Existing `native_*` method spellings remain available for
source compatibility.

## Navigation history and recovery

The canonical native `BrowserSession` exposes `go_back()` and `go_forward()`
for direct traversal, plus `go_back_with_revision(revision)` and
`go_forward_with_revision(revision)` for observation-guarded traversal.
`reload_with_revision(revision)` reloads the selected entry only when the
observation is current. `recover()` rebuilds the native document owner and
reloads its current URL; `recover_with_revision(revision)` first rejects a
stale observation. Each operation returns `NavigationControlOutcome` with its
action and previous/current revisions. Firefox and Safari sessions return a
typed unsupported-operation error rather than switching transports.

`stop_loading_with_revision(revision)` is a standard native `BrowserSession`
control. During process-backed HTTP(S) navigation it requests cancellation
only when the supplied revision matches the navigation's starting revision
and returns once that request is accepted; if commit already won the race, the
method returns a typed lifecycle error rather than claiming cancellation.
Keep polling the in-flight `navigate` future until it returns: the partial
response is discarded and its content worker is reaped before then. The prior
committed document, history, and revision remain unchanged, but transient
state held only by that worker is not preserved. When idle, the method
validates the current revision and returns it unchanged. Firefox and Safari
reject the native-only control with typed unsupported errors. The separate
persistent-owner socket currently reports this control as unsupported because
its serialized request loop cannot interrupt a running command; that owner
path remains issue #40 work.

## Evidence extraction and Web IR

`ExtractionRequest` is strict and non-mutating. The caller selects sources and
hard budgets. `extract_evidence` returns source-labelled facts;
`extract_web_ir` additionally reconciles them into stable Glass Web IR v1.

```rust,no_run
use glass_browser::{
    CdpBrowserSession, EvidenceSource, ExtractionBudgets, ExtractionRequest,
    ExtractionScope, SessionOptions, EXTRACTION_CONTRACT_SCHEMA_VERSION,
};

# async fn run() -> glass_browser::BrowserResult<()> {
let session = CdpBrowserSession::start(&SessionOptions::builder().build()?).await?;
let request = ExtractionRequest {
    schema_version: EXTRACTION_CONTRACT_SCHEMA_VERSION,
    scope: ExtractionScope::Document,
    sources: vec![EvidenceSource::Accessibility, EvidenceSource::Forms],
    budgets: ExtractionBudgets::default(),
};
let ir = session.extract_web_ir(&request).await?;
println!("revision={} entities={}", ir.revision, ir.entities.len());
session.close().await
# }
```

Requesting `Dom` is an explicit deep-inspection choice. Forms evidence may
contain sensitive state and is policy-gated. Returned evidence declares
missing sources, truncation, coverage, and opaque regions instead of inventing
certainty.

Offline callers can use `reconcile_evidence`, `GlassWebIrV1::validate`,
`GlassWebIrV1::diff`, and `classify_entity_continuity`. Validation does not
turn an offline graph into browser authority.

## Task Protocol and deterministic compilation

Authored tasks contain semantic scope, named inputs, budgets, risk, ambiguity,
revision policy, and postconditions. They never contain selectors or CDP
handles. Compilation consumes validated Web IR and emits a value-free plan.

```rust,no_run
use glass_browser::{compile_task, GlassTask, GlassWebIrV1};

fn compile(task_json: &str, ir_json: &str) -> Result<String, Box<dyn std::error::Error>> {
    let task = GlassTask::from_json(task_json)?;
    let ir: GlassWebIrV1 = serde_json::from_str(ir_json)?;
    ir.validate()?;
    let plan = compile_task(&task, &ir)?;
    Ok(plan.to_canonical_json()?)
}
```

`compile_task_with_knowledge` and `compile_task_with_options` may attach
advisory memory provenance. Executable entity selection, preconditions, and
postconditions still derive only from current IR.

For live execution, the complete migration API currently exposes
`CdpBrowserSession::execute_task`. The canonical native `BrowserSession`
continues to gain the operation parity required by issue #40. The CDP method validates,
extracts current evidence, compiles, binds semantic keys to exactly one current
revisioned target, enforces confirmation/lease rules, performs the operation,
and verifies postconditions. Receipts exclude authored values and live browser
references.

## Intent, workflows, and recovery

The session intent API separates normalization, candidate resolution,
selection, and execution. `resolve_intent` is browser-free when supplied
candidate evidence; `executeIntent`-equivalent session methods re-observe and
re-resolve before action.

Workflow types define typed inputs, budgets, steps, conditions, outputs,
checkpoints, terminal proof, and traces. Authoring helpers compile strict YAML
or JSON and report source locations without echoing sensitive input.

After a possibly dispatched mutation fails, inspect `ActionOutcome`,
`TaskExecutionResult`, or `WorkflowRunResult`. An `indeterminate` result means
mutation may have occurred. Use `recover_run`, current observation, checkpoint,
or returned retry classification; do not replay the mutation blindly.

## Knowledge

`KnowledgeStore` is a bounded, crash-safe local snapshot. Build lookup context
from fresh observation plus explicit profile/workspace/backend/surface inputs.
Assessment and retrieval are read-only. Learning requires successful,
non-private, non-truncated, non-sensitive evidence and matching scope
provenance.

Knowledge records never retain executable target references. Historical
fingerprints can explain or rank current candidates but cannot authorize a
mutation.

The focused `glass-browser` crate does not export the Development Runtime.
Project files, PTYs, LSP, resident agents, and Neovim ownership remain in
`glass-dev`.


## Development Runtime

Depend on `glass-dev` to embed project tooling:

```toml
glass-dev = "0.3"
```

```rust,no_run
use glass_dev::development::ProjectWorkspace;

fn inspect(root: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = ProjectWorkspace::open(root)?;
    println!("{:?}", workspace.detection());
    for entry in workspace.list_files()? {
        println!("{}", entry.path);
    }
    Ok(())
}
```

`ProjectWorkspace` owns canonical-root confinement, native buffers, event
timeline, graph, replay, and process manager. File and process limits are
enforced before retention. Raw project, browser, process, debugger, language,
and agent controls remain internal to `glass-dev`.

The public development mutation route is `DevelopmentWorkspace::execute_tool`
with a `tools::DevelopmentToolContext` that includes both mutation authority
and confirmation, plus the expected workspace generation and project revision.
The internal `AgentToolGateway` validates its descriptor catalog, call
envelope, JSON schema, authorization, and confirmation. Audit events store
argument byte count/digest and result metadata, not argument values.

## Public module map

Module paths are package-qualified because both packages expose a `browser`
and a `tui` module. This is a navigation map; generated rustdoc and source
exports are authoritative for individual items.

### `glass-browser` (`glass_browser`)

| Module | Contract |
|---|---|
| `browser` | Native session lifecycle plus the explicit Chromium/CDP migration API, portable runtime adapters, policies, profiles, actions, observations, workflows, and advisory knowledge; semantic observation JSON is bounded before deserialization |
| `browser_backend` | Transport-neutral semantic backend contract and dispatcher |
| `browser_workspace` | Bounded revision-safe browser UI state, actions, focus, ownership, layout, and presentation contracts |
| `capabilities` | Versioned discovery and negotiation manifest |
| `cli` | Clap argument definitions and browser command dispatch |
| `connection` | Independent connection environment, presentation profiles, policy reasons, and observatory metrics |
| `daemon` | Local socket, isolated MCP sessions, leases, and recovery |
| `diagnostics` | Bounded reader for the local redacted Core tool-error journal |
| `extensions` | Manifest, permission, registry, sandbox, and guarded-action boundary |
| `extraction` | Strict source-labelled evidence extraction with pre-parse request and output budgets |
| `mcp` | JSON-RPC/MCP stdio server, prompts, resources, and tool dispatch |
| `presentation` | Browser-neutral frame metadata, geometry, ownership, mailbox, and metrics |
| `protocol` | Canonical versioned operations and responses |
| `reliability` | Browser-free scenario, fixture, replay, scorecard, and gate contracts |
| `reliability_runner` | Bounded browser execution for reliability scenarios and in-root workflow sources |
| `results` | Agent-facing projections and local diagnostic artifacts |
| `surfaces` | Bounded multi-surface understanding and bridge grants |
| `task_compiler` | Deterministic Task Protocol to execution-plan compiler |
| `task_protocol` | Strict authored semantic task contract |
| `terminal_graphics` | Herdr, Kitty, ANSI, and semantic terminal render adapters |
| `tui` | Standalone browser TUI reducer, responsive layouts, semantic selection, and bounded live presentation |
| `web_action` | Marble web UI action names, stable test IDs, server-owned execution state, and explicit allow/deny decisions |
| `web_inspect` | Headless web UI inspection results with a stable element tree and screenshot evidence |
| `web_ir` | Stable Web IR reconciliation, validation, diff, and continuity |
| `workspace` | Workspace identity, ownership, attachments, lifecycle, and persistence |

`update` is an implementation module and is not public. The browser crate does
not export the Development Runtime; project files, native editors, PTYs, LSP,
Neovim, Git, and collaboration belong to `glass-dev`.

### `glass-dev` (`glass_dev`)

| Module | Contract |
|---|---|
| `agents` | Resident-agent scheduling, lifecycle, evidence, and approval state |
| `browser` | Development-browser service configuration, state, and worker handle |
| `cli` | `glass` command dispatch for development routes |
| `customization` | User/project configuration, skills, and custom commands |
| `daemon` | Resident development daemon integration |
| `debugger` | Debugger and semantic breakpoint support |
| `development` | Project files, buffers, editors, PTYs, LSP, graph, replay, and collaboration |
| `experiments` | Isolated Git worktree experiments and comparison |
| `external_agents` | One-shot adapters for installed external coding agents |
| `git` | Governed Git workspace operations |
| `github` | GitHub status, review, and pull-request shipping operations |
| `harness` | Discovery and safe launch of installed coding harnesses |
| `intelligence` | Development graph and causal intelligence projections |
| `kernels` | Kernel process and runtime integration |
| `lsp` | LSP-facing language-service integration |
| `mcp` | Development MCP server and tool integration |
| `resident_harness` | Glass Core resident session requests and readiness |
| `tasks` | Task scheduling, retry, evidence, and verification requirements |
| `testing` | Test execution and result collection |
| `todos` | Workspace-local Agent checklist persisted at `.glass/todos/session.json` (`glass.todo.*`); not the overnight DAG |
| `fim` | Local stub and resident-agent providers for editor completion ghosts |
| `tools` | Governed development-tool routing |
| `trust` | Legacy identity-bound workspace records retained for migration history |
| `tui` | Resident development terminal application and surface routing |
| `workspace` | Workspace ownership, shared handles, project files, actors, and revisions |

## Errors and privacy

Browser methods return `BrowserResult<T>`. Stable higher-level contracts use
typed errors such as `ActionContractError`, `TaskProtocolError`,
`TaskCompilationError`, `WebIrValidationError`, `KnowledgeStoreError`, and
backend/workspace errors. Do not parse display strings when a typed result is
available.

Treat DOM, screenshots, PDFs, cookies, storage, evaluated values, profiles,
and diagnostic logs as sensitive. Do not write them to tracing or durable
artifacts unless the caller explicitly selected that evidence path.

## Examples and validation

See [runnable examples](examples.md). Library documentation is validated with:

```console
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --all-features --no-deps --locked
cargo test --workspace --doc --all-features --locked
```
