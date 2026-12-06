# Glass Product Workspace

Status: Current source checkout (workspace version `0.3.14`). See the
the [0.3.14 release notes](../releases/0.3.14.md) for published scope.

## Product boundary and authority

Glass Dev is the development product; `glass-browser` is an independently
installable browser product. Glass Dev's `DevelopmentWorkspace` is the sole
authority for project identity, files, editor buffers, processes, Git,
LSP/DAP, tasks, event history, project-thread routing metadata, and the resident
browser service. Glass Core owns resident agent sessions and their execution.
`DevTuiState` caches projections for rendering but does not become a second
owner.

```text
DevelopmentWorkspace (resident authority)
├─ ProjectWorkspace
│  ├─ files, buffers, cursor/selection, undo/redo, diagnostics
│  ├─ editor comments, proposals, checkpoints
│  ├─ CollaborationBus (claims + bounded subscribers)
│  ├─ Git, source/runtime graph, timeline, LSP
│  └─ ProcessManager / PTYs
├─ project thread/session routing and send identity
│  └─ Glass Core runtime owns agent execution and permissions
├─ BrowserService → one BrowserWorker → optional browser runtime session
├─ task/workflow, kernel, debugger, experiment, replay state
└─ policy, customization, GitHub configuration
             │
             v
       DevTuiState / DisplaySnapshot
       Agent · Code · Browser · Terminal · Git
```

Destination changes only projection and focus. In particular, Browser does not move
browser state into `ProjectWorkspace`, and Code does not create an editor that
is separate from the project's shared buffers. The [Glass Dev TUI guide](development-tui.md)
and [Development Runtime guide](../development-runtime.md) define user-facing
keys and runtime lifecycle; this document records ownership and cross-surface
contracts.

## Product destinations

The primary workspace keeps five destinations: Agent, Code, Browser, Terminal,
and Git. Tasks, Debug, and service/settings details remain available as
contextual actions under `/`; they are not persistent primary tabs. Advanced
runtime, replay, kernel, experiment, and customization details are still
reachable without taking space from the main work.

```text
Desktop and phone: Agent · Code · Browser · Terminal · Git

Desktop
┌ GLASS · project · branch ──────────────────────────────────────────────────┐
│ FILES / CHANGES     PRIMARY SURFACE                 CONTEXT / EVIDENCE      │
│ project tree        Agent / Code / Browser          selected symbol, event, │
│ and Git status      Terminal / Git                  page, process or change │
├────────────────────────────────────────────────────────────────────────────┤
│ Agent  Code  Browser  Terminal  Git                         / actions     │
└────────────────────────────────────────────────────────────────────────────┘

Phone
┌ GLASS · project · branch ─────────────┐
│ focused destination                   │
│ one scrollable primary pane           │
│ composer/status when active           │
├───────────────────────────────────────┤
│ / menu · Ctrl-Tab · surface controls  │
└───────────────────────────────────────┘
```

The phone mode is a geometry-responsive single-pane TUI, not a separate touch
authority model. Every destination retains independent scroll state.
Confirmation and recovery overlays own focus until accepted, denied, or dismissed.

## Startup and resident lifecycle

Opening a project detects metadata without executing a detected command and
enters the workspace directly. Glass Core owns agentic work, turn lifecycle,
provider/session behavior, tool choices, and permissions. Glass is the
workspace and host: it routes human input and executes Core-authorized
workspace, Git, browser, and other integration calls after checking revisions,
paths, resource identity, leases, and conflicts. Glass does not add a second
approval prompt to a Core tool call. Human-initiated operations retain their
explicit confirmation behavior.

Glass renders an initial cockpit before the full refresh. `SnapshotWorker` then
refreshes resident projections, agent conversation, browser screenshots, and
governed tool jobs off the input loop. Browser, editor, process, and agent
failures are projected as bounded states; they do not erase unrelated workspace
state. Workspace shutdown restores terminal modes and closes or detaches
owned runtime resources without waiting indefinitely on active UI work.

## Browser workspace integration

Browser is the development projection of the canonical
[`BrowserWorkspace`](browser-workspace.md). `BrowserService` runs in a named
resident worker (`glass-browser-workspace`) and serializes browser commands. It
owns the session generation, browser revision, optional owned Chrome PID,
workflow state, last start configuration, and optional Remote View. The project
workspace owns none of these values.

```text
Browser navigation / Agent context
            │
            v
BrowserWorkspaceController (selection, focus, ownership, bounded projection)
            │ governed glass.browser.* tool calls
            v
BrowserService → BrowserWorker → BrowserRuntimeSession (native by default)
                              └─ explicit CdpBrowserSession migration if selected
```

