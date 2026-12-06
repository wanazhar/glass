# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and intends to use [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Resident agents can now run on the `glass-core` engine. Glass starts
  `glass-core runtime` as a subprocess, speaks its documented JSON-RPC 2.0 host
  protocol, registers its governed Glass integration catalog with the session,
  and executes every host integration `tool/execute` call itself. Core executes
  its native coding tools. The adapter is `core_runtime.rs`; engine selection
  is `resident_harness.rs`, and `GLASS_CORE_BINARY` selects a specific engine
  executable. Readiness (`glass agent doctor`, `glass agent status`) reports
  the selected engine, protocol version, provider readiness, and ordered
  remediation.
- Offline fixture tests drive a fake `glass-core runtime` over the real
  protocol: session startup, a full turn with a host tool call, a mutation that
  parks on an approval frame and resumes on the human decision, and rejection
  of an unknown approval frame. They need no provider account.

### Changed

- Marble's web UI now uses Everyone, Marbles, Activity, and Settings, with
  responsive navigation, named chats, identity and memory editors, scheduled
  activity, and separate connection and engine-health indicators. Markdown
  replies render safely, and paused messages can be withdrawn before resuming.
- Glass Core is the sole resident engine. Glass no longer includes the Pi
  runtime, selector, setup flow, or Pi-specific command surface. Glass retains
  ownership of browser, Git, review, and workspace integrations while Core
  owns provider connections and native coding tools.
- Product positioning is collaboration-first. The README, security policy,
  positioning guide, and getting-started guide now describe a resident agent as
  a teammate with the same tools as the human, and describe the remaining
  boundaries in terms of legibility, revisions, attribution, and reversibility
  rather than limiting a trusted collaborator.

### Added

- Native content-worker timer and lifetime notifications now wake a bounded
  owner pump that routes page turns by exact context/frame identity and sends
  their effects through the native browser cascade. Parent-frame event and
  frame-script routes snapshot owners before awaiting them. ServiceWorker-client
  synchronization now reconciles a target/frame snapshot outside the shared
  target registry and validates it before commit and client-lease persistence;
  lease persistence itself remains synchronous under the registry. A dedicated
  gate serializes sync invocations, and owner draining/replacement remains
  sequential. Topology is checked again after publication and a changed
  snapshot triggers a bounded retry; atomic visibility across every owner and
  process-backed delivery remain under development.
- Exposed structured native semantic observation, selectable observation
  levels, page inspection/bootstrap, and revision-checked region expansion through
  the canonical Rust `BrowserSession` API.
- Exposed native target and frame listing, creation, selection, and closure
  through standard Rust `BrowserSession` methods backed by the native topology
  registry; parent visible-text observations exclude HTML frame fallback text
  without rewriting fallback content in the DOM.
- Exposed native back/forward history, revision-checked reload, and owner
  recovery through standard Rust `BrowserSession` methods; stale guarded
  controls fail without switching transports.
- Added real revision-guarded stop-loading for in-flight native HTTP(S)
  navigation through `BrowserSession` and the in-process native TUI. Cancelled
  loads preserve the committed document; the navigation future discards the
  partial response and reaps its content worker after the stop request is
  accepted.
- Added concurrent stop-loading controls to the native persistent owner. It
  continues polling one active browser command while servicing revision-checked
  stop requests, and returns explicit busy errors for other concurrent browser
  operations. The attached native TUI now routes `Alt+S` through the owner and
  accepts the owner’s deep-DOM observation shape when no load-completion field
  is present.
- Added bounded bitmap-font glyph decoding for native text rendering. PNG,
  premultiplied BGRA32, monochrome, and grayscale strikes retain selected-face
  offsets and embedded alpha under finite raster budgets; unsupported or
  malformed payloads fall back to existing outline rendering.

### Fixed

- Covered HTTP(S) requests initiated by the sandboxed content process select
  the owner-checked parent cookie broker by resolved target, without requiring
  an HTTP(S) owner URL. The content-process loader can no longer read or mutate
  cookie state, import a parent cookie profile, or publish cookie changes; a
  nonempty child cookie journal is rejected. Local-owner code continues using
  the browser engine's parent loader directly, and local file, Blob, fixture,
  and other non-network resources stay local. The content loader now rejects
  every direct HTTP(S) request unless it reaches the parent broker; remaining
  request classes must be wired through that broker to restore availability.
- Browser-owned SharedWorker EventSource open, streamed responses, reconnect,
  and close now run through the parent coordinator and its shared context
  cookie jar. Bounded SSE chunks are delivered to the owning worker; response
  cookies remain parent-owned and persist for later page requests and profile
  reopen. Glass runtime entrypoints use a 4 MiB Tokio thread stack after the
  focused event-pump path overflowed at the default size; the regression passes
  without a shell stack override.
- Browser-owned SharedWorker WebSocket handshakes, text/binary frame sends and
  receives, explicit close, and last-owner cancellation now run through the
  parent coordinator. The parent selects HttpOnly handshake cookies and applies
  response cookies to the shared profile; bounded channels carry frames and
  lifecycle events to the worker. A process-backed regression verifies
  protocol negotiation, cookie persistence, profile isolation, and both close
  paths.
- A ServiceWorker FetchEvent resumed after `clients.openWindow()` now keeps the
  parent-owned cookie broker across its pending continuation. The resumed
  request carries the parent's captured document owner over IPC, which the
  content process validates before dispatch; an HttpOnly response cookie is
  accepted by the parent and sent on the subsequent page request. The
  content-worker protocol advanced to version 32 for this owner-bound
  resolution.
- Native host `fetch_async` now carries its exact parent-captured document
  owner into content-process ServiceWorker interception. Nested ServiceWorker
  Fetch requests use the parent cookie/network broker, and an HttpOnly response
  cookie is reused by a later host Fetch. The content-worker protocol is now
  version 33.
- ServiceWorker `postMessage` and page-to-ServiceWorker MessagePort event Fetches
  now retain the owner-checked parent cookie broker for content-worker turns.
  A process-backed regression covers parent-owned HttpOnly response-cookie
  persistence and use by the following page request.
- Initial document-load DedicatedWorker startup Fetch and local SharedWorker
  creation/connect Fetch now use the owner-checked parent cookie broker.
  Captured-load Fetches are accepted only for the exact in-flight document
  owner; explicit SharedWorker MessagePort turns also retain the broker.
  Process-backed regressions
  verify HttpOnly request-cookie selection, response-cookie rotation, and
  visible-only `document.cookie` without a child-loader fallback.
- HTTP(S) stylesheets, CSS imports/fonts, images, and media created by page
  action mutations now settle through the owner-checked parent resource broker.
  Mutation IPC carries the parent loader, so these requests use parent-owned
  cookie selection and response updates without a child-loader fallback. A
  process-backed click regression covers a dynamic stylesheet/import chain,
  HttpOnly propagation, and the visible-only `document.cookie` projection.
- HTTP(S) classic and module scripts inserted by inline scripts during initial
  document loading now use the owner-checked parent network/cookie broker.
  The navigation regression verifies HttpOnly request cookies, response-cookie
  acceptance, and a script-visible-only projection for the inserted script.
- Synchronous page and dedicated Worker XHR now use a blocking parent
  network/cookie broker round trip. Pending script cookie writes are applied
  before request-cookie selection; response `Set-Cookie` stays in the parent,
  and only the visible cookie projection returns to the page realm. The
  process-backed regression covers HttpOnly request cookies, same-name response
  cookie rotation, and subsequent requests.
