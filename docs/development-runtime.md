# Development Runtime

**Status: Current source behavior.** This guide describes the `glass-dev`
workspace. It does not describe the browser-only product. The workspace owns
one project root and the project's files, editor buffers, terminal processes,
language services, event history, agents, tasks, and optional browser session.
The TUI, MCP server, daemon, and Rust API use the same services. They do not
keep separate copies of project state.

See [Architecture overview](architecture/README.md) for module ownership and [CLI reference](cli.md) for installed syntax. Resident agents use the standalone [Glass Core](glass-core-harness.md) runtime.

## Boundary and startup

Install the complete product and inspect a project without starting Chrome:

```console
cargo install glass-dev --locked
cd /path/to/project
glass project inspect --root .
```

`ProjectWorkspace::open` resolves the canonical project root, detects project
files, loads `glass.toml` or `.glass.toml`, opens the bounded event history,
and starts resident services. Detection does not run commands from the
project. Use `glass update --dry-run` to inspect an update before applying it.
See [Installation and operations](installation.md#update-a-cargo-installation)
for package ownership and recovery details.

Glass opens directly into the workspace. Glass Core owns agentic work,
provider/session behavior, native coding tools, and permission decisions.
Glass is the workspace and host for Core: it routes input, presents Core's
execution events, and exposes browser, Git, and project integrations. Core-
authorized integration requests execute with actor, path, resource identity,
revision, lease, and conflict validation; Glass does not prompt a second time
for approval. Human-initiated operations retain their explicit confirmation
semantics. Root confinement, protocol limits, timeouts, and result bounds still
apply.

The one-shot CLI opens and closes a workspace for one request. A resident TUI owns one workspace until exit. The full-product stdio MCP server opens the selected project workspace for its process. The daemon shares workspaces between authenticated local clients and holds at most eight workspace actors. The separate local compatibility session registry also holds at most eight projects; it evicts an idle project after 30 minutes unless that project owns a running process. Closing a workspace terminates owned services and processes; it never deletes project files.

## Ownership and lifecycle

```text
canonical project root
        │
        ▼
DevelopmentWorkspace (generation + project services)
 ├─ ProjectWorkspace (tree, buffers, editor revisions, timeline, graph)
 ├─ ProcessManager (owned PTY trees)
 ├─ LanguageService / TestService / Debugger sessions
 ├─ AgentRegistry ── project thread/session routing and durable send identity
 │                   └─ Glass Core runtime (agentic execution authority)
 ├─ TaskScheduler ── task records above AgentRegistry
 ├─ DevelopmentToolRouter (Core-authorized host calls + revision/actor checks)
 └─ BrowserService (optional attached browser context)
        │
        └─ TUI SnapshotWorker (display projections only; never state owner)
```

`DevelopmentWorkspace` owns the workspace generation and resident-service
registries. `ProjectWorkspace` owns files, in-memory buffers, editor revisions,
actor attribution, comments, proposals, checkpoints, event history, and graph
data. Glass Core owns agentic work, turn lifecycle, provider/session behavior,
tool decisions, and permissions. `AgentRegistry` is a host adapter: it routes
project threads and send identities to Core and mirrors the returned lifecycle
events. Glass Core is the sole resident engine. The task scheduler keeps task records in memory while the
daemon workspace actor is alive. Agent session files, timeline events, and
editor checkpoints have separate storage. A worker, TUI snapshot, or external
harness does not own the project.

`project inspect` reports detected LSP executable names and configured browser
URL hints as discovery metadata. Those values are informational: Glass does not
launch detected language servers or infer extra development URLs unless the
project configuration explicitly requests them.

The Glass TUI's Agent surface mirrors Glass Core's provider, model, native
coding tools, and permission configuration. Use `/` to discover Core commands
and Glass workspace actions. Glass Core provider login hands the terminal to
Core; Start Core conversation creates another Core-backed runtime, while New
conversation reuses the selected runtime. List Core models and Select Core
model use negotiated model APIs. Model catalog responses are shown in the
Agent conversation. Provider setup and model configuration remain in Glass Core; see the
[resident harness guide](glass-core-harness.md).

Live resident agents have separate Agent TUI transcripts and composer drafts;
switching agents restores that thread's text and cursor. A send result stays
with the AgentId captured at submission, including a first-send agent created
by the result. AgentId and transcripts are process-local. On Unix, composer
text and its UTF-8 byte cursor are saved by durable ThreadId in the private
thread ledger by a coalescing background worker and restored after restart.
Agent switches do not wait on registry writes; quit waits for a bounded flush
and requires explicit discard confirmation after a save failure. Windows keeps drafts process-local
because the ledger inherits workspace ACLs and does not provide private draft
durability.

Glass also records random, project-scoped ThreadId and RunId values plus the
actual initialized Glass Core session ID in the
`.glass/threads/registry.json` ledger. On Unix the registry, lock, and parent
directories use private modes. On Windows files inherit workspace ACLs; this
checkpoint does not strengthen those ACLs, so reopened rows remain unavailable
there until protected ACL support is implemented. Reopened rows with initialized Core
sessions appear as `recovery pending` on supported hosts; runs that never
initialized, including work still queued at shutdown, appear as `unavailable`.
Windows rows remain unavailable under the current inherited-ACL policy. These
states reject sends.
Select a recovery-pending row in the Agent picker to reattach its exact stored
Core session. Glass verifies the returned session ID, mixed tool mode,
and canonical project directory, then restores bounded user/assistant history
from Core session entries before enabling sends. It refreshes the mixed-mode host
tool catalog through `session/tools`, so older conversations also use the bounded
provider catalog. The common 48 integrations are directly advertised; local
`glass.tools.search` returns schemas for additional integrations in pages of eight,
and `glass.tools.call` routes them through the same governed executor. No
integration is removed from discovery. Missing or mismatched sessions
remain recovery-pending with an error; Glass does not create a replacement or
replay a prompt. The Glass ledger stores project-scoped orchestration state and
an opaque Core session reference; provider configuration and credentials remain
Core owned. On Unix, editable follow-up queues and individual send attempts are
persisted by ThreadId. A send records dispatch, the exact engine request ID,
and its response outcome; a run-level settled event alone does not confirm an
individual message. Unresolved attempts reopen as uncertain and appear in the
attention inbox for inspection; they are never resent automatically. Windows
keeps queue and send-attempt content process-local because the registry does
not yet apply private ACLs there. Reopened rows are not live workers until an
explicit resume succeeds.
### Resume the same conversation across clients

Run `glass resume` to choose and reopen a saved chat in Glass, or use
`glass resume SESSION_ID` for a direct selection in the current project.
`gc resume` and `glass core resume` open the Core terminal interface.

Glass and GC can reopen a closed conversation from the same canonical JSONL
log. Glass discovers project-matching GC conversations in its conversation
picker and stores their Core session ID and source path as durable references.
GC's chooser and Connect WebUI also discover the current project's Glass
session store. Glass registers project stores for subsequent discovery from
Connect's All projects view; the host does not scan arbitrary directories.

The picker and WebUI show `Created in Glass`, `Created in GC`, or `Unknown
origin`. This identifies the creating app, not the current writer. Resuming
preserves the source ID, history, creation origin, workspace, and saved Core
settings. Older native GC logs without saved runtime settings use current Core
defaults. Client composer drafts remain with their client conversation.

Only one writer may open the canonical log. Close the conversation in the
other client before resuming it. Connect provides a release action for idle
conversations and refuses release while work or an interaction remains active.
A failed handoff retains the current view and draft. Glass keeps the picker
visible while an explicit shared-chat open is loading or fails; it does not
replace the existing conversation with a new log.

The TUI uses its ordinary confirmation for the resume action; subsequent
conversation follows the existing session flow without per-tool-call
confirmation. For an uncertain send on a supported Unix host, select its
attention item, resume that owning Core session, inspect the conversation, then
choose Retry failed or uncertain message from `/`. A separate confirmation warns that the original may have
been accepted. Confirming reuses the saved client message ID, creates a fresh
attempt ID, and targets the current run; a changed, inactive, or mismatched
thread is refused. Cancel leaves the uncertain attempt unchanged.

A correlated Core error response for `turn/prompt` or `turn/followUp` is a
confirmed `failed` attempt, distinct from an uncertain delivery. Glass returns
that run to idle and renders only Core's bounded error class, code, and
retryability flag; it omits the raw error message. On Unix, a failed attempt
with an engine request ID appears in Attention Inbox as `Core turn failed`.
Open its conversation, inspect any partial work, and choose Retry failed or
uncertain message from `/` for a
separate confirmation. This resends the saved text with the same client message
ID and a new attempt ID. It never retries automatically because Core may have
partly processed the request. A local or pre-dispatch send failure instead
restores the composer draft; it does not create the confirmed Core-response
attention item.

Every governed tool carries expected workspace generation and project revision. A stale call fails with `Conflict`; reread state and issue a new call. A Core `tool/execute` request is already authorized by Core and Glass executes it without another approval prompt. Glass retains actor attribution, path/resource identity, revision, lease, and conflict checks. Human-initiated operations retain their existing explicit confirmations.

## Project files and tree

Use bounded project operations:

```console
glass project files --root .
glass project read README.md --root .
glass project search BrowserSession --root .
glass project edit notes.txt --content "reviewed\n" --root .
glass project mkdir docs/drafts --root .
glass project rename notes.txt docs/drafts/notes.txt --root .
glass project delete docs/drafts/notes.txt --yes --root .
```

| Resource | Current bound and state |
|---|---|
| One file read or write | 512 KiB; valid UTF-8 for reads |
| Editor or existing-file buffer | 1 MiB |
| Tree inventory | At most 2,048 files and at most 4,096 traversed file/directory entries; result reports `truncated`, ignored directories, and skipped symlinks |
| Relative path | 512 bytes; parent traversal, absolute paths, and symlink escape fail |
| Timeline | 512 retained events with bounded payloads |
| Workspace actors | 64 actor identities |

The tree skips generated/vendor roots such as `.git`, `target`, `node_modules`, and `.glass` before consuming the inventory bound. It does not follow unknown or external symlinks. Delete removes one file or empty directory only; it does not recursively remove a tree. Treat `truncated: true` as incomplete inventory.

## Native editor and conflict rules

Opening a file creates an in-memory `EditorBuffer` with content, disk `originalHash`, dirty flag, one-based cursor, optional selection, and actor. Buffers are not automatically persisted. While the TUI is open, it checks open buffer paths every 500 ms. A clean buffer adopts changed file contents; a dirty buffer keeps its text and exposes an external snapshot or deletion with unknown actor attribution. Use `Ctrl-K` with `editor compare`, `editor reload`, or `editor keep-local` to inspect or resolve that state. Reload clears undo/redo; keep-local rebases the buffer to the observed file identity and leaves it dirty. `Ctrl-S` or `glass.editor.save` compares the target file's existence and content hash at the atomic replacement boundary. It rejects a target whose identity differs at that check, while unrelated project revision changes do not block the save. This is an optimistic check, not a cross-process lock or compare-and-swap against writers that change the file after the check. Undo and redo retain at most 256 content entries per path.

The native editor supports arrows, text insertion, `Enter`, `Backspace`, `Shift` plus arrows for a selection, `Ctrl-S`, `Ctrl-Z`, `Ctrl-Y`, and `Alt-A` to prepare an agent prompt. The editor starts in INSERT. `Esc` returns to NORMAL. `Esc` from NORMAL on a clean buffer leaves the editor. Unsaved content still opens the exit prompt (`S` save, `D` discard, `Q` discard and quit, `Esc`/`N` stay). `Ctrl-C` opens Glass quit confirmation from editor input; if the unsaved-exit prompt is already open, its save/discard/stay choices take priority. `Tab` remains product navigation outside editor mode. `Delete` has no editor mutation binding.

The editor's native layer also supports modal motions, operators and tree-sitter
textobjects with lexical fallback, local or resident-agent FIM ghosts, LSP hover,
definition, references, symbols and inlay hints, Git/Agent/Page/Proof/comment
gutter marks, and bounded proposal hunk review. Agent pair-apply streams a
proposal until the human accepts, rejects, or yields it; prove-it predicates
only become evidence after a live browser verification passes.

`Alt-W` toggles soft wrapping. With wrapping enabled, source lines reflow to the available editor width, the horizontal scroll resets, and cursor visibility is calculated from the visual wrapped row. With wrapping disabled, source lines remain one row each and horizontal scrolling follows source columns. The renderer measures terminal cell width, preserves syntax and selection backgrounds, pads continuation rows under the line-number gutter, and renders a cursor cell even at end-of-line. This is presentation state only; the buffer cursor and selection remain one-based source positions.

Editor collaboration is explicit, not automatic. `ProjectWorkspace::collaboration().claim(EditClaim)` records a read or write claim and rejects partial overlapping write claims, including overlaps from the same actor. Repeating a claim for the same exact range replaces that claim. Opening or saving a buffer does **not** create or enforce a claim. Claim subscribers receive a bounded event stream. `release_actor` removes that actor's claims and publishes one `editor.released` event for each removed claim. Comments, proposals, and checkpoints are separate state:

| State | API/tool examples | Recovery |
|---|---|---|
| Comment `open`/`resolved` | `glass.editor.comment.add`, `.resolve` | Resolve an existing comment; invalid ranges are rejected |
| Proposal `pending`/`accepted`/`rejected`/`stale` | `.proposal.create`, `.accept`, `.reject` | Recreate from current content when base content changed |
| Checkpoint | `.checkpoint.create`, `.restore` | Restore open buffers; inspect disk before saving |

A proposal must match the exact original content and hash. A changed buffer marks it stale and does not overwrite the buffer. Exact selection replacement is Unicode-safe. It advances the project revision once, stores one undo state, clears redo and the selection, and publishes an editor event. Checkpoint restore validates all buffers before changing the project. It advances the revision once and records one undo state for each restored buffer that was already open. It recomputes each dirty flag from the buffer content and recorded original hash. It moves invalid cursors to the end of the restored content and clears invalid selections. Restore changes in-memory buffers only; save them explicitly to write to disk. Neovim is optional and remains a managed editing engine; Glass retains project, actor, browser, process, graph, and timeline ownership. See [Development TUI architecture](architecture/development-tui.md).

## Processes and PTYs

Start finite or resident work:

```console
glass project run check --command "cargo check" --wait --root .
```

In the TUI command palette, use `process start NAME COMMAND`; through the router use `glass.process.start` with `wait: false` for a resident process. Every managed process uses a real PTY, a 32 KiB retained output tail, a unique name, and explicit `running`, `exited`, `stopped`, or `failed` state plus `starting`, `healthy`, `exited`, `stopped`, or `failed` health. A project owns at most 32 registered processes. Input is capped at 16 KiB. PTY resize dimensions must be non-zero.

Glass owns the process tree. Unix uses a process group; Windows uses a kill-on-close Job Object. `stop` performs graceful termination and bounded escalation. `restart` stops and removes the old record before starting the saved command. `remove` requires a stopped process. Poll failures are surfaced as failed state and retained output, not discarded. An exited record remains until removal or workspace close.

## Diagnostics and persistent LSP

Detected commands supply defaults only when project evidence exists:

```console
glass project test --root .
glass project lint --root .
glass project diagnostics src/main.rs --root .
```

Use `project run` for another command. Exit status is authoritative; empty diagnostics do not turn a failed command into success. PTY output, test runs, LSP events, graph links, and live-update proofs are attributed to actors and revisions.

The resident language service owns one server and JSON-RPC channel. It sends `initialize`, monotonic `didOpen`/`didChange` versions, `didSave`, `didClose`, then `shutdown`/`exit`. Missing executables, malformed responses, protocol errors, and timeouts are explicit failures. Detected names include `rust-analyzer`, `typescript-language-server`, `pyright-langserver`, and `gopls`; installation is external to Glass.

## Source/runtime graph and live evidence

A source save is only a pending live update. It becomes confirmed after an attached browser reports a strictly newer compatible semantic revision. Without that evidence, Glass reports pending rather than claiming hot reload.

## Timeline, inbox, and replay

`project timeline` and `project replay` inspect bounded attributed events; replay reconstructs state and never re-executes shell commands or browser input.

## Agents and actor authority

Glass has four distinct agent paths:

| Path | Ownership and behavior | Entry point |
|---|---|---|
| Deterministic local harness | Synchronous, browser-independent `glass.harness.v1` reducer. It resolves bounded references and scripted prompts such as `read PATH`, `files`, `process list`, and `diff`; it has no model provider or persistent session. | `glass agent hello/prompt --root .` |
| Resident agent (default) | Glass Core session; Glass routes project threads and exposes host integrations. | TUI Agent surface; `glass.agent.*`; see [Glass Core resident harness](glass-core-harness.md) |
| External harness handoff | Fixed executable names discovered on `PATH`; Glass hands the terminal to the selected interactive program and resumes after exit. It does not emulate or register that program. | `glass harness list`; `glass harness start NAME --root .` |
| One-shot delegation | Temporary Codex, Claude, or OpenCode child. Read-only is default; output and errors are bounded; no resident identity or session is created. | `glass agent delegate HARNESS PROMPT --root .` |


The resident workspace tool gateway provides read, list, search, edit, write,
process, test, LSP, Git, browser, workflow, debugger, and task capabilities
according to availability. Core owns the agent's choice and permission to call
them. Glass executes each Core `tool/execute` request and checks current
revisions, leases, resource identity, and path confinement; it does not add a
second approval decision. See [MCP integration](mcp.md) for transport
semantics.

## Failure and recovery matrix

| Failure | Effect | Recovery |
|---|---|---|
| Path outside canonical root, invalid UTF-8, or size bound | No mutation; `PathOutsideWorkspace` or `InvalidInput` | Use a relative in-root path and a bounded UTF-8 file |
| External disk change or stale proposal | Save/accept fails with `Conflict`; disk is unchanged | Reread, compare, reopen or recreate proposal, then retry |
| Explicit write-claim overlap | New claim fails; existing buffers remain | Release/reconcile the actor claim and claim a non-overlapping range |
| PTY poll, process, or LSP failure | State is failed/degraded; retained output/evidence remains | Inspect, stop/restart the owned service, or install the missing executable |
| Resident agent worker or engine exits | Agent becomes `failed`; dependent tasks do not become successful | Inspect `lastError`, restart the agent or create a new session |
| Browser disconnect or recovery | Browser tools and revisions become unavailable; project remains alive | Reconnect/attach or continue in semantic-only mode |
| Workspace generation/revision conflict | Tool is rejected before execution | Inspect current workspace and issue a fresh call |
| TUI exit with unsaved buffer | Exit prompt blocks discard | Save, or explicitly choose the discard path |

## Verification and evidence

Source-level evidence includes:

- `development::project::tests::file_writes_are_confined_and_atomic` and `project_tree_reports_ignore_and_symlink_semantics`;
- `editor_save_records_actor_and_clears_dirty_state`, `editor_undo_redo_and_external_change_conflicts_are_explicit`, `editor_selection_replacement_is_atomic_and_unicode_safe`, and `editor_comments_replay_and_proposals_require_approval`;
- `editor_checkpoints_restore_unsaved_buffers_and_survive_reopen` and `editor_proposals_become_stale_on_buffer_conflict`;
- `development::collaboration::tests` for explicit overlapping-write claims;
- `process` tests for PTY lifecycle, output bounds, stop/restart, and degraded polling;
- `tui::state` tests for soft-wrap cursor scrolling, Shift selection, and modal exit behavior; and
- `tui::snapshot::tests::snapshot_worker_publishes_and_applies_without_blocking_ui` for non-blocking projection.

Run the targeted tests from the repository when validating a change. Do not treat the presence of a resident agent, a detected command, or a browser connection as proof that its work succeeded; inspect the returned status and evidence.

## Related guides

- [Glass Core resident harness](glass-core-harness.md)
- [Autonomous task DAGs](task-dag.md)
- [Coding harness architecture](harness-architecture.md)
- [Development TUI architecture](architecture/development-tui.md)
- [Local daemon](daemon.md)
- [Customization governance](customization-governance.md)
- [CLI reference](cli.md)
- [Security](../SECURITY.md)

## Process completion and capability discovery

For finite builds, installations, and test commands, the resident model uses native
Core `bash` with `job: {"action":"start"}`. The engine yields after the tool batch;
the host resumes the same conversation on process completion without model status
polling. Notification, cancellation, task binding, output bounds, and host lifetime
are documented in [Core tools and jobs](../products/glass-core/docs/tools.md#native-files-and-owned-background-jobs).
Use `glass.process.start` for persistent servers and watchers.

`glass.tools.search` ranks partial task descriptions and common developer terms,
with exact tool names first. Results include full integration schemas, pagination,
and explicit native Core alternatives. Its scope is Glass host integrations; an
empty result is not proof of a missing native tool or configured extension. Models
are instructed to search the catalog and native `state.capabilities` before
claiming a capability is unavailable.
