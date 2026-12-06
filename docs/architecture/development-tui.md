# Glass Dev TUI

Status: Current source checkout (workspace version `0.3.14`). See the
[release evidence](../release-evidence.md) for published scope.

This document is the architecture contract for the `glass`/Glass Dev terminal
workspace. The standalone browser-only TUI is a different product and reducer;
see [Glass terminal UI](tui.md). The private HTTP cockpit is a presentation of
the same development workspace, not another TUI authority; see
[Remote development cockpit](mobile-cockpit.md).

## Ownership and event flow

```text
Crossterm press/paste/mouse/resize/focus
                 |
                 v
        Glass Dev event loop
   (modal precedence + reducer calls)
                 |
        +--------+---------+
        |                  |
        v                  v
 DevTuiState          SnapshotWorker
 local focus,         refresh/tool/screenshot jobs
 cursors, drafts,     (one resident workspace handle)
 modals, selection           |
        |                    v
        +------------ DisplaySnapshot
                     (latest immutable projection)
                              |
                              v
                       Ratatui renderer
```

`DevTuiState` owns surface selection, responsive class, per-surface scroll,
command and composer input/cursors, modal state, editor cursor/selection and
scroll projection, browser workspace controller, and the latest display fields.
`SnapshotWorker` owns expensive refresh passes and governed tool/screenshot
jobs. It publishes the latest versioned `DisplaySnapshot`; rendering never
waits for a refresh. UI callbacks use `try_lock`; a workspace lock held by an
actor becomes a visible wait/error status rather than a terminal freeze.
Native tool commands submitted from the palette retain one pending request
while the workspace is busy. Glass prepares the request after queued editor
input is applied and the workspace becomes available. A mutating request
still opens its normal confirmation before execution. Repeated submissions
cannot replace the pending request. A changed workspace generation cancels
the request and asks the user to submit it again.
Attention proposal activation keeps the inbox open when path verification hits
temporary workspace contention, and asks the user to retry. Follow-up queue
editing may use its last observed RunId while the workspace is busy; every
dispatch carries that expected RunId, which the tool router checks against the
live agent before sending.

For opt-in diagnosis of a stalled Core runtime, `GLASS_RUNTIME_DIAGNOSTIC_TRACE`
is a base path for separate Core stdin/stdout, durable-finish, Glass stdin,
Glass reader, Glass consumer, and Glass worker trace files. They record fixed
phase and event classes, byte counts, and elapsed provider-turn, journal,
write, read, queue, and handoff times. Request and agent correlation keys are
SHA-256 hashes so the same request can be followed across Core and Glass
without writing the raw IDs. Traces never record frame payloads, messages,
provider names, credentials, or tool arguments; files are created with private
permissions on Unix. Put the base path inside a private directory and omit the
variable during normal use. Usage is emitted only after Core's provider turn
returns and usage is persisted. Core then commits durable settlement, writes
the settled event, and responds to the prompt RPC in order. Glass records each
frame read, queue handoff, and consumer dequeue; the agent worker applies
backpressure for transcript deltas, semantic tool events, usage, waiting,
errors, settlement, and RPC responses. Only ephemeral reasoning and
tool-progress events may be dropped when its bounded queue is full. The
live-provider PTY test accepts
`GLASS_LIVE_PROVIDER_TIMEOUT_SECS` (15–610, default 610) to bound one diagnostic
run without changing Core's provider request deadline.

Git diff, process log, and debugger selection previews use one active request
and one replaceable pending request. Each result belongs to its captured job
ID and selected item; switching selection or surface makes an older result
inapplicable. Debug thread and stack previews also belong to the pane that
requested them. Scopes and variables belong to the selected frame and either
the Debug/Frames pane or Code focused on that frame's source path. A valid
Code-side result updates debugger data without replacing Code's status or
changing the active surface. An absolute DAP source path is opened from Code
only after it resolves inside the current workspace; preview ownership keeps
the original frame path separate from Code's normalized focused path. Direct
user operations keep their normal execution and confirmation behavior.

Debugger scope and variable previews also own their visible `Loading` or
`Queued` status. If snapshot or selection reconciliation invalidates that
session, frame, or scope before the result arrives, the matching owned message
ends in a stale-preview state; the result is ignored. A newer user status and a
Code source-jump status remain untouched. A scope with variables reference zero
shows an explicit no-expandable-variables state in the Debug detail panel, and
a negative reference shows an invalid-reference state. Neither value submits a
variables request.

The worker requests are `Refresh`, `RefreshConversation`, `Tool`,
`Screenshot`, and `ShutDown`. Refresh covers file listing, Git, agent history,
processes, tests and the other resident projections. Conversation refresh is a
cheap high-frequency tail pass. At most one coalesced refresh/conversation or
visual request is pending; tool and screenshot results return by bounded
channels. A worker job is not performed by the input loop.

Startup uses `open_for_tui`: the first frame is an immediate cockpit with guided
empty fields, then the worker hydrates projections. The synchronous `open`
helper remains for non-interactive callers. Dropping the worker requests
shutdown and joins when no bounded job is still running; active bounded work
must not delay terminal restoration.

## Surfaces, layouts, and state ownership

The shared workspace remains the authority for project buffers, actors,
processes, tasks, Git, browser, agents, and revisions. Switching a surface
only changes the projection; it does not create a second owner.

| Layout | Main work area | Shell chrome |
|---|---|---|
| Code and Git | Full workspace width in every class | No navigation or context rail takes width from source or diffs. |
| Agent | Full workspace width | Conversation and composer share one viewport. |
| Other desktop surfaces | Navigation, work area, context | The rail is 24 columns; context has at least 30 columns. |
| Compact | Full-width work area | Navigation and context rails are hidden. |
| Phone | Stacked workbench content | Header and footer adapt to terminal height. |

Auto layout selects Phone below 72 columns **or** 22 rows, Compact below 118
columns **or** 32 rows, and Desktop otherwise. `--tui-layout desktop`,
`compact`, or `mobile` forces a class. Phone is geometry-responsive, not a
separate touch authority. Desktop and Compact expose the same state with
fewer columns; Compact removes both the navigation rail and context column. Code, Git and
Agent keep the full body width in Desktop too. Code keeps a stable file-list
width; review content appears below source only when there is content.
Phone always stacks inner workbench panes. Compact stacks them only when the surface pane is narrower
than 70 columns. Desktop keeps workbenches side-by-side. Content is bounded
and truncated rather than allowed to grow the terminal. Each `DevSurface` has
independent scroll.

### Responsive footer guidance

The normal footer has two rows: one status row and its top divider. Routine
refresh timings stay outside that row. Errors and operation outcomes retain
their status text. Short screens also collapse the
workspace header and full-screen editor metadata so source remains visible. The composer uses
one to six visual input rows plus a separate status row and border. Its height
and scroll window follow terminal-cell wrapping and cursor position, including
multiline pastes and wide Unicode text. Short screens reduce the input window
to preserve the surface above it. A leading ellipsis marks draft rows above the
visible window. The send/working status remains visible while the draft scrolls.
The command palette retains an editable command/filter line and status guidance.

Workspace panes use quiet heading dividers rather than nested boxes. Floating
menus keep an outline. Source, Git, forms and conversation activity share one
semantic palette: neutral content and metadata, a teal focus accent by default,
violet agent activity, and reserved success, warning and error colors.

`workspace theme NAME` changes the current TUI session. Available names are
`Aurora` (the default graphite/teal palette), `Amber`, `Monochrome`, `Orchid`,
`Ocean`, `Light`, and `Terminal`. `workspace theme` reports the current choice;
**Workspace theme** in More opens the same command. Set `GLASS_TUI_THEME` before
launch to choose a startup theme. `Terminal` follows terminal background colors
and uses ANSI foreground colors; `NO_COLOR` removes colors while retaining
textual state markers and reversed editor selections. Theme changes redraw
existing conversations and refresh semantic source styling.

File lists put basenames first, with parent paths dimmed when there is room.
Git markers occupy stable columns and selected rows use the same highlight
across Code and Git. File search uses the same basename-first identity, with
matched text underlined and distinguishing parent directories for duplicates.
The selected path remains visible inside the picker. Full-screen editor headers prioritize file identity, save
state and mode. Coverage colors the gutter without tinting source text or
overwriting selections. Wrapped source and diff continuations keep a gutter
and a continuation guide. Narrow diffs use compact line numbers. The existing
soft-wrap action switches the full-screen editor between wrapped and
horizontally scrollable source.

Floating workbenches clear their background. Git History and search retain an
outline; narrow headings keep the return action visible. Run pickers fit their
item count. Focused forms align labels and values and reduce their height when
all fields fit. Empty Browser and Terminal surfaces present one next action
instead of subordinate empty panels.

The palette groups Conversation, Files, Language, Run & Debug, Git and Workspace actions.
Code actions use the active file where possible. **Diagnostics** resolves the
configured language route on the workspace worker, starts its server when
needed, and opens Problems. With no active file it opens the file picker. With
no configured route it opens an editable server-command prefill and explains
what is missing. Explicit `lsp diagnostics SERVER PATH` remains available.

Compact layouts give source and diffs the full workspace width. Empty Code review
panels are hidden; short Code panes favor source space. An open Git diff below
96 columns fills the surface, starts at its first hunk, and keeps every hunk
available for scrolling. Esc returns to the file list. Full-screen editor headers
reserve space for saved/unsaved state and mode, then show the distinguishing end
of a long file name. Footer copy is guidance, not a second keybinding owner.