- Page and dedicated Worker WebSocket handshakes, frame sends/receives, and
  closes now use the parent network/cookie broker. The parent owns each live
  socket, selects HttpOnly request cookies, and applies handshake `Set-Cookie`;
  the child receives only opaque stream IDs and bounded frame data. Page and
  Worker regressions cover request-cookie selection, and the page regression
  verifies handshake response-cookie persistence. The content-worker protocol
  is now version 30. At that checkpoint, other child-direct network paths
  remained tracked under Slice 843; the latest transport guard rejects their
  direct HTTP(S) attempts until they are brokered.
- Page and dedicated Worker EventSource open, live response reads, reconnects,
  and close now use the parent network/cookie broker. The content process
  receives bounded chunks via opaque stream IDs, never cookie headers; worker
  requests retain the worker-script initiator URL while the parent-captured
  page owner scopes their IPC stream. Focused regressions verify parent-selected
  request cookies and persisted HttpOnly response cookies. This advances the
  content-worker protocol to version 29. At that checkpoint, other child-
  direct network paths remained tracked under Slice 843; the latest transport
  guard rejects their direct HTTP(S) attempts until they are brokered.
- At the earlier timer checkpoint, browser-coordinated DedicatedWorker timers
  deferred to the exact page-owner turn while standalone content-process
  timers still ran locally. Slice 843 now removes that exception: every
  autonomous DedicatedWorker and ServiceWorker timer waits for the exact owner
  turn and parent Fetch broker, and Worker Fetch-stream callbacks are pumped
  inside that broker scope. Standalone process-backed regressions for both
  worker types pass with parent-selected HttpOnly cookies and response-cookie
  rotation.
- Durable cookies now live in a parent-managed `<profile>.cookies` sidecar.
  Legacy combined profiles migrate before a content worker starts; the child
  loader no longer hydrates cookies from the shared Web Storage path, and its
  profile writes keep the cookie field empty. Full-cookie `set_cookies` IPC
  and cookie-change sync commands are replaced with an owner- and URL-scoped,
  script-visible `document.cookie` projection; script setter writes no longer
  mutate the child loader. At that checkpoint, child-generated changes from
  direct internal network paths could still be journaled to the parent. The
  latest hardening rejects those journals and direct HTTP(S) transport;
  complete parent-only network ownership remains open until uncovered request
  classes are brokered. This advances the content-worker protocol to version
  27.
- Service Worker navigation preload now preserves NavigationPreloadManager
  identity across repeated page-bootstrap injection. Parent-brokered preloads
  use an owner-bound cancellation handshake: unfinished requests are cancelled
  when a fast Service Worker response wins, and an already-completed reply is
  drained rather than decoded as a content command. The focused preload
  process regression passes with content-worker protocol version 26.
- Native cookie enumeration now reads from the parent loader plus its pending
  process-cookie journal. The host applies child-reported mutations to the
  durable profile and owns import/clear persistence; the process no longer
  returns a complete profile in response to API enumeration or receives a
  complete profile/change batch from its parent. Each explicit
  page-script turn now receives a parent-computed, URL-scoped visible cookie
  projection and returns bounded owner-tagged setter writes—even when the turn
  makes no Fetch—for the parent to apply. Child-side full-profile mirroring,
  shared profile access, and parent-broker coverage remain in progress;
  uncovered direct child HTTP(S) attempts now fail closed at the transport
  boundary.
