# Complete feature reference

This reference maps capability domains to their user-visible entry points in
the current source checkout; it is not a cross-platform certification claim.
The machine-readable target status is in
[feature-parity.json](feature-parity.json).

**Status: Current 0.3.14 source behavior.** This reference describes the
checked-in source checkout. Checkout-only TUI/editor/collaboration behavior is
current source, not an immutable published-release claim.


Published docs.rs pages match the crate version they were built from
(`0.3.14` at last publication). They are not a substitute for this
source-behavior reference.


## Interfaces

| Domain | CLI | TUI | MCP | Rust | Guide |
|---|---|---|---|---|---|
| Install/update and browser launch/attach | `update`, global options, `doctor`, `install-chromium` | startup | session configuration | native `BrowserSession`; explicit `CdpBrowserSession` + `SessionOptions` for Chromium | [Installation](installation.md) |
| Navigation and targets | `navigate`, `recover`, `targets`, `new-target`, `select-target`, `close-target` | `navigate`, guarded Back/Forward/Reload/Stop-loading | navigation, history, and target tools | `BrowserSession::navigate`, `go_back`, `go_back_with_revision`, `go_forward`, `go_forward_with_revision`, `reload_with_revision`, `stop_loading_with_revision`, `recover`, `recover_with_revision`, `list_targets`, `create_target`, `select_target`, `close_target`; explicit `CdpBrowserSession` migration surface | [CLI](cli.md) |
| Frames and topology | `frames`, `select-frame`, `verify` | current frame state | frame tools and predicates | `BrowserSession::list_frames`, `select_frame`; explicit `CdpBrowserSession` frame APIs | [Actions](actions.md) |
| Structured observation | `observe`, `inspect-page`, `observe-delta` | semantic page pane | `observe`, `inspectPage`, `observeDelta` | `BrowserSession::observe`, `semantic_observe`, `inspect_page`, `observe_bootstrap`, `semantic_expand_region` | [Semantic observation](semantic-observation.md) |
| Deep/visual evidence | `dom`, `screenshot`, `pdf`, `diagnostics` | explicit screenshot/live view | `getDOM`, `screenshot`, `printToPdf`, `diagnostics` | observation, visual, diagnostic APIs | [Feature details](#observation-and-evidence) |
| Pointer/keyboard/forms | click/type/key/form commands | common action commands | action tools | guarded session methods | [Actions](actions.md) |
| Wait and verification | `wait`, `verify`, `act-and-verify`, `preflight` | verified activity state | corresponding tools | wait/predicate/action APIs | [Action contract](action-contract.md) |
| Task Protocol and Web IR | `task`, `ir` | semantic execution results | task/Web IR tools | `task_protocol`, `task_compiler`, `web_ir` | [Semantic execution](semantic-execution.md) |
| Intent resolution | `resolve-intent`, `execute-intent`, `find-target` | intent commands | intent tools | session intent module | [Intent resolution](intent-resolution.md) |
| Workflows | `workflow`, `workflow-resume`, `checkpoint` | workflow command | `workflow`, checkpoint tools | workflow types and methods | [Workflows](workflows.md) |
| Knowledge/memory | `knowledge`, `memory` | knowledge summary | knowledge/memory tools | knowledge store/retrieval APIs | [Knowledge](knowledge.md) |
| Profiles/storage | `profiles`, cookies commands | profile status | cookie/storage tools | profile/storage APIs | [Profiles](profile-ergonomics.md) |
| Emulation | viewport option; browser API for network/CPU/UA/geo/timezone | status only | emulation tools | session emulation APIs | [CLI/MCP](cli.md) |
| Downloads/uploads/clipboard | dedicated commands | common clipboard keys only | dedicated tools | session APIs | [CLI](cli.md) |
| Policy/security | global policy options | effective policy status | startup policy and typed denials | `BrowserPolicy` and capability types | [Policy](policy.md) |
| Workspaces/daemon | `workspace`, `daemon` | daemon status | workspace and lease tools | `workspace`, `daemon` modules | [Daemon](daemon.md) |
| Development Runtime | `project`, `agent` | Development workspace | `glass.project.*`, `glass.agent.*` | `development` module | [Development Runtime](development-runtime.md) |
| Terminal/remote browser view | `browser`, `session`; Remote View is development-TUI-only | semantic-first Browser view; Herdr or bounded ANSI, plus tokenized loopback Remote View | metadata only; no MCP pixel stream | `connection`, `presentation`, `terminal_graphics`, `development::remote_view` | [Mobile/remote](mobile-remote.md) |

| Backends/surfaces/replay | `backend`, `surfaces`, `replay` | bounded status | corresponding tools | backend/surface/replay contracts | [Architecture](architecture/README.md) |
| Extensions | `--experimental-extensions`, capabilities | negotiated status | negotiated experimental status | `extensions` module | [Extensions](extensions.md) |
| Reliability/certification | `certify`, `smoke-sites` | compact status | scenario operations through core tools | reliability modules | [Reliability](reliability.md) |
| TypeScript/Python clients | repository smoke commands | — | clients wrap MCP | — | [Client SDKs](#typescript-and-python-clients) |

## Browser lifecycle and ownership

- The native `BrowserSession` owns a Glass-native context. It does not launch
  Chrome or connect to CDP.
- `CdpBrowserSession` is the explicit Chromium migration path. It launches or
  attaches to Chrome/Chromium and closes owned processes on `close`.
- `BrowserRuntimeSession` can connect to an externally started Firefox
  WebDriver BiDi or SafariDriver endpoint for the bounded portable command
  set. Choosing that endpoint does not make the native session fall back to
  another transport.
- A `native-engine` feature build can use `BrowserSession::start`,
  `BrowserRuntimeSession::connect_native`, or `--browser-runtime native`.
  It accepts `about:blank`, bounded `data:text/html` documents, registered
  fixtures, configured local files, and validated external HTTP(S) pages.
- Native presentation is still a bounded subset of the web platform. The
  current implementation provides normal-flow layout, a bounded subset of
  flexbox, text painting and wrapping, colors, borders and rounded corners,
  clipping, opacity, root scrolling, fragment navigation, history scroll
  restoration, point hit-testing, semantic click/type actions, and PNG
  capture. CSS support includes a bounded set of box, border, overflow,
  display, visibility, text, and flex properties, including bounded cascade,
  inheritance, reset, `!important`, and `revert-layer` behavior. It is not
  full CSS or browser-conformance support. The current capability and exclusion contract is maintained in
  [Native browser engine](architecture/native-engine.md).
- Attach mode connects to an existing CDP endpoint. It does not own Chrome,
  its profile, launch flags, or shutdown.
- Incognito uses a disposable profile. Named profiles retain browser-managed
  state and are protected by an exclusive profile lock.
- An occupied launch port, ambiguous target, incompatible attach option, or
  foreign healthy endpoint fails closed.
- Chrome sandboxing remains enabled unless
  `GLASS_DISABLE_CHROME_SANDBOX=1` is set exactly.
## Observation and evidence

The default is structured-first:

```console
glass observe --level summary
glass observe --level interactive
glass observe --level structured --region REGION_ID
```

`summary`, `interactive`, `structured`, `detailed`, and `raw` progressively
increase semantic detail. Expansion is region-scoped and revision-bound.
Compact observation and semantic observation remain distinct contracts.

Explicit evidence operations are:

- `dom`/`getDOM` for the full DOM;
- `screenshot` for viewport, clip, element, or full-page PNG/JPEG/WebP evidence;
- `pdf`/`printToPdf` for printable page bytes;
- `diagnostics` for bounded console/network evidence;
- `observe --form-values` when policy allows form-value reads; and
- structured extraction with typed fields, item/byte limits, provenance, and
  revision-bound continuation.

Screenshots and live frames are never silently substituted for semantic
evidence. Live terminal pixels are ephemeral and latest-frame-only.

## Interaction and verification

Glass supports unique-target click, double-click, hover, drag, type, clear,
check, uncheck, select, key/down/up, shortcuts, bounded form fill, upload,
coordinate click, scroll, dialog accept/dismiss, recognized consent dismissal,
and popup-expecting click. Native `click` and `click-at` also accept explicit
Alt/Control/Meta/Shift flags; Control, Meta, or Shift on a hyperlink opens one
background browsing context under the Glass Core Web Profile.

Rust embedders can opt into process-backed, script-blocking native JavaScript
dialogs through `BrowserSession::connect_native_with_modal_dialogs` and the
out-of-band `NativeDialogController`. The default native constructors remain
nonblocking. The interactive CLI, MCP elicitation, persistent-session control channel,
and Development TUI now wire this controller; in-process modal execution and full cross-surface browser parity
remain issue #40 work.

`--interaction human` sends bounded smooth pointer movement; `fast` sends
direct pointer events. Both modes produce browser-side evidence and preserve
the same targeting and revision contract.

Use `preflight` for read-only target resolution and clickability. Use
`act-and-verify` or verification predicates for postconditions. A failed
preflight performs no pointer event, focus, scroll, or revision mutation.

## Semantic compiler

The semantic pipeline is:

```text
fresh browser evidence -> Glass Web IR v1 -> Task Protocol compiler
                       -> revision-bound live bindings -> guarded operation
                       -> postcondition receipt/recovery
```

Compilation is browser-free and deterministic. Authored values do not enter
plans or receipts. Live binding must find exactly one current semantic target
at the compiled revision. Historical knowledge is advisory and cannot select
an executable target or authorize mutation.

Supported task families cover forms, field reads, navigation, dialogs,
pagination, tables, collections, and regions. Read-only and mutating families
have different lease and confirmation requirements.

## Workflows, checkpoints, and replay

Workflows provide typed inputs, bounded steps, conditions, retries, outputs,
evidence, traces, and terminal proof. Authoring commands compile YAML/JSON,
format, validate, lint, preview, diff, initialize templates, and record
semantic events. Checkpoints are at most 4 KiB and contain no secrets.

Resume refuses definition mismatch, route drift, completed checkpoints, and
post-dispatch uncertainty. Redacted reliability replay bundles are scenario-
bound evidence; attaching one does not start or mutate a browser.

## Knowledge and advisory memory

Persistent knowledge is isolated by exact origin, profile, workspace, backend,
surface, and lifecycle evidence. Records may be fresh, stale, contradicted, or
quarantined. Retrieval is bounded and exact/graph-compatible; embeddings are
disabled unless explicitly injected.

The separate advisory memory commands inspect, explain, export, forget, prune,
and reindex memory records. Neither memory system stores live browser handles
or authorizes an action.

## Development Runtime

The project runtime provides canonical-root detection, bounded file listing
and reads, native buffers, atomic saves, undo/redo, fuzzy search, PTYs, process
health/output, real rust-analyzer diagnostics, source/runtime graph, semantic
breakpoints, actor-attributed timeline/events, replay, Git worktree
experiments, collaboration claims, Neovim probes, resident sessions,
reconnect capsules, attention inbox, verification cards, evidence-aware review
prompts, and a fixed-path external harness bridge.

Project reads are handle-bound and capped. Mutations stay inside the canonical
root and record actor provenance. Prompt text and tool arguments are represented
in audit state by bounded metadata and digests, not raw values.

The five primary destinations are Agent, Code, Browser, Terminal, and Git.
Tasks, Debug, and services/settings are contextual `/` actions. Auto layout
uses phone below 72 columns or 22 rows, compact below 118 columns or 32 rows,
and desktop otherwise; `--tui-layout` can force a mode.

The TUI opens directly into the workspace. Glass Core owns provider setup,
resident coding tools, and their permission decisions. Glass owns workspace
operations and integrations. `Ctrl-L` opens the shared composer dock on every
surface. Composer `Enter` sends and stays open; `Esc` closes. Local or
pre-dispatch failures keep the draft for retry. A Core error for an accepted
prompt marks its attempt failed and the agent idle, shows a bounded error
summary, and adds the attempt to Attention Inbox. Inspect it and choose Retry
failed or uncertain message from `/`; Glass does not replay it automatically.

The Code file preview shows the selected file and wraps long lines on narrow terminals.
Switching to Code queues the selected-file preview if the workspace is busy.
`Enter` or `i` enters full-screen editing. `Alt-W` toggles soft wrap off by
default; wrapped source uses whitespace-aware reflow and continuation gutters,
keeping cursor, selection, and syntax highlighting synchronized. Off uses
horizontal source-column scrolling. `Ctrl-S` saves, `Ctrl-Z`/`Ctrl-Y` undo/redo,
and opening the composer from Code shows a removable context chip for the
focused path, selected range, and unsaved buffer snapshot. The Agent surface
does not attach viewed files implicitly. The editor starts in INSERT. `Esc`
returns to NORMAL.
`Esc` from NORMAL on a clean buffer leaves the editor. Unsaved buffers offer
`S` save, `D` discard, `Q` discard-and-quit, or `Esc`/`N` stay. `Ctrl-C` opens
Glass quit confirmation from editor input; an already-open unsaved-exit prompt
keeps its save/discard/stay choices.

The native editor adds modal motions, operators, tree-sitter structural
textobjects with lexical fallback, local or resident-agent FIM ghosts, and LSP
hover, definition, references, symbols, and inlay hints. Gutter marks expose
diagnostics, Git hunks, Agent carets, source-page links, proof results, and
comments. Bounded Agent pair-apply proposals stream into the buffer for
accept/reject/yield, while prove-it text attaches a predicate to the agent
request and becomes evidence only after live browser verification passes.

The `REVIEW` panel summarizes open anchored comments, pending exact-base
proposals, and checkpoints. Collaboration routes from the general command
palette (`Ctrl-K`) include `editor comment-selection TEXT`,
`editor comment PATH START END TEXT`, `editor comment-resolve ID`,
`editor propose PATH SUMMARY TEXT`, `editor proposals`, `editor accept ID`,
`editor reject ID`, `editor checkpoint NAME`, `editor restore CHECKPOINT_ID`,
and `editor replace-selection TEXT`. Conflicting claims and stale proposal
bases fail closed; resident buffers change until `editor save PATH` from the
palette or `Ctrl-S`.

The optional development-TUI browser presentation is semantic-first and
pixel-off by default. `browser view` from `Ctrl-K` toggles the selected path. With
`--tui-live auto` and backend `auto`, Herdr is used only when detected;
otherwise presentation stays semantic-only. `--tui-live on` with backend
`auto` uses bounded ANSI; explicit Kitty emits Kitty graphics and explicit
ANSI uses true-color half-blocks. An unavailable explicit Herdr backend remains
semantic-only. Quality `data|balanced|smooth` targets approximately 3/6/12 FPS;
failed capture clears live mode. The standalone `glass-browser` TUI uses
`live on`/`live off` and has no project, agent, editor, PTY, or Remote View
routes.

The development-TUI `browser remote-open` action in `Ctrl-K` starts a tokenized,
revocable, loopback-only Remote View and prints an SSH-forward hint. It is not
a standalone `glass-browser` command. Chrome CDP, Remote View, and application
servers must remain private.


## Backends and surfaces

The Glass-owned native engine is the primary backend for feature-enabled CLI,
MCP, TUI, resident, and portable-session browser paths. Chromium/CDP remains
available only as an explicit migration backend; native selection never falls
back silently to CDP. Firefox WebDriver BiDi and Safari W3C WebDriver are
external adapters for the smaller portable semantic command set.

The native backend supports local and external HTTP(S) documents, registered
Rust fixtures, target and frame topology, storage and download paths, semantic
and point actions, compact evidence, revisioned recovery, bounded presentation,
and PNG capture. Its CSS and layout implementation remains a bounded subset of
the platform rather than browser-wide conformance. The detailed property and
exclusion list belongs to
[Native browser engine](architecture/native-engine.md); this reference only
summarizes the user-visible capability.

The proof backend is browser-free and certifies protocol conformance only.
Capability omission or incompatibility is a typed denial. Glass does not fall
back to raw transport or another backend.

Surface contracts describe document, frame, shadow, SVG, canvas, media,
embedded, PDF, browser-native, remote-stream, terminal, and extension
boundaries with provenance and coverage. Detection alone does not authorize
interaction. Coordinate actions require strong geometry evidence.
## TypeScript and Python clients

Repository clients in `clients/typescript` and `clients/python` are thin MCP
clients, not browser runtimes. They negotiate capabilities, expose browser and
Development Runtime helpers, maintain bounded request state, support
cancellation, cursor-based project events, process-health waits, reconnect
workflows, and mutation-lease scopes. They are part of the current `0.3.14`
source checkout, not published npm or PyPI packages.

Run their browser-free conformance smokes:

```console
npm --prefix clients/typescript run typecheck
GLASS_BINARY="$PWD/target/release/glass" node clients/typescript/smoke.mjs
GLASS_BINARY="$PWD/target/release/glass" python3 clients/python/smoke.py
```

## Limits and failure rules

Every input and retained output has a contract-specific bound. Unknown fields,
unknown variants, stale revisions, ambiguous targets, missing capabilities,
unsafe paths, oversized frames, and unsupported platform gates fail explicitly.
Glass does not silently retry a possibly applied mutation, downgrade evidence,
capture a screenshot, select a different target, or fall back from an explicit
backend preference.
