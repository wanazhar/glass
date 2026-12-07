# Native browser engine

Status: Current reference

## Browser-complete expansion target

Issue #40 has two explicit boundaries. The completed bounded slices are the
kernel and evidence-producing foundation. The completion boundary is normal web
browsing and Glass automation without a Chromium process, a CDP endpoint, or a
silent fallback when the native backend is selected.

“Browser-complete” means complete for a versioned Glass Core Web Profile, not
an unbounded promise to implement every obsolete, proprietary, experimental,
or vendor-service feature. The profile must cover external HTTP(S) navigation,
standards HTML parsing and DOM behavior, ECMAScript execution and Web IDL
bindings, the selected stable CSS/layout profile, rendering and hit testing,
accessibility, input, frames/tabs/popups, history, storage, cookies,
downloads/uploads, prompts, permissions, and the origin/security model needed
to run hostile web content. Unsupported features outside the profile must be
typed, documented, versioned, and never silently treated as supported.

The standards and compatibility anchors are the
[WHATWG HTML Standard](https://html.spec.whatwg.org/multipage/),
[WHATWG Fetch Standard](https://fetch.spec.whatwg.org/),
[W3C CSS Snapshot](https://www.w3.org/TR/css/),
[ECMAScript](https://tc39.es/ecma262/), and the
[Web Platform Tests](https://web-platform-tests.org/). Mature Rust or isolated
system components may provide primitives, but Glass must own the browser
integration, security policy, lifecycle, observable semantics, and stable
backend contract. “From scratch” does not require reimplementing every
cryptographic primitive or JavaScript VM if doing so would make the engine
less safe or less interoperable.

The versioned implementation contract is
[`GCWP-0.1`](../plan/native-engine-browser-profile.md). New work must name the
profile capability family and milestone it advances; a bounded fixture slice
cannot claim browser-complete status by itself. The canonical Rust
`BrowserSession` exposes native page/frame topology as `list_targets`,
`create_target`, `select_target`, `close_target`, `list_frames`, and
`select_frame`; these methods use the Glass-owned registry directly. A
non-native endpoint cannot silently satisfy one by switching transports. The
parent visible-text projection omits fallback descendants of HTML `iframe` and
`frame` elements; the child document remains independently available through
the frame registry.

## Current interaction and scripting status

The native engine now implements bounded pieces of browser interaction and
script behavior in focused slices. The implemented areas include hyperlink
modifier handling, image-map hit testing and keyboard activation, sequential
and programmatic focus, `tabIndex` reflection, light-DOM inertness, focus
transition events, event-handler IDL properties, selected cancellation rules,
and dedicated-worker startup and message error handling.

These slices share the same Rust-owned document, event, and process
boundaries. Local, content-process, and same-origin-frame regressions cover
the implemented behavior. They do not establish complete focus, input, event,
worker, Web IDL, Web Platform Tests, platform, or issue #40 conformance.
Unsupported behavior must remain a typed gap rather than a silent fallback.

## Cookie authority and process boundary

The target contract is for the parent native browser backend to own the
authoritative cookie jar for each browser context and be the only component
that performs cookie matching, accepts or rejects `Set-Cookie`, mutates durable
cookie profiles, or publishes shared-profile cookie changes. The sandboxed
content process and its page and worker realms are not cookie authorities or
durable writers.

The parent exposes only a document-URL-scoped, non-HttpOnly
`document.cookie` projection to script. Cookie setter lines return to the
parent with their context, frame, document generation, and source URL so the
parent can validate the write and refresh the projection. Eligible Fetch
requests created by page or worker code, ServiceWorker message-event Fetches
delivered during a parent-owned page turn, and page/dedicated-Worker EventSource
requests go through a bounded parent broker; cookie credentials are selected
for each request and redirect hop by the parent. Dedicated Worker EventSource
carries the worker-script URL as the network initiator while its IPC stream
remains scoped to the captured page owner. For those parent-brokered requests,
cookie profiles, HttpOnly values, raw `Cookie`/`Set-Cookie` headers, and
cookie-bearing profile paths stay in the parent; broker failure is explicit and
never triggers a direct child retry. Request classes not yet covered by that
broker are rejected by the content-loader transport guard and remain
unavailable until parent-brokered.

Captured top-level navigation preload requests are correlated with their
content-operation and Fetch IDs. If the Service Worker settles its own response
first, the child cancels the parent request; the parent cancels unfinished
network work and acknowledges the cancellation. If the network response wins
that race, the child drains the exact late reply instead of treating it as a
new typed command. This keeps cancellation and response-cookie effects inside
the parent broker without making a fast Service Worker response wait for an
unused preload.

The on-disk profile is split: accepted cookies live in a parent-managed
`<profile>.cookies` sidecar, while the shared Web Storage profile has an empty
cookie field. Before launching a content worker, the parent migrates cookies
out of a legacy combined profile. The child loader neither hydrates cookies
from its storage path nor writes cookie data. Cookie import, updates, and clear
operations send only an owner-checked, URL-scoped visible projection; they do
not send full cookie profiles or change batches. The child receives the
non-cookie storage-profile path and can update Web Storage, IndexedDB,
CacheStorage, and Service Worker state there. Direct HTTP(S) attempts outside
the parent broker fail closed. The complete acceptance boundary is versioned in
the [Glass Core Web Profile](../plan/native-engine-browser-profile.md#parent-owned-network-cookie-and-storage-authority).

## HTML parser ownership

Navigation documents and HTML XHR response documents use `html5ever` and a
Glass-owned `TreeSink`; XHR parsing sets `scripting_enabled = false`. The
upstream test-only `markup5ever_rcdom` is not a production dependency. The
adapter keeps template contents in a distinct temporary fragment while tree
construction runs, then converts the result to the bounded Glass node arena.
It counts temporary nodes during parsing, rejects growth above twice the
configured Glass node cap, and enforces element depth on every attach or
reparent. The published Glass arena independently enforces its node/depth
limits, and no limit failure publishes a partial document. html5ever parse
errors become a bounded sanitized `MalformedHtml` diagnostic. Parsed quirks
mode is carried through content-process snapshots and exposed as
`document.compatMode`. XHR receives the same full-document tree construction
but is materialized as a detached read-only document; it does not enter the
page's resource, CSP, style, or script pipeline. For example, `</p>` and
`</br>` in column-group insertion mode are reprocessed through table rules,
creating foster-parented HTML `<p>`/`<br>` nodes before the table; a later
`<col>` belongs to an implied anonymous `<colgroup>`. Fragment parsing remains
context-sensitive and uses its separate html5ever fragment algorithm.

HTML fragments use the bounded html5ever context-fragment algorithm. The
synchronous JavaScript and frame projection consumes the structured parse
result; the authoritative Rust `innerHTML` commit reparses the same source
with the actual context element, including namespace and attributes. That
commit is transactional: parser, node, or depth-limit failure leaves the
previous subtree attached. Template contents remain distinct inert
`DocumentFragment` nodes across navigation documents, XHR response documents,
cloning, import, adoption, and same-origin frame projections.

The token-aware TreeSink bridge also preserves MathML `annotation-xml` as the
HTML integration boundary during `</p>` and `</br>` foreign-content breakouts.
For each matching boundary query, the adapter reports the parser-only MathML
`mtext` integration name, then immediately returns the stored `annotation-xml`
QName for subsequent decisions. This keeps the published tree aligned with the
HTML integration-point rules without making the upstream test-only DOM a
production dependency.

## Purpose and boundary

The native engine is a deterministic, headless browser-platform kernel. It
owns lifecycle, target and frame topology, local and external HTTP(S)
documents, HTML parsing, history, revisions, semantic evidence, bounded input
actions, layout, painting, hit testing, and PNG capture for its declared
profile. `glass-browser-core` contains the implementation; `glass-browser`
owns the public session API and backend integration.

The engine is not yet a general-purpose browser. Its semantic surface covers
supported controls, links, text input, selection, scrolling, and bounded
fragment navigation. Its presentation implementation covers normal-flow
layout, selected flexbox behavior, text flow and painting, colors, borders,
rounded corners, clipping, opacity, display and visibility, and a bounded set
of CSS cascade, inheritance, reset, `!important`, and `revert-layer` behavior.
The profile excludes full CSS conformance, nested scrolling, scrollbars,
browser event-loop parity, font and image fidelity, complete subresource
loading, general storage and cookie policy, platform windows, and hostile-web
security enforcement. Unsupported operations and unsupported CSS must produce
typed diagnostics or denials; they must not look identical to supported
behavior.

Chromium/CDP remains the explicit migration path for operations outside the
native profile. Firefox BiDi and Safari WebDriver remain externally managed
experimental adapters. Native selection never falls back to Chromium, and an
explicit Chromium selection never silently becomes native.

```text
BrowserBackendDispatcher
            |
            v
NativeEngineBackend       <- semantic backend profile and lifecycle adapter
            |
            v
NativeEngine              <- the only mutable page-state owner
    +-------+--------+----------------+----------+-----------+
    |       |        |                |          |           |
  DOM   history   runtime      resource loader layout    display list  raster
                    |
                scheduler
    |       |        |                |          |           |
    +--- semantic projection ---------+---- hit test --- paint commands -> RGBA
            |
            v
   bounded URL/title/text evidence
```
## Cargo and public entry points

The implementation is enabled by default in feature-enabled products through
the `native-engine` feature:

```console
cargo check -p glass-browser --locked
cargo test -p glass-browser --test native_engine --locked
cargo check -p glass-browser --no-default-features --locked
```

The `native-engine` feature enables the JavaScript runtime and other native
engine dependencies through `glass-browser-core`. An explicit
`--no-default-features` check builds the browser package without that runtime.
It does not change the package's default. The public construction path is:

```rust,no_run
use glass_browser::browser::native_engine::NativeEngineConfig;
use glass_browser::{BackendFactory, NativeEngineBackend};

# fn run() -> Result<(), Box<dyn std::error::Error>> {
let config = NativeEngineConfig::default();
let backend = BackendFactory::native(config)?;
assert_eq!(backend.profile().identity.backend_id, "native-engine");
# Ok(())
# }
```

The explicit Rust engine owner also exposes the CSS audit signal:

```rust,no_run
use glass_browser::browser::native_engine::{NativeEngine, NativeEngineConfig};

# fn run() -> Result<(), Box<dyn std::error::Error>> {
let mut engine = NativeEngine::new(NativeEngineConfig::default())?;
engine.initialize()?;
let diagnostics = engine.diagnostics()?;
assert!(diagnostics.revision >= 1);
# Ok(())
# }
```

Diagnostics are bounded and read-only. They identify unsupported selector
syntax, properties, values, or malformed CSS with a source kind, bounded
offset, and sanitized detail token. They do not echo raw CSS and are not part
of stable `BrowserBackend` evidence, CLI, or MCP capabilities.

`NativeEngineBackend` implements the existing `BrowserBackend` contract. Its
internal DOM, node IDs, scheduler tasks, resource records, and future layout
types never cross the transport-neutral backend boundary.

When the feature is enabled, `BrowserRuntimeSession::connect_native` is the
explicit user-facing Rust session constructor. It accepts a
`NativeEngineConfig`, initializes one native backend, and never interprets a
network endpoint. Its revision-aware navigation and action methods serialize
the observation guard with the mutation dispatch. The native runtime is not
selected by omission or automatic backend ranking.

The same feature exposes `--browser-runtime native` in the one-shot CLI. The
CLI constructs the default configuration, so it accepts `about:blank`, bounded
percent-decoded or standard padded-base64 `data:text/html`, and validated
external HTTP(S) navigation through the native content process. Rust callers
can still register bounded `fixture://` documents through `NativeEngineConfig`;
fixture registration is not a CLI file-loading capability. Native CLI commands
include revision-guarded navigate,
click, type, clear, check, uncheck, select, key, key-down, key-up, shortcut,
scroll, text, observe, targets, DOM, evaluate, PNG screenshot, and bounded
anchor-download operations, with semantic locators instead of CSS selectors.
Endpoint access, external subresource/lifecycle streams, profiles, full
storage, prompt continuation, and TUI parity remain bounded or unsupported;
native MCP routes supported operations through the same session boundary.

## Configuration and limits

`NativeEngineConfig` contains an initial URL, a viewport descriptor, fixture
documents, explicitly configured `allowed_file_roots`, and
`NativeEngineLimits`. The viewport is the stable owner for
bounded layout, root scrolling, and logical paint output; it does not imply
general browser layout or painting.

Filesystem access is disabled when `allowed_file_roots` is empty. Every root
must be an absolute existing UTF-8 directory and is transferred to the
isolated content-process owner; a file URL must resolve to a regular file
under one of those roots after canonicalization. This is an allowlist for
native file resources, not a general host-filesystem capability.

The default limits are intentionally bounded:

| Resource | Default limit | Behavior at the limit |
|---|---:|---|
| source document | 1 MiB | navigation fails before state commit |
| DOM nodes | 16,384 | parsing stops and navigation fails before state commit |
| open DOM depth | 128 | parse fails before state commit |
| visible text | 16 KiB | evidence is marked incomplete |
| history entries | 64 | oldest entry is evicted deterministically; each entry retains one root point and its bounded non-zero nested scroll map |
| queued scheduler tasks | 256 | scheduling fails explicitly |
| registered fixtures | 32 | configuration fails explicitly |
| retained CSS diagnostics | 256 | later diagnostics are dropped and `truncated` is set |

All configured URLs and fixture bodies are validated before engine startup.
Limits are configuration errors, not silent truncation, except for the
document's explicitly bounded evidence projection.

## Resource model

The current resource boundary supports:

- `about:blank`, which loads an empty document;
- `data:text/html,...` with UTF-8 percent-decoded HTML;
- `data:text/html;base64,...` with standard padded RFC 4648 base64 decoding to
  UTF-8 HTML; and
- exact `fixture://...` URLs registered in `NativeEngineConfig`; and
- explicitly rooted `file://` HTML documents, with bounded HTML decoding,
  relative file URL resolution, and local media metadata admission; and
- HTTP(S) HTML documents through the asynchronous native navigation path,
  with an eight-redirect limit, a 30-second request timeout, configured
  document-size enforcement, HTML MIME validation, bounded charset decoding,
  process-owned session cookies, and a bounded in-memory document cache.

Custom schemes, file paths outside the configured roots, network-to-file media,
and resource candidates denied by the shared credential/mixed-content policy
fail closed. The loader has private CSP
directive-family and CORS authorization primitives. The content process now
routes bounded stylesheets, scripts/modules, images, frames, dedicated
workers, Fetch/XHR, WebSocket/EventSource, and service-worker registration,
lifecycle, navigation, and Fetch interception through their native owners.
Permissions, full HTTP cache freshness, durable service-worker caches, and
cross-origin request classes outside the declared policy remain outside this
boundary. Media, fonts, and browser-wide import/discovery parity remain
separate resource work; the explicit request paths retain their own limits.
Linux content workers require Bubblewrap 0.8 or later and disable/assert
against nested user-namespace creation. This is defense in depth, not a claim
of complete Linux isolation or a security certification.
A raw fragment is
removed for resource lookup and decoding but is retained in the successful navigation URL;
percent-encoded fragment markers remain payload data. Local resources have an
opaque origin; HTTP(S) resources have a normalized tuple origin. This boundary
is not a hostile-content security boundary until the runtime/process and
network-security workstreams are complete.

## Lifecycle and state ownership

The state machine is terminal after close:

```text
New --initialize--> Running --close--> Closed
 |                    |
 +-- invalid ----------+-- navigation/evidence require Running
```

Initialization loads the configured initial URL and creates revision `1`.
Each successful navigation parses into a new document before mutating engine
state, then commits one monotonic revision and one history entry. Failed URL,
resource, parse, or limit checks leave the previous document, URL, revision,
and history unchanged. Close is explicit; a closed engine cannot be reopened.

One fixed context ID, `native-context`, is exposed. The current lifecycle and
context slice has no popups, frames, workers, or background contexts.

The DOM is an arena of generational `NodeId` values. A navigation constructs a
new document generation, so a node identity from an earlier document cannot be
mistaken for a current node. Public native semantic references additionally
carry the current revision (`ref=r<revision>:n<node-index>`); a reference from
before any navigation or mutation is rejected as detached.

Same-document fragment navigation changes the URL, revision, and history
cursor while retaining the current document generation and derived layout,
control state, and bounded root-scroll state. If the fragment's bounded
percent-decoded UTF-8 value identifies one visible exact `id`, the root
viewport is positioned at that element's clamped document-space top; missing,
empty, malformed, invalid-UTF-8, hidden, duplicate, and non-layout targets
preserve the current offset. Explicit Rust back/forward traversal moves
the bounded history cursor; different-resource entries are parsed before
commit, while same-resource fragment entries reuse the current document and
restore the target history entry's saved root offset.

Semantic anchor clicks use the existing action path as one bounded default
action. Fragment-only hrefs resolve against the current resource; fixture
relative links use the registered fixture host; and HTTP(S) links in an
HTTP(S) document use the asynchronous content-process navigation owner with
bounded request accounting. An allowed link click remains in the current
content-process event path until cancellation is known. An anchor with a
`download` attribute queues a parent-owned cross-origin HTTP(S) transfer
instead of navigating, and the explicit runtime download operation owns the
authorized file write. Relative links from about:blank/data URLs, credentials,
unsupported schemes, and other invalid destinations fail before mutation.
Empty hrefs remain click-only. Successful non-download link activation commits
the existing same-document or parse-before-commit different-resource path.

The scheduler owns a deterministic logical clock and bounded ordered task
queue. It commits navigation in a reproducible order. Interaction mutation is
synchronous and single-owner; the scheduler does not spawn threads, sleep, or
execute arbitrary callbacks.

## Semantic DOM, interaction, presentation, and runtime

`NativeDocument::semantic_nodes` projects supported roles and bounded names in
source order. Supported roles include buttons, links with `href`, text inputs,
textareas, checkboxes, radios, selects, options, and headings. Accessible names
come from `aria-label`, `aria-labelledby`, associated labels, and visible text,
in that order where applicable.

The parser keeps `script` and `style` content as raw text and `title` and
`textarea` content as RCDATA. Markup inside those elements cannot create
semantic descendants. Unterminated content is consumed to the document limit;
this containment behavior is not an HTML5 conformance claim.

CSS processing is deliberately narrow. The engine reads bounded `style`
elements and inline `style` attributes, matches bounded descendant selectors,
and cascades the supported properties by specificity, source order, inline
precedence, importance, inheritance, reset, and layer rollback where those
rules are implemented. Unsupported selectors and declarations produce bounded
diagnostics rather than silently matching supported behavior. Direct-child,
sibling, pseudo, functional, namespace, and other selector forms remain
unsupported.

Layout uses deterministic integer-pixel normal flow. It supports the bounded
box model, selected physical and logical dimensions, margins, padding, borders,
rounded corners, overflow clipping, display and visibility, text flow and
wrapping, selected flexbox behavior, opacity, root scrolling, and viewport
projection. Layout is a Rust-owned derived view. Hidden boxes are excluded,
`display:contents` preserves eligible descendants, and point hit testing uses
the same document coordinates as painting.

The display list and software rasterizer produce bounded clear, fill, text,
border, image, and clip commands for the supported presentation subset. PNG,
JPEG, WebP, and PDF capture are explicit operations. These artifacts are not a
claim of physical-pixel fidelity, font shaping, anti-aliasing, complete image
support, or browser parity.

The native locator grammar accepts explicit references, IDs, roles, accessible
names, text, and points. Resolution must produce exactly one current element.
Unknown forms, missing targets, duplicates, stale references, hidden targets,
disabled controls, read-only text controls, and unsupported action roles fail
before mutation. Semantic actions may scroll a target into view; explicit point
clicks never adjust coordinates. Each accepted mutation advances the document
revision once, so callers must re-observe old references.

The scripting runtime uses bounded QuickJS realms and Rust-owned document
commands. Implemented portions include DOM mutation and reflection, event
targets, timers, module graphs, dedicated and shared workers, structured
cloning, Fetch, XHR, WebSocket, EventSource, and selected storage behavior.
These implementations pass focused local and process-backed regressions, but
they do not claim complete Web IDL, HTML parser, event-loop, service-worker,
or Web Platform Tests conformance.
## Backend capability contract

The native profile is `partial`. It declares these capability families:

| Capability | Level | Current contract |
|---|---|---|
| lifecycle | available | initialize and close one native backend explicitly |
| navigation | available | local, fixture, configured-file, and validated HTTP(S) HTML navigation with bounded scripts, forms, redirects, and selected subresources |
| contexts | available | up to 32 page targets with one explicitly selected active target |
| evidence | available | bounded URL, title, visible text, semantic projection, and revision evidence |
| action | available | semantic click/type/key/select/scroll actions, bounded form submission, point targets, and supported downloads |
| effects | available | current revision and changed signal |
| script | available | bounded QuickJS execution, modules, workers, timers, DOM mutations, and selected Fetch/XHR/WebSocket/EventSource behavior |
| capture | available | bounded PNG, JPEG, WebP, and PDF bytes through the explicit capture operation |
| storage | partial | bounded profile-backed storage and parent-owned cookie authority within the declared process boundary |

The script and worker implementations use bounded realms, owner-tagged network
requests, deterministic task turns, structured cloning, and parent-brokered
network access. They do not implement complete Web IDL, service-worker,
transferable-type, scheduling, or browser event-loop semantics. Detailed
resource, security, and conformance exclusions are part of the versioned
[Glass Core Web Profile](../plan/native-engine-browser-profile.md).

`BackendProfile` exposes these limits to callers. The dispatcher returns typed
capability denials for omitted operations. `EvidenceLevel::Deep` can return a
bounded incomplete projection; screenshot-containing evidence levels are denied
because the shared semantic evidence schema has no image payload. No operation
falls back silently to CDP, the proof backend, or another resource loader.
## Errors and recovery

### Modal JavaScript dialog continuation

Process-backed native pages can suspend at `alert`, `confirm`, and `prompt`
when a responsive host controller is enabled. The calling script publishes a
target/frame-owned pending dialog, waits at the same call site, and resumes
once with the chosen result. Task and microtask progress remain paused while
the dialog is open. Cancellation or owner failure releases the suspended
operation without committing partial navigation state.

The opt-in `BrowserRuntimeSession::connect_native_with_modal_dialogs`
constructor exposes a `NativeDialogController`. The controller inspects and
resolves an exact dialog without taking the page-operation lock. Ordinary
constructors retain the nonblocking event-queue behavior when no controller is
connected. The resident development `BrowserService`, native TUI, one-shot
CLI, standalone MCP, and persistent MCP paths can host these dialogs when
their interactive or negotiated client surface supports them.

Top-level `beforeunload` confirmation uses the same host boundary and does not
expose page-authored warning text. Local cross-document history traversal runs
the outgoing lifecycle and fails closed when a cancellation needs a user
decision; process-backed synchronous traversal uses the asynchronous history
API. In-process JavaScript modal realms, complete frame sandboxing, and
cross-platform certification remain part of the issue #40 gate.
### MCP dialog host contract

The native MCP server may enable modal dialogs only when its client
negotiates MCP `2025-11-25` and declares form-mode `elicitation` support. While
a browser tool is suspended at a page-owned dialog, Glass sends
`elicitation/create` as a request nested in that active tool operation, keeps
the original operation alive, validates the client response, and resolves the
same target/frame/dialog identity. The page operation resumes once and the
tool returns its ordinary final result. Alerts request acknowledgement,
confirms request a boolean choice, and prompts request bounded response text;
prompt values are validated against a 256-byte UTF-8 limit and are never
written to logs or included in the elicitation message. Page text is untrusted
and must be presented as page-originated. Control and bidirectional-format
characters are escaped, URL-like page text is omitted, and the user is warned
not to enter credentials, payment data, or other secrets. The source URL is not
sent to the client.

Parent-request cancellation or stdio EOF cancels any nested elicitation and
dismisses its pending page dialog through the live operation, allowing the
content-process IPC exchange to finish in order. If that exchange does not
drain within ten seconds, Glass drops the owned native session instead of
reusing a potentially desynchronized process.

A named persistent native session uses the owner's existing out-of-band
status and exact-ID dialog-control channel. The MCP caller, not the
persistent owner, owns elicitation. A client without form
elicitation receives an explicit tool error after its encountered dialog is
dismissed, so the owner cannot remain stranded. Parent cancellation also stops
an interruptible active navigation before returning.

Standalone clients that negotiate only MCP `2024-11-05` or omit form-mode
elicitation retain the non-modal event behavior. A named persistent native
session without form elicitation dismisses the encountered dialog and returns
an explicit tool error rather than waiting for input. An explicit non-native
runtime retains its selected backend behavior. Glass must never start or fall
back to Chromium/CDP to resolve a native dialog. Elicitation is issued only
while processing a client request, and decline/cancel responses map to the
HTML dialog's dismiss semantics (`confirm` returns false; `prompt` returns
null; `alert` is acknowledged). This uses the MCP
[2025-11-25 elicitation contract]; migration to the 2026-07-28 multi-round-trip
protocol is a separate compatibility gate, not implied by this host surface.

[2025-11-25 elicitation contract]: https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation

`NativeEngineError` distinguishes invalid configuration, lifecycle misuse,
unsupported resources, bounded network failures, parser failures, resource
limits, scheduler failure, target resolution/actionability failures, and
effect-query revision errors.
The backend translates those errors to the existing bounded
`BrowserBackendError` variants.

Navigation follows this transaction boundary:

```text
validate URL -> load resource -> parse new DOM -> schedule commit
      |                 |                    |              |
      +-- error: no engine mutation --------+--------------+
                                      commit revision/history/document
```

The engine never logs source HTML, evaluated input, credentials, cookies, form
values, or full documents. The bounded network slice and later scripting work
must preserve the same transaction, origin, cancellation, and redaction
boundaries.

Profile-backed storage has a separate bounded recovery boundary. The parent
engine is the only journal writer and registers a reader lease under the
profile lock. A missing or overrun lease is treated as stale-reader recovery:
the engine reloads the revisioned profile snapshot, replaces the active
storage state (preserving only the live engine's volatile session map), and
uses a typed full-state transfer for a sandboxed content worker. Event
callbacks that cannot be proven unconsumed are not replayed. Compaction drops
only complete records acknowledged by every non-stale reader lease; a live
reader that prevents the 4 MiB bound receives typed backpressure.

## Tests and promotion boundary

Native tests cover lifecycle and close behavior, local and external document
loading, navigation and fragment restoration, target and frame topology,
semantic roles and references, control state, actionability, revisions,
scrolling, hit testing, storage and cookie isolation, content-process
synchronization, dialogs, network accounting, downloads, parser containment,
selector and style handling, layout, painting, raster output, PNG capture, and
backend no-fallback behavior. Process-backed tests exercise the same contract
across local, HTTP(S) content-worker, and same-origin-frame paths where those
paths are implemented.

These tests are evidence for the declared bounded profile. They are not full
Web Platform Tests, cross-platform certification, production-security evidence,
or browser-completion proof. Promotion requires the versioned Core Web Profile,
the issue #40 gates, platform CI, security review, and conformance evidence for
the capability being promoted.