- The unhandled-network fallback for the bounded native host Fetch command and
  eligible HTTP(S) Fetch requests from explicit page-script evaluation now run
  through a parent broker. For eligible script Fetches, the parent reconciles
  queued child cookie changes and same-turn, owner-tagged `document.cookie`
  writes before selecting request cookies or accepting response cookies. It
  returns only the visible `document.cookie` projection to the script realm.
  Standard buffered Fetches emitted during dedicated-worker initialization in
  an explicit page script and while handling that page's `Worker.postMessage`
  now also use the parent broker. The page document remains the cookie owner
  while the worker script URL remains the request base; same-turn page writes
  and response-cookie updates are applied by the parent. The worker's existing
  response-stream interface is retained, but the parent transport buffers the
  response. Explicit-turn page and dedicated-worker upload streams, including
  page uploads declined by a controlled Service Worker, are buffered within
  the existing limit and then sent through the parent. Service Worker-originated
  upload streams remain outside this path. At this earlier checkpoint,
  browser-coordinated DedicatedWorker timers were deferred to the exact
  context/frame owner while standalone content-process timers still ran locally;
  Slice 843's latest checkpoint below removes that exception. The
  `browser_owned_worker_timer_fetch_uses_parent_cookie_authority` regression
  passed (1 passed; 22.87 seconds) under that earlier scope. HTTP(S)
  DedicatedWorker and SharedWorker
  entry scripts, classic `importScripts()` dependencies, and worker static and
  dynamic module dependencies now use the parent's specialized script loader.
  Cookie writes are applied before loading; the child receives only bounded
  source, final URL, response Referrer-Policy, and the script-visible cookie
  projection. HTTP(S) dynamic page classic/module script elements, their static
  module dependencies, and runtime `import()` requests discovered during an
  explicit parent-brokered page turn now use the same parent authority; local
  blob/file sources remain local. The process regression verifies a dynamic
  module root and its static dependency, including same-turn setter writes,
  HttpOnly response-cookie propagation, and the script-visible projection.
  Unhandled HTTP(S) top-level navigation now requests its document from the
  parent loader after content-side Service Worker interception declines it.
  The parent owns navigation cookie matching and response-cookie acceptance;
  only the bounded decoded document, response policy headers, and URL-scoped
  visible cookie projection cross back to the child. Parser-discovered HTTP(S)
  classic and module scripts, including static module dependencies, now use the
  parent script broker during initial loading; the parent validates their
  captured load owner and returns only the visible projection. The extended
  process-backed `native_content_process_http_navigation_uses_parent_cookie_authority`
  regression now covers initial stylesheets, their static CSS imports, and an
  image alongside a classic parser script (1 test; 24.90 seconds). It verifies
  ordered request-cookie selection, response-cookie acceptance, HttpOnly
  invisibility, and parent cookie API retention. The parent receives the
  applied meta-CSP policy list; `img-src 'self'` blocks a cross-origin image
  before network access. The initial module graph still lacks a dedicated
  cookie regression. At that checkpoint, fonts/media, dynamically attached
  stylesheets, and Service Worker-provided navigation responses remained
  child-side paths. The follow-up process run passed (1 test; 25.76 seconds)
  after HTTP(S) media elements moved to the parent broker; it verifies the
  parent's media `Set-Cookie` updates reach the next parser request while
  HttpOnly remains absent from `document.cookie`. Protocol version 24 now
  brokers initial and dynamically recascaded CSS `@font-face` and explicit page
  `FontFace` destination loads through the parent font loader. The extended
  process regression passed (1 test; 32.16 seconds), checking cookie ordering
  from a CSS font through a later image, HttpOnly exclusion from the
  `FontFace.load()` script projection,
  and both cookies set by that font response on a later Fetch. Font requests
  outside a parent-broker-enabled content operation remain child-side paths.
  Dynamic HTTP(S) stylesheet links and their CSS imports during an explicit
  parent-brokered page-script turn now use the existing parent stylesheet
  loader. The process-backed referrer-policy regression passed (1 test; 29.43
  seconds), covering HttpOnly cookie selection and acceptance across the
  dynamic stylesheet, its import, and a later Fetch without changing cascade
  or referrer behavior. Dynamic stylesheet requests outside a parent-brokered
  script or user-action mutation transaction and Service-Worker-provided
  navigation responses remain child-side paths.
  The Service Worker `clients.openWindow`-resumed navigation regression also
  passed (1 test; 34.25 seconds).
  The existing nested dynamic classic-script regression passed (1 test; 19.89
  seconds); runtime `import()` still needs cookie-specific process coverage.
  At this earlier checkpoint, other page subresources, Service Worker
  lifetime/background work,
  independently delivered SharedWorker events,
  worker module/font destinations, and other autonomous worker network turns
  remain outside this broker path. The child still has a full cookie mirror and
  profile-path access, so parent-only cookie authority is not complete.
  HTTP(S) Service Worker registration/update and persisted-restoration entry
  scripts and their classic `importScripts()` or static module dependencies
  now use the parent broker during parser-time registration, explicit
  page-script turns, and matching-document initialization. The new
  process-backed module-registration regression passed (1 test; 24.85 seconds),
  checking parent HttpOnly cookies across the page, script entry, module
  dependency, and update requests while keeping `document.cookie` empty. The
  restart regression passed (1 test; 33.09 seconds), verifying restored worker
  entry/dependency cookies are applied by the parent before the next
  navigation. The
  live-document referrer-policy regression passed (1 test; 26.09 seconds) after
  successful history synchronization began updating the parent's active owner
  URL. Browser-coordinated Service Worker timer callbacks in process-backed
  documents now run on the page owner's script turn with its parent Fetch
  broker. The process-backed
  `browser_owned_service_worker_timer_fetch_uses_parent_cookie_authority`
  regression passed (1 test; 22.89 seconds), verifying parent-selected
  HttpOnly cookies on the first timer Fetch, a parent-accepted cookie rotation,
  and the updated cookie on the next timer Fetch while script-visible cookies
  remain filtered. Non-awaited standard Fetches created by a controlled
  FetchEvent now queue for parent brokering on the next exact-owner turn, so
  the independent `respondWith()` response is not held for that work. The
  process-backed
  `browser_owned_service_worker_lifetime_fetch_uses_parent_cookie_authority`
  regression passed (1 test; 28.49 seconds), verifying parent-selected
  HttpOnly cookies, accepted rotation, and the rotated cookie on a following
  page Fetch. Streamed Fetch uploads created by a controlled Service Worker
  during a parent-brokered FetchEvent now collect within the existing body and
  chunk limits before using that same parent broker. The process-backed
  `native_content_process_service_worker_stream_upload_uses_parent_cookie_authority`
  regression verifies parent-selected HttpOnly and same-turn page cookies on
  the upload, parent acceptance of its HttpOnly rotation, and the rotated
  cookie on the next request while the page projection stays filtered. This
  upload path buffers before network dispatch and does not retain
  socket-level upload backpressure; background work outside intercepted
  FetchEvents and other internal network paths remain child-side.
  Parent-brokered Service Worker registration/update now retains the parent
  Fetch broker through the worker source evaluation and `install`/`activate`
  lifecycle settlements. The process-backed
  `native_content_process_service_worker_lifecycle_fetches_use_parent_cookie_authority`
  regression verifies the same-turn page cookie on the worker script and
  lifecycle Fetches, an HttpOnly `Set-Cookie` from install on the activate
  Fetch, and both accepted lifecycle cookies on the next page Fetch while
  hidden from `document.cookie`. Captured-load Fetches still require the exact
  active or in-flight document owner. Navigation-time activation of an already
  waiting worker, navigation preload, and the navigation FetchEvent now retain
  the parent broker through the same captured-load owner check. The process-
  backed `native_content_process_waiting_service_worker_navigation_uses_parent_cookie_authority`
  regression verifies the parent-owned HttpOnly cookie sequence through
  activation, preload, the worker navigation Fetch, and the next page Fetch,
  while the page sees only its non-HttpOnly cookie. Background work outside
  intercepted FetchEvents and other internal network paths remain child-side.
  Content-worker parent-Fetch IPC is protocol version 25, including validated
  captured-load and top-level-navigation request metadata.
- Native content-worker dialog IPC now uses one stdin reader to route dialog
  decisions separately from ordinary asynchronous requests.
- Native event-pump shutdown now cancels an in-flight owner turn through a
  dedicated signal, so normal content-event wakeups cannot accidentally stop
  the pump; dropping the runtime owner also requests stop while an internal
  pump reference is active.

### Changed

- Breaking: `BrowserSession::start` now accepts `NativeEngineConfig` and starts
  the native backend directly. Existing Chrome/CDP callers must migrate to
  `CdpBrowserSession::start` with `SessionOptions`; the native session never
  falls back.
- Updated the managed native Pi AgentSession SDK to `0.84.4`; the published
  `0.3.14` release remains documented with its shipped `0.84.3` pin.

## [0.3.14] - 2026-08-29

### Added

- Shared composer dock on every surface (`Ctrl-L`, `Alt-A` from the editor)
  with Ask/Plan/Agent modes. Default mode is Agent. Ask and Plan are
  fail-closed for mutations.
- Workspace-local Agent todos (`glass.todo.list` / `write` / `complete`) on
  Agent and Tasks, persisted at `.glass/todos/session.json`. These are not the
  overnight task DAG.
- Git workbench auto-diff on surface enter, plus governed `glass.git.fetch`,
  `pull`, `merge`, and `rebase` tools.

### Changed

- Editor modal flow: INSERT `Esc` returns to NORMAL; NORMAL `Esc` leaves a
  clean buffer. `Ctrl-C` opens Glass quit confirmation unless an already-open
  unsaved-exit prompt is handling its save/discard/stay choices.
- TUI discovery is dock, `:`, and `a`. Help lists power-user chords as silent
  aliases. Desktop inner workbenches stay side-by-side.
- More `doctor` stays on More. Code preview and Trust `T` queue while the
  workspace lock is busy.

### Fixed

- Git overlay keys no longer trap confirm or palette input.
- Porcelain v2 unmodified dots no longer mis-stage files.

## [0.3.13] - 2026-08-27

### Added

- Added path-aware Code/editor and diff rendering with syntect plus a
  deterministic manual/plain-text fallback. Markdown fenced code and Mermaid
  source receive dedicated rendering, with aliases for TypeScript, Swift,
  Kotlin, Dart, and Dockerfile-like paths; diff hunks retain syntax highlighting
  with add/remove backgrounds.

- Added actor-attributed editor collaboration: durable line comments and
  resolution, reviewable replacement proposals with pending, accepted,
  rejected, and stale states, and named in-memory checkpoints. Proposals retain
  their base content and revision and become stale instead of overwriting a
  changed buffer. The Code surface exposes `editor comment PATH START END TEXT`,
  `editor comment-selection TEXT`, `editor propose PATH SUMMARY TEXT`,
  `editor proposals`, and `editor checkpoint NAME` commands.

### Changed

- Reframed the Glass Dev TUI and embedded Pi prompt around a coding workspace:
  the Agent landing surface now presents repository changes, checks, and the
  optional browser app view alongside the conversation. Browser automation
  remains an explicit UI-work surface instead of the product's default.

