# Glass Core Web Profile

Profile: `GCWP-0.1`

Status: implementation baseline for issue #40. This profile is the M0
contract; it is not a conformance result or a production certification record
for the current native backend.

Authority: [issue #40](https://github.com/wanazhar/glass/issues/40), with the
implementation and ownership contract in
[`docs/architecture/native-engine.md`](../architecture/native-engine.md).

[wpt-about-blank]: https://github.com/web-platform-tests/wpt/blob/master/content-security-policy/child-src/child-src-about-blank-allowed-by-default.sub.html

## Purpose

`GCWP-0.1` defines the smallest profile that can honestly replace Chromium/CDP
for ordinary Glass browser work. “Complete” means complete for this versioned
profile, not complete for every obsolete plugin, proprietary vendor service,
unstable draft API, or browser-specific extension.

The profile is deliberately external-web capable. A native implementation that
only loads `about:blank`, `data:` URLs, or registered fixtures does not satisfy
this contract.

## Non-negotiable contract

When the native backend is selected, it must:

1. navigate ordinary external HTTP(S) pages without launching Chromium,
   connecting to CDP, using a remote browser, or silently switching backend;
2. expose the declared web-platform behavior through one Glass-owned lifecycle,
   origin, document, script, style, layout, render, input, storage, and
   accessibility model;
3. implement every normal Glass operation mapped to this profile, including
   CLI, `BrowserSession`, MCP, and TUI paths;
   the public Rust `glass_browser::BrowserSession` constructor must create the
   native backend directly; the Chrome/CDP migration API is explicitly named
   `CdpBrowserSession` and cannot be selected by fallback or backend probing;
   the native Rust session exposes the versioned semantic surface through
   `observe()`, `semantic_observe(level)`, and revision-checked region
   expansion, rather than requiring callers to use a native-internal method
   name. It also exposes page and frame topology through `list_targets()`,
   `create_target(url)`, `select_target(id)`, `close_target(id)`,
   `list_frames()`, and `select_frame(id)`. These methods use the native
   registry directly and do not trigger backend probing or fallback. The
   parent visible-text projection excludes HTML `iframe`/`frame` fallback
   content when representing the parent browsing context. The canonical
   session also exposes native history traversal (`go_back()` and
   `go_forward()` with revision-checked counterparts), `reload_with_revision()`,
   owner recovery (`recover()` and `recover_with_revision()`), and guarded
   `stop_loading_with_revision()`. Stop-loading requests cancellation of
   process-backed HTTP(S) navigation without committing the pending document;
   callers continue polling the navigation future until its content worker is
   reaped. The committed document, history, and revision remain unchanged, but
   transient worker-only state is discarded. If navigation already claimed
   its commit phase, stop returns a typed lifecycle error. Idle calls validate
   the revision and preserve it. Non-native sessions receive typed
   unsupported-operation errors without switching transports. The native
   persistent owner keeps one browser operation as the state writer while
   polling that future alongside its local socket. During an active operation,
   it services status and revision-checked `stopLoading` only when a
   process-backed HTTP(S) navigation is actually active; other operations are
   explicitly rejected as busy, and stop during non-navigation work fails
   promptly rather than waiting on the owner. The original command continues
   polling until cancellation settles and its content worker is reaped. Other
   navigation sources remain open profile work;
4. return typed, versioned unsupported errors only for capabilities explicitly
   outside this profile; and
5. run untrusted content behind the production process/sandbox boundary before
   promotion. The current in-process engine is a development implementation,
   not a security boundary.

CDP remains an explicitly selectable migration backend until native promotion.
It is never an implicit fallback for a native request.

## Capability matrix

| ID | Required ownership | Included behavior | Promotion evidence |
| --- | --- | --- | --- |
| `runtime` | browser and content runtime | process lifecycle, IPC, cancellation, event loop, task/microtask ordering, worker lifecycle, quotas, crash recovery, deterministic traces | lifecycle, cancellation, hostile-content, timeout, and restart tests on every supported OS |
| `network-origin` | network and security layer | URL/encoding, DNS, HTTP(S), TLS policy, redirects, MIME/charset, cache, cookies, origins/sites, CORS, CSP, Subresource Integrity for scripts/stylesheets/modules, mixed content, referrer, service workers, WebSocket/EventSource where selected, permissions | mandatory security/URL tests, selected Fetch WPT, differential request traces, no cross-origin leaks |
| `html-dom` | document platform | standards HTML tokenization/tree construction and error recovery, including SVG/MathML attribute-name adjustment and XLink/XML/XMLNS attribute namespace identity; document lifecycle, DOM mutation/selection/ranges, events, forms, focus, shadow DOM, custom elements, frames, and document policies | HTML parser/DOM/event WPT, malformed-document corpus, frame/AX fixtures |
| `javascript-webidl` | script and binding layer | ECMAScript realms, Web IDL bindings, promises, timers, Document-scoped (see the [HTML Standard's import-map algorithm](https://html.spec.whatwg.org/multipage/webappapis.html#import-maps)) parser- and dynamically registered import maps, module resolution/fetch/integrity and resolved-module-set locking; worker module graphs use worker URL/referrer resolution without Document import maps; request URLs including query/fragment plus module type identify distinct page and worker module records, while final response URLs provide descendant bases and fragments are omitted only from I/O; literal and runtime-valued dynamic imports are fetched only when invoked through the owning asynchronous module queue, with dynamic `type: "json"` options and no speculative target requests; rooted-file external module `src` URLs resolve relative to the document before configured-root validation; structured clone, workers, fetch/XHR, required DOM APIs, exception propagation, microtask ordering | script/evaluate parity, async-ordering, page/worker module identity and base-URL, worker, and binding tests |
| `css-layout` | style and geometry layer | tokenizer/parser, cascade, selectors, inheritance, custom properties, media/container queries, block/inline/flex/grid/table/positioned layout, overflow/scrolling, writing modes/bidi, animation/transition, and selected fragmentation | selected CSS/layout WPT, geometry differential corpus, scroll/hit-test invariants |
| `rendering` | paint and compositor | fonts/shaping/rasterization, images/SVG/canvas, media resource lifecycle, paint, clipping, transforms, filters, layers, compositing, hit testing, software/headless/GPU surfaces, screenshots, and print where selected | deterministic visual/print corpus, pixel/geometry diffs, capture repeatability |
| `contexts-input` | browser primitives | tabs/windows, browsing contexts, frames/popups/opener relationships, history/session state, keyboard/pointer/touch/IME, selection, drag/drop, clipboard, file chooser, upload/download, dialogs, prompts, permissions | native-only end-to-end Glass workflows and recovery tests |
| `storage` | durable web state | profile isolation, cookies, cache, session/local storage, IndexedDB-class storage selected by the profile, service-worker state, downloads, and deletion/eviction policy | restart/persistence/isolation/cleanup tests with no cross-profile leakage |
| `accessibility` | semantic and assistive surface | roles, states, properties, name/description computation, focus, actions, and incremental updates for the declared DOM/layout surface | accessibility-tree differential fixtures and action/focus tests |
| `glass-integration` | public Glass contract | stable backend capability profile, navigation, targets, DOM/AX/evidence, actions, key input, script/evaluate, waits/events, screenshots, contexts, storage, downloads/uploads, prompts, CLI, MCP, and TUI parity | all normal operations pass in native-only mode with no hidden CDP process/socket |

### Parent-owned cookie authority

The native browser backend in the parent process is the sole authority for
each context's complete cookie jar. It owns cookie matching for every request,
acceptance or rejection of every `Set-Cookie`, expiry/deletion, profile
persistence, and shared-profile journal publication. A content process or
worker realm is never a cookie store or durable writer.

Within one browser context, the parent owns one in-memory cookie jar shared
explicitly with its frame and target engines and its browser-owned
SharedWorker coordinator. This lets cross-origin frames and browser-owned
SharedWorker script loads use the context's parent-selected cookies, and makes
their accepted response cookies visible to later requests in the context.
Ordinary resource-loader clones remain isolated snapshots; sharing is an
explicit browser-context ownership decision. A staged cookie transaction
commits only its cookie changes into the shared jar, so it cannot replace
unrelated changes made by a sibling engine while the transaction awaited IPC.
The browser-owned SharedWorker registry may use its parent loader for worker
entry scripts, their classic/module import graph, and runtime Fetch requests.
Those direct Fetch responses are bounded and buffered within the browser
coordinator; content-process registries remain broker-only and retain their
parent-mediated response path. SharedWorker EventSource open, response
streaming, reconnect, and close must also be driven by the parent coordinator:
the parent selects request cookies, applies each response's `Set-Cookie`, and
keeps the bounded event stream attached to the owning worker. The worker never
opens a child-side network connection or stores authoritative cookies.
Browser-owned SharedWorker WebSocket handshakes, frame sends/receives, close,
and owner cancellation must likewise remain in the parent coordinator. The
parent selects handshake cookies and processes `Set-Cookie` from a successful
handshake response. The worker receives only bounded opaque connection IDs,
frame data, and lifecycle events; failure events do not carry response headers
or cookie values. Raw cookie headers and the authoritative jar never cross
into the worker realm. The browser-owned coordinator's non-101 HTTP error path
now applies eligible response cookies through the shared parent loader before
dispatching bounded error and abnormal-close events. The error event carries
only HTTP status text; response headers and cookies remain in the parent. The
process-backed [Slice 870 regression](../../internal-docs/docs/plan/tasks/native-engine-browser-870.md)
verifies a denied-handshake cookie on a later authorized page Fetch, HttpOnly
filtering, and no open/retry/redirect. This is a separate owner path from the
process-backed page IPC case in Slice 869. The process-backed page IPC handler
also serves DedicatedWorker WebSockets; existing Worker coverage exercises
successful socket events. The process-backed [Slice 871 regression](../../internal-docs/docs/plan/tasks/native-engine-browser-871.md)
now verifies a page's rejected-handshake cookie is selected by a subsequent
DedicatedWorker WebSocket, that the Worker response cookie is committed in the
parent before its error event, and that a later authorized page Fetch reuses
both. All three cookies remain HttpOnly in the parent and absent from
`document.cookie`. Cookie matching, response processing, and persistence stay
parent-owned.

The parent must not send a cookie profile, an HttpOnly value, or raw
`Cookie`/`Set-Cookie` headers to a content process. It gives a document only a
URL-scoped `document.cookie` projection containing cookies visible to script;
the child returns a bounded, owner-tagged setter line to the parent, which
validates and applies it before refreshing that projection. Child-initiated
network requests use a bounded parent request broker so the authoritative jar
applies the request's credentials mode and each redirect hop. If the parent
broker is unavailable, the request fails explicitly; the child must not retry
directly with a local jar. Cookie profiles and cookie-bearing storage files
remain parent-only.
Within the sandboxed content process, this rule is selected by the resolved
HTTP(S) request target, not by the owner URL's scheme. Local-owner documents
execute in the browser engine itself and use its parent loader directly; local
file, Blob, fixture, and other non-network resources remain on their local
resource paths.
The sandboxed content-process loader has cookie authority disabled: it cannot
read or create cookies, accept cookie profiles or change batches, or publish a
nonempty cookie journal. The parent rejects a nonempty journal as a protocol
violation. The content loader also rejects direct HTTP(S) transport unless the
request has gone through the parent broker. This closes the child-cookie-store
and cookie-less-child-request paths, but does not complete request coverage:
any request class not yet wired to the broker fails closed and remains
unavailable until parent request-cookie matching and response `Set-Cookie`
processing are connected.
User action mutations also carry the parent loader into the content-process
turn, so newly created HTTP(S) stylesheets and their CSS imports/fonts, images,
and media use the same owner-checked broker and response-cookie authority.
Slice 846 extends that path to a due page `setTimeout` while a process-backed
HTTP(S) document is idle. The regression waits until after navigation returns,
then verifies the timer-created stylesheet and its CSS import without another
BrowserSession operation in between. The parent sends the initial HttpOnly
cookie on both requests, accepts the stylesheet response cookie before the
import, retains the response cookies, and keeps `document.cookie` empty. This
proves the tested timer/resource path only; it does not certify general event
loop or rendering behavior. Slice 847 completes the tested resource-event
handoff: after stylesheet imports settle, a successful link receives one
`load`, while a CSP-blocked link receives one `error` and no `load`. Handler
Fetches stay in the exact content-process script turn and use the parent's
normal request broker. The regression verifies ordered parent acceptance and
reuse of HttpOnly cookies from the page, stylesheet, import, and callback
Fetches while `document.cookie` remains empty. The parent remains the sole
cookie matcher, `Set-Cookie` acceptor, and jar owner; raw cookie headers and
HttpOnly values do not cross IPC. This is targeted process-backed evidence,
not general event-loop, WPT, or cross-platform certification. See the
[Slice 846 task](../../internal-docs/docs/plan/tasks/native-engine-browser-846.md) and
[Slice 847 task](../../internal-docs/docs/plan/tasks/native-engine-browser-847.md).
Slice 848 implements the same effect handoff for image and media `load`/`error`
events. Script-created resource nodes rebind listener and event-handler keys
when assigned native IDs, and their event-owner identity follows that ID.
Mutation IPC carries the exact committed owner; callback Fetches continue
through the owner-checked parent broker, which alone selects request cookies,
accepts response cookies, and persists the jar. Failed unchanged sources are
not retried during later settlement turns. The process-backed regression covers
successful image/media events, one CSP-denied image error, ordered callback
Fetches, HttpOnly cookie reuse, and the URL-scoped `document.cookie`
projection. See the [Slice 848 task](../../internal-docs/docs/plan/tasks/native-engine-browser-848.md).
Initial document-load DedicatedWorker creation and startup Fetch use the same
parent authority. Their Fetch IPC carries a captured-load marker that the
parent accepts only for the exact in-flight context, frame, generation, and
document URL; it does not authorize later requests or bypass owner validation.
A process-backed module DedicatedWorker graph regression now also verifies
parent-selected HttpOnly cookies on the entry and static dependency, ordered
response-cookie acceptance before the startup and later Worker Fetches, and an
empty `document.cookie` projection. A later Worker message also performs a
runtime import and nested import, with parent-owned cookies available on the
next request. This is targeted graph coverage only; the
broader parent-only contract remains in progress.
Slice 849 extends the exact-owner timer path to a DedicatedWorker Fetch whose
request body is a `ReadableStream`. The content process exchanges bounded,
demand-driven upload chunks, collects the request body within its existing
limits, and dispatches it through the parent broker. Only the parent selects
request cookies, accepts response `Set-Cookie`, and persists the jar; the
Worker receives no cookie jar or HttpOnly values. The loopback regression
checks a page cookie write, HttpOnly cookies from Worker scripts, parent cookie
rotation before the upload, the upload response cookie on a later Fetch, and
the visible-only `document.cookie` projection. HTTP starts after the source
closes, so this path does not provide socket-level upload streaming or network
backpressure. See the [Slice 849 task](../../internal-docs/docs/plan/tasks/native-engine-browser-849.md).
Slice 850 adds process-backed coverage for an autonomous ServiceWorker timer
Fetch with a `ReadableStream` body. The visible page-cookie write is journaled
before ServiceWorker registration and remains owner-tagged; the parent applies
it before selecting cookies for the timer's first request. The loopback case
checks the first Fetch, buffered POST method/content type/body, HttpOnly
response-cookie rotation, and a later Worker Fetch, while `document.cookie`
contains only the URL-scoped script-visible projection. The parent continues
to own request matching, `Set-Cookie` acceptance, and jar persistence. Upload
data is collected before HTTP dispatch, so socket-level upload streaming and
network backpressure are not claimed. This is targeted local evidence, not
closure of the wider network-authority audit, WPT, cross-platform, or remote-CI
coverage. See the [Slice 850 task](../../internal-docs/docs/plan/tasks/native-engine-browser-850.md).
The process-backed
`native_content_process_shared_worker_fetch_uses_parent_cookie_authority`
regression also verifies the module SharedWorker entry and static dependency
cookie sequence before connect-time Fetch. A later MessagePort handler's
runtime import and nested import likewise preserve parent response-cookie
ordering before Fetch; HttpOnly values stay in the parent.
The process-backed
`native_content_process_parser_module_graph_uses_parent_cookie_authority`
regression also verifies the initial parser-discovered module entry and a
module root inserted by inline script, each with a static dependency. Parent-
selected HttpOnly cookies reach the module Fetch and a later page Fetch;
`document.cookie` remains empty.
The process-backed
`native_content_process_form_post_uses_parent_cookie_authority` regression
also verifies parent selection of the HttpOnly cookie on a form POST,
parent acceptance of the POST response cookie, and both cookies on the next
page Fetch. The form body and URL-encoded content type are preserved, while
`document.cookie` remains empty. This is targeted form-navigation evidence;
uncovered HTTP(S) request classes still fail closed.

This contract preserves script-visible cookie behavior without exposing
HttpOnly state to the child. A Slice 843 checkpoint now stores durable cookies
in a parent-managed `<profile>.cookies` sidecar, migrates legacy combined
profiles before content-worker startup, and keeps child Web Storage snapshots
cookie-empty; the child loader does not hydrate from the sidecar. The content
protocol now sends only an owner-checked, URL-scoped visible projection and no
longer has full-cookie set/apply/clear commands. Script setter writes return to
the parent without mutating the child loader, and cookie import/update/clear
operations refresh the projection rather than mirroring a cookie profile.
The content-worker protocol is now version 33. Page and dedicated Worker
EventSource open, response streaming, reconnect, and close use the parent
broker. WebSocket handshakes, frame sends/receives, and close also use it: the
parent owns each live socket, keeps handshake cookies and `Set-Cookie` inside
the parent jar, and sends only bounded frames and opaque stream IDs to the
child. Synchronous page and Worker XHR now use a blocking parent IPC round trip;
the parent applies pending script-visible cookie writes before selecting
request cookies, accepts response `Set-Cookie`, and returns only the
URL-scoped script-visible cookie projection. Worker requests retain the worker
script URL as their network initiator, while the captured page owner scopes IPC
streams and cookie-write journals. No child-loader fallback is permitted for
these transports.
For process-backed page and DedicatedWorker WebSockets, the parent also
processes eligible `Set-Cookie` headers from an HTTP handshake response before
reporting a non-101 failure. Only bounded failure/lifecycle data crosses IPC;
timeouts and transport failures without an HTTP response do not create cookie
updates. The process-backed page regression in the [Slice 869 task](../../internal-docs/docs/plan/tasks/native-engine-browser-869.md)
verifies later authorized reuse and HttpOnly filtering. The browser-owned
SharedWorker coordinator has a separate rejected-handshake path, now covered
by the process-backed [Slice 870 task](../../internal-docs/docs/plan/tasks/native-engine-browser-870.md).
ServiceWorker FetchEvent continuations resumed after `clients.openWindow()`
also use the parent's Fetch broker. The parent attaches its captured document
owner to the resolution IPC; the child verifies context, frame, generation,
and URL against its committed document before continuing. The process-backed
`native_runtime_service_worker_fetch_open_window_resumes_navigation` regression
verifies initial HttpOnly request cookies, parent acceptance of the resumed
Fetch's HttpOnly response cookie, reuse on a later page request, and exclusion
from `document.cookie`; it passed (1 passed; 904 filtered; 33.95 seconds).
At this checkpoint, other child-direct internal requests remained in Slice
843's audit; the latest fail-closed audit is recorded below.
The native host `fetch_async` IPC now also carries the parent's exact active
document owner. Content-process ServiceWorker interception and any nested
Fetches retain the parent broker instead of selecting cookies from a child
loader. The process-backed
`native_host_fetch_service_worker_nested_cookie_uses_parent_authority` test
passed (1 passed; 905 filtered; 19.72 seconds), verifying the nested request's
initial HttpOnly cookies, acceptance of its HttpOnly response cookie into the
parent jar, reuse on the next host request, and visible-cookie filtering. This
advances the content-worker protocol to version 33; other child-direct internal
requests remain in Slice 843's audit.
The process-backed
`native_content_process_initial_worker_startup_fetch_uses_parent_cookie_authority`
regression verifies parent-selected HttpOnly cookies on the worker entry and
startup Fetch, parent response-cookie rotation on a later Worker message turn,
and the visible-only page projection.
At the earlier checkpoint, child-direct internal network paths could populate
transient child cookie state and emit bounded cookie-change journals;
autonomous content-process worker timers were subsequently moved off those
paths. The latest hardening disables child cookie state, rejects any nonempty
journal, and blocks direct HTTP(S) at the content-loader transport boundary.
Network paths not yet covered by the parent broker therefore fail closed and
remain unavailable rather than silently running without parent cookie
semantics. Page and dedicated Worker EventSource
responses use bounded chunks addressed by opaque stream IDs, and WebSocket frames use
bounded message records addressed by opaque stream IDs; cookie headers and the
full profile never cross IPC. Other request classes still need parent-broker
coverage and fail closed at the child transport boundary until then. Slice 842
removed the child cookie-profile field from browser-coordinated SharedWorker
creation. Slice 843 now binds the browser-owned coordinator loader directly to
the same context jar used by frames and targets, removing creation-time cookie
profile snapshots and coordinator override replay. Its explicit parent-loader
authority covers SharedWorker script entries, their import graph, and runtime
Fetch; the process-backed cookie-fanout regression verifies HttpOnly response
cookie acceptance and propagation while keeping the value out of script. Slice
843 continues to track the remaining
unbrokered network paths; the profile is not parent-only until that work also
passes. A
process-backed checkpoint now brokers standard buffered Fetches emitted during
dedicated-worker initialization and while handling an explicit page
`Worker.postMessage`. The parent validates the captured page owner separately
from the worker request URL, applies same-turn page cookie writes, selects
request cookies, and accepts response-cookie changes. The worker's current
  response-stream interface is preserved over a buffered parent response.
  Locally hosted SharedWorker creation/connect evaluations receive the broker;
  the process-backed `native_content_process_shared_worker_fetch_uses_parent_cookie_authority`
  regression now verifies startup and explicit MessagePort Fetch cookie flow.
  HTTP(S) worker entry scripts, classic `importScripts()` dependencies, and
  static/dynamic module
  dependencies now use the parent's specialized loader. HTTP(S) dynamic page
  classic/module script elements and their static module dependencies discovered
  during explicit parent-brokered page turns use that authority too; runtime
  `import()` requests follow the same broker path. Process-backed coverage
  verifies worker entry plus classic `importScripts()`, and a dynamically
  attached page module plus its static dependency, including HttpOnly
  response-cookie propagation. Its expanded
  `native_content_process_dynamic_page_module_uses_parent_cookie_authority`
  regression also covers runtime `import()`, its dependency, an HttpOnly
  response update, and a later page Fetch. Parser-discovered HTTP(S) page
  scripts now use the parent broker during initial loading; a process-backed
  classic-script regression verifies request cookies, response-cookie
  acceptance, and HttpOnly invisibility. HTTP(S) classic/module scripts inserted by inline
  scripts during initial loading now use that same parent broker; the
  navigation regression verifies a classic insertion's HttpOnly request
  cookie, response-cookie update, and visible-only projection. Initial HTTP(S)
  stylesheets and their static CSS
  imports now use the same parent authority; the expanded process-backed
  regression verifies ordered cookie updates, HttpOnly retention, and the
  URL-scoped script-visible projection across navigation, stylesheet, CSS
  import, classic parser script, and initial image requests. The same
  regression (1 test; 24.90 seconds) verifies parent meta-CSP handoff by
  confirming `img-src 'self'` blocks a cross-origin image before the server
  sees a request. At that protocol-22 checkpoint, the initial module graph
  still lacked a dedicated cookie regression. A follow-up run of
  that process test (1 test; 25.76 seconds) verifies parent-brokered HTTP(S)
  media elements: a media response's visible and HttpOnly cookies stay in the
  parent and are sent on the later parser-script request, while script sees
  only the visible cookie. Protocol version 24 routes initial and dynamically
  recascaded CSS `@font-face` loads and explicit page
  `FontFace` destination requests through the parent font loader. Its process
  regression passed (1 test; 32.16 seconds), verifying ordered cookies on the
  CSS-font-to-image path, script-visible
  HttpOnly filtering for `FontFace.load()`, and parent-retained cookies on a
  later Fetch. Font requests outside an active parent-brokered turn,
  dynamically attached stylesheet network loads during explicit
  parent-brokered page-script turns now reuse the parent stylesheet loader. The
  referrer-policy process regression passed (1 test; 29.43 seconds), retaining
  cascade/referrer behavior while checking an HttpOnly page cookie on the
  dynamic root, an HttpOnly response cookie on its CSS import and later Fetch,
  and script-visible filtering. Protocol version 26 routes waiting-worker
  navigation activation, top-level navigation preload, and navigation
  FetchEvent requests through the captured-load parent broker after exact owner
  validation. It also correlates preload cancellation with its captured
  operation and drains a response that wins a cancellation race. The
  process-backed
  `native_content_process_waiting_service_worker_navigation_uses_parent_cookie_authority`
  regression passed (1 test; 28.78 seconds), verifying ordered HttpOnly cookie
  updates through activation, preload, navigation Fetch, and the next page
  request while `document.cookie` remains filtered. Dynamic stylesheet
  requests outside an active
  parent-brokered turn, independently delivered SharedWorker events, worker
  module destinations, and Service Worker timer/lifetime requests were still
  outside that earlier checkpoint. HTTP(S) Service Worker registration/update
  entry scripts, classic `importScripts()` dependencies, and static module
  dependencies now use the parent worker-script broker during parser-time
  registration and explicit page-script turns. The process-backed
  `native_content_process_service_worker_module_registration_uses_parent_cookie_authority`
  regression passed (1 test; 24.85 seconds), verifying the page-to-entry-to-
  module HttpOnly cookie chain on registration and update while the page's
  `document.cookie` remains empty. The existing live-document referrer-policy
  regression passed (1 test; 26.09 seconds) after successful history sync now
  advances the parent's active owner URL. Service Worker restoration,
  including entry and static module loads, now uses the parent broker during
  matching-document initialization. The process-backed restart regression
  passed (1 test; 33.09 seconds): restored-entry and dependency cookies were
  parent-selected for the following navigation while `document.cookie` stayed
  empty. In browser-coordinated mode, process-backed Service Worker timer
  callbacks now run on the exact page owner's script turn with its parent Fetch
  broker. The
  `browser_owned_service_worker_timer_fetch_uses_parent_cookie_authority`
  regression passed (1 test; 22.89 seconds), verifying HttpOnly cookie
  selection, response-cookie rotation, and script-visible filtering across
  two timer Fetches. Non-awaited ordinary Fetches created by a controlled
  FetchEvent in browser-coordinated mode now queue for parent brokering on the
  next exact page-owner turn without delaying the independent `respondWith()`
  result. The process-backed
  `browser_owned_service_worker_lifetime_fetch_uses_parent_cookie_authority`
  regression passed (1 test; 28.49 seconds), verifying HttpOnly cookie
  selection and rotation through the parent and the following page Fetch.
  Streamed Fetch uploads created by a controlled Service Worker during a
  parent-brokered FetchEvent now collect within the existing body/chunk limits
  and use that same parent broker. The process-backed
  `native_content_process_service_worker_stream_upload_uses_parent_cookie_authority`
  regression verifies an HttpOnly seed and same-turn page cookie on the
  upload, parent acceptance of an HttpOnly rotation, and the next request's
  rotated cookie while `document.cookie` remains filtered. Upload bytes are
  buffered before network dispatch, so this path does not retain socket-level
  upload backpressure. Parent-brokered registration/update now also retains
  the broker through worker source evaluation and install/activate event
  settlement. The process-backed
  `native_content_process_service_worker_lifecycle_fetches_use_parent_cookie_authority`
  regression verifies the page cookie on script and lifecycle requests, an
  install response's HttpOnly cookie on activate, and the accepted lifecycle
  cookies on a later page request while hidden from `document.cookie`.
  Captured-load Fetches remain bound to the exact active or in-flight document
  owner. Navigation-time activation of a waiting worker, top-level navigation
  preload, and its FetchEvent use that parent broker as well. The process-backed
`native_content_process_waiting_service_worker_navigation_uses_parent_cookie_authority`
regression verifies the cookie sequence through activation, preload, the
navigation event, and a later page Fetch while `document.cookie` remains
filtered. At this earlier checkpoint, background work outside intercepted
FetchEvents and other internal network requests remained direct child paths;
the latest transport guard rejects their direct HTTP(S) attempts until they
are parent-brokered.
The separate process-backed
`native_service_worker_fetch_event_navigation_request_uses_parent_cookie_authority`
regression verifies a controlled navigation handler's `fetch(event.request)`
uses that same parent authority: parent-selected HttpOnly request cookies,
parent acceptance and reuse of an HttpOnly response-cookie rotation, an empty
`document.cookie` projection, and both cookies visible through the parent
`cookies_async()` API (1 passed; 906 filtered; 25.04 seconds).
  At the earlier timer checkpoint, browser-coordinated DedicatedWorker and
  ServiceWorker callbacks used the parent broker while standalone content
  processes still ran due timers against their local loader. Slice 843 now
  defers every autonomous content-process timer in either mode to the exact
  context/frame owner turn; DedicatedWorker and ServiceWorker timer Fetches
  use the parent broker, and Worker Fetch-stream callbacks are pumped in that
  same broker scope. Both standalone process-backed timer regressions passed
  together (2 passed; 1,689 filtered; 39.15 seconds), verifying
  parent-selected HttpOnly request cookies, response-cookie rotation, and the
  script-visible projection. Non-awaited standard FetchEvent Fetches also
  queue to the parent on the next owner turn. Service Worker-originated stream
  uploads during a brokered FetchEvent now use the parent broker after bounded
  collection. Background work outside intercepted FetchEvents and other
  out-of-band work remain outside this subset. Parent brokering of
  registration/update and restoration script loads remains a distinct path.
  Explicit-turn page-originated stream
uploads to a controlled Service Worker are separately verified: its handler
still gets first opportunity to respond, while a declined network fallback
uses the parent broker. Service Worker-originated stream uploads are now
separately covered for brokered FetchEvent turns, with bounded buffering
before dispatch.
See the [Slice 842 task](../../internal-docs/docs/plan/tasks/native-engine-browser-842.md) and [Slice 843
task](../../internal-docs/docs/plan/tasks/native-engine-browser-843.md).

Slice 843 makes covered HTTP(S) targets initiated by the
sandboxed content process use the owner-bound parent broker regardless of the
owner URL's scheme. A missing broker fails closed instead of retrying through
the content loader. Local-owner documents execute in the browser engine and
use its parent loader directly; local and non-network resource targets
keep their local loader behavior. Validation passed with the scoped native-
engine check and explicit content worker build, plus process-backed parent-
cookie tests for initial HTTP resources, mutation-created stylesheets/imports,
ServiceWorker lifecycle Fetches, Worker message Fetch, and host nested
ServiceWorker Fetch. A unit regression covers target-based routing across
network and local base URLs. The content-process loader now has cookie
authority disabled, rejects nonempty journals, and fails closed on direct
HTTP(S) transport. Remaining request classes still need broker wiring for
parent request-cookie matching and response-cookie acceptance, so behavioral
parity is incomplete.

The process-backed `native_service_worker_wait_until_fetch_does_not_delay_response`
regression now holds a Service Worker lifetime Fetch response for six seconds:
the independent `respondWith()` navigation commits first, then the parent
accepts the response's HttpOnly cookie and reuses it on a later request. The
backend operation gate prevents that queued owner turn from overtaking the
request that produced it, and the owner turn uses the same 30-second bound as
parent network Fetches; ordinary page scripts retain their five-second bound.
Later backend requests still serialize behind an owner turn once it has
started, so this is not a claim of parallel page and Service Worker execution.
See the [Slice 845 task](../../internal-docs/docs/plan/tasks/native-engine-browser-845.md).

### Parent-owned image preloads

For process-backed HTTP(S) documents, the content process recognizes an HTML
`<link>` when its `rel` token list contains `preload`, `as` is `image`, and
`href` is nonempty. Initial links are fetched before ordinary page images;
script-inserted links and `href` changes are discovered in the owning content
turn. A completed bounded image response is retained only in that document's
preload cache and can satisfy an image request whose resolved URL matches.
The document cache is bounded to 2 MiB decoded pixels and the existing
64-resource image limit. Unsupported preload metadata (`media`, `type`,
`crossorigin`, `integrity`, `imagesrcset`, or `imagesizes`) leaves the preload
inactive rather than silently applying a different request contract.

Every HTTP(S) preload is sent through the owner-checked parent image broker.
The parent applies image CSP, request cookies, redirects, `Set-Cookie`, and
response policy; its response returns only the image representation, bounded
status, and the current URL-scoped script-visible cookie projection. The child
never receives the cookie jar, HttpOnly values, or cookie headers. A matching
later `<img>` consumes the decoded image from its document cache, including
when the HTTP response is not reusable in the ordinary HTTP cache. Failed or
blocked preloads produce the existing bounded link `error` event; successful
preloads produce `load`.

This is not the full HTML preload contract. `imagesrcset`/`imagesizes`, media
and type selection, CORS/credential-mode matching, integrity metadata,
script/style/font/module preloads, `modulepreload`, and fetch-priority
scheduling remain open. A preload that exceeds the document's decoded-image
budget still makes its parent request, but is not retained for a later image;
that image follows the ordinary parent-broker path. See the
[Slice 873 task](../../internal-docs/docs/plan/tasks/native-engine-browser-873.md). The process-backed HTTP
regression, 11 focused preload unit tests, exact capability-profile test,
scoped package check, and documentation gates passed locally; this does not
establish WPT conformance or remote CI status. See the [direct self-review](../../internal-docs/docs/plan/reviews/native-engine-browser-873-01.md).

### Parent-owned video posters

Required GCWP behavior, not current runtime support; Slice 874 is in progress.

For process-backed HTTP(S) documents, each HTML `<video>` evaluates its
`poster` URL when created and whenever the attribute is set, changed, or
removed. An absent or empty value clears the poster without a request; a
nonempty value is resolved against the owner Document's effective base URL,
including the first attached HTML `<base href>`, and fetched. The reflected
`HTMLVideoElement.poster` value uses that same effective base URL; changing the
base URL invalidates poster load state and resolves the current attribute again.
For network URLs, the browser parent performs the request through its image
broker under image CSP policy and parent-owned cookie authority. The request
has destination `image` and initiator type `video`, uses credentials mode
`include` with URL credentials, and has the owner Document as its client; only
that Document's effective referrer policy applies, not a `referrerpolicy`
attribute on `<video>`. Eligible `Set-Cookie` values are applied by the parent
as each HTTP response arrives, including redirects and responses whose status,
body, MIME type, or image decode later fails. URL userinfo is removed before
network I/O; credentials may authorize the URL's initial origin, but
`Authorization` remains stripped after a redirect chain crosses origins, per
the [Fetch HTTP-redirect
algorithm](https://fetch.spec.whatwg.org/#http-redirect-fetch).
Only bounded decoded image data and the URL-scoped script-visible cookie
projection may enter the content process.
A poster response must never fail Document navigation or expose a cookie
header, jar, or HttpOnly value.

The poster paints within the video's replaced-element box while no decoded
video frame is available, preserving the image aspect ratio and centering it.
Changing/removing `poster` replaces/clears only the poster resource; it does
not restart the media resource. An unavailable, blocked, or undecodable poster
leaves the video without a poster frame. The poster request participates in
the Document load delay but does not dispatch image-element `load`/`error`
events on the `<video>`.

This contract covers the poster resource and its static rendering, not video
frame decoding/playback, lazy poster resumption, complete media/referrer/CSP
conformance, or general network-resource parity. See the
[Slice 874 task](../../internal-docs/docs/plan/tasks/native-engine-browser-874.md) and the
[HTML Standard's video poster algorithm](https://html.spec.whatwg.org/multipage/media.html#the-video-element).

### Page EventSource CORS-error response cookies

Page and content-process EventSource requests travel through the parent
network owner. For a response whose URL is credentialed by the EventSource
request, the parent applies its `Set-Cookie` headers before checking whether
the stream may be exposed through CORS. A credentialed CORS failure therefore
still reports an EventSource error to script while the parent retains an
HttpOnly response cookie for later authorized requests; neither the cookie
header nor the complete cookie jar enters the content process. The
process-backed `native_content_process_page_event_source_cors_errors_keep_parent_cookies`
regression covers a rejected actual response, no successful stream events,
and later parent-cookie reuse. This is bounded response-cookie evidence, not
complete EventSource redirect/reconnect or Fetch/CORS WPT conformance. See the
[Slice 864 task](../../internal-docs/docs/plan/tasks/native-engine-browser-864.md) and the Fetch Standard's
[CORS credentials rules](https://fetch.spec.whatwg.org/#cors-protocol-and-credentials).

### Browser-owned SharedWorker EventSource CORS-error response cookies

The browser-owned SharedWorker coordinator opens EventSource through its
parent loader while sharing the exact browser-context cookie jar. It uses the
same parent response-cookie ordering as page EventSource: for a response whose
URL is credentialed, the parent applies `Set-Cookie` before determining
whether CORS permits stream exposure. The process-backed
`native_runtime_shared_worker_event_source_cors_errors_keep_parent_cookies`
regression verifies that the worker receives an error without open/message
data, while the parent retains all HttpOnly cookies for a later authorized
page request. This covers the coordinator owner path only; it does not add
redirect/reconnect, full EventSource, Fetch/CORS WPT, or cross-platform
conformance. See the [Slice 865 task](../../internal-docs/docs/plan/tasks/native-engine-browser-865.md) and
the Fetch Standard's [CORS credentials rules](https://fetch.spec.whatwg.org/#cors-protocol-and-credentials).

### Page EventSource default credentials

Page EventSource created without `withCredentials: true` uses same-origin
credentials. A cross-origin stream may pass CORS and deliver events, but the
parent must neither attach cross-origin cookies nor apply that response's
`Set-Cookie` to its jar. The process-backed
`native_content_process_page_event_source_omits_cross_origin_cookies_by_default`
regression verifies the cookie-free request, successful open/message events,
and a later explicitly credentialed request that carries only the existing
HttpOnly seed. The parent's cookie API excludes the uncredentialed response
cookie, and `document.cookie` remains empty. This is targeted page EventSource
credential evidence, not complete EventSource, Fetch/CORS WPT, or
cross-platform conformance. The Slice 868 process-backed regression extends
the same-origin credentials check through a cross-origin redirect: the parent
rejects its HttpOnly cookie, sends no cookies on the next hop, and keeps only
the preexisting seed for a later explicitly credentialed Fetch. The parent's
cookie API confirms the rejected value is absent, and `document.cookie` stays
empty. See the [Slice 866 task](../../internal-docs/docs/plan/tasks/native-engine-browser-866.md),
[Slice 868 task](../../internal-docs/docs/plan/tasks/native-engine-browser-868.md), and the Fetch Standard's
[CORS credentials rules](https://fetch.spec.whatwg.org/#cors-protocol-and-credentials).

### Page EventSource redirect response cookies

The parent processes eligible `Set-Cookie` headers for each EventSource
network response before following its redirect or validating final response
exposure. A redirect response's cookie is therefore available for matching
the next hop, subject to that hop's credentials mode, and final response
cookies remain parent-owned even when CORS rejects the stream. The
process-backed
`native_content_process_page_event_source_redirect_cookies_use_parent_authority`
regression verifies the cookie on the redirect response, the next EventSource
request, and a later authorized page Fetch. HttpOnly stays out of
`document.cookie`; raw cookie headers and the jar remain in the parent. This
bounded case does not certify cross-origin redirect combinations, redirect
loops, reconnection, full EventSource, or WPT behavior. See the [Slice 867
task](../../internal-docs/docs/plan/tasks/native-engine-browser-867.md) and Fetch Standard [CORS credentials
rules](https://fetch.spec.whatwg.org/#cors-protocol-and-credentials).

### Shared-profile cookie synchronization

When separately created native sessions use the same explicit profile path,
accepted cookie changes are merged into the durable profile under its existing
profile lock and then published through the bounded profile event journal.
Another live session reads its leased journal cursor at browser operation
boundaries, ignores its own records, coalesces external changes by cookie key,
and applies them to its parent-owned request jar before the next request. The
parent refreshes only the affected document's script-visible projection;
complete cookie state is not sent to the content process. Applying a journal
record is runtime-only: the receiving session does not write the same change
back to the profile or republish it. Slices 820-821
verify HTTP response `Set-Cookie` updates and explicit native cookie
import/clear API calls across live sessions, including response-driven
deletion. Slice 821 verifies that API changes are persisted before journal
publication and that API clear includes a cookie written by a peer before the
clearing session synchronizes. A session with no explicit profile has no
cross-session state; separate profile paths do not share notifications.
Delivery is operation-boundary synchronization, not an OS file watcher or an
interrupt to an already-running request. See the
[Slice 820 task](../../internal-docs/docs/plan/tasks/native-engine-browser-820.md) for implementation and
evidence boundaries.

### Direct Fetch from SharedWorker

The local content-process route supplies each SharedWorker create command with
the constructor storage key derived from the owning document's origin,
context, frame, and generation. Browser-coordinated SharedWorker creation
continues to receive this key from the browser owner. The historical Slice 822
local Fetch path executed in the content process; Slice 843 now sends standard
Fetches from local SharedWorker startup/connect and explicit page MessagePort
turns through the owner-checked parent broker. The process-backed
`native_content_process_shared_worker_fetch_uses_parent_cookie_authority`
regression passed (1 passed; 904 filtered; 23.75 seconds), verifying startup
Fetch, `credentials: include`/`omit`, ordinary and HttpOnly request cookies,
response updates/deletion, and a later MessagePort request while
`document.cookie` stays script-visible only. Browser-coordinated SharedWorker
requests execute in the browser parent coordinator. Autonomous WorkerTimer
turns in standalone content processes previously used the local loader; the
current Slice 843 checkpoint defers those turns to the exact owner script turn
with the parent broker. For worker Fetch, `Request.credentials` defaults to
`same-origin`. For each URL in
a redirect chain, the loader sends and accepts cookies only when the mode is
`include`, or when the mode is `same-origin` and that URL has the worker's
origin. `omit` sends no cookies and ignores response cookies. These modes are
defined by the [Fetch Standard credentials mode](https://fetch.spec.whatwg.org/#concept-request-credentials-mode).
Slice 823 preserves the mode through direct worker Fetch requests and verifies
same-origin, cross-origin, redirect, and response-cookie behavior with a
two-origin process-backed regression (1 passed; 21.71 seconds). The separate
SharedWorker module-graph credentials regression also passed (1 passed; 24.50
seconds). Slice 824 carries page Fetch credentials through the controlled
ServiceWorker FetchEvent and a subsequent Service Worker `fetch(event.request)`.
Its two-origin process-backed regression checks all three modes, the
`Request.credentials` default, invalid-mode rejection, and cookie
send/accept behavior (see the [Slice 824 task](../../internal-docs/docs/plan/tasks/native-engine-browser-824.md)).
Slice 825 exposes `Request.referrer` and `Request.referrerPolicy` on page and
worker requests, preserves the effective source through clones and controlled
Service Worker handoff, applies the selected policy at each redirect target,
and distinguishes cache entries by effective referrer. Its process-backed
two-origin regression covers defaults, overrides, invalid values, policy
outcomes, redirects, and `fetch(event.request)` (1 passed; 37.37 seconds).
The fetch-side policy defaults to `strict-origin-when-cross-origin`; a redirect
response's Referrer-Policy value affects the following hop. Slice 826 applies
the HTTP Document response policy to page Fetch when its request-level policy
is empty; its process-backed regression passed (1 passed, 875 filtered; 32.45
seconds), covering ordered/unknown tokens, invalid-only fallback, explicit
override, and removal of a prior same-URL policy. Slice 827 applies parsed and
live `meta name="referrer"` updates to the Document-owned page-Fetch default;
its process-backed two-origin regression passed (1 passed, 875 filtered;
52.01 seconds), covering live insertion and attribute changes, aliases,
invalid/empty no-ops, update order, removal persistence, explicit override, and
actual outgoing `Referer` values. Meta policy remains scoped to the Document
and is not written into URL-keyed shared state. Element-level policy,
independent worker response containers, and policy inheritance remain open.
This is not complete Referrer Policy/WPT conformance; full Fetch/Web IDL
semantics, WPT conformance, and cross-platform parity remain open. See the
[Slice 827 task](../../internal-docs/docs/plan/tasks/native-engine-browser-827.md),
[Slice 826 task](../../internal-docs/docs/plan/tasks/native-engine-browser-826.md),
[Slice 825 task](../../internal-docs/docs/plan/tasks/native-engine-browser-825.md),
[Slice 822 task](../../internal-docs/docs/plan/tasks/native-engine-browser-822.md) and
[Slice 823 task](../../internal-docs/docs/plan/tasks/native-engine-browser-823.md).

### ServiceWorker message-event Fetch

In the content-worker path, `ServiceWorker.postMessage` and page-originated
MessagePort delivery dispatch their ServiceWorker events with the active
owner-checked parent Fetch broker. Event-handler Fetch requests therefore use
the parent's cookie matching and response-cookie persistence instead of the
content process's loader. The process-backed
`native_content_process_service_worker_message_fetch_uses_parent_cookie_authority`
passed (1 passed; 1,691 filtered; 25.87 seconds), checking the message-event
response's HttpOnly cookie on the following page request while keeping it out
of `document.cookie`. This closes those message-event routes only; remaining
unbrokered internal request classes remain in Slice 843's open audit and fail
closed at the content-loader transport boundary until wired to the parent.

### Fetch referrer policy containers

This elaborates the existing `network-origin` requirement for referrer
handling and the `html-dom` requirement for document policies; it does not
change GCWP-0.1's scope, version, or promotion thresholds. The policy container
created from an HTTP(S) Document response supplies the default referrer policy
for requests whose own `referrerPolicy` is empty. The Fetch `Request` property
remains empty in that case; the effective request policy comes from the
client's Document policy container. A response `Referrer-Policy` header uses
the last recognized policy token; unknown tokens are ignored, and no recognized
token leaves the default `strict-origin-when-cross-origin` policy in effect.
Redirect response policies update the request before the next hop as described
above.

The required referrer surface also includes policy delivery through `meta
name="referrer"`, applicable element `referrerpolicy` attributes, worker
response policy containers, and the relevant inheritance rules. These are
distinct initiator/owner paths and must not be inferred from page Fetch
coverage. Slice 826 covers an HTTP Document response header as the initial
default; slice 827 covers parsed and live `meta name="referrer"` updates to
the Document-owned page-Fetch default. Slice 828 implements the `img`
referrer-policy content attribute and limited-known-values IDL reflection.
Missing, empty, and invalid attributes inherit the owning Document's current
response/meta policy. Image redirects retain the original Document as the
referrer source and apply a recognized redirect response policy to the next
hop. The process-backed local HTTP test passed (1 passed, 876 filtered; 23.62
seconds), covering same-/cross-origin headers, element overrides, IDL
mutation, invalid fallback, and redirect updates. Other element initiators,
independent worker policy containers, and broader Referrer Policy/WPT
conformance remain open. See the [slice 826 task](../../internal-docs/docs/plan/tasks/native-engine-browser-826.md),
[slice 827 task](../../internal-docs/docs/plan/tasks/native-engine-browser-827.md), and
[slice 828 task](../../internal-docs/docs/plan/tasks/native-engine-browser-828.md).

Slice 829 implements element policy for the initial fetch of external classic
scripts discovered in markup or inserted dynamically. The script element's
valid policy overrides its owning Document's current response/meta policy;
missing, empty, and invalid values inherit that live Document policy. Redirect
requests retain the Document as referrer source, apply recognized redirect
response policies to the next hop, and compute the outgoing Referer during
cache revalidation. Its process-backed two-origin regression passed (1 passed,
877 filtered; 33.70 seconds), covering actual headers, IDL reflection and
mutation, response/meta fallback, redirects, and cache revalidation.
Module-script graphs, worker requests, other element initiators, broader
Referrer Policy/WPT conformance, and cross-platform parity remain separate
requirements. See the [slice 829 task](../../internal-docs/docs/plan/tasks/native-engine-browser-829.md).

Slice 830's contract extends element-level referrer policy to network
stylesheet requests initiated by HTML stylesheet links. It covers parser and
dynamic link fetches, `HTMLLinkElement.referrerPolicy`, the live Document
response/meta default, redirect policy updates, and cache revalidation. CSS
`@import` and stylesheet subresources remain distinct initiators. This is a
bounded extension of GCWP-0.1, not a profile-version or promotion-threshold
change; see the [slice 830 task](../../internal-docs/docs/plan/tasks/native-engine-browser-830.md).

Slice 831 extends script-element referrer policy to network module-script
entries and recursive static imports. The root fetch uses the Document URL as
its referrer; each imported module uses its referencing module's response URL,
including the final URL after redirects. A module response's recognized
`Referrer-Policy` header becomes the policy for that module's dependencies;
redirect response policy changes apply to the next redirect hop. Cached module
responses retain this metadata and 304 updates must preserve or replace it
according to the response headers. This is a bounded extension of GCWP-0.1,
not a profile-version or promotion-threshold change. Dynamic `import()`
inheritance from the active module, module workers/worklets, preloads, and
broader Referrer Policy/Fetch and WPT conformance remain separate requirements.
See the [slice 831 task](../../internal-docs/docs/plan/tasks/native-engine-browser-831.md).

Slice 832 carries the effective fetch referrer policy of each page module into
its runtime `import()` requests and through each dynamically loaded module's
static and later dynamic dependencies. The active module response URL remains
the referrer source, and a dynamically loaded module's recognized response
policy becomes its dependency policy. Ordinary `fetch()` requests are
unchanged. Worker/worklet module imports, classic-script dynamic imports, and
broader Referrer Policy/Fetch and WPT conformance remain separate requirements.
See the [slice 832 task](../../internal-docs/docs/plan/tasks/native-engine-browser-832.md).

Slice 833 carries the owning Document's current effective policy into the
initial DedicatedWorker and SharedWorker module-script request. The worker
module graph then uses each referencing module's final response URL and
effective response/inherited policy for its static and dynamic imports. This
process-backed HTTP regression passes for DedicatedWorker and SharedWorker,
including top-level dynamic-import settlement, redirect policy changes,
response-policy overrides, nested dependencies, and actual Referer headers.
The slice remains in progress pending Slice 832. It does not establish the
worker-global policy container used by ordinary Fetch/XHR, nor ServiceWorker or
classic-worker policy inheritance. Those remain explicit profile requirements;
see the
[slice 833 task](../../internal-docs/docs/plan/tasks/native-engine-browser-833.md).

Slice 834 initializes the DedicatedWorker/SharedWorker global referrer
default from the final network worker-script response policy, falling back to
the policy-container default when no recognized response token exists; `file:`
workers inherit the creator Document policy. Ordinary Worker Fetch and both
XHR modes use that default only when a request-level policy is empty, without
changing the public `Request.referrerPolicy` property or explicit overrides.
ServiceWorker policy containers, nested Workers, `importScripts()`, module
graphs, and broader Referrer Policy/Fetch or WPT conformance remain separate.
See the [slice 834 task](../../internal-docs/docs/plan/tasks/native-engine-browser-834.md).

Slice 835 carries the effective Worker-global referrer policy and the final
root Worker URL into statically discovered classic `importScripts()` graphs.
Every dependency, including nested imports, resolves against and uses the
root Worker URL as its request referrer; imported-script response policies do
not replace the Worker-global policy. The same classic dependency path is
covered for ServiceWorkers using their root response policy or the standard
default. Runtime/dynamic `importScripts()` timing, module workers, ordinary
ServiceWorker Fetch/XHR, broader Referrer Policy/Fetch or WPT conformance,
remote CI, and cross-platform certification remain open. See the
[slice 835 task](../../internal-docs/docs/plan/tasks/native-engine-browser-835.md).

Slice 836 applies the fetched ServiceWorker script resource's policy
container to module dependency requests and to Fetch and asynchronous XHR
started by the ServiceWorker itself. An empty request policy inherits the
worker-global default without changing the public `Request.referrerPolicy`;
explicit request policies remain authoritative. FetchEvent request provenance,
the ServiceWorker registration entry request, synchronous XHR, navigation
preload, dynamic module imports, broader Referrer Policy/Fetch or WPT
conformance, remote CI, and cross-platform certification remain separate.
See the [slice 836 task](../../internal-docs/docs/plan/tasks/native-engine-browser-836.md).

Slice 837 applies the active Document's creation URL and effective
response/meta policy container to ServiceWorker entry requests initiated by
`register()` and `ServiceWorkerRegistration.update()`, retaining that URL
across same-document History API changes. The captured policy is transported
with the command so a live meta update is not lost at the Document-to-host
boundary. This policy controls only the entry request; the fetched
ServiceWorker script response continues to own the worker's policy container
and dependency behavior from Slice 836. Background restoration and soft
updates without an active client retain separate provenance. See the
[slice 837 task](../../internal-docs/docs/plan/tasks/native-engine-browser-837.md).

### Service Worker Navigation Preload

Each ServiceWorker registration exposes one stable
`NavigationPreloadManager` through its `[SameObject] navigationPreload`
property. Its `enable()`, `disable()`, `setHeaderValue(value)`, and
`getState()` methods return promises. Enablement starts false and the header
value starts as the byte string `true`. `enable()`, `disable()`, and
`setHeaderValue()` reject with `InvalidStateError` when the registration has no
active worker; `getState()` remains available and returns both `enabled` and
`headerValue`. Header input follows Web IDL `ByteString` conversion and Fetch
header-value normalization; an invalid normalized value rejects with
`TypeError`.

The enabled flag and header value belong to the ServiceWorker registration.
Persist both in the registration profile, default missing fields when reading
older profiles, and preserve them across script updates, worker promotion,
profile merge, and content-process restoration.

For an enabled registration whose active worker has a non-empty `fetch`
listener set, a matching `GET` navigation starts a cloned network request
without ServiceWorker interception and appends the
`Service-Worker-Navigation-Preload` header with the configured byte value. The
request starts in parallel with FetchEvent dispatch. `FetchEvent.preloadResponse`
resolves to an immutable `Response` when the preload succeeds, rejects with
`TypeError` on a network error, and is resolved with `undefined` when the
preload algorithm does not start. The response remains readable through the
normal bounded Response body APIs. Navigation cancellation aborts the preload;
the regular navigation request's origin, credentials, redirects, network
policy, resource limits, and response handling continue to apply. The preload
must not recurse through ServiceWorker interception or silently trigger a
different browser backend. Keep the source Document URL and its effective
Referrer-Policy separate across the content-process boundary. Retain the full
URL internally for fetch calculation, but expose `FetchEvent.request.referrer`
only after applying that policy. Recompute the `Referer` for each redirect
using any response policy update. See the [Service Workers Navigation Preload
contract](https://w3c.github.io/ServiceWorker/#navigationpreloadmanager) and
[Fetch dispatch algorithm](https://w3c.github.io/ServiceWorker/#handle-fetch).

For a navigation event, `FetchEvent.request.mode` is `"navigate"`. The host
creates that internal request directly; the public `Request` constructor still
rejects an explicitly supplied `{ mode: "navigate" }`.

The `respondWith()` promise determines when the fetch response is ready;
unrelated `waitUntil()` promises extend the FetchEvent lifetime independently
and must not delay returning that response or turn their rejection into a
navigation failure. The `respondWith()` promise itself also extends the event
lifetime. `self.onfetch` participates in the same registration-ordered
FetchEvent listener sequence as `addEventListener("fetch", ...)`, per the
[HTML event-handler IDL algorithm](https://html.spec.whatwg.org/multipage/webappapis.html#event-handler-idl-attributes):
setting its handler while inactive registers it at that point, replacing an
active handler keeps its position, setting it to `null` removes it, and
reactivation registers it again at the end. Calling `respondWith()` stops only
later listeners in that sequence. The worker owner must retain and continue
pending lifetime work, including native host commands, after returning the
response. While a navigation `respondWith()` remains pending alongside an
in-flight preload, process FIFO-leading CacheStorage commands against the
worker's origin-scoped CacheStorage and run their promise continuations without
waiting for the parent network broker; stop at the first non-cache command and
preserve the remaining FIFO order. This does not move cookie authority into the
worker: the parent alone owns the cookie jar, selects request cookies, accepts
response cookies, and brokers network Fetch/preload. A fixture-backed registry
regression verifies that a bodyless native
`fetch()` started by `waitUntil()` continues after an independent response
settles and resolves its promise callback in the same worker realm. The content
child multiplexes those fetch completions with incoming IPC, persists resulting
loader/cache state, queues cookie changes for the next parent response, and
aborts tasks when their worker routes are removed. The child also selects the
earliest due DedicatedWorker, SharedWorker, or ServiceWorker timer while idle
on IPC, runs a bounded timer turn through the existing host-command queues,
and persists its loader/cache and cookie effects. The native runtime now has a
bounded effect-ready notification and owner-pump path that routes later
browser-facing lifetime effects to their exact target and frame without waiting
for a user request. Slice 845 verifies the process-backed held
`waitUntil(fetch())` path: navigation commits before the response arrives, and
the parent accepts and reuses its HttpOnly cookie. Other lifetime command
paths remain open. Other page-facing worker messages remain queued until a
parent response can carry them. Streaming upload commands, network Fetch
commands, and other non-CacheStorage host commands encountered while the
`respondWith()` response is still pending can still delay settlement.
Process-backed HTTP evidence, those remaining command paths, WPT, CI, and
cross-platform validation remain completion gates for Slice 839.

Before Slice 839, the FetchEvent shim resolved `preloadResponse` to `undefined`
for every request. Slice 838 implements the manager and durable registration
settings; its scoped check, socket-free tests, and process-backed persistence
regression pass (1 passed; 906 filtered; 39.70 seconds). Slice 839 starts
eligible GET preloads alongside FetchEvent dispatch, exposes navigation
request mode, delivers the bounded response through `preloadResponse`, and
reuses it for an unhandled navigation. Its process-backed header/response
reuse regression passes (1 passed; 906 filtered; 36.50 seconds). The
controlled-navigation `fetch(event.request)` regression also passes through
the captured-load parent broker (1 passed; 906 filtered; 25.04 seconds):
HttpOnly request and response cookies stay parent-owned and are reused by a
following page Fetch while remaining absent from `document.cookie`.
The socket-free navigation-preload tests cover response cloning, immutable
headers, the no-preload result, eligibility, and network errors. The
process-backed CacheStorage/timer-response regression now passes (1 passed;
906 filtered; 33.70 seconds): it settles a delayed response with preload
disabled, then matches an origin-scoped cached response and settles it after a
timer while an enabled parent-brokered preload is held. Navigation commits
before release, and the unused preload socket closes. Leading CacheStorage
commands progress in FIFO order; later non-cache commands remain deferred. The
parent-only cookie authority is unchanged. The same regression seeds an
HttpOnly cookie in the parent, asserts the script-visible projection is empty,
and verifies that the parent attaches the cookie to the navigation-preload
request. The earlier timer-progress gap is fixed; this regression uses the
product's 8 MiB resident-worker stack contract, not the default Rust
test-harness stack.
Process-backed eligibility boundary controls,
navigation cancellation, and response progress that depends on pending network
Fetches, streaming uploads, or other non-CacheStorage host commands remain
open, as do selected WPT evidence, remote CI, and cross-platform validation.
Navigation Preload is still incomplete until those integrations and remaining
CI/WPT/platform evidence pass.

### Explicit `tabindex` focus baseline

Within the current light-DOM focus scope, a valid explicit `tabindex` makes an
attached, rendered element programmatically focusable even when its semantic
role is not an interactive control. Nonnegative values participate in
sequential navigation: positive values sort first by value, ties and zero use
tree order. Negative values remain programmatically focusable but are omitted
from sequential navigation. Actually disabled supported native controls and
non-rendered targets are excluded. Native image-map areas retain their
image-anchor focus model.

The native element projection exposes `tabIndex`: a valid signed-long
`tabindex` attribute is returned directly; otherwise the HTML default is zero
for the standard focus-default element set and the first `summary` child of a
`details`, and minus one for other elements. Setting the property uses Web IDL
`long` conversion and writes the canonical integer to the content attribute,
so subsequent focus traversal observes the same live mutation.

Form-associated autonomous custom elements are excluded from sequential and
programmatic focus while disabled by their own `disabled` attribute or a
disabled fieldset ancestor, except when they are descendants of that fieldset's
first `legend` child. The disabled result is shared from the custom-element
lifecycle owner with the native focus owner, including content-process and
same-origin-frame routes. An ordinary custom element's `disabled` attribute
does not confer disabled-control behavior.

An element with the `inert` attribute, and its light-DOM descendants, are not
programmatically or sequentially focusable. The `HTMLElement.inert` property
reflects the boolean content attribute, and live property/attribute changes
affect subsequent focus decisions. This is the focus-specific baseline only;
it does not claim the complete flat-tree inert model or the broader effects of
inertness on hit testing, editing, selection, or accessibility.

Focus transitions dispatch `focus` then `focusin` on the newly focused target;
the old target receives `blur` then `focusout` before the new target's events.
`focus` and `blur` do not bubble; `focusin` and `focusout` do. The paired
`relatedTarget` identifies the other endpoint of the transition, or is null
when focus enters or leaves without a paired element. These events are
`FocusEvent` instances exposing the bounded `UIEvent.view`/`detail` and
`FocusEvent.relatedTarget` surface. Local, content-process, and same-origin
parent-frame projection tests cover direct focus, Tab, ordering, propagation,
and related targets. This is not complete focus-event Web IDL or reentrant
focus-algorithm conformance; see the [slice 777 task](../../internal-docs/docs/plan/tasks/native-engine-browser-777.md).

Ordinary HTML elements expose the current `GlobalEventHandlers` IDL property
set from the shared HTML element prototype, including `onfocus` and `onblur`.
`Window` exposes `GlobalEventHandlers` and `WindowEventHandlers`; `Document`
exposes `GlobalEventHandlers` plus `onreadystatechange` and
`onvisibilitychange`. `body` and `frameset` expose `WindowEventHandlers`, and
their IDL handler properties for those names and the six Window-reflecting
names (`blur`, `error`, `focus`, `load`, `resize`, `scroll`) share the owning
Document's `defaultView` handler state. Other `GlobalEventHandlers` on those
elements remain element-owned. Handler state is allocated only when assigned
and keyed by the native event owner, so refreshed same-origin frame
projections read, replace, and clear the same handler. Local, HTTP(S)
content-process, and same-origin parent-projection tests cover property
presence/null initialization, representative dispatch, target/`this`
identity, Window reflection, and local body click behavior. Slice 780 left
body/frameset inline content attributes on the generic element-owned path;
slice 781 below adds their Window-target routing. Full inline-handler,
event-source, Web IDL, and WPT conformance remain open. See the
[slice 780 task](../../internal-docs/docs/plan/tasks/native-engine-browser-780.md), the
[slice 779 task](../../internal-docs/docs/plan/tasks/native-engine-browser-779.md), and the
[slice 778 task](../../internal-docs/docs/plan/tasks/native-engine-browser-778.md).

Slice 781 routes body/frameset content attributes for the Window-targeted
event names through the same owner-keyed handler value and listener slot as
their IDL properties and the owning Window. CSP authorization is checked
against the element and exact source before the value is installed; a blocked
replacement does not overwrite an active routed handler. Unchanged projected
attributes do not reactivate the listener during snapshot refresh. Ordinary
element content attributes remain element-owned. This does not complete
inline-handler lexical environments, CSP reporting, or event/WPT conformance;
the separate Window `onerror` and typed `onbeforeunload` paths are recorded in
slices 782 and 784 below. See the
[slice 781 task](../../internal-docs/docs/plan/tasks/native-engine-browser-781.md).

Generated script-report `ErrorEvent`s are cancelable. At Window, the special
five-argument `onerror` invocation applies only to `ErrorEvent` objects of
type `error`; an exact `true` return sets cancellation, while a plain
`Event("error")` uses the ordinary event argument. Local tests cover direct
dispatch (including a non-cancelable synthetic `ErrorEvent`), a body handler
alias, and uncaught script reports. General error-reporting policy remains
separate work. See the
[slice 782 task](../../internal-docs/docs/plan/tasks/native-engine-browser-782.md).

Ordinary event-handler callbacks in the shared DOM IDL and HTML
content-attribute paths now set the canceled flag for an exact `false` return,
including on non-cancelable events; later listeners still run. This leaves the
special Window `onerror` and `onbeforeunload` return paths distinct.
Worker-specific event dispatch wrappers remain separate work. See the
[slice 783 task](../../internal-docs/docs/plan/tasks/native-engine-browser-783.md).

Slice 784 implements the typed Window `onbeforeunload` return path on native
`BeforeUnloadEvent`s: `null`/`undefined` do not cancel, other values are
converted to `DOMString` and cancel, including an empty string, and the
converted callback value fills `returnValue` only when it is empty. Explicit
`returnValue` assignments use `DOMString` conversion. This feeds the
already-existing host prompt gate without changing sticky-activation policy or
exposing page-provided prompt text. Plain `Event("beforeunload")` keeps
ordinary exact-`false` handler semantics rather than the special return path.
The internal event brand survives document-script bootstrap refreshes so
cached handlers work with newly created events. Conversion exception reporting
remains open; see the
[slice 784 task](../../internal-docs/docs/plan/tasks/native-engine-browser-784.md).

Slice 785 updates dedicated worker host-message dispatch to use the worker
realm's `MessageEvent` and to apply exact-false cancellation from the
`WorkerGlobalScope.onmessage` event-handler slot before continuing to later
listeners. This rule sets the canceled state even though worker message events
are non-cancelable; ordinary `addEventListener` callback returns remain
ignored. Its local regression verifies the event type and target identity,
cancellation before later listeners, non-false handler returns, and ignored
listener returns. Worker scheduling, specialized XHR/WebSocket/EventSource
dispatchers, worker error handlers, and full worker event/WPT conformance
remain separate. See the [slice 785 task](../../internal-docs/docs/plan/tasks/native-engine-browser-785.md).

Slice 786 gives shared-worker `connect` dispatch a worker-realm
`MessageEvent`: empty `data`, `source` set to the connection's inside port,
and a frozen `ports` array containing that same port. `onconnect` exact-false
cancellation is visible to later listeners even though the event is
non-cancelable; ordinary listener returns remain ignored. Connection task
ordering and ownership are unchanged. The focused two-connection regression
and scoped package check pass locally. See the
[slice 786 task](../../internal-docs/docs/plan/tasks/native-engine-browser-786.md).

Slice 787 adds the bounded classic dedicated-worker startup runtime-error
path: dispatch a cancelable worker-realm `ErrorEvent`, apply the global
`onerror` five-argument/exact-`true` cancellation rule, and forward uncanceled
errors to the owning `Worker` as an `ErrorEvent`. It preserves the worker for
subsequent messages. Module graph fetch/parse/resolve/link failures (the
bounded post-link evaluation-rejection counterpart is slice 788), later
callback exceptions, source-location fidelity, and full worker error/WPT
conformance remain separate. See the [slice 787 task](../../internal-docs/docs/plan/tasks/native-engine-browser-787.md).

Slice 788 adds the corresponding initial dedicated module-worker runtime
error: a rejected evaluation after successful module loading/parsing/linking is
reported first to the worker global, while fetch/parse/resolve/link failures
remain owner-side startup errors. Pending top-level-await evaluation retains
its existing `WouldBlock` handling and is not sent through the new error
reporter. See the
[slice 788 task](../../internal-docs/docs/plan/tasks/native-engine-browser-788.md).

Slice 789 implements runtime-error reporting for exceptions thrown by
`onmessage` and registered listeners during dedicated-worker message dispatch.
Each callback exception is reported at the worker global before dispatch
continues to later listeners; an uncanceled report is forwarded to the owning
`Worker` in the existing ordered message channel. The contract is limited to
dedicated-worker message events and leaves shared/service-worker and
specialized EventTarget dispatch unchanged. Focused classic/module local
regressions cover cancellation, forwarding order, later listeners, and worker
survival. See the
[slice 789 task](../../internal-docs/docs/plan/tasks/native-engine-browser-789.md).

Completed locally, slice 790 corrects worker CSP destination selection: root
worker creation uses the `worker-src` → `child-src` → `script-src` →
`default-src` fallback chain, while `importScripts()` and worker module
dependencies use the active worker's script-source policy. Blocked dedicated/
shared worker graphs report worker errors without terminating the page process;
blocked Service Worker registration/update rejects its API promise, and a
blocked update retains the installed registration. Report-only events keep
their effective-directive metadata without changing the request result. Focused
CSP, fixture, JSON-module, and runtime-import tests passed locally. This does
not claim complete CSP/WPT conformance or remote CI; see the
[slice 790 task](../../internal-docs/docs/plan/tasks/native-engine-browser-790.md).

Slice 791 reports exceptions thrown by SharedWorker `onconnect` and registered
`connect` listeners at the shared worker global before continuing dispatch.
The existing cancelable worker-global `ErrorEvent`, legacy `onerror`
five-argument call, exact-`true` cancellation, and later error/connect
listener delivery are preserved. Unhandled shared-global errors are not
forwarded to each page's `SharedWorker` object; dedicated-worker forwarding
remains its separate rule. A process-backed two-connection regression covers
handler and listener exceptions, cancellation state, later listeners and
connections, port acknowledgements, and absence of owner error events. This
does not cover MessagePort callbacks, Service Worker callbacks, or full worker
error/WPT conformance. The exploratory post-error echo then lacked a
worker-side MessagePort receiver, so its absence did not establish a delivery
failure. Slice 792 adds that receiver and verifies post-error request/reply,
SharedWorker-global MessagePort callback error reporting, and port recovery;
see the [slice 791 task](../../internal-docs/docs/plan/tasks/native-engine-browser-791.md) and
[slice 792 task](../../internal-docs/docs/plan/tasks/native-engine-browser-792.md).

Slice 793 reports DedicatedWorker MessagePort callback exceptions at the
worker global before continuing port listeners. Exact-`true` worker `onerror`
cancels forwarding. An uncanceled exception reaches the page `Worker` as one
ErrorEvent, and the port and worker continue to deliver messages. A
process-backed transferred-port test verifies handler/listener order, owner
event fields, replies, and later port use. SharedWorker, Service Worker, page,
and BroadcastChannel behavior remains unchanged. This does not claim full
worker or MessagePort WPT conformance; see the
[slice 793 task](../../internal-docs/docs/plan/tasks/native-engine-browser-793.md).

Slice 794 reports Service Worker MessagePort callback exceptions at
ServiceWorkerGlobalScope, applies exact-`true` global `onerror` cancellation,
and does not forward those errors to clients. A process-backed transferred-port
regression verifies later listener delivery, replies, subsequent port use,
active worker state, and absence of client-side error events. This focused
slice is not complete Service Worker, MessagePort, or WPT conformance; see the
[slice 794 task](../../internal-docs/docs/plan/tasks/native-engine-browser-794.md).

Slice 795 reports exceptions from a Service Worker global `onmessage` handler
or registered `message` listener at that global, without forwarding them to
clients. Global `onerror` exact-`true` cancellation, later listener execution,
client replies, a later healthy message, active worker state, and absence of
client error events are covered by a process-backed controlled-page regression.
This focused slice is not complete Service Worker or WPT conformance; see the
[slice 795 task](../../internal-docs/docs/plan/tasks/native-engine-browser-795.md).

Slice 796 reports synchronous exceptions thrown by Service Worker `onfetch`
and registered `fetch` callbacks at the Service Worker global and continues
later listeners. A subsequent callback may supply `respondWith()`; if no
listener responds, the normal network fallback remains available. Its
process-backed regression verifies error-event cancellation state, callback
order, fallback, worker survival, and a later healthy controlled fetch. This
focused slice does not establish complete Service Worker Fetch or WPT
conformance; see the [slice 796 task](../../internal-docs/docs/plan/tasks/native-engine-browser-796.md).

Slice 797 reports registered Service Worker `install` and `activate` callback
exceptions at the worker global, continues later listeners, and leaves
`waitUntil()` settlement responsible for lifecycle success or failure. Its
process-backed HTTP regression checks global error-event state/order, both
fulfilled lifecycle actions, activation and control, and absence of page error
events. It does not add `oninstall`/`onactivate` handler attributes or certify
rejected-lifetime, full lifecycle, or WPT conformance; see the
[slice 797 task](../../internal-docs/docs/plan/tasks/native-engine-browser-797.md).

Slice 798 exposes callable `oninstall` and `onactivate` handlers on the
Service Worker global and runs them in listener-registration order. Replacing
an active handler preserves its slot; clearing and reactivation removes the
old slot and appends a new one. Handler state survives lifecycle bootstrap
re-entry. Process-backed HTTP coverage verifies both callback contexts, the
ordering transitions, non-callable-object no-op conversion, global error
reporting/continuation, fulfilled install/activate waits, worker activation,
page control, and no page error event. Full Web IDL/EventTarget, rejected
lifetime, platform, remote-CI, and WPT conformance remain open; see the
[slice 798 task](../../internal-docs/docs/plan/tasks/native-engine-browser-798.md).

Slice 799 converts direct worker-global structured-clone decode failures into
`messageerror` delivery, adds the ordered `onmessageerror` EventHandler slot,
reports callback exceptions using the existing owner policy, and preserves
worker operation for later valid messages. Process-backed HTTP regressions
exercise Dedicated Worker and Service Worker dispatch. At that checkpoint the
Service Worker case reused the generic `MessageEvent` shell; Slice 800 now
provides the required `ExtendableMessageEvent`, source/origin metadata, and
extendable lifetime. MessagePort and page-side Worker proxy decode failures
are also outside this slice; see
[slice 799](../../internal-docs/docs/plan/tasks/native-engine-browser-799.md).

Slice 800 implements native page-to-Service-Worker `message` and
`messageerror` delivery as trusted `ExtendableMessageEvent`s, not
`MessageEvent`s. The event preserves the sending client's projected identity
and serialized origin, exposes the frozen ports array, and extends the worker
turn while active `waitUntil()` promises settle, including continuation-added
promises. Rejections are drained without becoming a synchronous
`postMessage()` exception or client error event. Focused local regressions
pass; this does not certify all Client/WindowClient Web IDL, other message
source kinds, remote CI, or full Service Worker conformance. See
[slice 800](../../internal-docs/docs/plan/tasks/native-engine-browser-800.md).

Slice 801 implements receive-side MessagePort recovery for host-delivered
clone envelopes that fail structured deserialization: deliver `messageerror`
without exposing partial data or ports, and preserve local and cross-realm
ports for later valid delivery. The process-backed regression passes with
transfer-free malformed input; transferred-resource rollback and complete
MessagePort/EventTarget/WPT conformance remain open. See
[slice 801](../../internal-docs/docs/plan/tasks/native-engine-browser-801.md).

Slice 802 implements page-side Dedicated Worker message recovery: a
host-delivered clone envelope that fails structured deserialization dispatches
`messageerror` at the Worker object without exposing partial data or ports,
while allowing a later valid Worker message. The focused process-backed
regression passes; transfer rollback and complete Worker/EventTarget/WPT
conformance remain open. See
[slice 802](../../internal-docs/docs/plan/tasks/native-engine-browser-802.md).

Slice 803 implements Service Worker-to-page client-message recovery:
malformed host-delivered clone data dispatches a `MessageEvent` named
`messageerror` on `navigator.serviceWorker`, retaining sender source/origin
without partial data or ports. Process-backed coverage verifies the handler
and listener plus a later real client message. Transfer rollback and complete
Service Worker/EventTarget/WPT conformance remain open; see
[slice 803](../../internal-docs/docs/plan/tasks/native-engine-browser-803.md).

Slice 804 implements cleanup of receiver-side `MessagePort` bridge proxies
created during a transfer-containing envelope whose object graph then fails
to deserialize. Process-backed coverage verifies provisional entries are
removed, preexisting endpoints survive, and later valid messages continue. It
does not restore the sender's already-transferred object. Host-route
retirement, remote-peer close notification, other transferables, and complete
MessagePort/WPT conformance remain open; see
[slice 804](../../internal-docs/docs/plan/tasks/native-engine-browser-804.md).

Slice 805 implements explicit `MessagePort.close()` for same-realm channel
pairs: the initiating endpoint closes, both peer references are removed, and
the still-open peer receives one generic `close` Event through its listener
and `onclose` handler. Process-backed coverage verifies one-shot delivery and
no later cross-pair messages. Cross-realm bridge teardown, GC-driven close,
and full MessagePort/EventTarget/WPT conformance remain open; see
[slice 805](../../internal-docs/docs/plan/tasks/native-engine-browser-805.md).

Slice 806 implements Page-to-Dedicated/Shared-Worker `MessagePort.close()`
across the Rust-owned route: owner-validated commands retire the route and
pending work, then deliver one generic `close` Event to the surviving
endpoint. The bounded queue reserves one record per live route so a close
cannot retire a route without queue capacity for its peer event. The
process-backed HTTP regression verifies both directions, initiator/peer state,
one shared Event through `onclose` and listeners, queued-message purge,
post-close stop, and independent-channel survival (1 passed, 858 filtered).
The fixture uses a Dedicated Worker; SharedWorker process coverage remains
open. At the Slice 806 checkpoint, Service Worker bridge close remained
outside the slice and explicitly returned an owner-specific error rather than
crossing registry ownership; Slice 807 now implements that separate route.
GC-driven close, full task-source/EventTarget behavior, WPT, remote CI, and
cross-platform certification remain open; see
[slice 806](../../internal-docs/docs/plan/tasks/native-engine-browser-806.md).

Slice 807 implements `MessagePort.close()` for page-to-Service-Worker bridges
owned by `NativeServiceWorkerRegistry`: retire only the validated route, purge
its pending messages, and deliver one generic close Event to the surviving
endpoint in either direction. The registry reserves bounded capacity for each
live route's close notification. Process-backed HTTP coverage verifies both
directions, event identity/state, repeated close, same-turn queue purge,
post-close suppression, and continued use of an unrelated bridge (1 passed,
859 filtered; 25.23 seconds). Multi-client scheduling,
GC/document-destruction close, full task-source and EventTarget/WPT
conformance, remote CI, and cross-platform certification remain open. See
[slice 807](../../internal-docs/docs/plan/tasks/native-engine-browser-807.md).

Slice 808 verifies bridge close for three connections to one real HTTP-loaded
SharedWorker. Page- and SharedWorker-initiated close deliver one generic close
Event to the surviving endpoint, while repeated close is idempotent, queued
and later messages on each retired route are suppressed, and the third
connection completes a request/reply after both closures. The process-backed
test confirms all three connections share one runtime; it passed locally (1
passed, 860 filtered; 29.63 seconds), with no registry code change required.
This fills the SharedWorker omission in Slice 806's Dedicated Worker fixture.
SharedWorker lifecycle, cross-page sharing, task-source, full EventTarget/Web
IDL and WPT conformance, remote CI, and cross-platform certification remain
open. See the [slice 808](../../internal-docs/docs/plan/tasks/native-engine-browser-808.md).

Slice 809 implements session-owned SharedWorker reuse for same-origin
top-level targets in one native browser session. Process-backed pages forward
SharedWorker creation to the backend's shared registry; each target retains
its own page runtime, and MessagePort effects route through live context/frame
owners in both directions. The HTTP regression proves one worker identity,
connections 1 and 2, and cross-target message relay after switching targets
(1 passed, 861 filtered; 36.22 seconds). This does not establish
cross-session/process sharing, last-client destruction, complete storage-key
or agent-cluster matching, or full SharedWorker/WPT conformance. See the
[slice 809 task](../../internal-docs/docs/plan/tasks/native-engine-browser-809.md).

The completed [slice 810 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-810.md) closes
the session-level lifecycle gap: target-owned bridge teardown, correctly
routed page/worker close Events, survivor isolation, and final-Document-owner
runtime reaping. Explicitly closing one port while its Document remains active
does not terminate the shared worker. Slice 811 completes the bounded
owner-replacement path: ownership includes the committed Document generation,
committed cross-document navigation and successful recovery retire only the
outgoing Document, and descendant owners destroyed with a replaced ancestor
are retired before replacement worker effects. Same-document navigation
retains its owner, and process evidence verifies surviving and replacement
routes. Slice 812 implements dynamic iframe removal from a still-live parent
Document: detach/reinsert receives a fresh frame identity, removed descendant
contexts and SharedWorker routes are retired, surviving siblings remain live,
and no unload event is delivered. Its process-backed regression passed (1
passed, 864 filtered; 85.59 seconds). Storage partitioning beyond the current
origin key, agent-cluster policy, credential-aware module-worker fetching,
retained detached `WindowProxy`, iframe/WPT, and full SharedWorker conformance
remain open; see the [slice 812 task](../../internal-docs/docs/plan/tasks/native-engine-browser-812.md) for
exact evidence.

Slice 813 implements SharedWorker reuse by creator storage key, parsed
constructor URL, and name. Type, credentials, and `extendedLifetime` mismatches
dispatch an error to the incoming object without connecting it or disturbing
the incumbent; different names and URLs create separate globals. Its focused
process-backed HTTP regression passed (1 passed, 864 filtered; 42.33 seconds).
The tuple/opaque key-level tests are present but were not executed because the
separate library-test compilation exhausted available host memory. The current
[Storage Standard storage-key algorithm](https://storage.spec.whatwg.org/#storage-keys)
and [HTML Standard constructor algorithm](https://html.spec.whatwg.org/multipage/workers.html#shared-workers-and-the-sharedworker-interface)
remain authoritative. Partitioning beyond the current storage-key definition,
agent-cluster communication policy, and worker lifetime timers remain open.
See the [slice 813 task](../../internal-docs/docs/plan/tasks/native-engine-browser-813.md).

Slice 814 applies the module SharedWorker `credentials` option across root,
static-dependency, and dynamic-import requests; classic SharedWorker fetches
retain classic behavior. Its process-backed HTTP regression checks `omit`,
`same-origin`, and `include`, redirect response-cookie processing,
cross-origin CORS, failed-load retry, and the classic-worker boundary (1 passed,
865 filtered; 27.07 seconds). The scoped integration-test check passed with
existing dead-code warnings from the legacy HTML parser. Full WPT and
cross-platform coverage remain open. Cross-context merging/propagation and
durable persistence of cookies accepted by session-level SharedWorker fetches
are also not established by this slice. See the
[slice 814 task](../../internal-docs/docs/plan/tasks/native-engine-browser-814.md).

Slice 815 preserves the session SharedWorker loader's accepted response-cookie
writes and deletions when later worker creations replace its cookie profile
from a stale page snapshot. The real-HTTP process regression passed (1 passed,
866 filtered; 20.52 seconds); the Slice 814 credentials regression also passed
after this change (1 passed, 866 filtered; 24.17 seconds). The scoped check
passed with existing legacy HTML parser dead-code warnings. This is bounded to
the live SharedWorker coordinator and its 128-key change journal; propagation
to already-live page/frame loaders and durable profile persistence remain
separate open requirements. See the
[slice 815 task](../../internal-docs/docs/plan/tasks/native-engine-browser-815.md).

Slice 816 synchronizes credential-accepted worker response-cookie changes to
the owning live page/frame loader and configured native profile. The focused
process-backed cookie tests passed (2 passed, 866 filtered; 69.53 seconds),
and the Slice 814 credentials/redirect regression passed again (1 passed, 867
filtered; 24.08 seconds). Evidence covers the owning page's next request,
HttpOnly invisibility to script, profile reload, and deletion both immediately
and after another reload. The scoped integration-test check passed with 68
existing legacy HTML parser dead-code warnings. Fan-out to unrelated live
target/frame contexts remained open at that point. Slice 817 fans out accepted
SharedWorker cookie changes to all already-live target and frame processes
within one backend/profile. Its process-backed
group passed (3 passed, 866 filtered; 126.59 seconds), and the Slice 814
credentials/redirect regression passed (1 passed, 868 filtered; 25.05
seconds). Slice 818 returns ordinary content-process response-cookie journals
after profile merge and synchronizes same-backend live target/frame loaders,
content processes, and the SharedWorker loader/journal without duplicate
profile writes. Its process-backed regression passed (1 passed, 869 filtered;
69.98 seconds), verifying the peer and child-frame next requests, HttpOnly
visibility, latest-value coalescing and deletion, independent-profile
isolation, and cookies restored by a newly opened engine. Slice 819 also
passes (1 passed, 869 filtered; 86.02 seconds), proving that a live module
SharedWorker dynamic import after the page response sends the latest ordinary
and HttpOnly cookies and excludes the deletion. The scoped check
passed with existing legacy HTML parser dead-code warnings; formatting and
diff validation passed. Slice 820 synchronizes accepted cookie changes across
separately created live sessions sharing one explicit profile. Its HTTP regression
passed (1 passed, 870 filtered; 46.24 seconds): the receiver's next request
carried the latest ordinary and HttpOnly values, omitted the deleted cookie,
and a distinct profile remained isolated. The journal round-trip/backward-
decode test passed (1 passed, 1,639 filtered; 0.07 seconds). Its operation-
boundary delivery does not interrupt an in-flight request. Broader cookie/WPT
conformance and cross-platform coverage remain open. Slice 821 verifies
process-backed explicit cookie import and clear across live sessions (1 passed,
870 filtered; 45.52 seconds), including a peer-written cookie, HttpOnly
delivery, and separate-profile isolation. Slice 822 fixes missing local
SharedWorker constructor storage-key metadata and exercises direct worker
Fetch over HTTP. Four related process-backed tests passed (68.32 seconds), and
the existing module-import integration test passed separately (18.78 seconds).
Exact behaviors and unverified credentials-mode boundaries are in the
[slice 822 task](../../internal-docs/docs/plan/tasks/native-engine-browser-822.md). See the [slice 821
task](../../internal-docs/docs/plan/tasks/native-engine-browser-821.md), the
[slice 820 task](../../internal-docs/docs/plan/tasks/native-engine-browser-820.md), the
[slice 819 task](../../internal-docs/docs/plan/tasks/native-engine-browser-819.md),
the [slice 818 task](../../internal-docs/docs/plan/tasks/native-engine-browser-818.md),
the [slice 817 task](../../internal-docs/docs/plan/tasks/native-engine-browser-817.md), and
[slice 816 task](../../internal-docs/docs/plan/tasks/native-engine-browser-816.md).

This is the bounded baseline, not complete focus navigation: shadow scopes,
flat-tree and modal-dialog inertness, browser/platform sequential-focus
preferences, focus-chain handoff, and complete focus Web Platform Test
conformance remain separate profile requirements. See the
[slice 775 task](../../internal-docs/docs/plan/tasks/native-engine-browser-775.md) and
[slice 776 task](../../internal-docs/docs/plan/tasks/native-engine-browser-776.md) for local evidence and
exact remaining boundaries.

### XMLHttpRequest credentials

XMLHttpRequest constructs its Fetch request with credentials mode `same-origin`
when `withCredentials` is false (the default), and `include` when it is true.
Therefore a false/default value does not suppress cookies on same-origin
requests: the parent may send matching cookies and accept response cookies
there, while cross-origin hops omit credentials and ignore response cookies.
The `same-origin` decision applies at every redirect hop. With
`withCredentials == true`, normal parent cookie policy and CORS requirements
still apply. Page and Worker XHR use this same mode; content-process network
and cookie authority remains exclusively parent-owned. See the
[XMLHttpRequest Standard](https://xhr.spec.whatwg.org/#the-withcredentials-attribute)
and [Fetch credentials modes](https://fetch.spec.whatwg.org/#concept-request-credentials-mode).
Slice 851 adds process-backed verification for same-origin defaults and
cookie rotation on page and Worker XHR while preserving parent cookie
authority. A resource-loader unit test checks same-origin mode against a
cross-origin target and explicit `include`. Slice 852 adds process-backed
cross-origin requests for async page, synchronous parent-brokered page, and
async DedicatedWorker XHR: default mode omits cross-origin credentials and
rejects response cookies, while `include` uses credentialed CORS and accepts
parent-owned response cookies. The test keeps all cookies HttpOnly and checks
that they remain absent from `document.cookie`. These are focused local
regressions, not complete XHR/Web IDL, redirect-chain, or WPT conformance. See
the [Slice 851 task](../../internal-docs/docs/plan/tasks/native-engine-browser-851.md), [Slice 852
task](../../internal-docs/docs/plan/tasks/native-engine-browser-852.md), and [Slice 852
review](../../internal-docs/docs/plan/reviews/native-engine-browser-852-01.md).
Slice 853 adds a process-backed redirect regression for async page XHR,
synchronous parent-brokered page XHR, and async DedicatedWorker XHR. The
same-origin starting request and cross-origin redirect target are observed at
the HTTP fixtures: default mode sends no cookies to the target and rejects its
response cookie, while `include` sends parent-matched cookies and accepts an
authorized response cookie for later requests. The test confirms that
HttpOnly values remain absent from `document.cookie` and the parent remains
the only cookie authority. This is focused redirect coverage, not full XHR
redirect, Web IDL, or WPT conformance. See the [Slice 853 task](../../internal-docs/docs/plan/tasks/native-engine-browser-853.md)
and [review](../../internal-docs/docs/plan/reviews/native-engine-browser-853-01.md).

Slice 854 adds process-backed cross-origin XHR preflight evidence. It verifies
that OPTIONS contains the origin, method, and normalized requested-header
names but no Cookie, including when the eventual page or Worker XHR uses
`include`. The actual default-credentials request omits cookies and its
response cookie is rejected; credentialed requests use parent-matched cookies
only after exact-origin CORS authorization, and accepted HttpOnly response
cookies reach later requests. Coverage includes async page XHR, synchronous
parent-brokered page XHR, and async DedicatedWorker XHR. The parent remains the
sole cookie authority and `document.cookie` stays filtered. This is focused
preflight coverage, not full CORS, XHR/Web IDL, or WPT conformance. See the
[Slice 854 task](../../internal-docs/docs/plan/tasks/native-engine-browser-854.md) and
[review](../../internal-docs/docs/plan/reviews/native-engine-browser-854-01.md).

Slice 855 adds the negative credentialed-preflight case: both asynchronous
page and DedicatedWorker XHR send OPTIONS without cookies, and a response with
wildcard `Access-Control-Allow-Origin` is rejected for `include` even when
`Access-Control-Allow-Credentials: true` is present. Neither actual POST is
dispatched, and the rejected preflight's `Set-Cookie` does not alter the
parent's jar. HttpOnly remains absent from `document.cookie`; cookie selection,
response-cookie acceptance, and jar ownership remain parent-only. This is a
focused denial regression, not full CORS/XHR, Web IDL, or WPT conformance. See
the [Slice 855 task](../../internal-docs/docs/plan/tasks/native-engine-browser-855.md) and
[review](../../internal-docs/docs/plan/reviews/native-engine-browser-855-01.md).

Slice 856 adds separate process-backed credentialed-preflight denials for
page and DedicatedWorker XHR: an exact-origin response that omits POST from
`Access-Control-Allow-Methods`, and one that omits a requested custom header
from `Access-Control-Allow-Headers`. Neither actual POST is dispatched, and
neither rejected preflight's `Set-Cookie` alters the parent jar. OPTIONS
remains cookie-free; HttpOnly stays absent from `document.cookie`, and the
parent remains the sole cookie matcher, response-cookie authority, and jar
owner. This is focused method/header denial coverage, not full CORS/XHR,
Web IDL, or WPT conformance. See the [Slice 856 task](../../internal-docs/docs/plan/tasks/native-engine-browser-856.md)
and [review](../../internal-docs/docs/plan/reviews/native-engine-browser-856-01.md).

Slice 857 adds process-backed XHR preflight-cache coverage at one exact
cross-origin URL/method/header key. A successful default-credentials preflight
is not reused for a later `include` request: the parent receives a fresh
cookie-free OPTIONS before sending its parent-matched cookie on the actual
POST. A subsequent `include` request reuses that authorized cache entry and
receives the parent-accepted HttpOnly response cookie. Preflight
`Set-Cookie` values and the default-mode response cookie do not enter the jar;
`document.cookie` remains filtered. The current exact-mode cache key is
conservative and may perform extra preflights when switching from `include` to
a less-privileged mode. This is focused cache-boundary evidence, not full
Fetch/CORS/XHR or WPT conformance. See the [Slice 857 task](../../internal-docs/docs/plan/tasks/native-engine-browser-857.md)
and [review](../../internal-docs/docs/plan/reviews/native-engine-browser-857-01.md).

Slice 858 adds separate credentialed page and DedicatedWorker XHR preflight
wildcard denials. Even with exact-origin CORS and
`Access-Control-Allow-Credentials: true`, `*` in
`Access-Control-Allow-Methods` does not authorize the page's POST, and `*` in
`Access-Control-Allow-Headers` does not authorize the Worker's requested
custom header. Neither actual POST is dispatched, both OPTIONS requests remain
cookie-free, and the rejected responses' `Set-Cookie` values do not alter the
parent jar. HttpOnly stays absent from `document.cookie`; the parent remains
the sole cookie authority. This is focused wildcard-denial evidence, not full
CORS/XHR, Web IDL, or WPT conformance. See the [Slice 858 task](../../internal-docs/docs/plan/tasks/native-engine-browser-858.md)
and [review](../../internal-docs/docs/plan/reviews/native-engine-browser-858-01.md).

### XHR document responses

For a Window `XMLHttpRequest` whose response type is `document`, only an HTML
or XML final MIME type produces a response `Document`. HTML bytes use the HTML
parser with scripting disabled and a known definite encoding; XML uses the XML
parser with scripting support disabled and returns null on a well-formedness
or encoding failure. Parsed response documents do not load referenced
resources or apply XSLT. See the [XHR document-response algorithm](https://xhr.spec.whatwg.org/#document-response).

The native HTML-response route uses `encoding_rs`'s WHATWG label table and
replacement decoder for valid response/override MIME labels. If no supported
label is selected, it prescans at most the first 1,024 response bytes for
`meta` charset/pragma declarations, UTF-16 XML prefixes, and XML declaration
fallback, then uses UTF-8. A BOM overrides the chosen encoding. The original
response-byte cap remains in force and decoded source is bounded to three
times that cap before tree construction. Slice 750 verifies common Western,
UTF-16, Shift_JIS, and GBK paths locally; this is not a complete XHR/Encoding
WPT conformance claim. Worker-specific `responseType` behavior remains
separate from the HTML document parser route.

The detached HTML response-document projection preserves each parsed template
contents node as a separate `DocumentFragment`: the template's `.content`
identity is distinct from its children, and selectors on the response document
do not traverse into it. Slices 752 and 753 also preserve fragments in
top-level live navigation documents and same-origin frame documents, exposing
`.content`, inert owner-document identity, query/traversal boundaries,
fragment mutation, and template `innerHTML` replacement. Slice 754 adds shallow
and deep `cloneNode()` template-content cloning, including nested templates,
independent fragment identity, inert owner-document association, and
top-level/frame persistence. Slice 755 implements target-aware `importNode()`
for live top-level, same-origin-frame, and inert template-owner Documents,
including boolean/dictionary depth options and destination inert ownership for
nested template content. The [slice 756 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-756.md)
implements bounded same-context adoption with identity preservation,
detachment, nested template-owner reassignment, and preflight bounds.
Slice 757 implements identity-preserving transfer among same-origin
top-level/frame Documents in one context tree, including destination-routed
mutations after realm refresh. The [slice 757 task](../../internal-docs/docs/plan/tasks/native-engine-browser-757.md)
records local verification; worker-loss rollback lacks fault-injection
evidence. Independent top-level/popup transfer and custom-element adoption
callbacks remain open. See the
[slice 751 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-751.md),
[slice 752 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-752.md), and
[slice 753 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-753.md) and
[slice 754 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-754.md), and
[slice 755 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-755.md).
The [slice 758 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-758.md) is complete
locally: autonomous custom-element registry and lifecycle code is implemented,
and template-content identity preservation now passes its focused process-backed
regression after cached fragments are refreshed during snapshot hydration. A
selected-frame regression covers independent top-level/frame registries and
frame-owner lifecycle execution. Another process-backed regression verifies
reentrant definition rejection and recovery, callback-triggered insertion
ordering, FIFO ordering for 300 reactions across queue compaction, bounded
`observedAttributes` iteration with iterator closing, and the 1,024-entry
`whenDefined()` capacity/recovery boundary. A 4,352-reaction process stress
case covers the 4,096 queue cap, explicit overflow reports, and later callback
recovery. A second process stress case re-queues reactions through the
internal scheduler bridge to cover the 10,000-reaction per-checkpoint work
limit, its `RangeError` report, and later callback recovery.
The same slice covers `importNode()` with the owning global registry and
typed invalid/unsupported registry failures. A frame-projected template
hydration fix preserves imported `.content` across the next script call; its
cross-document regression passes locally. Scoped registries are not yet
implemented.
The [slice 758 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-758.md) completes the
autonomous global registry and lifecycle slice locally, with inline and
process-backed coverage, including same-origin frame registries and
`adoptedCallback` across top-level/frame ownership. The [slice 759
contract](../../internal-docs/docs/plan/tasks/native-engine-browser-759.md) implements
customized built-ins for the HTML interfaces represented by the native
element-interface table. It distinguishes the built-in local name and
interface from the custom registry name and internal `is` value; an `is`
content attribute alone does not change creation-time registry matching.
Process-backed coverage exercises parser and DOM creation, direct construction,
serialization, clone/import, lifecycle, selected frame registries, and native
button behavior. Unmapped built-in interfaces, scoped registries, custom
states, and full Web Platform Tests remain profile requirements.
The [slice 760 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-760.md) implements
bounded form-associated autonomous custom elements: `attachInternals()`,
`setFormValue()`, and ordered `FormData(form)` construction. In-process and
content-process regressions pass, including script-refresh persistence. It
explicitly does not claim form lifecycle callbacks, native HTML form-navigation
submission, custom validity, accessibility semantics, or custom states.
The [slice 761 contract](../../internal-docs/docs/plan/tasks/native-engine-browser-761.md) implements
`formAssociatedCallback` and `formDisabledCallback`, with in-process and
content-process coverage for upgrade, owner/disabled transitions, and refresh.
Reset and state-restore callbacks were fail-closed until slice 762 added the
native reset path. Slice 762 implements cancelable reset, supported control
defaults, and ordered `formResetCallback()` reactions across top-level and
same-origin frame documents; local and content-process regressions cover
cancellation, reentrancy, callback exceptions, control-state persistence, and
reset defaults. Reset-button activation, state restoration, and complete
form-control Web IDL reflection remain profile requirements. Slice 763
implements native activation of form-associated reset buttons through semantic clicks,
JavaScript `.click()`, and same-origin frame routing. Local tests cover event
cancellation, form-owner changes, and no submit/validation/navigation.
Process-backed keyboard-generated button activation is implemented in
[slice 764](../../internal-docs/docs/plan/tasks/native-engine-browser-764.md), with inline/local parity in
[slice 765](../../internal-docs/docs/plan/tasks/native-engine-browser-765.md). Together these bounded slices
cover Enter/Space phases, cancellation, reset and submit defaults, and native
button target eligibility across Glass action paths. Slice 765's local form
navigation evidence uses configured `fixture://` URLs and the existing
`NativeResourceLoader` form-action policy; it does not establish external
HTTP(S) navigation or full keyboard conformance. See the
[slice 762](../../internal-docs/docs/plan/tasks/native-engine-browser-762.md) and
[slice 763](../../internal-docs/docs/plan/tasks/native-engine-browser-763.md) contracts.
Slice 766 implements Enter activation for focused native `<a href>` hyperlinks
through the existing click and navigation owners in local, process-backed, and
same-origin frame paths. Regressions cover cancellation, live post-click
`href`, event order, and Space non-activation. The profile remains unsatisfied
for link modifier gestures, image-map areas, complete keyboard conformance, and
the broader Core Web Profile; see the [slice 766 task](../../internal-docs/docs/plan/tasks/native-engine-browser-766.md).
Slice 767 verifies that Enter activation preserves native hyperlink default
actions: local and process-backed `_blank` links keep the opener active and
create an opener-owned target, canceled clicks suppress that target, and
download links retain their suggested filename and bytes without navigating
the opener. Target initialization runs in a separate Tokio task so popup
layout does not inherit the initiating action's stack. See the
[slice 767 task](../../internal-docs/docs/plan/tasks/native-engine-browser-767.md). Modifier gestures,
image-map areas, and complete keyboard conformance remain open.

For primary-button hyperlink activation, GCWP adopts a Glass-owned modifier
convention: Control, Meta, or Shift requests one new background browsing
context; the initiating context remains selected. This is a product-level
mapping, not a requirement of the HTML hyperlink algorithm. The click event
must expose the caller's Alt/Control/Meta/Shift state before default handling,
and canceling that event suppresses context creation. Existing `download`
attribute behavior and URL/security policy take precedence. Alt alone does not
implicitly download an arbitrary link. Because Glass exposes browsing contexts
rather than desktop windows/tabs, Shift uses the same background-target model
as Control and Meta. Right/middle-button gestures remain outside this slice.
Slice 770 implements the modifier-aware action path across local,
process-backed, and same-origin-frame behavior; focused local tests pass. See
[`native-engine-browser-770`](../../internal-docs/docs/plan/tasks/native-engine-browser-770.md) for exact
evidence. This is not complete pointer-input conformance.

Slice 771 brings client-side `<img usemap>` regions into native point hit
testing and link activation. Map association, normalized shape geometry,
topmost-area selection, click cancellation, live link defaults, downloads,
background targets, and `alt`-derived accessible names follow the existing
document and navigation owners across local, HTTP(S) content-process, and
same-origin-frame paths; see
[`native-engine-browser-771`](../../internal-docs/docs/plan/tasks/native-engine-browser-771.md). Complete
area keyboard, WPT, platform, and remote-CI conformance remain open.

Slice 772 completes linked image-map sequential focus and Enter activation
through per-image DOM focus anchors and the ordinary cancelable area-click/
link-default path. Local, HTTP(S) content-process, and same-origin-frame
evidence is tracked in
[`native-engine-browser-772`](../../internal-docs/docs/plan/tasks/native-engine-browser-772.md). Complete
focus-chain, keyboard, WPT, platform, and remote-CI conformance remain open.

Slice 773 extends the current light-DOM focus scope to rendered elements with
valid explicit `tabindex`, regardless of interactive semantic role. Positive
values precede natural order; negative values permit programmatic focus but
remain outside sequential navigation. Supported native disabled controls and
non-rendered targets stay excluded, and image-map areas keep their image-anchor
path. Local, HTTP(S) content-process, and same-origin-frame evidence is tracked
in [`native-engine-browser-773`](../../internal-docs/docs/plan/tasks/native-engine-browser-773.md). This does
not complete focus-chain, shadow-DOM, inertness, keyboard, WPT, platform, or
remote-CI conformance.

Slice 774 adds `tabIndex` getter/setter reflection to the native element
projection. Explicit signed-long values are read from `tabindex`; absent,
invalid, and out-of-range values use the element-specific HTML default. The
setter converts to Web IDL `long` and writes through the existing live
attribute-mutation path. Local, HTTP(S) content-process, and same-origin-frame
evidence is in [`native-engine-browser-774`](../../internal-docs/docs/plan/tasks/native-engine-browser-774.md).
Full focus navigation and Web IDL conformance remain open.

Slice 768 implements the bounded keyboard-input contract: unmodified
Space on a focused, enabled native checkbox or radio synthesizes click
activation on keyup through the shared checkable-control owner. It covers
cancellation-safe checked state, checkbox indeterminateness clearing, radio
non-toggle/group semantics, and bubbling input/change effects for accepted
activation across local, process-backed, and same-origin-frame paths. The
scoped package check passed; the task records the focused test setup correction
and exact rerun alongside the initial group results. See the
[slice 768 task](../../internal-docs/docs/plan/tasks/native-engine-browser-768.md). This remains a narrow
checkpoint, not complete keyboard or form conformance.

For native radio inputs, the profile adopts the WAI-ARIA Authoring Practices
radio-group keyboard convention: Right/Down select the next enabled member,
Left/Up select the previous member, focus follows selection, and navigation
wraps within the HTML radio group. A canceled keydown suppresses the default;
actual selection changes emit bubbling `input` then `change`. This is an
explicit Glass profile choice because the HTML Standard defines radio groups
and activation events but not directional-key mapping. Slice 769 implements
this behavior through the shared key-default owner across local,
process-backed, and same-origin-frame routes. It does not cover
toolbar-specific or ARIA-authored radio widgets; see
[slice 769](../../internal-docs/docs/plan/tasks/native-engine-browser-769.md).
Slice 764 implements keyboard activation for focused native button controls
in process-backed network documents: Enter activates on keydown and Space on
keyup after an uncanceled keydown. The shared click/default path handles reset
and submit controls in top-level and same-origin child Documents. Slice 765
adds matching in-process/local action routing and fixture-backed form
navigation evidence. Exact process-backed and local boundaries are recorded
in the [slice 764 task](../../internal-docs/docs/plan/tasks/native-engine-browser-764.md) and
[slice 765 task](../../internal-docs/docs/plan/tasks/native-engine-browser-765.md).
### Synchronous JavaScript dialog contract

The native page realm implements the HTML Standard's modal user-prompt
behavior for `alert()`, `confirm()`, and `prompt()`:

- `alert()` blocks the invoking script until accepted, then returns `undefined`;
  its no-argument overload uses the empty message, while
  `alert(undefined)` and `alert(null)` convert to `"undefined"` and `"null"`.
  Dialog text normalizes line endings and is byte-bounded before IPC.
- `confirm(message)` blocks the invoking script and returns `true` on accept
  or `false` on dismiss.
- `prompt(message, defaultValue)` blocks the invoking script and returns the
  accepted response string (initially `defaultValue`) or `null` on dismiss.
- A pending modal pauses subsequent page-script execution and task/microtask
  progress for that page. It does not block the Glass control plane: callers
  can inspect and resolve the exact pending dialog while the original browser
  operation remains pending. The script resumes once, in place; replaying it
  from the beginning or returning placeholder `false`/`null` values is not
  equivalent.
- Rust embedders opt into this blocking path with an explicit modal-enabled
  native-session constructor and a cloneable dialog controller. The controller
  reads and resolves a target/frame-owned dialog by its exact identity without
  acquiring the serialized page-operation lock. Ordinary native constructors
  retain the nonblocking dialog-event path when no responsive controller is
  installed; they must not strand a caller at a synchronous host callback.
- The resident Glass `BrowserService` exposes the same process-backed control
  out of band from its serialized browser command worker. `modalDialogs` is an
  explicit opt-in and remains disabled until the calling host has a responsive
  dialog surface; the default service session therefore retains nonblocking
  dialog-event behavior.
- Resolution is tied to the owning page target, frame, and current dialog
  identity. Navigation, target closure, worker failure, timeout, and explicit
  cancellation must release the suspended operation without applying a stale
  answer or committing partial state.

The method semantics follow the [HTML Standard's simple-dialog algorithms].
The profile does not replace user prompts with no-op defaults merely because a
caller selected the native backend.

[HTML Standard's simple-dialog algorithms]: https://html.spec.whatwg.org/multipage/timers-and-user-prompts.html#simple-dialogs

### Before-unload confirmation contract

Cross-document navigation, including asynchronous `BrowserSession` Back and
Forward traversal, dispatches `beforeunload` on the outgoing active Document
before `pagehide`, `unload`, replacement-resource requests, or history commit.
A canceled event (`preventDefault()` or a non-empty `returnValue`)
does not itself cancel navigation: Glass asks the user only when that Document
has sticky activation and the modal prompt is permitted. Script-created events
and `HTMLElement.click()` do not grant activation; trusted input delivered by
Glass's browser action path does. A successful document replacement resets the
new Document's activation state; a same-document navigation or dismissed
confirmation preserves the existing Document and its state.

The prompt is a `beforeunload` pending dialog with no page-controlled message
or response text. Glass presents user-agent-controlled generic copy, ignores
the page's `returnValue` text, and binds the decision to the exact dialog ID.
Accepting continues the original navigation exactly once. Dismissing leaves
the outgoing browsing-context subtree active and prevents any affected
Document's `pagehide`/`unload`, replacement requests, and history commit. If
an eligible prompt has no responsive host, navigation fails explicitly and
leaves the outgoing documents active; it must not silently accept, cancel, or
strand the owner. One navigation shares a single prompt budget across the
outgoing frame and its active descendants. A canceled event with no sticky
activation, with sandboxed modals, or after a prompt has already been shown
does not open another prompt and does not by itself cancel navigation. Every
affected `beforeunload` still runs before any affected `pagehide`/`unload`;
unload events run child-before-parent. The canonical asynchronous
`BrowserSession` history route applies this decision before loading a
cross-document target; same-document traversal remains in-place. Synchronous
`NativeEngine` history helpers must not bypass this lifecycle: local documents
run the outgoing events synchronously, failing explicitly if an activated
canceled event needs a user decision; a process-backed document must use the
asynchronous history API. A cross-document `HistoryGo` surfaced inline while
an outgoing process-backed lifecycle callback is active is rejected with a
typed re-entry error before nested traversal or history-selection mutation;
page History API commands outside outgoing lifecycle dispatch retain their
queued handling. Both history-API requirement paths preserve the active entry
and avoid loading a replacement.

For native iframe children, a `sandbox` attribute without the
ASCII-case-insensitive `allow-modals` token adds the sandboxed-modals
restriction to a newly active child Document. Changing the iframe's attribute
does not retroactively change the current Document; its next cross-document
navigation computes the replacement's restriction from the current token set
and inherited ancestor restrictions. A nested `allow-modals` token cannot
clear an inherited restriction. [Slice 743](../../internal-docs/docs/plan/tasks/native-engine-browser-743.md)
implements and locally verifies the shared-tree behavior for its specified
native navigation routes. Remote CI and cross-platform certification remain
open. This modal contract does not imply promotion of the rest of iframe
sandbox security.

The firing conditions and user-activation rule follow the [HTML Standard's
unloading-document algorithm]; the sandbox restriction follows the [iframe
sandbox token contract].

[HTML Standard's unloading-document algorithm]: https://html.spec.whatwg.org/multipage/browsing-the-web.html#unloading-documents
[iframe sandbox token contract]: https://html.spec.whatwg.org/multipage/iframe-embed-object.html#attr-iframe-sandbox

### Dynamic module loading contract

- Every `ImportCall`, including a literal specifier, resolves only when the
  call executes; module-graph discovery must not issue a speculative dynamic
  target request. Literal and runtime-valued specifiers use the same bounded
  host fetch queue.
- `ImportCall` options follow ECMAScript `EvaluateImportCall` ordering:
  evaluate the specifier expression and then the options expression; convert
  the specifier to a string; read `options.with`; enumerate its own enumerable
  string keys and read their values; then validate supported attributes. This
  profile supports the `type` attribute with value `json` and the default
  JavaScript type. Invalid options, getter/conversion errors, unknown keys,
  non-string values, and unsupported module types reject before fetching.
- Module identity is the resolved request URL plus type. A JavaScript import
  and JSON import of the same URL do not alias; redirects retain the request
  key while JavaScript descendants use the final response URL.
- A Document applies its import map using the active script's URL as referrer,
  then fetches the module asynchronously through the document's security and
  resource policies. Request URLs retain module identity; final response URLs
  provide descendant bases.
- Module workers use their own worker module map and URL/referrer rules. A
  Document import map is never exposed as a worker capability.
- A classic script loaded by `importScripts()` keeps its own response URL as
  the active-script base for `import()`. A redirected imported script resolves
  relative module specifiers from its final response URL, not the Worker entry
  URL; the host uses the owning Worker module loader and no Document import
  map.
- In a `ServiceWorkerGlobalScope`, dynamic `import()` rejects with a
  `TypeError` under the HTML Standard's `HostLoadImportedModule` algorithm.
  This applies to classic entry scripts and classic sources loaded through
  `importScripts()`, and to module entry scripts and their static dependencies.
  A dynamic-import target must not be fetched or speculatively prefetched;
  static `importScripts()` dependencies and static module imports remain
  supported.
- A rooted-file Document resolves runtime-valued imports using the active
  script/module referrer and current Document import map, then admits only
  configured-root `file:` resources through the local module loader. Loaded
  modules retain request-URL identity and response-URL descendant bases;
  missing, unsupported, and out-of-root targets reject the original import
  promise without escaping the file root or entering network transport.
- Slice 722 installs parser-sourced CSP meta policies for rooted-file
  Documents before their local subresources load. `script-src-elem`,
  `script-src`, and `default-src` govern inline scripts, classic/module roots,
  static dependencies, and invoked dynamic imports. This file profile binds
  `'self'` to the most-specific admitted file root; an explicit `file:` source
  cannot bypass root admission. Denied script bytes are rejected before read.
  Other file resource classes, report-only file policies, and full CSP
  conformance remain open. Slice 725 implements runtime meta insertion: its
  runtime callback captures a connected head policy before a later
  same-evaluation inline script, and the document ledger applies it to later
  resource checks. See
  [task 722](../../internal-docs/docs/plan/tasks/native-engine-browser-722.md).
- Slice 723 extends that file-document contract to initial and dynamic
  external stylesheet links and recursive local CSS imports. It applies the
  style-source fallback, same-root `'self'`, link nonce metadata, and pre-read
  rejection. Focused loader and process-backed tests plus the existing local
  stylesheet regressions pass. Inline style sources were a separate gap at the
  end of slice 723 and are now covered by slice 724; other file resource
  classes remain separate. See [task 723](../../internal-docs/docs/plan/tasks/native-engine-browser-723.md).
- Rooted-file inline style enforcement uses separate `style-src-elem` and
  `style-src-attr` fallback chains, each falling back through `style-src` to
  `default-src`. Element nonces/hashes and attribute `'unsafe-hashes'` follow
  the shared CSP source matcher; a nonce never authorizes a style attribute.
  The policy applies to parser-created styles and committed runtime mutations,
  and remains conjunctive across policies. Slice 724 implements this contract;
  changed style blocks rebuild from authorized sources. Dynamic CSP meta
  insertion and report-only file policies remain separate; see
  [task 724](../../internal-docs/docs/plan/tasks/native-engine-browser-724.md).
- For rooted-file Documents, runtime `Content-Security-Policy` meta elements
  connected under `head` append their captured `content` policy to the active
  policy container. Subsequent content checks use the additional conjunctive
  policy; changing or removing the meta element cannot relax it. Meta elements
  outside `head` are ignored. Slice 725 wires this contract into the direct
  local-document mutation path; report-only file policies and complete CSP
  conformance remain open. See [task 725](../../internal-docs/docs/plan/tasks/native-engine-browser-725.md).
- For rooted-file Documents, `img-src`, `font-src`, and `media-src` govern
  file-backed image, font, and media subresources, respectively, with
  `default-src` fallback. `'self'` is scoped to the Document's
  most-specific configured root; explicit file sources remain bounded by
  configured-root admission. Runtime-inserted policies apply before later
  resource bytes are read. Slice 726 implements and tests these file-resource
  checks, including same-evaluation runtime policy delivery; other resource
  classes, file-origin data/blob policy, report-only file policies, and
  complete CSP conformance remain open. See
  [task 726](../../internal-docs/docs/plan/tasks/native-engine-browser-726.md).
- Slice 727 implements and tests the rooted-file contract for embedded frame
  navigations.
  The current enforced policy container is checked before selecting the child
  document URL; `frame-src` falls back through `child-src` to `default-src`,
  policies remain conjunctive, and `'self'` means a file admitted by the
  Document's most-specific configured root. Explicit file sources remain
  subject to configured-root admission. Runtime-added head policies govern
  frames created after capture; a denied frame follows the existing
  `about:blank` blocked-frame behavior, while an explicit `about:blank` frame
  remains an allowed initial empty document ([WPT coverage][wpt-about-blank]).
  This slice does not claim report-only file policy or complete CSP
  conformance. See
  [task 727](../../internal-docs/docs/plan/tasks/native-engine-browser-727.md).
- Local implementation evidence: slices 713–717 cover runtime-valued imports
  in page classic/module scripts, dedicated classic/module Workers, and
  classic/module SharedWorkers, including nested computed imports through their
  host fetch queues. Slice 715 also covers rejection and connected-port
  settlement. Slice 716 covers computed imports in statically preloaded
  classic `importScripts()` dependencies against their final response URLs,
  including nested imports, dedicated/shared settlement, and local fixtures.
  Slice 717 covers initial rooted-file classic/module scripts, dynamically
  attached classic/module scripts, an installed Document import map, nested
  imports, duplicate module identity, and out-of-root rejection. Rooted-file
  parser-sourced import-map initialization is implemented in slice 718: maps
  are registered in parser order and govern mapped static and runtime imports
  through the rooted loader; the focused fixture covers later mappings,
  conflict preservation, malformed-map isolation, nested modules, and
  out-of-root rejection. Slice 719 enforces Service Worker dynamic-import
  rejection for classic entry/importScripts sources and module
  entry/static-dependency sources. The process-backed test confirms
  `TypeError` settlement, argument evaluation, static dependency availability,
  no prefetching, no request for uncached dynamic targets, and no additional
  request when a dynamic target is already in the static module graph. Slice
  720 implements static JSON import attributes for page, Worker, Service
  Worker, and configured-root file graphs. Slice 721 implements
  invocation-driven literal and runtime-valued imports, dynamic JSON options,
  typed identity, and spec-ordered option conversion across those owners.
  Other module types and complete module scheduling remain unverified. See
  [task 713](../../internal-docs/docs/plan/tasks/native-engine-browser-713.md),
  [task 714](../../internal-docs/docs/plan/tasks/native-engine-browser-714.md),
  [task 715](../../internal-docs/docs/plan/tasks/native-engine-browser-715.md),
  [task 716](../../internal-docs/docs/plan/tasks/native-engine-browser-716.md),
  [task 717](../../internal-docs/docs/plan/tasks/native-engine-browser-717.md),
  [task 718](../../internal-docs/docs/plan/tasks/native-engine-browser-718.md), and
  [task 719](../../internal-docs/docs/plan/tasks/native-engine-browser-719.md),
  [task 720](../../internal-docs/docs/plan/tasks/native-engine-browser-720.md),
  [task 721](../../internal-docs/docs/plan/tasks/native-engine-browser-721.md), and
  [task 722](../../internal-docs/docs/plan/tasks/native-engine-browser-722.md).
- Supported dynamic-import options (`type: "json"`) and bounded nested
  imports follow the selected ECMAScript and HTML host algorithms. Unsupported
  module types reject explicitly. Promise/microtask ordering and module
  evaluation errors must remain consistent with those algorithms; a bounded
  implementation must report unsupported profile behavior rather than
  silently returning a partial namespace.

## Explicit exclusions

The following are outside `GCWP-0.1` unless a later profile revision adds them:

- Flash, NPAPI/PPAPI, obsolete plugins, browser extensions, and vendor-specific
  account services;
- proprietary DRM/Widevine and codecs whose licensing or platform contract is
  not available to Glass;
- unstable draft APIs and browser-internal privileged pages;
- OS browser chrome that belongs to Glass rather than the page engine;
- undocumented compatibility quirks that cannot be represented in a stable
  test or security contract.

An exclusion is not permission to misrender or silently skip a required
dependency. If an excluded feature is encountered, the engine must produce a
typed diagnostic, preserve origin/security invariants, and keep the rest of
the session recoverable.

## Supported platform matrix

The promotion matrix is:

| Platform | Required release target | Required evidence |
| --- | --- | --- |
| Linux | x86_64 GNU/Linux, headless software path | native-only conformance, security, package, and binary gates |
| macOS | x86_64 and arm64 where the existing release matrix supports them | native-only conformance, capture, package, and binary gates |
| Windows | x86_64 MSVC, headless/software path first | native-only conformance, process isolation, package, and binary gates |

GPU acceleration is an optimization, not a prerequisite for the first
promotion. The software/headless path must be complete and deterministic;
GPU paths must not change security or semantic behavior.

## Conformance and acceptance thresholds

The pinned WPT manifest and its revision are a later checked-in artifact under
the BE-09 conformance task. It must contain stable test IDs, platform results,
and exclusion reasons; an aggregate pass percentage alone is insufficient.

Promotion requires all of the following:

- 100% of mandatory URL, origin, security, HTML-parser, and DOM-invariant
  tests;
- at least 98% in every selected stable profile suite, with zero unexplained
  failures and no skipped test counted as a pass;
- a versioned synthetic/real-site corpus covering navigation, redirects,
  script/modules, asynchronous waits, DOM/AX, actions, frames/popups,
  storage, upload/download, dialogs, permissions, screenshots, and recovery;
- differential traces and visual/geometry results against at least one
  reference browser, with every difference classified as expected profile
  behavior, an approved exclusion, infrastructure, or a defect;
- reproducible native-only results on Linux, Windows, and macOS from clean
  release artifacts; and
- security, memory, CPU, startup, navigation, cancellation, and crash-recovery
  budgets recorded before the final promotion run.

The thresholds are fixed for `GCWP-0.1`. A failing result is fixed, explicitly
excluded through a profile revision, or a release blocker; it is never hidden
by changing the threshold after the run.

## Performance and resource budgets

BE-00 establishes measurement rules; BE-09 records hardware-specific baselines
and promotion results. Every benchmark reports cold and warm native startup,
time to first DOM, time to interactive for the corpus, screenshot latency,
steady-state RSS, peak RSS, CPU time, cancellation latency, and target growth.

The first promotion target is:

- no unbounded memory growth across a repeated corpus run;
- cancellation and close complete within the declared operation timeout and
  leave no child process or socket behind;
- native warm navigation and capture remain within 2x the Chromium reference
  for the same synthetic corpus, unless a profile record explains the cost;
- native steady-state RSS remains within 1.5x the reference for the same
  scenario, with content-process and browser-process usage reported
  separately; and
- build configuration remains stable, with no routine `cargo clean` or
  target-wide rebuild used to obtain a result.

These are promotion budgets, not current implementation claims.

## Security boundary

Before promotion, page content is treated as hostile. The design must provide
an out-of-process content boundary, OS-appropriate sandboxing, origin/site
isolation, permission mediation, bounded IPC, resource quotas, crash
containment, and redacted diagnostics. Network credentials, cookies, page
secrets, evaluated source, and downloaded content must not enter ordinary logs.

The in-process local engine is retained for development and deterministic unit
tests only. It cannot satisfy `runtime` or `network-origin` production gates by
itself. Linux content workers now require Bubblewrap 0.8 or later and disable
and assert against nested user-namespace creation; this is defense in depth,
not complete OS sandboxing or a production security certification.

## Revision policy

`GCWP-0.1` is immutable once the first conformance run begins. A profile
revision must:

1. add a new profile identifier;
2. record added, removed, or reclassified capabilities and exclusions;
3. update the WPT manifest and real-site corpus;
4. preserve old conformance evidence as historical; and
5. update issue #40, the architecture doc, the task records, and user-facing
   capability documentation in one change.

No implementation slice may claim browser completeness by changing this
profile retroactively.
