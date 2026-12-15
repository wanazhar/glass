# Glass Core resident harness

**Status: Current source behavior.** Glass Dev uses the standalone `glass-core`
program for resident agents by default. Core owns provider configuration and
credentials, model and session state, and its native coding tools; Glass routes
only its own integration tools. This is separate from the
`glass-browser-core` Rust crate, which contains the native browser engine.
Glass starts `glass-core runtime`, sends JSON-RPC 2.0 messages over
stdin/stdout, with Core-native coding tools and Glass-owned integrations
available in one session.

```text
AgentRegistry
  └─ ResidentHarness (engine selection)
       └─ GlassCoreRuntime (Rust worker, bounded JSON-RPC 2.0 frames)
            └─ glass-core runtime (model loop, recovery, compaction)
                 ├─ Core coding tools ──→ Core execution policy
                 └─ glass.* calls ──→ Glass integration router
                                         └─ browser · Git · project authority
```

Core owns provider configuration, credentials, model/session state, and its
native coding tools; Glass owns browser, Git, project, workspace, and
collaboration integrations.

## Why the engine changed

Glass previously ran the resident model loop through a third-party SDK in a Node child process. The standalone
`glass-core` runtime uses one session-record format and accepts Glass's tool
catalog directly.

The ownership split is:

| Concern | Owner |
|---|---|
| Model loop, retries, recovery, compaction | `glass-core` |
| Session records and resume/fork/rewind | `glass-core` |
| Provider selection, credentials, model/session state | `glass-core` |
| Native coding tools and their execution policy | `glass-core` |
| Browser, Git, project/workspace integrations and their schemas | Glass |
| Integration execution, evidence, workspace revisions and leases | Glass (Core owns call authorization) |

Glass negotiates runtime protocol v2 and requires the `mixedTools`,
`maskedSecretInput`, and `actionApproval` capabilities. The session uses `toolMode: "mixed"`: Core keeps its native
coding tools and Glass registers only its namespaced `glass.*` integrations.
Core executes its own coding tools; Glass registers browser and Git tools,
workspace/project inspection, read-only editor and language-server context,
non-writing editor proposals, and Glass project-task APIs. Editor writes,
generic commands, process controls, and Glass agent/model/session controls are
not exposed in the mixed catalog. Only registered Glass integrations cross
`tool/execute`; Core authorizes the agent call and Glass validates the live
workspace identity/revision and records evidence. A v1-only or older runtime
is reported as incompatible; Glass does not silently fall back to a
host-exclusive catalog. Core's standalone `local` mode and generic `host` mode
retain their existing behavior.

The Tasks surface `/` actions, or `:task core graph`, request Core's
`durable/taskGraph` method and display bounded task identity/state fields in a
separate CORE · GC TASKS panel. `:task core abort TASK_ID` forwards an explicit
`durable/abort` request; `--background` sets `includeBackground: true` and the
graph is refreshed immediately. The
wire result is `{sequence, tasks}`; each task follows Core's durable `Task`
record (`id`, `conversation`, `kind`, `owner`, `background`, `status`, `on`,
`revision`, and other durable state). Glass displays only ID, kind, status,
parent/background relationship, and dependency count; it omits task input,
checkpoints, and outcomes from the Glass event projection and Tasks panel. This is Core's durable task
store under the runtime storage directory, distinct from Glass's
project-scoped task DAG. Core's durable task API is optional and distinct from
ordinary `session/new` turns, so the graph may be empty until Core durable
tasks have been created. The same controls are available as
`glass.agent.task-graph` and `glass.agent.task-abort` through the Glass tools
API.

For browser work inside Glass Dev, Core should use the `glass.browser.*`
integration. `glass.browser.start` starts the Glass native browser engine by
default. For a task that needs a supported Chromium-only capability, pass
`backend: "chromium"` explicitly to launch a managed Chromium/CDP session;
`glass.browser.attach` explicitly connects to an existing Chromium/CDP
session. The resident browser state and successful browser results report the
backend actually in use. Native capabilities are bounded and differ from the
full Chromium session, so an unsupported operation returns its error without
silently switching engines. The standalone `glass-browser` CLI remains a
valid separate product, but it is not the default browser route for a Glass
Dev workspace. Core's bash tool remains available for normal project commands
and scripts.