- Made `glass` a complete in-TUI development-suite entry point: trust,
  readiness, Pi setup/login, the composer, project files, PTYs, tests, LSP,
  Git, tasks, and browser controls are reachable without a separate CLI or
  daemon bootstrap. `:actions` and surface command menus expose the guided
  routes; `glass harness` lists or launches installed harnesses, while
  bounded delegation uses `glass agent delegate` and `:harness delegate`.

- Added a bounded live-browser presentation path for Kitty terminal graphics
  alongside Herdr and ANSI half-block output. `--tui-live` remains off by
  default; explicit backend selection supports `auto`, `herdr`, `kitty`, and
  `ansi`, with bounded `data`, `balanced`, and `smooth` quality profiles and
  `contain`, `cover`, and `actual` fitting for ANSI sampling. Semantic output
  remains the recovery path when live pixels are disabled or unavailable.

- Updated the managed Pi runtime workflow to the current pinned SDK `0.84.3`.
  Agent readiness, setup/update, resident-session selection, retryable turns,
  and governed tool execution remain exposed through the TUI and CLI without
  silently selecting an upstream version.

### Fixed

- Synchronized wrapped editor source rows, selections, and cursor positions
  with the source viewport. Long lines now wrap within the available pane,
  retain their syntax and selection styling, and place the visual cursor at
  the corresponding wrapped row and column, including the end-of-line case.

## [0.3.12] - 2026-08-22

### Changed

- Refreshed the Glass Dev TUI with consistent responsive panels, surface
  hotkey badges, contextual action details, status colors, and bounded mobile
  composer/palette input so onboarding and dev-suite launchers stay legible
  on desktop and narrow terminals.

- Added rounded panel frames, section rails, status glyphs, a first-step Agent
  landing card, responsive quick-key rails, and clearer action-menu separators
  across desktop, compact, and mobile TUI layouts.

- Added a human browser-target picker on the App surface (`T`) with bounded
  query filtering, redacted URL display, and one-use target-selection
  confirmation. TUI browser start now defaults to headed persistent profiles;
  `--incognito --headless` remains available for disposable sessions.

- Added `glass archive-targets`, a read-only, 64 KiB-bounded JSON export of
  redacted page-target inventory with policy-checked output paths.

- Added an explicit Pi runtime refresh path: Agent surface `u`, `:agent update`,
  `glass agent setup --update`, and the `glass.agent.setup` update flag all
  reinstall the release-pinned SDK without silently selecting a new upstream
  version.
- Pinned the managed Pi AgentSession SDK to `0.84.2` after verifying the
  unchanged Glass runtime surface with the native SDK lifecycle smoke test.

### Fixed

- Keep the Unix-only PTY integration suite out of Windows builds and use the
  platform-correct `openpty` window pointer ABI on macOS.

- Starting the TUI now configures the embedded Pi agent against the shared
  Glass workspace; setup, login, chat, and governed browser tools no longer
  require a separate CLI or daemon bootstrap.
- Unknown Pi tool calls now emit one rejected evidence event and abort the
  current turn instead of looping; composer retries automatically restart a
  failed or cancelled selected agent session.

## [0.3.11] - 2026-08-17

### Added

- Discoverable per-surface action menus (`a`) so ordinary flows no longer
  require memorized palette command strings.
- Live browser visuals through the ANSI half-block renderer in both the
  standalone Browser TUI (`--tui-live on`, honoring
  `--tui-live-backend/--tui-live-quality/--tui-live-fit`, which were previously
  parsed but unused) and the embedded App surface (`v` toggles live view).
- In-TUI browser recovery sheet: a port collision or failed attach now offers
  attach, automatic free-port launch, or an explicit-port retry without
  leaving the workspace.
- Context-sensitive right pane projecting the active agent, editing target,
  selected semantic entity, trust attention, and running task count.
- Welcome/onboarding summary on the More surface with project detection,
  agent readiness, and next actions.
- Designed human projections for trust inspection, workflow state, git, tests,
  debugger, kernels, LSP, and browser tool results; screenshots report size
  instead of inlining base64. Raw JSON remains available via CLI/MCP.
- Agent conversation rendering as YOU/GLASS AGENT blocks with tool-call rows
  and state glyphs; steer (Ctrl-D) and abort (Ctrl-X) from the composer.
- Background display snapshots and governed tool jobs keep git status, agent
  history, browser operations, and other resident work off the terminal event
  loop; slow refreshes expose their latency in the status bar.
- Incremental agent event cursors, complete resident-surface snapshots, and
  off-thread embedded browser screenshot capture.
- Multi-buffer Code surface with `[/]` switching, syntax markers, diagnostic
  gutter markers, inline Git diff (`d`), and a unified `?` keyboard cockpit.
- Phone and compact layouts now expose operation status beside their navigation
  hints, and startup renders the cockpit before background projections hydrate.
- Agent composer sends, aborts, Pi setup, Git diff, browser recovery, and live
  capture use governed background paths instead of blocking terminal input.

### Fixed

- Ctrl+C now quits from composer, palette, and edit modes instead of inserting
  a literal `c` into user input.
- Mouse wheel scrolls surface content; left clicks select navigation entries
  and semantic entities instead of being captured and ignored.
- PageUp/PageDown/Home/End scroll panes; editor viewport follows the cursor
  instead of showing only the first 24 lines.
- Rust `{:?}` debug formatting no longer leaks into status lines, headers,
  authority footers, or trust state.
- `Esc` closes active modals while background work runs, and `?` remains usable
  inside the composer, command palette, and editor.
- Phone trust controls no longer display misleading surface-navigation hints.
  Action-menu prefills remove documentation placeholders such as `NAME` and
  `QUERY` before opening the editable command.
- Standalone Browser TUI semantic selection no longer sends a CDP highlight on
  every arrow key, and its header now allocates enough rows for status feedback.
- Live-view failure clears the active toggle and reports the failure instead of
  leaving a stale starting message.

## [0.3.10] - 2026-08-17

This signed exact-tag candidate failed release validation before publication
because its tagged release notes contained forbidden pre-publication wording.
The immutable v0.3.10 tag is retained as failed audit evidence; the corrected
release is v0.3.11.


## [0.3.9] - 2026-08-12

### Fixed

- Make recoverable-operation and cross-workspace concurrency tests assert
  observable state rather than host-specific subsecond scheduler timing.

## [0.3.8] - 2026-08-12

This exact-tag candidate was not published; Windows CI exposed the scheduler
timing assumptions repaired in 0.3.9.

### Fixed

- Synchronize the Windows-only native daemon lifecycle fixture with the stable
  recoverable-operation request schema so all-target Windows checks compile.

## [0.3.7] - 2026-08-12

This exact-tag candidate was not published; Windows CI exposed the fixture
schema mismatch repaired in 0.3.8.

### Fixed

- Keep standalone Browser TUI startup off the input loop so clean hosts can
  render, accept quit/navigation input, and restore terminal modes immediately;
  browser startup remains explicit or demand-driven by navigation.

## [0.3.6] - 2026-08-12

### Added

- Added one canonical revision-safe BrowserWorkspace across the standalone and
  embedded App TUIs, live semantic highlighting, explicit Herdr/Remote View
  presentation, workflows, target recovery, and direct browser controls.
- Added managed Pi doctor/setup/status, recoverable daemon operations, inferred
  task verification, a direct Agent conversation, native editor interactions,
  designed runtime/Git/task projections, and purpose-built phone navigation.

### Changed

- Reconstructed desktop and phone information architecture around Agent, Code,
  App, Terminal, Tasks, Git, Debug, and contextual More instead of raw JSON
  diagnostics and equal-weight subsystems.