`browser navigate URL` may start a detached development browser, then performs
an observation before issuing the revision-bound navigation. Other actions
require a current observation revision. Browser target selection refreshes the
selected route and semantic observation. A browser generation can be stopped,
reconnected, or lost while project files, PTYs, tasks, and the agent continue.
See [Browser connection controller](browser-connection.md) for endpoint and
Remote View details.

Browser context sent to the Agent is bounded and explicit: current connection,
selected target, title, redacted page URL/origin, browser revision, semantic
summary, selected entity, workflow state, input owner, and freshness. An
actionable selected entity transfers browser mutation ownership to the Agent;
human takeover pauses browser mutation until reconciliation. Browser history is
not silently treated as current-page evidence.

## Code and editor collaboration

`ProjectWorkspace` owns a shared `EditorBuffer` per open path. A buffer includes
content (including unsaved content), original file hash, dirty state,
one-based cursor, optional anchor/active selection, and actor. The Code surface
renders the same buffer that file tools and Agent context read.

```text
Code surface ─┐
Agent context ─┼─> ProjectWorkspace buffers / revision ─> disk + timeline
file tools  ───┘                 │
                                ├─ CollaborationBus claims/events
                                ├─ anchored comments: Open → Resolved
                                ├─ proposals: Pending → Accepted/Rejected/Stale
                                └─ checkpoints: named buffer snapshots
```

| Artifact | Owner and revision rule | Conflict/recovery behavior |
|---|---|---|
| Cursor/selection | Buffer; one-based line and character column, UTF-8 boundary checked | Invalid positions are rejected; selected text is read from the shared unsaved buffer. |
| Edit claim | `CollaborationBus`; actor/path/ordered line range | Partial overlapping write claims from any actor fail. An exact same-actor range re-claim updates its existing slot. Releasing an actor publishes one event per removed claim. |
| Comment | Project workspace and durable timeline | Anchored to path and line range; open comments can be resolved by ID. |
| Proposal | Project workspace and durable timeline | Stores original/proposed text and base hash/revision. Accepting after content drift marks it stale and does not apply it. |
| Checkpoint | Project workspace and `editor-checkpoints.json` | Captures open buffers; restore validates the full snapshot before mutation, advances revision once, recalculates dirty/hash state, and adds undo history for already-open buffers. |
| Save/direct edit | Project workspace | Atomic save and external-change checks are authoritative; mutation remains governed and actor-attributed. |

Editor comments, proposals, and checkpoint commands are surfaced in Code's
Review panel. Agent chat attaches a bounded snapshot of the focused unsaved
buffer (up to 64 KiB), cursor, selection, dirty/actor state, and relevant
comments/proposals; it does not substitute an on-disk read for the human's
buffer. This editor context and browser context can coexist in one prompt, but
their revisions and authorities are independent.

## Agent and integration authority

The Agent composer sends messages to the current resident conversation without
requiring an agent ID. `glass agent doctor` and `glass agent status` report
Glass Core readiness. If another background action is active, Glass keeps new text in the
composer. If sending fails, Glass restores the draft for editing and retry.
Browser, editor, Git, process, workflow, and agent changes use the shared
workspace router and retain actor and revision information. Raw JSON is
available through explicit inspection and export commands; it is not the
default interface.

```text
workspace opens ──> Core readiness and project views load
                               │
              ┌────────────────┴─────────────────┐
              │ Core owns agent work +         │
              │ permissions                    │
              │ Glass owns integrations        │
              └────────────────┬─────────────────┘
                               v
                  Core-authorized call + workspace checks
```

A browser selected entity may make the browser owner `Agent`; `H`/`browser
human` changes it to Human, and `G`/`browser reconcile` requires the checkpoint
reconciliation before Glass ownership returns. Editor actor attribution and
browser input ownership are separate controls: taking browser control does not
unlock or overwrite an editor write claim.

## Workflow and evidence relationship

Browser workflows execute through the resident `BrowserService`, return step
results and a final browser revision, and expose list/pause/resume/cancel/verify
projections in Browser. They do not become project task evidence automatically.
Tasks, Git, editor events, browser observations, and workflow results are linked
through the development timeline and explicit evidence fields. A workflow or
browser action that loses its revision remains failed/stale rather than silently
replaying against a new page.

## Tests and limits

Source tests exercise destination and responsive rendering, workspace startup,
Agent context, shared editor selection and collaboration, stale proposals,
checkpoint restore, Browser semantic selection, browser revision guards, recovery,
and bounded asynchronous refresh. Tests also cover PTY cleanup, focus/mouse/
paste/resize paths, and 48x18, 64x24, and 80x24 phone flows. These architecture
contracts do not claim support for standalone Remote View, unimplemented image
protocols, or touch-specific behavior.
