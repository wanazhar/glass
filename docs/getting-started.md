# Getting started

This guide takes you from installation to one verified Glass workflow. Choose
the path that matches your goal. All paths use local processes and local state;
Glass does not provide a hosted browser, code service, or autonomous planner.

**Status: Current 0.3.14 source behavior.** This guide follows the checked-in
source checkout; checkout-only TUI behavior is labeled as current source, not
as an immutable published-release guarantee.


## Before you begin

You need stable Rust 1.88 or newer for a source installation. Browser-backed
paths also need Chrome or Chromium. Project inspection, Task Protocol, Web IR,
policy, capability, and most development-runtime operations are browser-free.

Check the current support and release boundary before deployment:

- [Installation and platform requirements](installation.md)
- [Feature parity](feature-parity.md)
- [Platform certification](ci-platform-certification.md)

## Select the product

| Package | Installs | Use it for |
|---|---|---|
| `glass-dev` | `glass`, `glass-browser` | Complete CLI/TUI/MCP product, project runtime, agents, remote cockpit, and browser control |
| `glass-browser` | `glass-browser` and Rust crate `glass_browser` | Standalone browser control plane and embeddable Rust API |
| `glass-core` | `glass-core`, `gc` | Standalone coding harness and default resident-agent engine |

Install the complete environment:

```console
cargo install glass-dev --locked
glass doctor
```

Install only the browser package:

```console
cargo install glass-browser --locked
glass-browser doctor
```

After installation, preview the resolved owner and root before updating:

```console
glass update --dry-run
glass update
# Use this form when only the core command is installed:
glass-browser update
```