- Long daemon mutations now return stable operation identities with bounded
  events, inspection, cancellation, reconnect, and reconciliation semantics.

### Fixed

- Join every owned Agent worker on completion, cancellation, panic, and drop;
  panics now become attributed failures instead of detached worker leaks.
- Stop treating Agent settlement as verified task success by default.

### Security

- Browser actions inherit the displayed semantic revision and invalidate stale
  targets; human takeover pauses Glass mutation until explicit reconciliation.
- Remote View remains loopback-only, random-token protected, bounded, newest
  frame only, revision checked, and explicitly revocable.

## [0.3.4] - 2026-08-10

### Added

- Added the Glass-owned resident Development Workspace with shared editor,
  PTY, Git, test, LSP, DAP, execution-kernel, browser, semantic-memory,
  workflow, graph, replay, experiment, and customization services.
- Added native Pi session controls, independent concurrent Pi agents with
  dependency scheduling and cancellation, bounded evidence, model/thinking
  controls, persistent sessions, and durable-daemon tool brokerage.
- Added real DAP framing and lifecycle support, including launch/attach,
  configuration sequencing, breakpoints and exception filters, stepping,
  threads, stacks, scopes, variables, evaluation, restart, disconnect, and
  termination. A live debugpy scenario exercises breakpoint-to-continue state.
- Added a complete shared LSP manager with lifecycle, diagnostics, completion,
  navigation, symbols, signature help, code actions, formatting, semantic
  tokens, rename, attribution events, and a bounded raw request escape hatch.
- Added native Git/worktree operations, structured test discovery and runs,
  affected/watch/cancel flows, and persistent Python, JavaScript, shell, and
  SQLite kernels.
- Added isolated competing experiments and evidence-derived ranking, plus a
  typed causal Development Graph and observable replay/diff timeline.
- Added strict `glass.toml` customization for Pi skills, agent defaults,
  configured LSP/DAP/test services, bounded hooks, commands, and governed
  schema-validated custom tools.

### Changed

- `glass-dev` now owns the full development TUI and resident service registry;
  `glass-browser` remains the one-way browser-intelligence dependency and
  standalone browser product.
- `glass --mcp` merges the browser catalog with every available resident Glass
  Dev tool. External CLI and MCP callers use the same actor-attributed,
  revision-checked router as Pi and the TUI without being nested through Pi.
- The native TUI is decomposed into state, command, and rendering modules with
  desktop, compact, and phone layouts and command-palette access to editor,
  agents, processes, LSP, DAP, Git, tests, kernels, experiments, graph, replay,
  browser, and workflow controls.
- `glassd` now owns complete Development Workspaces across client disconnects,
  retaining Pi sessions, processes, browser identity, language/debug services,
  kernels, tests, graph, replay, and configuration under scoped local IPC.

### Fixed

- Diagnose Chrome status 21 caused by confined Snap profile locks and provide
  actionable incognito, managed-Chromium, and unconfined-browser guidance.
- Automatically place persistent profiles for detected Snap Chromium in its
  accessible common-data directory, preserving zero-configuration startup on
  Linux ARM64 without `--chrome-path`, `--incognito`, or manual CDP attachment.
- Close resident Chromium sessions when their worker channel disconnects so
  headless browser processes and disposable profiles cannot become orphans.
- Sequence DAP launch/attach with `configurationDone`, matching real adapters
  such as debugpy that defer startup responses until configuration completes.

## [0.3.3] - 2026-08-10

### Added

- Added independent layout, transport, graphics, shell, and multiplexer
  classification with conservative unknown states, measured overrides, typed
  presentation profiles, policy reasons, and requested/acquired/presented
  observability.
- Added a six-view phone cockpit (Overview, Agent, Browser, Project, Diff, and
  Process), printable navigation, command-palette hints, browser recovery, and
  privacy-preserving target selection.
- Added loopback-only, random-token Remote View for the active BrowserSession,
  newest-frame delivery, bounded clients/input, revision-guarded browser input,
  SSH-forward guidance, and explicit revocation.
- Added explicit project-tree truncation/ignore evidence, checked process-state
  reads, process-group shutdown escalation, persistent LSP document lifecycle
  and language operations, and a real Neovim `--embed` Msgpack-RPC proof.
- Added attached-agent browser/project revision context and Linux, macOS, and
  Windows browser-free CI coverage.
- Added native phone-cockpit mouse/touch hit testing, searchable actions,
  revision-bound semantic taps, command history, approvals, and visible agent
  progress without requiring function keys.
- Expanded the Pi coding harness with workspace-confined read, search, edit,
  file lifecycle, process, command, diagnostic, semantic, Web IR, and task
  tools; exact per-call mutation approvals; bounded audit evidence; and a
  Glass-specific system prompt.
- Added explicit `glass --yolo` operation for trusted local automation with
  unrestricted Pi tool/resource availability and no Glass or Pi approval
  prompts, while keeping the mode visibly persistent in the cockpit.
- Added `glass update` and `glass-browser update`, which resolve the owning
  Cargo package and install root, verify source provenance, preserve the
  full/core package boundary, support dry-run/version/force/registry choices,
  and avoid Windows in-process executable replacement.

### Changed

- Restored local interactive targets to 30 FPS balanced and 60 FPS smooth;
  adaptive mode reduces resolution before rate and aggressively throttles
  settled, idle, and background work.
- Stopped inferring graphics support or phone layout from terminal/SSH names.
  Mosh now remains semantic-only and unknown remote links fail closed.
- `cargo install glass-dev` now installs both `glass` and `glass-browser` while
  `cargo install glass-browser` remains the independent core installation.
- Browser startup failure no longer terminates the TUI worker; free,
  compatible, unrelated, and unknown endpoints produce explicit recovery
  choices without silently attaching.
- Reduced remote redraw, allocation, and terminal-write pressure while keeping
  local interaction responsive, and split workspace validation by package to
  avoid Cargo's duplicate binary-target warning without losing coverage.
- Reworked the complete product, installation, uninstallation, CLI, runtime,
  mobile, architecture, security, SDK, and troubleshooting documentation.

### Fixed

- Fixed the corrupt iOS design artifact, silent 2,048-entry project-tree
  truncation, discarded PTY polling errors, child-only Unix termination,
  repeated one-shot LSP startup, and the false headless-Lua Neovim RPC claim.
- Replaced allocation-heavy workspace snapshot fingerprints with a persisted,
  monotonic revision so concurrent stale saves fail closed deterministically.
- Drained bounded PTY output before reporting process completion, moved the
  complete CLI lifecycle onto a larger Windows stack, routed bounded Windows
  commands through owned non-interactive pipes, released completed ConPTY
  masters before draining output, and removed platform-only Cargo warnings
  from browser-free builds.
- Made transient workspace operations release ownership locks explicitly so
  immediate same-process saves, reopens, and deletes cannot race lock teardown.
- Kept browser-only builds usable for file, search, and semantic development
  operations without PTY support, while gating real Neovim and command probes
  on the `development-runtime` feature.
- Corrected Windows workspace replacement and durability semantics, lock and
  refused-connection classification, portable source paths, ConPTY startup,
  Git worktree paths, and Remote View HTTP shutdown behavior.

## [0.3.2] - 2026-08-08

### Added

- Added a single-pane mobile TUI with phone-safe navigation, automatic
  SSH/Mosh breakpoints, Herdr context detection, semantic-only remote browser
  presentation, and private Safari port-forwarding guidance.
