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

### Modifier-aware hyperlink clicks

`GCWP-0.1` adopts an explicit primary-click convention for native hyperlinks:
Control, Meta, or Shift opens one background browsing context and leaves the
source selected. The click event exposes the supplied modifier flags first, so
page cancellation still suppresses the browser default. Existing `download`
attribute and navigation-policy owners remain authoritative; Alt alone never
turns an arbitrary link into a download. Glass has no desktop tab/window
surface, so Shift maps to the same background target behavior. This is a Glass
profile choice because the HTML hyperlink algorithm does not define platform
modifier gestures. Right/middle-button behavior is not covered here.

Slice 770 threads these flags through the semantic action and native click
event path, including local, process-backed, and same-origin-frame documents.
It does not claim full pointer-event conformance or complete browser input.

### Image-map hit testing and activation (slice 771)

Slice 771 implements client-side `<img usemap>` hit testing through existing
browser owners: `NativeLayoutSnapshot` supplies the displayed image box,
`NativeDocument` resolves the live map association and area geometry, and the
semantic click owner dispatches the cancelable event and processes link
defaults. Geometry is derived from the current document on each action, so
map/area mutations cannot leave stale hit targets. Earlier `<area>` elements
win overlapping hits, including non-linked areas that intercept a point.
Linked areas reuse native hyperlink, URL-policy, target/download, and
accessibility-name paths. Local, HTTP(S) content-process, and same-origin-frame
tests cover shape normalization, live attributes, cancellation, background
target creation, download filename/bytes, and accessible names. This does not
claim server-side `ismap`, complete area keyboard focus behavior, full WPT
coverage, cross-platform certification, or complete image-map conformance.

### Image-map keyboard focus and activation (slice 772)

Slice 772 adds linked image-map areas to native sequential keyboard focus. A
linked area contributes one focus anchor for each attached associated image;
positive `tabindex` values precede natural order, explicit zero participates in
natural order, and negative, dead, hidden, and empty-shape areas are skipped.
The area retains focused state while `document.activeElement` and key events
resolve to the selected image anchor. Enter dispatches a cancelable click to
the area; canceling keydown suppresses click, canceling click suppresses the
link default, and Space does not activate the area. After event listeners, the
existing owner revalidates focus and live link state before applying navigation,
target, or download behavior. Local, HTTP(S) content-process, and same-origin
frame tests cover Tab/Shift+Tab order, multiple image anchors, event targets,
cancellation, live `href`/`target`, `_blank`, download filename and bytes, and
frame navigation. Full focus-chain and keyboard conformance, WPT, platform, and
remote-CI certification remain open; see the
[slice 772 task](../../internal-docs/docs/plan/tasks/native-engine-browser-772.md).

### Explicit `tabindex` focus (slice 773)

Slice 773 extends sequential and programmatic focus to attached, rendered
elements with a valid explicit `tabindex`, independent of interactive semantic
role. Positive values sort before natural-order values; ties and zero retain
tree order. Negative values can receive programmatic focus but do not enter
Tab order. Supported native disabled controls and non-rendered targets remain
excluded; image-map areas retain their image-anchor path. Keyboard events
target the focused generic element, and Enter does not synthesize a click
without native activation behavior. Local, HTTP(S) content-process, and
same-origin-frame regressions exercise the shared behavior. This does not
establish complete focus-chain, shadow-DOM, inertness, form-associated
custom-element disabled state, keyboard, WPT, platform, or issue #40
conformance; see the
[slice 773 task](../../internal-docs/docs/plan/tasks/native-engine-browser-773.md).

### `tabIndex` reflection (slice 774)

The native element projection reflects `tabIndex` through the shared HTML
attribute owner. A valid signed-long `tabindex` value is returned directly;
missing, invalid, and out-of-range values use the HTML element-specific
default, including the first `summary` child of `details`. The setter applies
Web IDL `long` conversion and writes the canonical decimal value to the live
attribute, so native focus traversal sees property assignments after the
script turn. Local, HTTP(S) process, and same-origin-frame regressions exercise
the getter, setter, persisted attribute, and resulting focus order. This is not
complete focus or Web IDL conformance; see the
[slice 774 task](../../internal-docs/docs/plan/tasks/native-engine-browser-774.md).

### Form-associated custom-element disabled focus state (slice 775)

The custom-element lifecycle reconciler publishes its computed disabled state
through a bounded native script command. Rust retains that state in the
document node and content-process wire projection, and both Tab traversal and
programmatic focus consult it. The JavaScript focus projection also keeps a
disabled form-associated custom element from becoming locally focused before
the command reaches the Rust owner. Fieldset inheritance follows the existing
first-legend exception; ordinary custom elements remain focusable even if
their markup contains a `disabled` attribute. Local and same-origin-frame
process-backed regressions cover initialization, dynamic disable/enable, and
the command-state persistence boundary. See
[`native-engine-browser-775`](../../internal-docs/docs/plan/tasks/native-engine-browser-775.md).
This is not full focus-chain, shadow-scope, inertness, keyboard, WPT, platform,
or remote-CI conformance.

### Light-DOM inert focus (slice 776)

Native focus checks the candidate and its DOM ancestors for the no-namespace
`inert` attribute. The shared `HTMLElement.inert` property reflects that
boolean attribute, so script property writes use the normal Rust-owned
attribute command and are visible to the next sequential/programmatic focus
operation. Local JavaScript focus projections suppress event delivery before
they could optimistically focus an inert descendant; the Rust owner performs
the same check, including image-map DOM anchors. Local and HTTP(S)
same-origin-frame process-backed tests cover reflection, inherited inertness,
dynamic changes, and focus order. This is not full flattened-tree or
modal-dialog inertness, nor the pointer, editing, selection, find-in-page, or
accessibility behavior of inert subtrees. See
[`native-engine-browser-776`](../../internal-docs/docs/plan/tasks/native-engine-browser-776.md).

### Bubbling focus transition events (slice 777)

Native focus state changes produce `blur` then bubbling `focusout` for the old
target, followed by `focus` then bubbling `focusin` for the new target. The
paired events carry the opposite endpoint as `relatedTarget`; unmatched entry
or exit uses null. Direct script focus/blur, Rust-owned keyboard traversal,
content-process event delivery, and same-origin parent-frame projection use
the same event names and ordering. Focus events are projected as `FocusEvent`
instances with `UIEvent.view` and `detail`. Native keyboard transitions retain
one-event-at-a-time dispatch so listener commands are reconciled before the
next event, while the complete pair supplies relation metadata to each event.
Local, HTTP(S) child-process, and parent-projection regressions cover this
behavior. Complete focus Web IDL/reentrancy, shadow retargeting, platform
focus-chain behavior, WPT, and remote CI remain open. See
[`native-engine-browser-777`](../../internal-docs/docs/plan/tasks/native-engine-browser-777.md).

### Focus event-handler IDL properties (slice 778)

Ordinary HTML elements expose `onfocus` and `onblur` properties through the
shared native event-owner path. Handler state is keyed by that owner, so a
refreshed frame projection reads and updates the existing handler rather than
leaving a callback on an obsolete projection object. Assigning a replacement
function updates the handler in place, preserving its listener order;
assigning null removes it. The property handler receives the event's current
target as `this`. Local, process-backed, and same-origin parent-frame tests
cover these properties together with the existing native focus transitions.
The existing generic `on*` inline-content-attribute path is unchanged; this
slice does not independently establish focus-specific CSP or projection
parity. It does not remap `body`/`frameset` handlers to Window and is not a
complete `GlobalEventHandlers` implementation. See
[`native-engine-browser-778`](../../internal-docs/docs/plan/tasks/native-engine-browser-778.md).

### Window, Document, and element event-handler IDL properties (slice 780)

The current `GlobalEventHandlers` property set is inherited by ordinary HTML
elements, `Window`, and `Document`. `Window` also exposes `WindowEventHandlers`;
`Document` adds `onreadystatechange` and `onvisibilitychange`. `body` and
`frameset` expose `WindowEventHandlers`, and their IDL handler properties for
those event types plus the six Window-reflecting names (`blur`, `error`,
`focus`, `load`, `resize`, `scroll`) resolve to the owning Document's
`defaultView`. Other global event handlers on those elements remain local.
State is allocated only after assignment and keyed by the resolved event
owner, preserving replacement order, null removal, and same-origin parent
frame projection behavior. Local and process-backed tests verify the property
surfaces, initial null values, dispatch target/`this`, Window aliasing, and
element-local click handlers. The generic inline `on*` content-attribute
compiler still registers directly on its element and does not use the
body/frameset Window-target mapping. Event-source completeness, full Web IDL
conversion and legacy return behavior, content-attribute/CSP parity, WPT, and
cross-platform conformance remain open. See
[`native-engine-browser-780`](../../internal-docs/docs/plan/tasks/native-engine-browser-780.md),
[`native-engine-browser-779`](../../internal-docs/docs/plan/tasks/native-engine-browser-779.md), and
[`native-engine-browser-778`](../../internal-docs/docs/plan/tasks/native-engine-browser-778.md).

### Body and frameset inline event-handler targets (slice 781)

For event types already mapped to Window by slice 780, body/frameset inline
content attributes use the same owner-keyed event-handler value and registered
listener as the corresponding body/frameset and Window IDL properties. An
attribute update replaces the value without registering a second listener;
attribute removal deactivates the shared entry. CSP authorization is checked
against the element and exact source before installation, and a blocked value
does not replace an active routed handler. An unchanged attribute in a
refreshed host snapshot does not move the listener's order. Other element
content attributes remain on their element-owned path. Local and process-backed
tests cover aliasing, dispatch, ordering, CSP, and same-origin frame ownership.
This is not complete inline-handler compilation, remaining Window error and
`beforeunload` legacy behavior, or event conformance. See the
[`native-engine-browser-781` task](../../internal-docs/docs/plan/tasks/native-engine-browser-781.md).

### Script-error `Window.onerror` cancellation (slice 782)

Generated script-report `ErrorEvent` instances are cancelable. When an
`ErrorEvent` of type `error` reaches Window's event-handler slot, the callback
receives the legacy message/source/line/column/error arguments and `this` is
the Window; returning exactly `true` sets `defaultPrevented` and makes
`dispatchEvent()` return false. The special behavior is gated on the event
being an `ErrorEvent` at Window: a plain event named `error` uses the ordinary
event argument and a true return does not cancel. A direct regression also
checks that the special handler sets cancellation even when a synthetic
`ErrorEvent` itself is non-cancelable. Local script-error tests cover actual
uncaught script reports, body/Window aliasing, and continued document loading.
General script-error reporting policy, cross-origin muted errors,
callback-exception reporting, and `onbeforeunload` remain outside this bounded
change. See the
[`native-engine-browser-782` task](../../internal-docs/docs/plan/tasks/native-engine-browser-782.md).

### Ordinary event-handler `false` cancellation (slice 783)

Ordinary `EventHandler` callbacks installed through the shared DOM IDL slots
and HTML content attributes now set the event's canceled state when they
return exactly `false`, independently of the event's `cancelable` flag. Thus
`defaultPrevented` is true and `dispatchEvent()` returns false even for a
non-cancelable event. Later listeners still run and observe the canceled
state. This preserves slice 782's special Window `onerror` return-`true` path
and the existing separate `onbeforeunload` path. Worker, XHR, WebSocket, and
EventSource-specific dispatch wrappers are not changed. Local regression
coverage exercises IDL and content-attribute handlers, non-cancelable events,
continued listeners, non-false returns, and the Window error exception. See
the [`native-engine-browser-783` task](../../internal-docs/docs/plan/tasks/native-engine-browser-783.md).

### Typed `onbeforeunload` return handling (slice 784)

Host-generated Window `beforeunload` events now expose `BeforeUnloadEvent` and
its initially empty, DOMString-converting `returnValue`. Window handler returns
of `null`/`undefined` do not cancel; any other value is converted to
`DOMString` and cancels, including an empty string. A converted callback return
fills `returnValue` only when it is empty, preserving an explicit value already
set by the handler. The beforeunload brand map persists across document-script
bootstrap refreshes so cached event-handler listeners and newly created host
events share the same brand. A plain `Event("beforeunload")` does not take the
special path and retains ordinary exact-`false` handler cancellation.

This only feeds the existing canceled-state/prompt path: sticky activation,
generic browser-controlled prompt copy, authorization, and host decisions do
not change. Conversion exception reporting remains separate. The
process-backed regression covers conversions, body/Window aliasing, synthetic
plain events, and both prompt dismissal and acceptance. See the
[`native-engine-browser-784` task](../../internal-docs/docs/plan/tasks/native-engine-browser-784.md).

### Worker-global message handler cancellation (slice 785)

The worker bootstrap's dedicated worker-global message dispatcher now creates
a worker-realm `MessageEvent` and applies the ordinary HTML `EventHandler`
exact-`false` cancellation rule to `WorkerGlobalScope.onmessage` before
continuing through registered listeners. The worker message event is
non-cancelable, but an exact-false handler still sets its canceled state; later
listeners run and observe it, while ordinary listener return values remain
ignored. The local regression also checks the event interface, target/current
target, and non-false handler returns. This does not change worker scheduling
or extend the rule to shared-worker `connect`, worker CSP/error handlers, or
specialized XHR, WebSocket, EventSource, and other worker EventTarget dispatch
wrappers. See the
[`native-engine-browser-785` task](../../internal-docs/docs/plan/tasks/native-engine-browser-785.md).

### Shared-worker connect `MessageEvent` (slice 786)

Shared-worker `connect` dispatch now creates the worker-realm `MessageEvent`
required by the HTML connection algorithm: empty `data`, the inside
`MessagePort` as both `source` and the sole member of a frozen `ports` array,
and worker-global event targets. The event is non-bubbling and non-cancelable;
an exact-false `onconnect` result is nevertheless visible as canceled state to
later listeners, while listener callback returns remain ignored. Two local
connections verify the event shape, cancellation ordering, and existing port
request/reply behavior. Connection scheduling, port ownership, broader worker
EventTarget semantics, and WPT conformance are unchanged or remain open; see
the [`native-engine-browser-786` task](../../internal-docs/docs/plan/tasks/native-engine-browser-786.md)
for exact local evidence.

### Classic dedicated-worker startup runtime errors (slice 787, completed)

An uncaught runtime error from a classic dedicated worker's initial script is
reported first to the worker global as a cancelable `ErrorEvent`. The worker
global `onerror` uses its legacy five-argument callback and only an exact
`true` return cancels forwarding; registered error listeners still run. An
uncanceled report is forwarded to the owning `Worker` as an `ErrorEvent`, and
the worker remains available for later messages. The focused regression checks
handled and unhandled exceptions, owner-side event ordering and cancellation,
worker survival, and the separate syntax-error path. This bounded task covers
the initial classic-script path; the module-evaluation counterpart is slice
788. Resource/parse failures, later callback exceptions, and full error-source
metadata remain separate. See the
[`native-engine-browser-787` task](../../internal-docs/docs/plan/tasks/native-engine-browser-787.md).

### Dedicated module-worker startup runtime errors (slice 788, completed)

Initial dedicated module-worker evaluation now shares the worker-global
`ErrorEvent` path from slice 787 once the module is loaded, parsed, and linked.
Module syntax and missing-export link failures remain on the owning `Worker`
startup-error path. Handled and unhandled exceptions preserve cancellation,
owner event ordering, and later worker messages; existing module-graph tests
continue to pass. Pending top-level-await evaluation retains its bounded
`WouldBlock` behavior and is not sent through this reporter. Later settlement,
shared/service-worker errors, and later event-turn exceptions remain separate.
See the
[`native-engine-browser-788` task](../../internal-docs/docs/plan/tasks/native-engine-browser-788.md).

### Dedicated-worker message callback exceptions (slice 789, completed locally)