Core adapts namespaced integration identifiers to provider-compatible function
names on model requests and restores the original `glass.*` name before
validating or executing a returned call. This preserves the host protocol's
namespace while supporting provider APIs whose function-name syntax excludes
periods.

Glass composer attachments are bounded `glass.agent-context.v1` JSON objects.
At the Core runtime boundary, Glass sends each attachment as one typed `json`
context block (`{"type":"json","value":...}`), matching Core's
`turn/prompt`, `turn/steer`, and `turn/followUp` contract. The attachment is
recorded in Core's session context; it does not replace the prompt text or
grant additional tools.

## Selecting the engine

| Setting | Effect |
|---|---|
| Resident engine | Glass Core. The sole engine for every resident agent. |
| `GLASS_CORE_BINARY=/path/to/glass-core` | Use a specific engine executable. |

Glass does not install the engine when it starts. Without an explicit path, it
looks for the monorepo `glass-core` executable on `PATH` and reads its version.
It does not resolve the independent GCN `gcn` executable. Run
`glass agent doctor` or `glass agent status` to see the selected engine,
protocol version, provider readiness, session directory, and repair steps.
These commands do not print credentials. The runtime readiness probe reads
Core's `auth/status.credentialReady` result; provider setup remains in Core.
`glass-core doctor --probe` is a separate provider check and does not change the
saved configuration.

From the Glass TUI, choose Glass Core provider login in the `/` Glass group.
Glass resolves the same Core executable, suspends its screen, and starts
`glass-core` in its interactive mode in
the current workspace with the terminal streams attached. Use Core's `/login`
there, then exit Core to return to Glass. Glass does not receive or store
provider credentials. After return, Glass refreshes Core readiness. The
resident Core process and its existing conversation are left running with
their current in-memory settings; Start Core conversation creates a new Core
runtime and reads the updated configuration. New conversation reuses the
existing runtime and therefore does not reload provider settings.

The `/` palette groups live Core commands and Glass workspace actions with
explicit CORE and GLASS labels. It shows a compact set of common controls by
default; typing searches Core's full discovered command catalogue. `/model`
opens an in-Glass picker backed by Core's `models/list` and
`session/configure` methods and applies the selected model to the same resident
session. Discovery is palette state, not conversation text. A Core command with
no in-Glass control is reported as unavailable in Glass and is not handed to a
second UI. This keeps Core authoritative for provider/model/session state while
Glass presents the workspace and routes explicit human controls.

The standalone source product is maintained in this repository at
[`products/glass-core`](../products/glass-core/README.md). To install its
current checkout for Glass, run
`products/glass-core/scripts/install.sh` from the monorepo root. The installer
provides `glass-core` and its `gc` alias. It remains separately installable;
its Rust packages share the root Cargo workspace version and lockfile and
retain their product license metadata. See the
[standalone product guide](glass-core-product.md) for scoped build and package
commands.

## Session lifecycle

1. `initialize` — protocol version `2`, required capabilities `mixedTools`,
   `maskedSecretInput`, and `actionApproval`, and an absolute session storage
   directory. Glass rejects an engine that does not advertise the negotiated
   contract.
2. `session/new` — the canonical workspace root, `toolMode: "mixed"`, only the
   Glass integration catalog, and the Glass collaboration brief. With `resume`, Glass lists
   stored sessions and resumes the newest mixed-mode session whose `cwd`
   matches the workspace root. Existing host-mode sessions remain available
   in Core but are not resumed under the changed ownership contract.
3. `turn/prompt`, `turn/steer`, `turn/followUp`, `turn/cancel` — conversation
   control. Steering interrupts the current request while preserving context;
   follow-ups queue behind the active turn.
4. `tool/execute` — Core asks Glass to run one `glass.*` integration call.
   Glass executes it against the live workspace revision and answers with
   bounded result text. Core-native coding tools execute inside Core.
5. `settled` — the turn ended. Glass maps it to `agent_end` and `agent_settled`,
   which returns the resident agent to idle.
6. `shutdown` — Glass cancels an active turn, asks the engine to close, and
   kills the process if it does not exit within the grace period.