- Added a bounded local development runtime for project detection, optional
  `glass.toml` configuration, workspace-confined files and native buffers,
  atomic saves, PTY processes, actor-attributed events, timelines, runtime
  links, and cross-surface diffs.
- Added `glass project` CLI commands and browser-free MCP tools for project
  inspection, file editing, process control, runtime links, diffs, and event
  timelines.
- Added a responsive TUI Development workspace with a native editor, live app,
  files/Git, runtime/tests/actors, attributed timeline, asynchronous LSP work,
  and the legacy non-blocking long-lived Pi subprocess worker.
- Added real rust-analyzer diagnostics, PTY health and URL detection, explicit
  source/runtime graph links, semantic breakpoints, replay, worktree
  experiments, collaboration claims, global search, and Neovim PTY/RPC probes.
- Split distribution into the `glass-browser` crate and `glass-browser`
  executable plus the exact-version `glass-dev` package that owns `glass`.
- Added executable Chromium goldens for the Web IR corpus, an adversarial and
  metamorphic semantic suite, relationship-scoped task compilation,
  revision-bound live bindings, runtime capability declarations,
  `entityState` verification, compact Web IR projections, and value-free
  execution receipts.
- Added a shared schema-validating Local/Pi tool gateway with explicit mutation
  authority, bounded outputs, metadata-only audit events, and read-only Web IR
  inspection, diff, continuity, and task-planning tools for Pi.
- Added a remote development cockpit with bounded resident project sessions,
  persistent MCP PTYs, non-sensitive reconnect capsules, a mobile attention
  inbox, opt-in terminal alerts, revision-bound semantic tap actions, compact
  verification cards, adaptive live quality, and higher-level TypeScript and
  Python orchestration workflows.
- Added complete typed Development Runtime helpers to the repository
  TypeScript and Python clients, plus a negotiated, cursor-bounded project
  event feed that reports timeline-compaction gaps without streaming pixels
  through MCP.
- Added an explicit terminal-native live browser for remote and phone TUI
  sessions with Herdr-owned PNG streaming, direct Kitty capability probing,
  true-color ANSI half-block fallback, adaptive data/balanced/smooth profiles,
  fit controls, runtime diagnostics, and a browser-free renderer benchmark.

### Changed

- Disabled continuous visual capture in phone mode while preserving explicit
  screenshots and the structured browser observation contract.
- Kept structured browser observation, explicit screenshot escalation, browser
  policy, MCP framing, and existing v0.3.1 browser contracts unchanged.
- Require live browser revision evidence before confirming a build/live-update
  event, and keep inferred framework source maps explicitly uncertain.
- Reorganized public documentation by user role and added complete feature,
  CLI-family, MCP-tool, Rust SDK, runnable-example, package, and docs.rs entry
  references backed by generated inventory and local-link validation.
- Reduced maximum-width semantic form compilation by indexing graph scope and
  normalized field names once, removed per-binding candidate allocations, and
  retained the embedded-agent tool catalog for gateway lifetime.
- Enforced open-handle byte limits for Pi broker, project, editor, graph, and
  language-server file reads; tool JSON evidence and result sizing now stream
  without duplicate payload buffers.
- Propagated checked and disabled control state into Web IR, removed mutation
  actions from disabled/read-only entities, classified sensitive fields
  conservatively with token-aware rules, and scoped continuity by graph context.
- Bumped deterministic task compilation to compiler version 2; version-1 plans
  must be recompiled before execution. Live execution now uses scoped semantic
  bindings throughout, and nested form ancestry is preserved through labels.
- Moved Pi semantic-tool calls across the process boundary through private,
  size-bounded, one-use request files instead of process arguments.
- Kept structured browser semantics and explicit screenshots as the default;
  live pixels now degrade from Herdr to Kitty to ANSI to semantics, select ANSI
  automatically under Mosh, and retain Safari port forwarding as the stable
  full-fidelity iPhone path.

## [0.3.1] - 2026-08-07

### Added

- Added profile-, workspace-, and origin-scoped semantic memory with exact and
  graph retrieval, optional injected embeddings, explicit lifecycle states,
  provenance, inspection, export, pruning, and deletion. Memory remains
  advisory and must match fresh Web IR evidence before influencing compilation.
- Added a bounded multi-surface model for document, accessibility, frame,
  shadow, SVG, graphics, media, terminal, remote-application, browser-native,
  extension, and opaque surfaces with explicit coverage and action evidence.
- Added a transport-neutral browser capability boundary, deterministic backend
  selection, the production CDP adapter, a bounded experimental WebDriver BiDi
  backend, and a browser-free semantic proof backend for conformance tests.
- Added persistent workspace identity, resource references, actor roles,
  revision-guarded mutation leases, observer attachments, replay inspection,
  and semantic revision diffs across CLI, MCP, daemon, TUI, and Rust contracts.
- Added browser-presentation and terminal-graphics contracts with bounded
  latest-frame delivery, Kitty rendering, semantic fallback, viewport-safe
  input mapping, performance metrics, and takeover-aware TUI workspace modes.
- Added user-facing `workspace`, `memory`, `surfaces`, `backend`, `replay`, and
  `doctor` command families plus a useful command-free TUI entry point.

### Changed

- Routed live extraction, semantic actions, task execution, and presentation
  through revision-bound backend and surface evidence without exposing raw
  transport identifiers as public execution authority.
- Updated package metadata, installation guidance, migration documentation,
  capability matrices, and release checks for the integrated issue #31
  architecture.

### Fixed

- Hardened workspace persistence, profile ownership, frame lifecycle, surface
  provenance, backend dispatch, semantic-memory scoping, and advisory rejection
  against stale, cross-scope, malformed, or unsupported inputs.


## [0.3.0] - 2026-08-06
- Promoted bounded extraction reconciliation to stable Glass Web IR v1 with
  strict entity-detail invariants, canonical serialization, revision diffs,
  and fail-closed continuity classification.
- Added deterministic Task Protocol v1 compilation against validated Web IR,
  producing value-free guarded plans with evidence, risk, ambiguity,
  confirmation, revision, postcondition, and resource metadata.
- Routed every browser-backed task family through fresh Web IR extraction and
  compilation before dispatch, with compatible-revision handling, generated
  verification postconditions, and typed recovery.
- Standardized browser-free Web IR inspection, validation, diff, continuity,
  and task compilation across Rust, CLI, MCP, protocol, daemon, capability,
  and golden-conformance surfaces.
- Completed bounded accessibility, DOM, forms, navigation, dialogs, tables,
  collections, frame, shadow-root, and opaque-region evidence collection with
  explicit missing-source, truncation, coverage, and deadline semantics.

## [0.2.9] - 2026-08-06
- Generalized the browser-backed `executeTask` MCP contract across all
  validated Task Protocol families and documented family-specific revision
  guards.
- Hardened bounded pagination collection to await semantic transitions and
  fail closed when a successful click leaves a usable next control unchanged.
- Made structured-extraction `serializedBytes` account for the complete
  bounded response and enforce `maxBytes` against that payload.

## [0.2.8] - 2026-08-01
- Added explicit typed structured-extraction kinds, field-level semantic
  provenance, entity references, and observed output-limit metadata.
- Added bounded `recordItems` for semantic table and repeated-collection
  extraction while preserving the compatibility records envelope.
- Added bounded semantic table and collection records from accessibility
  evidence, with compatibility fallback to interactive targets.