Dedicated-worker `message` delivery reports each exception thrown by the
`onmessage` handler or an `addEventListener("message", …)` callback at that
worker's global through the existing cancelable `ErrorEvent` reporter.
Worker-global `onerror` and registered `error` listeners run before the
original message dispatch continues, and later message listeners still run.
Exact-`true` worker-global `onerror` cancellation suppresses forwarding for
that exception; otherwise an owner-side `ErrorEvent` is queued in command
order relative to messages posted by the callbacks. Focused classic/module
regressions verify callback order, cancellation, forwarding, and worker
survival. The contract does not generalize to shared/service workers,
MessagePort dispatch, promise rejections, or specialized
XHR/WebSocket/EventSource targets. This local slice is not browser-completion
evidence; remote CI and issue #40 gates remain open. See the
[`native-engine-browser-789` task](../../internal-docs/docs/plan/tasks/native-engine-browser-789.md).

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
the [Glass Core Web Profile](../plan/native-engine-browser-profile.md#parent-owned-cookie-authority).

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

The native engine owns a deterministic, headless browser-platform kernel. The
current slices own lifecycle, bounded target topology with one explicitly
selected target at a time, local document resources
plus bounded external HTTP(S) HTML documents,
HTML-to-DOM parsing, history, revisions, bounded semantic evidence, and a small
revisioned semantic interaction/effects model for text, checkbox, radio, and
single-select controls, plus bounded visibility/actionability and raw-text/RCDATA
parser gates, a narrow CSS presentation subset, and deterministic integer-pixel
normal-flow geometry with point hit testing, a Rust-only clear/fill/text/border
display list, a bounded logical RGBA software surface and PNG capture,
inherited text color through DOM parent links, bounded `overflow:hidden`/
`overflow:clip` paint clipping, bounded side-specific
solid/dashed/dotted/double/groove/ridge/inset/outset-border paint primitives,
bounded exact omitted-component `border:none` and physical `border-top:none`,
`border-right:none`, `border-bottom:none`, and `border-left:none` no-paint
shorthands,
bounded circular border radii, bounded outer/content box geometry with bounded
min/max width/height constraints, explicit root
horizontal and vertical viewport scrolling, bounded inline-box line placement, and bounded fixed pixel
line-height flow with bounded inheritance, bounded case-insensitive
15-layer/unlayered `line-height: revert-layer` rollback with inherited/root
fallback, bounded direct-text fragments at
actual flow origins,
source-order text paint, bounded word-aware wrapping, bounded physical
four-side padding/margin edges, bounded source-whitespace boundaries, and
bounded hard line breaks in supported inline flow, and
bounded inherited `white-space: pre-line`, `white-space: pre`,
`white-space: pre-wrap`, and `white-space: nowrap` source whitespace flow, and
bounded case-insensitive 15-layer/unlayered `white-space: revert-layer`
rollback with five-mode inherited/root fallback, and
bounded inherited physical `text-align:left|center|right` line placement, and
bounded functional `rgba(R, G, B, A)` alpha colors for background, border, and
text paint, bounded inherited `color` literals/alpha with case-insensitive
`currentColor` resolution from inherited color or the bounded black fallback,
and bounded case-insensitive `inherit|unset|initial|revert` resolution with
the inherited parent-color/black-root fallback and explicit initial black,
bounded fixed-cell `text-decoration:none|underline|overline|line-through`
paint including distinct shorthand combinations, bounded inherited
`text-decoration-style:solid|dashed|dotted|double|wavy` presentation, where
`double` paints two thickness-preserving solid bands separated by one pixel and
`wavy` repeats a fixed eight-pixel phase `[0,1,2,1,0,-1,-2,-1]`,
bounded inherited
`text-decoration-thickness:1px|2px|3px|4px` positive-y bands with
thickness-scaled integer dash/dot periods, bounded inherited
`text-decoration-skip-ink:auto|none` same-run glyph intersection skipping for
underline and overline while preserving line-through; its inherited owner also
accepts standalone case-insensitive `inherit|initial|unset|revert`, using the
computed parent for inherited forms, finite `auto` at the root for `initial`,
and the current one-author-origin parent fallback for `revert`, while
`revert-layer` remains the named-layer rollback and mixed/unsupported forms
remain bounded diagnostics, bounded inherited
`text-decoration-skip-spaces:none|all|start|end|start end` fixed-cell
ASCII-space interval skipping across underline, overline, and line-through,
with line-edge provenance assigned during block-owned flow flush, and bounded
inherited signed
fixed-pixel
`text-underline-offset:-4px..=4px` that moves only the underline toward
decreasing or increasing y; its inherited owner also accepts standalone
case-insensitive `inherit|initial|unset|revert`, using the computed parent for
inherited forms, finite `0px` at the root for `initial`, and the current
one-author-origin parent fallback for `revert`, while `revert-layer` remains
the named-layer rollback and mixed/unsupported forms remain bounded
diagnostics, bounded
local `text-decoration-color` literal/alpha values and case-insensitive
`currentColor` resolution through the 15-layer registry with a separate
glyph/decoration paint color and the existing `Option<NativeColor>` fallback,
and bounded case-insensitive `inherit|unset|initial|revert` reset handling,
bounded inherited
`text-decoration-line` and `text-decoration` rollback through the same
15-layer registry with their shared three-bit line-state owner and inherited
fallback, and bounded inherited `text-align`, `text-align-last`, and
`text-justify` rollback through the same 15-layer registry, and bounded
inherited ASCII `text-transform:none|uppercase|lowercase` layout, and
bounded inherited non-negative fixed-pixel `word-spacing` across the supported
fixed-cell whitespace modes, and
bounded inherited non-negative fixed-pixel `letter-spacing` after rendered
fixed-cell characters in each emitted fragment, bounded inherited
`font-weight:normal|bold|400|700` fixed-cell raster presentation, bounded
inherited `font-style:normal|italic` fixed-cell raster presentation, and
bounded inherited `word-break:normal|break-all` fixed-cell wrapping, and
bounded inherited `vertical-align:baseline|top|middle|bottom` offsets for
fixed-cell inline and inline-block line items. These supported
text-presentation declarations also accept a terminal case-insensitive
`!important` marker through a private doubled author-origin partition with
reversed named-layer order, inline important precedence, invalid-later
preservation, and `revert-layer` rollback. The local `display`, `visibility`,
and `opacity` declarations also accept that bounded priority through a private
doubled local partition. The normal-only flex and gap declarations also accept
that bounded priority through a private doubled flex/gap partition; shorthand
expansions carry one declaration's priority to each supported component, while
the existing computed-value and layout/artifact owners remain unchanged. The
six normal-only dimension declarations (`width`, `height`, `min-width`,
`max-width`, `min-height`, and `max-height`) also accept that bounded priority
through private doubled dimension candidate streams; important-over-normal
ordering, reversed named-layer priority, inline precedence, invalid-later
preservation, and `revert-layer` rollback are carried into the existing
optional computed dimensions without changing the geometry/artifact owners.
The normal-only physical box-model declarations (`box-sizing`, `padding`, and
`margin` with their four physical longhands) also accept that bounded priority
through private doubled candidate streams with per-edge importance, preserving
content-box/border-box conversion, auto-margin provenance, and the existing
geometry/artifact owners. The same six dimension owners also accept standalone
case-insensitive `inherit`: explicit values copy the parent's computed
optional pixel value, including a parent `None`/auto result, while omitted
dimensions remain local and do not inherit. Percentages, negative lengths,
intrinsic sizing, aspect ratio, and new used-value state remain outside this
bounded extension. The same six dimension owners also accept standalone
case-insensitive `initial`, `unset`, and one-author-origin `revert`, each
resolving to the existing `None`/auto fallback; `revert-layer` remains a
separate lower-layer rollback and mixed reset tokens remain unsupported. The
normal-only `overflow`, `overflow-x`, and
`overflow-y` declarations also accept that bounded priority through private
doubled x/y candidate streams and shorthand/x/y importance bits, preserving
important-over-normal ordering, reversed named-layer priority, inline
precedence, invalid-later preservation, independent axis projection, and
`revert-layer !important` rollback through the existing clip, root-overflow,
layout, display-list, raster, capture, point-hit, and semantic/source-order
owners. Nested scrolling, visible/auto/scroll used-value parity, and
remaining properties retain their existing bounded behavior. The horizontal-tb
logical `padding-block`/`padding-inline` and `margin-block`/`margin-inline`
shorthands plus their block/inline start/end longhands project through resolved
`ltr`/`rtl` direction into those physical edge owners, sharing their per-edge
important-over-normal, reversed-layer, inline-important, invalid-later, and
`revert-layer` behavior; logical `box-sizing`, vertical writing modes, and
other logical properties remain outside the boundary. The existing geometry,
normal-flow/flex, overflow, display-list, raster, capture, point-hit, and
semantic/source-order owners remain unchanged, and
bounded block-level `display:flex` single-row placement for eligible direct
element children, and
bounded one-value non-negative fixed-pixel `gap` spacing between visible flex
items, and bounded `justify-content:normal|flex-start|center|flex-end|space-between|
space-around|space-evenly|stretch` free-space placement for eligible fixed-width flex
rows,
bounded explicit case-insensitive `gap:inherit` propagation through the private
parent-style chain, copying computed row and column gap components while omitted
`gap` remains local with the bounded `0` fallback; bounded explicit
case-insensitive `row-gap:inherit` and `column-gap:inherit` copy their
corresponding parent components while omitted longhands remain local with the
bounded `0` fallback,
bounded non-inherited signed flex-item `order` in `-1024..=1024` with stable
source-order ties,
bounded explicit case-insensitive `order:inherit` propagation through the
private parent-style chain, while omitted `order` remains local with the
bounded `0` fallback; visual order remains separate from semantic/source
order,
bounded non-inherited `flex-grow:0..=1024`, `flex-shrink:0..=1024`, and
`flex-basis:auto|Npx` sizing with native fallbacks, finite `flex` shorthand
expansion, bounded grow/shrink allocation, base-size selection, and existing
min/max constraints,
bounded non-inherited `align-items:flex-start|center|flex-end` cross-axis
placement using explicit content height or the auto row's maximum item outer
height,
bounded non-inherited `flex-direction:column|column-reverse` placement for
eligible fixed-height, no-wrap flex containers with vertical justification,
row-gap, flexible lengths, horizontal item alignment, reverse placement, and
shared descendant/artifact consumers,
bounded `flex-wrap:wrap` for fixed-height `column|column-reverse` containers
with vertical line formation, horizontal `column-gap`, per-line flex sizing
and justification, bounded `align-content`, and shared descendant/artifact
consumers, and bounded `margin:auto` main- and cross-axis resolution for
eligible no-wrap row/row-reverse and fixed-height column/column-reverse
containers,
bounded rectangular
`overflow:hidden`/`overflow:clip` clips shared by paint,
viewport projection, and point hit testing, and bounded read-only diagnostics
for unsupported CSS input, plus bounded local same-document fragment
navigation and Rust history traversal, and bounded local opacity groups that
composite reduced-opacity rendered subtrees through transparent software layers.
The 049 boundary adds independent bounded `overflow-x:hidden`/`clip` and
`overflow-y:hidden`/`clip` clips through that same rectangular owner; it does
not add nested scrolling, scrollbars, or visible-overflow propagation.
The 050 boundary adds bounded physical `min-width`/`max-width` and
`min-height`/`max-height` constraints through the same box-model owner;
intrinsic and percentage sizing remain outside the boundary. The later 064
boundary adds only bounded fixed-width single-row `display:flex` placement;
the 065 boundary adds a bounded fixed-pixel `gap`; and the 066 boundary
adds bounded fixed-width row free-space placement. General flex/grid sizing
remains outside the claim. The 068 boundary adds bounded non-inherited
cross-axis alignment for eligible rows without changing their horizontal or
semantic/source order. The 069 boundary adds bounded non-inherited
`flex-direction:row|row-reverse` to those rows: reverse placement walks the
order-sorted sequence from the physical right edge, keeps physical margins
attached, maps existing gap and justification to physical edges, shifts
overflow as one bounded row, and reuses shared subtree artifacts, root
scrolling, hit testing, and paint while leaving semantic/source order
unchanged.
The completed 070 boundary adds bounded non-inherited `flex-wrap:nowrap|wrap`
to those rows. `wrap` forms integer physical lines from measured outer item
widths and the existing gap, reuses the 069 per-line direction and the
existing justification/alignment/artifact consumers, and stacks maximum-height
lines through root overflow while leaving cross-line distribution, row/column
gaps, flex sizing, and `wrap-reverse` outside the boundary. The design is
`8772a6a`, the implementation is `5c16185`, and local validation evidence is
recorded in `internal-docs/docs/plan/tasks/native-engine-070.md`; remote CI remains pending
because the branch is local-only.
The completed 071 boundary adds bounded non-inherited
`align-content:flex-start|center|flex-end|space-between` to wrapped rows. It
distributes only positive explicit-content-height remainder before or between
the existing physical lines, translates complete line artifact ranges after
per-line `align-items`, and leaves `nowrap` and auto-height geometry
unchanged. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-071.md`; design is `71bd380`, implementation is
`cc1d602`, the final single-line coverage test is `050d41b`, and local
validation and cleanup evidence are recorded in the task file. Remote CI
remains pending because the branch is local-only.
The completed 072 boundary adds bounded non-inherited
`align-content:space-around` to wrapped rows. It uses saturating integer
slot-center offsets from positive explicit-content-height remainder while
preserving the 071 line-record, artifact, overflow, and semantic owners. The
contract is recorded in `internal-docs/docs/plan/tasks/native-engine-072.md`; design is
`c8e5170`, implementation is `a1c8b56`, and local validation and cleanup
evidence are recorded in the task file. Remote CI remains pending because the
branch is local-only.
The completed 073 boundary adds bounded non-inherited
`align-content:space-evenly` to wrapped rows. It uses equal leading,
inter-line, and trailing integer slots from positive explicit-content-height
remainder while preserving the 072 line-record, artifact, overflow, and
semantic owners. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-073.md`; design is `23b62a3`, implementation is
`b4833a9`, and local validation and cleanup evidence are recorded in the task
file. The default-stack overflow in one existing large-Clap parser test is
documented there; the full native library suite passes with an explicit 8 MiB
test-thread stack. Remote CI remains pending because the branch is local-only.
The completed 074 boundary adds bounded non-inherited
`flex-wrap:wrap-reverse` to eligible fixed-width rows. It keeps source-order
line formation, reflects physical line origins from the cross-axis end, reuses
all bounded `align-content` offsets, and translates each complete line artifact
range with a signed document-pixel delta. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-074.md`; design is `5f6c61a`, implementation is
`96fd15c`, and local validation and cleanup evidence are recorded in the task
file. The previously documented default-stack issue in one large-Clap parser
test remains a harness follow-up; the full native library suite passes with an
explicit 8 MiB test-thread stack. Remote CI remains pending because the branch
is local-only.
The completed 075 boundary adds explicit bounded non-inherited
`align-content:stretch` to wrapped fixed-width rows. Positive explicit
cross-axis remainder expands formed line boxes by deterministic integer shares,
then the existing `align-items` and complete-artifact passes place normal and
wrap-reverse rows through one coordinate owner. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-075.md`; design is `4637863`, implementation is
`e26c0a4` with the diagnostics-fixture correction in `cc8b538`, and local
validation and cleanup evidence are recorded in that task file. Remote CI
remains pending because the branch is local-only.
The completed 076 boundary adds the explicit bounded non-inherited
`align-content:normal` keyword to the same wrapped fixed-width rows. It routes
positive explicit cross-axis remainder through the completed stretch line-box
owner for normal and wrap-reverse stacking while preserving the established
omitted-value `flex-start` fallback. Its contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-076.md`; design is `b6c647e`, implementation is
`e3933b3`, and local validation and cleanup evidence are recorded in that task
file. Remote CI remains pending because the branch is local-only.
The completed 077 boundary adds explicit bounded non-inherited `row-gap`
spacing between adjacent formed lines in eligible wrapped fixed-width flex
rows. It accounts for that cross-line space once before the existing
`align-content` free-space owner and preserves the current main-axis-only `gap`
behavior. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-077.md`; design is `99d70ef`, implementation is
`4b27b15`, and local validation and cleanup evidence are recorded in that task
file. Remote CI remains pending because the branch is local-only.
The completed 078 boundary completes the bounded flex gap family with one- and
two-value integer-pixel `gap`, explicit `row-gap`/`column-gap` longhands, and
source-order-aware shorthand/longhand cascade. One-value `gap` intentionally
supplies both axes, superseding the 077 compatibility behavior where it only
supplied the main axis. Its contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-078.md`; design is `c6ebecd`, implementation is
`1bca33f`, and local validation and cleanup evidence are recorded in that task
file. Remote CI remains pending because the branch is local-only.
The completed 079 boundary adds bounded non-inherited integer `flex-grow`
weights to eligible row-flex items. Positive line free space is allocated
before justification with deterministic prefix-floor shares, while max-width
caps freeze and redistribute remainder through the same geometry owner. Its
contract is recorded in `internal-docs/docs/plan/tasks/native-engine-079.md`; design is
`a45fb01`, implementation is `1a930a3`, and local validation and cleanup
evidence are recorded in that task file. Remote CI remains pending because the
branch is local-only.
The completed 080 boundary adds bounded non-inherited integer `flex-shrink`
weights to eligible row-flex items. Negative line free space is allocated using
original-base-width weighted prefix-floor shares, while effective outer
`min-width` floors freeze and redistribute the remaining deficit through the
same geometry owner. Its contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-080.md`; design is `46227de5`, implementation is
`b1414931`, and local validation and cleanup evidence are recorded in that task
file. Remote CI remains pending because the branch is local-only.
The completed 081 boundary defines bounded `flex-basis:auto|Npx` for eligible
row-flex items. Explicit bases override item `width`, use the existing
box-sizing and min/max conversion helpers, remain available to the completed
grow/shrink owner before line formation, and preserve one coordinate/state
owner across descendants and all visual, overflow, interaction, and semantic
consumers. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-081.md`; design is `04cc4a3e`, implementation is
`299c93f9`, and local validation and cleanup evidence are recorded in that task
file. Remote CI remains pending because the branch is local-only.
The completed 082 boundary defines bounded `flex` shorthand expansion into the
existing non-inherited `flex-grow`, `flex-shrink`, and `flex-basis` computed
components. Common `none`, `auto`, bounded integer-factor, and bounded
pixel/`auto` basis forms share the existing declaration precedence, while
unsupported CSS-wide, percentage, fractional, and ambiguous forms remain
typed diagnostics. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-082.md`; design is `71d1060d`, implementation is
`40f6fb1c`, and local validation and cleanup evidence are recorded there.
Remote CI remains pending because the branch is local-only.
The completed 083 boundary defines bounded `flex-flow` shorthand expansion into
the existing non-inherited `flex-direction` and `flex-wrap` computed
components. One-token forms reset the omitted component to its initial row or
nowrap value; two-token forms accept one bounded direction and one bounded wrap
keyword in either order. Unsupported columns, duplicates, CSS-wide, logical,
and ambiguous forms remain typed diagnostics. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-083.md`; design is `80c6836e`, implementation is
`0291bf90`, and the strict-Clippy fix is `16e6d9aa`. Local validation and exact
target-cleanup evidence are recorded there. Remote CI remains pending because
the branch is local-only.
The completed 084 boundary adds bounded non-inherited `align-self:auto|flex-start|
center|flex-end` for eligible direct flex items. `auto` resolves to the parent
`align-items` value at the existing cross-axis placement decision; explicit
values override only that item and translate its complete subtree artifacts.
Stretch, baseline, logical, CSS-wide, and ambiguous forms remain typed
diagnostics. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-084.md`; design is `36085e9c`, implementation is
`f2f99f66`, and focused/full/strict/documentation/cleanup evidence is recorded
there. Remote CI remains pending because the branch is local-only.
The completed 085 boundary expands bounded `place-content` shorthand into the
existing `align-content` and `justify-content` computed components. One shared
token is limited to values valid in both bounded axes; two tokens use explicit
cross-axis/main-axis order. Unsupported CSS-wide, logical, safe/unsafe,
ambiguous, and unsupported justify forms remain typed diagnostics. The
contract is recorded in `internal-docs/docs/plan/tasks/native-engine-085.md`; design is
`adc61a1f`, implementation is `02f866e6`, and focused/full/strict/documentation/
cleanup evidence is recorded there. Remote CI remains pending because the
branch is local-only.
The completed 086 boundary extends bounded non-inherited `align-self` with
`stretch` for eligible direct flex items. Auto-height items fill the existing
line cross size through the current box-model and complete-artifact owners;
explicit heights remain unchanged and use the bounded flex-start fallback.
The contract is recorded in `internal-docs/docs/plan/tasks/native-engine-086.md`; design is
`f92b7b9a`, implementation is `5ea2c8d1`, and strict layout lint cleanup is
`2c07c749`. Focused, full, strict, documentation, release-certification, and
exact target-cleanup evidence are recorded in the task file. Remote CI remains
pending because the branch is local-only.
The completed 087 boundary extends the parent `align-items` grammar with
explicit `stretch`. Children whose `align-self` remains `auto` reuse the 086
used-size and complete-artifact owner; explicit child overrides remain
authoritative and explicit heights stay fixed under the bounded flex-start
fallback. The omitted native fallback remains `flex-start`. The contract is
recorded in `internal-docs/docs/plan/tasks/native-engine-087.md`; design is `4708f663` and
implementation is `e0d051ce`. Focused/full/strict/release-certificate,
documentation, and exact-target evidence are recorded in the task file. The
first all-in-one certification run exposed one environment-sensitive Rust
Analyzer probe; its exact retry passed. Remote CI remains pending because the
branch is local-only.
The completed 088 boundary adds explicit parent `align-items:normal`. In the
supported row/row-reverse flex context, `normal` resolves `align-self:auto`
through the completed stretch used-size owner while retaining a distinct
computed keyword; the omitted native fallback remains `flex-start`. The
contract and evidence are recorded in `internal-docs/docs/plan/tasks/native-engine-088.md`;
design is `162543f1` and implementation is `19d8d3f6`. Remote CI remains
pending because the branch is local-only.
The completed 089 boundary adds explicit child `align-self:normal`. In the
supported row/row-reverse flex context, the explicit item value reuses the
completed stretch used-size owner regardless of parent `align-items`, while
`align-self:auto` remains parent-controlled and the computed keyword remains
distinct. The contract and evidence are recorded in
`internal-docs/docs/plan/tasks/native-engine-089.md`; design is `95caf4a9` and
implementation is `1ee55c43`. Remote CI remains pending because the branch is
local-only.
The completed 090 boundary adds explicit `justify-content:space-around` to the
bounded fixed-width row/row-reverse flex-line owner. Positive main-axis free
space is distributed with deterministic integer cumulative offsets around the
existing item, gap, margin, and flex-sizing geometry; row-reverse mirrors the
same offsets and downstream artifacts remain shared. The complete contract and
evidence are recorded in `internal-docs/docs/plan/tasks/native-engine-090.md`; design is
`97c69d9d` and implementation is `d814784f`. Remote CI remains pending because
the branch is local-only.
The completed 091 boundary adds explicit `justify-content:space-evenly` to that
same bounded fixed-width row/row-reverse owner. Positive main-axis free space
is distributed into equal deterministic integer slots after existing item,
gap, margin, and flex-sizing geometry, with row-reverse mirroring and the same
shared downstream artifact consumers. Its contract and evidence are recorded
in `internal-docs/docs/plan/tasks/native-engine-091.md`; design is `be1a8e20` and
implementation is `118590f7`. Remote CI remains pending because the branch is
local-only.
The completed 092 boundary adds explicit `justify-content:normal` to that
owner. The computed keyword remains distinct while used placement reuses the
completed `flex-start` path, including explicit gaps, margins, row-reverse,
wrapping, and shared downstream artifacts. Its contract and evidence are
recorded in `internal-docs/docs/plan/tasks/native-engine-092.md`; design is `4cbaf338` and
implementation is `ce19db39`. Remote CI remains pending because the branch is
local-only.
The completed 093 boundary adds explicit `justify-content:stretch` to that
owner. The computed keyword remains distinct while used placement reuses the
completed `flex-start` path, including explicit gaps, margins, row-reverse,
wrapping, and shared downstream artifacts; the shared one-token and two-token
`place-content:stretch` forms are also covered. Its contract and evidence are
recorded in `internal-docs/docs/plan/tasks/native-engine-093.md`; design is `273b31db` and
implementation is `653f025e`. Remote CI remains pending because the branch is
local-only.
The completed 094 boundary extends that same owner to explicit
`flex-direction:column|column-reverse` for eligible fixed-height, no-wrap
containers. Vertical main-axis justification uses `row-gap`; bounded
grow/shrink/basis, horizontal item alignment, reverse placement, and complete
descendant/artifact consumers are mapped through the existing state owner.
Auto-height columns, wrapping, column-gap line distribution, logical writing
modes, and browser-wide Flexbox remain outside the contract recorded in
`internal-docs/docs/plan/tasks/native-engine-094.md`; design is `aea47b17`, implementation
checkpoints are `7dc92517` and `4e212151`, and local certification/cleanup
evidence is recorded there. Remote CI remains pending because the branch is
local-only.
The completed 095 boundary extends the completed column owner to
`flex-wrap:wrap` for fixed-height columns. It forms vertical main-axis lines,
uses `column-gap` between horizontal line boxes, reuses per-line bounded
flex-sizing/justification and existing `align-content`, and keeps complete
descendant/artifact consumers on the shared geometry path. `wrap-reverse`,
auto-height columns, and browser-wide Flexbox remain outside the contract
recorded in `internal-docs/docs/plan/tasks/native-engine-095.md`. Design is `598228a7`,
implementation is `96ea62a3`, and local certification evidence is recorded in
the task file. Remote CI remains pending because the branch is local-only.
The completed 096 boundary extends that same fixed-height column owner to
`flex-wrap:wrap-reverse`. It reflects horizontal line boxes and each line's
cross-axis `align-items`/`align-self` placement from the physical cross-end,
reuses 095 line formation, `column-gap`, `align-content`, main-axis direction,
and shared descendant/artifact consumers, and preserves source/semantic order.
The contract is recorded in `internal-docs/docs/plan/tasks/native-engine-096.md`; design is
`f5026f3c`, implementation is `6862aff6`, and local certification/cleanup
evidence is recorded in the task file. Remote CI remains pending because the
branch is local-only.
Auto-height columns, intrinsic or percentage sizing, logical writing modes, and
browser-wide Flexbox remain outside the contract. Remote CI remains pending
because the branch is local-only.
The completed 097 boundary extends the existing no-wrap row and fixed-height
column owners to bounded `margin:auto` edges. It preserves numeric margins
while retaining auto-edge provenance, resolves positive main-axis space before
`justify-content` and positive cross-axis space before item alignment, and
keeps reverse directions and complete descendant/artifact consumers on the
shared geometry path. Wrapped lines, auto-height columns, intrinsic or
percentage sizing, and normal-flow auto margins remain outside the contract
recorded in `internal-docs/docs/plan/tasks/native-engine-097.md`; design is `2901c830`,
implementation is `815794ce`, and local certification/cleanup evidence is
recorded there. Remote CI remains pending because the branch is local-only.
The completed 098 boundary extends that auto-edge owner into eligible
`flex-wrap:wrap|wrap-reverse` row/row-reverse and fixed-height
column/column-reverse lines. Auto margins remain zero during line formation and
per-line sizing, then resolve against each final line after `align-content`
before the existing justification and alignment owners. Reverse directions,
wrap-reverse physical reflection, deterministic integer shares, and complete
descendant/artifact consumers remain shared; auto-height columns, new
intrinsic/percentage sizing, normal-flow auto margins, logical writing modes,
baseline alignment, grid, and browser-wide Flexbox remain outside
`internal-docs/docs/plan/tasks/native-engine-098.md`. The design is `a4b05f07`, the
implementation is `77a4b629`, and the final test-only checkpoint is `866a8862`;
local certification and cleanup evidence are recorded in the task file. Remote
CI remains pending because the branch is local-only.
The completed 099 boundary adds inherited `direction:ltr|rtl` to the existing
bounded Flexbox axis mapping under the current horizontal-tb assumptions. Rows
map logical inline start to the physical left/right main start, columns retain
their vertical main axis while reflecting horizontal cross-axis alignment and
wrapped line stacking, and reverse/wrap-reverse combinations remain on the
same owner. Source/semantic order, non-flex text bidi, logical properties,
vertical writing modes, and browser-wide directionality remain outside
`internal-docs/docs/plan/tasks/native-engine-099.md`. The design is `2f18abb4`, the
implementation is `3bf658e8`, and local gate evidence is recorded in the task
file. Remote CI remains pending because the branch is local-only.
The completed 100 boundary adds inherited `text-align:start|end` to the
existing fixed-cell inline-flow owner. Logical start/end resolve through
inherited `direction:ltr|rtl`; physical `left|right`, center, source order,
wrapped-line placement, and the fixed-cell no-bidi/shaping boundary remain
unchanged. The contract is `internal-docs/docs/plan/tasks/native-engine-100.md`; its design
is `2dae80fc`, implementation is `3380978c`, and local gate evidence is
recorded in the task file. Remote CI remains pending because the branch is
local-only.
The completed 101 boundary adds inherited `text-align:justify` to the same
fixed-cell inline-flow owner. Only emitted collapsed ASCII separators on
soft-wrapped non-final lines receive deterministic source-order integer extra
advance; final and hard-break lines, preformatted flow, bidi/shaping, and
language-specific line breaking remain outside the contract. The contract is
`internal-docs/docs/plan/tasks/native-engine-101.md`; design is `959cbbc9`, implementation is
`8ff29aa1`, and the explicit word-spacing acceptance test is `15cf0c85`. Local
gate evidence is recorded in the task file, with exact isolated-target cleanup
recorded in the final cleanup checkpoint. Remote CI remains pending because
the branch is local-only.
The completed 102 boundary adds inherited `text-align-last` to that same
fixed-cell inline-flow owner. Only the final non-empty line flushed by a
block's normal completion path resolves the bounded `auto|left|center|right|
start|end` value; 101 soft-wrap justification, forced-break paths,
bidi/shaping, and language-specific line breaking remain outside the contract.
The completed contract is `internal-docs/docs/plan/tasks/native-engine-102.md`; design is
`fc396200`, implementation is `1157bf49`, and complete local gate plus
exact-target cleanup evidence is recorded in the task file. Remote CI remains
pending because the branch is local-only.
The completed 103 boundary adds explicit inherited `text-align-last:justify`
to that same fixed-cell inline-flow owner. Only the final non-empty line
reaching the normal block completion flush may distribute positive free space
across eligible collapsed ASCII separators through the 101 spacing fields;
ordinary soft-wrap justification, preformatted/break-all paths, bidi/shaping,
and full text conformance remain outside the contract. The completed contract
is `internal-docs/docs/plan/tasks/native-engine-103.md`; design is `f261773f`, implementation
is `be5757ae`, and complete local gate plus exact-target cleanup evidence is
recorded in the task file. Remote CI remains pending because the branch is
local-only.
The completed 104 boundary adds inherited `text-justify:auto|none|inter-word`
to that same fixed-cell text-spacing owner. `none` suppresses the existing
separator expansion for both ordinary `text-align:justify` soft wraps and
explicit `text-align-last:justify` final lines; `auto` and `inter-word` retain
the bounded ASCII-space algorithm. Inter-character spacing, shaping, bidi,
language-specific line breaking, and full text conformance remain outside the
contract. The completed contract is `internal-docs/docs/plan/tasks/native-engine-104.md`;
design is `6ca523f1`, implementation is `d83b24e4`, and complete local gate
plus exact-target cleanup evidence is recorded in the task file. Remote CI
remains pending because the branch is local-only.
The completed 105 boundary extends the existing inherited fixed-cell
`text-decoration` owner from `none|underline` to the single bounded values
`none|underline|overline|line-through`. It carries mutually exclusive line
state through immutable text commands and fixed-pixel software replay without
changing layout, source order, or semantic projections. Decoration colors,
thickness, style, offsets, combinations, font metrics, shaping, bidi, vertical
writing, and full text conformance remain outside the contract. The completed
contract is `internal-docs/docs/plan/tasks/native-engine-105.md`; design is `9002ae13`,
implementation is `ebfefefa`, and complete local gate plus exact-target
cleanup evidence is recorded in the task file. Remote CI remains pending
because the branch is local-only.
The completed 106 boundary extends that same inherited fixed-cell
`text-decoration` owner to distinct multi-token combinations in the
`text-decoration` shorthand. It carries one immutable three-bit line set
through display commands and fixed-pixel replay while preserving layout,
overflow, hit testing, and semantic/source order. `text-decoration-line`
longhand semantics, decoration colors, thickness, style, offsets, font
metrics, shaping, bidi, vertical writing, and full text conformance remain
outside the contract. The completed contract is
`internal-docs/docs/plan/tasks/native-engine-106.md`; design is `c0525afb`, implementation
is `baf680ee`, and complete local gate plus exact-target cleanup evidence is
recorded in the task file. Remote CI remains pending because the branch is
local-only.
The completed 107 boundary extends the same fixed-cell decoration owner with a
local `text-decoration-color` value. Existing bounded `NativeColor` parsing
feeds a separate decoration color beside glyph color in one immutable text
command, so line pixels remain coupled to the existing origin, width, clip,
scroll, opacity, capture, and raster consumers while glyph pixels retain their
resolved text color. Explicit `transparent` remains meaningful. The completed
contract is `internal-docs/docs/plan/tasks/native-engine-107.md`; design is recorded in
`c5177215`, implementation is `2474efe6`, and local documentation/gate
closeout is recorded in the task file. The local implementation passed 144/144
native integration tests and the full current workspace gates; an ancillary
bounded diagnostics-wait fix is `64247bd4`. Explicit decoration-origin
propagation, `currentColor` syntax, decoration style/thickness/offset, and
full color/text conformance remain outside the contract. Remote CI remains
pending because the branch is local-only.
The completed 108 boundary exposes the same fixed-cell line bitset through the
bounded `text-decoration-line` longhand. `none`, `underline`, `overline`, and
`line-through` combinations reuse the existing declaration-order-aware
shorthand slot and one immutable text command, preserving the 107 color path
and all shared geometry, clipping, scrolling, opacity, capture, hit-test, and
semantic consumers. Full CSS longhand inheritance/decoration propagation,
style, thickness, offsets, and text conformance remain outside the contract.
The completed contract is `internal-docs/docs/plan/tasks/native-engine-108.md`; design is
`ea1bf881`, implementation is `4981ff82`, and complete local gate evidence is
recorded in the task file. The local native integration suite passed 145/145;
the full browser and glass-dev suites plus the strict documentation, package,
fuzz, and static gates also passed. Remote CI remains pending because the
branch is local-only.
The completed 109 boundary exposes deterministic `solid`, `dashed`, and
`dotted` presentation through the existing fixed-cell decoration owner. The
longhand reuses `NativeBorderStyle` and the current integer pattern helper,
carrying one style value in the immutable text command while preserving line
origins, geometry, clipping, scrolling, opacity, capture, hit-test, semantic,
and source-order consumers. Wavy/double styles, thickness, offsets,
decoration-origin propagation, and full CSS conformance remain outside the
contract. Design `93034cbf`, implementation `81069084`, inherited-style
coverage `b8ae87dc`, and local gate/cleanup evidence are recorded in
`internal-docs/docs/plan/tasks/native-engine-109.md`. Remote CI remains pending because the
branch is local-only.
The completed 110 boundary adds bounded inherited `text-decoration-thickness`
in the fixed-pixel range `1px` through `4px`. Each selected decoration keeps
the existing line y origin and paints a positive-y band through the same
immutable `TextRun`; style patterns reuse the existing integer helper with
periods scaled by thickness, and replay clamps externally constructed values to
the same 4px ceiling. Arbitrary lengths, font-derived values, centering,
offsets, baseline metrics, fragment continuity, and full CSS conformance remain
outside the contract. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-110.md`; design is `1623c5f1`, implementation is
`157da4ad`, and complete local gate and cleanup evidence are recorded in the
task file. Remote CI remains pending because the branch is local-only.
The completed 111 boundary adds bounded inherited signed fixed-pixel
`text-underline-offset` in the range `-4px` through `4px` to the existing
underline raster owner. Negative values move only the underline toward
decreasing y and positive values toward increasing y; overline and
line-through origins remain unchanged, and the 110 thickness/style helper is
reused. `auto`, percentages, fractional/font-derived metrics,
decoration-origin propagation, fragment continuity, and full CSS conformance
remain outside the contract. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-111.md`; design is `e2651dfd`, implementation is
`215b02a8`, current-claim docs are `e76a732a`, and complete local gate and
cleanup evidence are recorded in the task file. Remote CI remains pending
because the branch is local-only.
The completed dependency-ordered 112 boundary adds inherited
`text-decoration-style:double` through a dedicated text-decoration style type,
painting two solid bands with the existing resolved thickness and one
transparent separator pixel. The 111 underline offset, existing line origins,
x anchoring, clipping, scrolling, opacity, capture, and immutable text command
remain shared; border styling, layout, fragment continuity, and browser-wide
conformance remain outside the boundary. Implementation is `3bdd3b54`; final
local gate and cleanup evidence are recorded in
`internal-docs/docs/plan/tasks/native-engine-112.md`. Remote CI remains pending because the
branch is local-only.
The completed dependency-ordered 113 boundary adds inherited
`text-decoration-style:wavy` through the dedicated text-decoration style type,
painting a continuous eight-pixel fixed-cell wave with phase
`[0,1,2,1,0,-1,-2,-1]` and resolved thickness at each x column. Phase resets
at each immutable text run; the 112 double behavior, 111 underline offset,
line origins, clipping, scrolling, opacity, capture, and semantic consumers
remain shared. CSS metric centering, fragment continuity, antialiasing, and
browser-wide conformance remain outside the boundary. Implementation is
`0c6a9ddc`; complete local gate and cleanup evidence are recorded in
`internal-docs/docs/plan/tasks/native-engine-113.md`. Remote CI remains pending because the
branch is local-only.

The dependency-ordered 114 implementation is complete and recorded in
`internal-docs/docs/plan/tasks/native-engine-114.md`. It adds inherited
`text-decoration-skip-ink:auto|none` through a dedicated value carried by the
existing immutable text command. `auto` suppresses underline and overline
pixels only where the same fixed-cell text run has emitted glyph ink; `none`
preserves the existing replay, and line-through remains unchanged. Wavy,
thickness, offset, clipping, scroll, opacity, capture, hit testing, semantics,
source order, and layout remain shared. Font metrics, shaping, fragment
continuity, and browser-wide conformance remain outside the bounded design.
Implementation is checkpointed at `ceedf1d8` and synchronized documentation at
`d276d7b1`; focused, full-native, strict, package, fuzz, security, and static
local gates pass. Exact target reclamation and the remaining local-only
boundary are recorded in the task file. Remote CI remains pending because the
branch is local-only.

The dependency-ordered 115 implementation is complete and recorded in
`internal-docs/docs/plan/tasks/native-engine-115.md`. It adds inherited
`text-decoration-skip-spaces:none|all` through the existing immutable text
command. `all` skips decoration pixels over same-run ASCII-space intervals,
including word, letter, and final-line justification spacing, for underline,
overline, and line-through; `none` preserves replay. The standard's `start` and
`end` modes, Unicode whitespace, line-boundary semantics, and full browser text
conformance remain outside this bounded design. Implementation is checkpointed
at `1c0bd484`; local native/dev, strict, package, fuzz, security, formatting,
and static certification is complete and the exact cleanup is recorded in
`internal-docs/docs/plan/tasks/native-engine-115.md`. The browser registry-backed publish
dry-run passed; the dev registry-backed verification is blocked by the
immutable public `glass-browser 0.3.14` API surface, while the local dev
no-verify packaging dry-run passed. No upload was attempted. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 116 implementation is complete and recorded in
`internal-docs/docs/plan/tasks/native-engine-116.md`. It extends inherited
`text-decoration-skip-spaces` with explicit `start`, `end`, and unordered
`start end` line-edge modes. The authoritative block-owned flow flush marks
the first and last text items and carries immutable provenance beside the
display-list text commands, so raster replay skips only leading/trailing
fixed-cell ASCII-space intervals without changing the 115 `none|all` behavior.
Nested inline temporary flows cannot claim a line edge. Implementation is
checkpointed at `a671a559` and `db7585f7`; focused, full-native, dev, strict,
package, fuzz, security, formatting, and static local gates are recorded in
the task file. Remote CI remains pending because the checkout is local-only.
The dependency-ordered 117 implementation is complete at `5e65aadf` and
recorded in `internal-docs/docs/plan/tasks/native-engine-117.md`. The existing decoration
replay owner now classifies literal/preformatted tabs and non-breaking spaces
with Rust's bounded `char::is_whitespace()` property for `all` and the
selected 116 line edges, while normal collapsing, fixed-cell geometry, line
provenance, and the explicit omission fallback remain unchanged. Focused,
full-native, two-crate, package, fuzz, security, and static local
certification passed; exact evidence and cleanup are recorded in the task.
Remote CI remains pending because the checkout is local-only.
The dependency-ordered 118 implementation is complete at `6f8e89fc` and
recorded in `internal-docs/docs/plan/tasks/native-engine-118.md`. The parser accepts only the
explicit, case-insensitive `text-decoration-skip-spaces: initial` keyword and
resolves it through the existing `StartAndEnd` value. The established
omitted-declaration fallback remains `none`; no general CSS-wide keyword
machinery, layout owner, display-list field, dependency, default-feature, or
crate-boundary change was made. Focused, full-native, two-crate, strict,
package, fuzz, security, formatting, and static local certification passed;
exact evidence and cleanup are recorded in the task. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 119 implementation is complete at `1118bf2b` and
recorded in `internal-docs/docs/plan/tasks/native-engine-119.md`. It accepts explicit,
case-insensitive `text-decoration-skip-spaces: inherit` through a private
declaration-only value and resolves it at the existing parent-style boundary;
the public finite paint enum, display-list schema, rasterizer, and omitted
fallback remain unchanged. Focused, full-native, two-crate, strict, package,
fuzz, security, formatting, and static local certification passed; exact
evidence and cleanup are recorded in the task. Remote CI remains pending
because the checkout is local-only.
The dependency-ordered 120 implementation is complete at `897bd648` and
recorded in `internal-docs/docs/plan/tasks/native-engine-120.md`. It accepts explicit,
case-insensitive `text-decoration-skip-spaces: unset` through the same private
declaration-only boundary and resolves it as inherited parent state; the public
finite paint enum, display-list schema, rasterizer, and omitted fallback remain
unchanged. Focused, full-native, two-crate, strict, package, fuzz, security,
formatting, and static local certification passed; exact evidence and cleanup
are recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 121 implementation is complete at `f361415a` and
recorded in `internal-docs/docs/plan/tasks/native-engine-121.md`. It accepts explicit,
case-insensitive `text-decoration-skip-spaces: revert` through a distinct
private declaration-only state and resolves it at the existing one-author-origin
inherited fallback boundary; the public finite paint enum, display-list,
rasterizer, and omitted fallback remain unchanged. `revert-layer`, cascade
layers, multiple style origins, general CSS-wide keyword machinery, and all
layout/raster changes remain outside this slice. Focused, full-native,
two-crate, strict, package, fuzz, security, formatting, and static local
certification passed; exact evidence and cleanup are recorded in the task.
Remote CI remains pending because the checkout is local-only.
The dependency-ordered 122 implementation is complete at `1291fc2c`, with the
strict-Clippy parser-context follow-up at `efb5bdfc`, and is recorded in
`internal-docs/docs/plan/tasks/native-engine-122.md`. It adds bounded top-level named
cascade layers with private first-appearance ordering, a 15-layer limit, an
unlayered/inline bucket above named layers, and explicit
`text-decoration-skip-spaces: revert-layer` rollback through lower candidates
and the existing inherited/root fallback. Invalid layer forms remain typed
diagnostics; layer metadata never reaches public paint, layout, display-list,
or raster artifacts. Focused, full-native, two-crate, strict, package, fuzz,
security, formatting, and static local certification passed; exact evidence
and cleanup are recorded in the task. Remote CI remains pending because the
checkout is local-only.
The dependency-ordered 123 implementation is complete at `af644112` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-123.md`. It reuses the bounded layer
registry and private rollback state for inherited
`text-decoration-skip-ink: revert-layer`, keeping the finite `Auto|None`
public value and existing glyph-intersection replay unchanged. Parser,
cascade, display-list, and decoded-raster regressions passed; general
CSS-wide keyword machinery, multiple origins, layer statements, and
unsupported values remain typed diagnostics. Exact local gate, issue-sync,
and regenerable-output cleanup evidence is recorded in the task. Remote CI
remains pending because the checkout is local-only.
The dependency-ordered 124 implementation is complete at `d6c8bc70` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-124.md`. It reuses the bounded layer
registry and private rollback state for inherited
`text-decoration-style: revert-layer`, keeping the finite
`Solid|Dashed|Dotted|Double|Wavy` public value and existing fixed-cell pattern
replay unchanged. Parser, cascade, display-list, command, and decoded-raster
regressions passed; general CSS-wide keyword machinery, multiple origins,
layer statements, and unsupported values remain typed diagnostics. Exact local
gate, documentation-audit, issue-sync, and regenerable-output cleanup evidence
is recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 125 implementation is complete at `271702ae` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-125.md`. It reuses the bounded layer
registry and private rollback state for inherited
`text-decoration-thickness: revert-layer`, keeping the finite `1px` through
`4px` value and existing one-to-four-cell decoration geometry unchanged.
Parser, cascade, display-list, command, and decoded-raster regressions passed
for underline, overline, and line-through; general CSS-wide keyword machinery,
multiple origins, layer statements, and unsupported values remain typed
diagnostics. Exact local gate, issue-sync, and regenerable-output cleanup
evidence is recorded in the task. Remote CI remains pending because the
checkout is local-only.
The dependency-ordered 126 implementation is complete at `3ffe86f8` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-126.md`. It reuses the bounded layer
registry and private rollback state for inherited
`text-underline-offset: revert-layer`, keeping the finite signed `-4px`
through `4px` value and existing underline-only translation unchanged.
Parser, cascade, display-list, command, and decoded-raster regressions passed;
general CSS-wide keyword machinery, multiple origins, layer statements, and
unsupported values remain typed diagnostics. Exact local gate, issue-sync, and
regenerable-output cleanup evidence is recorded in the task. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 127 implementation is complete at `50a36545` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-127.md`. It reuses the bounded layer
registry and private rollback state for local `text-decoration-color:
revert-layer`, preserving the existing `Option<NativeColor>` no-candidate
fallback and separate glyph/decoration paint owner. Parser, cascade,
display-list, command, and decoded-raster regressions passed; general
CSS-wide keyword machinery, `currentColor`, multiple origins, layer
statements, and unsupported values remain typed diagnostics. Exact local gate,
issue-sync, and regenerable-output cleanup evidence is recorded in the task.
Remote CI remains pending because the checkout is local-only.
The dependency-ordered 128 implementation is complete at `15fc761c` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-128.md`. It reuses the bounded layer
registry for case-insensitive `text-decoration-line: revert-layer` and
`text-decoration: revert-layer`, preserving their shared inherited three-bit
line-state owner, declaration-order interaction, unlayered/inline bucket,
display-list, command, and fixed-cell raster geometry. Parser, cascade,
display-list, inherited fallback, and decoded-raster regressions passed; other
CSS-wide keywords, multiple origins, layer statements, and unsupported values
remain typed diagnostics. Exact local gate, documentation-audit, issue-sync,
and regenerable-output cleanup evidence is recorded in the task. Remote CI
remains pending because the checkout is local-only.
The dependency-ordered 129 implementation is complete in `d26033af`, with the
fixture assertion correction in `c32aeafe` and the diagnostic-classifier fix in
`36a0f68`, and is recorded in
`internal-docs/docs/plan/tasks/native-engine-129.md`. It adds private, case-insensitive
`revert-layer` declarations for inherited `text-align`, `text-align-last`, and
`text-justify`, reusing the existing 15-layer registry and unlayered/inline
precedence while preserving the finite alignment values, direction mapping,
final-line alignment, separator justification, and all existing line/artifact
owners. The public computed values and downstream geometry remain unchanged;
the supported-value diagnostic path recognizes the same declaration forms.
The dependency-ordered 130 implementation is complete in `d7f4d7ca` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-130.md`. It adds private,
case-insensitive `white-space: revert-layer` declarations through the
existing 15-layer and unlayered/inline cascade boundary while preserving the
five finite whitespace modes, inherited/root fallback, and all existing
line-flow/artifact owners. Focused parser/cascade and complete native-engine
integration gates, the full affected library suite, and strict affected-
package Clippy passed locally; the package library gate used an explicit 32 MiB
test-thread stack because one pre-existing CLI test overflows the default
thread stack. Remote CI remains pending because the checkout is local-only.
The dependency-ordered 131 implementation is complete in `e35a13fd` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-131.md`. It adds private,
case-insensitive `line-height: revert-layer` declarations through the
existing 15-layer and unlayered/inline cascade boundary while preserving the
positive-pixel line-height grammar, inherited/root fallback, and all existing
flow/artifact owners. Focused parser/cascade and complete native-engine
integration gates, the full affected library suite, and strict affected-
package Clippy passed locally; the package library gate used an explicit 32 MiB
test-thread stack because one pre-existing CLI test overflows the default
thread stack. Remote CI remains pending because the checkout is local-only.
The dependency-ordered 132 implementation is complete in `4a46862f` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-132.md`. It reuses the same private
bounded layer boundary for inherited `direction: revert-layer`, preserving
the finite `ltr|rtl` value, logical text-edge mapping, flex directionality,
wrapped-line placement, source/semantic order, and shared artifact owners.
Focused, full-native, affected-library, and strict affected-package local
gates passed; exact test and cleanup evidence is recorded in the task. Remote
CI remains pending because the checkout is local-only.
The dependency-ordered 133 implementation is complete in `56944c83` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-133.md`. It extends the bounded
rollback boundary to non-inherited `flex-direction: revert-layer`, retaining
the finite row/row-reverse/column/column-reverse values, local `row` fallback,
finite `flex-flow` expansion, and existing row/column/wrapped flex owners.
Focused, full-native, affected-library, and strict affected-package local
gates passed; exact test and cleanup evidence is recorded in the task. Remote
CI remains pending because the checkout is local-only.
The dependency-ordered 134 implementation is complete in `f2e20121` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-134.md`. It extends the bounded
rollback boundary to non-inherited `flex-wrap`, `justify-content`,
`align-items`, `align-self`, and `align-content`, retaining their native
fallbacks, finite `flex-flow`/`place-content` expansion, and existing flex
line/item artifact owners. Focused, full-native, affected-library, and strict
affected-package local gates passed; exact test and cleanup evidence is
recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 135 implementation is complete in `74195032` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-135.md`. It extends the bounded
rollback boundary to non-inherited `order`, `flex-grow`, `flex-shrink`, and
`flex-basis`, retaining finite `flex` expansion, local defaults, stable visual
order, grow/shrink allocation, base-size selection, min/max constraints, and
existing layout/artifact owners. Focused, full-native, affected-library, and
strict affected-package local gates passed; exact test and cleanup evidence is
recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 136 implementation is complete in `710ed3bb` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-136.md`. It extends
the same private bounded layer resolver to standalone case-insensitive
`flex:revert-layer` by writing rollback candidates for the existing grow,
shrink, and basis components, while preserving finite shorthand expansion,
same-block longhand precedence, local fallbacks, and all current
layout/display-list/hit-test/raster owners. Focused, full-native,
affected-library, and strict affected-package local gates passed; exact
evidence and cleanup are recorded in the task. Other CSS-wide keywords,
multiple origins, layer statements, intrinsic or percentage sizing, and
browser-wide Flexbox conformance remain outside the boundary. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 137 implementation is complete in `7da4dfd5` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-137.md`. Design was recorded in
`79e2d2fa`. It extends the same private bounded layer resolver to standalone,
case-insensitive `flex-flow:revert-layer` and `place-content:revert-layer`,
writing rollback candidates for their existing direction/wrap and
align-content/justify-content components while preserving finite shorthand
expansion, same-block longhand precedence, local fallbacks, and all current
flex layout/display-list/hit-test/raster owners. Focused parser/cascade,
integration, full-native, affected-library, strict Clippy, formatting, and
static documentation gates passed locally; exact evidence and cleanup are
recorded in the task. Other CSS-wide keywords, multiple origins, layer
statements, intrinsic or percentage sizing, and browser-wide Flexbox
conformance remain outside the boundary. Remote CI remains pending because the
checkout is local-only.
The dependency-ordered 138 implementation is complete in `bded96ae` and is
recorded in `internal-docs/docs/plan/tasks/native-engine-138.md`; design was recorded in
`656dc37d`. It extends the same private bounded layer resolver to standalone,
case-insensitive `gap:revert-layer`, `row-gap:revert-layer`, and
`column-gap:revert-layer`, retaining finite integer-pixel shorthand expansion,
independent row/column component fallback, same-block shorthand/longhand
precedence, and all current row/column flex layout and artifact owners.
Focused parser/cascade, integration, full-native, affected-library, strict
Clippy, formatting, and static documentation gates passed locally; exact test
and cleanup evidence is recorded in the task. Percentages, other CSS-wide
keywords, multiple origins, layer statements, and browser-wide gap conformance
remain outside the boundary. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 139 implementation is complete in `0114659d` (design
`16589ae4`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-139.md`. It
extends the same private bounded layer resolver to standalone, case-insensitive
`revert-layer` for inherited `text-transform`, `font-weight`, `font-style`, and
`word-break`, preserving finite public values, parent/root fallback, fixed-cell
layout, wrapping, display-list, raster, overflow, capture, hit-test, and
semantic/source-order owners. Unicode case mapping, font metrics, other
word-break modes, multiple origins, and browser-wide text conformance remain
outside the boundary. Focused parser/cascade and integration tests, full-native
integration/library tests, strict affected-package Clippy, formatting, and
static documentation gates passed locally; exact evidence and cleanup are
recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 140 implementation is complete in `7d40cf87` (design
`34f8ec1a`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-140.md`. It
extends the same private bounded layer resolver to standalone, case-insensitive
`revert-layer` for inherited `word-spacing` and `letter-spacing`, preserving
finite non-negative pixel values, inherited/root fallback, and the existing
spacing, wrapping, alignment, display-list, raster, overflow, capture,
hit-test, and semantic/source-order owners. Negative/relative/percentage/
fractional spacing, cross-fragment semantics, font metrics, multiple origins,
and browser-wide text conformance remain outside the boundary. Focused,
full-native, affected-library, strict Clippy, formatting, and static
documentation gates passed locally; exact evidence and cleanup are recorded in
the task. Remote CI remains pending because the checkout is local-only.
The dependency-ordered 141 implementation is complete in `271bfaf2` (design
`0d1f7281`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-141.md`. It
extends the same private bounded layer resolver to standalone,
case-insensitive `revert-layer` for inherited `vertical-align`, preserving
finite `baseline|top|middle|bottom` values, inherited/root fallback, and the
existing inline line-item, text-fragment, display-list, raster, overflow,
capture, hit-test, and semantic/source-order owners. Baseline metrics, lengths,
percentages, bidi, writing modes, multiple origins, and browser-wide text
conformance remain outside the boundary. Focused parser/cascade and
integration tests, full-native integration/library tests, strict affected-
package Clippy, formatting, and static documentation gates passed locally;
exact evidence and cleanup are recorded in the task. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 142 implementation is complete in `be860447` (design
`2794365f`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-142.md`. It
extends the same private bounded layer resolver to standalone,
case-insensitive `revert-layer` for the local `text-indent` and
`text-overflow` owners, preserving finite non-negative fixed-pixel indentation,
`clip|ellipsis`, local `0px`/`clip` fallbacks, and the existing first-line flow,
eligible clipped-nowrap truncation, text-fragment, display-list, raster,
overflow, capture, hit-test, and semantic/source-order owners. Negative or
hanging indentation, percentages, font-relative units, inherited
text-overflow, marker customization, multiple origins, and browser-wide text
conformance remain outside the boundary. Focused parser/cascade and
integration tests, full-native integration/library tests, strict affected-
package Clippy, formatting, and static documentation gates passed locally;
exact evidence and cleanup are recorded in the task. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 143 implementation is complete in `b55751da` (design
`edc29d7c`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-143.md`. It
extends the same private bounded layer resolver to standalone, case-insensitive
`revert-layer` for local `width`, `height`, `min-width`, `max-width`,
`min-height`, and `max-height`, preserving finite non-negative pixel dimensions,
absent local fallbacks, and the existing box-model, normal-flow, flex, overflow,
capture, hit-test, display-list, raster, and semantic/source-order owners.
Percentages, negative dimensions, intrinsic sizing, aspect ratio, multiple
origins, and browser-wide CSS sizing conformance remain outside the boundary.
Focused parser/cascade and integration tests, full-native integration/library
tests, strict affected-package Clippy, formatting, and static documentation
gates passed locally; exact evidence and cleanup are recorded in the task.
Remote CI remains pending because the checkout is local-only.
The dependency-ordered 144 implementation is complete in `7ce9c52c` (design
`255a1ac8`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-144.md`. It
extends the same private bounded layer resolver to standalone, case-insensitive
`revert-layer` for local `box-sizing`, physical padding and margin edges,
including shorthand/longhand rollback and bounded `margin:auto`, preserving
independent edge ownership, content-box/zero local fallbacks, and the existing
box-model, normal-flow, flex, overflow, capture, hit-test, display-list, raster,
and semantic/source-order owners. Percentages, negative/logical edges, margin
collapsing, multiple origins, and browser-wide box-model conformance remain
outside the boundary. Focused parser/cascade and integration tests, full-native
integration/library tests, strict affected-package Clippy, formatting, and
static documentation gates passed locally; exact evidence and cleanup are
recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 145 implementation is complete in `997d4aa7` (design
`553c5f89`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-145.md`. It
extends the same private bounded layer resolver to standalone,
case-insensitive `revert-layer` on local `background-color` and inherited
`color`, preserving independent paint-color candidate ownership,
`None`/inherited fallbacks, fill/text display-list and raster consumers, and
the existing text-decoration-color owner. Border-color, `currentColor`,
gradients, system colors, multiple origins, and browser-wide CSS color
conformance remain outside the boundary. Focused parser/cascade and
integration tests, full-native integration/library tests, strict affected-
package Clippy, formatting, and static documentation gates passed locally;
exact evidence and cleanup are recorded in the task. Remote CI remains
pending because the checkout is local-only.
The dependency-ordered 146 implementation is complete in `462d2a70` (design
`d1cd1eab`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-146.md`. It
extends standalone, case-insensitive `revert-layer` to local `overflow`,
`overflow-x`, and `overflow-y` through independent x/y candidates, preserving
the existing visible fallback and shared paint, viewport projection, point-hit,
root-overflow, capture, and semantic/source-order owners. Nested scrolling,
scrollbars, `visible`/`auto`/`scroll` used-value parity, multiple origins, and
browser-wide CSS overflow conformance remain outside the boundary. Focused
parser/cascade and integration tests, full-native integration/library tests,
strict affected-package Clippy, formatting, and static documentation gates
passed locally; exact evidence and cleanup are recorded in the task. Remote CI
remains pending because the checkout is local-only.
The dependency-ordered 147 implementation is complete in `74cc1cf9` (design
`f76720f7`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-147.md`. It
extends standalone, case-insensitive `revert-layer` to the local bounded
one-to-four-value integer `border-radius` shorthand, preserving the zero-corner
fallback and the existing rounded fill, border, point-hit, capture, raster,
overflow, and semantic/source-order owners. Elliptical, percentage,
corner-longhand, nested-clip, anti-aliasing, multiple-origin, and browser-wide
border-radius conformance remain outside the boundary. Focused, full-native,
affected-library, strict Clippy, formatting, and static documentation gates
passed locally; exact evidence and cleanup are recorded in the task. Remote CI
remains pending because the checkout is local-only.
The dependency-ordered 148 implementation is complete in `d3f89a6c` (design
`d882d846`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-148.md`. It
extends the same private bounded layer resolver to standalone,
case-insensitive `revert-layer` on the existing local 8-bit `opacity` owner,
preserving the full-opacity fallback, reduced-opacity group markers and
software compositing, and the existing layout, point-hit, capture, raster,
overflow, and semantic/source-order owners. Inherited opacity,
stacking-context/blending parity, filters, animation, multiple origins, and
browser-wide opacity conformance remain outside the boundary. Focused parser/
cascade and integration tests, full-native integration/library tests, strict
affected-package Clippy, and formatting passed locally. Static documentation
gates passed with 562 Markdown documents, 83 current documents, 57
previous-version hits, 656 semantic-audit hits, and 0 current-claim failures.
Documentation coverage passed with 562 Markdown files, 345 full-product MCP
tools (100 browser-only), 17 examples, and 22 public modules; depth passed
with 93 guides and 19 substantive contracts; parity passed for 14 capabilities
across 4 targets; TUI passed at 15 implementation help keys/63 documentation
markers; adapters passed at 5; reliability passed at 6 scenarios across 4
targets; and Web IR passed at 8 fixtures/8 scenarios/11 categories. Remote CI
remains pending because the checkout is local-only.
The dependency-ordered 149 implementation is complete in `6a7dc305`, with the
diagnostic compatibility fix in `3072f6e5` (design `bd3b87b3`), and is recorded
in `internal-docs/docs/plan/tasks/native-engine-149.md`. It reuses the same private bounded
layer resolver for standalone, case-insensitive `revert-layer` on the existing
local `display` and `visibility` owners, preserving the normal-flow
`display:auto`/visible fallbacks and the existing hidden-subtree, normal-flow,
point-hit, display-list, capture, raster, and semantic/source-order owners.
Inherited visibility, display decomposition, formatting-context parity,
table/ruby/flow-root details, animation, multiple origins, and browser-wide
CSS display/visibility conformance remain outside the boundary. Focused parser/
cascade and integration tests, full-native integration/library tests, strict
affected-package Clippy, feature rustdoc, formatting, and diff checks passed
locally; final static documentation evidence is recorded in the task. Remote
CI remains pending because the checkout is local-only.
The dependency-ordered 150 implementation is complete in `1fdbe75d` (design
`27cf6c1a`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-150.md`. It
reuses the same private bounded layer resolver for standalone, case-insensitive
`revert-layer` on the existing physical `border`, `border-top`,
`border-right`, `border-bottom`, and `border-left` owners, preserving the
zero-width/no-paint fallback and the existing box-model inset, border
display-list, capture, raster, point-hit, and semantic/source-order owners.
Logical sides, border-image, gradients, other border styles, animation,
multiple origins, and browser-wide CSS border conformance remain outside the
boundary. Focused parser/cascade and integration tests, full-native
integration/library tests, strict affected-package Clippy, feature rustdoc,
formatting, and diff checks passed locally; final static documentation evidence
is recorded in the task. Remote CI remains pending because the checkout is
local-only.
The dependency-ordered 151 implementation is complete in `c26482b7` (design
`4f23d85a`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-151.md`. It adds
standalone, case-insensitive `border-color` and physical
`border-top-color|border-right-color|border-bottom-color|border-left-color`
with one-to-four-value expansion, independent private per-side color
candidates, same-block declaration order, and `revert-layer` rollback, while
preserving the existing border width/style, zero-width, box-model,
display-list, capture, raster, point-hit, and semantic/source-order owners.
Logical sides, standalone border-width/style, `currentColor`, gradients,
border-image, animation, multiple origins, `!important` inversion, and
browser-wide border conformance remain outside the boundary. Focused parser/
cascade and integration tests, full-native integration/library tests, strict
Clippy, feature rustdoc, two-crate check/build, formatting, and static
documentation gates are recorded in the task; remote CI remains pending
because the checkout is local-only.
The dependency-ordered 152 implementation is complete in `7dfcc7f5` (design
`ff4d7803`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-152.md`. It adds
standalone, case-insensitive `border-width` and physical
`border-top-width|border-right-width|border-bottom-width|border-left-width`
with one-to-four-value expansion, an independent private per-side width
stream, and `revert-layer` rollback, while preserving the existing border
style/color, zero-width, box-model, display-list, capture, raster, point-hit,
and semantic/source-order owners. Width-only declarations do not invent a
style or paint a border. Standalone border-style, logical sides, `currentColor`,
gradients, border-image, fractional/percentage widths, animation, multiple
origins, `!important` inversion, and browser-wide border conformance remain
outside the boundary. Focused parser/cascade and integration tests, full-native
integration/library tests, strict Clippy, feature rustdoc, two-crate
check/build, formatting, and static documentation gates are recorded in the
task; remote CI remains pending because the checkout is local-only.
The dependency-ordered 153 implementation is complete in `6169cabc` (design
`77d81fdc`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-153.md`. It adds
standalone, case-insensitive `border-style` and physical
`border-top-style|border-right-style|border-bottom-style|border-left-style`
with one-to-four-value expansion, an independent private per-side style
stream, same-block declaration order, and `revert-layer` rollback. Resolved
width, style, and color components compose only after their independent
resolution; width-only or style-only declarations cannot invent missing paint
components. Existing zero-width/no-paint, box-model, display-list, capture,
raster, point-hit, and semantic/source-order owners remain unchanged. `none`,
logical sides, `currentColor`, gradients, border-image, unsupported styles,
animation, multiple origins, `!important` inversion, and browser-wide border
conformance remain outside the bounded surface. Focused parser/cascade and
integration tests, full-native integration/library tests, strict Clippy,
feature rustdoc, two-crate check/build, formatting, and static documentation
gates are recorded in the task; remote CI remains pending because the checkout
is local-only.
The dependency-ordered 154 implementation is complete in `875cdad8` (design
`e7c9ad40`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-154.md`. It adds
explicit physical `border-style:none` to the one-to-four-value shorthand and
four physical style longhands through a private no-paint sentinel, so a
winning `none` blocks lower styles and converts to the existing no-side/
zero-width behavior before layout and artifacts. The public paint enum and
display-list schema remain unchanged; `hidden`, other border styles, logical
sides, `currentColor`, gradients, border-image, and browser-wide border
conformance remain outside the boundary. Focused parser/cascade and artifact
integration tests, full-native integration/library tests, strict Clippy,
feature rustdoc, two-crate check/build, formatting, and static documentation
gates passed locally; exact evidence and bounded target cleanup are recorded
in the task. Remote CI remains pending because the checkout is local-only.
The dependency-ordered 155 implementation is complete in `2b07f109` (design
`37126fa1`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-155.md`. It adds
explicit physical `border-style:hidden` to the bounded one-to-four-value
shorthand and four physical style longhands through a distinct private
no-paint sentinel. In the current non-table engine, a winning `hidden` blocks
lower styles and uses the same no-side/zero-width result as `none`, while
retaining a private distinction for future collapsed-table conflict
resolution. Public enums and display-list schemas remain unchanged; table
conflict resolution and other border styles remain outside the boundary.
Focused parser/cascade and artifact integration tests, full-native integration/
library tests, strict Clippy, feature rustdoc, two-crate check/build,
formatting, and static documentation gates passed locally; exact evidence and
bounded target cleanup are recorded in the task. Remote CI remains pending
because the checkout is local-only.
The dependency-ordered 156 implementation is complete in `5270d013` (design
`13c8e90f`) and is recorded in `internal-docs/docs/plan/tasks/native-engine-156.md`. It batches the
painted physical styles `double`, `groove`, `ridge`, `inset`, and `outset`
through the bounded style parser, public computed paint enum, and deterministic
software replay. Integer-pixel double stripes and two-tone/edge-directed
shading are explicit native rules, not browser-fidelity claims; the existing
display-list shape, clipping, capture, point-hit, and semantic/source-order
owners remain stable. Logical sides, table conflict resolution, gradients,
border images, and other general CSS border conformance remain outside the
boundary. Focused/full-native/library, strict Clippy, rustdoc, two-crate,
formatting, and static documentation gates are recorded in the task; remote CI
remains pending because the checkout is local-only.
The completed dependency-ordered 157 slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-157.md`; design is `ab9d6628` and implementation
is `fb2c56a2`. It accepts only exact case-insensitive omitted-component `none`
in the complete and physical border shorthands, routes it through a private
declaration wrapper into the existing no-paint style stream, and preserves the
current public/artifact schemas. Width and color do not receive synthetic
candidates, so a winning `none` blocks paint while a later bounded
`revert-layer` can expose an existing lower painted component. Arbitrary
omitted-component defaults, `border:hidden`, CSS-wide resets, table conflict
resolution, and browser-wide border conformance remain outside the boundary.
Focused/full-native/library, strict Clippy, rustdoc, two-crate, formatting,
and static documentation gates passed locally; exact target cleanup is recorded
in the task. Remote CI remains pending because the branch is local-only.
The completed dependency-ordered 158 slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-158.md`; design is `6041a479` and implementation
is `f04623fc`. It accepts only exact case-insensitive omitted-component
`hidden` in the complete and physical border shorthands, routes it through the
existing private hidden style stream, and preserves the current public/artifact
schemas and future table-conflict distinction. Width and color do not receive
synthetic candidates, so a winning `hidden` blocks paint while a later bounded
`revert-layer` can expose an existing lower painted component. Arbitrary
omitted-component defaults, CSS-wide resets, logical sides, table conflict
resolution, and browser-wide border conformance remain outside the boundary.
Focused/full-native/library, strict Clippy, rustdoc, two-crate, formatting, and
static documentation gates passed locally; exact target cleanup is recorded in
the task. Remote CI remains pending because the branch is local-only.
The completed dependency-ordered 159 slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-159.md`; design is `bdbdb208` and implementation
is `329b3cfb`. It accepts bounded complete `Npx hidden color` values for the
complete and physical border shorthands, carries declared width/color through
private component candidates, maps only style to the existing private hidden
sentinel, and keeps public/artifact schemas unchanged. Width and color cannot
resurrect a hidden side in current non-table composition, while a later
bounded `revert-layer` can expose a lower painted style with the retained
complete components. Arbitrary omitted defaults, CSS-wide resets, logical
sides, table conflict resolution, and browser-wide border conformance remain
outside the boundary. Focused/full-native/library, strict Clippy, rustdoc,
two-crate, formatting, and static documentation gates passed locally; exact
target cleanup is recorded in the task. Remote CI remains pending because the
branch is local-only.
The completed dependency-ordered `native-engine-160` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-160.md`; design is `bf1a7236` and implementation
is `a880c570`. It accepts bounded complete `Npx none color` values on the
complete and physical border shorthands, carries declared width/color through
private component candidates, projects only the existing private `None` style
sentinel, and keeps current non-table composition no-paint/no-side with public
schemas unchanged. Exact omitted-component none/hidden, complete hidden and
painted values, and standalone `revert-layer` remain supported. Arbitrary
omitted defaults, CSS-wide resets, logical sides, table conflict resolution,
and browser-wide border conformance remain outside the boundary. Focused,
full-native/library, strict Clippy, rustdoc, two-crate, formatting, static
documentation, and bounded cleanup gates are recorded in the task; remote CI
remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-161` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-161.md`; design is `c5a58f29` and implementation
is `299de40d` with the test-lint follow-up `2042fb3e`. It adds standalone
physical `border-color` and `border-top|right|bottom|left-color` `currentColor`
substitution through private declaration state, resolving against the existing
element/inherited color owner while keeping public/artifact schemas and broader
CSS color semantics unchanged. Focused, full-native/library, strict Clippy,
rustdoc, two-crate, formatting, static documentation, and bounded cleanup gates
passed locally; exact evidence is recorded in the task. Remote CI remains
pending because the checkout is local-only.
The completed dependency-ordered `native-engine-162` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-162.md`; design is `4272f0fa` and implementation
is `44b887c4`. It extends the private deferred-color path to complete physical
`Npx <style> currentColor` values for painted, `none`, and `hidden` forms,
resolving explicit current color from the local or inherited element color while
preserving concrete public border values and the existing no-paint behavior.
Omitted width/style defaults, logical sides, broader color semantics, and
browser-wide border conformance remain outside the boundary. Focused,
full-native/library, strict Clippy, rustdoc, two-crate, formatting, static
documentation, and bounded cleanup gates are recorded in the task; remote CI
remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-163` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-163.md`; design is `764e0c86` and implementation
is `7a406855`. It extends the same private deferred-color boundary to
`background-color: currentColor`, resolving against the element's local or
inherited `color` only at computed-style construction while preserving the
public `Option<NativeColor>` fill surface and all existing
layout/display-list/capture/raster/hit/semantic owners. `color: currentColor`,
gradients, images, system colors, color spaces, percentages, CSS-wide reset
machinery, and browser-wide color conformance remain outside the boundary.
Focused/full-native/library, strict Clippy, rustdoc, two-crate, package,
formatting, static documentation, workspace all-target/all-feature, and bounded
cleanup gates passed locally; exact evidence is recorded in the task. Remote CI
remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-164` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-164.md`; design is `e11821c5`, implementation is
`cceb61bf`, the diagnostics follow-up is `005083c3`, and synchronized product
documentation is `2960ecc5`. It extends the private deferred-color boundary to
local `text-decoration-color: currentColor`, resolving against the element's
local or inherited `color` while preserving the public `Option<NativeColor>`,
separate glyph/decoration paint owners, and all existing text artifact
schemas. Focused/full-native/library, strict Clippy, rustdoc, two-crate,
package, formatting, static documentation, workspace all-target/all-feature,
and bounded cleanup gates passed locally; exact evidence is recorded in the
task. Gradients, images, system colors, color spaces, percentages, animations,
multiple origins, `color: currentColor`, and browser-wide text-color
conformance remain outside the completed boundary. Remote CI remains pending
because the checkout is local-only.
The completed dependency-ordered `native-engine-165` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-165.md`; design is `75544c39`, implementation is
`f7b5fd4e`, and synchronized product documentation is `01438316`. It extends
the private color owner to local `color: currentColor`, resolving the
self-reference from the already-computed inherited color or bounded initial
black fallback while preserving the optional public color value and all
existing paint consumers. Focused/full-native/library, strict Clippy, rustdoc,
two-crate, package, formatting, static documentation, workspace
all-target/all-feature, and bounded cleanup gates passed locally; exact
evidence and cleanup are recorded in the task. Gradients, images, system
colors, color spaces, percentages, custom-property graphs, CSS-wide reset
machinery beyond the existing `revert-layer`, multiple origins, animation,
and browser-wide color conformance remain outside the completed boundary.
Remote CI remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-166` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-166.md`; design is `d148f766`, implementation is
`b57ba2b8`, and synchronized current product documentation is `d26a9059`. It
extends the private inherited color owner with exact case-insensitive
`inherit`, `unset`, `initial`, and one-author-origin `revert`, resolving the
inherited forms through the bounded parent-color/black-root fallback and
resetting `initial` to black while preserving the optional public color value
and all existing paint consumers. Focused/full-native/library, strict Clippy,
rustdoc, two-crate, package, formatting, static documentation, workspace
all-target/all-feature, and bounded cleanup gates passed locally; exact
evidence is recorded in the task. Multiple origins, `!important` inversion,
gradients, images, system colors, color spaces, percentages, custom-property
graphs, animation, and browser-wide color conformance remain outside the
completed boundary. Remote CI remains pending because the checkout is
local-only.
The completed dependency-ordered `native-engine-167` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-167.md`; design is
`9e143200`, implementation is `1ae1f103`, and synchronized current product
documentation is `debd6ab4`. It extends the private non-inherited background
owner with exact case-insensitive `inherit`, `unset`, `initial`, and
one-author-origin `revert`, carrying only the parent's optional concrete fill
for explicit `inherit` and preserving no-fill `None` for reset forms and
ordinary omission. Focused/full-native/library, strict Clippy, rustdoc,
two-crate, package, formatting, static documentation, workspace
all-target/all-feature, and bounded cleanup gates passed locally; exact
evidence is recorded in the task. Multiple origins, `!important` inversion,
gradients, images, system colors, color spaces, percentages, custom-property
graphs, animation, and browser-wide background conformance remain outside the
completed boundary. Remote CI remains pending because the checkout is
local-only.
The completed dependency-ordered `native-engine-168` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-168.md`; design is `0bb67e8b`, implementation is
`4521f151`, and synchronized current product documentation is `2184d98`. It
extends local `text-decoration-color` with exact case-insensitive `inherit`,
`unset`, `initial`, and one-author-origin `revert`, copying only the parent's
effective concrete decoration color for explicit `inherit` and resolving reset
forms to the current element color. Omission remains the public `None` and
glyph-color fallback; `currentColor`, `revert-layer`, separate glyph/line
paint, and all text artifact owners remain intact. Focused/full-native/library,
strict Clippy, rustdoc, two-crate, package, formatting, static documentation,
workspace all-target/all-feature, and bounded cleanup gates passed locally;
exact evidence is recorded in the task. Multiple origins, `!important`
inversion, gradients, images, system colors, color spaces, percentages,
custom-property graphs, animation, and browser-wide text-decoration
conformance remain outside the completed boundary. Remote CI remains pending
because the checkout is local-only.
The completed dependency-ordered `native-engine-169` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-169.md`; design is `b88177dc`, implementation is
`4d9e6979`, test-fixture corrections are `a0e77c84` and `801f7b19`, and
synchronized current product documentation is `07ba3dc4`. It extends the
physical `border-color` shorthand and four color longhands with exact
case-insensitive `inherit`, `unset`, `initial`, and one-author-origin `revert`.
Only explicit `inherit` copies the parent's effective top/right/bottom/left
colors; reset forms resolve to the current element color and ordinary omission
retains the black side fallback. Existing `currentColor`, `revert-layer`,
width/style composition, border geometry, and all artifact owners remain
unchanged. Focused/full-native/library, strict Clippy, rustdoc, two-crate,
package, formatting, static documentation, workspace all-target/all-feature,
and bounded cleanup gates passed locally. Multiple origins, `!important`
inversion, logical sides, table conflict resolution, gradients, images,
animation, and browser-wide border conformance remain outside the completed
boundary. Remote CI remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-171` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-171.md`; implementation is `67e04c0d`. It extends
the physical `border-style` shorthand and four style longhands with exact
case-insensitive `inherit`, `unset`, `initial`, and one-author-origin `revert`.
Only explicit `inherit` copies the parent's effective top/right/bottom/left
styles, including private `none`/`hidden` and styles from unpainted or
zero-width parents; reset forms resolve to private `none` and ordinary
omission retains the no-style fallback. Existing `revert-layer`, width/color
composition, border geometry, and all display, capture, raster, point-hit,
semantic, and public/artifact owners remain unchanged. Focused/full-native/
library, strict Clippy, rustdoc, two-crate, package, formatting, static
documentation, workspace all-target/all-feature, and bounded cleanup gates
passed locally. Mixed CSS-wide/style shorthand, logical sides, table conflict
resolution, multiple origins, and browser-wide border conformance remain
outside the completed boundary. Remote CI remains pending because the checkout
is local-only.
The completed dependency-ordered `native-engine-172` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-172.md`; implementation is `b0bbe45a`. It extends
the physical `border-radius` shorthand with exact case-insensitive `inherit`,
`unset`, `initial`, and one-author-origin `revert`, copying only explicit
effective parent radii while reset and ordinary omission retain the default
zero-corner fallback. Existing bounded one-to-four-value expansion,
`revert-layer`, rounded geometry, display replay, raster, point-hit, capture,
and semantic/source-order owners remain unchanged. Focused/full-native/library
tests pass locally; remaining certification evidence is recorded in the task.
Mixed CSS-wide/concrete or slash-separated radii, corner longhands, elliptical
and percentage radii, multiple origins, and browser-wide border conformance
remain outside the completed boundary. Remote CI remains pending because the
checkout is local-only.
The completed dependency-ordered `native-engine-173` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-173.md`; implementation is `f5f53cec`. It adds
exact case-insensitive `inherit`, `unset`, `initial`, and one-author-origin
`revert` to the complete physical `border`, `border-top`, `border-right`,
`border-bottom`, and `border-left` shorthands by projecting private values into
the existing width/style/color candidate streams. Explicit `inherit` copies
effective parent side values, while reset forms project zero-width, private
`none`, and `currentColor` so later component declarations can compose;
ordinary omission remains omission and mixed CSS-wide/concrete forms remain
unsupported. Existing concrete/omitted-component forms, `revert-layer`,
box-model geometry, display replay, raster, point-hit, capture, and semantic
owners remain unchanged. Focused/full-native/library, strict Clippy,
warning-denied rustdoc, paired-crate check/build, packaging, static
documentation, and workspace all-target/all-feature gates pass locally; exact
evidence is recorded in the task. Logical sides, table conflict resolution,
multiple origins, `!important` inversion, and browser-wide border conformance
remain outside the completed boundary. Remote CI remains pending because the
checkout is local-only.
The completed dependency-ordered `native-engine-174` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-174.md`; implementation is `f6953813`, with the
strict-cascade cleanup at `23b09864`. It adds bounded horizontal-tb logical
`border-block`, `border-block-start`, `border-block-end`, `border-inline`,
`border-inline-start`, and `border-inline-end` shorthands plus their
width/style/color component families. Block start/end map to physical
top/bottom; inline start/end map through the resolved inherited `direction` to
left/right for `ltr` and right/left for `rtl`. Logical declarations project
into the existing physical candidate streams, preserving component
composition, layer/source-order precedence, `currentColor`, CSS-wide values,
and `revert-layer` while reusing box-model, display-list, capture, raster,
point-hit, and semantic/source-order owners. Vertical writing modes, logical
radius, border-image, gradients, table conflict resolution, multiple origins,
and browser-wide logical-border conformance remain outside the completed
boundary. Focused/full-native/library, strict Clippy, warning-denied rustdoc,
paired-crate check/build, and formatting gates pass locally; package, static,
workspace, and cleanup evidence is recorded in the task. Remote CI remains
pending because the checkout is local-only.
The completed dependency-ordered `native-engine-175` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-175.md`; implementation is `2b082ddf`, with the
resolver/test-shape correction at `e6f3259d`. It adds the four physical
`border-radius` corner longhands through private per-corner candidate streams,
preserving shorthand/longhand source order, bounded CSS-wide values,
`revert-layer`, and the existing rounded layout/display/capture/raster/
point-hit/semantic owners. Focused/full-native/library, strict Clippy,
warning-denied rustdoc, paired-crate check/build, packaging, static
documentation, workspace all-target/all-feature, security/fuzz, and formatting
gates pass locally; exact evidence and bounded cleanup are recorded in the
task. Logical corner names, writing-mode-dependent mapping, percentages,
elliptical radii, and browser corner fidelity remain outside the completed
boundary. Remote CI remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-176` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-176.md`; implementation is `6543b2b6`. It adds
the four bounded logical corner longhands through horizontal-tb ltr/rtl
direction-aware projection into the completed physical per-corner candidate
streams, preserving source order, CSS-wide values, `revert-layer`, and all
existing rounded consumers. Focused/full-native/library, strict Clippy,
warning-denied rustdoc, paired-crate check/build, packaging, static
documentation, workspace all-target/all-feature, security/fuzz, and formatting
gates pass locally; exact evidence and bounded cleanup are recorded in the
task. Vertical writing modes, text orientation, percentages, elliptical radii,
and browser logical-radius fidelity remain outside the completed boundary.
Remote CI remains pending because the checkout is local-only.
The completed dependency-ordered `native-engine-177` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-177.md` and implemented in `46f6499a`. It gives
the physical and horizontal-tb logical radius family bounded author-origin
`!important` priority through a private reversed named-layer partition:
important radius declarations beat normal radius declarations, earliest named
important layers win, and unlayered important declarations remain the lowest
important bucket. The radius value grammar and all rounded layout, display,
capture, raster, point-hit, and semantic owners remain unchanged. General
`!important` semantics for other properties, multiple origins, transitions,
animations, vertical writing modes, elliptical/percentage radii, and browser
conformance remain outside this slice. Slice-local certification passed;
issue-level final gates, cleanup, and remote CI remain pending.

The completed dependency-ordered `native-engine-178` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-178.md` and implemented in `1292538c`. It
extends bounded author-origin `!important` priority to `background-color`,
inherited `color`, and `text-decoration-color` through private reversed
named-layer partitions. Existing value grammar, inheritance/defaulting,
fill/glyph/decoration artifacts, public schemas, and the two-crate boundary
remain unchanged. Border color and other properties do not receive priority
semantics in this slice. Slice-local certification and task-specific cleanup
passed; issue-level final gates, final cleanup, and remote CI remain pending.

The completed dependency-ordered `native-engine-179` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-179.md` and implemented in `ed1cda27`. It
extends bounded author-origin `!important` priority to the standalone physical
`border-color` shorthand and four physical color longhands through private
reversed named-layer partitions. Existing four-side color resolution,
currentColor/CSS-wide/revert-layer behavior, border width/style composition,
artifacts, public schemas, and the two-crate boundary remain unchanged.
Complete/side border shorthands and logical border-color remain outside this
slice. Slice-local certification passed; final documentation audit and
task-specific cleanup are recorded in the task. Issue-level final gates and
remote CI remain pending.

The completed dependency-ordered `native-engine-180` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-180.md` and implemented in `491f65fe`, with the
strict-lint follow-up at `100d1888`. It extends bounded author-origin
`!important` priority to the six supported horizontal-tb logical border-color
declarations while preserving their existing `ltr`/`rtl` projection into
physical sides. Complete border shorthands, border width/style, vertical
writing modes, and other properties remain outside this slice. Slice-local
certification passed; final documentation audit and task-specific cleanup are
recorded in the task. Issue-level final gates and remote CI remain pending.
The completed dependency-ordered `native-engine-181` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-181.md` and implemented in `436dd02a`. It
extends bounded author-origin `!important` priority to the standalone physical
`border-width` shorthand and four physical width longhands while preserving
one-to-four-value expansion, independent per-side resolution, and the existing
width/style/color consumers. Complete/side border shorthands, logical border
width, border style/color, vertical writing modes, and other properties remain
outside this slice. Focused, full-native, feature-library, strict Clippy,
warning-denied rustdoc, current documentation audits, and task-specific
cleanup pass locally; issue-level final gates and remote CI remain pending
until issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-182` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-182.md` and implemented in `008a5766`. It
extends bounded author-origin `!important` priority to the standalone physical
`border-style` shorthand and four physical style longhands while preserving
one-to-four-value expansion, independent per-side no-paint/paint resolution,
and the existing width/style/color consumers. Complete/side border shorthands,
logical border style, border width/color, vertical writing modes, and other
properties remain outside this slice. Focused, full-native, feature-library,
strict Clippy, warning-denied rustdoc, current documentation audits, and
task-specific cleanup pass locally; issue-level final gates and remote CI
remain pending until issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-183` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-183.md` and implemented at `6013d0c5`. It extends
the bounded author-origin `!important` partition to the six supported
horizontal-tb logical border-width declarations, preserving their resolved
`ltr`/`rtl` projection into physical width streams. Complete/side border
shorthands, logical border style, vertical writing modes, and other properties
remain outside this slice. Focused, full-native, feature-library, strict
Clippy, warning-denied rustdoc, and current documentation audits pass locally;
issue-level final gates and remote CI remain pending until issue #40 reaches
its final validation boundary.

The completed dependency-ordered `native-engine-184` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-184.md` and implemented at `26fd347a`. It
extends the bounded author-origin `!important` partition to the six supported
horizontal-tb logical border-style declarations, preserving their private
`none`/`hidden` behavior and resolved `ltr`/`rtl` projection into physical
style streams. Complete/side border shorthands, logical border width/color,
vertical writing modes, and other properties remain outside this slice.
Focused, full-native, feature-library, strict Clippy, warning-denied rustdoc,
and current documentation audits pass locally; issue-level final gates and
remote CI remain pending until issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-185` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-185.md` and implemented at `bfcb6dc9`. It extends
the bounded author-origin `!important` partition to the complete physical
`border` shorthand and the four physical side-border shorthands by carrying
one private importance bit per side into the existing doubled width/style/color
component streams. This preserves independent component composition,
CSS-wide/omitted `none`/`hidden`/`revert-layer` behavior, physical layout and
paint consumers, public schemas, and the two-crate boundary. Logical complete
shorthands, vertical writing modes, and browser-wide border conformance remain
outside this slice. Focused, full-native, feature-library, strict Clippy,
warning-denied rustdoc, current documentation audits, and task-specific
cleanup pass locally; issue-level final gates and remote CI remain pending until
issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-186` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-186.md` and implemented at `274441e1`, with the
strict-lint helper correction at `758b891a`. It extends the bounded
author-origin `!important` partition to the six supported horizontal-tb logical
complete/side border shorthands by carrying one private importance bit per
logical side into the existing doubled width/style/color component streams
before resolved `ltr`/`rtl` projection. This preserves independent component
composition, CSS-wide/omitted `none`/`hidden`/`revert-layer` behavior, logical
direction mapping, physical layout and paint consumers, public schemas, and
the two-crate boundary. Vertical writing modes and browser-wide logical-border
conformance remain outside this slice. Focused, full-native, feature-library,
strict Clippy, warning-denied rustdoc, current documentation audits, and
task-specific cleanup pass locally; issue-level final gates and remote CI
remain pending until issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-187` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-187.md` and implemented at `65883117`. It
extends the bounded author-origin `!important` partition to the supported
text-flow and text-decoration declarations through a private doubled text
partition, preserving important-over-normal ordering, reversed named-layer
priority, inline important precedence, invalid-later preservation,
inherited/local fallbacks, and `revert-layer` rollback. Existing layout,
decoration, raster, capture, hit, diagnostics, schema, dependency, default,
and two-crate owners remain unchanged. Display/visibility/opacity, flex/gap,
dimensions/box model, overflow, multiple origins, transitions, animations,
vertical writing modes, and browser-wide CSS conformance remain outside this
bounded slice. Focused, full-native, feature-library, strict Clippy,
warning-denied rustdoc, current documentation audits, and task-specific
cleanup pass locally; issue-level final gates and remote CI remain pending
until issue #40 reaches its final validation boundary.

The completed dependency-ordered `native-engine-188` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-188.md` and implemented at `ca0b47bd`. It extends
the bounded author-origin `!important` partition to local `display`,
`visibility`, and `opacity` through a private doubled local partition,
preserving important-over-normal ordering, reversed named-layer priority,
inline important precedence, invalid-later preservation, and `revert-layer`
rollback through the existing hidden-subtree, semantic, layout, display-list,
raster, capture, and point-hit owners. Flex/gap, dimensions/box model,
overflow, other properties, dependencies, defaults, and the two-crate boundary
remain unchanged. Scoped check, focused units/integration, full native
integration (226/226), strict Clippy, warning-denied rustdoc, and formatting
gates pass locally; final issue-level gates and remote CI remain pending.

The completed dependency-ordered `native-engine-189` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-189.md` and implemented at `94724ab0`. It extends
the bounded author-origin `!important` partition to the normal-only flex and
gap declarations through private doubled flex candidate arrays and important-
aware gap partitions. `place-content`, `flex-flow`, and `flex` carry their
priority through bounded shorthand expansion; important-over-normal ordering,
reversed named-layer priority, inline precedence in the unlayered important
bucket, invalid-later preservation, independent gap-axis source order, and
`revert-layer` rollback are preserved through the existing row/column/wrap,
overflow, layout, display-list, raster, capture, and point-hit consumers.
Dimensions/box model, overflow priority, other properties, dependencies,
defaults, multiple origins, and browser-wide CSS conformance remain outside
this slice. Scoped check, focused units/integration, full native integration
(227/227), strict Clippy, warning-denied rustdoc, and formatting pass locally;
final static, paired-crate, package, workspace, security/fuzz, cleanup,
issue-level, and remote-CI gates remain pending.

The completed dependency-ordered `native-engine-190` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-190.md` and implemented at `d5cc6e6b`. It extends
the bounded author-origin `!important` partition to the six normal-only local
dimension declarations through private doubled candidate arrays and per-
property importance bits. Important-over-normal ordering, reversed named-layer
priority, inline precedence in the unlayered important bucket, invalid-later
preservation, independent dimension streams, and `revert-layer` rollback flow
through the existing min/max, box geometry, clipping, hit-test, display-list,
raster, and PNG capture owners. Box-model declarations, overflow priority,
other properties, dependencies, defaults, multiple origins, and browser-wide
CSS sizing conformance remain outside this slice. Scoped check, focused units/
integration, full native integration (228/228), strict Clippy, warning-denied
rustdoc, and formatting pass locally; final static, paired-crate, package,
workspace, security/fuzz, cleanup, issue-level, and remote-CI gates remain
pending.

The completed dependency-ordered `native-engine-191` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-191.md` and implemented at `43e5f8c2`. It extends
the bounded author-origin `!important` partition to the normal-only physical
box-model declarations: `box-sizing`, four physical padding edges, and four
physical margin edges plus their shorthand forms. Important-over-normal
ordering, reversed named-layer priority, inline precedence in the unlayered
important bucket, per-edge shorthand/longhand source order, invalid-later
preservation, `auto` margin provenance, and `revert-layer !important` rollback
flow through the existing content-box/border-box, normal-flow/flex, overflow,
layout, display-list, raster, capture, point-hit, and semantic/source-order
owners. Logical edges, overflow priority, and general CSS conformance remain
outside this slice. Focused units, the dedicated integration fixture, full
native integration (229/229), strict Clippy, warning-denied rustdoc, and
formatting pass locally; final static, paired-crate, package, workspace,
security/fuzz, cleanup, issue-level, and remote-CI gates remain pending.

The completed dependency-ordered `native-engine-192` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-192.md` and implemented at `fc2c461e` (design
`7e693b79`). It extends the bounded author-origin `!important` partition to
the normal-only `overflow`, `overflow-x`, and `overflow-y` declarations through
private doubled x/y candidate streams and shorthand/x/y importance bits.
Important-over-normal ordering, reversed named-layer priority, inline
precedence in the unlayered important bucket, invalid-later preservation,
independent axis projection, and `revert-layer !important` rollback flow through
the existing clip, root-overflow, layout, display-list, raster, capture,
point-hit, and semantic/source-order owners. Nested scrolling, visible/auto/
scroll used-value parity, logical writing modes, multiple origins, and
browser-wide CSS overflow conformance remain outside this slice. Scoped check,
focused units/integration, full native integration (230/230), strict Clippy,
warning-denied rustdoc, and formatting pass locally; final static, paired-crate,
package, workspace, security/fuzz, cleanup, issue-level, and remote-CI gates
remain pending.

The completed dependency-ordered `native-engine-193` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-193.md` and implemented at `3e78c246` (design
`03bcf403`). It adds bounded horizontal-tb logical `padding-block`,
`padding-inline`, `margin-block`, and `margin-inline` shorthands plus their
block/inline start/end longhands. Resolved `ltr`/`rtl` direction projects the
logical edges into the existing physical per-edge candidate streams, preserving
important-over-normal ordering, reversed named-layer priority, inline-important
precedence, invalid-later behavior, same-rule physical/logical source order,
`auto` margin provenance, and `revert-layer` rollback through the existing
geometry, normal-flow/flex, overflow, display-list, raster, capture, point-hit,
and semantic/source-order owners. Logical `box-sizing`, vertical writing modes,
percentages, negative lengths, margin collapsing, positioning, CSS-wide reset
keywords, and browser-wide conformance remain outside this slice. Scoped check,
focused parser/integration tests, full native integration (231/231), strict
Clippy, warning-denied rustdoc, and formatting pass locally; final static,
paired-crate, package, workspace, security/fuzz, cleanup, issue-level, and
remote-CI gates remain pending.

The completed dependency-ordered `native-engine-194` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-194.md` and implemented at `5477fb79` (design
`e643a64c`). It adds standalone case-insensitive `initial`, `unset`, and
one-author-origin `revert` to `box-sizing`, physical padding/margin
shorthands and longhands, and the horizontal-tb logical padding/margin family.
These forms normalize to the existing content-box and zero-edge fallbacks,
while `revert-layer` remains a separate rollback candidate and terminal
`!important` behavior remains unchanged. Existing logical direction projection,
source order, geometry, normal-flow/flex, overflow, display-list, raster,
capture, point-hit, and semantic/source-order owners remain unchanged. Explicit
`inherit`, percentages, negative lengths, margin collapsing, positioning,
vertical writing modes, multiple origins, and browser-wide CSS-wide conformance
remain outside this slice. Scoped check, focused parser/integration tests, full
native integration (232/232), strict Clippy, warning-denied rustdoc, and
formatting pass locally; final static, paired-crate, package, workspace,
security/fuzz, cleanup, issue-level, and remote-CI gates remain pending.

The completed dependency-ordered `native-engine-195` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-195.md` and implemented at `0caad64b` (design
`a61b9c5f`). It adds standalone case-insensitive `inherit` to
`box-sizing`, physical padding/margin shorthands and longhands, and the
supported horizontal-tb logical padding/margin family. Physical inheritance
copies the parent's effective values, including private margin `auto`
provenance; logical inheritance reads the parent side in the parent's resolved
`ltr`/ `rtl` direction before projecting into the child's direction. Root
fallbacks, explicit non-inheritance, important/source-order and
`revert-layer` behavior remain bounded by the existing private cascade.
Percentages, negative lengths, margin collapsing, positioning, vertical writing
modes, additional logical properties, multiple origins, and browser-wide CSS
conformance remain outside this slice. Scoped check, focused parser/integration
tests, full native integration (233/233), strict Clippy, warning-denied
rustdoc, and formatting pass locally; final static, paired-crate, package,
workspace, security/fuzz, cleanup, issue-level, and remote-CI gates remain
pending.

The completed dependency-ordered `native-engine-196` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-196.md` and implemented at `fd6ee415` (design
`9231d17f`). It adds standalone case-insensitive `inherit` to the six local
dimension declarations, copying the parent's computed optional pixel value
through the existing private DOM style walk while keeping omitted dimensions
local and preserving explicit parent `None`/auto fallbacks. Important/source-
order behavior, invalid-later preservation, `revert-layer`, min/max,
content-box/border-box, normal-flow/flex, display-list, raster, PNG capture,
point-hit, and semantic/source-order owners remain bounded. Percentages,
negative lengths, intrinsic sizing, aspect ratio, margin collapsing, positioning,
vertical writing modes, additional origins, transitions, animations, and
browser-wide sizing conformance remain outside this slice. Scoped check,
focused unit/integration, full native integration (234/234), strict Clippy,
warning-denied rustdoc, formatting, static documentation truth/coverage/depth,
feature parity, TUI shortcut, and version-sync pass locally; paired-crate,
package, workspace, security/fuzz, cleanup, issue-level, and remote-CI gates
remain pending.

The completed dependency-ordered `native-engine-197` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-197.md` and implemented at `a0e102b5` (design
`7d71a50c`). It adds standalone case-insensitive `initial`, `unset`, and
one-author-origin `revert` to the six local dimension declarations. Winning
reset candidates resolve to the existing optional `None`/auto fallback without
falling through; `revert-layer` remains the separate lower-layer rollback
candidate. Omission, explicit `inherit`, important/source-order behavior,
invalid-later preservation, min/max, content-box/border-box, normal-flow/flex,
display-list, raster, PNG capture, point-hit, and semantic/source-order owners
remain bounded. Percentages, negative lengths, intrinsic sizing, aspect ratio,
margin collapsing, positioning, vertical writing modes, additional origins,
transitions, animations, and browser-wide sizing conformance remain outside
this slice. Scoped check, focused unit/integration, full native integration
(235/235), strict Clippy, warning-denied rustdoc, formatting, and static
documentation gates pass locally: release truth reports 611 Markdown documents
(83 current, 57 previous-version hits, 714 semantic audit hits, 0 current-claim
failures); coverage reports 611 Markdown files, 345 full-product MCP tools (100
browser-only), 17 examples, and 22 public modules; depth reports 93 current
guides and 19 substantive contracts; parity reports 14 capabilities across 4
targets; TUI reports 15 implementation help keys and 63 documentation markers;
version sync reports 0.3.14. Paired-crate, package, workspace, security/fuzz,
cleanup, issue-level, and remote-CI gates remain pending.

The completed dependency-ordered `native-engine-198` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-198.md` and implemented at `95a988d0` (design
`927cccca`). It adds standalone case-insensitive `inherit`, `initial`, `unset`,
and one-author-origin `revert` to inherited `white-space`, positive-pixel
`line-height`, `text-transform`, `font-weight`, `font-style`, `word-break`,
`vertical-align`, `word-spacing`, and `letter-spacing`. Parent/root fallback,
terminal reset behavior, invalid-later preservation, existing cascade priority,
and `revert-layer` distinction reuse the existing fixed-cell computed-style,
layout, display-list, raster, PNG, point-hit, semantic, and diagnostic owners;
the public schemas and two-crate boundary remain unchanged. Focused and full
native integration (236/236), feature-library tests with an explicit 8 MiB
test-thread stack (1019 passed, 1 ignored), strict Clippy, warning-denied
rustdoc, locked scoped check, and formatting pass locally. Static release truth
passes with 612 Markdown documents (83 current, 57 previous-version hits, 715
semantic audit hits, 0 current-claim failures); coverage, depth, parity, TUI,
and version-sync also pass with 612 Markdown files, 345 full-product MCP tools
(100 browser-only), 17 examples, 22 public modules, 93 current guides, 19
substantive contracts, 14 capabilities across 4 targets, 15 implementation
help keys, 63 documentation markers, and version `0.3.14`. The default-stack
library run reproduces the pre-existing large-Clap parser-test overflow.
Paired-crate, package, workspace, security/fuzz, cleanup, issue-level, and
remote-CI gates remain pending.

The completed dependency-ordered `native-engine-199` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-199.md` and implemented at `4771f352` (design
`4b02b41b`). It extends the inherited text-alignment and direction owners with
standalone case-insensitive `inherit`, `initial`, `unset`, and one-author-origin
`revert`, while retaining `revert-layer` as the named-layer rollback. Parent
and root fallbacks, terminal reset behavior, invalid-later preservation, and
the existing ltr/rtl logical projection remain bounded; the computed values
continue through the existing layout, display-list, raster, PNG, point-hit,
semantic, and diagnostic owners without public-schema or crate-boundary
changes. Focused cascade/parser/integration coverage and full native
integration (237/237) pass locally. The feature library, paired binaries,
strict Clippy, warning-denied rustdoc, workspace all-target/all-feature tests,
doctests, fuzz, package/install, security, static documentation, and
formatting gates also pass locally. The direct registry-backed dev package
verification remains blocked by the immutable public `glass-browser 0.3.14`
API surface; the canonical local patched/no-verify route and clean-install
transition gate pass. Exact temporary-target cleanup and issue synchronization
remain; remote CI is not claimed for this local-only checkout.

The completed dependency-ordered `native-engine-200` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-200.md` and implemented at `62525ec4` (design
`9eafebc9`). It extends the inherited `text-decoration-style` owner with
standalone case-insensitive `inherit`, `initial`, `unset`, and one-author-origin
`revert`, retaining `revert-layer` as the named-layer rollback. Parent/root
fallbacks, `solid` initial behavior, terminal reset semantics, invalid-later
preservation, and the existing finite decoration styles remain bounded; the
resolved value continues through the existing text display-list, fixed-cell
raster, PNG, and diagnostic owners without public-schema or crate-boundary
changes. Full native integration (238/238), the feature library (1,020 passed,
1 ignored), paired binaries, strict Clippy, warning-denied rustdoc, workspace
all-target/all-feature tests and doctests, fuzz, package, security, and
formatting gates pass locally. The direct
registry-backed dev package verification remains blocked by the immutable
public `glass-browser 0.3.14` API surface; the documented local patched/
no-verify route passes. Remote CI, push, release, tag, and registry
publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-201` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-201.md` and implemented at `ee7dae83` (design
`d9a763db`). It extends the inherited `text-decoration-thickness` owner with
standalone case-insensitive `inherit`, `initial`, `unset`, and one-author-origin
`revert`, retaining `revert-layer` as the named-layer rollback. Parent/root
fallbacks, `1px` initial behavior, terminal reset semantics, invalid-later
preservation, and the existing finite `1px|2px|3px|4px` geometry remain
bounded; resolved thickness continues through the existing text command,
display-list, capture, and fixed-cell raster owners without public-schema or
crate-boundary changes. Full native integration (239/239), the feature library
(1,021 passed, 1 ignored), paired binaries, strict Clippy, warning-denied
rustdoc, workspace tests/doctests, fuzz, package, security, and formatting
gates pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-202` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-202.md` and implemented at `65e3a76d` (design
`d435032c`). It extends the inherited `text-decoration-skip-ink` owner with
standalone case-insensitive `inherit`, `initial`, `unset`, and one-author-origin
`revert`, retaining `revert-layer` as the named-layer rollback. Parent/root
fallbacks, finite `auto|none` behavior, terminal reset semantics,
invalid-later preservation, and the same-run glyph intersection raster remain
bounded; the resolved value continues through the existing text command,
display-list, capture, diagnostic, and fixed-cell raster owners without
public-schema or crate-boundary changes. Full native integration (240/240),
the feature library (1,022 passed, 1 ignored), workspace all-target/all-feature
tests (1,023 passed, 1 ignored in the browser library; 240 native integration;
365 dev tests; 4 development-runtime tests; 15 PTY tests), doctests (4 browser,
1 dev), paired binaries, strict Clippy, warning-denied rustdoc, fuzz, package,
security, and formatting gates pass locally. Remote CI, push, release, tag, and
registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-203` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-203.md` and implemented at `73c00616` (design
`deeedd19`). It extends the inherited three-bit `text-decoration-line` owner,
including the existing bounded `text-decoration` shorthand route, with
standalone case-insensitive `inherit`, `initial`, `unset`, and one-author-origin
`revert`, retaining finite line combinations and `revert-layer` rollback.
Parent/root fallback, `none` initial behavior, terminal reset semantics,
invalid-later preservation, shorthand/longhand source order, display-list,
fixed-cell raster, PNG capture, diagnostics, and the two-crate boundary remain
bounded; full shorthand expansion and generic CSS-wide machinery remain
outside the contract. Full native integration (241/241) and the feature
library (1,023 passed, 1 ignored) pass locally. Remote CI, push, release, tag,
and registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-204` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-204.md` and implemented at `c82773e2` (design
`9473832f`). It extends the inherited signed `text-underline-offset` owner
with standalone case-insensitive `inherit`, `initial`, `unset`, and
one-author-origin `revert`, retaining finite `-4px..=4px` values and
`revert-layer` rollback. Parent/root fallback, zero-pixel initial behavior,
terminal-reset semantics, invalid-later preservation, important/source order,
underline-only movement, overline/line-through preservation, display-list,
fixed-cell raster, PNG capture, diagnostics, and the two-crate boundary remain
bounded; auto, percentages, font-derived values, and generic CSS-wide
machinery remain outside the contract. Full native integration (242/242) and
the feature library (1,024 passed, 1 ignored) pass locally. Remote CI, push,
release, tag, and registry publication remain unclaimed for this local-only
checkout.

The completed dependency-ordered `native-engine-205` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-205.md` and implemented at `46128c2e` (design
`8852adee`). It extends the local `gap`, `row-gap`, and `column-gap` owners
with standalone case-insensitive `initial`, `unset`, and one-author-origin
`revert`, retaining finite non-negative pixel values and `revert-layer`
rollback. Zero-gap reset fallback, shorthand/longhand axis projection,
important/source order, invalid-later preservation, flex placement,
point-hit, fixed-cell raster, PNG capture, diagnostics, and the two-crate
boundary remain bounded; parent-gap propagation, `inherit`, percentages,
fractional/intrinsic values, and generic CSS-wide machinery remain outside the
contract. Full native integration (243/243) and the feature library (1,025
passed, 1 ignored) pass locally. Remote CI, push, release, tag, and registry
publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-206` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-206.md` and implemented at `b7bd9ace` (design
`82c31c9a`). It extends the local `text-indent` and `text-overflow` owners with
standalone case-insensitive `initial`, `unset`, and one-author-origin `revert`,
retaining finite non-negative fixed-pixel indentation, `clip|ellipsis`, and
`revert-layer` rollback. `text-indent` reset forms use the existing `0px`
fallback and `text-overflow` reset forms use `clip`; invalid-later preservation,
important/source order, first-line layout, eligible truncation, point-hit,
display-list, fixed-cell raster, PNG capture, diagnostics, and the two-crate
boundary remain bounded. `inherit`, parent propagation, negative/fractional or
percentage indentation, and browser-wide overflow conformance remain outside
the contract. Full native integration (244/244) and the feature library (1,026
passed, 1 ignored) pass locally. Remote CI, push, release, tag, and registry
publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-207` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-207.md` and implemented at `1a43c150` (design
`6d98fb3f`). It extends the local `flex`, `flex-grow`, `flex-shrink`, and
`flex-basis` owners with standalone case-insensitive `initial`, `unset`, and
one-author-origin `revert`, retaining finite shorthand expansion,
non-negative fixed-pixel basis values, `auto`, and `revert-layer` rollback.
Reset forms resolve through the existing private component streams to the
finite `0 1 auto` initial tuple; important/source order, invalid-later
preservation, flex placement, display-list, fixed-cell raster, PNG capture,
point-hit, diagnostics, and the two-crate boundary remain bounded. `inherit`,
percentages, negative/fractional/intrinsic basis values, direction/wrap/
alignment/order, and generic CSS-wide machinery remain outside the contract.
Full native integration (245/245) and the feature library (1,027 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-208` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-208.md` and implemented at `fcadc99c` (design
`e91a358b`). It extends the local `flex-direction`, `flex-wrap`, and
`flex-flow` owners with standalone case-insensitive `initial`, `unset`, and
one-author-origin `revert`, retaining finite row/column direction values,
finite wrap modes, shorthand component projection, and `revert-layer` rollback.
Reset forms resolve through the existing private component streams to the
finite `row`/`nowrap` initial defaults; important/source order, invalid-later
preservation, row/column mapping, wrapping, display-list, fixed-cell raster,
PNG capture, point-hit, diagnostics, and the two-crate boundary remain bounded.
Full native integration (246/246) and the feature library (1,029 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-209` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-209.md` and implemented at `0bfbc8f9` (design
`89373bb1`). It extends the local flex-item `order` owner with standalone,
case-insensitive `initial`, `unset`, and one-author-origin `revert`, retaining
the signed finite range and named-layer `revert-layer`. Reset forms resolve
through the existing local order resolver to the finite `0` initial fallback;
important/source order, invalid-later preservation, stable visual/source order,
flex sizing, display-list, fixed-cell raster, PNG capture, point-hit,
diagnostics, and the two-crate boundary remain bounded. Full native integration
(247/247) and the feature library (1,030 passed, 1 ignored) pass locally.
Remote CI, push, release, tag, and registry publication remain unclaimed for
this local-only checkout.

The completed dependency-ordered `native-engine-210` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-210.md` and implemented at `e9ac0b1c` (design
`e44ce4ec`). It extends the local `justify-content` owner with standalone,
case-insensitive `initial`, `unset`, and one-author-origin `revert`, retaining
finite distribution values and named-layer `revert-layer`. Reset forms reuse
the existing bounded `flex-start` fallback; important/source order,
invalid-later preservation, free-space distribution, row/column mapping, flex
sizing, display-list, fixed-cell raster, PNG capture, point-hit, diagnostics,
and the two-crate boundary remain bounded. Full native integration (248/248)
and the feature library (1,031 passed, 1 ignored) pass locally. Remote CI,
push, release, tag, and registry publication remain unclaimed for this
local-only checkout.

The completed dependency-ordered `native-engine-211` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-211.md` and implemented at `29e23b4a` (design
`c5c36b40`). It extends the local `align-items` owner with standalone,
case-insensitive `initial`, `unset`, and one-author-origin `revert`, retaining
finite cross-axis values and named-layer `revert-layer`. Reset forms reuse the
existing bounded `flex-start` fallback; important/source order, invalid-later
preservation, cross-axis placement, `align-self` overrides, flex sizing,
display-list, fixed-cell raster, PNG capture, point-hit, diagnostics, and the
two-crate boundary remain bounded. Full native integration (249/249) and the
feature library (1,032 passed, 1 ignored) pass locally. Remote CI, push,
release, tag, and registry publication remain unclaimed for this local-only
checkout.

The completed dependency-ordered `native-engine-212` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-212.md` and implemented at `0a624642` (design
`68f42ebe`). It extends the local `align-self` owner with standalone,
case-insensitive `initial`, `unset`, and one-author-origin `revert`, retaining
finite item values and named-layer `revert-layer`. Reset forms reuse the
existing bounded `auto` fallback and continue through parent `align-items`;
important/source order, invalid-later preservation, complete-subtree movement,
flex sizing, display-list, fixed-cell raster, PNG capture, point-hit,
diagnostics, and the two-crate boundary remain bounded. Full native integration
(250/250) and the feature library (1,033 passed, 1 ignored) pass locally.
Remote CI, push, release, tag, and registry publication remain unclaimed for
this local-only checkout.

The completed dependency-ordered `native-engine-213` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-213.md` and implemented at `337da7c5` (design
`e82eea50`). It extends the local `align-content` owner with standalone,
case-insensitive `initial`, `unset`, and one-author-origin `revert`, retaining
finite wrapped-line distribution values and named-layer `revert-layer` rollback.
Reset forms reuse the existing bounded `flex-start` fallback; terminal reset,
invalid-later preservation, important/source order, wrapped-line distribution,
item alignment, flex sizing, display-list, fixed-cell raster, PNG capture,
point-hit, diagnostics, and the two-crate boundary remain bounded. Full native
integration (251/251) and the feature library (1,034 passed, 1 ignored) pass
locally. Remote CI, push, release, tag, and registry publication remain
unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-214` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-214.md` and implemented at `24ae15a7` (design
`9f26239d`). It extends the local `place-content` shorthand projection with
standalone, case-insensitive `initial`, `unset`, and one-author-origin `revert`,
retaining finite one-/two-value expansion and named-layer `revert-layer`
rollback. Reset forms project through the existing bounded `flex-start`
fallbacks for both `align-content` and `justify-content`; terminal reset,
invalid-later preservation, important/source order, wrapped-line distribution,
main-axis placement, item alignment, flex sizing, display-list, fixed-cell
raster, PNG capture, point-hit, diagnostics, and the two-crate boundary remain
bounded. Full native integration (252/252) and the feature library (1,035
passed, 1 ignored) pass locally. Remote CI, push, release, tag, and registry
publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-215` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-215.md` and implemented at `a66f474b` (design
`0cd2040d`). It adds standalone, case-insensitive `align-content: inherit`
through the existing private ancestor-style chain while keeping omitted
`align-content` non-inherited with the bounded `flex-start` fallback. Mixed
forms, source order, wrapped-line placement, display-list, raster/PNG,
point-hit, semantics, diagnostics, and the two-crate boundary remain bounded.
Full native integration (253/253) and the feature library (1,036 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry
publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-216` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-216.md` and implemented at `c3dc1faf` (design
`485c5750`). It adds standalone, case-insensitive `justify-content: inherit`
through the existing private ancestor-style chain while keeping omitted
`justify-content` non-inherited with the bounded `flex-start` fallback. Mixed
forms, source order, main-axis placement, display-list, raster/PNG, point-hit,
semantics, diagnostics, and the two-crate boundary remain bounded. Full native
integration (254/254) and the feature library (1,037 passed, 1 ignored) pass
locally. Remote CI, push, release, tag, and registry publication remain
unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-217` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-217.md` and implemented at `feb6b607` (design
`5ee75fcb`). It adds standalone, case-insensitive `align-items: inherit`
through the existing private ancestor-style chain while keeping omitted
`align-items` non-inherited with the bounded `flex-start` fallback. Mixed
forms, source order, cross-axis placement, `align-self` overrides,
display-list, raster/PNG, point-hit, semantics, diagnostics, and the two-crate
boundary remain bounded. Full native integration (255/255) and the feature
library (1,038 passed, 1 ignored) pass locally. Remote CI, push, release, tag,
and registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-218` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-218.md` and implemented at `52adc7d1` (design
`ca9afd5f`). It adds standalone, case-insensitive `align-self: inherit`
through the existing private ancestor-style chain while keeping omitted
`align-self` local `auto`; explicit `auto` continues to delegate to the
containing flex parent's `align-items`. Mixed forms, source order, cross-axis
placement, complete-subtree movement, display-list, raster/PNG, point-hit,
semantics, diagnostics, and the two-crate boundary remain bounded. Full native
integration (256/256) and the feature library (1,039 passed, 1 ignored) pass
locally. Remote CI, push, release, tag, and registry publication remain
unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-219` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-219.md` and implemented at `23703765` (design
`0b9e784b`). It adds standalone, case-insensitive `place-content: inherit`
through the existing private `align-content` and `justify-content` ancestor-
style owners, copying both computed parent components only when explicitly
authored while keeping omitted `place-content` local. Mixed forms, source
order, important priority, finite shorthand expansion, `revert-layer`,
wrapped-line distribution, main-axis placement, display-list, raster/PNG,
point-hit, semantics, diagnostics, and the two-crate boundary remain bounded.
Full native integration (257/257) and the feature library (1,040 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-220` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-220.md` and implemented at `1f64f232` (design
`8ffe1f17`). It adds standalone, case-insensitive `flex-direction: inherit`
through the existing private parent-style chain, copying the computed parent
direction while keeping omitted `flex-direction` local with the bounded `row`
fallback. Mixed forms, source order, important priority, finite
`flex-flow`/longhand component precedence, `revert-layer`, row/column main-axis
mapping, wrapping eligibility, gap and margin mapping, flex sizing,
display-list, raster/PNG, point-hit, semantics, diagnostics, and the two-crate
boundary remain bounded. Full native integration (258/258) and the feature
library (1,041 passed, 1 ignored) pass locally. Remote CI, push, release, tag,
and registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-221` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-221.md` and implemented at `ebeb8443` (design
`2925cc3a`). It adds standalone, case-insensitive `flex-wrap: inherit`
through the existing private parent-style chain, copying the computed parent
wrap mode while keeping omitted `flex-wrap` local with the bounded `nowrap`
fallback. Mixed forms, source order, important priority, finite
`flex-flow`/longhand component precedence, `revert-layer`, row/column wrapping
eligibility, line formation and reverse stacking, line sizing, gap and margin
mapping, flex sizing, display-list, raster/PNG, point-hit, semantics,
diagnostics, and the two-crate boundary remain bounded. Full native integration
(259/259) and the feature library (1,042 passed, 1 ignored) pass locally.
Remote CI, push, release, tag, and registry publication remain unclaimed for
this local-only checkout.

The completed dependency-ordered `native-engine-222` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-222.md` and implemented at `87465d23` (design
`cae84efb`). It adds standalone, case-insensitive `flex-flow: inherit` by
projecting to the existing private `flex-direction` and `flex-wrap`
inheritance owners, copying both computed parent components while keeping
omitted `flex-flow` local with the bounded `row`/`nowrap` fallbacks. Mixed
forms, source order, important priority, finite one-/two-value expansion,
longhand/component precedence, `revert-layer`, row/column mapping, wrapping
eligibility, line formation and reverse stacking, gap and margin mapping, flex
sizing, display-list, raster/PNG, point-hit, semantics, diagnostics, and the
two-crate boundary remain bounded. Full native integration (260/260) and the
feature library (1,043 passed, 1 ignored) pass locally. Remote CI, push,
release, tag, and registry publication remain unclaimed for this local-only
checkout.

The completed dependency-ordered `native-engine-223` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-223.md` and implemented at `c94b6006` (design
`f97ac088`). It adds standalone, case-insensitive `flex: inherit` by
projecting to the existing private `flex-grow`, `flex-shrink`, and `flex-basis`
inheritance owners, copying all three computed parent components while keeping
omitted `flex` local with the bounded `0 1 auto` fallback. Mixed forms, source
order, important priority, finite shorthand expansion, longhand/component
precedence, `revert-layer`, row/column and wrapped sizing, display-list,
raster/PNG, point-hit, semantics, diagnostics, and the two-crate boundary
remain bounded. Full native integration (261/261) and the feature library
(1,044 passed, 1 ignored) pass locally. Remote CI, push, release, tag, and
registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-224` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-224.md` and implemented at `bc8de568` (design
`4402c331`). It adds standalone, case-insensitive `flex-grow: inherit` through
the existing private grow component and ancestor-style chain, copying the
computed parent grow value while keeping omitted `flex-grow` local with the
bounded `0` fallback. Mixed forms, source order, important priority, finite
shorthand/longhand precedence, reset semantics, `revert-layer`, row/column
and wrapped sizing, display-list, raster/PNG, point-hit, semantics,
diagnostics, and the two-crate boundary remain bounded. Full native
integration (262/262) and the feature library (1,044 passed, 1 ignored) pass
locally. Remote CI, push, release, tag, and registry publication remain
unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-225` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-225.md` and implemented at `b4f465db` (design
`7064801b`). It adds standalone, case-insensitive `flex-shrink: inherit`
through the existing private shrink component and ancestor-style chain,
copying the computed parent shrink value while keeping omitted `flex-shrink`
local with the bounded `1` fallback. Mixed forms, source order, important
priority, finite shorthand/longhand precedence, reset semantics,
`revert-layer`, row/column and wrapped sizing, display-list, raster/PNG,
point-hit, semantics, diagnostics, and the two-crate boundary remain bounded.
Full native integration (263/263) and the feature library (1,044 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-226` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-226.md` and implemented at `4ee2e1ed` (design
`c52398fd`). It adds standalone, case-insensitive `flex-basis: inherit` through
the existing private basis component and ancestor-style chain, copying the
computed parent basis value—including the bounded `auto` fallback—while
keeping omitted `flex-basis` local. Mixed forms, source order, important
priority, finite shorthand/longhand precedence, reset semantics,
`revert-layer`, row/column and wrapped sizing, display-list, raster/PNG,
point-hit, semantics, diagnostics, and the two-crate boundary remain bounded.
Full native integration (264/264) and the feature library (1,044 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-227` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-227.md` and implemented at `6dde525a` (design
`330680b6`), with compatibility coverage retained at `1e7663c1`. It adds
standalone, case-insensitive `order: inherit` through the existing private
parent-style chain, copying the computed parent order while keeping omitted
`order` local with the bounded `0` fallback. Visual `(order, source_index)`
sorting continues to leave semantic/source order unchanged; mixed-invalid
forms, source order, important priority, reset semantics, `revert-layer`,
display-list, raster/PNG, point-hit, diagnostics, and the two-crate boundary
remain bounded. Full native integration (265/265) and the feature library
(1,044 passed, 1 ignored) pass locally. Remote CI, push, release, tag, and
registry publication remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-228` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-228.md` and implemented at `978ae3b5` (design
`8241ef68`), with compatibility coverage retained at `b645585b`. It adds
standalone, case-insensitive `gap: inherit` through the existing private
parent-style chain, copying computed parent row and column gap components while
keeping omitted `gap` local with the bounded `0` fallback. Direct
`row-gap: inherit` and `column-gap: inherit` remain unsupported by design;
mixed-invalid forms, important priority, shorthand/longhand precedence,
reset semantics, `revert-layer`, wrapped/column placement, display-list,
raster/PNG, point-hit, diagnostics, and the two-crate boundary remain bounded.
Full native integration (266/266) and the feature library (1,045 passed, 1
ignored) pass locally. Remote CI, push, release, tag, and registry publication
remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-229` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-229.md` and implemented at `6c4116e4` (design
`0e2916c9`). It adds standalone, case-insensitive `row-gap: inherit` and
`column-gap: inherit` through the existing private parent-style chain, copying
the corresponding computed parent gap component only when explicitly authored
while omitted longhands remain local with the bounded `0` fallback. Independent
axis cascade, layer/importance/source-order precedence, shorthand/longhand
interaction, reset and `revert-layer` behavior, invalid mixed forms, wrapped/
column placement, display-list, raster/PNG, point-hit, semantics, diagnostics,
and the two-crate boundary remain bounded. Full native integration (267/267)
and the feature library (1,046 passed, 1 ignored) pass locally. Remote CI,
push, release, tag, and registry publication remain unclaimed for this
local-only checkout.

The completed dependency-ordered `native-engine-230` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-230.md` and implemented at `5d214fee` (design
`3782eb4b`). It adds standalone, case-insensitive `text-indent: inherit`
through the existing private parent-style chain, copying the computed parent
first-line indent only when explicitly authored while omitted `text-indent`
remains local with the bounded `0` fallback. Finite values, CSS-wide resets,
`revert-layer`, mixed-invalid preservation, source-order/important precedence,
first-line wrapping, text fragments, display-list, raster/PNG, point-hit,
semantics, diagnostics, and the two-crate boundary remain bounded. Focused
parser/cascade coverage (3 tests), public inheritance/artifact integration (1
test), full-native integration (268/268), the feature library (1,047 passed,
1 ignored), and formatting/diff checks pass locally. Remote CI, push, release,
tag, registry publication, browser-parity, security-boundary certification,
and promotion remain unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-231` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-231.md` and implemented at `9a9ef2c7` (design
`57e37dfe`). It adds standalone, case-insensitive `text-overflow: inherit`
through the existing private parent-style chain, copying the computed parent
`clip|ellipsis` value only when explicitly authored while omitted
`text-overflow` remains local with the bounded `clip` fallback. Finite values,
CSS-wide resets, `revert-layer`, mixed-invalid preservation, source-order/
important precedence, eligible clipped-nowrap truncation, text fragments,
display-list, raster/PNG, overflow, point-hit, semantics, diagnostics, and the
two-crate boundary remain bounded. Focused parser/cascade coverage (3 tests),
public truncation/artifact integration (1 test), full-native integration
(269/269), the feature library (1,048 passed, 1 ignored), and formatting/diff
checks pass locally. Remote CI, push, release, tag, registry publication,
browser-parity, security-boundary certification, and promotion remain
unclaimed for this local-only checkout.

The completed dependency-ordered `native-engine-232` slice is recorded in
`internal-docs/docs/plan/tasks/native-engine-232.md` and implemented at `1a7df31b` (design
`0a617b8c`, contract clarification `2e8bcf9a`). It adds standalone,
case-insensitive `overflow: inherit`, `overflow-x: inherit`, and
`overflow-y: inherit` through the existing private ancestor-style chain,
copying the parent's effective bounded clip/no-clip axis projections while
omitted declarations remain local with the visible/no-clip fallback. It
preserves shorthand/longhand and important precedence, mixed-invalid
preservation, axis-specific paint clips, viewport/root-scroll projection,
display-list, fixed-cell raster/PNG, point-hit, semantics, diagnostics, and the
two-crate boundary. The focused batch passed 9 library-target tests and 19
overflow-matching native integration tests; formatting and diff checks pass.
The follow-on 233 slice adds standalone case-insensitive `initial`, `unset`,
and one-author-origin `revert` reset forms for the same three declarations,
resetting each affected axis to visible/no-clip while preserving explicit
`inherit` and named-layer `revert-layer`. Its focused reset batch passed 1
library-target test and 1 native integration test. Full issue-level gates and
remote CI remain unclaimed for this local-only checkout. The 234 slice accepts
case-insensitive finite `visible`, `auto`, and `scroll` for the same shorthand
and longhands as the existing visible/no-clip projection, without nested scroll
containers or scrollbar artifacts; its no-clip-focused pair and overflow
regression batch pass locally.

The 051 boundary adds local `opacity` values quantized to bounded 8-bit alpha
and brackets reduced-opacity rendered subtrees with immutable display-list
markers. The rasterizer composites each group inside-out through bounded
transparent layers, while layout, semantic visibility, hit testing, and root
scrolling remain unchanged; general stacking contexts and compositor parity
remain outside the boundary.
Semantic local anchor activation reaches that same bounded navigation owner for
fragment-only, fixture-relative, and absolute local hrefs; unsupported href
forms fail closed.
Visible local fragment targets may position the root viewport at the exact
case-sensitive `id` obtained after bounded percent-decoding; the active history
entry retains the bounded scroll offset for restoration.
The engine does not yet own general CSS, nested/smooth/keyboard scrolling,
scrollbars, nested overflow scrolling, or scrolling/stacking layout, complete
screenshot semantics, font/image fidelity, full visual hit-test fidelity,
full external subresource loading and network security policy, full storage
and cookie policy, chooser/programmatic downloads, continuation-aware prompts,
or platform windows. Unsupported
CSS is not silently indistinguishable from supported CSS: the native Rust API
exposes bounded revisioned diagnostics for ignored selectors, properties,
values, and malformed rules without echoing raw stylesheet content.

```text
BrowserBackendDispatcher
            |
            v
NativeEngineBackend       <- semantic backend profile and lifecycle adapter
            |
            v
NativeEngine              <- the only mutable page-state owner
    +-------+--------+----------------+----------+-----------+
    |       |        |                |          |           |          |
  DOM   history   runtime      resource loader layout    display list  raster
                    |
                scheduler
    |       |        |                |          |           |          |
    +--- semantic projection ---------+---- hit test --- paint commands -> RGBA
            |
            v
   bounded URL/title/text evidence
```

The native engine is the primary local runtime in feature-enabled products.
Its implementation is in `glass-browser-core`; `glass-browser` owns the
session API and backend integration.
Chromium/CDP remains the explicit full-session migration path for operations
that are not yet certified in the Glass Core Web Profile. Firefox BiDi and
Safari WebDriver remain externally managed experimental adapters. Native
selection does not fall back to Chromium, and explicit Chromium selection
never silently becomes native.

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

## Phase 2 semantic DOM/interaction, initial Phase 3 presentation/layout, and runtime slice

The current Phase 2 slice intentionally exposes a narrow semantic surface
without pretending to implement general CSS selectors, general layout, or a
browser event loop.
`NativeDocument::semantic_nodes` projects supported native roles and bounded
names in source order. Supported role inference includes buttons, links with
`href`, text-like inputs, textareas, checkboxes, radios, selects, options, and
headings. `aria-label`, `aria-labelledby`, associated/ancestor labels, and
visible element text are used in that order where applicable.

The tokenizer treats `script` and `style` content as raw text and `title` and
`textarea` content as RCDATA until their matching end tags. Markup-looking
content inside those elements cannot create semantic descendants. Unterminated
content is consumed to the bounded document end; this is parser containment,
not an HTML5 conformance claim.

The initial presentation subset reads bounded `style` elements and inline
`style` attributes. It matches bounded chains of one to eight universal/type,
ID, class, or attribute-presence/exact-value compounds joined by descendant
whitespace, then cascades `display` and `visibility` by summed specificity,
source order, and inline precedence. Unsupported selectors and declarations
are ignored. This state feeds text exclusion, semantic actionability, and the
bounded paint artifacts; it does not imply general CSS, inheritance, or
general paint. Direct-child, sibling, pseudo, functional, namespace, and
other combinators remain unsupported.

The 030 selector boundary resolves descendant chains through the same
arena-owned parent links used by semantic projection and layout. Intermediate
ancestors may be skipped, but traversal is capped by the native DOM depth and
the selector's eight-compound limit. The computed result is therefore still a
deterministic derived style; no selector cache or second ownership graph is
introduced.

The 009 layout seed derives integer-pixel rectangles from the current
presentation state and configured viewport using normal block/inline flow.
The 016 box-model extension adds bounded uniform `padding:Npx` and
`margin:Npx`, explicit `box-sizing:content-box|border-box`, and a derived
content rectangle after border/padding insets. Percentages, negative/auto
values, logical sides, margin collapsing, positioning, flex, grid, transforms,
and font metrics remain unsupported at that checkpoint. Layout is recomputed as a
Rust-only derived view. `display:none`, explicit hidden signals, and
`visibility:hidden` remove boxes; `display:contents` preserves eligible
descendants without creating its own box.

The 017 viewport-scroll boundary derives bounded document content height and a
single vertical maximum offset. `NativeLayoutSnapshot` keeps its boxes in
document coordinates and exposes the offset/max-scroll metadata; point hit
testing adds the offset before resolving a deepest visible box. The display
list carries the same offset and software replay translates its bounded
rectangles/points into viewport coordinates. Scroll deltas are explicit native
actions, clamp at the document edges, and never scroll a semantic target
implicitly into view.

The 018 side-specific-border boundary kept the existing uniform `border:`
shorthand and adds independently cascaded physical `border-top`,
`border-right`, `border-bottom`, and `border-left` declarations in the same
bounded `Npx solid <color>` grammar. Each side contributes its own outer/content
inset and paint data; software replay uses a deterministic corner precedence
after ancestor clipping and root-scroll translation. At that checkpoint, other
border styles, radii, border images, gradients, logical writing-mode sides, and
browser corner joins remained unsupported.

The 019 bounded-pattern-border boundary extends the same physical declarations
with `Npx dashed <color>` and `Npx dotted <color>`. Styles are typed through
computed CSS and the immutable display list. Software replay uses bounded
integer dash/gap or dot/gap periods anchored to document-space geometry, then
applies the existing side precedence, ancestor clips, source-over blending,
and root-scroll translation. Other border styles, standalone `border-style`
properties, radii, images, gradients, logical sides, anti-aliased joins, and

The 020 bounded-corner-radius boundary adds the physical `border-radius`
shorthand with one-to-four non-negative integer-pixel values. The values expand
to physical corners, normalize conservatively to the concrete box, and travel
through computed style, layout metadata, display commands, rounded background
and border replay, and point hit testing. Software uses deterministic
pixel-center circle masks after the existing rectangular ancestor clips and
root-scroll translation. Percentages, slash-separated elliptical radii,
corner longhands, rounded descendant overflow clips, anti-aliasing, and
browser corner-join fidelity remain unsupported.

The 021 bounded-inline-flow boundary fixes placement of adjacent supported
inline element boxes by preflighting their integer outer width and margins
against the remaining line width before creating their layout boxes. It keeps
whole inline boxes atomic, preserves fixed line-height flow, and feeds the
same document-space coordinates to display-list, hit-test, and root-scroll
consumers. At that checkpoint, font metrics/shaping, general word-aware text
fragments, CSS whitespace modes, CSS word-breaking variants, baselines, bidi,
floats, replaced elements, flex/grid, and general inline-formatting parity
remained unsupported.

The 022 bounded-fixed-line-height boundary accepts one positive integer-pixel
`line-height` value with the existing cascade precedence. A flow owner's value
sets the minimum line-box height for direct text and inline children, while an
inline element's own value raises its auto content height and never overrides
an explicit `height`. Unitless, relative, percentage, `normal`, general
inheritance, font metrics, baselines, vertical alignment, and browser
line-layout parity remain unsupported.

The 023 bounded-direct-text-flow boundary collapses each visible direct text
node through the existing bounded text policy, fragments it from the same
integer flow cursor that places inline boxes, and records the resulting
document-space origins. Layout also retains source-order box/text entries, so
the display list no longer re-derives aggregate direct text at an element's
content origin. Fragments use the containing element's computed color and
ancestor clip and remain subject to root-scroll translation. CSS whitespace
modes, CSS word-breaking variants, font metrics/shaping, baselines, bidi,
At that checkpoint, whitespace joining across nodes and inline descendants,
and browser inline-formatting parity, remained unsupported.

The 024 bounded-word-wrap boundary consumes the 023 collapsed text fragments
as ASCII-space-separated words. A complete word plus its separator stays on the
current fixed-width line only when it fits; otherwise the word starts on a
fresh line without that separator, and a word wider than the full line is
split by fixed character capacity. This improves fixture readability without
adding CSS whitespace modes, word-break/overflow-wrap behavior, hyphenation,
font metrics/shaping, baselines, bidi, cross-node whitespace joining, or
browser inline-formatting parity. At that checkpoint, source whitespace
boundaries across separate flow items remained unsupported.

The 025 bounded-physical-box-edges boundary extends the 016 uniform box-model
seed with one-to-four-value physical `padding` and `margin` shorthands plus
the top/right/bottom/left longhands. Each side is cascaded independently using
the existing specificity, source-order, and inline precedence rules. The
resulting side values feed outer/content rectangles, child and direct-text
origins, block/inline normal-flow margins, and the existing paint, hit-test,
and root-scroll projections. Values remain bounded non-negative integer pixels;
invalid, negative, percentage, unitless, `auto`, logical-side, and more than
four-value declarations are ignored. Margin collapsing, positioning, flex,
grid, and general CSS layout remain unsupported.

The 026 bounded-whitespace-boundaries boundary retains whether each direct
text node begins or ends with author whitespace and shares one pending
separator across sibling direct text, `display:contents`, and supported inline
flow items. It paints a consumed separator through the existing containing
element text-fragment path, drops leading whitespace at a fresh line, and
drops a separator when the next inline item or word must wrap. Direct text with
no source boundary remains adjacent. CSS `white-space` modes, preserved
tabs/newlines, `word-spacing`, Unicode line breaking, bidi, font
metrics/shaping, anonymous inline boxes, whitespace joining across independent
nested flow owners, and browser inline-formatting parity remain unsupported.

The 027 bounded-overflow-hit-test-projection boundary derives the same
rectangular `overflow:hidden` ancestor intersection for layout consumers that
the paint path already uses. `NativeLayoutSnapshot` retains one bounded clip
per layout box in document coordinates; viewport rectangle projection applies
it before root-scroll translation, and point hit testing rejects descendants
outside it. The clip remains rectangular and does not create nested scrolling,
axis-specific overflow, or rounded descendant clip geometry.

The 031 bounded-overflow-clip boundary accepts `overflow:clip` as the same
non-scrolling rectangular clip primitive. It shares the existing style cascade,
clip intersection, viewport projection, and point hit-testing consumers with
`overflow:hidden`; it adds no nested scroll offset, scrollbar, axis-specific
overflow, or public computed-value distinction. `visible`, `auto`, and
`scroll` remain unsupported and continue to produce bounded diagnostics.

The 032 bounded-hard-line-breaks boundary treats a visible `<br>` as a hard
line break in the existing integer inline flow. It advances the containing
cursor by the current fixed line-height floor, resets the inline origin, and
creates no semantic node, layout box, or paint command. Hidden or
`display:none` breaks are ignored. At that boundary, `<wbr>`, preserved source
newlines, CSS `white-space` modes, font metrics, and browser inline-formatting
parity remained unsupported.

The completed 033 bounded-pre-line-breaks boundary supports inherited
`white-space: pre-line` as a source-newline mode. LF, CR, and CRLF boundaries
reuse the same hard-break cursor transition while other whitespace remains
collapsed. `normal` remains the default. At the 033 boundary, `pre`,
`pre-wrap`, `break-spaces`, `nowrap`, preserved tabs, and general CSS
white-space conformance were outside the native claim. Its implementation and
full validation evidence are recorded in the task file and issue #40.

The 034 bounded-preformatted-whitespace boundary adds inherited
`white-space: pre`. Literal source spaces, tabs, and other non-line-break
characters retain deterministic one-cell advances; LF, CR, and CRLF reuse the
same hard-break cursor transition, and preformatted segments do not soft-wrap
at the content width. A wide line is bounded by the existing surface and
ancestor clips rather than reflowed or horizontally scrolled. At the 034
boundary, tab stops, font metrics, unsupported glyph fidelity, `pre-wrap`,
`break-spaces`, `nowrap`, text alignment, and general CSS whitespace/overflow
conformance were outside the native claim. Its implementation and full
validation evidence are recorded in the task file and issue #40.

The 035 bounded-pre-wrap-whitespace boundary adds inherited
`white-space: pre-wrap`. Literal source spaces, tabs, and other non-line-break
characters remain fixed-cell text, LF, CR, and CRLF reuse the same hard-break
cursor transition, and source segments may soft-wrap at deterministic
fixed-cell content capacity. Text runs may split at those boundaries while
semantic, layout, and paint node ownership remains unchanged. Browser line
breaking, tab stops, font metrics, shaping, baselines, bidi, justification,
`break-spaces`, `nowrap`, and general CSS whitespace/overflow conformance
remain unsupported. Its implementation and validation evidence are recorded
in the task file and issue #40.

The 036 bounded-base64-data-url boundary accepts standard padded base64
`data:text/html` payloads through the existing local resource loader and real
navigation/dispatcher path. A derived encoded bound is checked before decode,
the decoded UTF-8 body is checked against the document limit, and successful
resources retain the original URL with the existing opaque local origin.
Non-HTML media types, invalid or URL-safe/whitespace-tolerant encodings,
percent-encoded base64, invalid UTF-8, and network/filesystem schemes remain
rejected; this adds no subresource, script, storage, or remote-content
behavior. Its implementation and validation evidence are recorded in the task
file and issue #40.

The 037 bounded-fragment-navigation-history boundary treats a raw URL fragment
as navigation metadata rather than document payload. Same-resource fragment
navigation validates the local resource, preserves the current document and
scroll state, and commits one revision/history entry through the existing
navigation path. Explicit Rust back/forward traversal moves the bounded
history cursor without creating entries, reparses different local resources
before commit, and returns a no-op at either boundary. At the 037 checkpoint,
anchor scrolling, network navigation, redirects, HTTP state, credentials,
cookies, and shared transport history operations remained unsupported; the
039 slice adds the bounded anchor-scroll behavior described below. Its implementation and
validation evidence are recorded in the task file and issue #40.

The 038 bounded-local-link-activation boundary routes semantic `<a href>`
clicks through the existing navigation owner. It accepts only fragment-only
and absolute local hrefs, prevalidates unsupported destinations, keeps empty
hrefs click-only, and preserves the 037 same-document, history, and
parse-before-commit invariants. At the 038 checkpoint, relative paths, remote/
network navigation, downloads, target contexts, and event-loop/default-action
behavior remained unsupported; 040 adds only bounded fixture-relative
resolution. Its implementation and validation evidence are recorded in the
task file and issue #40.

The 039 bounded-fragment-target-scroll boundary resolved one exact raw local
`id` through the existing document/layout owner and positioned the root viewport
at its clamped document-space top. The later 041 bounded-percent-decoded-
fragment-target boundary applied bounded UTF-8 percent decoding before that
exact lookup, 042 added the legacy `<a name>` fallback, and 043 added simple
text-fragment matching. Every history entry stores one bounded root scroll
point; scroll actions update the active entry and traversal restores it,
including reparsed different-resource entries. Prefix/suffix text-fragment
syntax was unsupported at this 039 checkpoint; the later 044 checkpoint adds
bounded exact same-run affixes. Duplicate-id recovery beyond decoded equality,
malformed URL policy, smooth/nested/horizontal/keyboard/snap scrolling, sticky
layout, and browser alignment parity remain unsupported. Each implementation and validation
boundary is recorded in its task file and issue #40.

The 040 bounded-relative-local-links boundary resolves non-absolute link
references only from registered `fixture://` documents, retaining the current
fixture host and using the bounded URL parser for deterministic path/query/
fragment normalization. Relative links from opaque `about:blank` or `data:`
documents, host-changing or malformed references, remote schemes, and missing
fixtures fail before mutation; same-/different-resource commit, anchor scroll,
and per-entry history restoration continue through the existing owners. Its
implementation and validation evidence are recorded in the task file and issue
#40.

At the 041 bounded-percent-decoded-fragment-target checkpoint, local fragment
navigation decoded bounded percent-encoded UTF-8 bytes before the existing
exact visible `id` lookup. Literal `+` remained a plus, and malformed or
invalid-UTF-8 fragments remained successful unresolved-target navigations that
preserved scroll. The later 042 and 043 checkpoints add legacy name anchors and
simple text fragments; general URL-decoding parity remains unsupported. Its
implementation and validation evidence are recorded in the task file and issue
#40.

The 042 bounded-legacy-name-fragment-target boundary is complete locally:
after 041 decoding, a unique exact `<a name>` anchor is used only when no
matching `id` exists. IDs retain precedence, duplicate IDs or names fail
closed, and the existing visible-layout-box, root-scroll, history, and
failure-atomicity rules remain unchanged. Arbitrary `name` attributes and
browser URL/scrolling parity remain unsupported; the subsequent 043 checkpoint
adds only the bounded text-fragment form. Its implementation and validation
evidence are recorded in the task file and issue #40.

The 043 bounded-text-fragment-target boundary is complete locally: a simple
`#:~:text=start` or `#:~:text=start,end` request matches the first visible,
non-truncated text run after per-term bounded UTF-8 decoding. Prefix/suffix
syntax, cross-run ranges, highlights, and browser text-fragment parity remain
unsupported. Its implementation and validation evidence are recorded in the
task file and issue #40.

The 044 bounded-text-fragment-affix boundary is complete locally. It adds the
accepted exact same-run `prefix-,start`, `start,-suffix`, and combined affix
forms around the existing `start[,end]` matcher, including the corresponding
forms with an ordered end term. Raw-comma separation, per-term bounded UTF-8
decoding, first-visible-run order, root-scroll/history behavior, and
fail-closed handling for malformed or unsupported forms remain intact.
Cross-run ranges, multiple directives, highlights, Unicode normalization, and
browser text-fragment parity remain unsupported. Its implementation and
validation evidence are recorded in the task file and issue #40.

The 045 bounded-root-horizontal-scroll boundary is complete locally. It
extends the existing root scroll offset with bounded document width,
independent horizontal/vertical clamping, and the already shared viewport,
hit-test, display-list, and raster projections. Nested scroll containers,
scrollbars, smooth scrolling, and axis-specific CSS overflow remain outside
the slice. Its implementation and validation evidence are recorded in the
task file and issue #40.

The completed 046 bounded-nowrap-whitespace boundary adds inherited
`white-space: nowrap` to the existing collapsed fixed-cell text flow. It keeps
the resulting text on one measured line and reaches the 045 root horizontal
scroll path through the existing layout, viewport, hit-test, display-list,
raster, action, and history owners. Preserved whitespace modes beyond the
supported subset, nested scrolling, scrollbars, and browser line-breaking
parity remain outside the slice. Its implementation and validation evidence
are recorded in the task file and issue #40.

The completed 047 bounded-inherited-line-height boundary propagates the
existing positive pixel `line-height` floor through the DOM style walk so
descendants without a valid local declaration use the nearest computed value.
Font-relative metrics, CSS-wide keywords, baselines, `vertical-align`, and
general computed-style inheritance remain outside the slice.

The completed 048 bounded-clip-aware-root-overflow boundary measures text
contribution to root `content_width` through the same document-space overflow
clip already shared by paint, viewport projection, and point hit testing, so
fully clipped text cannot create a false horizontal scroll range.

The completed 049 bounded-axis-specific-overflow boundary accepts only bounded
`overflow-x`/`overflow-y` `hidden` and `clip` values, cascades the two axes
independently, and preserves the existing rectangular clip owner across paint,
viewport projection, hit testing, and root-overflow measurement.

The completed 050 bounded-min-max-dimensions boundary applies bounded physical
minimum and maximum pixel constraints to the existing content-box or border-box
width/height calculations while preserving normal flow and all downstream
geometry owners.

The completed 051 bounded-opacity-groups boundary adds local CSS opacity as
real subtree compositing. Reduced-opacity elements bracket their own box and
rendered descendants with display-list markers; the software rasterizer
replays each group in a transparent layer before source-over compositing it
onto its parent. Fixed-point alpha parsing, nested groups, `display:contents`,
zero-opacity layout/hit behavior, and explicit layer budgets are in scope;
general stacking, transforms, filters, animation, and browser compositor parity
remain outside the boundary. The completed 052 boundary adds bounded inherited
physical text alignment for fixed-cell direct text and supported inline boxes;
logical directions, justification, and browser inline-formatting parity remain
outside the boundary. The completed 053 boundary extends the existing bounded
color grammar with decimal-channel `rgba(R, G, B, A)` values using fixed-point
alpha quantization and the existing source-over raster path; CSS Color 4,
wide-gamut, interpolation, and color-management behavior remain outside the
boundary. The completed 054 boundary adds inherited fixed-cell
`text-decoration:none|underline` as a text-command bit and a clipped,
alpha-aware one-pixel baseline-offset replay. Font metrics, decoration
propagation, and browser text-paint parity remain outside the boundary. Its
implementation and validation evidence are recorded in the 054 task file and
issue #40. The completed 055 boundary adds inherited ASCII
`text-transform:none|uppercase|lowercase` during fixed-cell layout before
whitespace handling, wrapping, text-fragment matching, display-list projection,
and root-overflow measurement. Semantic source text remains unchanged; Unicode
case mapping, locale behavior, and font-specific glyph metrics remain outside
the boundary. Implementation and validation evidence are recorded in the 055
task file and issue #40.
The completed 056 boundary adds non-negative fixed-pixel `text-indent` for the
first line of block containers. It reduces only that line's fixed-cell
capacity, resets later lines to the full content width, and leaves inline and
`display:contents` elements on their containing block's flow. The effective
indent is clamped to retain one fixed cell; negative, percentage, and
font-relative forms remain outside the boundary. Implementation and local
validation evidence are recorded in the 056 task file and issue #40; remote
CI remains pending until this branch is pushed.
The completed 057 boundary adds bounded inherited non-negative fixed-pixel
`word-spacing` to the existing fixed-cell text-flow owner. Collapsed ASCII
separator spaces receive the extra advance in `normal`, `nowrap`, and
`pre-line`; literal ASCII spaces receive it in `pre` and `pre-wrap`. The
measured advance is shared by wrapping, preformatted chunking, text fragments,
alignment, display commands, raster replay, hit testing, and root overflow;
negative, relative, percentage, keyword, Unicode-whitespace, and browser
word-boundary behavior remain outside the boundary. Implementation and local
validation evidence are recorded in the 057 task file and issue #40; remote
CI remains pending until this branch is pushed.
The completed 058 boundary adds bounded inherited non-negative fixed-pixel
`letter-spacing` after every rendered fixed-cell character in each emitted
fragment, including the final character, and composes it with the existing
word-spacing advance on ASCII spaces. The measured result is shared by
wrapping, preformatted chunking, text fragments, alignment, display commands,
raster replay, hit testing, and root overflow. Fragment and line boundaries,
pair-boundary typography, Unicode shaping, font metrics, negative/relative/
percentage values, `normal`, and browser parity remain outside the boundary.
Its implementation is committed locally as `cb191a3`; the task file records
the local validation evidence, and remote CI remains pending until this branch
is pushed.

The completed 059 boundary adds inherited `font-weight: normal|bold|400|700`
to the fixed-cell text path. `normal`/`400` retain the existing glyph replay
and `bold`/`700` apply a one-pixel horizontal dilation of set glyph pixels
through the existing clipped software rasterizer. Fixed-cell advances,
wrapping, origins, overflow, hit testing, semantics, and capture coordinates
do not change. Font selection/loading, metrics, numeric interpolation,
variable fonts, shaping, anti-aliasing, and browser text-rendering parity
remain unsupported. Its implementation is committed locally as `21fcff5`; the
059 task file records the local validation evidence, and remote CI remains
pending until this branch is pushed.

The completed 060 boundary adds inherited `font-style: normal|italic` to the
fixed-cell text path. `normal` retains the existing glyph replay and `italic`
applies a deterministic bounded row-dependent horizontal shear through the
existing clipped software rasterizer. Bold dilation, underline, spacing,
opacity, scrolling, and capture compose through the same immutable text
command and raster owners; fixed-cell advances, wrapping, origins, overflow,
hit testing, semantics, and capture coordinates do not change. Oblique forms,
angles, font selection/loading/metrics, shaping, anti-aliasing, and browser
text-rendering parity remain unsupported. Its implementation is committed
locally as `2992eb8`; the 060 task file records the local validation evidence,
and remote CI remains pending until this branch is pushed.

The completed 061 boundary adds inherited `word-break: normal|break-all` to
the bounded collapsed fixed-cell flow path. `normal` retains word-aware
wrapping; `break-all` permits deterministic character-boundary splitting for
every collapsed word while preserving the existing separator, spacing,
fragment, overflow, and semantic owners. `pre`, `pre-wrap`, and `nowrap`
retain their existing whitespace behavior. Unicode line-breaking, grapheme
policy, hyphenation, `overflow-wrap`, bidi, writing modes, font metrics, and
browser conformance remain outside the boundary. Its design is `14d7fc4`, its
implementation is `479f3a3`, and its documentation closeout is `433d6fd`;
the 061 task file records the local validation evidence, and remote CI remains
pending until this branch is pushed.

The completed 062 boundary adds local `text-overflow: clip|ellipsis` to the
bounded single-line fixed-cell path. `clip` retains the existing full visual
run under the horizontal overflow clip; eligible `ellipsis` blocks replace an
overflowing suffix with a spacing-aware fixed-cell ASCII `...` marker while
retaining the full semantic source text. The implementation is restricted to
one direct text child in a rendered `nowrap` block with a finite horizontal
clip; multi-line truncation, nested inline formatting, Unicode ellipsis
behavior, and browser conformance remain outside the boundary. Its design is
`7e488aa`, its implementation is `e4c5bb1`, and the 062 task file records the
local validation evidence; remote CI remains pending until this branch is
pushed.

The completed 063 boundary adds inherited
`vertical-align: baseline|top|middle|bottom` to the existing fixed-cell
inline-flow line-item owner. `baseline` preserves the current top-origin
behavior; `top`, `middle`, and `bottom` apply bounded integer offsets within
the existing line box and move an inline item's boxes and text artifacts
together. Font metrics, typographic baselines, lengths, percentages, bidi,
writing modes, ruby, table-cell alignment, and browser conformance remain
outside the boundary. Its design is `7721df2`, its implementation is
`facd2f6`, and the task file records the local validation evidence; remote CI
remains pending until this branch is pushed.

The completed 064 boundary adds block-level `display: flex` for eligible
containers with direct element children. Each item is laid out once in source
order at its explicit or intrinsic fixed width, including physical margins,
against the existing content-box origin. Items do not grow, shrink, wrap,
reverse, reorder, distribute free space, or stretch across the cross axis.
Meaningful direct text, `display: contents`, and visible `<br>` children use
the established normal-flow fallback so the bounded mode never drops source
content. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-064.md`; implementation `7c38354` and local
validation evidence are recorded in that task file. Remote CI remains pending
until this branch is pushed.

The completed 065 boundary adds one non-negative fixed-pixel `gap` value between
visible direct element items in an eligible bounded flex row. Hidden and
`display:none` items do not consume a gap position; ineligible containers keep
the existing normal-flow fallback. Multi-value and percentage gap grammar,
`row-gap`, `column-gap`, flex distribution, wrapping, and general Flexbox
remain outside the claim. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-065.md`; implementation `28735c4` and local
validation evidence are recorded in that task file. Remote CI remains pending
until this branch is pushed.

The completed 066 boundary adds bounded
`justify-content:flex-start|center|flex-end|space-between` to eligible
fixed-width flex rows. Positive free space is placed before the row or
distributed across the existing gaps with deterministic integer rounding;
overflowing rows retain a zero leading offset and the existing root-scroll
path. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-066.md`; design is `a53b10f`,
implementation is `3fe5306`, and the current-source documentation closeout
is recorded in this checkpoint. Remote CI remains pending because the branch
is local-only.

The completed 067 boundary adds bounded non-inherited signed `order` values in
the inclusive range `-1024..=1024` for eligible fixed-width flex rows. Visual
items sort by `(order, source_index)` before the existing gap and
`justify-content` distribution, while semantic DOM/source order remains
unchanged. The contract is recorded in
`internal-docs/docs/plan/tasks/native-engine-067.md`; design is `09f3b00`, implementation is
`a713b6e`, and current-source documentation closeout is recorded in this
checkpoint. Remote CI remains pending because the branch is local-only.

The completed 068 boundary adds bounded non-inherited
`align-items:flex-start|center|flex-end` to eligible fixed-width single-row
flex rows. It aligns complete visual item subtrees within an explicit content
height or the auto row's maximum item outer height using deterministic integer
offsets, while preserving horizontal and semantic/source order. The contract
and exclusions are recorded in
`internal-docs/docs/plan/tasks/native-engine-068.md`; design is `a0488ef`, implementation is
`6b55b9c`, and current-source documentation closeout is recorded in this
checkpoint. Remote CI remains pending because the branch is local-only.

The completed 069 boundary adds bounded non-inherited
`flex-direction:row|row-reverse` to the same eligible single-row flex rows.
`row` remains coordinate-equivalent to 068; `row-reverse` walks the
order-sorted visual sequence from the physical right edge while preserving
margins, gap, justification, cross-axis alignment, shared subtree artifacts,
non-negative coordinates, root horizontal scrolling, and semantic/source
order. The contract and exclusions are recorded in
`internal-docs/docs/plan/tasks/native-engine-069.md`; design is `7fea901`, implementation is
`be11f49`, and local validation evidence is recorded in the task file. Remote
CI remains pending because the branch is local-only.

The completed dependency-ordered `native-engine-070` slice adds bounded
non-inherited `flex-wrap:nowrap|wrap` to the same eligible fixed-width flex
rows. `nowrap` remains coordinate-equivalent to 069; `wrap` forms deterministic
physical lines from measured item outer widths plus the existing gap, reuses
per-line row/reverse placement, justification, and cross-axis alignment, and
preserves complete subtree artifacts, root overflow, and semantic/source order.
The contract and exclusions are recorded in
`internal-docs/docs/plan/tasks/native-engine-070.md`; design is `8772a6a`, implementation is
`5c16185`, and local validation evidence is recorded in the task file. Remote
CI remains pending because the branch is local-only.

The 010 paint boundary derives a matching immutable display list with a white
viewport clear, explicit bounded solid backgrounds, and direct visible text
runs. The 011 raster boundary replays that list into a capped logical RGBA
surface using integer source-over blending and a fixed 5x7 ASCII glyph subset.
The 015 capture boundary encodes that current logical surface as bounded PNG
bytes through the explicit backend capture operation. It does not add
screenshot-containing evidence levels, physical-device pixels, a font engine,
image decoder, JPEG/PDF encoding, or a GPU path.

The 012 style boundary resolves only `color` through parsed DOM parent
links. Explicit child declarations remain authoritative, while absent values
inherit the nearest resolved ancestor color and otherwise use opaque black.
Other CSS inheritance and all user-agent/font/color-management behavior remain
unsupported.

The 013 paint boundary carries the intersection of bounded `overflow:hidden`
ancestor rectangles on fill/text commands and rechecks that intersection at
software replay. It does not create nested scroll containers or a general clip
stack; the later 017 boundary owns only the root viewport offset.

The 014 paint boundary accepts only a uniform `border:Npx solid <color>`
declaration from the existing bounded CSS grammar. It adds one immutable
`BorderRect` command per eligible layout box and replays the border as an
inside-the-box ring with the existing source-over and clip rules. Border paint
itself does not define individual sides, non-solid styles, transforms, or
general CSS borders; the subsequent 016 layout boundary owns the bounded
padding and box-sizing behavior.

The 015 capture boundary is read-only: a running native engine can encode its
current logical RGBA surface as PNG through `CaptureFormat::Png`, subject to
the stable capture-byte limit. JPEG and PDF were explicit denials at that
historical boundary; later native capture slices add bounded PDF and keep
JPEG typed until an encoder exists. `EvidenceLevel::Screenshot`/`Combined`
remain denied because the stable evidence result has no image payload.

The 029 capture certification adds a complete small logical-pixel golden for
the existing renderer and compares both direct surface output and decoded PNG
bytes against it. This protects deterministic clear/fill coordinates and the
capture encoder without claiming physical pixels, font/image fidelity,
anti-aliasing, color management, screenshot evidence, or browser parity.

The 016 box-model boundary accepted only uniform, non-negative `padding:Npx`
and `margin:Npx` values plus `box-sizing:content-box|border-box`. The current
025 boundary additionally accepts bounded physical shorthand and longhand
values per side. It keeps
`NativeLayoutBox::rect` as the outer border box and exposes a derived content
rectangle after border and padding insets; child flow and direct text begin at
that content origin. Side-specific margins consume normal-flow space without
margin collapsing. Percentages, negative/auto values, logical sides,
positioning, flex/grid, and fractional metrics remained
unsupported at the 016 checkpoint; later 045 adds bounded root horizontal
scrolling without nested scrolling.

The native locator grammar is explicit and bounded:

```text
ref=r<current-revision>:n<arena-index>
id=<exact-id>
role=<role>
role=<role>[name=<normalized-name>]
name=<normalized-accessible-name>
text=<normalized-element-text>
point=<unsigned-x>,<unsigned-y>
```

Resolution must produce exactly one current element. Unknown locator forms,
missing targets, duplicate matches, stale references, and non-element
references fail explicitly. Actionability checks for disabled controls,
read-only textboxes, and unsupported action roles also fail before mutation.
The grammar is a semantic locator contract, not a CSS selector implementation;
general CSS selector coverage belongs to a later CSS/layout phase.

The native backend accepts semantic `Click`, `Type`, focused-text `KeyPress`,
`KeyDown`, `KeyUp`, and `Shortcut` actions plus bounded vertical
`Scroll` actions plus the native `point=<x>,<y>` click-target extension. A
point is checked against the
viewport, resolved to the deepest visible layout box, and walked to the
nearest actionable semantic ancestor before focus or control state changes.
Semantic element actions perform a bounded nearest-edge root scroll when a
resolved target has a layout box outside the active viewport; the scroll is
folded into the following action state transition without an extra revision.
Explicit point clicks never scroll or adjust coordinates. Read-only preflight
does not scroll and continues to report outside-viewport actionability.
Explicit scroll changes the root viewport only; horizontal deltas are denied
and edge/no-op scrolls do not mutate the revision. Click focuses
supported buttons, links, checkboxes, radios, textboxes, and comboboxes;
checkbox and radio state changes are retained in the document owner. Clicking
an option in a single-select combobox selects it and clears its siblings. Type
replaces private state for native `input` and `textarea` textboxes. KeyPress
and unmodified editing shortcuts insert at the owned caret, replace selected
ranges, and remove the adjacent Unicode scalar for Backspace/Delete; Ctrl/Meta+A
and bounded arrow/Home/End defaults update the owned range. A
bounded visibility gate recognizes `hidden`, `aria-hidden="true"`, and computed
`display:none`/`visibility:hidden`; hidden subtrees are omitted from text,
layout, and hit testing. Supported local links perform the bounded default
navigation described above; unsupported links fail closed. No action performs
grapheme/bidi caret geometry, IME, clipboard, and platform keyboard services
remain outside this bounded selection model; form defaults are limited to the
bounded GET submission path above.
Each accepted mutating action advances the document revision exactly once, so
earlier references must be re-observed. The effects operation returns the current
revision and changed bit; bounded native event metadata remains an internal
Rust inspection surface.

## Backend capability contract

The native profile is `partial` and declares:

Slices 713–717 add invoked runtime-valued `ImportCall`s for page classic/module
scripts, dedicated and shared Workers, preloaded classic `importScripts()`
dependencies, and rooted-file scripts. Both literal and runtime-valued calls
now use the same owner-bounded host request path; graph discovery does not
prefetch dynamic targets. Slice 721 adds the dynamic options argument for
default JavaScript and JSON modules, spec-ordered string/options conversion,
and URL-plus-type identity across those owners. Service Worker calls reject
before transport while still evaluating their arguments/options. Document
import maps remain Document-scoped; workers use their own script URLs and
referrers. Remaining gaps are other module types and scheduling beyond the
bounded host turns; “dynamic registration” in the exclusions still means
behaviors beyond bounded Document import-map registration.

| Capability | Level | Current contract |
|---|---|---|
| lifecycle | available | initialize and explicit close |
| navigation | available | local resources plus bounded external HTTP(S) HTML navigation, inline/classic/module-root/static-graph/dynamic-import child scripts with bounded parser-blocking/async/defer ordering, runtime-valued page, Dedicated/Shared Worker scripts and `importScripts()` dependencies, and rooted-file imports through bounded host loading, bounded task turns, and bounded GET/POST forms with urlencoded, multipart, and text/plain encodings plus validated submitter overrides; selected parent-brokered stylesheet/CSS import/font, image/media, image preload, and classic/module-script resources are covered, while general resource initiators, complete preload destination/CORS/integrity matching and priority scheduling, standards-complete parser timing, and browser-wide page-loading parity remain open |
| contexts | available | up to 32 independent page targets with one explicitly selected active target; create, select, list, and close are native-owned |
| evidence | available | bounded URL, title, visible text, revision; native semantic projection is Rust-only |
| action | available | semantic click/type, focused-text printable/Backspace/Delete key input, bounded single- and multi-select option interaction, bounded semantic root scroll-into-view, bounded vertical root scrolling, bounded GET or POST form defaults with supported encodings and submitter overrides, plus native point targets for supported local controls; text selection, IME, inner CSS scroll-container adjustment, and nested scrolling remain open |
| effects | available | current revision and changed signal; bounded event metadata is Rust-only |
| script | available | bounded QuickJS ECMAScript with a refreshed `window`/`document` snapshot, bounded inline/classic/module-root page-script loading and parser/lifecycle ordering, HTTP(S) static module graphs and invocation-driven dynamic imports with JSON options/type identity across page, dedicated/shared Worker, classic importScripts dependencies, and rooted-file owners, bounded due-time `setTimeout`/`setInterval` turns, policy-owned bounded GET, same-origin string-body POST, and bounded cross-origin simple/preflighted POST `fetch()` promises with independent text/json/blob/UTF-8 arrayBuffer/bytes response reads and bounded demand-driven transport-backed incremental `ReadableStream` response bodies split into 8 KiB chunks with one-part reader demand, reader lock/release/cancel, transport cancellation, and bounded per-branch clone queues, bounded response bodyUsed and clone ownership, bounded Request bodyUsed, clone ownership, static ReadableStream bodies, and text/json/blob/arrayBuffer/bytes/formData consumers for bounded URL-encoded and multipart bodies, and bounded underlying-source ReadableStream start/pull/cancel controllers with queue backpressure, bounded byte-source strategies and BYOB readers/controllers with partial-buffer delivery through Fetch and tee owners, a bounded read-only response Headers view with validated response names, duplicate-name combination, deterministic sorted iteration, same-origin/CORS-exposed filtering, and script-unreadable `Set-Cookie`, plus canonical HTTP `statusText` propagation, and raw bounded byte-preserving response payloads for response body variants and binary Blob slicing, bounded Blob/File construction from ArrayBuffer and typed-array parts, bounded raw-byte-backed Blob/File request bodies for Fetch and synchronous/asynchronous XHR, bounded mutable Fetch Headers records with live owner-backed iterators plus plain-object custom request headers with JavaScript/Rust validation, forbidden/internal-header protection, same-origin transfer, and sorted multi-header CORS preflight authorization with bounded positive-`Access-Control-Max-Age` caching, bounded Fetch `cors`/`no-cors`/`same-origin` mode policy with fail-closed same-origin and no-cors request checks plus opaque cross-origin no-cors response projection, bounded Fetch `follow`/`error`/`manual` redirect policy with `redirected` and filtered `opaqueredirect` response projection, direct text-backed Blob/File request bodies with normalized MIME propagation and bounded observable fetch AbortController/AbortSignal cancellation with static abort/timeout/any composition, bounded text-only `FormData(form)` construction, text-backed and raw-byte-backed Blob/File parts, and multipart bodies with Rust-owned form association plus bounded live owner-backed `entries()`/`keys()`/`values()`/`[Symbol.iterator]()` iterators, and bounded URLSearchParams construction from strings, records, pair arrays, and pair iterables, mutation, sorting, live entries/keys/values iteration, and URL-encoded bodies, plus bounded GET/POST `XMLHttpRequest` with string, text-backed, and raw-byte-backed Blob/File request bodies, bounded `arraybuffer`/`blob`/`json` response types, page XML MIME `responseXML`/`document` responses, and page and worker buffered upload `ProgressEvent` lifecycle, canonical case-insensitive response-type selection with state-gated mutation, bounded non-zero timeout with zero disabling the extra deadline, request-local abort/reset state, bounded `readystatechange`/`abort`/`timeout` callbacks, response-header validation/filtering/sorting, and stale-continuation suppression, bounded synchronous XHR for fixture and HTTP(S) page/worker owners with the existing loader policy and terminal lifecycle, bounded persistent WebSocket text/binary/Ping-Pong transport and EventSource/SSE stream transport with serialized open/message/error/close delivery, bounded classic/module service-worker registration, install/activate lifecycle, longest-scope navigation/Fetch interception, validated worker-generated responses, and page registration/controller state, from explicit evaluations and initial page scripts, typed click/form-submit/attribute/focus commands, persistent listener records, bounded Event/CustomEvent capture/target/bubble dispatch, cancelable click preflight, transactional type/input/change event re-entry, bounded common constraint validation for required/email/URL/length/numeric/date/month/time/datetime-local/pattern controls, bounded `validity`/`validationMessage`/`willValidate` snapshots with `checkValidity()`/`reportValidity()` and custom validity, submitter event metadata and successful-control serialization, bounded external form ownership, bounded multipart/text/plain form encodings and validated `formaction`/`formmethod`/`formenctype` overrides, bounded `readyState`/`readystatechange`/DOMContentLoaded/load phase ordering, form `novalidate`/`formnovalidate` bypass, top-level link/form navigation handoff, and relative HTTP(S)/same-document resolution; no live Web IDL identity, complete child-frame lifecycle/resource parity, beforeinput/composition, full JavaScript RegExp `v`-flag/Unicode-set and file constraint validation or picker/UI parity, full live `ValidityState` identity, private-network access, streaming FormData body parity, complete XHR/Streams Web IDL semantics, complete Fetch Streams/Web IDL semantics, invalid raw response-header bytes, response trailers, full WebSocket/EventSource Web IDL identity, bounded requestAnimationFrame/cancelAnimationFrame and requestIdleCallback/cancelIdleCallback delivery with scheduled-callback error isolation, autonomous rendering opportunities, task-source fairness, background page scheduling, module types other than JavaScript/JSON, complete module scheduling, dynamic registration beyond bounded Document import maps, or browser-wide complete page-loading parity |
| capture | available | bounded PNG, JPEG, WebP, or PDF of the current logical page surface with viewport, clip, scale, full-page, and semantic element options; screenshot-containing evidence remains a separate image-bearing capture surface |
| storage | partial | Parent owns durable cookies and sends only owner-checked, URL-scoped script-visible projections; setter writes return to the parent. The sandboxed content-process loader has no cookie authority, rejects nonempty child journals, and fails closed on direct HTTP(S) requests. Covered targets use the parent broker regardless of owner URL scheme; local-owner documents run in the browser engine with its parent loader, and local non-network resources remain local. Remaining request classes need parent-broker wiring before their network behavior is available. Web Storage profile/event support and bounded IndexedDB exist; full cookie-policy and IndexedDB parity remain open. See the [cookie authority contract](../plan/native-engine-browser-profile.md#parent-owned-cookie-authority), [Slice 843 audit](../../internal-docs/docs/plan/tasks/native-engine-browser-843.md), and [Slice 845 waitUntil regression](../../internal-docs/docs/plan/tasks/native-engine-browser-845.md). |
| prompts | partial | bounded alert/confirm/prompt metadata, FIFO pending state, `dialogOpen`, process-backed exact-ID modal continuation through opt-in Rust/resident-service controllers, terminal CLI/TUI, and standalone/persistent MCP, plus sticky-activation-gated top-level and bounded descendant-frame `beforeunload` handling with inherited sandboxed-modals checks and generic browser copy; in-process JavaScript modal realms and cross-platform certification remain open |
| downloads | available | bounded HTTP(S) anchor `download` attributes queue a parent-owned transfer; runtime, CLI, and MCP complete the oldest queued download for the selected target into an existing directory with sanitized collision-free file creation, SHA-256 evidence, stable completion IDs, and bounded cancellation/listing; chooser UI, programmatic/object-URL downloads, streaming/progress, service-worker interception, and cross-target/frame parity remain open |

The page XHR document branch also recognizes `text/html` alongside XML MIME
responses and returns a bounded detached HTML document with head/body/title
projections, read-only lookup, and HTML serialization; default-type HTML XHR
remains a text response and worker XHR remains unchanged in that slice. Page
and worker `responseText` now use guarded internal projections: text is
available during buffered `LOADING`/`DONE`, incompatible response types throw
`InvalidStateError`, and `open()`/terminal resets cannot leak prior text.

Within the available script profile, classic and module dedicated `Worker`
creation is available for local fixtures and HTTP(S) pages. Worker source uses
the shared resource and `worker-src` policy path, each worker has an isolated
bounded QuickJS realm, messages/errors/termination cross an explicit page-turn
queue, due timers are pumped at that boundary, and bounded static
`importScripts()` dependencies preload through the same owner. Worker Fetch
uses the shared HTTP(S) loader with owner-tagged requests, bounded raw-byte
responses, response streams, `Headers`/`Request`/`Response` identity, URL and
URLSearchParams parsing/mutation, structured worker `location`, bounded
`navigator` identity, signal-aware worker Fetch cancellation with late-result
suppression, worker text/byte encoding, structured cloning, EventTarget/Event
identity, OS-seeded worker and page `crypto`, and body ownership inside the
worker realm. Asynchronous
worker XHR, persistent worker WebSocket, and worker EventSource/SSE use the
same owner-tagged content-process boundary and bounded page-turn delivery.
Worker EventSource open/read/reconnect/close use the parent network/cookie
broker. Worker XHR's Fetch host path and persistent worker WebSocket commands
also use the owner-bound parent broker for HTTP(S) workers; the current
Slice 843 fail-closed audit rejects a missing broker instead of retrying those
network operations through the child loader.
Dedicated-worker `MessagePort` transfer now crosses that boundary in both
directions, including worker-created ports returned to a page. Shared/service/
worklet workers, richer transferable types, dynamic/exact `importScripts()`
timing, automatic background task-source fairness, and complete Worker Web IDL
semantics remain outside the current profile.

Within the available script profile, native Fetch `Response.clone()` creates a
bounded fresh response/header/body owner; full disturbance and Web IDL
semantics remain explicitly outside the profile.

The profile limitations are surfaced through `BackendProfile`. The dispatcher
returns typed capability denials for omitted operations. `EvidenceLevel::Deep`
can return a bounded incomplete projection; screenshot-containing levels are
explicitly denied because the shared semantic evidence schema has no image
payload. The separate capture operation supports bounded PNG, JPEG, WebP, and
PDF bytes. No operation silently falls back to CDP, the proof backend, or
another resource loader.

## Errors and recovery

### Modal JavaScript dialog continuation

The process-backed native page shim supports synchronous continuation for
bounded `alert`, `confirm`, and `prompt` calls when a responsive host controller
is enabled. Without one, the runtime keeps its nonblocking event-queue path so
sequential callers are not stranded waiting for a response. Slice 734 added
continuation through the persistent owner; slice 735 adds the opt-in
`BrowserRuntimeSession::connect_native_with_modal_dialogs` constructor and
`NativeDialogController` API. The controller inspects and resolves an exact
target/frame-owned prompt without taking the page-operation lock, allowing the
original browser future to resume in place. Ordinary constructors remain
nonblocking until their host has connected such a controller. This public
Rust path covers process-backed realms only. Slice 736 extends the same
out-of-band controller to the resident development `BrowserService` when
`modalDialogs` is explicitly enabled; the controller is independent of the
serialized command worker. Default service sessions remain non-modal until an
interactive host opts in. Slice 737 connects the Glass Dev TUI to that handle:
native TUI starts opt into modal dialogs, the modal owns prompt/confirm/alert
input while the page operation remains suspended, and confirmed quit resolves
the exact pending dialog before worker cleanup. Explicit TUI `--attach` stays
on Chromium/CDP without native modal control. One-shot CLI, standalone MCP,
and persistent MCP dialog surfaces now host process-backed dialogs. In-process
modal execution and full cross-surface browser parity remain open issue #40
gates.
`GCWP-0.1` requires the invoking page script to suspend at the dialog call,
publish a target/frame-owned pending prompt to the Glass control plane, and
resume at the same call site with the chosen result. The accept path for
`prompt` carries the user's response text; dismiss returns `null`. The page's
task and microtask progress remains paused while the prompt is open, while
status and dialog controls remain serviceable. The execution must not be
replayed after resolution, and cancellation or owner failure must release the
suspended operation without committing partial navigation state.

Slices 734 through 740 implement this contract for process-backed HTTP(S) page
scripts and explicit evaluation, first through the persistent-owner control
path, then the standalone Rust controller and resident service, and finally
the TUI's responsive dialog surface. Slice 738 adds a terminal-hosted dialog
surface to one-shot native CLI commands. Slices 739–740 add standalone and
persistent native MCP elicitation hosts. Slice 741 adds sticky-activation-
gated, top-level `beforeunload` confirmation through those hosts and the local
navigation owner, including asynchronous cross-document history traversal,
without exposing page-authored warning text. Slice 742 also closes the
synchronous local-history bypass: same-document traversal stays in place,
local cross-document traversal runs the outgoing lifecycle and fails closed
when an activated cancellation needs a user decision, and process-backed
synchronous traversal requires the async history API. History commits flush
queued outgoing lifecycle effects. Default constructors without a live
controller retain nonblocking JavaScript dialog events; an eligible
`beforeunload` navigation instead fails closed with an explicit error.
Cross-document `HistoryGo` surfaced inline from an outgoing process-backed
lifecycle mutation fails with a typed re-entry error before moving the history
selection; ordinary page History API commands outside outgoing lifecycle
dispatch retain their queued handling. The async mutation path passes lifecycle
context explicitly, avoiding mutable guard state across cancellation points.
In-process JavaScript modal page realms and cross-platform certification
remain part of the issue #40 gate. Slice 743 locally verifies the specified
descendant-frame unload traversal and inherited sandboxed-modals behavior;
that bounded coverage does not establish full iframe sandbox or browser
parity.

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

Slice 740 extends this contract to a named persistent native session using the
owner's existing out-of-band status and exact-ID dialog-control channel. The
MCP caller, not the persistent owner, owns elicitation. A client without form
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

Phase 1 and current Phase 2 semantic-DOM/interaction tests cover:

- lifecycle transitions and repeated/invalid close behavior;
- `about:blank`, percent-decoded `data:` HTML, registered fixtures, and
  bounded external HTTP(S) HTML documents;
- raw-fragment URL retention and bounded same-document local navigation;
- exact visible fragment-target scroll and saved history offsets;
- bounded percent-decoded fragment identifiers for exact visible local IDs;
- bounded legacy `<a name>` fragment identifiers as an exact-ID fallback;
- bounded `#:~:text=start[,end]` visible text-fragment targets;
- bounded text-fragment prefix/suffix affixes within one visible text run;
- bounded root horizontal/vertical scroll extents, independent clamping, and
  two-axis projection through layout, hit testing, display, raster, and history;
- bounded independent `overflow-x`/`overflow-y` `hidden`/`clip` rectangles
  through paint, viewport projection, point hit testing, and root-overflow
  measurement, with shorthand/longhand cascade precedence;
- semantic local anchor activation through dispatcher click;
- fixture-relative local link resolution with same-host enforcement;
- title and visible-text projection with hidden `head`, `script`, and `style`;
- bounded history entries, monotonic revisions, and explicit Rust traversal;
- root and nested element scroll restoration across same-document and full
  resource history traversal, including content-process synchronization;
- bounded alert/confirm/prompt metadata, content-worker forwarding, pending
  dialog inspection, `dialogOpen` verification, and native accept/dismiss
  routing;
- bounded native request operation accounting, completion sequencing, and
  `network-quiet` waits across navigation, direct fetch, and external script
  operations;
- direct external anchor activation through the content-process event bridge,
  click cancellation, and asynchronous native navigation;
- cross-origin anchor `download` activation, parent-owned queued transfer,
  collision-free existing-directory writes, completion digest/IDs, and
  download-start verification;
- deterministic scheduler ordering and queue bounds;
- failed navigation preserving the previous state;
- dispatcher capability denial and explicit Chromium/no-fallback backend
  selection;
- supported semantic roles, associated labels, attributes, and revision-bound
  references;
- duplicate and stale semantic targets plus supported control metadata;
- focus, checkbox/radio state, text-control state, bounded effects, and
  pre-mutation rejection of stale, disabled, read-only, and unsupported targets;
- deterministic single-select defaults, option selection, sibling clearing, and
  rejection of unsupported multi-select behavior;
- hidden-subtree text exclusion, semantic hidden metadata, and pre-mutation
  rejection of hidden controls.
- local and child-owned QuickJS host projection, persistent globals, opaque and
  tuple origins, bounded top-level `await`, typed JavaScript DOM commands,
  one-revision command batches, form/option state, attributes, effects, and
  fresh host re-projection.
- opt-in revisioned local-storage/cookie profiles, origin/context-filtered
  storage events across local and sandboxed content processes, bounded `P.events`
  journal records, `P.readers` leases with stale-reader recovery, acknowledged
  prefix compaction under `P.lock`, and full storage-state replacement IPC.
- raw-text/RCDATA containment for script, style, title, and textarea content,
  including unterminated-element behavior.
- bounded stylesheet/inline selector matching and display/visibility cascade
  feeding visible text and semantic actionability.
- deterministic integer-pixel normal-flow layout, bounded width/height
  declarations and min/max width/height constraints, physical padding/margin
  shorthand and longhand cascade, explicit box sizing, outer/content
  rectangles, hidden-box exclusion, and Rust-only layout inspection.
- point hit testing with viewport bounds, deepest-hit ordering, actionable
  ancestor resolution, and pre-mutation rejection for empty/out-of-viewport
  points.
- matching-revision display-list generation with bounded clear/fill/text/border
  commands and explicit unsupported-paint boundaries.
- deterministic bounded RGBA surface replay, source-over blending, fixed-glyph
  text drawing, viewport clipping, and explicit surface-allocation limits.
- bounded local opacity parsing and subtree display-list markers, nested
  transparent-layer replay, inside-out source-over group compositing, and
  explicit aggregate layer depth/pixel limits without changing layout or hit
  testing.
- bounded inherited physical `text-align:left|center|right` parsing and
  cascade, deterministic fixed-cell line offsets across direct text and
  supported inline boxes, and shared layout/paint/raster/hit-test coordinates.
- bounded 15-layer/unlayered `revert-layer` rollback for inherited
  `text-align`, `text-align-last`, and `text-justify`, with private declaration
  state and unchanged line/artifact owners.
- bounded standalone case-insensitive `inherit`, `initial`, `unset`, and
  one-author-origin `revert` for inherited `text-align`, `text-align-last`,
  `text-justify`, and `direction`, with parent/root fallbacks, invalid-later
  preservation, logical `ltr`/`rtl` projection, and unchanged layout,
  display-list, raster, point-hit, semantic, and diagnostic owners.
- bounded 15-layer/unlayered `revert-layer` rollback for inherited
  `white-space`, with private declaration state, five finite modes, inherited/
  root fallback, and unchanged line-flow/artifact owners.
- bounded 15-layer/unlayered `revert-layer` rollback for inherited
  `line-height`, with private declaration state, positive-pixel `Option<u32>`
  fallback, and unchanged flow/artifact owners.
- bounded 15-layer/unlayered `revert-layer` rollback for inherited
  `direction`, with private declaration state, finite `ltr|rtl` fallback,
  unchanged logical text/flex/wrapped-line mapping, and preserved
  source/semantic order and shared artifacts.
- bounded 15-layer/unlayered `revert-layer` rollback for non-inherited
  `flex-direction`, with private declaration state, finite row/row-reverse/
  column/column-reverse values, local row fallback, finite `flex-flow`
  expansion, and preserved flex/artifact owners.
- bounded 15-layer/unlayered `revert-layer` rollback for non-inherited
  `flex-wrap`, `justify-content`, `align-items`, `align-self`, and
  `align-content`, with private declaration state, native fallbacks, finite
  `flex-flow`/`place-content` expansion, and preserved flex line/item
  artifacts.
- bounded 15-layer/unlayered `revert-layer` rollback for non-inherited flex
  item sizing and the standalone `flex`, `flex-flow`, and `place-content`
  shorthands, with private component state, finite expansion, independent
  fallback resolution, and preserved flex line/item artifacts.
- bounded `rgba(R, G, B, A)` functional alpha parsing for background, border,
  and text colors, with shared fixed-point quantization, display-list color
  ownership, and integer source-over replay.
- bounded inherited `text-decoration:none|underline|overline|line-through`
  parsing and cascade, including distinct shorthand combinations, compact
  immutable text-command decoration bits, and deterministic clipped
  alpha-aware fixed-cell line replay.
- bounded inherited ASCII `text-transform:none|uppercase|lowercase` parsing and
  cascade, transformed fixed-cell layout fragments, and consistent wrapping,
  text-fragment, display-list, and root-overflow consumers.
- bounded inherited `vertical-align:baseline|top|middle|bottom` parsing and
  cascade, with clamped fixed-cell top/middle/bottom offsets applied to
  complete inline-item box and text artifact ranges during line flush.
- bounded non-inherited `justify-content:normal|flex-start|center|flex-end|
  space-between|space-around|space-evenly|stretch`
  parsing and cascade, fixed-width flex-row free-space placement, deterministic
  gap distribution, overflow preservation, and shared layout/paint/scroll/
  hit-test coordinates.
- bounded non-inherited signed flex-item `order` in `-1024..=1024` parsing and
  cascade, stable visual `(order, source_index)` sorting, source-order semantic
  preservation, and shared layout/paint/scroll/hit-test coordinates.
- bounded non-inherited `align-items:flex-start|center|flex-end` parsing and
  cascade, explicit/auto cross-axis line sizing, complete item artifact
  translation, overflow preservation, and shared layout/paint/scroll/
  hit-test coordinates.
- bounded non-inherited `align-content:flex-start|center|flex-end|space-between`
  for wrapped rows, with explicit-height positive cross-line distribution and
  complete line artifact translation.
- bounded non-inherited `align-content:space-around` for wrapped rows, with
  saturating integer slot-center offsets and complete line artifact translation.
- bounded non-inherited `align-content:space-evenly` for wrapped rows, with
  equal leading, inter-line, and trailing integer slots and complete line
  artifact translation.
- bounded non-inherited `flex-wrap:wrap-reverse` for eligible fixed-width
  rows, preserving source-order line formation while reversing physical line
  stacking with signed complete-artifact translation.
- bounded explicit non-inherited `align-content:stretch` for wrapped
  fixed-width rows, expanding line heights by deterministic integer shares and
  preserving the shared normal/wrap-reverse artifact consumers.
- bounded explicit case-insensitive `align-content:inherit` propagation
  through the private parent-style chain, while omitted `align-content` stays
  non-inherited and uses the existing `flex-start` fallback.
- bounded explicit case-insensitive `justify-content:inherit` propagation
  through the private parent-style chain, while omitted `justify-content` stays
  non-inherited and uses the existing `flex-start` fallback.
- bounded explicit case-insensitive `align-items:inherit` propagation through
  the private parent-style chain, while omitted `align-items` stays
  non-inherited and uses the existing `flex-start` fallback.
- bounded explicit case-insensitive `align-self:inherit` propagation through
  the private parent-style chain, while omitted `align-self` remains local
  `auto` and explicit `auto` delegates to the containing `align-items` owner.
- bounded explicit case-insensitive `flex-direction:inherit` propagation
  through the private parent-style chain, while omitted `flex-direction`
  remains local with the bounded `row` fallback and finite `flex-flow`/
  longhand component precedence remains intact.
- bounded explicit case-insensitive `flex-wrap:inherit` propagation through
  the private parent-style chain, while omitted `flex-wrap` remains local with
  the bounded `nowrap` fallback and finite `flex-flow`/longhand component
  precedence remains intact.
- bounded explicit case-insensitive `flex-flow:inherit` projection through
  the existing private direction and wrap owners, while omitted `flex-flow`
  remains local with the bounded `row`/`nowrap` component fallbacks.
- bounded explicit case-insensitive `flex:inherit` projection through the
  existing private grow, shrink, and basis owners, while omitted `flex` remains
  local with the bounded `0 1 auto` component fallbacks.
- bounded explicit case-insensitive `flex-grow:inherit` propagation through
  the existing private grow owner, while omitted `flex-grow` remains local with
  the bounded `0` fallback.
- bounded explicit case-insensitive `flex-shrink:inherit` propagation through
  the existing private shrink owner, while omitted `flex-shrink` remains local
  with the bounded `1` fallback.
- bounded explicit case-insensitive `flex-basis:inherit` propagation through
  the existing private basis owner, while omitted `flex-basis` remains local
  with the bounded `auto` fallback.
- bounded explicit case-insensitive `row-gap:inherit` and
  `column-gap:inherit` propagation through the existing private row/column gap
  owners, while omitted longhands remain local with the bounded `0` fallback
  and shorthand/longhand precedence remains bounded.
- bounded non-negative fixed-pixel `text-indent` parsing and cascade for the
  first line of block containers, with one-cell clamping and shared
  layout/wrapping/fragment/paint/hit-test/overflow coordinates.
- bounded inherited non-negative fixed-pixel `word-spacing` across collapsed
  and preformatted ASCII spaces, with shared wrapping, fragment, alignment,
  display-list, raster, hit-test, and root-overflow coordinates.
- bounded inherited text-color resolution through DOM parent links, with
  explicit child overrides feeding deterministic text-run commands.
- bounded `overflow:hidden`/`overflow:clip` ancestor intersections on
  fill/text commands and
  software-surface clipping, viewport projection, and point-hit filtering with
  no nested scrolling or screenshot-evidence capability.
- bounded solid-border parsing, deterministic `BorderRect` command ordering,
  inside-the-box border replay, and clip/source-over enforcement.
- independently cascaded physical side-specific solid/dashed/dotted borders,
  side-aware content-box/border-box insets, deterministic side paint data,
  integer pattern phase, corner precedence, ancestor clipping, and root-scroll
  replay.
- bounded one-to-four-value physical border-radius shorthand expansion,
  conservative concrete-box normalization, rounded fill/border replay, and
  rounded point hit testing with explicit rejection of unsupported radius forms.
- bounded inline-box preflight line placement, deterministic line-height flow,
  and consistent layout/display-list/hit-test coordinates for adjacent inline
  elements.
- bounded positive-pixel line-height parsing/cascade, bounded inheritance
  through the DOM style walk, flow minimums, inline auto-height behavior, and
  explicit-height precedence.
- bounded logical-surface PNG encoding, capture-byte enforcement, read-only
  revision behavior, real native backend dispatch, and explicit JPEG/PDF
  denials.
- bounded physical padding/margin cascade, content-box/border-box sizing,
  outer/content layout rectangles, side-aware margin flow, and content-origin
  text paint.
- bounded source-whitespace boundaries across direct text, `display:contents`,
  and supported inline flow items, including source-order separator paint and
  drop-on-wrap behavior.
- bounded rectangular `overflow:hidden`/`overflow:clip` ancestor clips shared by paint,
  viewport rectangle projection, and point hit-testing, including nested clip
  intersection in document coordinates.
- bounded hard `<br>` line breaks in supported inline flow, including leading,
  consecutive, trailing, and hidden-break behavior without synthetic semantic
  or paint nodes.
- bounded root viewport scrolling, content-height/max-offset derivation,
  viewport-to-document hit-test mapping, translated software replay/capture,
  clamping, and revision/effect behavior for moved scroll actions.
- explicit Rust native-session construction and feature-gated CLI dispatch for
  local and bounded HTTP(S) URL shapes, including rejection of remote browser
  endpoints and unsupported browser-only flags.

The completed native-engine-browser-194 slice closes document-type construction
after parsed projection. `document.implementation.createDocumentType()` now
creates bounded `DocumentType` nodes with metadata, cloning, document-root
insertion, duplicate/hierarchy validation, frame batching, and persistent
identity refresh across local, HTTP(S) content-worker, same-origin frame, and
nested-frame realms. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-194.md`; broader DOMImplementation,
tree-builder, and Web IDL/conformance promotion remain issue #40 work. The
bounded malformed-input recovery subset is recorded in the later
`native-engine-browser-195` checkpoint.

The completed native-engine-browser-197 slice completes bounded `Attr`
participation in the shared `Node` contract. Constructed attributes now expose
detached node accessors, clone/equality behavior, empty child collections, and
root/connectivity semantics while retaining `ownerElement` as their sole
ownership link. Local, content-worker, and same-origin frame realms use the
same host implementation. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-197.md`. Namespace-aware storage, XML
documents, complete Web IDL descriptor parity, and browser-wide conformance
remain issue #40 work.

The completed native-engine-browser-201 slice extends that bounded attribute
surface with namespace-qualified identity. The native owner and content-worker
wire retain a qualified-name namespace map; local, detached, HTTP(S), and
same-origin frame realms expose XLink/XML/XMLNS-aware `getAttributeNS`,
`setAttributeNS`, `removeAttributeNS`, `Attr`, and `NamedNodeMap` behavior; and
cloning plus foreign-content fragment parsing preserve the same identity.
Unsupported namespace URIs and reserved-prefix mismatches fail closed with
`NamespaceError`. XML documents, namespace-aware CSS selectors, complete Web
IDL descriptor parity, and browser-wide conformance remain issue #40 promotion
work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-201.md`.

The completed native-engine-browser-202 slice adds a typed `SvgStroke` display
command for the existing SVG `rect`, `circle`, and `ellipse` layout families.
The software rasterizer paints deterministic inside-bounded rings with shared
scroll translation, clipping, alpha blending, fill-less behavior, bounded
numeric/`px` widths, `stroke="none"`, and `currentColor` resolution. SVG paths,
line caps/joins, transforms, viewBox mapping, gradients, markers, and external
resources remain later issue #40 promotion work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-202.md`.

The completed native-engine-browser-203 slice adds bounded SVG `line`,
`polyline`, and `polygon` geometry. Shared point parsing feeds layout bounds,
typed `SvgPolygonFill` and `SvgPolyline` commands, even-odd polygon fill,
segment-distance stroke coverage, clipping, scroll translation, alpha
composition, and hit-test ownership. Malformed or over-limit point lists fail
closed. SVG paths, explicit cap/join styles, dash arrays, transforms, viewBox
mapping, gradients, markers, and external resources remain later issue #40
promotion work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-203.md`.

The completed native-engine-browser-204 slice adds bounded straight SVG path
support for absolute/relative `M`, `L`, `H`, `V`, and `Z` commands. Parsed
subpaths feed layout bounds, typed `SvgPathFill`/`SvgPathStroke` commands,
even-odd fill, segment-distance stroke coverage, clipping, scroll translation,
alpha composition, and hit-test ownership. Curves, arcs, dash arrays,
explicit cap/join styles, transforms, viewBox mapping, gradients, markers, and
external resources remain later issue #40 promotion work. Exact evidence is
recorded in `internal-docs/docs/plan/tasks/native-engine-browser-204.md`.

The completed native-engine-browser-205 slice adds bounded quadratic and cubic
SVG path curves through absolute/relative `Q` and `C` commands. Fixed-count
curve flattening feeds shared `NativeSvgSubpath` layout bounds, typed path
fill/stroke commands, polygon/segment rasterization, clipping, scroll
translation, alpha composition, capture, and hit-test ownership. Smooth or
reflected commands, elliptical arcs, dash arrays, explicit cap/join styles,
transforms, viewBox mapping, gradients, markers, and external resources remain
later issue #40 promotion work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-205.md`.

The completed native-engine-browser-206 slice adds bounded smooth/reflected
`S`/`T` and elliptical-arc `A` SVG path commands. The evaluator reflects only
the control point allowed by the preceding command, converts arcs through the
SVG endpoint-to-center algorithm, and flattens them into the existing bounded
`NativeSvgSubpath` geometry. Finite-number checks, binary arc-flag validation,
at most 64 samples per arc, and the 2,048-point budget fail closed before
partial display geometry is published. The existing layout, typed path
fill/stroke, clipping, scroll, alpha, capture, and hit-test consumers remain
the single geometry path. Adaptive flattening, viewBox mapping, dash arrays,
explicit cap/join styles, gradients, markers, and external resources remain
later issue #40 promotion work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-206.md`.

The completed native-engine-browser-207 slice adds bounded affine SVG
transforms. `matrix`, `translate`, `scale`, `rotate`, `skewX`, and `skewY`
lists on SVG roots, groups, and supported shapes compose ancestor matrices in
the shared layout owner. Transformed rect/circle/ellipse/line/polyline/polygon
points and path subpaths feed the same typed fill/stroke display commands,
software rasterizer, clipping, scroll projection, capture, and hit-test
owners; identity transforms retain the pre-transform command forms. Malformed,
non-finite, unknown, and over-limit output fails closed. CSS transforms,
dash arrays, explicit cap/join styles,
gradients, markers, and external resources remain later issue #40 promotion
work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-207.md`.

The completed native-engine-browser-208 slice adds bounded SVG `viewBox` and
`preserveAspectRatio` mapping to the same affine transform owner. The default
`xMidYMid meet`, nine bounded alignments, `meet`, `slice`, and nonuniform
`none` modes convert user-space coordinates into the declared viewport before
the shared integer geometry path. Rect/circle/ellipse/line/polyline/polygon
points and path subpaths retain one layout, typed fill/stroke display-list,
software-raster, clipping, scroll, capture, and hit-test interpretation.
Malformed viewBox/viewport data fails closed. CSS sizing/percentages, nested
viewport placement, dash arrays, explicit cap/join styles,
gradients, markers, and external resources remain later issue #40 promotion
work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-208.md`.

The completed native-engine-browser-209 slice adds SVG viewport clipping to
the shared rectangle clip owner. Each supported descendant now receives the
intersection of its laid-out SVG ancestor viewports and any CSS overflow
clips; the combined document-space clip feeds projected bounds, typed display
commands, software replay, root-scroll translation, capture, and hit testing.
Layout bounds remain unchanged, and shapes outside the viewport cannot paint or
win shape hit ownership. Rounded clip paths, nested viewport placement,
clip-path/mask semantics, dash arrays, explicit cap/join styles, gradients,
markers, and external resources remain later issue #40 promotion work. Exact
evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-209.md`.

The completed native-engine-browser-210 slice adds bounded inline PNG data-URL
image replay to the shared native artifact path. Validated image elements now
use intrinsic/aspect-ratio sizing and carry decoded RGBA pixels through typed
display-list commands, nearest-neighbor software rasterization, source-over
alpha, clipping, scrolling, hit testing, and PNG capture. External image
resources, transfer/cache ownership, one CSS background-image URL layer, SVG image resources,
and animated formats remain active browser-completeness work. Exact evidence is
recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-210.md`.

The completed native-engine-browser-211 slice adds bounded external PNG image
resources through the content-owner boundary. Static external image sources
now use the shared HTTP(S) loader with credential, redirect, referrer, cookie,
mixed-content, and CSP `img-src` policy; successful PNG responses are decoded
to bounded RGBA pixels and transferred with their source and intrinsic
dimensions through the typed document wire. Parent layout, display-list,
software raster, clipping, scrolling, hit testing, capture, and successful
image load events consume the same resource owner; denied, malformed, or
failed images are non-fatal broken-image results. Decoded caching, responsive
sources, additional CSS image layers beyond the single background-image URL,
SVG image resources, animation, and additional formats remain
later issue #40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-211.md`.

The completed native-engine-browser-212 slice extends external PNG resources
through script mutation. The content owner rewalks the current static image
set after a script command batch, keeps resources whose node/source identity
is unchanged, fetches new or changed HTTP(S) sources through the existing
security policy, and publishes successful decoded RGBA pixels with the
mutation snapshot. Image `load` handlers run in the persistent page realm
before the snapshot is returned; broken resources do not abort the document.
Decoded caching, recursive handler loads, responsive sources, additional CSS
image layers beyond the single background-image URL, SVG image resources,
animation, and additional formats remain later issue #40 work.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-212.md`.

The completed native-engine-browser-213 slice adds bounded decoded PNG caching
to the shared external-image loader. Cacheable successful responses are keyed
by requested and final redirect URLs, while `no-store`, `no-cache`, stale
zero-age, privacy-sensitive `Vary`, and `Set-Cookie` responses are excluded.
Current document security policy is still evaluated before lookup, and the
same cache serves initial and script-reactive image discovery. The cache is
process-lifetime, bounded by the existing resource-entry limit, and does not
persist pixels to profiles; image freshness/revalidation is covered by the
later 347 slice; stylesheet, script, Fetch, and Service-Worker CacheStorage
freshness, concurrent coalescing, responsive sources, additional CSS image layers beyond the single
background-image URL, SVG image resources, animation, and other formats
remain active issue #40 work. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-213.md`.

The completed native-engine-browser-214 slice adds shared URL-reflected DOM
properties. Anchors, areas, bases, and links resolve `href`; image, script,
frame, embed, source, track, audio, and video elements resolve `src`; and forms
resolve `action` against the active document or same-origin frame URL. Setters
stringify and persist the author attribute through the existing typed command
bridge, so image `src` writes use the native resource path. Exact evidence is
in `internal-docs/docs/plan/tasks/native-engine-browser-214.md`.

The completed native-engine-browser-215 slice adds one native CSS
`background-image` URL layer. Inline PNG data URLs and external PNG resources
share bounded source identity, HTTP/CSP/mixed-content/referrer/cookie policy,
decoded caching, typed document-wire validation, software paint, clipping,
scrolling, capture, and script-driven style mutation. CSS repeat/position/size,
multiple layers, gradients, masks, filters, responsive selection, SVG image
resources, animation, and additional formats remain separate issue #40 work.
Exact evidence is in `internal-docs/docs/plan/tasks/native-engine-browser-215.md`.

The completed native-engine-browser-216 slice adds bounded image lifecycle
state to the same native host and content-process contract. `HTMLImageElement`
projections expose `complete`, `naturalWidth`, `naturalHeight`, and resolved
`currentSrc`; local data images derive intrinsic dimensions directly, while
external image attempts transfer validated source state alongside decoded
resources so successful and broken loads both reach a terminal state. `src`
mutation/removal resets the per-element state and stale node/source entries are
discarded before publication. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-216.md`.

The completed native-engine-browser-217 slice extends that image owner with
terminal error delivery. External image discovery and script mutation now
retain a typed `Error` resource event when policy, transport, status, MIME, or
PNG decoding rejects the attempt; the content realm dispatches it with the
same validated host-event path as `load`, as a non-bubbling and
non-cancelable event. Existing successful image, background-image, lifecycle,
and wire-validation behavior remains unchanged. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-217.md`.

The completed native-engine-browser-218 slice adds the image event-handler
properties `onload` and `onerror`. They are backed by the same target-local
listener registry as `addEventListener`, with replacement and non-callable
removal semantics, and receive the typed non-bubbling resource events emitted
by initial and script-mutated external image loading. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-218.md`.

The completed native-engine-browser-219 slice adds the standard `img` semantic
role and derives its accessible name from the `alt` attribute. An explicit
empty `alt` remains an empty accessible name while preserving the image role;
existing `aria-label` and `aria-labelledby` precedence is unchanged. The
shared semantic owner means local documents and validated content-process
snapshots expose the same image projection. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-219.md`.

The completed native-engine-browser-220 slice adds bounded responsive image
selection. Width (`w`) and density (`x`) candidates are selected against the
configured viewport/device scale, with simple `sizes` media conditions and
`px`/`vw` lengths feeding width selection. The selected source is the one
fetched and transferred through the existing image lifecycle, so intrinsic
dimensions and `currentSrc` remain coherent after initial load and script
mutation. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-220.md`.

The completed native-engine-browser-221 slice extends that owner to
`<picture>`. Direct preceding `<source>` children are considered in document
order; a source must match the bounded viewport-width media grammar, pass the
`image/png` type gate, and provide a valid `srcset` before it can win over the
`<img>` fallback. The selected source continues through the existing
`srcset`/`sizes` candidate algorithm, content-process policy and cache, typed
image wire, intrinsic state, `currentSrc`, paint, and terminal load/error
events. Mutating source `media`, `type`, `srcset`, or `sizes` re-evaluates the
picture selection through the same native refresh path. Complex media queries,
non-PNG decoders, complete preload destination matching/fetch-priority
scheduling, and full source-element
Web IDL remain explicit promotion work. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-221.md`.

The completed native-engine-browser-222 slice extends the image decoder owner
to JPEG. Data URLs and external HTTP(S) responses with `image/jpeg` now use a
bounded pure-Rust decoder configured for RGBA output, bounded dimensions,
transfer bytes, and progressive scan count; the resulting pixels share the
existing intrinsic sizing, display-list, software raster, clipping, capture,
cache, typed document-wire, and terminal load/error paths. The picture type
gate accepts `image/jpeg` in addition to PNG. Unsupported formats, malformed
bytes, oversized decoded output, and over-limit progressive images remain
non-fatal broken-image results. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-222.md`.

The completed native-engine-browser-223 slice extends the image decoder owner
to static WebP. Local data URLs and external HTTP(S) `image/webp` responses
now decode to bounded RGBA pixels and share intrinsic sizing, display-list
paint, software replay, clipping, capture, cache, typed-wire, and terminal
load/error behavior with PNG and JPEG. The picture type gate accepts WebP when
the source is static; animated WebP is rejected until a native frame/timing
owner exists, avoiding a false first-frame-only playback claim. Exact evidence
is in `internal-docs/docs/plan/tasks/native-engine-browser-223.md`.

The completed native-engine-browser-224 slice extends the image decoder owner
to static GIF. Local data URLs and external HTTP(S) `image/gif` responses now
decode one full-canvas frame to bounded RGBA pixels, with decoder memory,
dimensions, pixel count, and transfer size validated before publication.
`<picture>` accepts GIF sources through the same source-selection, cache,
intrinsic-state, display-list, capture, and terminal load/error path. Multi-
frame, sub-rect, malformed, and over-limit GIFs remain broken until native
frame timing, compositing, and repaint invalidation are owned. Exact evidence
is in `internal-docs/docs/plan/tasks/native-engine-browser-224.md`.

The completed native-engine-browser-225 slice extends that owner to animated
GIF playback. The decoder composites bounded sub-rect frames onto a logical
RGBA canvas, applies GIF disposal rules, normalizes delays, and preserves loop
metadata. Display-list image and CSS background paint samples the current
frame from a monotonic animation clock for local data URLs and HTTP(S)
content-process resources; the typed wire validates every frame before
publication. Frame count, decoded-byte, encoded-transfer, and delay limits
fail closed without creating an unbounded animation allocation. Exact evidence
is in `internal-docs/docs/plan/tasks/native-engine-browser-225.md`.

The completed native-engine-browser-226 slice extends the same owner to
animated WebP. The existing pure-Rust WebP decoder yields bounded
full-canvas RGBA snapshots with blend/disposal handling, normalized non-zero
delays, and finite/infinite loop metadata. Image and CSS background display
commands sample those frames through the monotonic animation clock, while
local and HTTP(S) content-process paths share exact dimension, frame-count,
decoded-byte, and typed-wire validation. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-226.md`.

The completed native-engine-browser-227 slice adds APNG to the animated image
owner without a new dependency. The PNG decoder supplies bounded raw
subframes; the native compositor applies frame offsets, source/over blending,
none/background/previous disposal, normalized delays, and finite/infinite loop
metadata before storing full-canvas RGBA snapshots. Local data URLs,
HTTP(S) content-process resources, image paint, CSS background paint, and the
typed wire share the same validation and retained-byte budget. Exact evidence
is in `internal-docs/docs/plan/tasks/native-engine-browser-227.md`.

The completed native-engine-browser-228 slice connects image/svg+xml to the
existing SVG document and software-raster owners. Bounded local data URLs and
HTTP(S) content-process responses now render SVG images with intrinsic
dimensions, common `px` viewport lengths, and one-sided viewBox ratios through
`<img>`, CSS background paint, and `<picture>` source selection. The existing
image lifecycle, typed wire, transfer budget, clipping, capture, and load/error
owners remain shared; recursive data-SVG graphs are rejected before nested
decode. Exact evidence is in `internal-docs/docs/plan/tasks/native-engine-browser-228.md`.

The completed native-engine-browser-844 slice handles image subresources in a
live inline SVG. `<image href>` and `<image xlink:href>` reuse the existing
bounded image loader and typed resource owner; HTTP(S) requests go through the
parent broker, which alone selects profile cookies and persists response
`Set-Cookie`. `HttpOnly` remains unavailable to page script. Decoded pixels
feed SVG viewport geometry, clipping, display-list replay, and capture. This
does not permit recursive network fetches from a standalone SVG decoded as an
image. Parent-cookie persistence/source-replacement and CSP-denial integration
witnesses pass locally. See `internal-docs/docs/plan/tasks/native-engine-browser-844.md`;
Issue #40 remains open.

The completed native-engine-browser-229 slice adds the first geometry-aware
CSS background layer. Repeat modes, keyword/pixel/percentage placement,
explicit and aspect-ratio-preserving sizes, and partial edge-tile source
rectangles are resolved in the shared computed-style and display-list owners.
The software rasterizer validates those source rectangles and shares decoded
RGBA storage between repeated commands. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-229.md`.

The completed native-engine-browser-230 slice adds a one-layer CSS background
shorthand expansion over the shared computed-style, source-registry,
content-process, display-list, and raster owners. Common component order and
`center/cover no-repeat` syntax are accepted, while omitted components retain
their CSS initial resets and unsupported subproperties remain diagnostic.
Exact evidence is in `internal-docs/docs/plan/tasks/native-engine-browser-230.md`.

The completed native-engine-browser-231 slice adds the first positioned-layout
primitive to those shared owners. `position: relative` and bounded signed
pixel `top`/`right`/`bottom`/`left` offsets translate an element and its
descendant layout range after final sizing, leaving sibling flow allocation
unchanged. The resulting boxes drive display-list paint, scrolling, capture,
overflow clipping, and hit testing through the existing geometry path. Exact
evidence is in `internal-docs/docs/plan/tasks/native-engine-browser-231.md`.

The completed native-engine-browser-232 slice adds the first out-of-flow
positioned layout owner. `position: absolute` accepts bounded signed pixel
insets and is omitted from normal block, flex, and grid item allocation. The
layout builder carries the nearest positioned, flex, grid, or initial
containing block, lays out the absolute subtree once, and translates its
complete emitted range after its final size resolves. Later paint-order,
overflow, scroll, capture, and hit-test owners therefore consume one source of
truth. `position: fixed` is intentionally not accepted yet: viewport-anchored
boxes need an explicit shared projection/lifecycle representation so scrolling
cannot turn them into ordinary document-space boxes. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-232.md`.

The completed native-engine-browser-233 slice adds that shared viewport
projection representation for `position: fixed`. Fixed children are placed
against the initial viewport containing block, removed from normal block,
flex, and grid allocation, and marked through every descendant box/text range.
When a layout snapshot receives a root scroll offset, fixed geometry and its
cached clips are rebased by that offset before the existing document-to-
viewport subtraction; fixed roots also stop ordinary ancestor overflow clips.
This keeps paint, raster, capture, script geometry, and hit testing anchored at
the viewport without a second rendering path. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-233.md`.

The completed native-engine-browser-234 slice adds the first scroll-anchored
flow projection for `position: sticky`. Sticky roots remain in normal block,
flex, and grid allocation while a root-scroll snapshot applies one bounded
signed translation to the complete emitted subtree. The translation is clamped
by the root scrollport and nearest layout ancestor, and aggregate overflow
clips are rebuilt from the projected boxes so sticky-owned clips move with the
subtree while ancestor clips do not. The existing display-list, software
raster, capture, script-geometry, and hit-test owners consume the same output;
no second renderer or process boundary is introduced. Exact evidence is in
`internal-docs/docs/plan/tasks/native-engine-browser-234.md`.

The completed native-engine-browser-235 slice adds the first explicit stacking
order owner. Bounded integer/`auto` `z-index` values cascade into effective
layout levels for positioned elements and direct flex/grid items; the display
list stably orders those levels, opacity groups stay atomic at their outer
level, and hit testing applies the same level/depth/source-order precedence.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-235.md`.

The completed native-engine-browser-236 slice adds inherited
`pointer-events:auto|none` to the shared CSS and hit-test contract. Resolved
targetability is carried by layout boxes, so a visual overlay can remain
painted while pointer targeting passes through it; an explicit `auto`
descendant can still receive the target through an inherited `none` ancestor.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-236.md`.

The completed native-engine-browser-237 slice adds bounded nested scrolling to
the shared browser surface. Typed axis-specific `overflow` values derive
element scroll metrics and independently bounded offsets; script geometry,
overflow clips, display-list replay, rasterization, capture, and hit testing
all consume the same nested projection. Element scroll events target the
scroller without bubbling, root events target the window realm, and initial
page-script scroll commands survive local and content-process navigation
commit. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-237.md`.

The completed native-engine-browser-238 slice adds history ownership for that
same nested scroll state. Each entry now retains root and non-zero element
offsets; same-document and full-resource activation clamps them against the
target layout and discards stale scrollers. The content process receives the
restored pair before `popstate` and later script evaluation, so local and
HTTP(S) traversal expose the same scroll state. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-238.md`.

The completed native-engine-browser-239 slice connects the existing live frame
owners to capture. Async native capture reconciles the selected frame tree,
rasterizes each child with its own native engine, and clips nested child
surfaces into the parent iframe/frame layout box. Runtime, CLI, MCP, and backend
capture routes use the same discovery/composition owner, and the public
capability profile no longer claims nested scrolling or IndexedDB are absent.
Integer-pixel scaling, transforms, parent-overlay stacking, and full browser
frame paint ordering remain later promotion work. Exact evidence is recorded
in `internal-docs/docs/plan/tasks/native-engine-browser-239.md`.

The completed native-engine-browser-240 slice connects the same frame owners to
point input. The backend hit-tests parent owner geometry, recursively finds the
deepest visible child, translates the point through clipped source offsets, and
dispatches the action through that child engine's existing event, navigation,
popup, and script-effect pipeline. Capture and input therefore share one
projection alignment contract. Automatic keyboard focus routing and complete
compositor transforms remain later promotion work. Exact evidence is recorded
in `internal-docs/docs/plan/tasks/native-engine-browser-240.md`.

The completed native-engine-browser-241 slice gives the frame tree focused
keyboard ownership. Successful point clicks record the deepest child frame;
subsequent key actions route through that child engine and its existing
content-process, event, navigation, popup, and script-effect owners. Frame
generation rebuilds clear detached focus identities, and explicit frame
selection establishes the selected frame. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-241.md`.

The completed native-engine-browser-242 slice negotiates each embedded frame's
viewport from its parent's owner content box while preserving the inherited
device scale. Nested frame engines therefore share the dimensions used by
parent layout, capture, hit-testing, and local input; missing owner geometry
retains a bounded validated base viewport. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-242.md`.

The completed native-engine-browser-243 slice adds frame-local sequential
keyboard focus traversal. `Tab` and `Shift+Tab` use the attached semantic
control sequence with positive-`tabindex` ordering, preserve keydown
preventDefault and blur/focus event effects, and execute through the same
local and content-process action owners. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-243.md`.

The completed native-engine-browser-244 slice routes semantic targeted actions
through the selected frame subtree. A unique child locator can receive click,
type, clear, check, uncheck, or select through the same parked-frame action
and effect owners; duplicates across frame documents are rejected. Exact
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-244.md`.

The completed native-engine-browser-245 slice carries frame identity through
the semantic surface. Inspection snapshots cover the selected frame subtree,
child targets and intent candidates expose their owning `frameId`, aggregate
revisions bind resolution to that observed topology, and preflight plus
semantic actions dispatch through the exact winning frame. Popup intent clicks
use the same ownership, and wrong-frame revision references become structured
stale results during subtree search. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-245.md`.

The completed native-engine-browser-246 slice carries the shared pointer
action contract through the native owner. Double-click reuses two existing
click transactions; hover emits `mouseover`/`mouseenter`; and drag emits the
bounded `dragstart`/`dragenter`/`dragover`/`drop`/`dragend` sequence. Local and
HTTP(S) content-worker listeners receive the same event metadata, and child
frame actions resolve both drag endpoints within one owner frame. Exact
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-246.md`.

The completed native-engine-browser-247 slice carries bounded file selection
through the native owner. `NativeFile` copies a regular file into a bounded
engine-owned object with a leaf name, media type, modification time, and bytes;
the runtime preflights a unique file input and routes the action through the
same root/parked-frame and local/content-worker coordinators used by other
semantic actions. The JavaScript host exposes live `FileList` and `File`
objects, `input.value` uses the browser fake path, `FormData` sees the selected
file, and `input`/`change` listeners run before the revision is committed.
CLI and MCP path handling remains policy-gated before filesystem reads. Exact
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-247.md`.

The completed native-engine-browser-248 slice carries bounded binary request
bodies through the same native transport. `NativeRequestBody` preserves text
versus raw bytes for POST navigation and fetch; content-worker IPC uses a
validated base64 arm for bytes and rejects dual, malformed, GET, or oversized
representations. Selected files now reach HTTP(S) `fetch(FormData)` and native
multipart form navigation with exact bytes, filenames, media types, and
boundaries. `ArrayBuffer` and `ArrayBufferView` fetch bodies share the byte
path, and the reusable DOM wrapper refreshes `File`/`FileList` objects against
the current realm constructors. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-248.md`.

The completed native-engine-browser-249 slice extends the shared fetch/XHR/
`Request` method contract from GET/POST to HEAD, PUT, PATCH, DELETE, and
OPTIONS. Bodyless GET/HEAD requests fail closed when a body or content type is
present; non-simple cross-origin methods use the existing CORS preflight
owner; no-cors rejects non-simple cross-origin methods; and 301/302/303
redirects rewrite body-bearing methods to GET while 307/308 preserve the
method and body. The content-worker wire, reqwest transport, and JavaScript
surface use one typed method owner, with server-observed coverage for all five
new methods. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-249.md`.

The completed native-engine-browser-250 slice makes top-level JavaScript
`await` compatible with the content-process fetch owner. A pending QuickJS
evaluation promise now returns its fetch commands to the worker instead of
blocking the worker on an unresolved promise; the worker resolves those
requests, drains continuation jobs, and returns the settled value or a typed
script error. The same path retains the existing synchronous completion
behavior for already-settled promises and does not add a thread-unsafe
cross-backend handle. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-250.md`.

The completed native-engine-browser-251 slice adds a bounded host event-loop
turn for pending top-level JavaScript evaluation. The content process now
inspects the persistent realm's timer and animation-frame queue, waits for the
next due deadline when necessary, executes one timer turn, drains promise
jobs, and feeds timer-originated DOM mutations and fetch requests through the
same native mutation/network owners. Timer-only `await` no longer fails as an
unsupported host operation, and a timer callback can start a fetch before the
outer promise is published. The loop has bounded turn and effect limits and
retains the existing script timeout; workers, WebSocket/EventSource,
background-page scheduling, and full browser event-loop conformance remain
issue #40 promotion work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-251.md`.

The completed native-engine-browser-252 slice adds persistent WebSocket
transport to the process-backed page realm. Page `WebSocket` objects now emit
bounded open/send/close commands, while the content worker owns real `ws:` or
`wss:` handshakes, document-origin and session-cookie headers, subprotocol
validation, bounded text/binary frames, Ping/Pong handling, and typed error or
close events. The existing connect-src/default-src and mixed-content policy is
shared with the loader, and event callbacks run through the serialized
JavaScript/mutation owner; later ordinary evaluations drain already-queued
socket events as well. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-252.md`.

The completed native-engine-browser-253 slice introduced persistent
EventSource/SSE transport to the process-backed page realm. Slice 843 moves
page and dedicated Worker EventSource open, live response ownership,
request/response cookie policy, reconnect, and close into the parent broker.
The child receives bounded body
chunks by opaque stream ID and retains split LF/CRLF/CR parsing, multiline and
named messages, `id`/`retry` state, and serialized event delivery. Raw
`Cookie`/`Set-Cookie` headers and cookie profiles do not cross IPC. The
process-backed `native_content_process_drives_event_source_named_multiline_events`
regression verifies request-cookie selection, response-cookie persistence, a
follow-up request, and a cookie-free Web Storage profile. The worker regression
also verifies the parent-selected request cookie and parent-persisted HttpOnly
response cookie; other request classes still need parent-broker coverage and
now fail closed at the child transport boundary until that coverage lands.
The original transport foundation is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-253.md`; current cookie authority
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-843.md`.

The completed native-engine-browser-254 slice gives authorized page Fetches a
transport-backed response body. The shared loader now returns response
headers separately from the live body; the content worker owns bounded 8 KiB
chunks and a terminal handshake, and the serialized JavaScript owner feeds
those chunks into persistent `ReadableStream` groups while waiting evaluations
remain alive for pending reads. Bounded body convenience methods retain a
complete chunk history, and Blob/File/ReadableStream constructor identities
survive bootstrap turns. Demand-driven transport, reader/stream cancellation,
body disturbance, and complete Fetch Streams/Web IDL behavior remain open at
that checkpoint.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-254.md`.

The completed native-engine-browser-255 slice aligns semantic native actions
with the browser action contract's visibility step. Resolved element targets
are brought into the bounded root viewport when necessary, including selected
child-frame documents whose negotiated viewport is smaller than their content;
the scroll state is synchronized before the existing action/event owner runs
and does not create a second revision. Explicit point clicks remain stable and
outside points return typed action errors, while read-only preflight remains
non-scrolling. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-255.md`.

The completed native-engine-browser-256 slice adds bounded pull control to
transport-backed Fetch response bodies. The content worker reads and emits
one 8 KiB part per explicit reader/body demand, and `ReadableStream` reader or
stream cancellation now removes the native stream owner and drops the live
HTTP response body. Body disturbance, shared tee/backpressure semantics,
BYOB/piping, trailers, and complete Fetch Streams/Web IDL behavior remain open;
exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-256.md`.

The completed native-engine-browser-257 slice adds bounded response body
ownership. Native `Response.bodyUsed` reflects body disturbance, body methods
consume each response once, and `clone()` fails after locking or consumption;
clones made before consumption retain independent bounded body readers. The
existing filtered/null-body behavior remains intact. Shared tee ownership,
BYOB/piping, trailers, and complete Fetch Streams/Web IDL behavior remain open;
exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-257.md`.

The completed native-engine-browser-258 slice adds bounded clone-branch
backpressure. Each live response-body branch receives its own bounded queue,
the content worker pauses additional transport demand when an unread branch
reaches that bound, and a shared transport is canceled only after every live
branch releases it. This is still a bounded tee approximation; complete tee
algorithms, BYOB/piping, trailers, and Fetch Streams/Web IDL parity remain
open. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-258.md`.

The completed native-engine-browser-259 slice adds bounded Request body
ownership. Native Request objects expose `bodyUsed`, a source body is claimed
once by fetch, reuse and cloning after claim reject with a typed error, an
explicit fetch body override does not consume the source body, and clones
created before use retain independent ownership. Full Request body streams,
body convenience methods, and complete Fetch Streams/Web IDL parity remain
open. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-259.md`.

The completed native-engine-browser-260 slice adds the bounded Request body
surface. Non-null Requests expose static native `ReadableStream` bodies and
one-shot `text()`, `json()`, `blob()`, `arrayBuffer()`, and `bytes()` methods;
stream disturbance and locking feed the same body-used/clone checks, and
Fetch uses the captured payload snapshot. Caller-supplied streaming uploads,
`Request.formData()`, and complete Fetch Streams/Web IDL parity remain open.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-260.md`.

The completed native-engine-browser-261 slice adds bounded Request
`formData()` parsing for `application/x-www-form-urlencoded` and multipart
payloads. Multipart files retain bounded raw bytes, names, and content types;
unsupported media types and malformed boundaries reject explicitly. Streaming
upload sources and complete Fetch Streams/Web IDL parity remain open. Exact
evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-261.md`.

The completed native-engine-browser-262 slice adds bounded underlying-source
support to the native `ReadableStream` owner. `start`, demand-driven `pull`,
`cancel`, controller `enqueue`/`close`/`error`, bounded queues, and source
backpressure now work for page-created streams while the existing Fetch
transport streams retain their ownership path. BYOB readers, piping, transfer
strategies, and complete Streams/Web IDL parity remain open. Exact evidence
is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-262.md`.

The completed native-engine-browser-263 slice completes the bounded terminal
notification path for native `ReadableStream` readers. Stream close, source
error, and cancellation now settle all registered reader `closed` promises,
including a reader released before the stream becomes terminal; later readers
observe the already-settled state, and source errors reject both `closed` and
pending reads. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-263.md`.

The completed native-engine-browser-264 slice adds a bounded
`ReadableStream.prototype.tee()` owner. One upstream reader feeds two branch
controllers, branch queues are subject to the existing finite bound, terminal
close/error is propagated to both live branches, and upstream cancellation is
deferred until both branches cancel. This supports page-created and
Fetch-backed stream branching without claiming full Streams tee, BYOB, or Web
IDL parity. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-264.md`.

The completed native-engine-browser-265 slice connects page-created streams to
the existing Request/Fetch body path. Request construction accepts only
usable native streams, Request convenience readers drain bounded byte chunks,
unconsumed stream Requests clone through tee branches, and Fetch drains both
Request-owned and direct options-owned streams before issuing the existing
Rust request command. The body remains bounded and buffered at the transport
boundary; full upload streaming/progress, BYOB, piping, and complete Fetch
Streams/Web IDL parity remain open. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-265.md`.

The completed native-engine-browser-266 slice connects page-created streams to
the Response body path. `new Response(stream)` validates usable native input,
Response cloning tees the stream and retains a source branch, and text/json/
blob/arrayBuffer/bytes consumers drain the stream through the bounded byte
collector while preserving `bodyUsed` and lock semantics. Fetch-created
responses retain their existing transport owner; full Streams/Web IDL parity
remains open. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-266.md`.

The completed native-engine-browser-267 slice adds a bounded writable stream
owner and readable-to-writable pipelines. `WritableStream` serializes sink
`write()` calls behind one writer lock, exposes close/abort lifecycle state and
finite queue demand, and `ReadableStream.pipeTo()`/`pipeThrough()` transfer
values with normal close, source cancellation, sink abort, and optional
prevention flags. The owner remains distinct from the Fetch transport path;
full WritableStream/TransformStream/Web IDL parity remains open. Exact
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-267.md`.

The completed native-engine-browser-268 slice adds a connected bounded
`TransformStream` primitive. Its writable side invokes transformer
`start`/`transform`/`flush` hooks, its controller exposes output enqueue,
error, terminate, and desired-size state, and its readable side is consumed by
the existing pipeline owner. This makes ordinary `pipeThrough()` transforms
usable while full strategy/controller/Web IDL parity remains open. Exact
evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-268.md`.

The completed native-engine-browser-269 slice adds the byte-stream and BYOB
owner behind the existing Fetch and Request stream paths. Byte sources now
validate `ArrayBuffer`/view chunks, expose bounded `highWaterMark`/`size`
strategy accounting through `desiredSize`, serve caller-provided BYOB views,
and support controller `byobRequest.respond()` and
`respondWithNewView()` with partial-buffer preservation. Fetch transport chunks
and tee branches retain byte mode, while ordinary `ReadableStream` instances
still reject BYOB readers. Full Web IDL descriptors, transfer strategies,
upload progress, and complete Fetch Streams parity remain open. Exact evidence
is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-269.md`.

The completed native-engine-browser-270 slice isolates optional resource
failures from document navigation. External HTTP(S) stylesheets and scripts
now contribute an owning-element `error` event when their fetch, policy, MIME,
or bounded-size check fails; the document still commits and reaches its normal
ready/load phases, while successful resources retain `load`. Normal replacement
and child-frame `pagehide`/`pageshow` events expose `persisted: false`, which
accurately identifies the non-BFCache path. Static module dependency failure
policy, resource scheduling/timing, BFCache restoration, and complete
lifecycle/Web IDL parity remain open. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-270.md`.

The completed native-engine-browser-271 slice isolates static module dependency
failures. A successfully fetched external module root is now evaluated only
when every bounded static dependency is available; a missing, policy-blocked,
invalid, or over-limit dependency discards that graph and dispatches one
non-bubbling `error` event on the root script while the HTML document proceeds
through commit and ready/load. Static graph limits and inline-module
error-event identity remain bounded follow-up work. Exact evidence is recorded
in `internal-docs/docs/plan/tasks/native-engine-browser-271.md`.

The completed native-engine-browser-272 slice completes the external script
failure boundary through evaluation. External classic and module roots carry
their element identity into the evaluator; an ignorable script evaluation
failure now dispatches one non-bubbling root-element `error` event and removes
the provisional `load` event, while the document continues through its normal
commit and ready/load phases. Full window error reporting and inline-script
Web IDL identity remain issue #40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-272.md`.

The completed native-engine-browser-273 slice closes the corresponding inline
script-root identity gap. Inline classic and module roots now carry their
owning element index from DOM discovery into both local and content-process
evaluation; an ignorable failure dispatches one non-bubbling root-element
`error`, stops that root, and preserves document commit and ready/load
processing. Full window error reporting, parser-accurate timing, and complete
script/Web IDL semantics remain issue #40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-273.md`.

The completed native-engine-browser-274 slice adds page-window reporting for
ignorable script evaluation failures. The content owner serializes only
bounded diagnostic data; the page realm constructs an `ErrorEvent` carrying
message, filename, line/column, and the underlying `Error`, dispatches it to
the window, and adapts `window.onerror` to its five callback arguments. The
owning script-element `error`, failed-root suppression, and document
continuation contracts remain unchanged. Parser-accurate timing and complete
script/Web IDL semantics remain issue #40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-274.md`.

The completed native-engine-browser-275 slice adds host-tracked unhandled
Promise rejection delivery to the persistent page realm. The QuickJS runtime
keeps a bounded pending set, removes entries once a rejection is handled,
retains callback order, and caps each reason before serializing it into the
realm. The page constructs cancelable, non-bubbling `PromiseRejectionEvent`
objects and dispatches them to the window, exposing both the listener and
`onunhandledrejection` surfaces while keeping document execution alive. The
current bridge intentionally exposes bounded text reasons and
`promise === null`; `rejectionhandled`, structured reason/promise identity,
parser-accurate timing, and complete Promise/Web IDL semantics remain issue
#40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-275.md`.

The completed native-engine-browser-276 slice adds bounded settlement
notification for previously reported Promise rejections. The runtime keeps
reported promise keys after `unhandledrejection`, removes them when a handler
arrives, and emits a separate ordered `rejectionhandled` queue; handlers
attached before the first checkpoint remain suppressed. The event reuses the
native `PromiseRejectionEvent` shape with `cancelable: false`, while the
bounded text reason and `promise === null` bridge remain explicit. Reported
state eviction, structured identity, parser-accurate timing, complete event
loop scheduling, and complete Promise/Web IDL semantics remain issue #40 work.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-276.md`.

The completed native-engine-browser-277 slice fixes the bounded page-script
schedule so parser-blocking and async sources remain in discovery order,
while defer and module sources stay in a document-order tail. This prevents an
async source from being unconditionally delayed behind later parser-blocking
sources in the prefetched batch and is covered for the content-process path.
The resource loader still resolves sources sequentially before evaluation;
true network completion-order scheduling, parser-stream execution, task
timing, and complete script/lifecycle/Web IDL semantics remain issue #40 work.
Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-277.md`.

The completed native-engine-browser-278 slice adds bounded idle callbacks to
the shared QuickJS host scheduler. Idle work is retained in a persistent map,
can be canceled, honors an optional normalized timeout, and receives an
`IdleDeadline`-shaped object with `didTimeout` and a finite 50 ms budget
reported by `timeRemaining()`. Due idle callbacks run after due timers and
animation frames on both local and content-process turns. This does not yet
provide background-page scheduling, visibility throttling, fair task-source
arbitration, or complete animation/idle Web IDL semantics; those remain issue
#40 work. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-278.md`.

The completed native-engine-browser-279 slice adds the dynamic page-script
owner. A connected classic inline script inserted by page JavaScript executes
synchronously in the persistent realm; scripts created before attachment are
picked up when a later host mutation connects them, while a started element is
never replayed after movement or text changes. The document wire transfers a
validated bounded started-script ledger between the owner and content process.
Direct dynamic external/module sources are resolved by the existing
process-backed loader and their bounded load/error effects are dispatched by
the shared scheduler. Nested external/module discovery from a dynamically
executing script still requires asynchronous loader handoff, and dynamic
Fetch/WebSocket/EventSource effects fail explicitly at that boundary. Parser
streaming, network completion scheduling, and complete script/lifecycle/Web IDL
semantics remain issue #40 promotion gates. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-279.md`.

The completed native-engine-browser-280 slice completes that nested external/
module source handoff. The shared dynamic scheduler returns newly discovered
external/module sources to the content owner; the owner loads them through the
existing URL/security/module-graph policy and executes recursive batches under
a bounded loader-turn limit. A module that attaches an external classic child
is covered end to end, including the child mutation. Dynamic
Fetch/WebSocket/EventSource effects still require event-loop integration, and
parser streaming, network completion scheduling, and complete
script/lifecycle/Web IDL semantics remain Issue #40 promotion gates. Exact
evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-280.md`.

The completed native-engine-browser-281 slice completes that dynamic network
handoff. Dynamic Fetch/WebSocket/EventSource commands now leave the shared
page-script scheduler as typed pending effects; the content owner activates
them through the existing Fetch resolver and persistent transport maps after
the dynamic DOM mutation is committed. Stateful script evaluations use the
same resolver so a network effect created by a dynamic child cannot be missed,
while the resolver still avoids consuming queued background events merely
because a connection exists. Dynamic Fetch continuation, nested module/
external loading, page Fetch, timer Fetch, WebSocket, and EventSource witnesses
are green. Parser streaming, network completion scheduling, complete
stream/body Web IDL semantics, worker/service-worker ownership, and full
native/CDP parity remain Issue #40 promotion gates. Exact evidence is recorded
in `internal-docs/docs/plan/tasks/native-engine-browser-281.md`.

The completed native-engine-browser-283 slice adds the first executable
dedicated-worker owner. Page-created classic `Worker` objects emit typed
create/post/terminate/close commands; the shared native registry loads local
fixture or HTTP(S) worker source through the existing resource and
`worker-src` policy path, executes each worker in an isolated bounded QuickJS
    realm, and queues bounded JSON-framed tagged structured-clone message/error
    events for the owning page.
Initial page scripts, ordinary evaluations, and dynamically attached scripts
are covered in both the local owner and the out-of-process HTTP(S) content
worker. Delivery is serialized at explicit page turns, preserving deterministic
testing and process ownership while leaving task-source fairness, transferables,
module/shared/service workers, full worker-side network/Web IDL parity, and
complete Worker Web IDL semantics for later Issue #40 work. Bounded worker
timers, static importScripts dependencies, and worker Fetch are covered by the
following 284 through 288 slices. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-283.md`.

The completed native-engine-browser-286 slice adds a real worker-side Fetch
boundary. Classic dedicated workers emit owner-tagged `fetch()` commands with
bounded methods, string bodies, custom headers, credentials, CORS mode, and
redirect mode. The worker registry routes those requests through the shared
HTTP(S) loader and resolves bounded response metadata plus text/JSON consumers
back into the isolated worker promise realm. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-286.md`.

The completed native-engine-browser-287 slice preserves raw bytes through the
worker Fetch boundary. Bounded string, `ArrayBuffer`, typed-array, Blob, and
File request bodies cross to the shared loader without lossy conversion;
responses expose byte-preserving `bytes()`, `arrayBuffer()`, and `blob()` reads
with one-shot body ownership and independent clones. Transport-demand worker
streams, full Request/Response Web IDL identity, XHR, module/shared service
workers, and complete native/CDP parity remain Issue #40 promotion gates.
Exact evidence is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-287.md`.

The completed native-engine-browser-288 slice exposes the worker Fetch response
body as a bounded byte-preserving `ReadableStream` over the host-buffered
snapshot. Default/BYOB readers, cancellation, async iteration, disturbance,
and clone independence are covered; transport-demand streaming and the wider
worker/native parity gates remain Issue #40 promotion work. Exact evidence is
recorded in `internal-docs/docs/plan/tasks/native-engine-browser-288.md`.

The completed native-engine-browser-196 slice closes the bounded attribute-node
Web IDL surface. `document.createAttribute()` creates persistent `Attr`
objects, element attribute-node methods preserve ownership and replacement
identity, and `element.attributes` exposes a live indexed/iterable
`NamedNodeMap`. The shared host surface is installed for local elements,
content-worker projections, and same-origin frame elements; at that checkpoint
unsupported namespace-qualified attributes failed explicitly. Exact evidence
is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-196.md`. Namespace-aware
storage is now covered by slice 201; complete Web IDL descriptor parity, XML
documents, and browser-wide conformance remain issue #40 work.

The completed native-engine-browser-195 slice advances the document tree
builder's recovery contract. Rust and detached JavaScript parsing now recover
unterminated comments, bogus declarations, and EOF-terminated tags without
publishing partial elements; first duplicate HTML attributes win; duplicate or
late doctypes are ignored; and common paragraph/list/option/ruby/table implied
end tags close in the native owner. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-195.md`. Full WHATWG insertion modes,
foreign content, table foster parenting, and Web IDL/conformance promotion
remain issue #40 work.

The completed native-engine-browser-193 slice closes script-created comment
construction across local, HTTP(S) content-worker, same-origin frame, and
nested-frame realms. `document.createComment()` returns a bounded Comment node
with CharacterData accessors, insertion/removal, mutation, clone, serialization,
and persistent identity; detached `innerHTML` now materializes comments rather
than dropping them. Comment data remains outside visible text, layout, and
paint. Exact evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-193.md`; document-type construction, full
malformed-comment recovery, and Web IDL/conformance promotion remain issue #40
work.

The completed native-engine-browser-192 slice preserves parsed HTML comments
and basic document-type metadata as real native nodes across local, HTTP(S)
content-worker, same-origin frame, and nested-frame projections. Comments use
the supported CharacterData mutation path but are excluded from visible text,
layout, and paint; doctypes expose `document.doctype`, node metadata, and
parentage. The typed document wire, persistent script snapshot, serializer,
and frame projection now carry these node kinds, while exact local evidence is
recorded in `internal-docs/docs/plan/tasks/native-engine-browser-192.md`. Complete malformed
HTML recovery, raw-text/foreign-content parsing, script-created comment/doctype
construction, and Web IDL conformance remain issue #40 promotion work.

The completed native-engine-browser-191 slice preserves script-created element
and text-node identity across separate evaluations in local, HTTP(S)
content-worker, and same-origin frame realms. The typed document wire and
persistent script snapshot now carry generation-scoped temporary-node
identities, while each JavaScript realm keeps the original wrappers and
rebinds them to the projected native arena nodes. Queries and later mutations
therefore retain `===` identity and native ownership after a host refresh, and
a failed typed transaction does not publish an updated mapping. Exact evidence
is recorded in `internal-docs/docs/plan/tasks/native-engine-browser-191.md`; ordinary
detached-node persistence, complete HTML tree-builder, and Web IDL conformance
remain issue #40 promotion work.

The completed native-engine-browser-190 slice adds generic DOM node identity
and normalization primitives across local, HTTP(S) content-worker, and
same-origin frame realms. `cloneNode()` creates bounded detached copies with
attributes and optional descendants; `isSameNode()` and `isEqualNode()` use
the host's stable object/tree projection; `compareDocumentPosition()` reports
same-tree order, containment, and disconnectedness; and `normalize()` removes
empty text nodes and merges adjacent text through the existing typed mutation
transaction. The Rust transaction recognizes current-batch script-created
nodes when detaching a child of a detached constructed tree, while ordinary
stale references retain the attached-node guard. Exact evidence is recorded
in `internal-docs/docs/plan/tasks/native-engine-browser-190.md`; complete HTML tree-builder
and Web IDL conformance remain issue #40 promotion work.

The completed native-engine-browser-189 slice adds structural DOM primitives
across local, HTTP(S) content-worker, and same-origin frame realms. The shared
tree projection now returns the owning document or detached tree from
`getRootNode()`, while attached elements serialize through live `outerHTML` and
replace themselves with bounded parsed element/text subtrees. The replacement
path reuses existing parent ownership, collection traversal, mutation command,
and host-refresh machinery; the temporary-node allocator is persistent across
bootstrap refreshes so reused wrappers cannot collide. Exact evidence is
recorded in `internal-docs/docs/plan/tasks/native-engine-browser-189.md`; complete HTML
tree-builder and Web IDL conformance remain issue #40 promotion work.

The completed native-engine-browser-188 slice makes document titles live across
local, HTTP(S) content-worker, and same-origin frame realms. The document
projection resolves `document.title` from the current title node, sends title
writes through the existing bounded text-mutation path, materializes a missing
head/title pair when possible, and sends a typed `setDocumentTitle` command to
the Rust owner when no HTML root can host the node. The Rust path validates the
title bound and creates the durable title node without adding a second DOM
model. Exact local evidence is recorded in
`internal-docs/docs/plan/tasks/native-engine-browser-188.md`; full Web IDL descriptors,
complete HTML tree-builder semantics, and the remaining issue #40 promotion
gates remain open.

The completed native-engine-browser-187 slice exposes live document-facing DOM
surfaces across local, HTTP(S) content-worker, and same-origin frame realms.
Documents provide head, forms, links, scripts, images, scrollingElement,
live tag/class collections, and getElementsByName through the shared tree
walker. Full Web IDL descriptors, comprehensive parser semantics, and the
remaining issue #40 promotion gates remain open.

The completed native-engine-browser-186 slice exposes the shared character-data
surface across local, HTTP(S) content-worker, and same-origin frame realms.
Text nodes now receive the `Text` → `CharacterData` → `Node` prototype chain,
keep `nodeValue`, `data`, and `textContent` synchronized, and implement the
bounded CharacterData mutation methods through the existing native command and
observer path. Full Web IDL descriptors, comprehensive parser semantics, and
the remaining issue #40 promotion gates remain open.

The completed native-engine-browser-185 slice hardens the shared bounded
fragment parser with quote-aware tag-end scanning, declaration/comment
skipping, and raw-text/RCDATA handling for `script`, `style`, `textarea`, and
`title`. Local, HTTP(S) content-worker, and same-origin frame construction
now keeps quoted `>` values and script/style source intact while decoding
RCDATA entities; full HTML tree-builder, foreign-content, and issue #40
promotion gates remain open.

The completed native-engine-browser-184 slice extends live DOM mutation to
element `textContent` and `innerText`. Local, HTTP(S) content-worker, and
same-origin frame setters now materialize one same-turn text child, maintain
live child/parent projections, and expose that child in `MutationObserver`
added-node payloads; suppressed preview commands leave Rust with one
authoritative `setTextContent` transaction. Full Web IDL and HTML semantics,
observer coalescing, and the remaining issue #40 promotion gates remain open.

The completed native-engine-browser-183 slice extends live DOM mutation to
element `innerHTML`. The bounded parser builds same-turn nested host children,
so selectors, text, serialization, and `MutationObserver` added-node payloads
observe the mutation immediately; a suppressed preview command scope keeps
the Rust owner on one authoritative `setInnerHtml` transaction. Local,
HTTP(S) content-worker, and same-origin frame paths are covered, while full
HTML parsing and the remaining issue #40 promotion gates remain open.

The completed native-engine-browser-182 slice extends reflected DOM properties
to common form and HTML controls. Boolean properties (`disabled`, `hidden`,
`multiple`, `required`, `readOnly`, and related flags) and common string
properties now use attribute-backed accessors with native command persistence;
`type` has bounded default/normalization behavior. Local, HTTP(S)
content-worker, and same-origin frame tests cover the same contract, while
complete Web IDL reflection and the remaining issue #40 promotion gates are
still open.

The completed native-engine-browser-181 slice installs reflected `id` and
`className` accessors on local and projected frame elements. Assignment and
attribute methods now share one attribute-backed view, and document queries
traverse the live attached tree so same-turn appended nodes are discoverable.
The implementation is shared by local and HTTP(S) content-worker realms and
covered by same-origin frame evidence; complete Web IDL reflection and the
remaining issue #40 promotion gates are still open.

This slice is not browser parity. It cannot be promoted or advertised as safe
for arbitrary remote content until CSS/layout/paint, security policy, process
isolation, cancellation, conformance, and platform evidence exist.

Future phases may split the DOM parser into tokenizer/tree-builder modules and
add general CSS, nested/scrolling/stacking layout, paint, full event-loop, script,
complete storage semantics, and additional process boundaries. Those changes require updates to this
document, the epic, and their dependency-ordered task files before
implementation.
