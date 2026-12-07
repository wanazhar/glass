# Glass Browser Host RFC

## Status and scope

This RFC defines the host boundary for Pillar III backend survivability. A
Browser Host owns transport startup, command serialization, lifecycle, and
bounded endpoint discovery. The host exposes only the transport-neutral
`BrowserBackend` contract from `crates/glass-browser/src/browser_backend.rs`; CDP and WebDriver BiDi
wire types remain below their adapters.

The deterministic `semantic-proof` backend is a conformance backend. It is
useful for protocol tests, but it is not browser parity and MUST NOT be
reported as a real browser.

## Registration and selection

A host registers typed `BackendStartup` candidates and calls
`BackendFactory::start` with a validated `BackendSelectionRequest`. Selection
is deterministic:

1. an explicit backend preference is strict and never silently falls back;
2. automatic selection orders certification and capability coverage;
3. backend id is the stable final tie-breaker.

The returned `StartedBackend` carries both the selected machine-readable
profile and the owned adapter. Every dispatch is capability-gated by
`BrowserBackendDispatcher`; an omitted or disabled capability returns the
stable `CapabilityUnavailable` error.

## BiDi startup and command envelope

`BidiBrowserBackend::connect_with_config` accepts a `ws://` or `wss://` endpoint.
For an `http://` or `https://` endpoint it performs bounded discovery and
requires a `webSocketUrl` (case-compatible `websocketUrl` is accepted). The
WebSocket command envelope is `{id, method, params}` and responses are matched
by id. Events, ping/pong frames, payload size, message count, and command time
are bounded; malformed or mismatched responses fail closed as typed connection
errors.

The certified BiDi slice is intentionally small:

- `session.new` and `session.end` lifecycle;
- `browsingContext.getTree` contexts;
- `browsingContext.navigate` navigation;
- `script.evaluate` for bounded script and evidence extraction;
- bounded DOM click/type action translation;
- revision-based effects and verification through evidence.

Capture, storage, prompts, downloads, key presses, and scrolling remain
unavailable until a capability declaration and deterministic conformance test
exist. A disabled script capability also disables evidence and action.

## Survivability and authority

One serialized command stream is retained per backend. The adapter retains only
current URL, active context, and a monotonic revision; it does not persist
page payloads by default. Transport reconnection is not inferred: after a
closed stream, lifecycle and command calls fail closed rather than replaying a
mutation. The current Web IR, revision, policy, and capability evidence remain
executable authority; backend profiles are declarations, not permission to
bypass those checks.

## Current browser runtime mapping

The Glass-owned native runtime is the primary browser path in feature-enabled
products. `CdpBrowserSession` remains the explicit Chromium/CDP migration path.
The public `BrowserRuntimeSession` also exposes the smaller portable endpoint
path:

| Runtime | Transport | Status | Startup |
|---|---|---|---|
| Native | Glass-owned in-process Rust engine | Primary local runtime for feature-enabled builds; active Core Web Profile certification | `NativeEngineConfig` or the default local CLI/TUI/MCP path; no endpoint |
| Chromium | Chrome DevTools Protocol | Explicit full-session migration path | Glass launches or explicitly attaches |
| Firefox | WebDriver BiDi WebSocket | Experimental portable semantics | User starts Firefox with `--remote-debugging-port` and supplies `--browser-endpoint` |
| Safari | W3C WebDriver HTTP through `safaridriver` | Experimental portable semantics | User starts `safaridriver` and supplies its base URL |

The external portable command set is navigation, one active context,
script-derived evidence, script evaluation, CSS click/type actions, and
revision effects. The native command set includes bounded HTTP(S)/local
navigation, persistent page scripts, semantic and point actions, scrolling,
target/frame topology, storage/download paths, compact evidence, and PNG
capture as each native contract declares them. Unsupported operations fail
closed and never switch to Chromium/CDP implicitly.

Firefox is configured as a browser-specific BiDi profile so selection can
require `browserFamily=firefox`; Safari is intentionally represented by the
classic WebDriver adapter because SafariDriver is not currently a certified
direct BiDi endpoint in this codebase.

Protocol references:

- [W3C WebDriver BiDi](https://www.w3.org/TR/webdriver-bidi/)
- [MDN: create a WebDriver BiDi connection](https://developer.mozilla.org/en-US/docs/Web/WebDriver/How_to/Create_BiDi_connection)
- [WebKit: WebDriver is coming to Safari](https://webkit.org/blog/9395/webdriver-is-coming-to-safari-in-ios-13/)

## Native browser feasibility

The native engine is the default local backend for feature-enabled products.
The public Rust `BrowserSession` starts it directly and does not fall back to
CDP. The runtime owns its browser context and supports local documents,
registered fixtures, configured local files, and validated external HTTP(S)
navigation.

The current native command surface includes lifecycle, navigation, persistent
page scripts, semantic and point actions, scrolling, target/frame topology,
storage, downloads, bounded evidence, revisions, and PNG capture where the
backend profile declares those capabilities. Presentation implements a bounded
subset of CSS layout, text, box, border, overflow, display, visibility, and
flex behavior. That subset is useful for deterministic evidence and local
automation, but it is not full browser conformance and is not a security
boundary for hostile remote content.

This RFC does not duplicate the native property inventory. The authoritative
current reference is [Native browser engine](architecture/native-engine.md);
the versioned completion target is
[`GCWP-0.1`](plan/native-engine-browser-profile.md). Unsupported operations
must remain typed denials. They must not trigger a silent transport or backend
fallback.