- Structured record changes now participate in revision-aware semantic page
  change detection for task verification and pagination.
- Added bounded `startIndex` requests and revision-bound continuation metadata
  for resumable table and repeated-item extraction.
- Continuation requests now fail closed when source revision or route metadata
  does not match the fresh semantic observation.
- Continuations now retain and validate the requested semantic region scope.
- Continuations now retain and validate a non-sensitive extraction contract
  fingerprint.
- Added fail-closed sensitive extraction gating for secret-like field names
  and paths.
- Sensitive extraction denials now use the typed policy error contract with a
  stable `read_sensitive_extraction` operation.

## [0.2.7] - 2026-08-05
- Hardened media clicks for native `<video>` / `<audio>` targets, including
  state-aware Play/Pause fallback and idempotent already-satisfied controls.
- Raised compact observation's bounded per-flight deadline to three seconds
  and made wait probes recover the active frame route after SPA navigation.
- Added bounded `smoke-sites` live-site compatibility probing with isolated
  sessions, structured observation metrics, safe target preflight, revision
  continuity, and policy-aware classifications.
- Improved `batch` input diagnostics for stdin, file paths, and rejected inline
  JSON; CI navigation now permits public HTTP(S) URLs without host pinning
  while preserving explicit host deny and allow rules.
- Added viewport-aware semantic observations with bounded document text,
  document-style page classification, and explicit truncation metadata.
- Persisted revision identity across attached CLI/MCP sessions and enriched
  wait timeouts with the last observed page route when available.
- Added a browser-backed, revision-checked Task Protocol runtime for scoped
  `form.inspect`, `form.fill`, `form.validate`, and `form.submit` operations
  with bounded timeouts, confirmation gates, and indeterminate-outcome
  recovery states.
- Exposed verified form task execution through `glass task execute` and the
  MCP `executeTask` tool, both using the same guarded runtime and fresh
  postcondition observation.
- Added bounded `region.extract` execution through the same revision-guarded
  Task Protocol, CLI, and MCP surfaces with source revision and provenance.
- Standardized Task Protocol execution recovery as typed `retry` guidance with
  explicit classifications and recommended operations across CLI, MCP, and Rust
  results.
- Added revision-guarded `navigation.follow` execution with bounded URL
  inputs, shared CLI/MCP routing, verified revision output, and fail-closed
  recovery for indeterminate navigation.
- Added revision-guarded `navigation.selectTab` execution with unique semantic
  tab resolution, fresh post-action observation, and typed indeterminate
  recovery.
- Added guarded `dialog.inspect`, `dialog.confirm`, and `dialog.cancel`
  execution with pending-dialog checks, closure verification, confirmation
  policy, and typed indeterminate recovery.
- Added bounded `pagination.next` execution with semantic control resolution,
  fresh post-action observation, and typed indeterminate recovery.
- Added typed pending-dialog details to `dialog.inspect` task results without
  changing action-result recovery semantics.
- Added one canonical Rust task dispatcher shared by CLI and MCP browser-backed
  execution paths.
- Added bounded `collection.extract` execution for uniquely scoped semantic
  collection regions with explicit `$.targets` provenance.
- Added bounded `table.extract` execution for uniquely scoped semantic table
  regions with explicit `$.targets` provenance.
- Added guarded `field.read` execution with bounded form-state output and
  existing sensitive-value redaction.
- Added password redaction coverage and a post-observation revision guard to
  `field.read`.
- Added authored-task validation requiring `inputs.field` for `field.read`.
- Added authored-task validation requiring explicit semantic region scopes for
  browser-backed task families.
- Added bounded `pagination.collect` execution with revision-aware advances,
  explicit limits, and indeterminate recovery guidance.
- Hardened extraction against revision/route drift and stopped pagination
  collection on semantic no-op controls rather than revision bookkeeping.
- Added guarded `navigation.openMenu` execution with explicit semantic menu
  inputs, revision-aware clicking, and post-action observation.
- Hardened `navigation.openMenu` to require observable expanded state after
  clicking; unverified clicks now return indeterminate recovery guidance.
- Hardened `navigation.selectTab` to require delayed-safe observable
  `aria-selected` state and typed indeterminate recovery.
- Hardened `pagination.next` to require a bounded semantic page or route
  transition after clicking, with delayed-success and no-op recovery coverage.
- Hardened `navigation.follow` to verify the final destination URL and report
  redirect or mismatch outcomes as indeterminate recovery.
- Hardened `form.submit` target resolution to reject non-submit semantic
  controls during preflight before browser mutation.
- Hardened `form.fill` to return structured indeterminate recovery results for
  operation or post-fill inspection failures instead of leaking errors.
- Bound post-action observation failures for navigation, pagination, and form
  submission to structured indeterminate recovery results.
- Required explicit bounded postconditions for `form.submit` and made
  `NavigationOccurred` compare against the source revision.

## [0.2.6] - 2026-08-01
- GitHub Release coverage checks now tolerate release API propagation before
  declaring a version tag missing.

## [0.2.5] - 2026-08-01
- Web IR diff and continuity now reject revision regressions and same-revision
  content drift while preserving deterministic self-comparisons.
- Added issue #30 revision contract coverage for stale transitions, rebinding,
  removal, and ambiguous continuity.
- Release workflow now creates source-only GitHub Releases for version tags,
  marks the newest release as `Latest`, and validates that every version tag
  has a matching published release record.

## [0.2.4] - 2026-08-01
### Added

- Browser-free MCP Web IR revision tools now map to canonical `webIr.diff` and
  `webIr.continuity` operations with typed Rust payloads and bounded results.
- MCP exposes browser-free `inspectWebIr`, `validateWebIr`, `diffWebIr`, and
  `continuityWebIr` tools for bounded draft inspection and revision analysis
  without starting Chrome.
- Browser-free MCP inspection and validation tools now map to canonical
  `webIr.inspect` and `webIr.validate` operations with typed draft payloads and
  bounded results.
- Browser-free MCP Task Protocol tools now map `compileTask` and `validateTask`
  to canonical `task.compile` and `task.validate` operations with typed task
  payloads and validation results.
- MCP Task Protocol dispatch now routes through the typed canonical request
  helpers while excluding MCP-only transport options from task payloads.
- MCP Web IR inspection, validation, diff, and continuity dispatch now routes
  through typed canonical protocol helpers while preserving bounded validation
  errors.
- Golden protocol fixtures now include typed successful Web IR and Task
  Protocol response envelopes with decoder round-trip coverage.
- Golden protocol fixtures now cover bounded typed preflight errors for Task
  Protocol and Web IR validation.
- Capability negotiation now advertises canonical `task` and `webIr` schema
  version `1` entries for browser-free protocol clients.
- Capability manifests now identify browser-free `taskProtocol` and draft
  `webIr` surfaces as `availableUncertified`.
- MCP Task tools now expose typed `taskValidation` and `taskCompilation` error
  details for invalid browser-free requests.
- Canonical protocol fixtures now cover typed `taskCompilation` preflight
  errors alongside Task validation and Web IR errors.
- CLI Task validation and compilation now route through the same typed
  canonical protocol helpers as MCP while preserving bounded output shapes.
- CLI Web IR validation, inspection, and continuity now use typed canonical
  protocol helpers; detailed local diff output remains available.
- Canonical Web IR fixtures now cover typed preflight failures for diff and
  continuity operations.
- Web IR CLI diffs now support an explicit `--summary` mode for bounded
  canonical output while preserving detailed diagnostics by default.