Sessions are stored under the platform local data directory in
`glass/core-sessions` unless a caller supplies another absolute directory.

## Tool execution and authority

Every Glass integration call becomes a Glass `ToolCall` and goes through the
same workspace router the TUI uses. The `tool/execute` request is Core's
authorization to perform that integration call; Glass does not park it for a
second approval. Glass records the Core actor and validates current workspace
generation, project revision, path/resource identity, leases, and conflicts.
Human-initiated mutations continue to use their explicit confirmation path.
Core executes its native coding tools under its own permission policy.

Results are bounded to 512 KiB, and denial returns `isError: true` with the
reason, so the model can recover instead of stalling. Glass records a
`glass_tool_evidence` or `glass_browser_evidence` event for every executed
call, with secret-like tokens redacted.

## Human decisions and secret entry

`maskedSecretInput` and `actionApproval` are independent runtime capabilities.
The first covers secret and structured-question input; the second covers Core's
native action gate. A host that negotiates only one must not receive the other
kind.

For an action approval, Core sends `human/input/request` with `kind:
"approval"`, the session and turn ids, the native tool name, the exact tool
argument object, its risk category when one exists, a plain-language reason,
review text, and an expiry. Glass displays the exact operation and replies on
the same JSON-RPC request id with `{"status":"answered","allow":true|false}`;
cancellation uses `{"status":"cancelled"}`. Glass never executes the operation
itself: approval only lets Core run that one presented operation once, while
denial, expiry, malformed metadata, cancellation, and process shutdown fail
closed. Approval metadata is process-local prompt state rather than transcript
or durable history.

Secret entry keeps the existing masked-channel contract and size limits. Glass
does not write either kind of human decision payload to logs or durable agent
history.

## Engine gaps Glass reports instead of hiding

The runtime surfaces differ in a few places. Glass reports the gap as a request
error rather than silently ignoring it:

| Request | Glass Core behavior |
|---|---|
| `SetThinking` | Reasoning budget comes from the session model; use `session/configure` or the engine's model selection. |
| `Rewind`/`Fork` by entry id | Glass Core identifies turns by number, not journal entry id. |

Other controls — prompt, steer, follow-up, abort, models, sessions, entries,
tree, stats, naming, compact, fork, resume, isolated completion, and the
discovered Core command surface — map onto runtime methods directly. Glass may
present or reject those commands in its own UI; it does not hand them to a
second UI. Core provider credentials and configuration stay in Core; Glass
forwards no credential material.

## Verification

The adapter is covered by unit tests for request mapping, event translation,
evidence redaction, and tool registration, plus fixture tests that drive a fake
`glass-core runtime` over the real protocol: session startup, resuming the
newest stored session for the workspace, and a full turn with an immediately
executed host tool call. Mutating Core calls retain workspace identity,
revision, lease, and conflict checks without a Glass-owned approval round trip.

```sh
cargo test -p glass-dev --lib core_runtime
cargo test -p glass-dev --lib resident_harness
```

The fixture runs offline and needs no provider account:

```sh
python3 crates/glass-dev/tests/fixtures/fake_glass_core_runtime.py runtime
```

The opt-in `GLASS_E2E=1 cargo test -p glass-dev --test tui_pty` journeys use
the binary built by Cargo for that test invocation. Set `GLASS_E2E_BINARY` to
exercise a specific installed or release binary instead.

End-to-end verification against the real engine additionally needs a built
`glass-core` executable:

```sh
GLASS_CORE_BINARY=/path/to/glass-core glass agent doctor
```

An optional provider-backed browser PTY journey uses the configured Core
provider once against a loopback HTML fixture. It isolates the project and
Core data directory, does not retry a prompt that fails to settle, and waits
up to 180 seconds for the turn to finish:

```sh
GLASS_E2E=1 \
GLASS_LIVE_BROWSER=1 \
GLASS_E2E_BINARY=target/debug/glass \
GLASS_LIVE_CORE_BINARY=target/debug/glass-core \
cargo test -p glass-dev --test tui_pty \
  live_core_browser_task_uses_native_glass_host_integration_on_local_fixture \
  --locked -- --nocapture
```