Coverage and selective-stash lists scroll using the rendered height of their
selected row. Signing, release-tag, repository, and whole-file conflict forms
keep the focused field visible. Below 16 rows they show one active field with
its position and an input cursor; Tab changes fields. Long input previews keep
the value's ending visible without changing the stored value. Review shows the
complete proposed values before applying. Workbench footers reserve only the
rows needed for the current action hints and notice, up to five rows.

Completed activity headings retain the Core tool title. Read calls name the
file; observed test output and Git diff statistics produce compact result
summaries. Unknown output keeps the command label. Expansion retains the exact
original output, and running or failed calls keep their previews.

The Code source browser follows repository ignore rules while retaining tracked
files. **Toggle ignored files** in the Code palette (`editor ignored-files`)
reveals ignored/generated entries from the bounded project tree for the current
Glass session. Toggling preserves the selected path when it remains visible.
Reserved metadata and dependency/build trees (`.git`, `.glass`, `target`, and
`node_modules`) remain outside that tree. In projects without Git, common Python
bytecode/cache and `.venv` entries are hidden by default.

| Surface | Authoritative projection | Guided empty/loading behavior |
|---|---|---|
| Agent | Selected Glass Core session state and events, shared transcript viewport, typed event/tool cards | shows `START HERE` when Core is ready; `/` discovers Core commands and Glass workspace actions |
| Code | bounded files, focused buffer, cursor/dirty state, review comments/proposals/checkpoints, LSP | no files/file open messages direct to selection and Enter; no diagnostics is a valid state |
| Browser | embedded `BrowserWorkspaceController`: connection, target, semantic entities, workflow, visual path | detached/no page/loading/failed/recovery/semantic-only states stay visible |
| Terminal | managed process rows with health, PID, command and detected URL | `s` starts the detected suite; `a` opens actions; no process is an empty state |
| Tasks | workspace task records and evidence, with Core task state where reported | `/` Glass task actions show task creation and controls; the full task command group is available from `Ctrl-K` |
| Git | grouped staged/unstaged/untracked rows, selected file and inline diff, branch comparison | opening Git loads the selected diff; loading is visible and off-thread |
| Debug | configured debugger sessions and test evidence | no sessions is one start panel; use the Debug actions from `/` or `Ctrl-K` |
| More | Core readiness, kernels, experiments/replay, harnesses and routes | `j/k` or click selects a route; Enter/double-click runs it; results stay on More |

The Agent pane keeps a compact Glass-only presentation around Core's
authoritative transcript and execution events. Tool rows identify Core tools
separately from Glass integrations, expand to show the actual command or
meaningful output, and omit fabricated timing and empty-output placeholders.
The shared transcript component keeps its standalone Core presentation by
default; only Glass opts into the compact host presentation. In the Agent
transcript, PageUp/PageDown, Home/End, and the mouse wheel move the transcript
viewport. New output follows when the viewport is at the tail; a manually
scrolled position is preserved and indicates when newer output is below.

Glass labels chat speakers as **You** and **Glass** on a neutral conversation
surface. Consecutive tool cards form an Activity group. Successful collapsed
cards show compact status, edited-file/diff counts or test summaries; running
and failed calls retain their output previews. Per-call selection, search,
Ctrl-O expansion, and the full-output inspector keep the original call IDs and
complete output.

Glass labels chat speakers as **You** and **Glass**. Message selection uses reverse
highlighting only while transcript navigation has focus; ordinary composer input
does not highlight an old message. Error headings retain their warning color while
the body uses normal readable text. If a provider error is already visible, the
failed-turn settlement does not add a duplicate transport-error card. A settlement
without a visible error uses a concise recovery message without raw protocol codes.

## Navigation and modal routing

### Workspace interaction contract

The workspace has three visible layers and one primary navigation model:

```text
┌ Workspace: project · selected thread · connection ───────────┐
│ Agent · Code · Browser · Terminal · Git                       │
│ Conversation / files / page preview / process / changes         │
├─────────────────────────────────────────────────────────────────┤
│ Persistent composer · / commands and Glass workspace actions   │
└─────────────────────────────────────────────────────────────────┘
```

The selected project and thread remain visible in the workspace header.
Surface navigation changes the Glass workspace projection; the Agent surface
continues to mirror the selected Glass Core session. Core owns agent execution,
turn state, tool selection, and permission decisions. Glass owns workspace
navigation, drafts and focus, presentation, and host capabilities such as the
browser, files, Git, and terminal. Glass routes Core input and presents Core
events without inventing a second agent lifecycle or approval step.

The composer is the primary text entry surface. Agent keeps its conversation
composer focused from launch and whenever the user returns to Agent; no
preliminary Enter or mode key is needed. Ordinary typing enters that composer;
it never opens or edits a file as a side effect. A focused Code buffer is shown only on
the Code surface or after an explicit user action that opens a source context.
Switching to Agent does not reveal a previously focused file, and resizing does
not change which file is open or which pane owns keyboard focus. File preview,
full-screen editing, and Agent context attachment are separate explicit
actions. Opening the composer from Code shows a removable file-context chip; the
selected range takes priority, and the unsaved buffer is sent as a bounded
snapshot only from that Code composer. `Ctrl-Shift-A` attaches another open
buffer or its selected range; up to eight additional files share a 64 KiB
payload bound. The chips identify attached paths, and `Ctrl-Shift-X` removes
the focused attached file or toggles the focused file context. The ordinary
Agent composer never attaches the last viewed file.

On Git, press **u** to open conflict recovery for a merge, rebase, or
cherry-pick. The view shows the base, ours (index stage 2), theirs (index
stage 3), and merged result together on wide terminals. Narrow terminals
show one version at a time. Press **Tab** to cycle versions. Use
**PageUp/PageDown** to scroll the selected version. During a rebase, stage 2
is the branch being rebased onto and stage 3 is the commit being replayed.

Use **Up/Down** to select a conflicted file. Use **[** and **]** to select a
conflict region in the merged result. Press **2** for ours or **3** for theirs.
Press **b** to keep ours followed by theirs. Each choice changes only the selected
region in the editor buffer. Other merged lines remain intact. The result
stays unsaved until you save it. Choices reject a changed index, file, or
buffer. Press **F5** to refresh before reviewing the new state.

Press **Enter** or **e** to edit the merged result in Code. Press **Ctrl-S**
to save. Leave Insert mode with **Esc**, then press **Esc** again to return
to conflict recovery. Unsaved edits use the normal editor exit choices.
From recovery, press **w** and confirm to save a result without opening
Code. Press **s** and confirm to stage the saved resolution. Save dirty
buffers and remove conflict markers before staging. After staging all
conflicted files, press **c** and confirm to continue the operation. Press
**a** and confirm to abort it.

Region choices support bounded UTF-8 text with ordinary, diff3, or zdiff3
conflict markers. Incomplete or nested markers require manual editing.
Binary and missing-file conflicts use **f** for the whole-file resolver. Non-regular\nindex entries and oversized versions remain outside the text region editor.

Press **f** in conflict recovery, or choose **Resolve whole conflict** in the Git
palette, for whole-file choices. **2** selects ours, **3** theirs, and **d** deletion.
A missing side also means deletion, which handles modify/delete conflicts.
Tab edits the destination for a rename; destinations must be unused. Enter reviews
the chosen side, paths and byte count; **y** writes and stages the result. Resolve
each remaining rename-conflict path explicitly before continuing the Git operation.

The whole-file resolver preserves binary bytes and executable modes, admits regular
files up to 8 MiB, and rejects dirty Code buffers, symlinks, gitlinks or changed
index/worktree snapshots. Original worktree bytes and unmerged index records are
retained under the Git directory's private `glass-conflict-backups` folder. A failed
stage restores unchanged files written by that attempt and reports the backup path.

In Git History, press **Tab** to see local branches. Select the base and press
**b**, then select the target and press **v**. HEAD is the default base. The
comparison shows commits unique to either branch and the target changes
from their common ancestor. Use **Tab** to switch between files, target
commits, and base commits. **Enter** opens the selected diff, and the **All
files** row opens the cumulative diff. Press **o** on a file to open its
checked-out copy in Code when present. Press **s** to read the committed
version, or the common-ancestor version for a deleted file. Comparing a
branch leaves the checkout and index untouched. Use **c** in Branches for a direct diff
between HEAD and the selected tip.

In Git History, select a commit and press **Ctrl-P** to cherry-pick it or
**Ctrl-R** to revert its patch in a new commit. **Ctrl-A** amends the selected
commit when it is the current HEAD. Review the patch and message, then press
**Enter** and confirm with **Y**. Amend shows the staged patch. Press **Tab**
to edit its message; **Ctrl-U** clears the message. **Esc** cancels a review.
The action checks the reviewed HEAD, index, and tracked changes before running.
Cherry-pick and revert require a clean tracked checkout. Save dirty editor
buffers before applying any commit action. Merge commits need an explicit
mainline and are not supported by these actions. Conflicts open Git recovery,
where you can resolve, continue, or abort cherry-pick and revert operations.
Amend rewrites local history; it does not push changes.