- Task Protocol execution plans now validate bounded limits, operation
  alignment, fill-input metadata, and confirmation safety before runtime use.
- Compiled plans reuse Task Protocol bounds for postconditions and fill-input
  counts, preventing oversized response contracts from reaching runtimes.

## [0.2.3] - 2026-08-01

### Added

- Browser-free Web IR CLI tooling now supports validation, bounded inspection,
  deterministic canonicalization, revision diffs, and entity continuity
  classification.
- Rust crate-root exports expose the experimental extraction and draft Web IR
  contracts without making native browser extraction a stable API.
- Browser-free Task Protocol validation and compilation are available through
  the CLI and MCP, including bounded explanations and typed failures.

## [0.2.2] - 2026-07-30

### Added

- Effective capability negotiation now returns agreed protocol schemas and
  explicitly requested capabilities as a separate connection contract.
- Capability requests support required and optional capabilities, experimental
  opt-in, protocol-version lists, and additive request fields.
- Capability discovery responses tolerate additive fields and unknown future
  status values without accepting them for execution.

### Changed

- CLI and MCP agent-facing responses support `minimal`, `normal`, and
  `diagnostic` projections with bounded local result artifacts and explicit
  detail availability.
- MCP failures now carry stable recovery fields for phase, mutation possibility,
  retry classification, and recommended operation across protocol errors.
- Additive fields in semantic, intent, knowledge, and snapshot responses are
  tolerated while authored requests and policy/configuration contracts remain
  strict.

### Added

- Installation diagnostics report browser version, writable runtime paths, and
  MCP initialization health with actionable finding codes.
- Bounded `inspectPage`, `findTarget`, `actAndVerify`, `extractStructured`, and
  `recoverRun` operations are available through CLI and MCP.
- Five compile-tested workflow starter templates and five Rust quick-start
  examples.
- TypeScript and Python clients expose structured Glass errors while remaining
  experimental repository clients.

## [0.2.1] - 2026-07-30

### Added

- Explicit capability status reporting distinguishes available, policy-disabled,
  uncertified, and security-gated surfaces across CLI and MCP manifests.
- Experimental extension opt-in is explicit, sandbox-required, and limited to
  the Linux ARM64 validation environment.
- Deterministic reliability, knowledge migration, native sandbox, and client
  compatibility checks for the source checkout.

### Changed

- Release validation now checks the crates.io package shape and keeps native
  platform support claims separate from the recorded Linux ARM64 validation
  environment.

### Documentation

- Correct the published 0.2.0 release state and record the initial 0.2.1
  certification baseline.

## [0.2.0] - 2026-07-28

### Added

- A versioned semantic observation contract with bounded page classification,
  landmark regions, interactive target grouping, structured levels, scoped
  region expansion, and compact accessibility projections.
- Revision-aware semantic diffs with conservative continuity hints that never
  replace guarded action references.
- Semantic observation surfaces for the Rust library, CLI, MCP, TUI,
  TypeScript client, and Python client, plus deterministic fixture canaries and
  an offline scorecard.
- Bounded semantic intent resolution with candidate evidence, confidence
  policies, stale-revision handling, guarded execution, and semantic workflow
  steps across the library, CLI, MCP, TUI, TypeScript client, and Python client.
- Bounded profile-scoped persistent knowledge records with atomic local storage,
  lifecycle states, pruning, corruption handling, privacy checks, CLI/MCP
  management, a TUI inspector, and deterministic offline fixtures.
- Fresh-only and assessed semantic knowledge observations, plus explicit
  knowledge-backed intent resolution using historical fingerprints only as
  secondary evidence.
- YAML/JSON workflow authoring with canonical compilation, source diagnostics,
  safe parameter inference, redacted preview, stable diff output, and
  migration guidance.
- Semantic recorder drafts that retain bounded resolution evidence without
  storing replay handles or literal input values.
- Versioned reliability scenarios and fixture manifests with typed fault
  controls, independent side-effect oracles, redacted replay bundles, and a
  fail-closed certification gate for Linux and macOS evidence.

### Changed

- Documentation now separates the semantic observation guide from the compact
  legacy observation and keeps deep DOM, screenshots, and form values explicit.

## [0.1.18] - 2026-07-27

### Added

- Revision guards for all supported targeted mutations across the Rust, CLI,
  MCP, TypeScript, and Python interfaces.
- Bounded verification predicates, execution identities, effect witnesses,
  explicit recovery strategies, and revision-aware batch modes.
- Deterministic fixture coverage, MCP contract resources, and TUI action
  evidence for Linux and macOS workflows.

## [0.1.17] - 2026-07-27

### Added

- Revision-safe click, type, fill, and navigation APIs with typed stale-state
  rejection.
- Shared action outcomes with status, revision transitions, and bounded URL,
  title, target, frame, and verification evidence.
- Public MCP and CLI examples for the observe → guarded action → recovery loop.

## [0.1.10] - 2026-07-27

### Fixed

- Keep the hosted macOS release smoke gate bounded when its CDP service is
  overloaded; persistent-profile coverage remains enabled on Linux and local
  macOS runs.

## [0.1.9] - 2026-07-27

### Fixed

- Allow the persistent-profile smoke workflow to complete on slow hosted
  macOS runners within the existing bounded navigation limit.

## [0.1.8] - 2026-07-27

### Fixed

- Deterministically select a page for owned sessions when Chrome reports
  restored and startup pages without usable URL metadata.

## [0.1.7] - 2026-07-27

### Fixed

- Reuse one restored non-blank page when a persistent profile also opens a
  fresh startup page.

## [0.1.6] - 2026-07-27

### Fixed

- Clear stale page routes whenever frame-tree discovery loses its CDP session.
- Include startup failures in requested MCP failure traces.

## [0.1.5] - 2026-07-26

### Fixed

- Prevent persistent Chrome profiles from restoring stale tabs into a new
  Glass-owned session.

## [0.1.4] - 2026-07-26

### Fixed

- Recover deterministically when a selected page target loses its CDP session.
- Improve hosted browser-smoke diagnostics for persistent-profile failures.

## [0.1.3] - 2026-07-26

### Fixed

- Recover frame routing cleanly when a selected target closes during teardown.
- Keep release smoke tests compatible with hosted Linux Chrome sandboxes and
  serialized target lifecycle checks.

## [0.1.2] - 2026-07-26

### Fixed

- Recover cached observation contexts after renderer execution-context loss.
- Release DOM and locator remote objects on cancellation and against their
  originating CDP session.
- Preserve typed recovery guidance when browser target or frame routing is
  unavailable.

### Changed

- Scope published release validation to Linux x86-64 and macOS x86-64/arm64.
- Publish checksums and revision-bound platform smoke evidence with releases.
- Measure click wrapper overhead using task-scoped CDP timing.

## [0.1.1] - 2026-07-26

### Changed

- Refined public installation and release documentation.

## [0.1.0] - 2026-07-26

### Added

- Initial Rust library and `glass` executable.
- Direct CDP browser lifecycle and explicit attach mode.
- CLI, terminal UI, and MCP stdio interfaces.
- Compact accessibility-first observations with opt-in DOM and screenshots.
- Persistent named profiles and disposable incognito sessions.
- Human and fast pointer interaction modes.
- Managed Chrome for Testing installer.
- Bounded, explicit page-target and frame topology across the library, CLI,
  and MCP, including popup discovery without implicit selection and
  cross-origin frame execution-context routing.
