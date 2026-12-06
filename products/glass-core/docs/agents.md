# Delegation and persistent teammates

[Documentation index](INDEX.md) · [Project overview](../README.md)

The TUI `/agents` palette exposes selectable conversation, inspection,
interrupt, archive, allowance, and workflow actions. Choose a teammate before
changing its state. Interrupt and archive confirm the action before applying it.
Esc returns through the teammate selector and action list. Alt+A remains the
direct shortcut to read-only teammate conversations; assignments go through the
main agent.

## Persistent teammates

Open `/agents` or press Alt+A for the roster, attributed interactions, and
read-only worker transcripts. Tab switches views; `?` lists actions. Assign work
through the main conversation. You can interrupt or archive a selected worker;
Esc restores the main conversation and draft. Nested rows identify their depth.
The WebUI Work and teammates panel receives revision events and can watch a
selected transcript live. Closing the panel disconnects its event stream.

The native `teammate` tool creates persistent delegates. A delegate can create
its own children and inspect or message those children. Read-only restrictions
are inherited; a read-only coordinator cannot create a writing child. The CLI
provides the same explicit controls:

```sh
"$GC_BIN" agent create review "Review src/parser.rs for EOF handling"
gc agent --session MAIN_ID list
gc agent --session MAIN_ID transcript review
```

Workers inherit the parent agent's enabled tools by default. Use `--read-only`
for an explicit inspection-only worker; `--write` records explicit write intent
under the remaining applicable policy. A read-only parent cannot create a
writing child. A role selects its configured workspace model; its retained numeric preset does
not currently impose a cumulative token ceiling. It does not by itself make the
worker read-only. CLI workers created explicitly
by the human do not trigger unsolicited main-model turns. Model-created
children return completion reports to their owning parent.

## Inspection-only capabilities and verification

Teammates created with `--read-only` (or `write: false`) receive `inspect` with
`list`, `read`, `search`, `git_status`, and `system` actions. They do not
receive `bash` or file mutation tools. `git_status` runs fixed Git
verification/status operations with optional index writes, hooks, and filesystem monitors disabled. A `.git` entry alone is
not repository evidence. `system` returns UTC time, Unix time, OS, architecture,
and workspace from host APIs. Neither action requires a desktop or write access.
Writing workers use the advertised native file and execution tools instead.
Creation and inspection receipts expose the worker's capabilities.

A completion is an attributed worker report, not independent verification.
The parent must distinguish observed tool results, inference, and checks that
were not performed. Completion notifications include status, failure category,
recovery guidance, and capabilities so a blocked report cannot silently pass as
a successful verification.

## Completion, limits, and restart

After delegating, the model should finish its turn. The host delivers completion
reports and resumes the parent automatically, without model status polling.
Ready sibling reports are coalesced, and nested coordinators process their child
reports before the root resumes. Reports remain attributed output that the
parent must verify. The foreground CLI waits up to two minutes for pending work;
longer work remains available through the persistent session interface.

Each tree permits four active workers, 32 retained workers, and three child
levels. Automatic continuations allow at most 16 activations across the tree
and eight per worker. Shared tree token accounting is unlimited by default;
usage, reservations, and conservative estimates are still metered. A worker's
cumulative tokens are also unlimited unless `--tokens` or `budget` sets
0-for-unlimited or 1,024–10,000,000 tokens. Worker output and reasoning inherit
the parent configuration by default, rounds have no default ceiling, and
`limits` can set output (256–128,000), reasoning (0–128,000, with zero meaning
provider default), and rounds (1–128). The shared cost ledger remains
authoritative.

Admission estimates include the system prompt, tool schemas, and repeated
context. When a worker has an explicit cumulative allowance, a request must
leave at least the smaller of its configured output limit and 1,024 output
tokens after input; otherwise it is refused before the provider call. Receipts
expose the latest input estimate, estimated minimum next-request allowance, and
a suggested allowance for two bounded requests. These are estimates, not
promises about task completion. The host never silently raises the allowance
or replays tools to recover from exhaustion.

A nonempty checklist with no pending or in-progress tasks stops automatic work.
Human interruption stops the tree. Hitting an allowance prevents further
requests; it does not grant models permission to reset the allowance. Inspect
or explicitly resume from another terminal:

```sh
gc agent --session MAIN_ID workflow inspect
gc agent --session MAIN_ID workflow stop
gc agent --session MAIN_ID workflow resume
# Explicitly change the tree token allowance when needed:
gc agent --session MAIN_ID workflow resume 300000
```

Human workflow resume clears the stopped state and resets automatic activation
counters while retaining token accounting and history. Supplying a token count
also sets the shared tree allowance; omitting it leaves the allowance unchanged.
In the TUI, use `/agents status`, `/agents stop`, or `/agents resume`. The
agents panel shows when delegation is paused and offers R to resume. These
controls are handled directly as human input and do not increase token
allowances unless a new allowance is explicitly entered.

Only the human can resume the workflow. Resume a parked worker separately with
an explicit assignment when needed. Restart stops automatic continuation until explicit human workflow
resume, restores saved records, and parks uncertain work rather than replaying tools or pending automatic activations.
Idle workers hold no provider request. Local viewers make no model requests;
transcripts load in bounded pages rather than filling the parent's prompt.

The original persistent-agent contract and lifecycle audit are internal
historical records; this guide is the current ownership and behavior reference.

## One-shot delegation

The optional `subagent` extension accepts one to eight independent tasks. Up to
four run concurrently in a batch, and reports return in request order. Each task
gets a fresh session/state and either the applicable base prompt or a saved persona.
Writing tasks receive the native file, shell, and state tools; read-only tasks
receive inspection tools. Delegated tasks have no interactive
question or approval channel.
Parent conversation history is not copied automatically.

```toml
extensions = ["python3 /path/to/glass-core/extensions/subagent/subagent.py"]
```

Named definitions use Markdown frontmatter under
`~/.config/glass-core/agents/`, with `name`, `description`, and an optional `model`.
The body supplies the persona while the assignment remains explicit. `worktree:
true` isolates work at the repository's HEAD; parent uncommitted edits are absent.
See [Worktrees](workflows.md#worktree-isolation) for apply-back behavior.

A failed task receives an error in its report slot; siblings continue. Reports
are framed as delegated output. This marks provenance without making generated
text trustworthy. Synchronous one-shot batches do not provide the same independent
live interruption and persistence controls as teammates.

## Model-assisted review

`/code-review` requests a read-only review of the current diff. `/advisor` uses
the persistent team hub for opt-in review checkpoints, with separate usage and
recorded dispositions. Configure a reviewer role before requesting automatic
milestone reviews. Opening local review records does not invoke a model.

The optional `/oracle` extension requests a second opinion from a configured
alternate model. It uses a read-only delegate and the session's metered provider
factory. Configure its model in `~/.config/glass-core/oracle.json` or through the
supported extension setting. See the extension source and `gc advisor --help`
for their distinct controls.
