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
only loads `about:blank`, `data:` URLs, or registered fixtures does not
satisfy this contract.

## Non-negotiable contract

When the native backend is selected, it must:

1. navigate ordinary external HTTP(S) pages without launching Chromium,
   connecting to CDP, using a remote browser, or silently switching backend;
2. expose the declared web-platform behavior through one Glass-owned lifecycle,
   origin, document, script, style, layout, render, input, storage, and
   accessibility model;
3. implement every normal Glass operation mapped to this profile, including
   CLI, `BrowserSession`, MCP, and TUI paths. In particular:

   - the public Rust `glass_browser::BrowserSession` constructor must create
     the native backend directly, while `CdpBrowserSession` remains the
     explicit Chromium migration API;
   - the native session must expose revisioned semantic observation, page and
     frame topology, history traversal, reload, recovery, and stop-loading;
   - stop-loading must cancel an active process-backed navigation without
     committing its pending document or changing the committed revision;
   - the persistent owner must serialize state-writing operations and reject
     unrelated work as busy while a navigation is active; and
   - unsupported operations on non-native sessions must return typed errors
     without switching transports.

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
| `runtime` | browser and content runtime | process lifecycle, IPC, cancellation, event-loop ordering, workers, quotas, crash recovery, and deterministic traces | lifecycle, cancellation, hostile-content, timeout, and restart tests on every supported OS |
| `network-origin` | network and security layer | URLs, HTTP(S), TLS, redirects, MIME and charset handling, cache, cookies, origins, CORS, CSP, Subresource Integrity, mixed content, referrer policy, selected worker-network APIs, and permissions | mandatory security and URL tests, selected Fetch WPT, differential request traces, and no cross-origin leaks |
| `html-dom` | document platform | standards HTML parsing, DOM mutation, selections and ranges, events, forms, focus, shadow DOM, custom elements, frames, and document policies | HTML parser, DOM, and event WPT plus malformed-document and frame/accessibility fixtures |
| `javascript-webidl` | script and binding layer | ECMAScript realms, Web IDL bindings, promises, timers, modules and import maps, structured clone, workers, fetch/XHR, required DOM APIs, exceptions, and microtask ordering | script parity, async-ordering, module identity, worker, and binding tests |
| `css-layout` | style and geometry layer | CSS parsing, cascade, selectors, inheritance, custom properties, queries, major layout modes, overflow and scrolling, writing modes, animation, and selected fragmentation | selected CSS/layout WPT, geometry differentials, and scroll/hit-test invariants |
| `rendering` | paint and compositor | fonts, images, SVG, canvas, media resources, paint, clipping, transforms, filters, layers, compositing, hit testing, capture surfaces, screenshots, and selected print behavior | deterministic visual corpus, pixel and geometry diffs, and capture repeatability |
| `contexts-input` | browser primitives | browsing contexts, frames, popups, history, keyboard, pointer, touch, IME, selection, drag and drop, clipboard, file chooser, uploads, downloads, dialogs, prompts, and permissions | native-only Glass workflows and recovery tests |
| `storage` | durable web state | profile isolation, cookies, cache, session and local storage, selected IndexedDB-class storage, service-worker state, downloads, deletion, and eviction | restart, persistence, isolation, and cleanup tests with no cross-profile leakage |
| `accessibility` | semantic and assistive surface | roles, states, properties, names, descriptions, focus, actions, and incremental updates for the declared DOM and layout surface | accessibility-tree fixtures and action/focus tests |
| `glass-integration` | public Glass contract | stable backend capabilities, navigation, targets, evidence, actions, input, script evaluation, waits, capture, contexts, storage, downloads, prompts, and CLI/MCP/TUI parity | all normal operations pass in native-only mode with no hidden CDP process or socket |

### Implementation evidence

Task-level implementation evidence lives in the internal task records. This public
profile states required behavior, ownership, limits, and promotion boundaries. It does not record task execution history.

### Parent-owned network, cookie, and storage authority

The parent browser backend is the only cookie authority for a browser context.
It matches request cookies, accepts or rejects `Set-Cookie`, persists approved
changes, and publishes shared-profile updates. Content processes and worker
realms never own a cookie jar or write durable cookie state.

Script receives only a URL-scoped, non-HttpOnly `document.cookie` projection.
Setter lines return to the parent for validation. Child-initiated HTTP(S)
requests use the parent request broker, and the parent applies the credentials
mode at every redirect hop. If the broker is unavailable, the request fails;
the child must not retry through a local loader. Raw `Cookie` and
`Set-Cookie` headers, HttpOnly values, complete cookie jars, and cookie-bearing
profile files must not cross into the child.

The same authority covers page, frame, dedicated-worker, shared-worker, and
service-worker network paths. Fetch, XHR, EventSource, WebSocket, worker
scripts, module graphs, stylesheets, fonts, images, media, and service-worker
registration or interception use parent-mediated loading when they belong to
the declared profile. Request classes outside that coverage fail closed until
they are brokered. Buffered upload paths must state their body and
backpressure limits explicitly.

Sessions that share an explicit profile merge accepted cookie changes under
the profile lock. Live peers consume bounded journal records at operation
boundaries and refresh only the affected script-visible projection. Journal
application does not write the durable profile again.