The command updates the existing Cargo package; it does not switch products.
Read the [complete update contract](installation.md#update-a-cargo-installation)
for custom registries, pinned versions, unmanaged builds, and recovery.

`doctor` does not start Chrome. It reports executable and browser discovery,
platform status, policy, profiles, daemon health, stores, and remediation. A
`degraded` result identifies each missing dependency instead of partially
starting a session.

## Connect a resident agent

Resident agents run on the Glass Core engine. The direct commands are useful
before opening the TUI:

```console
glass agent doctor
glass agent status
```

`doctor` and `status` report the selected engine, its runtime protocol version,
provider readiness, session storage, and ordered repair steps without printing
secrets. `GLASS_CORE_BINARY` selects a specific engine executable. Install the
current monorepo checkout with `products/glass-core/scripts/install.sh`; the
[standalone product guide](glass-core-product.md) covers its independent
workspace and install options. Nothing is downloaded merely by starting Glass.
The focused `glass-browser` package has no agent or development routes.

The two packages intentionally compete for the `glass-browser` command in one
Cargo root. Use the [package transition](installation.md#install-from-source)
and [complete uninstall](installation.md#fully-uninstall-glass) procedures when
switching products.

## Path A: inspect and run a project

Use this path when you want Glass as a local development workspace without a
browser.

1. Enter the project and inspect detection:

   ```console
   cd /path/to/project
   glass project inspect --root .
   ```

   The result identifies the canonical root, detected ecosystem, configured
   commands, and optional browser URL. Glass reads `glass.toml` or
   `.glass.toml` when present. It does not execute a detected command during
   inspection.

2. Inspect the bounded project tree and, when using the resident TUI, start
   the language server before requesting diagnostics:

   ```console
   glass project files --root .
   ```

   In the TUI command palette, enter:

   ```text
   lsp start rust-analyzer rust-analyzer
   lsp diagnostics rust-analyzer src/main.rs
   ```

   The one-shot convenience command starts its dedicated Rust client as
   needed:

   ```console
   glass project diagnostics src/main.rs --root .
   ```

   The tree reports its entry limit, truncation, ignored generated/vendor
   directories, and skipped symlinks. Missing language-server executables and
   protocol failures are explicit errors; Glass does not fabricate diagnostics.

3. Run a finite command in a real PTY:

   ```console
   glass project run check --command "cargo check" --wait --root .
   ```

   `--wait` keeps the one-shot CLI alive until the child exits. For a
   long-running server, use the TUI or MCP project session so one resident
   owner can accept input, resize, restart, stop, and retain bounded output.

4. Review attributed state:

   ```console
   glass project diff --root .
   glass project timeline --root .
   glass project replay --root .
   ```

Project reads, writes, renames, and deletes remain inside the canonical root.
Saves are atomic. An external file change or conflicting actor claim produces
a conflict instead of overwriting another version.

## Path B: use the terminal workspace

Start the resident workspace from a project:

```console
cd /path/to/project
glass
```

The first-run path is:

```text
glass → Agent → engine readiness → composer
```

On `Agent`, type a prompt immediately; the composer is ready at launch. If the
engine is not ready, Glass reports the exact repair step: install
`glass-core`, set `GLASS_CORE_BINARY`, or connect a provider for the engine.
Press `/` and choose Readiness doctor or Glass session status to inspect it.

Talk from any surface with `Ctrl-L`. Glass Core owns agent execution, coding
tools, and permission decisions. Glass executes Core-authorized browser, Git,
and workspace integration calls after checking live workspace/resource
identity and revisions; it does not add another approval prompt. Direct human
actions retain their explicit UI behavior. A normal message does not attach the
focused file or selection; ask Glass to inspect a file when you want to share
it. When ready, `Enter` sends the draft and leaves the dock open for the next prompt;
`Esc` closes it. `Ctrl-D` toggles steer mode; default follow-up mode queues the
next message. Sent prompts stay as `YOU`, and `GLASS AGENT` streams the reply
and tool activity. A local or pre-dispatch failure restores the draft for
editing and retry; background work retains newly typed text. When Core returns
an error for an accepted prompt, Glass marks the attempt failed, returns the
agent to idle, and lists it in Attention Inbox with a bounded error summary.
Inspect the conversation and choose Retry failed or uncertain message from `/`
to confirm before resending a
prompt whose original outcome may be uncertain; Glass does not replay failed
prompts automatically.

`Alt-1`–`Alt-5` select Agent, Code, Browser, Terminal, and Git. `Ctrl-Tab` and
`Ctrl-Shift-Tab` cycle those primary surfaces; `/` in Agent opens the combined
GC and Glass action catalogue. Tasks, Debug, and services/settings stay
available from the Glass action group instead of taking primary tab space. Auto
chooses phone below 72 columns or 22 rows, compact below 118 columns or 32 rows,
and desktop otherwise; override with `--tui-layout mobile|compact|desktop`.
`Ctrl-L` opens the composer on other surfaces; `?` opens help.

Use `/` on Agent for workspace destinations. Open the general command palette
with `Ctrl-K` for advanced Glass actions such as:

```text
process start dev                  # detected dev suite
task list                          # inspect task state
cockpit start                      # private loopback cockpit
browser start                      # native-first browser workspace
browser targets                    # search and select a page target
```

On Code, select a file and press `Enter` (or `i`) to enter the full-screen
editor. The preview wraps long lines on narrow terminals while
preserving syntax highlighting. In the editor, `Alt-W` toggles soft wrap
(off by default); on, lines wrap at whitespace where possible with continuation
gutters and synchronized cursor/selection/highlighting. Off horizontally
scrolls source columns. `Ctrl-S` saves, `Ctrl-Z`/`Ctrl-Y` undo/redo. The
composer never attaches the focused file or selection implicitly. The editor
starts in INSERT. `Esc`
returns to NORMAL. `Esc` from NORMAL on a clean buffer leaves the editor.
Unsaved buffers still ask: `S` save, `D` discard, `Q` discard-and-quit, or
`Esc`/`N` stay. `Ctrl-C` opens Glass quit confirmation from editor input; if
the unsaved-exit prompt is already open, its save/discard/stay choices take
priority.

From Code, `Ctrl-L` opens the composer with the focused file or selected range.
Use `Ctrl-Shift-A` on an open buffer to attach another file or its selected
range; up to eight additional buffers can be attached, with a 64 KiB total
context bound. The composer chips show attached paths. `Ctrl-Shift-X` removes
the focused attached file, or toggles context for the current file when it is
not attached. Attachments are explicit and do not follow you into the ordinary
Agent composer.

The Code `REVIEW` panel exposes anchored comments, proposals, and checkpoints.
Use the general command palette (`Ctrl-K`) for `editor comment-selection
TEXT`, `editor comment PATH START END TEXT`, `editor comment-resolve ID`,
`editor propose PATH SUMMARY TEXT`, `editor proposals`, `editor accept ID`,
`editor reject ID`, `editor checkpoint NAME`, `editor restore CHECKPOINT_ID`,
and `editor replace-selection TEXT`.
Proposals are exact-base and become stale on conflicting edits; resident
buffers change only until `editor save PATH` in the palette or `Ctrl-S`.
`lsp format SERVER PATH` in the command palette converts the returned
UTF-16-positioned edits into an exact-base Code proposal. Inspect the diff and
choose `editor accept ID` or `editor reject ID`; formatting never writes the
file by itself.

The resident process owns editor buffers, PTYs, language services, browser,
agent, and event state. Browser recovery leaves project, process, editor, and
agent state alive.

Continuous browser pixels are off by default. In the development TUI use
`Ctrl-K` then `browser view` to toggle the selected presentation backend; use
`--tui-live ...` before launch to choose it. The standalone browser TUI uses
`live on`/`live off`.

## Path C: observe and act in a browser

The default native runtime is local and does not expose CDP. Use `--incognito`
when storage should remain in memory, or `--profile NAME` for persistent native
storage. Chromium/CDP is an explicit migration runtime; keep its debugging
endpoint on loopback when you select it.

For disposable native state:

```console
glass --incognito navigate https://example.com
```

For persistent native storage:

```console
glass --profile work navigate https://example.com
```

One-shot CLI commands are stateless. Use a named session when observation and
action must share page state across commands:

```console
glass session start review
glass --session review navigate https://example.com
glass --session review observe --level interactive
glass --session review click r7:b42 --expected-revision 7
glass session stop review
```

The observation result includes a browser revision and bounded references such
as `r7:b42`; use the values returned by your own observation rather than
copying this example literally. The action path is resolve exactly one target,
check revision and policy, dispatch, observe again, and report verification.
Glass refuses ambiguous and stale targets. If transport fails after dispatch,
the result can be `indeterminate`; re-observe or use returned recovery data
instead of retrying blindly.

Normal observation does not request screenshots, full DOM, form values,
cookies, PDFs, network diagnostics, or evaluated JavaScript. Invoke those
operations explicitly and treat their output as sensitive.

Continue with [Semantic observations](semantic-observation.md), [Actions and
revisions](actions.md), and [Policy](policy.md).

## Path D: use Glass from an iPhone or remote shell

Connect to the machine that owns the project and credentials, then start the
mobile layout:

```console
ssh you@workstation
cd /path/to/project
glass --tui-layout mobile
```

Glass separates terminal geometry, network transport, graphics capability,
shell, and multiplexer. A phone-sized terminal does not by itself lower local
render policy, and an SSH environment variable does not prove graphics
support.

The semantic-first phone UI works without pixels. Use Herdr or tmux to retain
the PTY across detach. In the development TUI, use `browser view` from `Ctrl-K` for the
selected live backend. For the private iPhone browser, choose `browser remote-open`
from the general command palette; Glass prints a tokenized loopback URL and a hint equivalent to:

```console
ssh -N -L PORT:127.0.0.1:PORT USER@HOST
```

Run that forward from the iPhone-side network, then open the printed local URL
in Safari. Use `browser remote-status` from `Ctrl-K` while sharing and
`browser remote-revoke` when finished. Never expose Chrome CDP publicly.

Follow [Mobile and remote development](mobile-remote.md) for forwarding,
Herdr, Mosh, Remote View, browser recovery, terminal compatibility, and
troubleshooting.

## Path E: connect an MCP client

Generate configuration with an absolute executable path:

```console
glass mcp-config --client generic
glass mcp-config --client claude-code
glass mcp-config --client codex
```

The client must:

1. start `glass --mcp` with stdout reserved for protocol frames;
2. send `initialize` and accept the returned version/capability contract;
3. send `notifications/initialized`;
4. inspect `tools/list` for the exact installed schemas; and
5. cancel bounded waits when the calling task is abandoned.

Browser and project tools share the resident server's state. Mutating daemon
operations additionally require the current mutation lease. Read [MCP
integration](mcp.md) before writing a client.

## Path F: embed the Rust library

Add the focused package:

```toml
[dependencies]
glass = { package = "glass-browser", version = "0.3" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The crate name is `glass_browser` unless Cargo renames it. The embedding
application owns the native `BrowserSession` lifecycle and should call
`close().await` to release its context. The explicit `CdpBrowserSession`
migration API owns or attaches to Chrome; close owned sessions so Chrome can
flush profile state, and never close an attached external browser.

Read the [Rust SDK guide](rust-sdk.md) for launch/attach, policy, observations,
actions, semantic execution, workflows, knowledge, backends, presentation,
errors, and optional development-runtime APIs.

## Common first-run failures

| Symptom | Meaning | Recovery |
|---|---|---|
| `doctor` cannot find Chrome | No supported Chromium/CDP executable was discovered | Use the default native runtime, install system Chrome/Chromium, run `install-chromium` where supported, or pass `--chrome-path` for the explicit Chromium runtime. |
| Chrome exits with profile status 21 | A confined browser cannot access a host profile path | Upgrade to 0.3.4 or newer; Glass automatically selects Snap Chromium's accessible persistent profile root. |
| Agent engine not ready | `glass-core` is missing, incompatible, or has no provider | Run `glass agent doctor` and apply the reported step: install `glass-core`, set `GLASS_CORE_BINARY`, or connect a provider. |
| Live backend unavailable or capture fails | Requested native graphics path or screenshot was not usable | Use `browser view` from `Ctrl-K` with semantic-only state, choose explicit ANSI, or turn live mode off; semantic observation remains available. |
| Port `9222` is occupied | Another process owns the preferred CDP port | In the TUI run `browser start`; the recovery sheet can attach to a verified endpoint, launch an isolated browser on a free local port, or retry `9222`. Project and agent state remain alive. |
| Multiple targets found | More than one page is eligible | Run `browser targets` (optionally followed by a query), then select the intended target from the Browser surface. |
| LSP unavailable | The detected language server is missing or failed initialization | Install the server, inspect diagnostics, and retry; Glass does not fabricate diagnostics. |
| One-shot process cannot remain running | The CLI owner is exiting | Use `--wait` for finite work or use TUI/MCP/daemon for a resident process. |
| Stale revision | Browser/project state changed after observation | Re-observe or reread, then issue a new revision-bound request. |
| MCP request rejected before tools | Initialization lifecycle is incomplete | Complete negotiation and send `notifications/initialized`. |

## Close safely

- Exit the TUI cleanly so it restores terminal state and writes the bounded
  reconnect capsule.
- Stop owned project processes before deleting their project or uninstalling
  Glass.
- Stop the daemon with `glass daemon stop` before uninstalling `glass-dev`.
- Close owned browser sessions so named profiles can flush.
- Revoke Remote View with `browser remote-revoke` when sharing ends.
- Do not assume an interrupted mutation is safe to repeat; reconcile its
  execution ID and current revision.

## Next steps

- [Complete feature reference](features.md)
- [CLI reference](cli.md)
- [Development Runtime](development-runtime.md)
- [Mobile and remote development](mobile-remote.md)
- [MCP integration](mcp.md)
- [Rust SDK](rust-sdk.md)
- [Security policy](../SECURITY.md)
