# glass-browser

`glass-browser` is Glass's native-first browser automation crate. It contains
the reusable Rust library, the browser-only `glass-browser` executable, and the
`glass-native-content-worker` helper used by feature-enabled native builds.

The crate does not bundle a browser service or choose an autonomous plan.
Callers select operations; Glass validates policy, current evidence, unique
targets, revisions, and bounded postconditions before dispatch. Unsupported
operations fail closed rather than falling back to another browser transport.

Package API documentation is on [docs.rs](https://docs.rs/glass-browser). The
canonical user guides live in the
[Glass repository](https://github.com/wanazhar/glass/), especially the
[CLI reference](https://github.com/wanazhar/glass/blob/main/docs/cli.md),
[Rust SDK guide](https://github.com/wanazhar/glass/blob/main/docs/rust-sdk.md),
and [security policy](https://github.com/wanazhar/glass/blob/main/SECURITY.md).

## Runtime selection

| Runtime | Selection | Ownership and scope |
|---|---|---|
| Native | Default when the `native-engine` feature is enabled | Glass-owned local engine. It never probes for Chrome, accepts no CDP endpoint, and does not silently fall back to Chromium. |
| Chromium/CDP | `--browser-runtime chromium`, or `CdpBrowserSession` in Rust | Explicit migration and attach path. Owned sessions launch and close Chromium; attached sessions never own the external browser. |
| Firefox | `--browser-runtime firefox --browser-endpoint URL` | Experimental WebDriver BiDi adapter for the portable semantic command slice. The endpoint and browser process are externally managed. |
| Safari | `--browser-runtime safari --browser-endpoint URL` | Experimental W3C WebDriver adapter through `safaridriver`, limited to the same portable slice. |

`BrowserSession` is the canonical Rust session alias for
`BrowserRuntimeSession`. With the default `native-engine` feature,
`BrowserSession::start` and `BrowserSession::start_default` construct the
native runtime directly. Chromium is not an implicit fallback; use
`CdpBrowserSession` and `SessionOptions` when a Chromium/CDP lifecycle is
intentional.

Firefox and Safari currently support navigation, click, type with an explicit
target, text, compact observe, targets, and evaluate. They do not implement
the full Glass lifecycle, profile, screenshot, storage, download, dialog, or
workflow surface. MCP remains on native or Chromium.

## Rust library example

```rust,no_run
# async fn run() -> glass_browser::BrowserResult<()> {
#[cfg(feature = "native-engine")]
{
use glass_browser::BrowserSession;
use glass_browser::browser::NativeEngineConfig;

let session = BrowserSession::start(NativeEngineConfig::default()).await?;
let page = session.navigate("https://example.com").await?;
println!("{}", page.url);
session.close().await?;
}
# Ok(())
# }
```

Structured observation is bounded. Normal observation does not capture a
screenshot, deep DOM, or form values; request those evidence paths explicitly.
A locator must resolve exactly one current target. An expected revision is
checked before mutation, and an indeterminate result must be reconciled rather
than blindly retried.

Important public areas include:

- `browser` — runtime sessions, Chromium migration, policy, profiles, native
  engine types, actions, observations, workflows, and knowledge;
- `browser_backend` — transport-neutral semantic backend contract;
- `capabilities` and `protocol` — versioned discovery and request/response
  envelopes;
- `mcp` — stdio server, prompts, resources, and tools;
- `daemon` — local socket lifecycle and mutation leases;
- `extraction`, `web_ir`, `task_protocol`, and `task_compiler` — evidence,
  stable Web IR, strict tasks, and deterministic plans;
- `workspace`, `browser_workspace`, `surfaces`, and `results` — ownership,
  canonical UI state, surface evidence, and response projections;
- `tui`, `presentation`, and `terminal_graphics` — terminal state and bounded
  visual presentation.

The crate rustdoc module map is the authoritative public API inventory.

## Command-line executable

Use the package executable for browser-only commands:

```console
glass-browser --help
glass-browser doctor
glass-browser navigate https://example.com
glass-browser observe --level interactive
```

In a default feature-enabled build the runtime is native. Bare one-shot native
calls are stateless. For a multi-call native session, start a named owner and
pass the same name to subsequent calls:

```console
glass-browser --browser-runtime native session start review
glass-browser --browser-runtime native --session review navigate https://example.com
glass-browser --browser-runtime native --session review observe
glass-browser --browser-runtime native --session review click 'role=button;name=Save'
glass-browser --browser-runtime native session stop review
```

`glass-browser` hides the development `project` and `agent` routes. The
complete development product is the separate `glass-dev` package and its
`glass` executable.

## MCP server

`glass-browser --mcp` starts the MCP server over stdio. stdout is reserved for
protocol frames. In the current source checkout the browser-only full catalog
contains 104 tools; the negotiated inventory is recorded in
`crates/glass-browser/tests/fixtures/client-conformance-v1.json` and the
public catalog is in `docs/mcp-tools.md`.

`--tool-profile agent` exposes a smaller model-oriented `browser_*` catalog.
Its size depends on the selected runtime in the current source checkout:

- 28 tools on native; and
- 31 tools on Chromium.

Every agent-profile tool maps to a full-catalog operation, so policy,
revision, and evidence rules are shared. Native omits `browser_console` and
`browser_network` because live console/network capture is not implemented by
that runtime. Native also omits `browser_handle_dialog`: native terminal dialogs
are answered through elicitation during the original operation, and a later
manual decision cannot change an already returned confirm or prompt.

## Cargo features

| Feature | Default | Effect |
|---|---:|---|
| `native-engine` | yes | Builds the Glass-owned native browser backend and its optional parsing, rendering, JavaScript, font, compression, and image dependencies. Also builds `glass-native-content-worker`. |
| `visual-compare` | no | Enables PNG comparison helpers for explicit screenshot checks. |
| `fuzzing` | no | Enables test-only fuzz hooks; not for normal applications. |

Without default features, the CLI runtime default is Chromium and the native
runtime types are feature-gated out. docs.rs builds all features.

## Safety and privacy

Browser control is powerful. Native and Chromium sessions can read page data,
execute script, navigate, capture visual evidence, and expose cookies or stored
state. Treat DOM, screenshots, PDFs, cookies, storage, evaluated values,
profiles, downloads, and diagnostics as sensitive.

The policy system supports `development`, `ci`, `polite`, `hardened`, and
`untrusted-mcp` presets plus explicit capability allow and confirmation flags.
Resolver pinning and network interception for hardened/untrusted-mcp operation
are full-Chromium behaviors. The native runtime has its own bounded network
implementation; do not treat it as equivalent network isolation. Raw CDP is an
unrestricted Chromium escape hatch and cannot use a one-use confirmation token.

## Development

Useful package-scoped checks from the repository root are:

```console
cargo check -p glass-browser --lib --locked
cargo test -p glass-browser --lib --locked
cargo clippy -p glass-browser --all-targets --all-features --locked -- -D warnings
```

The opt-in local Chromium smoke test requires a supported browser:

```console
GLASS_E2E=1 cargo test -p glass-browser --test browser_smoke -- --nocapture
```

See the repository [contributing guide](https://github.com/wanazhar/glass/blob/main/CONTRIBUTING.md)
for the full certification workflow.