### Resource loading and document behavior

The parent owns network resource lifecycle and policy enforcement. Image
preloads, video posters, stylesheets, fonts, scripts, frames, media, and other
declared subresources resolve against the correct document base URL and use
the appropriate destination, CSP, credentials, referrer, and response-cookie
rules. Unsupported preload metadata, malformed resource attributes, and
request classes outside the bounded contract produce typed failures or bounded
diagnostics rather than silent fallback.

Document-local resources keep their configured authority. Rooted file
documents use only explicitly allowed filesystem roots. Fixture, `data:`, and
`about:blank` documents do not acquire network authority. Resource loading
must preserve origin, mixed-content, credential, CSP, and response-cookie
boundaries across redirects and process isolation.

### Workers, Fetch, XHR, EventSource, and WebSocket

Fetch credentials follow the owning request: `omit` sends no credentials,
`same-origin` credentials apply only to same-origin URLs, and `include` applies
the parent cookie policy where CORS permits it. The decision is made again for
each redirect hop. XHR uses `same-origin` unless `withCredentials` is true, in
which case it uses `include`; this does not suppress cookies on same-origin
requests.

EventSource, WebSocket, direct worker Fetch, service-worker message-event
Fetch, and browser-owned SharedWorker requests use the same parent-owned
cookie, CORS, redirect, and cancellation rules. The parent applies eligible
response cookies before deciding whether a response may be exposed to script.
A credentialed CORS failure can therefore affect later authorized requests
without exposing the cookie or response headers to the child.

Service-worker navigation preload exposes the standard enable, disable,
header-value, and state operations through one stable manager per registration.
Preload startup, cancellation, response races, and navigation FetchEvent use
the exact captured document owner. A worker without an active registration
rejects state-changing operations as specified; unsupported scheduling or
browser-wide preload behavior remains outside the baseline.

Referrer policy comes from the document policy container when a request does
not override it. Response `Referrer-Policy` headers use the last recognized
token, ignore unknown tokens, and retain the default when no recognized token
is present. Request construction must not leak a privileged referrer across
the parent/child boundary.

### DOM, focus, activation, and dialogs

The focus baseline includes explicit `tabindex` behavior within the current
light-DOM scope. Positive values sort before natural order, ties and zero use
tree order, and negative values are programmatically focusable but outside
sequential navigation. Disabled supported controls and non-rendered targets
are excluded. Native image-map areas use their image-anchor focus model, and
`tabIndex` reflection follows Web IDL signed-long conversion.

Keyboard activation follows the declared control contract. Space activates a
focused enabled checkbox or radio on keyup through the shared activation path.
Radio groups use the WAI-ARIA directional-key convention adopted by this
profile: Right/Down move forward, Left/Up move backward, focus follows
selection, and navigation wraps within the HTML radio group. Cancellation and
input/change event ordering remain part of the contract.

Cross-document navigation dispatches `beforeunload` before `pagehide`,
`unload`, replacement-resource requests, or history commit. A canceled event
does not itself cancel navigation. Glass asks the user only when the outgoing
document has sticky activation and the modal prompt is permitted. Trusted
browser input can establish activation; script-created events and
`HTMLElement.click()` cannot. Sandboxed frames without the required modal
permission fail closed.

### XHR document responses and parsing

For a window XHR with response type `document`, only HTML or XML final MIME
types produce a response `Document`. HTML uses the HTML parser with scripting
disabled; XML uses the XML parser and returns null for well-formedness or
encoding failures. Response documents do not load referenced resources or
apply XSLT. Encoding selection follows the XHR and Encoding Standard rules,
including BOM precedence, bounded meta prescan, valid WHATWG labels, and the
UTF-8 fallback.

Template contents remain separate inert `DocumentFragment` nodes in response
documents, live documents, cloning, and frame projections. Parser and mutation
failures must not publish partial trees.

### Dynamic modules and rooted files

Every `ImportCall` resolves when the call executes. Module-graph discovery
must not fetch a speculative dynamic target. Literal and runtime-valued
specifiers use the same bounded host fetch queue. Options follow the
ECMAScript evaluation order; this profile supports the default JavaScript type
and `type: "json"`. Invalid options, unknown types, getter failures, and
conversion failures reject the import without network access.

Document import maps remain document-scoped. Worker module graphs resolve
from the worker URL and referrer rather than the document map. Rooted-file
scripts and module graphs resolve inside configured roots, enforce CSP and
MIME rules, and reject out-of-root or otherwise unauthorized targets. File
documents use parser-sourced CSP policies consistently for initial and dynamic
resource loads.

## Explicit exclusions

The following are outside `GCWP-0.1` unless a later profile revision adds
them:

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
promotion. The software/headless path must be complete and deterministic; GPU
paths must not change security or semantic behavior.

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
secrets, evaluated source, and downloaded content must not enter ordinary
logs.

The portions of the current implementation that still run in process cannot
satisfy the `runtime` or `network-origin` production gates by themselves.
Linux content workers require a Bubblewrap build exposing `--disable-userns`
and `--assert-userns-disabled`; the launcher probes those capabilities and
refuses to run unsandboxed when they are absent. The worker disables and
asserts against nested user-namespace creation. This is defense in depth, not
complete OS sandboxing or a production security certification.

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