For individual lines, open a tracked text diff on Git, select a hunk with
**[**/**]**, and press **v**. **j/k** moves between changed lines, **Space**
selects a line, **\*** toggles all lines, and **a** stages or unstages the
selection after confirmation. Select both the removed and added lines to stage
a complete replacement, or select either side independently. Unselected edits
and other staged files stay intact. The operation rechecks the complete diff
before applying. Binary files, renames, new files, and mode-only changes use
whole-file staging. Line selection supports up to 8,192 changed lines per hunk.

**Insert project snippet** reads `.glass/snippets.json` without requiring a
language server. The JSON object maps names to `prefix` (string or array),
`body` (string or line array), optional `description`, and optional comma-separated
language `scope`. The normal completion picker also includes matching project
prefixes. Catalogs are limited to 256 entries/256 KiB; paths cannot follow
symlinks. Snippets support numbered/final fields, linked occurrences, nested
defaults, choices, filename/path/current-line/selection variables and fallbacks.
Transforms support captures, global/case flags, conditional replacements and
upcase/downcase/capitalize/camelcase/pascalcase. Patterns use Rust's linear-time
regex syntax; unsupported expressions are reported before insertion.

**Advanced breakpoints** in the Code palette provides Logpoints, Functions,
Exceptions and Data sections. Tab switches sections, **n** edits/adds an entry,
**d** removes one, and Enter toggles an advertised exception filter. Enter in
a form opens a preview and **y** applies it. Log messages use the adapter's
`{expression}` interpolation. Source files must be saved. Function names,
exception filters and log messages persist for subsequent profile launches;
unsupported adapter capabilities produce a visible error.

Data breakpoints require the currently stopped adapter. Enter an expression
in the stopped thread's top frame and choose `read`, `write` or `readWrite` as
advertised. The preview lists the complete replacement set; IDs are resolved
again in that same stop before apply. Stop changes invalidate the action.
Data breakpoints remain session-local and are not replayed on relaunch.
Adapter verification results and update errors remain visible.

**Call hierarchy** and **Type hierarchy** in the Code palette prepare the
symbol under the cursor using the language server. j/k select, Right/Space
loads or expands children, Left collapses or selects the parent, Enter opens
the selected source location, and Tab switches incoming/outgoing calls or
supertypes/subtypes. **Restore code hierarchy** returns to the existing tree
after a source jump. Requests require the server's advertised capability,
synchronize unsaved buffers, and reject changed source snapshots. File results
stay inside the project. Trees load lazily with at most 512 nodes and depth
16; recursive edges are omitted with a notice.

Ordinary unsaved editor text is journaled asynchronously beside the project
timeline. After a crash or killed SSH session, Glass restores orphaned journals
into dirty buffers and reports how many were recovered. Disk files remain unchanged;
external changes use **editor compare**, **editor reload**, and **editor keep-local**.
Live Glass sessions hold separate leases, so their journals are not imported by
another session. A successful recovery is flushed to a replacement journal before
old journals are retired. Recovery admits 64 dirty buffers and 8 MiB of text per
session (16 MiB encoded); storage/limit failures stay visible. The most recently
written journal is recoverable; in-flight writes can lag the last keystroke.
Saving or discarding a buffer updates its journal. Manual checkpoints remain available.

**Split editor** in the Code action palette opens two independently editable
code panes. **Focus other editor** switches focus; **Close editor split** keeps
the active pane. A click in the other fullscreen pane also switches focus.
Each pane retains its file, cursor, selection, scroll and modal editor state;
both views of the same file share the document. Wide terminals place panes
side by side; narrower terminals stack them or show the active pane at very
small sizes. All open buffers retain the existing unsaved-exit checks.

The full-screen editor shows open documents with their per-file unsaved dots.
Click a document to switch. **Open files** in the Code palette (`editor files`)
opens a picker restricted to open buffers. On a phone, the strip shows the
active document position and a count of other files; tapping the strip opens
that picker. Below 16 terminal rows the header prioritizes the active filename,
save state and editor mode. Switching retains buffer text, selection, cursor
and remembered scroll position. The active file path supplies the breadcrumb.

Open files and pane positions are saved asynchronously to `editor-layout.json`
beside the project timeline. Restoration admits at most 32 files and 16 MiB
of text, confines paths to the project, clamps positions after external edits,
and skips deleted files. **Restore editor layout** reloads the saved layout.
The layout stores positions; buffer text continues to use the editor's normal
save and recovery workflow.

**Pull request workbench** opens a native PR list using the authenticated
`gh` CLI and the project's GitHub `origin`. Select an open PR and press Enter;
Tab switches Summary, Files, Threads and Checks. Files show GitHub's patch with
selectable line/side coordinates. Threads open a scrollable comment view, and
Enter there jumps to its diff context; **t** returns to the thread list. No
local checkout of the PR is required. Missing binary/large-file patches are
reported explicitly.

The list loads up to 50 open PRs. File pages contain 100 files, thread pages 50
threads, and comment pages 20 comments; **n/p** pages files/threads, and **m**
loads more comments (up to 200 per thread). These bounds and page state are
visible. **R** reloads the PR and checks. GitHub requests are bounded and run
off the input loop; missing authentication/network errors remain visible.

On a current file diff, **c** drafts a line comment. In a thread, **r** drafts a
reply and **x** reviews resolve/reopen. **C**, **A**, **X** draft a PR comment,
approval or request-changes review. Enter adds a draft line; Ctrl-S previews the
feedback, repository, PR and head. **y** queues line comments locally or publishes
replies and complete reviews. Esc parks the draft. A failed write keeps the
draft; writes are never retried automatically. Publishing
rechecks origin, open state and the exact loaded head commit. Refreshed PRs
must be reviewed again if their head changes. The workbench also provides the PR lifecycle actions below.

PR composer drafts and pending inline comments are saved locally beside the
project timeline in `pr-review-drafts.json`, scoped to repository, PR number,
head and base commits. Esc parks the composer; **E** resumes it, **Z** reviews
discarding it, **v** lists queued comments for edit/removal, and **D** opens saved
reviews for the PR. Old-head drafts remain readable; their line anchors are
never moved automatically onto another revision. Up to 64 saved reviews, 100
inline comments per review, and 2 MiB total are retained; storage failures are
visible and prevent leaving unsaved review content through normal quit.

Ctrl-S and **y** on an inline comment queue it locally. **C/A/X** supplies the
review summary/event and previews all queued comments, then **y** sends one
batched review. A durable submitting marker is written before network access.
A transport failure or restart during submission leaves an uncertain result;
inspect the PR before explicitly confirming another attempt. No submission is
retried automatically. Successful refreshes retain selected files and thread
IDs when those entries still exist; head/base changes invalidate publishing.

From the PR list, **n** opens a creation form with title, description, published
head branch, base branch (empty uses the repository default), and draft status.
On a selected PR, **M** opens lifecycle actions: edit title/body/base, mark ready,
convert to draft, request reviewer logins or team slugs, close/reopen, and merge,
squash or rebase. Tab switches form fields, Ctrl-U clears a field, paste accepts
multiline descriptions, and Enter prepares a preview. **y** applies that action.
Creation does not push a branch. Merge previews require a ready PR, GitHub's clean
merge status and an enabled repository merge method. Checks and review blockers
remain visible in the workbench; no administrator bypass is used. Every apply
rechecks origin, head/base revisions and the reviewed metadata; merges also send
the exact head SHA. Transport failures are marked uncertain and never retried.

**Submodules and Git LFS** in the Git palette has three sections (Tab cycles):

- Submodules lists up to 128 registered gitlinks with recorded/current commits
  and nested change status. Enter inspects a nested repository's status/diff;
  **f** reviews fetching its origin, and **u** reviews initialization or checkout
  of the parent's recorded commit. Checkout preserves an undo ref, requires a
  clean child worktree, and refuses overwriting ignored files. Initialization
  requires a missing/empty directory and permits normal network protocols;
  local file/ext transports are disabled. Parent gitlinks are not staged.
- LFS objects lists up to 256 current files and distinguishes pointers,
  checked-out content, and missing local objects. **f** reviews downloading the
  selected committed SHA-256 object from origin (an exact path filter and pinned
  HEAD, with recent-ref fetching disabled); **c** reviews checkout from local storage.
  Checkout refuses locally modified content and preserves the file.
- LFS patterns shows Git LFS's pattern catalog. **n** tracks a pattern and **e**
  untracks one. Changes are generated in an isolated temporary repository and
  the before/after `.gitattributes` contents are reviewed before **y** applies.
  Existing file history is not rewritten or migrated.

All asset actions recheck the reviewed configuration, metadata, index and
submodule positions. Save Code buffers before checkout/attribute changes.
Git LFS is optional; unavailable/failed LFS commands have a visible reason.
Network operations run off the input loop with bounded execution/output.

The Git palette's **Configure repository signing** edits repository-local SSH or
OpenPGP settings: signing key, SSH allowed-signers file, and commit/tag defaults.
Tab changes fields, Enter reviews the configuration, and **y** publishes it.
Configuration uses Git's config lock and an atomic replacement; previous config
bytes stay in a private `glass-signing-history` folder in the Git directory.
Existing keys and agents are used; signing failures remain visible. Normal commits
and rebase reword operations honor the configured commit-signing setting.

**Create release tag** reviews a new annotated unsigned or signed tag, its message
and exact target commit. Existing tag names are refused; publication uses the
ordinary explicit push workflow. **Verify commit or tag** accepts a commit or
annotated tag and shows verified, unsigned, invalid or unverified results with
Git's details. SSH verification needs the configured allowed-signers file; OpenPGP
uses its configured keyring. A failed verification never becomes a verified badge.
In Git History, **Shift-V** verifies the selected commit; returning to history
keeps its result beside that commit. Results record the last verification and are
cached by immutable object ID. Recheck after changing keys or trust files;
changing signing settings clears badges.

**Repository management** in the Git command palette has Branches, Tags,
Remotes and Bisect sections; Tab cycles between them. Use j/k to select and
Enter to inspect a commit/patch or masked remote URLs. **n** opens a creation
form, **e** renames a branch or changes a remote fetch URL, and **d** reviews a
deletion. Tab switches form fields, Ctrl-U clears one, Enter prepares the
specific action, and **y** applies the displayed plan. Branch/tag targets are
resolved to immutable commits. Ref, HEAD, configuration or bisect changes
invalidate a plan. Branch deletion uses Git's merged-only check; deleted
branch/tag objects are retained under `refs/glass/deleted-branches` and
`refs/glass/deleted-tags`. Tags are local lightweight tags; publishing remains
an explicit push. Remote URL credentials are omitted from inspection/preview.

In Bisect, **n** supplies bad and good commits; **g**, **b**, **s** mark the
current test commit good/bad/skipped, and **x** finishes and restores the
original checkout. Each move has a preview and confirmation, requires clean
tracked files and saved Code buffers, and reports Git's result/log. Branch
renames/deletions are unavailable during an active bisect. These controls do
not execute a test command automatically.

**Reflog recovery** in the Git command palette lists the last 200 HEAD
positions. **b** creates a recovery branch at the selected immutable commit
without changing the checkout. **Enter** opens a reset preview with the exact
patch and undo reference. Choose **s** soft (keep index and files), **m** mixed
(keep files), or **h** hard (restore the target), then Enter and **y** to confirm.
Resets require clean tracked files and saved buffers. An unchanged HEAD and
branch are rechecked before apply; hard reset also refuses collisions with
untracked files or Glass state. The original HEAD is retained at the shown
`refs/glass/undo/COMMIT` reference. No remote is changed.

In Git History, **Ctrl-U** opens the remote workbench. It lists remote tracking
branches, the current upstream, and incoming/outgoing commit counts. **Enter**
reviews the selected fetched tip against the current branch using the existing
file and commit comparison panes. **f** fetches the selected remote, **l** pulls
the exact fetched tip with a fast-forward-only merge, **p** pushes the current
branch to the selected destination, and **u** publishes the matching branch and
sets its upstream after a successful push. Each operation requires **y** to
confirm. **r** refreshes local tracking data. Pull requires saved Code buffers
and a clean tracked checkout. Diverged branches must be reviewed and reconciled
first. Push uses the existing protected-branch and remote-destination checks;
it never forces a remote update. A changed HEAD, remote tip, or remote
configuration requires a fresh review. The workbench shows up to 128 branches
across 32 remotes and does not display remote URLs.

For interactive rebase, select an older base commit in Git History and press
**Ctrl-E**. The planner lists up to 32 later commits, oldest first, and excludes
the selected base. Use **j/k** to select rows and **J/K** to reorder them.
Choose **p** pick, **s** squash, **f** fixup, **r** reword, or **d** drop.
Reword opens a single-line message field; **Ctrl-U** clears it and **Enter**
finishes editing. Squash and fixup require a preceding kept commit. Squash
keeps the combined messages; fixup keeps the preceding commit's message.
Press **Enter** to review confirmation, then **Y** to apply. **Esc** cancels.

The planner requires clean tracked files, saved Code buffers, an unchanged
HEAD, and a linear ancestor range. Merge-preserving plans are not supported.
Before applying, Glass preserves the original HEAD at the displayed
`refs/glass/undo/COMMIT` reference. You can inspect that reference or create a
recovery branch from it with Git. No remote is pushed. Conflicts use the normal
rebase recovery view. Continue resumes the remaining plan, including message
changes, and abort restores the pre-rebase checkout.

For line attribution, press **b** on Git or **Ctrl-Shift-B** in Code. In file
history, **Ctrl-B** opens the same blame browser. It annotates the captured
buffer, including unsaved edits. Uncommitted lines have no commit to open.
Use the arrows or **j/k** to select a line. **Enter** opens its commit diff.
**Esc** returns to the same selected line. Press **o** to open the line in Code.
This jump checks that the current text still matches the captured text.
If the source changes, press **r** or **F5** to refresh blame. The browser
loads 1,000 lines per page. Use **[** and **]** to read adjacent pages.
Opening blame from Code preserves its dirty buffer and cursor when you return.

In Git History, press **Ctrl-W**, or **w** in Branches, to open Worktrees.
The list shows the branch, path, change count, conflicts, and lock state.
Press **Enter** to open the selected checkout in another Glass session in
the same terminal. Quit that session to return to the original workspace.

**Selective stash** in the Git palette lists changed files. Space selects files,
**h** opens the focused file's hunks, and Space selects individual hunks there.
Enter reviews the selected paths/hunks and message before **y** creates the stash.
**m** edits the message; **K** toggles keep-index for whole-file stashes. Explicitly
selected untracked files are included; other untracked files stay in place.
When keeping staged changes, stash new files separately from selected files with
staged edits. Glass rejects that mixed selection before changing the repository.
Hunk stashes always keep staged changes and require a tracked text file with no
staged edits of its own. Other files' staged and unstaged edits are preserved.

Tab opens the stash list: **a** reviews apply, **p** reviews pop, and **d** reviews
drop. Apply restores the stash's index state through Git. Pop removes its list
entry only after a successful apply; conflicts retain it and open recovery.
Removed stash objects are retained under `refs/glass/dropped-stashes/OBJECT_ID`.
Previews pin the stash catalog, HEAD, index and working changes. File selections
admit 128 paths and hunk selections 256 hunks; changed selections require review
again. Operations run on the workspace actor.

Press **n** to create a worktree under `.glass/worktrees`. Enter the folder
and branch names, using **Tab** to switch fields. The default creates a new
branch from the listed HEAD commit. **Ctrl-B** selects an existing branch
instead. Press **Enter** to review the request, then confirm it.

Press **d** to remove a clean worktree and keep its branch. Removal checks
the current registration and repository identity before running Git's
ordinary removal. It refuses dirty or locked worktrees, the open checkout,
and worktrees owned by tasks, crews, or experiments. Worktrees containing
a `.glass` directory require preserving that workspace state before
removal. Use **r** to refresh the list after changes.

In Git History, press **Ctrl-S** to open Stashes. Select an entry and press
**Enter** to review its patch, including saved untracked files. Press **a**
and confirm to apply the selected stash and restore its staged changes.
The stash remains available after applying it. Press **n** to stash tracked
changes or **u** to include untracked files. Stashes created in the TUI
leave the project's `.glass` state directory in place. Save or discard
unsaved Code buffers before changing stashes.

In Code, open **Find Source** with **Ctrl-Shift-F**. Enter a pattern, use
**Tab** to set a file or directory scope, and use **Ctrl-R** to toggle regex
matching. Press **Ctrl-T** to enter replacement text and **Enter** to preview
the changed files. Replacement text is literal even when the search uses a
regex. The preview includes unsaved edits from open buffers.

Use the left and right arrows to switch files, the up and down arrows to
scroll the diff, and **h/l** to see long lines. Press **a** to apply the preview
to editor buffers. Apply checks every file against the preview first and
reports stale content before making edits. Save the buffers to write changes
to disk. **Esc** returns to search without applying.

Open **Problems** with **Ctrl-Shift-M** in Code. On a managed language-server
diagnostic, press **a** to list available text quick fixes. Select a fix and
press **Enter** to preview it. A fix that changes only the diagnostic's file
uses the native editor review. Press **Enter** to accept or **n** to reject.
Accepted changes stay in the buffer until you save.
Source jumps wait through temporary workspace contention. Changing the
selection, closing Problems, or removing the problem cancels a pending jump.

Multi-file fixes open **Quick Fix Preview**. Use the left and right arrows
to review each file. Use the up and down arrows to scroll, and **h/l** to see long lines.
Press **a** to apply all reviewed edits to editor buffers. **Esc** returns
to the quick-fix list without applying changes. Save each buffer to write
the result to disk. Existing unsaved edits remain part of the reviewed text.

Quick-fix requests synchronize up to 128 open buffers and 16 MiB of text.
Versioned edits must match each target document's version. Previews support
up to 16 existing project files, 16,384 text edits, and 16 MiB of preview
content. File operations use the resource preview described below. Command execution
remains unsupported in this view. Before applying, Glass checks every file and buffer
against its preview. A changed target prevents the entire buffer update.
Refresh diagnostics before requesting a new fix for changed source. **r**
still reruns the check attached to a build or test failure.

Editor language requests share one per-file route. An explicit
`[editor.languages.LANGUAGE].server` (or extension entry) takes priority, with
`editor.save_actions.server` as the project default. Otherwise Glass matches the
language/server name (`rust`, `python`, `typescript`, `gopls`, `clangd`, and common
server aliases). A single manually started server with a custom name remains
usable. Ambiguous routes and known language mismatches ask for configuration.

Opening a Code document starts its configured `[lsp.NAME]` command on the background
workspace actor when needed. Completion, hover, references, hierarchy, structure,
refactors and save actions use the same route. Each server receives only buffers
routed to it. Failed startup stays visible; Glass does not install servers or
continually restart a failed command. Configure mixed-language projects explicitly:

```toml
[lsp.rust]
command = "rust-analyzer"
[lsp.python]
command = "pyright-langserver"
args = ["--stdio"]

[editor.languages.rust]
server = "rust"
[editor.languages.python]
server = "python"
```

Save actions are opt-in in `glass.toml`:

```toml
[editor.save_actions]
format = true
organize_imports = true
server = "rust"
tab_size = 4
insert_spaces = true

[editor.languages.python]
server = "python"
organize_imports = false
```

Language entries inherit unspecified project defaults; extension keys are also
accepted. With actions enabled, Ctrl-S and the editor exit-save choice run on the
workspace actor: organize imports first, format the result, then atomically save.
Queued typing resumes after completion. The governed editor-save tool uses the same
pipeline. Configure an editor language route, or use a single custom server. Formatter
and import failures leave the original buffer/disk unchanged and show the error.
Save actions accept single-file text edits; command-backed actions, other-file edits,
resource operations and stale document versions require the manual refactor preview.
Formatting options are bounded to tab sizes 1–16. Configuration is loaded with the
project; restart Glass after changing save-action settings.

The Code palette's **Test explorer** shows detected suites, files and individual
cases. Enter expands a suite and collects cases; **d** recollects. Cargo and pytest
use the runner's collection output. Vitest uses its JSON list, while Jest lists
test files and indexes literal test declarations (dynamic declarations remain
available through suite execution). Existing local Node dependencies are required.
Collection runs outside the workspace lock, with a 120-second deadline and bounded
output; Esc cancels collection. Unsupported collectors retain suite execution.

Use **r** to run the selected suite, file or case, **f** to rerun that suite's failed
cases, **o** to inspect run output, and **x** to cancel an active run. **/** filters
the tree and Tab toggles failed cases. Per-case runs display their latest status;
suite runs keep suite-level output rather than inferring case outcomes. Enter on a
case opens its source when the collector found an unambiguous location. Changed
source requires recollection before case execution or source navigation. Save dirty
Code buffers before running tests. File/failure queues admit 64 cases; run the whole
suite for larger batches. Collection displays at most 4096 cases.

**Test coverage** in the Code palette imports LCOV or Cobertura XML from a project
path. The test explorer's **c** opens the same view and its file rows show imported
coverage totals. Enter on a coverage file opens its first uncovered line. **i**
chooses another report, **r** reloads it, and **v** toggles source annotations.
Uncovered lines have a gutter highlight and an inline note. Changing the buffer
hides that file's annotations until its text matches the imported source snapshot.
Coverage reflects the report supplied by the test runner; rerun tests and reimport
after editing. Reports are not generated or executed during import.

Reports are bounded to 8 MiB, 1024 project source files, 100,000 lines per file and
16 MiB of source text. Source paths and Cobertura source roots stay inside the
project; XML DTDs are rejected. Coverage summaries remain available for inspection
while annotations are hidden.

**Symbol outline** opens the current document's symbols and keeps an outline beside
the active editor when its pane is at least 90 columns wide. Narrow panes use a
focusable overlay. Enter jumps to the selected symbol; Esc returns to editing while
the wide outline remains visible. **Hide symbol outline** restores the code space.
**Refresh semantic colors** refreshes symbols, folding ranges and semantic tokens
advertised by the language server. Choose the server in the editor language settings
above, or use the shared automatic route. Servers without a feature retain syntax colors
and the ordinary editor view.

**Toggle code fold** collapses the block starting at the caret; **Fold all blocks**
and **Unfold all blocks** act on the document. Collapsed headers show the hidden
line count, and source line numbers stay unchanged. Moving the caret into a hidden
block reveals that block. These features use the current unsaved buffer, refresh
after editing settles, and discard stale results. They never rewrite source text.
Semantic token positions use the server's UTF-16 ranges and legend; invalid,
overlapping or oversized token responses fall back to syntax colors. Structure
collection admits 2 MiB of source, 512 symbols, 4096 folds and 65,536 tokens.

The Code palette provides **Attach debugger to process**, **Restart debug session**
and **Run to cursor**. Attach lists processes owned by the current user on Linux;
**/** filters by PID/name and Tab chooses a configured DAP profile. A numeric filter
also looks up that exact PID, including processes outside the bounded list. Enter
reviews the exact process before **y** attaches. Process start identity is checked again so
an exited process or reused PID cannot redirect an old selection. An optional
`[dap.NAME.attach]` table supplies adapter-specific attach arguments; Glass sets
the selected `processId` and uses the usual breakpoint/configuration handshake.
Attach sessions support the same source following and inspection as launch profiles.
On Unix, adapters run in a separate session from the Glass controlling terminal.
Their launchers and debuggees cannot take keyboard ownership from the TUI; adapter
communication still uses pipes or its configured loopback TCP transport.

Restart reviews the selected adapter and requires its advertised restart support.
Run to cursor requires a saved Code line and a stopped profile. It installs a
verified temporary breakpoint, continues that stopped thread, and restores the
original source breakpoint set at the next stop, including an earlier breakpoint.
Neither action changes saved breakpoint settings. Adapter/stop/source changes
invalidate a pending action. Existing adapter errors remain visible. Action previews show their own confirm/cancel
hints rather than process-picker controls.

**Debug console** opens an interactive console for a stopped debug profile. It
uses the inspector's selected frame, or the stopped thread's top frame. Enter
evaluates the expression in DAP's `repl` context; Up/Down recall session history,
and PgUp/PgDn scroll output. Tab opens locals. In locals, Enter expands a value,
Backspace returns to its parent, **o** opens the latest evaluation's children,
and **[ / ]** changes stack frames. The inspector's **c** also opens this console.

Use **e** on a local to edit its value. Enter reviews the old/new values and **y**
applies the change through `setVariable`, or `setExpression` when supported and an
evaluable name is available. Read-only values cannot be changed. Glass rechecks the
adapter process, stop sequence, thread, frame and current variable value before
assignment. A resumed or changed stop clears old previews. Evaluations and accepted
assignments can change program state; failed or uncertain requests are never retried
automatically. Console history lasts for the TUI session, with 64 expressions,
128 transcript entries and 64 KiB of output. Inputs admit 4096 bytes, variable pages
64 values, and nesting 16 levels.

The Code command `lsp format SERVER PATH` sends the current buffer contents,
including unsaved edits, to the language server. Returned UTF-16 ranges are
translated against that captured buffer into an exact-base editor proposal. It
opens the diff for review without changing the buffer or disk. The user accepts
or rejects the proposal through the existing editor-review commands; edits
with invalid, overlapping, or surrogate-splitting ranges fail closed.

The command `lsp range-format SERVER` uses the selected range in the focused
Code buffer and also sends the unsaved buffer contents. Its returned edits use
the same exact-base diff and explicit acceptance flow.

Code's Debug Actions menu also provides **t** for persistent conditional and
hit-count breakpoints and **w** for saved watch expressions evaluated in the
selected stopped frame. The [debugger guide](../debugger.md) documents editing,
frame refresh, adapter support, and persistence.

**Find references**, **Find implementations**, and **Go to definition** open
selectable, filterable source results. **Enter** opens the exact location,
including UTF-16 columns, while preserving dirty buffers. Targets outside the
workspace are excluded. Changed source or target content requires a refresh.
**Code locations** reopens the previous list and keeps its selection and query.
**Hover documentation** renders language-server prose and code without a raw
JSON envelope. Normal-mode hover and reference keys use these same views.

Workspace edits with file operations open a **resource preview**. It simulates
ordered create, rename, delete, and text edits before touching files. **a** writes
all reviewed text and file operations to disk, unlike text-only previews that
update buffers. Existing destinations, directories, symlinks, paths outside the
workspace, and Glass/Git state paths are refused. Renamed open buffers keep their
reviewed unsaved text and follow their new paths. Stale files or buffers prevent
apply. Requests are bounded to 64 operations, 32 paths, and 16 MiB of captured text.
Original disk text and unsaved buffers are retained in a private resource-recovery
receipt under `.glass/resource-recovery/ID`. A failed installation rolls files
back; if an external edit prevents restoration, the receipt remains available.

In Code, **Complete code** in the command palette opens a filterable LSP
candidate list. Arrow keys select a candidate and its documentation. **Enter**
applies its text edit and additional edits to the captured buffer; a changed
buffer or disk file requires a fresh request. Snippets support numbered fields,
defaults, choices, and a final stop. **Tab/Shift-Tab** visits fields while keeping
edits inside the current field. Editing outside a field ends the snippet.
Mirrored fields, variables, nested defaults and supported transforms expand
locally. Malformed snippets and unsupported regex syntax produce an explicit
message before insertion. **Signature help** opens the
current call signature and documentation. **PageUp/PageDown** scrolls details.
These requests synchronize unsaved buffers and use UTF-16 source positions.

Use **Refactor selected code** from the Code command palette, or run
`lsp actions [SERVER]`, to request actions for the current selection or cursor.
A single running server is chosen automatically. The picker includes text-based
extract, inline, rewrite, organize-imports, and fix-all actions offered by that
server. Glass syncs unsaved open buffers and converts the selection to UTF-16
coordinates. Supported lazy actions are resolved before review. Disabled,
command-backed, and stale versioned actions are excluded. **Enter** opens a
multi-file preview, **Left/Right** visits every file, and **a** applies the
reviewed edits to buffers. Save buffers to write them to disk. The same path,
size, overlap, and stale-source checks used for rename apply to these actions.
The picker supports 16 actions and previews up to 16 files per action. File
create, rename, and delete operations use a resource preview with a recovery receipt.

The Code command `lsp rename SERVER PATH LINE CHARACTER NAME` opens one
**Rename Preview** for the returned text edits. Use the left and right arrows
to review affected files. Press **a** to apply the entire preview to buffers,
or **Esc** to cancel. Save each buffer to write its changes to disk. The request
synchronizes open unsaved buffers, bounded to 128 documents and 16 MiB.
The preview supports 16 existing project files and 16,384 edits. Glass checks
request revisions and captured contents before previewing and rechecks every
target before applying any edits. Resource creation, renaming, and deletion
use the same reviewed resource transaction. A stale target requires a new rename request.

`/` at an empty composer opens a live catalogue: GC entries come from the
selected Core session and Glass entries describe workspace actions. The menu
labels the owner of each command. Up/Down filters and selects, Tab completes,
Enter runs a runtime-safe command inside Glass; commands without an in-Glass
control are marked unavailable, and Esc returns to the unchanged composer.
Typing a slash after other draft text remains literal text; paths and messages
are not parsed as commands. The catalogue is available before the first prompt
by initializing a Core session without sending provider input. Glass workspace
actions remain available through `Ctrl-K` and in the slash catalogue while
Core's command discovery is loading; Core's catalogue stays owned by the
selected GC session.

Esc closes one visible popup and returns focus to its invoking surface. Agent
stays ready and preserves its draft when Escape is pressed; `Ctrl-L` opens a
temporary composer on another surface, and Escape there restores that surface.
Help, pickers, and command menus show their active key hints beside their content.
Compact and phone layouts keep the same primary surface order, composer, and
command semantics; layout changes only rearrange regions. The Browser surface
identifies the connected browser backend and offers a clear connect, return, or
recovery action for its current state. Git review and terminal controls remain
scoped to their surfaces, and neither steals composer focus while the Agent
surface is selected. Tasks, Debug, and service/settings routes remain available
as contextual Glass actions from `/`; they are no longer persistent primary
tabs. Their underlying workspace records are preserved.

One active-overlay resolver owns keyboard, mouse, and terminal-overlay
precedence. From highest priority to lowest it selects quit confirmation,
editor exit prompt, native browser JavaScript dialog, help, command-center menu,
browser target picker, file picker, session picker, mutation confirmation,
full-screen editor, composer dock, Glass command palette, and
browser recovery. Recovery is the lowest-priority overlay
so it cannot replace an already active modal or editor. If no modal is active,
ordinary surface input owns the event, including Git workbench keys. Ctrl-C
remains a global quit request after the unsaved-editor prompt and before
ordinary overlay dispatch. A picker or modal consumes its input; clicks and
wheel events cannot reach the covered surface. The command-center menu accepts
pointer selection, and help accepts its documented wheel scrolling. `Esc`
closes the active modal/overlay; it does not cancel a running worker job. Git
keys stay live while a diff is open, but they do not trap confirm or palette
input. Agent remains the one surface with continuous text focus; navigation
keys switch surfaces without treating digits or ordinary letters as routes.

A browser crash snapshot or qualifying browser tool failure installs an
explicit recovery offer without changing the selected surface or closing its
pickers. The recovery offer waits behind any active overlay, including Help,
Quit, and the full-screen editor; it becomes active after that overlay closes.
Dismissal clears only the offer and pending browser navigation, leaving the
original surface and other UI state intact. The status line identifies that
browser recovery is available while the offer is pending. Installing recovery
invalidates the last browser frame revision so a delayed Herdr connection
cannot claim stale pixels as current. Herdr failure still disables and
reconciles its runtime, while keeping the recovery status visible.

The full-screen editor owns key input while `code_edit_mode` is active unless
the composer dock is open; then the composer owns key input and the editor stays
visible behind it. The editor exit prompt always takes precedence over both.

The same resolver selects the overlay drawn above the surface and provides the
terminal redraw mask. Opening or closing the file picker or session picker
therefore clears and redraws terminal-native browser pixels just like other
modal transitions. A hidden lower-priority overlay does not receive keyboard,
mouse, paste, or surface input while a higher-priority overlay is active.

| Input | Route and behavior |
|---|---|
| `Alt-1`…`Alt-5` | direct primary surface selection (Agent, Code, Browser, Terminal, Git); clicking the surface tabs remains available |
| `Ctrl-Tab` / `Ctrl-Shift-Tab` | next/previous primary surface, including while Agent composer is ready |
| `Tab` / `Shift-Tab` | next/previous surface outside a text composer; in Agent composer, Tab completes a mention or the slash menu selection |
| `c` / `v` / `g` (outside Agent) | mnemonic aliases for Code / Browser / Git when the current surface has not claimed the key; digits remain ordinary text |
| `/` host actions `Open task tracking`, `Open debugger`, `Open services and settings` | open the contextual Tasks, Debug, or advanced services surface without keeping each in the primary tab strip |
| Left/Right outside a text editor/composer | previous/next surface (unless Alt-modified browser history) |
| Up/Down, `j`/`k` | focused list movement; otherwise the current surface scrolls |
| PageUp/PageDown, Home/End | Agent transcript viewport when Agent is active; otherwise surface scroll/page or bounds |
| `a` outside Agent | open the current surface command center |
| `/` in the Agent composer | open the dynamic Core command catalogue; search Glass actions with `glass` |
| `Ctrl-K` / `Ctrl-Shift-P` | open the Glass workspace action palette outside a composer |
| `Ctrl-L` | open the shared composer dock on the current non-Agent surface |
| `Ctrl-P` | open the file picker outside a composer; in Agent composer it navigates prompt history |
| `Ctrl-K` / `Ctrl-Shift-P` | open the Glass action palette outside a composer |
| `Ctrl-G` | jump to Browser while keeping the composer dock open |
| `Ctrl-Shift-T` on Agent | open the project conversation picker; Enter selects a thread without dispatching a prompt, Esc returns to the current conversation |
| `Ctrl-F` / `Ctrl-R` / `Ctrl-E` / `Ctrl-O` on Agent | fork / rewind / edit last user message / expand or collapse transcript; plain letters remain composer text |
| `Ctrl-Shift-A` | open Attention Inbox for reviewable Core failures and other actionable events |
| `?` | help; `j`/`k`, PageUp/PageDown and Home/End scroll; `?`/Esc closes |
| `Enter` on Agent | submit the ready composer; empty input stays in the conversation |
| `Enter` on Code | open the selected file for full-screen edit; preview queues if the workspace is busy |
| `Ctrl-L` on Code | open the composer with the viewed file/range attached as removable context |
| `Ctrl-Shift-A` on Code | attach the focused buffer or selected range to the Code composer |
| `Ctrl-Shift-X` in the Code composer | remove or restore the selected Code context chip |
| `[` / `]` | cycle Agent session or Code buffer |
| `l` on Git | open History. In Branches, `b` sets the base and `v` reviews the selected target |
| `T` on Browser | queue browser target picker; Browser Enter activates selected semantic entity |
| `Alt-Left` / `Alt-Right` on Browser | guarded browser Back/Forward |
| `Ctrl-R` on Browser | guarded browser reload |
| `Enter` on a JavaScript alert | acknowledge and resume the suspended page script |
| `Y` / Enter on confirm; `N` / Esc | accept or dismiss the pending JavaScript confirm |
| Enter / Esc on prompt | submit the edited response or dismiss with `null` |
| printable keys, arrows, Backspace on prompt | edit the focused prompt response |
| `d` / Git enter | queue selected/full diff in the worker; opening Git loads the selected file |
| Space on Git | stage or unstage the selected file |
| `c` on Git | open `git commit` in the palette |
| `s` on Terminal | queue the project-detected development suite |
| `Y`/Enter or `N`/Esc | accept or dismiss a pending human-initiated mutation confirmation |
| `Ctrl-C` | open Glass quit confirmation, including from the editor; confirmed quit restores terminal |
| `Esc` | close current modal, palette, diff, recovery, or return INSERT→NORMAL then leave a clean editor |
| mouse left-click | select a navigation tab or the dock; double-click opens; right-click/long-press opens actions; wheel scrolls |
| paste/focus/resize | accepted while terminal modes are enabled; focus loss closes browser overlays |

Pointer hit testing uses the same responsive shell and panel rectangles as
rendering. It selects only visible rows in the Code file list, Git change list,
Terminal process list, Debug session list, and Browser inspector entity list.
Navigation and dock hits follow their rendered content area, including the
composer's dynamic footer height. Panel borders, summary/diff/log panes, unused
list rows, empty collections, and wrapped or otherwise ambiguous text do not
produce item selections.
More-route hits use the rendered route panel's padded content rectangle and
the same scroll offset as its visible route rows. When the full-screen Code
editor stays visible behind Composer, its four-row minimum dock is shared with
pointer hit testing.

The command center lists actions for the current surface plus Search commands and
Quit. Search accepts a typed route, including expert commands such as
`help`/`quit`; action placeholders are prefilled without `NAME`, `PATH`, or
other argument tokens. Complete typed commands and their arguments retain their
route semantics; partial queries resolve through the filtered action list.
Palette selection, keyboard menu activation, and pointer menu activation use
the same action availability, prefill, execution, and status path. Browser
action commands are delegated to the embedded browser workspace and preserve
its revision checks.

### Native browser JavaScript dialog overlay

The Browser surface starts the native browser with modal dialogs enabled; explicit
`browser start --attach` remains a Chromium/CDP session without native dialog
control. Native starts omit Chromium-only `headed` and `chromePath` settings. A
cloneable `BrowserService` control handle is retained by the TUI separately
from the shared workspace lock and polls the exact pending dialog while the
page operation remains suspended. This keeps the TUI responsive while the
`SnapshotWorker` is waiting for navigation; resolving a prompt does not replay
the page script or issue a second navigation.

```text
┌──────────────── Glass Dev · Browser ───────────────┐
│ Browser page / semantic view (temporarily covered) │
│                                                    │
│       ┌──────── JavaScript confirm ─────────┐      │
│       │ Continue to the next step?           │      │
│       │ https://example.test/checkout        │      │
│       │                                      │      │
│       │ [Y / Enter] Continue   [N / Esc] No  │      │
│       └──────────────────────────────────────┘      │
│                                                    │
├────────────────────────────────────────────────────┤
│ Page script paused · browser operation in progress │
└────────────────────────────────────────────────────┘
```

The overlay is centered over the current Glass Dev frame, clears any live
Kitty browser pixels beneath it, takes exclusive key focus, and ignores mouse
actions until resolved. Desktop and
Compact layouts show the dialog kind, message, redacted source URL, and both
choices in one card. Phone/narrow layouts use the available width, wrap message
and URL, and put key hints on separate lines. URL query strings and fragments
are omitted. The underlying page and navigation status remain intact behind
the overlay.

| Input | Dialog | Behavior |
|---|---|---|
| `Enter` | alert | acknowledge the alert and resume its page script |
| `Enter` or `Y` | confirm | accept; page `confirm()` returns `true` |
| `Esc` or `N` | confirm | dismiss; page `confirm()` returns `false` |
| `Enter` | prompt | accept the visible response text |
| `Esc` | prompt | dismiss; page `prompt()` returns `null` |
| printable key / Backspace / Delete / Left / Right / Home / End | prompt | edit the response; initial value is the page's default text and is limited to 256 UTF-8 bytes |
| `Ctrl-C` | any dialog | enter Glass quit confirmation; confirming quit dismisses an open dialog before cleanup |
| mouse | any dialog | ignored; it cannot activate or mutate the covered page |

Opening a dialog transfers focus to its controls. A new dialog identity resets
the prompt editor to that prompt's default value; repeated polling of the same
identity preserves edits and errors. A stale response is rejected and shown
in the card without releasing a different dialog. When the page or session
closes the dialog externally, the overlay disappears on the next poll. A
resize or focus-loss event does not silently dismiss the page dialog.

### Glass action palette

The `Ctrl-K` palette routes workspace actions to Glass integrations. The `/`
catalogue combines those host actions with commands discovered from the
selected Core session, labels each owner, and sends Core commands to GC. Core
login, model configuration, native coding tools, and permission decisions stay
with Glass Core. The shared composer sends conversation prompts to that active
Core session; Glass does not create a parallel agent command catalogue.

## First launch and agent composer

On construction Glass opens directly into the workspace and begins loading
Core connectivity and workspace projections. Glass Core is the sole resident
engine and owns agent work, provider/session/context behavior, turn lifecycle,
native coding tools, and permissions. Glass routes human input, projects Core
events, and supplies host integrations.
See the [Glass Core resident harness guide](../glass-core-harness.md) for
provider setup and readiness.

The shared composer dock is a local draft with a character cursor. `Ctrl-L`
opens it on any surface. `i`, Enter on the Agent surface, or typing a
non-digit Agent character also opens it. `Ctrl-Shift-T` opens the project
conversation picker; selecting a row switches to that thread without sending a
prompt, and Esc leaves the selected conversation unchanged. A thread assigned
to a project
task displays its agent role, task title, and task ID so concurrent tasks with
the same role remain distinguishable; manually spawned or currently unassigned
agents keep their role label. `Enter` submits immediately and keeps the
composer open; submitted text is rendered optimistically, while the worker/event stream appends
assistant deltas and tool activity. Glass maps its selected thread's typed
entries and stable tool-call metadata into the shared `glass-tui::Transcript`.
That controller owns cached wrapping, follow-tail and scroll anchoring, and
builds only the requested viewport lines; shared Markdown spans and tool-card
rendering remain intact. The event cursor, selected agent, and pending-message
signature gate replacement of the shared transcript, and the no-pending path
borrows cached entries instead of cloning the history each frame. Glass keeps
project-thread and draft identity, selection, and host-action metadata. There
is no Glass-owned agent approval state or prompt. Core Live and the Glass event
adapter both feed the shared typed conversation reducer for turn boundaries,
assistant streaming, reasoning, tool lifecycle, and exact call-ID association.
The reducer keeps host identity and policy metadata outside its shared
entries. Glass also uses the shared composer editor while retaining its draft
persistence and host-specific key routing. It sends human text unchanged and
does not attach active-file or generic workspace context implicitly. Explicit
verification requests may carry the bounded browser evidence they require. The
resident harness is the host adapter for the Core runtime; this UI adapter does
not start another terminal or provider
process. `glass-tui` owns the conversation reducer, cached layout, and
transcript viewport behavior, while Glass keeps project navigation, session
identity, and the governed event protocol.
Glass's existing `agent models` and `agent model` actions forward discovery
and model changes to `models/list` and `session/configure` for the selected
Core session. Core remains the authority for provider configuration and model
validation; Glass sends only the requested provider/model selection and does
not collect credentials or endpoint settings. Provider login stays in Core's
setup flow because it owns authentication. The standalone Core terminal's
session navigation and turn keys also remain Core-specific: Glass routes
abort, steer, follow-up, and queued sends through the selected project agent
and its resident session, preserving Glass thread IDs and send-attempt
tracking. The shared crate supplies the conversation presentation and reducer,
not a second command loop or terminal process.
`Ctrl-D` toggles steer mode for an active
turn; `Ctrl-X` aborts the selected agent. `Ctrl-A/E/U/W` move to start/end,
clear, or delete a word; Left/Right and Backspace edit the draft. Bracketed
paste is inserted as one bounded edit. A send is a governed background request
and never executes from the input loop. If another job is active, the draft is
retained and the send waits; a failed transport marks the pending message
failed and restores its draft for edit-and-retry. Each live resident AgentId
has its own transcript, draft, and UTF-8 byte cursor; switching threads restores
the matching context, and late send results remain attached to their submitting
thread without changing the selected thread's focus or draft. AgentId remains
process-local. Aborting a running Core turn sends `turn/cancel` and keeps the
runtime alive until Core emits a cancelled settlement and the original prompt's
correlated response. That response settles the send attempt before Glass stops
the worker. Cancellation and explicit completion use bounded command delivery
and shutdown waits while continuing to drain reliable worker events; this keeps
a full event queue from blocking the worker before its terminal event. If the
runtime cannot confirm cancellation within ten seconds, or a worker does not
stop within the shutdown grace period, Glass records unresolved attempts as
uncertain; it does not claim those attempts settled or replay them. If a worker
cannot stop within the shutdown grace period, Glass also records the run as
recovery-pending. Registry shutdown drains events until its bounded deadline,
then detaches any worker that remains blocked after persisting the recovery
state. On Unix Glass saves each selected
thread's bounded composer text
and UTF-8 byte cursor with its durable ThreadId in the private
`.glass/threads/registry.json` ledger, restoring them after restart even when
AgentId changes. The aggregate draft data is bounded with the registry. On
Unix, draft reads and writes use a coalescing background worker, so agent
switches enqueue the outgoing draft without waiting on registry locks or fsync;
only explicit quit waits for a bounded flush. A failed enqueue or known write
failure keeps the current draft selected, and quit requires an explicit discard
confirmation. Windows drafts remain process-local because the ledger inherits workspace ACLs
and Glass does not claim private draft durability there. Reopened entries with Core
session references are labelled `recovery pending`, while work queued or
stopped before initialization is `unavailable`. Both reject sends. This
checkpoint does not reattach to Core, replay prompts, or persist transcripts.
Durable editable follow-up queues, with explicit run destinations and no
automatic restart replay, are tracked in the
[follow-up queue task](../plan/tasks/issue63-durable-followup-queue-001.md).
On Unix, each submitted prompt, follow-up, or steer also has a durable send
attempt tied to its engine request ID. Exact engine responses settle or fail
that attempt; run-level waiting or settled events cannot settle an ambiguous
message. Unresolved attempts reopen as uncertain and link from the attention
inbox to their owning thread. These message records remain process-local on
Windows while the project ledger inherits workspace ACLs. To resume the exact
Core session, select its thread and choose Resume conversation from `/`, then
confirm the recovery. Select the uncertain attempt from the inbox and choose
Retry failed or uncertain message from `/`. Glass verifies the same thread
still owns an uncertain attempt
and that its current run can accept the saved mode, then asks for explicit
confirmation because Core may already have accepted the original. Confirming
resends the stored text with the original client message ID and records a new
attempt ID against the current run. Cancel leaves the uncertain attempt intact;
neither inbox navigation nor opening the retry prompt sends anything. See the
[send-attempt recovery task](../plan/tasks/issue64-send-attempt-recovery-001.md).

For Core durable tasks, finalization writes buffered transcript records, the
terminal task state, and the live-task projection in one journal commit. A
successful finish then flushes any delayed transcript deltas to the runtime
event stream. An interrupted finish leaves the task pending and preserves its
partial response as recovery data; it does not leave a stale `settling` state.
If the journal commit fails, Core returns an error and does not claim a terminal
task state. Glass keeps the send attempt unresolved until the correlated runtime
response or its recovery policy resolves it.

Workspace-local todos
(`glass.todo.*`) persist at `.glass/todos/session.json` and form the Agent
checklist shown on Agent and Tasks; they are not the overnight task DAG.

The resident agent's work, turn lifecycle, native coding tools, and permission
decisions belong to Glass Core. Glass routes human input and mirrors Core's
selected-session events; it does not infer agent approval from a waiting state
or add an agent approval prompt. Core-authorized `glass.*` requests execute in
the workspace router with actor, path, resource identity, revision, lease, and
conflict validation. Glass does not ask for a second per-call confirmation.
Human-initiated workspace operations keep their existing explicit
confirmation behavior.

## Code projection and editor

Code navigation and full-screen editing are separate modes. Code shows a
bounded file list, syntax-aware source preview, review summary and diagnostics.
Selecting a file opens/refreshes a shared `EditorBuffer`; the full-screen editor
projects the same buffer, actor, dirty bit, cursor and selection. Comments are
anchored to line ranges; proposals carry base hash/revision and can become
accepted, rejected, or stale; checkpoints are named project-scoped persisted snapshots that restore in-memory buffers without writing disk. Restore advances the project revision once and records undo state for already-open buffers. It recalculates dirty state from each original hash. It moves invalid cursors to the end of restored content and clears invalid selections. `Alt-A`
prepares the focused buffer and current cursor/selection for an Agent prompt;
the attachment includes unsaved text and is bounded, with the agent able to
request the remainder through file tools.

Editor collaboration actions are command-palette routes on the Code surface:
`editor comment-selection TEXT` (or `editor comment PATH START END TEXT`),
`editor comment-resolve ID`, `editor replace-selection TEXT`,
`editor propose PATH SUMMARY TEXT`, `editor proposals`,
`editor accept ID`/`editor reject ID`, `editor checkpoint NAME`,
`editor checkpoints`, and `editor restore CHECKPOINT_ID`. Mutating routes are
queued through the same governed confirmation and revision context as agent
tools; read routes refresh the Code projection. A proposal whose base hash or
revision no longer matches is stale rather than silently applied.

```text
source buffer (one-based line/column)
        │ shared projection
        ├── Code preview + files/review/LSP
        └── full-screen editor
             │
             ├── cursor + optional anchored selection
             ├── dirty/save/undo/redo
             └── scroll (line + column)
```

`Ctrl-S` saves; `Ctrl-Z`/`Ctrl-Y` undo/redo; arrows move and Shift+arrows
extend the selection; `Ctrl-O` opens the symbol picker; Enter inserts a newline
and Backspace deletes. `Alt-W`
toggles soft-wrap. No-wrap is the default: source columns are preserved and
horizontal scroll follows the cursor. Soft-wrap reflows each source line to the
editor inner width, repeats a blank gutter on continuation rows, maps the
one-based cursor to its visual row/column, and disables horizontal scrolling.
Changing modes resets scroll and re-runs cursor visibility. Cursor visibility
is kept synchronized after edits, movement, resize, projection refresh and
selection changes.

The TUI reconciles only open editor paths on a bounded 500 ms interval. Clean
buffers adopt changed contents and clamp cursor/selection to valid positions.
Dirty buffers keep their text and show an external-change affordance. Use
`editor compare` from the `Ctrl-K` palette for a bounded unified diff view,
`editor reload` to accept disk content, or `editor keep-local` to rebase local
text before saving. A deleted
path remains a conflict; reload reports the missing file, while keep-local
allows an explicit save to recreate it. Filesystem observations have unknown
actor attribution. Saves compare the target file identity at the replacement
boundary, independent of unrelated project revision changes. This optimistic
check rejects a mismatch observed at that boundary; it does not lock out a
non-cooperating writer after the check.

The full-screen editor reads through a cached projection while a workspace
refresh holds the shared workspace lock. This keeps the last visible buffer on
screen instead of replacing it with an empty view. If an edit arrives while
the workspace is busy, Glass queues key and paste events in order and applies
them after the lock is available. The queue is bounded; while it waits, the
status line reports the pending input. This keeps terminal input responsive
without writing to a stale buffer.

### Native editor physics and proof

The full-screen editor has `Normal`, `Insert`, `Select`, and `Agent` modes;
new buffers start in `Insert`. Normal mode supplies `hjkl`, word and line
motions, `%`, `gg`/`G`, find/till motions, operators (`d`, `c`, `y`), and
structural textobjects. An incremental tree-sitter cache supplies supported
function, class, pair, argument, parameter, field, string, and comment ranges;
lexical word/pair selection remains the fallback when parsing is unavailable.
`gm`/`gn` can add matching structural selections.

The editor can show a local or configured resident-agent fill-in-the-middle ghost.
`Tab` accepts the full ghost and `Ctrl-Right` accepts its next word; acceptance
advances to the next incomplete site when one exists. Agent pair-apply streams
a bounded proposal over the buffer: `Enter` accepts, `n` rejects, `Esc` yields,
and typing yields back to Insert. Hunk navigation uses `[`/`]`; `Enter` accepts
the selected hunk and `n` rejects it.

Resident LSP hover (`K`), definition (`gd`), references (`gr`), symbols (`o`),
and inlay hints stay attached to the focused buffer. Gutter marks distinguish
LSP diagnostics, Git hunks, Agent carets, source-page links, proof results, and
open comments. A composer request containing a supported prove/verify/expect
clause attaches a browser predicate to `glass.agent.send`; the resulting live
`glass.browser.verify` evidence drives the proof card and gutter mark. Text
that merely contains those words is not proof until the browser result passes.

The editor starts in INSERT. `Esc` returns to NORMAL. `Esc` from NORMAL on a
clean buffer leaves the editor. An unsaved buffer offers `S` save and leave,
`D` discard and leave, `Q` discard and quit Glass, or Esc stay. Save/discard
errors remain in the prompt with retry guidance. `Ctrl-C` does not take the
editor-exit path when editor input is active; it opens Glass quit confirmation.
If the unsaved-exit prompt is already open, its save/discard/stay choices retain
priority.

## Browser visual plane and dev-suite actions

Browser embeds the canonical browser workspace with adapter kind
`EmbeddedDevelopment`; standalone Browser TUI uses `Standalone` and must not be
mixed with this surface. The Browser visual plane keeps semantic inspection live
while optional pixels are displayed. The `/` Browser actions and `Ctrl-K`
routes `browser start`, `browser navigate URL`, `browser observe`, and
`browser targets` go through `SnapshotWorker` tool requests. Target selection and actions carry the
expected browser revision; stale references fail closed and require a fresh
observation. Browser start failures expose a recovery sheet: attach a compatible
endpoint, launch an isolated automatic port, retry the preferred port (where
applicable), or dismiss. The recovery offer preserves the current TUI surface
and waits below existing overlays; dismissing it restores that same surface.
Project and agent state survive browser recovery.

`browser view` from typed palette input, the Browser action menu, or a selected
palette action toggles live presentation through one queued runtime request;
pointer menu activation uses the same menu action path. There is no standalone
`v` toggle in the Glass Dev reducer (`v` selects Browser in wide navigation). The
selected path is Herdr, Kitty, or bounded ANSI when available and allowed,
otherwise Semantic-only with a visible reason. In Browser, ANSI frames use a
bounded `AnsiPane`; Herdr uses its latest-frame queue; Kitty writes native
graphics after Ratatui and clears/repositions on geometry change. Live capture
is off by default unless CLI live mode is On/Auto, and an unavailable path
clears the toggle instead of claiming success. Agent-watch activation and
asynchronous screenshot failures are reconciled against the visual runtime so
the advertised workspace presentation stays aligned. ANSI screenshot results
that arrive after live view stops are discarded, preserving the semantic-only
presentation. A terminal Herdr `Failed` or `Stopped` event discards the dead
worker and records a persistent semantic-only reason; that runtime cannot
restart the stream, so a new TUI runtime is required to retry it. Visual
requests are coalesced and do not block key handling.

Live browser screenshot scheduling and result application use the same
rendered Browser visual-pane geometry, including the Workflow footer bounds. ANSI
pixels and Kitty frames use the same one-cell border inset within that visual
panel. The pane remains available under Composer;
an occluding overlay, another surface, or an empty pane pauses capture. A
capture that was in flight when the pane became hidden is discarded even if
the pane returns before the result arrives. Hiding clears the cached ANSI frame
and current frame revision, marks the presentation paused, and keeps the live
toggle enabled. Returning to the pane marks it as resuming until a fresh frame
arrives. An explicit live-view toggle off also clears cached frame state and
discards its in-flight capture before a later re-enable. A delayed Herdr
connection event cannot mark the pane ready until its frame revision matches
the current browser revision. The presentation-path field continues to name the selected backend;
the paused reason and absent frame revision indicate that no current frame is
being presented. The panel title and reason show paused/resuming state while
unrelated global status messages remain intact. Capture dimensions follow the
rendered pane bounds.

Terminal process actions are governed and bounded: `s` queues the detected
project dev command, while palette routes can start a custom command, inspect
logs, stop/restart/remove, resize, send input, report health, and list detected
ports. Process rows distinguish starting/healthy/exited/stopped/failed; output
and URLs are bounded. Tasks, Git mutations, browser actions, editor proposals,
and agent tools retain exact authorization, generation, and project-revision
context; confirmations are one-use and denial is explicit.

## Rendering states and cleanup

Every surface preserves its prior projection while loading or busy and exposes
an actionable status. Empty means no data (not a hidden error); errors retain
previous data when safe and show recovery text; constrained terminals retain
header/footer and truncate panel content. Browser additionally distinguishes
Detached, Starting, Connected, Recovering, and Failed browser connection phases,
plus semantic-only and live presentation. Agent distinguishes setup, drafting,
sending, tool-running, waiting, failed-send and settled conversation states.
Git diff loading is visibly `Loading Git diff…`; browser observation and live
screenshots are similarly marked pending.

`TerminalGuard` enables raw mode, alternate screen, mouse capture, focus
reporting, and bracketed paste. Its Drop path disables all of them, leaves the
alternate screen, and shows the cursor. The same cleanup is used after normal
quit, confirmed Ctrl-C quit, startup failure, and external-harness handoff;
external harnesses suspend these modes, run in the real terminal, then clear and
redraw on resume. Kitty graphics receive an explicit clear on shutdown or pane
change. Cleanup never destroys the shared project/workspace state.

## Source of truth

The implementation contracts are in
[`tui/state.rs`](../../crates/glass-dev/src/tui/state.rs),
[`tui/mod.rs`](../../crates/glass-dev/src/tui/mod.rs),
[`tui/render.rs`](../../crates/glass-dev/src/tui/render.rs),
[`tui/snapshot.rs`](../../crates/glass-dev/src/tui/snapshot.rs),
[`tui/file_view.rs`](../../crates/glass-dev/src/tui/file_view.rs),
[`tui/editor.rs`](../../crates/glass-dev/src/tui/editor.rs),
[`tui/parse.rs`](../../crates/glass-dev/src/tui/parse.rs),
[`fim.rs`](../../crates/glass-dev/src/fim.rs), and
[`development/editor.rs`](../../crates/glass-dev/src/development/editor.rs).
The shared browser contract is
[`browser_workspace/mod.rs`](../../crates/glass-browser/src/browser_workspace/mod.rs).
