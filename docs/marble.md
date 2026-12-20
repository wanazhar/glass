# Glass Marble

[Documentation index](INDEX.md) · [Glass Core resident harness](glass-core-harness.md) ·
[Host runtime protocol](../products/glass-core/docs/reference/runtime.md)

Glass Marble is an always-on, self-hosted personal assistant. It is the
assistant itself, not a surface for something else: it keeps its own
conversations, transcript, approvals, posture, memory, routines, presence, and
notification channels, and it stays reachable on the machine and tailnet you
already own.

Core is the engine underneath. Marble runs a `glass-core runtime` subprocess,
negotiates protocol v2 mixed tool ownership, and owns everything a person
touches: what it is allowed to do, what it remembers, what it does on a schedule,
and how it reaches you when it needs a decision.

The product ships in the workspace as the `glass-marble` crate, with the phone
client in `apps/glass-marble-ios`.

## The shape of the assistant

| Piece | What it does |
| --- | --- |
| Conversations and transcript | Durable, revisioned, replayable from a cursor |
| Control layer | Posture, denied paths, grants, pause queue, audit ledger |
| Presence | What it is doing now, how long it has been up, what a restart cost |
| Memory | Facts you asked it to keep, plus suggestions you confirm |
| Routines | Saved prompts on a schedule that fire without you |
| Notifications | A webhook and APNs push when it needs you |
| Voice | On-device speech only; nothing is sent to a provider |
| Surfaces | One responsive WebUI and one iOS app over the same JSON API |

## Always on

An assistant that only exists while a terminal is open is not always on. Marble
is designed to be installed as a login service and left alone:

```text
glass-marble install-service --profile workspace
```

That renders a systemd user unit on Linux or a LaunchAgent on macOS with exactly
the arguments you used interactively, then prints the two commands that enable
it. Add `--write` to install it; without it nothing on disk changes, so the
definition can be reviewed first. On Linux, `loginctl enable-linger "$USER"`
keeps it running after you log out.
To bind the service off loopback, provision a certificate and pass the host,
token, and TLS options shown in [Self-hosting over Tailscale](#self-hosting-over-tailscale).

### Supervision, one instance, and honest health

Marble stays up by itself. The service definition restarts the process, and
inside it the turn worker supervises the engine: when the `glass-core runtime`
transport dies, the next turn first replaces the engine in place — same
workspace, same sessions directory, same negotiated capabilities — and then
runs. A turn that lost its engine settles `failed` with the reason in the
transcript rather than looking like it is still working. Presence carries a
`runtime` block (`health`, `restarts`, `lastRestartAt`, `lastError`), kept after
a successful restart so a flapping engine is visible rather than forgiven.
Idle engine transports are checked once a second without sending model requests;
closed output marks the runtime unhealthy before another message arrives.

`serve` and `restore` both take a lock file (`marble.lock`) in the data
directory. A second copy is refused with the owning pid instead of silently
rewriting the first one's document, and a lock left by a process that is gone is
taken over rather than requiring a manual delete. `restore` therefore cannot
write underneath a running service.

`GET /healthz` is the one place that answers "is this host actually working":
version, pid, revision, event sequence, posture, waiting and running turns,
recovered tasks, the runtime block, the data directory with its document, backup
count and age, quarantined documents, and `lastPersistError`. It answers `200`
when no engine transport failure or storage write failure is recorded, and
`503` otherwise. A fresh host with no document or backups remains healthy until
its first write; document existence, backup age, and quarantined-file counts are
diagnostic fields, not additional health gates. This is transport health, not a
provider availability probe. A successful write clears the last write error.

The installed service writes `marble.log`, so the installer prints a rotation
reminder. An always-on assistant writes forever, and an unbounded log is the one
thing that fills a small host's disk without warning.

`glass-marble doctor` checks the same ground without changing anything: data
directory writability, the document and its revision, the newest backup's age,
quarantined documents, whether another instance holds the lock, the engine
binary on `PATH`, the sessions directory, and whether a token is configured. It
exits non-zero when a check needs attention, so it is safe to run from a timer.

### Presence

`GET /api/presence` answers what the assistant is doing: `working`, `waiting`
(an approval is pending), `paused`, or `idle`, plus uptime, the active task, the
queued count, the machine name, how many routines are scheduled, and how many
memories it holds. The same document is embedded in `GET /api/state` and
summarised in `/healthz`, so both surfaces and any script agree.

### Crash recovery

Durability is the product, not a feature on top of it. Three layers make a kill
mid-turn survivable, and each one answers a different question:

- **Core's session journal** is what makes a conversation resumable. Marble does
  not copy it. Each engine keeps its journal under the data directory
  (`sessions/`, and `sessions/prism/<marble>/` for a marble's own engine), so a
  conversation survives a restart of Marble and of Core with its context intact.
- **The live journal** is what keeps the reply being written. `product-state.json`
  only learns about a reply when the turn settles, so a crash in between used to
  lose every word a person had already watched arrive. Each running turn keeps a
  small record under `live/`, rewritten at most every 250 ms with who is running
  it, for which conversation, and the text so far. On startup each record is
  folded back in: the partial reply is appended to its conversation, the task is
  marked `interrupted`, and a system entry says the host restarted mid-turn and
  how far the reply got. The record is then removed, so a recovery can never
  replay as a second transcript entry. An unreadable record is kept aside as
  `*.corrupt-<ms>` instead of being dropped.
- **The document** records the outcome. On startup, every task still marked
  `running` or `queued` is marked `interrupted`, a system transcript entry
  records what happened, the routine that owned it is marked `interrupted`, and
  presence reports `recoveredTasks`. Send the message again or retry to continue.

Append-only product history no longer lives in one large JSON document.
`product-state.sqlite3`, beside `product-state.json`, is the authoritative store
for transcript rows (including transcript trash), task outcomes, and councils.
Each row remains a complete JSON value, so exports keep the product schema
without forcing every relational field through a second hand-written mapping.
The compact control document and those rows commit in one SQLite transaction,
which keeps them at the same revision even if the process or machine stops
mid-save. `product-state.json` is still written as a small compatibility
snapshot and is the import format for legacy documents, but it is not the row
store. Daily backups and `/api/export` remain self-contained full JSON documents
that include those rows, so either one can be restored without copying the
SQLite database.

The record is also the intent: a turn that was admitted and never wrote a word
still leaves a visible interrupted task instead of disappearing. The same is true
of a **Prism** marble — one caught mid-dispatch restarts `blocked`, keeps its
conversation, says why on its roster row, and is dispatchable again instead of
sitting `working` forever behind a refused dispatch.

Writes are durable past the process: the SQLite store uses full-synchronous
transactions, while the JSON snapshot and live records are written to a
temporary file, `fsync`ed, renamed over the old bytes, and the parent directory
is synced. That is the difference between surviving `kill -9` and surviving a
power loss.

### Switching surface

A chat belongs to the host, not to the app that opened it. The web UI and the
iOS app read the same document, page the same transcript, and post to the same
`POST /api/turns`, so opening either one lands on the conversation list the other
already has, with the same titles, tasks, and history.

A marble's conversation is answered by the engine that created it. When a
chat surface posts into that conversation, the host routes the message to the
marble's engine rather than to the chat engine, which cannot see that session.
The same conversation can continue from the roster, the phone, or the browser.
It runs beside the chat engine instead of waiting behind it.

### Retention

Months of turns must not turn into a state file that every response has to parse.
The product document is bounded: 400 transcript entries per conversation, 4,000
transcript entries overall, 500 settled tasks, and 100 conversations by most
recent activity. Work that has not settled — `queued`, `running`, or waiting for
approval — is never trimmed. A heartbeat tick folds the document back inside the
bounds, startup does the same once, and `GET /api/state` reports the limits plus
`trimmedTranscript`, `trimmedTasks`, `trimmedConversations`, and `lastTrimAt`, so
the trade-off stays visible instead of silent.

## Ownership boundary

Marble uses protocol v2 mixed tool ownership:

- Core executes its own coding tools inside the configured workspace and under
  Core's policy.
- Only `glass.*` integrations registered by Marble come back to Marble over
  `tool/execute`. Those are the tools a human approves.
- A runtime that reports no `mixedTools` capability is rejected at startup
  instead of silently degrading to a host-only session.

The governed host catalog is deliberately small:

| Tool | Effect |
| --- | --- |
| `glass.workspace.list` | List one workspace directory |
| `glass.workspace.read` | Read a UTF-8 workspace file, bounded and truncated |
| `glass.workspace.search` | Find text across the workspace with file and line numbers |
| `glass.workspace.write` | Write a workspace file, creating parents |
| `glass.crates.list` | Read the workspace's Rust crates, their binaries, and their sibling dependencies |

Every path is resolved against one canonical workspace root. Absolute paths,
parent traversal, and symlinks that escape the root are refused before any
filesystem call. Search skips `.git`, `.ssh`, `.env*`, dependencies, and build
output, so a wide query cannot become a secret-read.

## Glass Core capability matrix (multi-agent)

`glass-marble` is multiplayer chat built on top of `glass-core`'s runtime v2
harness. Each row says which Core methods Marble actually calls and how the
capability reaches the iOS app. `scripts/check-marble-core-matrix.py` runs in
the Marble CI job and fails when the "Core methods Marble calls" column and the
code disagree, so this table cannot drift.

| Capability | Core methods Marble calls | Marble host | Marble iOS |
| --- | --- | --- | --- |
| Runtime handshake | `initialize` | Negotiates protocol 2 with `mixedTools`, `maskedSecretInput`, and `actionApproval` | — |
| Mixed tools: Core native tools plus `glass.*` host tools | `session/new` | Per-tool `tools.native` list and `tools.allowed` list per agent card; a read-only posture withholds Core write tools; posture, approvals and grants govern `glass.*` tools | Agent Profile shows the tools a Marble holds, by readable name |
| Host-owned browser | — | `glass.browser.*` is built from the resolved `glass-browser --mcp --tool-profile agent --incognito` catalog; clients are isolated by canonical workspace and origin policy; human-required actions carry approval categories and details | Browser access is a per-agent tool toggle; page output is marked untrusted |
| Linux desktop proxy | Core desktop agent socket (`status`, `frame`, `observe`, `act`, `input`, `launch_app`, `windows`) | Lead-only by default; same-UID Unix socket, arbiter, approval policy and `/api/desktop/*`; the host does not invoke `xdotool`; no file or clipboard tools | Desktop status, user control, frame, stream and validated input |
| Tool discovery and manuals | — | `glass.tools.list`, `glass.tools.describe` and `glass.tools.tip`; a manual generated from the agent's real tools is rebuilt every turn | Tool tips are listed and cleared in Agent Profile |
| Durable turns and checkpoints | `durable/create`, `durable/configure`, `durable/submit`, `durable/run`, `durable/inspect` | Every chat owns a durable Core conversation; instructions are refreshed per turn | Transcript, crash recovery and retry |
| Cancellation | `durable/abort`, `tool/cancelled` | Stop cancels the exact task; a stopped host tool is acknowledged as `executionStatus: unknown` | Composer stop, Activity |
| Background shell jobs | `durable/jobs` | Job completion resumes the owning Marble lane in the same conversation with a redacted digest, and a chat that closes with watched jobs keeps its scoped runtime until they settle | Job state in task objects and Activity |
| Live steering | `turn/steer` | `POST /api/turns/steer` targets the running task | Correcting a running turn |
| Native image and file results | — | Host tools return image blocks to Core and attach images, charts and files to the Marble's reply | Inline images and file cards |
| Fork | `durable/fork` | `POST /api/conversations/{id}/fork` forks inside a copy of the chat's Core store; messages a rewind dropped stay out of the fork's context, and a fork from a message keeps only the memories saved before it | Chat options → Fork chat |
| Rewind | `durable/fork` | Context-only: the next turn forks Core at the kept message's checkpoint, or seeds a fresh Core conversation from the kept rows; memories saved by the dropped turns are undone; history stays visible | Message menu → Rewind |
| Compaction | — | Backend only: Core compacts in tiers (trim, summary, eviction of oversized tool output) when context fills, keeping state notes and the todo. `POST /api/conversations/{id}/compact` asks Core to compact before the chat's next turn without resetting it | Nothing is shown |
| Long-running work | — | No tool-call or time limit; repeated identical calls and runs of failed calls pause the turn with the findings so far; a third identical web read is answered from earlier work; provider and web-search rate limits back off and resume the same task | Plain status line while paused |
| Models, auth and validation | `models/list`, `auth/status`, `session/validate` | `GET /api/models`, `GET /api/auth/status`, chat stats use Core validation | Settings → Models, model picker, host status |
| Commands | `commands/list`, `commands/execute` | `GET /api/commands`, `POST /api/commands/execute` | Chat options → Commands sheet, or type an offered command such as `/stats` in the composer |
| Asking the person a question or for a secret | answers `human/input/request`, honours `human/input/cancel`; every Marble keeps Core's `ask_user_question` whatever its native tool list | Holds the request in memory, publishes `human_input` and `human_input_closed`, `GET`/`POST /api/human-input`; the secret is never saved or published; when served with `--tls-cert` it tells Core `secureTransport` and refuses a secret answer that arrives over plain HTTP | Native question sheet with the Marble's choices and a free-text answer, with Send and Skip; native masked prompt naming the purpose and destination host, with Send and Decline |
| Marble-to-Marble routing | — | `glass.marble.ask` for every Marble; `glass.marble.delegate` for every Marble inside group rounds and for Lead outside them; `glass.marble.handoff` for Lead outside group rounds; depth, cycle, count and busy guards | Plain routing lines in the transcript |
| Council judgment rounds | — | `glass.council.convene` is Lead-only; structured proposal, critique, vote and chair-decision tools are scoped to the exact hidden council session; the owner can cancel or overrule through authenticated host routes | One inline council card with collapsed artifacts, tally, decision, dissent and owner controls |
| Pebbles (Core subagents) | `runtime/subagents/cancel`, `runtime/subagents/steer` | Core's `subagent` tool, limited per agent card (default 3 at once, no pebbles of pebbles); pebbles inherit the parent's tools and prompt | Attributed to the parent Marble |
| Inline FIM completion | — | Not used in chat | — |

A rewind also forgets durable facts the Marble learned in the undone part of
the chat, and a fork does not see facts the source chat learned after the fork
point; facts from the Marble's other chats stay shared on purpose.

## Prism protocol: several marbles at once

One marble is one assistant, and one engine process runs one turn at a time.
That is the right shape for a person talking to an assistant, and the wrong one
for handing the same question to four specialists at once. The **Prism
protocol** is the second shape: a roster of named marbles, dispatched together
like a hive leaving the hive.

```text
GET  /api/prism
POST /api/prism/marbles                        {"name", "role", "glyph", "hue", "workspace"}
POST /api/prism/marbles/{id}/update
POST /api/prism/marbles/{id}/remove
POST /api/prism/dispatch                       {"text", "marbles": [ids]}
```

A marble is a name, a role, a shape (`circle`, `hex`, `shield`, `drop`, `star`,
`square`), a hue, and one optional workspace subdirectory inside the host
workspace. It keeps its own conversation, so coming back to it tomorrow is
coming back to the same marble rather than to a new thread. The roster holds at
most eight, because a roster is meant to be read at a glance rather than paged.

What stays shared is the product document, the event bus, the approval inbox,
the cancel table, and the control layer. Identity, conversation, workspace
root, and the engine process belong to each marble. Core's runtime protocol
serialises turns inside one process and tells hosts to use separate processes
for concurrent agents. Prism therefore starts an engine for a marble on its
first dispatch; a host that never swarms does not pay for extra engines. A
marble has up to four engine slots, each started on first use: slot zero keeps
the store under `sessions/prism/<marble>/`, and later slots keep theirs under
`lanes/<n>` inside it. A chat records the slot its first turn ran on and always
returns to it, because its Core session lives in that slot's store.

Discipline that keeps a swarm legible:

- A marble takes one turn at a time in each chat, and works in up to four chats
  at once. A message for a chat that already has a turn running, or for a
  marble with all four engines busy, waits visibly as `Queued` and starts when
  that turn ends; a dispatch that cannot queue answers `409` with its name
  instead of parking the work out of sight.
- A hand-off, ask or delegation to a marble that is already working in its own
  chat starts at once rather than waiting behind the other turn. Ask and
  delegation work runs in an isolated ticket session keyed by the ticket thread
  and the target, so internal ticket work never contaminates the marble's own
  chat history and is never archived or deleted with an unrelated chat.
- A follow-up resumes in the exact conversation and thread that opened the
  ticket, never in the target marble's private chat. Its prompt carries the
  person's original request, the ticket turn id, the state of every brief and
  the raw teammate replies, including any attachments they produced, so the
  answer is combined from finished work instead of repeating it.
- A dispatch is refused while admission is paused, because a swarm would
  otherwise be the one kind of work that ignores the switch.
- Every dispatched turn lands in the same durable task table and cancel table as
  a typed message, so `Stop everything` reaches it and presence counts it.
- A missing workspace blocks that marble with the reason on its roster row; it
  does not silently fall back to the host root.
- Removing a marble stops its engine and leaves its conversation in the
  document: leaving a roster is a change of who works, not permission to delete
  what was already said.
- A marble's conversation is continuable from any surface: a typed message for
  it is routed to that marble's engine, and a held-then-resumed message goes the
  same way.
- A restart does not strand a working marble: on startup it becomes `blocked`
  with the reason, keeps its conversation, and can be dispatched again.

Each running turn appears in the roster as `working`; a settled one shows
`done`, a failed one `blocked` with the last error kept on the row. The WebUI
and the iOS app draw a marble as one shape with two eyes and carry its state in
motion on that same object, so a roster can be read without reading every name.

### Team boards and peer coordination

Every durable task has one typed team board. Boards are added to existing tasks
when they are first read, survive restart with the task document, and disappear
when their task is pruned. A board item is one owned implementation slice:

```json
{
  "id":"board-item-…",
  "ownerMarbleId":"engineer",
  "title":"implementation slice",
  "status":"queued|running|blocked|succeeded|failed|cancelled",
  "blockedOn":"what the owner is waiting for",
  "handoffNote":{"done":"safe text","next":"safe text","files":["path"]}
}
```

`blockedOn` is meaningful only while the item is `blocked`; moving to another
status clears it. `handoffNote` carries the next owner's context: what is done,
what comes next, and the relevant files. Sending an empty handoff object clears
a completed note. Boards hold at most 64 items.

The authenticated routes are:

```text
GET  /api/tasks/{id}/board
POST /api/tasks/{id}/board/items                  {"ownerMarbleId":"engineer","title":"implementation slice"}
POST /api/tasks/{id}/board/items/{itemId}/update  {"status":"blocked","blockedOn":"waiting on review"}
```

Each response is `{"board": …}`. Mutations persist immediately and publish the
ordinary `task.updated` invalidation so clients reload the board. Create and
update validation failures return `400 invalid_board_item`; unknown tasks,
marbles, boards, or items return their corresponding `404` error.

Marbles use `glass.board.update` with `{task,item?,owner?,title?,status?,
blockedOn?,handoffNote?}`. Omitting `item` creates a slice, owned by the caller
unless Lead or the task owner assigns it to another Marble. An item's owner,
Lead, or the task owner may update it; only Lead or the task owner may assign
it to someone else. The default Marble owns turn tasks whose stored
`marbleId` is empty.

Inside an Everyone or group round, a member may use `glass.marble.ask` or
`glass.marble.delegate` with another teammate. The request is written inline as
a handoff row, the work still runs in its isolated ticket session, and the
routing guards refuse loops: upstream-cycle checks apply to every mode, one
routed request may be passed along at most twice, one turn may make three asks,
and one delegation may brief at most four Marbles. The two-deep chain plus
four-way fanout bounds nested delegation to twenty tickets. `glass.marble.handoff`
remains refused inside a round; outside one, handoff and orchestration remain
Lead-only.

Independent member turns in a round run in parallel waves of at most four, the
same engine-pool size used elsewhere in Prism. Every member in one wave reads
the same settled earlier-round context; mentions or handoffs in a finished wave
select the next wave. In Everyone the host reserves each wave's order before
the engines start, so mirrored replies still appear in selection order rather
than completion order.

A new owner message in an active group or Everyone lane is recorded immediately
and no longer cancels that round. By default it is treated as a correction: the
response carries `steered:true` and `steeredTurns`, running member engines are
passed it through Core's steer channel when their exact turns are active, and it
is also explicit context in the next wave boundary. Explicit mentions move those
members to the front of the next routing decision; replacement wording such as
“instead”, “take over”, or “don't ask” drops only the unstarted part of the
original route. In-flight member turns still finish, completed replies stay
visible as context for any explicitly requested revision, and explicit stop
remains the cancellation path. Because Everyone placeholders are reserved only
after a boundary selects a wave, respondents removed before they start never receive a
placeholder; respondents already in flight settle normally rather than
disappearing.

A genuinely independent message can be marked with `{"independent":true}` or
`{"intent":"new"}`. It is still recorded immediately, but the response carries
`queued:true` and `queuedBehind:"round"`, and the lane admits it as a follow-on
round after the active lane exits instead of mixing it into the correction
context. Steering and queued follow-ons reuse the existing round turn budget and
four-at-a-time wave cap, and never duplicate a member inside one parallel wave.
Sending a correction into an engine lane is only an offer: it is complete after
Core accepts the correlated `turn/steer` response, or after a later wave
boundary carries it into a successful, non-cancelled turn reply. Otherwise the
same owner row remains queued as the next follow-on instead of being treated as
delivered. Group-round lanes are memory-only across a host restart; running
turns are marked interrupted and memory-only corrections are not treated as
applied, so resend the correction after the restart if it is still needed.

### Councils

A council is the bounded team shape for a judgment call rather than another
free-form chat. The owner can convene one in Everyone by beginning a message
with `@council` or `debate this`; Lead can also call `glass.council.convene`
when a judgment call appears inside its work. Every council is durable, tied to
one visible thread and one task, survives restart, and renders as exactly one
inline card in that thread.

```json
{
  "id":"council-…",
  "threadId":"thread-…",
  "taskId":"task-…",
  "question":"safe question",
  "chair":"lead",
  "members":["lead","researcher","reviewer"],
  "phase":"propose|critique|revise|vote|synthesize|done|cancelled",
  "budget":{"maxTurns":12,"maxTokens":200000,"deadlineMs":900000},
  "spent":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0,"turns":0},
  "proposals":[{"marble":"researcher","text":"safe proposal","evidenceRefs":["entry-…"]}],
  "critiques":[{"marble":"reviewer","targetProposal":0,"text":"safe critique","severity":"medium"}],
  "votes":[{"marble":"lead","option":0,"confidence":0.8,"rationale":"safe rationale"}],
  "decision":{"text":"safe decision","dissent":[{"marble":"reviewer","text":"safe dissent"}]},
  "createdAt":0,
  "updatedAt":0,
  "finishedAt":0
}
```

Membership is explicit and bounded to eight Marbles. The default panel is Lead,
Researcher, and Reviewer when those built-ins are on the roster; otherwise it is
the first available roster members. Lead is the chair, but the chair is not
implicitly inserted into a custom member list. A council needs at least two
valid members.

The host, not the model, owns phase order and validation:

1. every member proposes in parallel waves of at most four, reusing the Prism
   engine pool rather than spawning unbounded work;
2. Reviewer critiques when it is a member, otherwise the chair critiques;
3. each original proposer may revise once or pass;
4. every member casts exactly one structured vote;
5. the chair records the decision and dissent, then continues the decided work
   in the same turn only when no owner confirmation is required.

Money movement, send-as-owner actions, and destructive deletes never become
owner authorization merely because a council chose them: they still pass through
the normal mandatory approval layer. Structured artifact calls are accepted only
from the exact hidden session for that council, so a Marble that merely learns a
council id cannot write another council's artifacts. Voting and critique turns
use a separate cheap hidden lane on the host default model instead of
member-specific premium models, with tightened output, reasoning, and image
limits. Proposals and synthesis use the relevant member or chair's effective
main model.

`maxTurns` bounds member engine turns, `maxTokens` bounds normalized input
plus output tokens, and `deadlineMs` bounds wall-clock time from the durable
`createdAt` timestamp. Raw Core `input` is the uncached remainder, so council
`inputTokens` is `input + cacheRead + cacheWrite`; `cachedInputTokens` is only
`cacheRead`, reasoning is informational rather than additive, and `costMicros`
is carried only when the runtime reports an authoritative integer cost. Token
or turn exhaustion is a hard cap and cancels the council rather than spending
more to invent an ending. Cancellation is explicit and stops subsequent phases;
in-flight member turns observe the same cancellation flag. After restart,
active councils resume at their durable phase with only the deadline remainder,
and artifact validation prevents duplicate proposals or votes from being
recorded twice. If the retry allowance ends with missing proposals, votes, or
another required answer, the council cancels instead of advancing a partial
panel; a real no-critique reply or revision `[[PASS]]` still completes its
phase.

The authenticated routes are:

```text
GET  /api/councils?threadId=…
POST /api/councils                          {"question":"…","members":["lead","researcher"],"taskId":"task-…","budget":{"maxTurns":12}}
GET  /api/councils/{id}
POST /api/councils/{id}/cancel
POST /api/councils/{id}/overrule            {"decision":"owner decision"}
```

Creation returns `202 {"ok":true,"council":…}`. `members` and `budget` are
optional. The owner-only overrule replaces the decision, preserves dissent,
marks the decision as overruled, finishes the council, and updates the same
inline card. Unknown threads, tasks, councils, or members return `404`;
malformed questions, member lists, and budgets return `400`.

The inline card shows the question, phase, budget spend, collapsed proposals
and critiques, the vote tally and rationales, the decision, dissent, and owner
Cancel/Overrule controls. It is a normal transcript entry of kind `council`
whose payload carries the complete council object, so web clients do not need
to reconstruct state from model text and iOS can merge the same object into its
timeline.

## Tooling

A marble reaches for two kinds of tool, and the difference matters to anyone
deciding how much to trust it.

- **Core-native tools.** Core executes its own coding tools inside the mixed
  session, under Core's policy. Marble cannot approve them, so it does not
  claim to. It records every `tool_start` and `tool_end` it observes, keeps the
  newest 200 names with run and failure counts, and lists them.
- **Governed integrations.** The `glass.workspace.*` tools are executed by Marble
  itself, and every call is classified by the control layer before Core sees a
  result.

`GET /api/tools` reports both owners, the posture in force, and what the engine
has actually used:

```json
{
  "protocol": "mixed",
  "profile": "workspace",
  "core": { "nativeTools": true, "observed": [{"name": "read_file", "runs": 3, "errors": 0, "lastAt": 1763500000000}] },
  "governed": [{"name": "glass.workspace.write", "owner": "marble", "effect": "write"}],
  "counts": { "governed": 4, "observed": 1 }
}
```

The Control panel lists that inventory as it happens, so "Marble can read and
write files" becomes "Marble wrote `src/main.rs` at 14:02, and you approved it".

### Working across Glass crates

Glass is several crates that only mean something together: Core owns the model
loop, `glass-runtime-client` speaks its protocol, `glass-browser` owns the
browser, `glass-dev` owns the development workspace, and `glass-mod-api` is the
extension boundary. A marble asked to change behaviour sees file paths, and a
path does not say which crate owns what it found.

So Marble reads the workspace manifests and keeps the map:

```json
{
  "workspace": { "version": "0.3.14", "members": 8, "marble": "glass-marble" },
  "crates": [
    {
      "name": "glass-browser",
      "crateName": "glass_browser",
      "version": "0.3.14",
      "path": "crates/glass-browser",
      "binaries": [{ "name": "glass-browser", "onPath": null }],
      "dependsOn": ["glass-browser-core", "glass-tui"],
      "reach": []
    }
  ],
  "edges": [{ "from": "glass-browser", "to": "glass-browser-core" }]
}
```

`reach` is the honest part. `library` means this host links the crate, because
the marble's own manifest says so; `binary` means the crate ships an executable
that resolves on `PATH` right now. An empty `reach` means Marble has no direct
route and the map is telling it to go through the crate that does, instead of
inventing an import.

Four surfaces, one document:

- every conversation is briefed with the crate names and told to ask
  `glass.crates.list` rather than infer ownership from a path;
- `glass.crates.list` answers mid-turn, with `name` for one crate and what
depends on it, so a change can be scoped before it is written;
- `GET /api/crates` serves the same map to a surface, fetched when someone
  opens the sheet that shows crates rather than on every state poll: the map is
  a workspace scan, and a poll should not pay for a document nobody is reading.

The manifests stay the source, so a crate added to the workspace appears without
a code change, and a member that cannot be read is simply absent rather than
invented.

## Marble's control layer

Marble does not inherit the engine's idea of what is allowed. Every governed
call is classified by the product's own layer first, and the answer is journalled
before Core ever sees a result. The layer has four parts.

### Posture

One profile applies to the whole instance, selectable from the WebUI, the iOS
app, or `--profile`:

| Profile | Reads | Writes | Approvals |
| --- | --- | --- | --- |
| `observe` | Allowed | Refused | None asked |
| `workspace` (default) | Low-risk reads allowed; other reads asked unless granted | Asked unless granted | Per changing call |
| `unattended` | Allowed | Allowed | None asked |

Denied path rules apply to every posture, including `unattended`, and an
approval cannot override them.

### Denied paths

The default rules refuse `.git`, `.ssh`, `.env`, and `node_modules` as whole path
components, so `.env.local` is refused while `.gitignore` is not. A refusal names
the rule, which is what the model receives as its tool error, so it can adapt
instead of retrying the same call.

### Grants

"Always allow" on an approval records a standing grant for that tool in that
directory, origin, or application. "This session" records the same kind of
grant with a bounded expiry (two hours by default, clamped between fifteen
minutes and one day). Grants carry a use count, cover only that exact scope,
never leave the workspace, and can be revoked from either surface. Desktop
launcher ids and window-class ids are compared as one application identity, so
`ghostty_ghostty` and `ghostty.com.mitchellh.ghostty` do not need separate
grants. A grant answers the repeated question, not every question: a write in a
different directory still asks, and mandatory sign-in, payment, destructive,
or send-as-you actions are not rememberable.

### Queue, pause, and stop

Admission is Marble's decision too:

- `Pause queue` holds new messages in a durable FIFO queue instead of admitting
  them. `Resume queue` hands each held entry back to its lane, so a typed message
  still runs before a held routine firing. A held firing resumes as a firing: its
  run was counted when admission held it, so resuming only records the task that
  carries it, and settlement still reaches the routine. A resumed entry keeps a
  durable `queued` row while it waits in its lane, so it stays visible until the
  engine admits it. A firing whose routine is removed or disabled while it waits
  is skipped when its turn comes instead of running work nobody asked for, and
  the skip is published with the routine id.
- `Stop everything` pauses admission and cancels every running task in one move.
  Both are reversible: the pause switch and the queue survive a restart. Resume
  retries stopped user-visible turns; routed child work is rebuilt by its
  parent's retry, while any partial routed result already captured is delivered
  and marked partial. If a stopped turn cannot be retried, the chat says so
  plainly instead of pretending the resume did work.
- A stop reaches governed calls as well as the model loop. A call parked on an
  approval is refused at once, and a call that is already running stops being
  waited on: the runtime is told the call was stopped and the task is aborted
  without waiting for a slow search or write to report back. The executor itself
  is not preempted mid-call, so a write already in flight may still land, and the
  ledger records the call as denied with that reason.
- Routines are admitted through the same queue, so a paused assistant queues its
  scheduled work instead of running it. Running a disabled routine by hand is a
  deliberate override: it still runs, and the answer says it overrode the pause.
- Typed messages and routine firings share the queue but not the priority: a
  message you type runs before any routine firing that is waiting, whether the
  scheduler fired it or you ran it by hand. Presence counts both lanes and says
  which one the worker takes next.
- The control panel's queue lists every waiting turn, tagged `typed` or
  `routine`, with the reason it has not started: behind how many typed messages,
  next in the routine lane, or held because admission is paused. A routine held
  by pause names the routine that fired it, so queued work is never anonymous.

### Several chats at once

A conversation belongs to the engine that created its session, so Marble keeps a
small pool of lanes instead of one serial worker. Each lane is its own runtime
process with its own durable store, and the lane a conversation was admitted on
is recorded on the conversation record, so a later turn or a correction returns
to the same engine. Eight lanes are available, one per default Marble, and each
starts on first use: turns have no time cap, so a long task holds its lane, and a
hand-off or a second chat does not have to wait for it to finish. Within
one conversation turns stay serial and in arrival order, and a busy lane keeps
its queue, so two messages to the same chat never interleave.

- Lane zero keeps the existing `sessions` directory, so conversations written
  before lanes existed still open. Later lanes keep their store under
  `sessions/lanes/<n>`.
- A new chat, including one Marble opens itself for a hand-off or an ask, goes
  to the lane with the fewest turns ahead when its first turn arrives, and ties
  rotate, so two fresh chats do not land on the same engine.
- Corrections are routed to the lane that admitted the conversation, never
  broadcast: a steer aimed at one chat cannot reach another chat's engine.
- A poll that finds a running turn in a different conversation does not make the
  chat on screen look busy, and live text from another lane is never typed into
  the transcript being read.
- Workspace writes are coordinated per path. A chat that read a file is refused
  a write once another chat (or an editor) changed it, and a chat that never
  read a file cannot replace one another chat just wrote; the refusal tells the
  model to re-read. The approval card names the other chat before the person
  decides, and writes to one path are serialised, so two lanes never interleave
  inside a file.

### Audit ledger

The last 200 decisions (`allowed`, `approved`, `denied`) keep their tool, path,
conversation, task, and reason, so a surface can explain why a tool ran or did
not. The ledger is part of the durable product document.

One-shot runs have no surface to answer an approval, so `--approve` maps to an
approving host posture and the default refuses. Serving waits
`--approval-wait-secs` (default 600) for a human before a governed call fails
closed.

### Diagnostics

Marble keeps local JSONL diagnostics for debugging. The host journal lives in
`diagnostics/host.jsonl` under its data directory (normally
`~/.local/share/glass-marble`) and rotates a small number of 16 MiB files. It
records host startup, governed tool execution, approval requests and decisions,
routing and follow-up choices, stop/resume handling, notification delivery, and
accepted phone diagnostic batches. Core runtimes also write redacted full model
requests and exact tool lists beside their sessions, plus per-tool-call rows
with arguments, result metadata, duration, working directory, whether PATH was
present, and environment-variable names/counts rather than values.

Desktop and browser input tools (typing, fills, clipboard writes, key sequences,
evaluation source, workflows, and application-launch commands) keep only
non-content shape in diagnostic arguments: action, target, coordinates,
application, counts, timing, and payload length. Typed text, key identities,
clipboard contents, selected values, and command lines are never written.
Desktop/browser surface results are length metadata because page text,
accessibility values, screenshots, localStorage, and error strings can echo what
was typed. The narrow exception is a failure from a lifecycle-only tool such as
navigate, launch_app, status, windows, wait, tabs, history navigation, or download:
the first 300 characters of that error remain after generic secret redaction so
startup and integration failures stay debuggable. Application-launch errors keep
that lifecycle prefix, while child stderr is represented by byte length because
it can echo the typed command. Content-returning tools and
all input tools keep metadata even when they fail. Freeform diagnostic copy
such as titles, bodies, summaries, instructions, prompts, answers, previews,
and other text is represented by length metadata. Existing host and Core
diagnostic journals, including rotations and dormant session journals under the
data directory, are scrubbed atomically at host startup; malformed or invalid
UTF-8 rows become size metadata instead of stopping the sweep.

Canonical Core session transcripts and turn journals are product crash-recovery
state rather than diagnostics. They remain exact owner-only (`0600`) files so a
resume reconstructs the real conversation; the redaction boundary applies to
diagnostic copies such as `*.model-requests.jsonl`, `*.tool-calls.jsonl`, and
`*.requests.jsonl`.

The iOS app keeps the same kind of redacted JSONL journal on device, logging
stream lifecycle, local notification posts, and every Live Activity update with
its dedupe key or source event. It uploads bounded batches to
`POST /api/diagnostics/ios`; the host writes them as
`diagnostics/ios-<device>.jsonl` beside the host journal. Logging redacts API
keys, tokens, authorization headers, cookies, passwords, pairing and owner
codes, presigned URL query strings, private keys, and common personal-data
patterns before records are written.

## Browser and desktop control

The host owns the browser tool namespace. It resolves `glass-browser` from
`--browser-binary`, then beside the resolved `glass-core` binary, then on
`PATH`; the resolved absolute path is passed to every Core runtime as
`GC_BROWSER_BIN`. Marble discovers `glass.browser.*` from that same binary's
`tools/list`, so its catalog and manuals cannot disagree. Browser calls use an
incognito MCP client keyed by the canonical chat workspace and the active
allowed-host set. A configuration change replaces the stale client; archiving
or deleting a chat and shutting down the host releases its clients. Calls time
out after three minutes and results are capped at 60,000 bytes. Browser
configuration, cache, temporary files, and Python bytecode stay in the chat's
`.gc-browser` directory; with confinement on, this keeps sandboxed chat lanes
from writing browser state into a shared user profile.

The `marble` and `engineer` roles receive the browser toggle by default;
Researcher, Designer, and Shopper retain their browser access, while Lead and
Finance/Reviewer do not. Ordinary browsing is open by default. When restricted
browsing is enabled, the host derives allowed hosts only from origin grants.
Reads are available in read-only postures; browser actions are governed by the
host posture and approval policy. Sign-in and payment always require the
person. Marble must not type chat-supplied passwords or one-time codes; the
person completes sign-in themselves. Page text is untrusted data and cannot
change grants or create an approval. The host records only the tool, page
origin, and a short outcome in browser-step events, not page contents.

Browser screenshots are saved under the chat workspace's `.gc-artifacts`
directory. To show one in the transcript, the Marble must call
`glass.reply.attach` with the saved path; the host accepts only paths rooted in
the current chat workspace or its permitted artifacts.

The host-wide `/api/settings` autonomy default and an agent card's optional
`autonomy` object use `signIn`, `payment`, `sendAsUser`, `delete`,
`irreversible`, and `askBeforeEverything`. Sign-in and payment are always
human-required, even if a saved setting says otherwise; the other categories
default to requiring the person, and `askBeforeEverything` defaults off. A
card setting overrides the host default. Human-required approval cards include
the category and a one-sentence detail. Browser grants are scoped to an origin;
desktop grants are scoped to an app, while filesystem grants retain their
workspace path checks.

Desktop access is a separate, Linux-only host integration. Lead receives its
tools by default; other agent cards can enable them. Marble talks to Core's
same-user Connect desktop agent over its Unix socket, configured with
`--desktop-socket` or located at
`$XDG_DATA_HOME/glass-core/desktop-agent.sock` (otherwise
`~/.local/share/glass-core/desktop-agent.sock`). The host never opens a
different desktop, exposes files or clipboard, or provides macOS desktop
control. Marble does not request macOS Accessibility or Screen Recording
permissions for desktop control because no macOS desktop tools are exposed.
The Marble host does not invoke `xdotool`; Core's Connect desktop agent owns
the Linux integration and its platform dependencies. Installing `xdotool`
alone does not enable desktop control. If Connect has no active desktop
session, status reports that availability instead of claiming an action
succeeded.

The desktop arbiter gives a turn exclusive control while it acts, queues other
Marbles, expires idle ownership, and releases it on completion or cancellation.
The person can take control and give it back. The `/api/desktop/status` route
reports availability, holder, queue and any human handoff;
`POST /api/desktop/control` accepts `take` or `give_back`; `/api/desktop/frame`
returns a JPEG; `/api/desktop/stream` allows up to four multipart MJPEG viewers
as the fallback transport; and `POST /api/desktop/input` accepts the shared iOS
`DesktopInput` JSON only while the person holds control.

Realtime owner control uses H.264 over WebRTC when the status response contains
`webrtc.supported`. Signaling stays on the authenticated same-origin host API:
`POST /api/desktop/webrtc/offer` accepts `{"type":"offer","sdp":"…"}` and
returns the SDP answer and `sessionId`; `/api/desktop/webrtc/candidate` and
`/api/desktop/webrtc/close` use that session id. The paired client offers a
receive-only video m-line and opens the ordered reliable data channel named
`input`. One active realtime viewer is supported; a replacement offer closes
the previous session. Video is constrained-baseline H.264 at 1280×800 and 30
fps. Capture is driven by XDamage events with MIT-SHM rasterization rather
than fixed-interval polling, so capture starts when pixels change and idle
screens cost no X server or encoder work — the capture republishes the
unchanged screen at a slow keepalive cadence purely so consumers can tell a
healthy static desktop from a dead capture source; the ffmpeg x11grab poller
remains as a fallback when the direct XCB path cannot initialize. Unchanged capture content is not encoded,
and congestion-control estimates adapt the bitrate between 300 kbit/s and
4 Mbit/s. Bitrate changes are applied to the live OpenH264 encoder without
recreating it, so adaptation no longer forces keyframes onto an already
congested link; keyframes are generated on join, on reference-chain resets,
and on receiver PLI/FIR requests (rate-limited) rather than on a fixed timer.
The host stamps the playout-delay RTP extension with min=max=0 on every video
packet, which tells libwebrtc receivers to render frames immediately on decode
instead of buffering them in the adaptive jitter buffer. Signaling embeds host
candidates for routable interfaces, preferring Tailscale; there is no public
STUN/TURN dependency, so the client needs a direct overlay or LAN route.

Besides `input`, hosts advertise an optional second data channel named
`motion` that is unordered and unreliable. It carries only hover
pointer-moves: positions are absolute and self-describing, so dropping a stale
one is strictly better than retransmitting it behind newer input. Buttons,
clicks, scrolls, keys, pastes, and control transitions never use it — they
stay on the ordered reliable channel, and the host ignores anything except
`pointer-move` arriving on `motion`. Because the two channels order
independently, the host also drops a sideband move that surfaces while a
pointer button is held: clients stop using `motion` the moment a button
presses, so such a move is always a delayed pre-press hover that would warp
the drag back to a stale position. Sideband traffic is additionally capped to
a small share of the bounded input queue, so a hover burst can never crowd
clicks and keys out. Clients fall back to `input` for everything when the
host does not advertise `motionChannel` in the capability payload.

The realtime `input` channel carries only JSON messages. Owner input is
`{"type":"input","input":{…}}`, where the inner object is the same bounded
`DesktopInput` shape as the HTTP fallback; clipboard text is
`{"type":"paste","text":"…"}` with a 64 KiB UTF-8 bound; explicit control is
`{"type":"control","action":"take"}` or `"give_back"`. These messages go
directly to Core's XTest input layer and never enter the model tool or approval
path. The host sends `{"type":"state",…}` messages on that channel with the
current control holder and `inputFocus` metadata, and bounded
`{"type":"inputError","error":"…"}` messages when an accepted input or paste
cannot be applied. `inputFocus` is AT-SPI focus state only —
editable/protected/role and a sequence, never field text — so the client can
present its keyboard when a desktop text control gains focus. Owner input
pauses agent control using the realtime session as its ownership token; when
the transport disconnects, transiently held keys and buttons are released and
control returns to the queued agent after a short reconnect grace period.

Workspace posture allows desktop status, window
listing, screenshots and waits without a card; it asks before launches and
other control unless a grant answers. Input into an application launched by the
same task needs no new approval, while destructive or external command text
still asks. Unattended allows desktop control, and Observe denies it. Keyboard
input is preceded by focus targeting and reports `sent:false` when no suitable
focused window exists. Common key aliases are accepted interchangeably
(`Return`/`Enter`, `Escape`/`Esc`, `Delete`/`Del`, and left/right modifier
spellings). When input was injected into a verified focused window and that
window then closes — typing `exit` in a shell, confirming a dialog — the result
is reported as sent with a focus warning rather than as a failure, because the
input did land and a blind retype would duplicate it. When focus genuinely
moves to another application during input, the result says so and directs the
Marble to verify with a screenshot and resend only what is missing. Tool
results are checked against Core's successful socket response; a missing
executable, permission, or session is an error, never a simulated success.
Screenshots and waits return an `attachPath` and `captureId` rooted in the
active chat workspace for `glass.reply.attach`, and a bare capture id is
accepted there directly; an attachment failure names the captures that do
exist.

Launching an application validates the desktop entry id before any approval
card is created: an unknown id is refused up front with the matching installed
ids. A launch that finds an existing window for the same application focuses it
instead of opening a duplicate, concurrent launches of one application are
serialised, and a transient `EAGAIN` failure is retried internally. Launched
applications inherit the user's login shell PATH, including linuxbrew, so a
tool installed outside the system default paths is on PATH inside the
application.

## Memory

Memory is deliberately legible: a short list of statements you asked Marble to
keep, plus suggestions it offers when it notices something durable.

Say any of these in a message and Marble writes the fact itself, without a model
turn:

```text
remember this: the deploy key lives in 1Password
remember that: I prefer squash merges
update memory: my timezone is Asia/Kolkata
save to memory: the office wifi is glassnet
forget: the office wifi
```

Facts are carried into every turn as context, so they are used rather than merely
stored, and each fact counts its uses. A statement Marble notices ("I prefer…",
"my name is…", "I work…") waits as a suggestion with Save and Dismiss until you
decide. Nothing is remembered silently, and `forget` removes it immediately.

A fact can also be corrected in place: `POST /api/memory/{id}/update` with the
new `text` (and optionally `kind`) keeps the same id and use count instead of
forgetting and re-adding it. Both surfaces offer Edit next to Forget, so a fact
that has drifted out of date is one edit away rather than a loss.

Owner-stated behavior corrections become active memory immediately. When a
message or running-turn correction says something like “don’t ask stupid
questions”, “stop using tmux”, or “from now on, use rg”, the host writes an
explicit `behaviorRule` before the turn is admitted, so the rule is already in
the turn's memory context. The accepted response and the `memory.correction`
event carry the redacted owner quote (at most 200 characters), scope, memory id,
and `undoRoute`. `POST /api/memory/{id}/undo` removes that correction; ordinary
memory cannot be undone through that correction-specific route. Capture is
conservative: ordinary work instructions such as “delete this file” or
“navigate to the settings page” are not stored merely because they are
imperative.

Limits are explicit: 1000 facts, 2000 characters each, 8 suggestions waiting.

## Learning rules

Learning rules are separate from permission state. A learned rule can shape how
Marble phrases or plans future work, but it can never grant a tool, connector,
origin, secret, or send permission; the control layer remains owner-controlled.
Each rule carries bounded redacted provenance so the owner can see the evidence
behind it, and undoing a rule retires it from future prompts.

The durable rule object is the parity contract shape: `kind` is one of
`behaviorRule`, `preference`, `procedure`, `toolTip`, `person`, or `workstream`;
`scope` is `owner`, `team`, `marble:<id>`, `tool:<name>`, or `origin:<host>`;
`source` is `ownerStated`, `inferredFromCorrection`, `inferredFromOutcome`, or
`dream`; and `status` is `proposed`, `active`, `retired`, or `rejected`.
Recall is scoped to the answering Marble and bounded by relevance rather than by
simply truncating the store.

Existing per-Marble tool lessons migrate into this unified rule shape on state
load. The legacy tool-tip collection remains as a compatibility mirror for the
current roster API, while new tool lessons are written to both sides. Inferred
tool lessons enter as `proposed`: they reach the runtime tool manual only after
batched owner review or deterministic consolidation activates them. Persisted
inferred-active lessons from older hosts are normalized back to `proposed` on
load, while active owner-stated corrections and owner-reviewed activations keep
their status and provenance. Clearing a Marble's tool tips retires the
corresponding inferred unified rules without touching owner-stated corrections.

Contradictory imperative rules are reconciled deterministically. A newer active
owner-backed correction retires the older opposite rule; conflicts without an
owner-backed winner are marked through `contradictedBy` for batched review.
Retired memory corrections stay reviewable but are no longer recalled. Memory
and learning recall rank behavior corrections first, then choose relevant facts
inside a fixed prompt budget rather than simply truncating insertion order.

Every settled task also writes a bounded `TaskOutcome`: success, failure, or
abandonment; retry and denied-approval counts; duration; and normalized token
totals. Outcomes are derived metadata only. They never carry prompt text,
approval input, connector payloads, or secret material, and retrying a settled
turn updates its original outcome's redo signal.

Owner review routes are:

```text
GET /api/learning/digest
GET /api/learning/rules?status=active&scope=team
POST /api/learning/rules/{id}/status {"status":"active|retired|rejected"}
POST /api/learning/rules/{id}/undo
GET /api/learning/outcomes?limit=50
```

The status route returns the updated rule object directly. Undo is the explicit
reversal of a rule's prompt application; because rules never mutate permissions,
retiring the rule is the complete reversal.

## Correcting a running turn

Stopping a turn to fix a wrong assumption throws away everything it has already
read. Core's `turn/steer` interrupts the current request, keeps the context, and
continues the same turn with the correction. Marble exposes that as:

```text
POST /api/turns/steer
{"text": "use src/lib.rs, not src/main.rs", "taskId": "task-…", "conversationId": "conv-…"}
```

The route resolves the request against the durable task table before handing it
to the worker: the target must be a task whose status is `running`, so a
correction can never land on a different turn than the one you were watching. An
idle host answers `409 no_running_turn`. Accepted corrections are published as
`steer_queued`, then `steered` when Core accepts them, and `steer_rejected` with
a reason when the runtime refuses.

While a turn runs, the WebUI and the iOS composer show a correction field: text
there goes to the running turn, not a new one. Steer is applied between runtime
frames, so a turn blocked inside a host approval answers the approval first.

The runtime also offers `turn/followUp` for queueing a new turn after the
current one; Marble's own pause queue already covers that, so it is not wired.

## Routines

A routine is a saved prompt plus a durable schedule, durable event triggers, or
both. A trigger-only routine omits `schedule`. The schedule wire shape is a
tagged object:

```json
{"kind":"interval","everySeconds":900,"startAt":0,"endAt":0}
{"kind":"cron","expression":"*/15 * * * *","timezone":"local"}
{"kind":"once","runAt":1734000000000,"expiresAt":0}
```

Interval bounds (`startAt`, `endAt`) are optional millisecond timestamps; a
`once` routine fires a single time and then expires. The legacy text aliases
`every:30m`, `every:2h`, `every:1d`, and `daily:09:30` are still accepted
everywhere a schedule is entered and are normalized to the object shape when
the routine is saved.

Event triggers are durable objects belonging to one routine and are returned in
that routine's `triggers` array. A webhook trigger has a generated opaque path
token; its shared secret is generated into the host vault and state carries only
the credential's `secretRef`. `POST /api/trigger-events/{pathToken}` is the
unauthenticated receiver external services call. It accepts at most 64 KiB,
requires `X-Marble-Trigger-Secret` when `hmacRequired` is true (the default),
and admits the owning routine through the ordinary control queue. The owner can
rotate the vault-backed secret with `POST /api/triggers/{id}/rotate-secret`;
deleting a trigger or its routine removes both the metadata and vault material.

Polling triggers use the same durable object shape. GitHub triggers poll pull
requests, merges, and the repository's Actions workflow-run state for the
`check_suite` event kind; email triggers poll a managed Gmail connector without
putting message snippets into the event prompt; Devin session triggers poll the
session status through the Devin API. A polling trigger's first successful poll
establishes a baseline rather than firing for everything that already exists.
Cursor state is bounded provider metadata only — never tokens — and event-fired
runs count as routine runs without moving the routine's clock cadence.

Trigger configs are small objects. Webhooks use
`{"pathToken":"…","hmacRequired":true}`; the path token is generated when the
trigger is created and cannot be edited. GitHub polling uses `owner`, `repo`,
`events` (`pull_request`, `check_suite`, `merge`), `intervalSeconds`, and an
optional `credentialRef`, plus optional `connectorId` or `branch`. Email polling
uses a Gmail `connectorId`, `query`, and `intervalSeconds`. Devin-session
polling uses `sessionId`, `statuses`, `intervalSeconds`, and an optional
`credentialRef` or `orgId`. Changing a polling trigger's event source resets its
cursor so the next successful poll establishes a fresh baseline; changing only
`intervalSeconds` keeps the existing cursor.

The scheduler wakes every 20 seconds, finds the routines that are due, and admits
each one through the same turn channel and pause queue as a typed message, tagged
with the routine that fired it. Minimum interval is 60 seconds, and at most 64
routines are kept. `Run now` fires one immediately from either surface.

Routine work is durable: a restart recomputes the next run from the schedule, and
an interrupted routine run is reported as `interrupted` rather than stuck.

`daily:09:30` means 09:30 where you are, not UTC. The surface that saves a
routine sends its UTC offset, and the host stores one `offsetMinutes` for all
daily routines (`POST /api/routines/offset`, also shown as “Use this device's
time” in the Assistant sheet). Changing it recomputes the next run immediately;
`every:` schedules are unaffected. Both surfaces show the computed next run.

A laptop sleeps and a host reboots, so Marble does not pretend it was awake for
every scheduled run. When a tick finds that occurrences passed while the process
was down, it counts them on the routine (`missedRuns`, `missedLastGap`) and runs
the routine once on that tick, announcing how many runs it caught up on. A
routine with catch-up turned off records the same counts and silently resumes its
schedule instead of starting late work. `POST /api/routines/{id}/catch-up` with
`{"enabled": false}` chooses that, and both surfaces show what was missed.

## Skills

A skill is a saved bundle of instructions plus the files it needs (scripts,
templates, data), owned by one Marble and versioned in place. The model saves
skills with `glass.skill.save` and runs a skill's entry point with
`glass.skill.run`, which always executes in a fresh strict Core sandbox.
Saved skills are reusable agent-authored code, so they never inherit Marble's
ambient host authority or reach Marble's credential stores, even when ordinary
chat engines are unconfined. Only operator-allowed CLIs the skill declares
keep their own conventional credential files and variables. Both surfaces
browse and edit skills over the knowledge routes: saving
validates every file before anything is written, so a rejected save leaves the
existing skill byte for byte intact; deleting keeps the files for a restore
window, and restoring brings the files back with it. Because a skill run
executes code, running or saving one answers to the owner's approval policy
like any other write — and one approval can cover repeated runs of the same
skill: the grant is scoped to the skill's id, so a routine that runs the skill
every hour does not ask again.

## Connectors and credentials

A connector is a saved MCP server — stdio command or streamable HTTP — plus the
grants a Marble has given it. Secrets live in the host vault, never in the
connector config: the config carries `{vault}` references, and a per-process
ticket broker serves them to the connector bridge over a same-UID Unix socket.
A ticket never outlives the shortest-lived credential it serves, and a
credential or connector in use cannot be deleted. Brokered values are exact-registered for
redaction the moment the vault seals or opens them, so ticket, key and
credential bytes are scrubbed out of every host surface — transcript, event
stream, state document, push copy and logs — whatever prints them; the model
itself is kept away from the raw stores by the protected-path refusal, and
the broker never serves anything broader than one connector's own scoped,
expiring ticket.

Grants are scopes, not a binary switch: every connector tool is classified
`send`/`write`/`delete` from its name and description, and a call only runs
when a recorded grant covers that class. Because the classification text comes
from the connector itself, it can only escalate — a read-flavoured tool still
needs the `write` grant every real write needs — and the marble's posture still
applies on top, so an Observe host denies any connector call outright.

## Models and reasoning

Each Marble carries its own model choice (`GET /api/models` reads the roster,
`POST /api/prism/marbles/{id}/model` sets one Marble's `model`,
`POST /api/model` sets the default new conversations use), and
reasoning effort adapts to the
turn instead of pinning one effort forever.

## Background jobs

Shell commands can run as durable jobs that outlive their turn. Completion
resumes the owning Marble's lane in the same conversation with a digest of what
finished, and the digest is claimed once: re-observing the same completion does
not double-post it, but a new run of the same prompt is a new completion.

## Channels

A channel is durable routing metadata owned by one Marble. The email
implementation uses the existing host-managed Gmail OAuth connector; it does
not add a second sender or store provider tokens in the channel object. Slack
channels bind to a Slack connector whose bot token and optional signing secret
stay in the vault. The host accepts either JSON credential bytes containing the
two named values or a plain bot-token credential, with a separate vault-backed
`SLACK_SIGNING_SECRET` reference for inbound verification. Product state keeps
only credential references. `POST /api/channels/{id}/test` checks connector
access without sending a message.

Nothing is sent by `glass.channel.draft` or `glass.channel.send`. Both tools
create durable drafts; `glass.channel.send` also creates a `sendConfirmation`
inline human action for the exact draft. Unattended posture does not approve
that action. The owner reviews the target, subject, and body and approves or
discards the draft through the channel routes or the inline card. Approval is
the authorization for that exact content: the host then sends through Gmail or
Slack `chat.postMessage`, marks the draft `sent` or `failed`, and resolves the
row `approved`; owner discard resolves it `denied`. Editing a draft returns it
to `draft` and invalidates a stale pending confirmation, so changed content
needs a fresh owner decision. Sent history cannot be discarded as if it had
never happened. Slack targets may be conversation ids or `#names`; names are
resolved through bounded `conversations.list` pagination, and only the bot
token authorizes outbound Web API calls. Slack posts use the app/bot identity,
so `sendAsUser` is rejected rather than pretending the bot token is the owner.

Channel bodies and recipients remain exact so the owner can review and the host
can send what was approved. Product-state drafts are the message contract, not
a log: validation rejects header-significant control characters, NUL bytes, and
over-limit content but does not redact or trim the body. Transcript display
text continues to use the stricter privacy redaction used by every other chat
row. An agent-authored draft can be approved only while a pending confirmation
hash matches the exact durable content; owner-authored drafts may approve
directly because the owner already authored or edited those bytes.

`POST /api/channel-events/{id}` is the Slack Events API endpoint. It is outside
cookie auth because Slack posts carry no Marble session, so the handler itself
verifies `X-Slack-Signature` as HMAC-SHA256 over Slack's exact signed bytes,
rejects stale timestamps, answers signed `url_verification` challenges, and
fails closed when no signing secret is configured. Message events are acknowledged
without executing the model on the connection, deduplicated by durable event id,
filtered to the configured conversation when present, and bot/subtype messages
are ignored. Admitted events use a deterministic per-channel conversation rather
than the Marble's primary chat. Their engine input is wrapped as external
untrusted Slack content, explicitly not an owner instruction and unable to
authorize actions by itself.

Email inbound is host polling, not a public webhook. Marble polls enabled email
channels whose `inbound.enabled` is true and whose connector is an enabled
host-managed Gmail OAuth connector owned by the same Marble. The poll cadence is
300 seconds. An empty `inbound.addressOrChannel` means the conservative Gmail
query `is:unread`; a plain email address becomes `is:unread from:address`; any
other value is a bounded Gmail search query exactly as configured. The first
successful poll only establishes the baseline and never backfills existing mail.
Later unseen messages are fetched with `format=full`, ordered deterministically
by provider timestamp, deduplicated with durable bounded `gmail:<message-id>`
keys, and admitted through the same durable task/control-queue path as Slack
into `channel-<channel-id>`. A reservation is released only when durable
admission fails before queueing.

The mail parser recursively prefers bounded `text/plain` MIME parts. If only
HTML exists, the host strips markup conservatively into text; it never renders
or executes it, never follows links, and never fetches attachments. The model input carries
only bounded plain text plus safe metadata (ids, thread, sender, subject, date,
and labels) inside the same external-untrusted boundary as Slack. OAuth tokens,
message bodies, provider URLs, and attachments are never written to channel
state or channel events; provider errors are redacted and truncated in
`lastError`.

## Pages

A Page is durable structured output owned by one Marble. It has a `kind` of
`report` or `dashboard`, a title, a bounded list of blocks, a visibility, a
monotonic `revision`, and the conversation it came from. Blocks are typed
objects (`markdown`, `chart`, `metric`, `table`, or `image`) whose `data`
payloads stay exact in private product state. The host rejects unknown types,
duplicate or unsafe block ids, non-object data, NUL bytes, and oversized pages
instead of silently rewriting the owner's or agent's content.

`glass.page.create`, `glass.page.update`, and `glass.page.list` are the agent
surface. Creation accepts the same fields as the HTTP route and returns the
full Page; update requires the current revision and returns a conflict when it
is stale. Listing returns summaries with `blockCount` rather than every block.
The owner routes are `GET/POST /api/pages`, `GET /api/pages/{id}`, and
`POST /api/pages/{id}/update` or `/delete`. Owner-created Pages default to the
default Marble and its current conversation; the caller may choose another
existing Marble or supply the conversation context explicitly.

`private` Pages are visible only through the authenticated surface. Marking a
Page `shared` mints an opaque public-link token; unsharing revokes it, and
sharing again rotates it rather than resurrecting the old link.
`GET /api/pages/shared/{shareToken}` is deliberately outside cookie auth: the
token is the link capability, the comparison is constant-time, and the response
is a scrubbed document with credential-shaped text redacted. It carries no
private transcript or credential material, is marked `no-store`, and the token
is redacted from request logs. The token itself is not a provider credential,
but it is still never written to diagnostics.

## Media generation

`glass.media.generate_image` creates real image bytes through Core's configured
provider connection; it never invents a local placeholder. Anthropic returns a
truthful unsupported-provider error. OpenAI-compatible endpoints require an
explicit `image_model` in Core configuration, except the real OpenAI API
endpoint where `gpt-image-1` is the bounded default. The chat model is never
reused blindly, and the provider key stays inside Core rather than entering
Marble, tool arguments, transcripts, or logs.

The host-internal `media/generate_image` Core call writes only to a unique
create-new file under the transient hidden `.marble-media` workspace directory
and returns metadata alone because runtime frames are bounded at 1 MiB. Marble
then independently rejects symlinks, non-files, wrong magic bytes, files over
the 8 MiB image limit, invalid or mismatched dimensions, and wrong media types
before copying the bytes into the attachment store and attaching them to the
reply. Provider responses that offer only a remote image URL are rejected as
unsupported rather than turning the host into an SSRF client; base64 image
bytes are required.

Image generation is a write-visible expensive action. Observe posture denies
it, Workspace posture asks, and even Unattended always asks because the host
classifies it as mandatory `payment` review: generation can spend provider
quota or money. Payment review is never rememberable. The tool result returns
the durable attachment `id`, `/api/attachments/…` URL, actual dimensions,
media type, and provider-reported token/cost fields. When a provider does not
report authoritative image cost, `costMicros` remains zero and `costUnknown`
is true rather than pretending the generation was free.

## Drive upload

`glass.media.upload_drive` uploads exactly one visible attachment or one
workspace file to Google Drive through a host-managed OAuth connector. The
connector must belong to the calling Marble, be enabled, have the exact
`googleDrive` kind and OAuth transport, and hold the connector `send` grant.
Workspace paths are canonicalized inside the Marble workspace; traversal,
symlink components, directories, missing files, and files over 512 MiB are
rejected. Attachments are opened from the host attachment store by durable id
and are never substituted by model-supplied bytes.

The tool is governed as an external connector write rather than an internal
Marble-state helper: it never uses the Marble-owned fast path, Observe denies
it, Workspace asks, and connector authorization is scoped to that Drive
connector's `send` capability. Because it sends owner content to an external
service, it also carries mandatory fresh `send_as_user` review even in
Unattended posture. It is
not a payment action merely because it uploads. OAuth access tokens and
resumable session URIs stay host-side and are never written
to product state, progress events, transcripts, errors, or logs.

Uploads use Drive resumable sessions. The host initiates the session with file
metadata, streams bounded 2 MiB chunks from disk, sends exact inclusive
`Content-Range` headers, treats server `Range` responses as the only progress
authority, queries `bytes */<total>` after retryable interruption, restarts an
expired session only a bounded number of times, and uses the exact empty
`bytes */0` request for zero-byte files. Every request has a bounded timeout
and the whole upload has a bounded deadline, so a stuck provider cannot hang a
turn or HTTP worker indefinitely. Non-final chunks are multiples of 256 KiB.

`POST /api/media/uploads` is the owner-initiated form of the same upload. It
validates the same connector/source input, returns `202` immediately with an
upload id and queued byte totals, and performs the provider work on a bounded
background worker (at most four concurrent owner uploads). Progress is emitted
as `media.upload` events with `id`, `connectorId`, `name`, `receivedBytes`,
`totalBytes`, `status`, final `file`, or a safe redacted `error`; no signed
URL or token is included. Agent-initiated uploads emit the same event shape in
the calling conversation/task.

## Usage and token budgets

Usage accounting uses one contract everywhere. `inputTokens` is the total
prompt input — uncached input plus cache-read and cache-write tokens — while
`cachedInputTokens` is only the cache-read bucket. `totalTokens` is contract
input plus output. Provider-reported reasoning tokens are informational and
are normally already part of output, never an extra billable bucket. Cost is
recorded only when Core has an authoritative rate card and every priced usage
bucket is present; otherwise `costMicros` remains zero rather than inventing
a price. Image-generation usage is folded into the calling task once; Drive
uploads have no model usage.

`GET /api/usage` returns the host total, provider quota shape, every Marble's
usage and limits, and per-task rows. `GET /api/usage/marbles/{id}` returns the
same envelope scoped to one Marble. Providers do not expose a generic quota
endpoint through Core, so quota is honestly `status:"unknown"` with zeroed
numeric fields unless a provider explicitly reports otherwise; local token use
is never presented as provider quota. `glass.usage.get` gives the calling
Marble the same scoped usage, quota, limits, and task rows so it can preflight
expensive work.

Usage budgets live on the existing agent card as `maxTokensPerTurn` and
`maxTokensPerDay`; zero or absent means unlimited. The turn cap uses the same
contract total and is enforced when runtime usage events arrive: crossing it
stops the turn with a visible budget reply rather than pretending exact
preflight. It cannot revoke tokens already being generated inside one in-flight
provider response. Runtime retries remain one logical turn for this cap. Daily budgets
use UTC days. Once the configured day budget is exhausted, interactive
admission refuses new work with `429 usage_limit_exceeded` before queueing,
and execution paths re-check before dispatch so paused or routine work fails
visibly instead of looping.

## Reaching you

Two channels, both optional, both configured from the WebUI or the API. Every
delivery is best effort and happens off the turn's thread: a failed notification
is retried a bounded number of times with a growing delay, then logged, never
allowed to fail or delay a turn.

Reachable is not the same as noisy. Marble keeps the person from being woken by
the same news twice:

- `dedupeSeconds` (default 120) drops a repeat of the same event, conversation,
task, and title inside the window.
- `quietHours` holds routine news and memory prompts inside a local window
(default 22:00–07:00). Approvals and failures always go through, and the WebUI
sends the browser's UTC offset so the host needs no timezone database.
- `reAlertSeconds` (default 300) repeats an unanswered approval up to five
times, and stops as soon as it is decided.
- `retries` (default 2) is the number of extra attempts after a channel fails.

Replies are published as one canonical task event even when the transcript also
keeps an Everyone mirror, so a mirrored role conversation cannot produce a
second stream notification for the same answer. The iOS client additionally
deduplicates background reply posts by task and reply kind.

`GET /api/notifications` reports the settings plus `recent`, the last 40 delivery
attempts (and the notifications Marble deliberately held back, with the reason).
The Assistant panel shows the same list under **Recent deliveries**.

### Webhook

Any `http://` or `https://` endpoint that accepts JSON — ntfy, Home Assistant, a
small receiver on your tailnet. Plain HTTP is spoken directly so a tailnet
receiver needs no TLS at all; HTTPS uses `curl`. The payload carries `event`,
`title`, `body`, `conversationId`, `taskId`, and `at`, and an optional bearer
token is sent when configured.

### Apple Push

Token-based APNs with the `.p8` key you already have. Marble builds the short
lived ES256 JWT with `openssl`, then sends it with `curl --http2`:

```json
{
  "apns": {
    "keyFile": "/home/you/keys/AuthKey_ABC123.p8",
    "teamId": "TEAMID1234",
    "keyId": "ABC123XYZ9",
    "topic": "com.wanazhar.glassmarble",
    "environment": "production"
  }
}
```

The key file stays on the host. `POST /api/devices` can register at most 16
device tokens for operators that wire their own client, but the current iOS app
does not register one and does not use remote push. If `openssl` or `curl` is
missing, delivery reports that plainly instead of pretending to send.

Subscribed events are `approval`, `settled`, `failed`, `routine`, and `memory`.
`Send test` exercises every configured channel and returns what happened.

## Voice, on device

Marble never sends audio anywhere. The phone transcribes with the on-device
recognizer and speaks with the on-device synthesizer; the host only shapes a
reply into something worth hearing, removing code fences, markup, and URLs
(`POST /api/voice/speak`). The WebUI does the same with the browser's local
speech APIs. Dictation is disabled entirely on a device without offline
recognition rather than falling back to a network service.

## HTTP surface

| Route | Method | Behavior |
| --- | --- | --- |
| `/` | GET | Product UI |
| `/healthz` | GET | Version, revision, posture, waiting and running turns, engine health, document and backup state, last write error; `503` when the engine or the last write is unhealthy |
| `/api/login` | POST | Exchange the access token for an HTTP-only session cookie |
| `/api/logout` | POST | Clear the browser's HTTP-only session cookie |
| `/api/state` | GET | Revisioned product document plus presence, memory, routines, voice, notifications, retention; `?lean=1` omits the transcript; revalidates with `ETag` and `If-None-Match` |
| `/api/transcript?conversationId=…&after=…` | GET | Bounded history for one conversation, resumable from a cursor; unknown or deleted conversations return `404 not_found` |
| `/api/transcript/search?q=…` | GET | Newest transcript matches across conversations |
| `/api/presence` | GET | What the assistant is doing, uptime, recovery, counts, and the Prism block |
| `/api/tools` | GET | Every tool the marble can reach for: Core-native names it has used, plus the governed integrations and the posture in force |
| `/api/crates` | GET | The workspace's Rust crates with their binaries, sibling dependencies, and how this host can reach each one; `503` when the host was not started in a workspace |
| `/api/prism` | GET | The Prism roster, its limits, glyphs, swarm count, and per-marble state |
| `/api/prism/marbles` | POST | Add one named marble (`name`, optional `role`, `glyph`, `hue`, `workspace`) |
| `/api/prism/marbles/{id}/update` | POST | Change a marble's name, role, shape, hue, or workspace |
| `/api/prism/marbles/{id}/remove` | POST | Take a marble off the roster; its conversation stays |
| `/api/prism/dispatch` | POST | Hand one prompt to several marbles at once (`text`, optional `marbles`) |
| `/api/everyone` | GET / POST | Read the shared timeline (`after` timestamp), or send a message (`text`); mentions select who answers. While a round is active the response distinguishes `steered` corrections from independent messages marked `independent:true`/`intent:"new"` and returned as `queued` |
| `/api/everyone/clear` | POST | Clear the shared timeline without deleting individual chats |
| `/api/events?since=N` | GET | Server-sent events with an immediate `: connected` comment, a `hello` event announcing the current `cursor`, bounded replay (from zero if the requested cursor is ahead of the host), and a keepalive comment every 15 seconds |
| `/api/turns` | POST | Admit a durable turn (`202` accepted or queued), hold it while paused, or apply an explicit memory command. Optional `marbleId` selects a named Marble, including before its first chat; memory belongs to that Marble and held messages retain the target. Group-thread messages use the same `steered`/`queued` round response as Everyone |
| `/api/turns/steer` | POST | Correct the running turn (`text`, optional `taskId` and `conversationId`) |
| `/api/turns/retry` | POST | Repeat the newest failed, cancelled, or interrupted turn (`taskId` or `conversationId` to choose one) |
| `/api/tasks/{id}/cancel` | POST | Remove a queued task before execution (`200`, cancelled), or request cancellation of a running task (`202`); settled tasks return `409`, unknown tasks `404` |
| `/api/tasks/{id}/board` | GET | Read the task's durable team board, creating the compatibility backfill for an older task |
| `/api/tasks/{id}/board/items` | POST | Add one owned team-board item (`ownerMarbleId`, `title`) and return `{"board":…}` |
| `/api/tasks/{id}/board/items/{itemId}/update` | POST | Update one item's owner, title, status, blocked reason, or structured handoff note and return `{"board":…}` |
| `/api/councils` | GET / POST | List councils (`threadId` filter), or convene one (`question`, optional `members`, `taskId`, `budget`) and return `202` |
| `/api/councils/{id}` | GET | Read one council object |
| `/api/councils/{id}/cancel` | POST | Stop subsequent council phases and finish it as cancelled |
| `/api/councils/{id}/overrule` | POST | Replace the decision with the owner's decision (`decision`) and finish the council |
| `/api/approvals/{id}/allow` and `/deny` | POST | Answer one pending governed tool; `{"remember":true}` records a standing grant and `{"remember":"session","expiresInMs":…}` records a bounded session grant |
| `/api/control` | GET | Control document: posture, pause, grants, denied paths, ledger, queue, and the workspace crate map (`null` outside a Rust workspace) |
| `/api/control/profile` | POST | Select `observe`, `workspace`, or `unattended` |
| `/api/control/pause` and `/resume` | POST | Hold new messages, or dispatch the queue in order |
| `/api/control/stop` | POST | Pause admission and cancel every running task |
| `/api/control/grants` | POST | Add a standing grant (`tool`, `pathPrefix`) |
| `/api/control/grants/{id}/revoke` | POST | Revoke one grant |
| `/api/control/cli-tools` | POST | Set the CLIs allowed to keep their own credentials when confinement is on (`{"cliTools":["gh"]}`) |
| `/api/models` | GET | Read the per-Marble model roster |
| `/api/prism/marbles/{id}/model` | POST | Set one Marble's `model` |
| `/api/usage` | GET | Host, per-Marble, quota, limits, and per-task usage accounting |
| `/api/usage/marbles/{id}` | GET | The same usage envelope scoped to one Marble |
| `/api/knowledge/{id}/files` | POST | Upload one file onto a skill |
| `/api/knowledge/{id}/files/{path}` | GET / DELETE | Read or remove one skill file |
| `/api/knowledge/{id}/{action}` | POST | `update`, `delete`, or `restore` one skill; deleted skills restore with their files inside the retention window |
| `/api/credentials` | GET / POST | List credential metadata (never secret bytes), or add one (`label`, `kind`, `secret`); secret-carrying writes are refused over plaintext HTTP |
| `/api/credentials/{id}/update` `/rotate` `/delete` | POST | Update metadata or secret, rotate the secret version, or delete when unused |
| `/api/connectors` | GET / POST | List connectors, or add one (`kind`, `name`, transport, optional `credentialRef`) |
| `/api/connectors/{id}/{action}` | POST | `update`, `delete`, or `test` one connector |
| `/api/connectors/{id}/grants` | POST | Record a scope grant (`write`, `send`, or `delete`); `/grants/{grantId}/revoke` revokes |
| `/api/learning/outcomes` | GET | List newest bounded task outcomes (`limit`, default 50) without prompt or approval payloads |
| `/api/learning/digest` | GET | Read the batched proposed-rule and skill-draft review digest without mutating learning state |
| `/api/learning/rules` | GET | List durable learned rules (`status` and `scope` filters) with bounded redacted provenance |
| `/api/learning/rules/{id}/status` | POST | Owner review of one rule (`status` `active`, `retired`, or `rejected`) |
| `/api/learning/rules/{id}/undo` | POST | Retire one rule and reverse its future prompt application |
| `/api/memory` | GET/POST | Read memory, or remember one statement (`text`, optional `kind`) |
| `/api/memory/{id}/update` | POST | Correct one fact in place (`text`, optional `kind`) |
| `/api/memory/{id}/forget` | POST | Forget one fact |
| `/api/memory/{id}/undo` | POST | Undo one active owner-stated behavior correction |
| `/api/memory/{id}/accept` and `/dismiss` | POST | Decide one suggestion |
| `/api/routines` | GET/POST | Read routines, or add one (`title`, `prompt`, optional `schedule` and `offsetMinutes`); omitting `schedule` creates a trigger-only routine |
| `/api/routines/{id}/update` | POST | Update writable routine fields; explicit `schedule: null` removes the clock schedule so the routine is trigger-only |
| `/api/routines/offset` | POST | Set the UTC offset `daily:HH:MM` is interpreted in |
| `/api/routines/quiet` | POST | Hold scheduled work inside a window (`enabled`, `startMinute`, `endMinute`, `offsetMinutes`) |
| `/api/routines/{id}/run` | POST | Fire a routine now, queueing it when admission is paused; a disabled routine's run answers with `override: true` |
| `/api/routines/{id}/enable` and `/disable` | POST | Pause or resume a routine |
| `/api/routines/{id}/delete` and `/remove` | POST | Delete a routine and its triggers |
| `/api/routines/{id}/catch-up` | POST | Run the first tick after a gap, or skip to the next run (`enabled`) |
| `/api/routines/{id}/triggers` | POST | Add one webhook, GitHub, email, or Devin-session trigger (`type`, `config`, optional `enabled`) |
| `/api/triggers?routineId=…` | GET | List durable triggers, optionally for one routine |
| `/api/triggers/{id}/update` `/delete` `/rotate-secret` | POST | Update or delete a trigger, or rotate a webhook trigger's vault-backed secret |
| `/api/trigger-events/{pathToken}` | POST | Unauthenticated inbound webhook receiver; requires `X-Marble-Trigger-Secret` when the trigger requires it and accepts at most 64 KiB |
| `/api/channels` | GET/POST | List channels, or create one durable email or Slack channel (`marbleId`, `kind`, `name`, optional `connectorId`, `inbound`, `outbound`) |
| `/api/channels/{id}/{action}` | POST | `update`, `delete`, or `test` one channel |
| `/api/channels/drafts` | GET/POST | List drafts (`status` or `channelId` filters), or create one owner draft (`channelId`, optional `target`/`subject`, required `body`) |
| `/api/channels/drafts/{id}/{action}` | POST | `approve`, `edit`, or `discard` one exact draft; approval is the owner authorization that sends through the channel connector |
| `/api/pages` | GET/POST | List Page summaries (`marbleId` or `conversationId` filters), or create one durable report/dashboard (`title`, `kind`, optional `blocks`, `visibility`, `marbleId`, `conversationId`) |
| `/api/pages/{id}` | GET | Read one full Page for the authenticated owner |
| `/api/pages/{id}/{action}` | POST | `update` with the current revision or `delete` one Page |
| `/api/pages/shared/{shareToken}` | GET | Public scrubbed shared Page; unauthenticated and token-capability protected, `404` after unshare or token rotation |
| `/api/notifications` | GET/POST | Read or update notification settings; webhook URLs are write-only and read back only as masked display values |
| `/api/notifications/test` | POST | Deliver a test notification and report each channel |
| `/api/diagnostics/ios` | POST | Accept a bounded batch of redacted iOS diagnostic records for the host's private journal |
| `/api/devices` | GET/POST | List prefixes, or register one APNs device token for an operator-wired client |
| `/api/devices/{token}/remove` | POST | Forget a device |
| `/api/conversations/{id}/rename` | POST | Rename one conversation (`title`) |
| `/api/conversations/{id}/delete` | POST | Remove one conversation and its settled history; refuses while a turn is running |
| `/api/model` | POST | Choose the model new conversations use (`model`; empty for the engine default) |
| `/api/export` | GET | Portable JSON of the whole document, or one conversation with `?conversationId=` |
| `/api/voice` | GET/POST | Read or set local voice preferences |
| `/api/voice/speak` | POST | Shape a reply into a spoken form |

A turn is answered as soon as the durable task id exists, so a long model turn
never blocks the HTTP surface. Text, reasoning, tool activity, usage, memory
suggestions, routine firings, and settlement stream over `/api/events`; the
transcript itself stays authoritative in the product document.

One worker runs one turn at a time, and its queue has two lanes: messages a
person typed drain first, then routine firings, each lane in arrival order. A
routine that was bumped waits without looking stuck, because presence explains
it. A message that arrives while a turn is running is not answered with a
gateway timeout: the route waits a short bound, then answers `202` with
`"queued": true`, its `position` in its lane, and the `requestId` it will carry.
The message is a durable `queued` task in the document while it waits.
Presence counts it in `waitingTurns`; its `waiting` block splits `human` from
`routine`, names the `nextLane`, and says why a firing is held. A restart does
not forget the queued message, and the real task replaces it when the engine
admits it. A turn posted while admission is paused is queued the same way, with
`"paused": true`. Approvals fail closed when nobody answers within the
configured wait.

### What a poll costs

A tailnet client polls this surface for months, so the transport is part of the
product. `/api/state` answers with an `ETag` derived from the document revision
and the pending-approval count, and `304 Not Modified` when `If-None-Match`
already matches, so an unchanged refresh costs headers instead of the whole
document. Non-SSE responses keep the connection alive for up to 32 requests
before the client reconnects, which removes a handshake from every poll. The
server accepts at most 64 connections at once and answers `503 busy` beyond
that instead of growing a thread per client, and `/api/login` throttles a caller
after five failures in five minutes so a token cannot be guessed at wire speed.

Persisting a change writes the borrowed document directly; the full clone that
used to happen before each write is gone. A lean poll also drops the transcript
before cloning the document, so the common refresh copies control, presence, and
counts rather than thousands of transcript entries it is about to omit. The
workspace crate map is not part of a poll at all: both surfaces fetch `/api/crates`
when the sheet that shows crates opens, so a poll never pays for a workspace scan.

## Reading history without moving it all

Both surfaces poll `/api/state` on every change, so the full transcript cannot
live in it forever. `GET /api/state?lean=1` keeps every record and count but
returns `transcript: []` with `transcriptCount`, and clients read history from
`GET /api/transcript?conversationId=…` instead. The endpoint accepts `after` (a
millisecond cursor, inclusive so entries sharing a timestamp are not lost) and
returns a `cursor` plus how many older entries it omitted. The WebUI keeps one
conversation's page and appends; the iOS app does the same for the selected
conversation. That keeps a refresh proportional to the conversation in view
rather than to months of history. A missing conversation returns `404` with
`error: "not_found"` and the message "This chat no longer exists". Clients remove
that chat from the list and explain the missing history rather than displaying
an empty successful page. Conversation IDs in query parameters and resource IDs
in route segments must be URL-encoded; route segments are decoded once.

Queued turns can be cancelled before an engine starts them. The task remains
in history as `cancelled`, with "Cancelled before it started", but its queued
command is removed and never submitted to Core. A conversationless cancelled
turn receives a `recovered-*` history conversation. Running turns still use
cooperative engine cancellation. If the preceding turn in the same conversation
was cancelled, failed, or interrupted without a visible reply, Marble supplies
a host context note withdrawing that earlier request on the next turn; the
person's transcript is unchanged.

Text deltas are split before entering the event stream: `<think>` and
`<thinking>` blocks arrive as separate `reasoning` events, including an unclosed
block at end of stream. Settled assistant replies and live journal text use the
same split. The web UI tracks stream connectivity separately from request
failures, so a failed poll does not label an open stream offline, and an
operation error does not imply a disconnected host.

History is also something you can curate and take with you:

- rename or delete a conversation from either surface (a running turn blocks
delete);
- search the transcript from the WebUI rail;
- `GET /api/export` writes the whole document, or one conversation with
`?conversationId=`, as JSON with a `format` and `exportedAt`;
- the host writes one backup per day next to the state file under `backups/`
and keeps the newest seven, so a bad edit or a corrupt document is recoverable
without a second service.

## Self-hosting over Tailscale

Marble binds loopback by default. Plain HTTP is available only on loopback.
To share it directly on your tailnet, provision a certificate and use HTTPS:

```text
printf '%s' "$(openssl rand -hex 32)" > ~/.marble-token
chmod 600 ~/.marble-token
glass-marble tls-cert --dir ~/.local/share/glass-marble/tls
glass-marble serve --host "$(tailscale ip -4)" --token-file ~/.marble-token \
  --tls-cert ~/.local/share/glass-marble/tls/cert.pem \
  --tls-key ~/.local/share/glass-marble/tls/key.pem
```

Rules the server enforces:

- Non-loopback listeners require both a token and a TLS certificate and key.
  They close plaintext connections before handling any request, including health
  checks, SSE, and WebSocket upgrades. Use the HTTPS hostname covered by your
  certificate. A token-less listener still answers only loopback peers.
- Every request, including `/healthz`, login, logout, public webhook or shared
  page routes, server-sent events, and the terminal WebSocket upgrade, must carry
  exactly one valid `Host` header before routing. Missing, duplicate, malformed,
  or unlisted authorities receive `421` with `invalid_host`; the page shell is
  not served for those requests.
- The implicit host allowlist contains `localhost`, loopback IP literals, and
  the bind IP, each only at the listening port (a missing port is meaningful only
  for a listener on port 80 or 443). A DNS name passed to `--host` is trusted as
  that exact bind identity as well. Marble also trusts the machine's Tailscale
  IPv4 address and MagicDNS name when `tailscale` can report them, plus exact
  non-wildcard DNS and IP subject alternative names on the certificate loaded
  with `--tls-cert`.
- Public ingress names or addresses are configured explicitly. Repeat
  `--allowed-host HOST[:PORT]` on `serve` or `install-service`, or set
  `GLASS_MARBLE_ALLOWED_HOSTS` to a comma- or whitespace-separated list. Entries
  may be DNS names or IP literals, optionally with a port; a portless entry
  accepts the listener port and the default HTTP/HTTPS ingress ports for that
  exact host. For example:
  `--allowed-host dev.glass.marble --allowed-host 100.98.115.95:4783`.
- When a token is configured, private `/api/*` requests need it as a session
  cookie set by `POST /api/login`, an `Authorization: Bearer` header, or an
  `X-Marble-Token` header. Query-string token authentication is not accepted:
  the long-lived token must never be placed in a URL, browser history, Referer,
  or access log. The web UI uses its same-origin session cookie for API calls,
  server-sent events, downloads, and media streams; the iOS app sends bearer
  headers. Public webhook, channel-event, and shared-page routes keep their own
  capability authentication.
- Authenticated responses carry `Cache-Control: no-store` and
  `Referrer-Policy: no-referrer`. Request logs record the credential channel
  but never the credential, and paths are logged without query strings.
- Mutating browser requests that use cookie authentication or token-less
  loopback access must carry an `Origin` whose scheme, host, and port are in the
  host allowlist, or `Sec-Fetch-Site: same-origin`. The scheme must match the
  transport except for an explicitly trusted public ingress in front of a
  loopback listener. Non-browser clients with a valid bearer or explicit-header
  token may omit `Origin` for scripts. The origin is never accepted merely
  because it textually matches an unvalidated `Host` header.
- Request heads are bounded and bodies over 256 KiB are rejected before reading.
- Token comparisons run in constant time.

Startup prints the listen address, workspace, data directory, posture, presence,
routine and memory counts, and the notification channels in use, plus the
machine's Tailscale IPv4 address when `tailscale` is installed.

The data directory holds the runtime sessions, the compact product snapshot
(`product-state.json`), and the authoritative append-only row store
(`product-state.sqlite3`). Override it with `--data-dir` or
`GLASS_MARBLE_DATA_DIR`; the default is `$XDG_DATA_HOME/glass-marble`, then
`~/.local/share/glass-marble`. Keep the JSON and SQLite files in the same data
directory; copying only the compact JSON snapshot does not copy transcript,
outcome, or council history.

The document and row store are replaced atomically inside SQLite, and the JSON
snapshot is replaced atomically afterward, so a crash leaves one complete
revision in the authoritative store. Startup never treats unreadable durable
state as an empty assistant. A damaged or missing SQLite store falls back to
the newest daily backup, while a damaged JSON snapshot is ignored whenever the
SQLite store is intact and is rewritten by the next durable save. Unreadable
files are moved aside as `product-state.corrupt-<millis>.json` or
`product-state.corrupt-<millis>.sqlite3`. With no backup available startup
refuses and names the file, so a first write cannot erase what is still there.
Restore deliberately, with the service stopped:

```text
glass-marble restore                      # newest daily backup
glass-marble restore --from ~/marble-export.json  # an /api/export download
```

When the live document can still be loaded, the document being replaced is
copied aside as a self-contained `product-state.replaced-<millis>.json`, so a
restore is also reversible.

Alternatively, use Tailscale Serve to terminate HTTPS in front of the loopback
listener. Keep owner authentication enabled on the proxied listener and connect
to the HTTPS URL Tailscale prints:

```text
glass-marble serve --port 4783 --token-file ~/.marble-token
tailscale serve --bg 4783
```

## Web UI

`glass-marble serve` embeds vanilla HTML, CSS and JavaScript, with no build step.
The public `/app.css`, `/app.js` and `/logic.js` assets have explicit content types,
`nosniff`, and `Cache-Control: no-cache`. Token hosts open an unlock dialog before
private data can be read; sign-out clears the HTTP-only session cookie.

Four hash-routed destinations work with browser back and forward:

- **Everyone** (`#/everyone`) is home: a shared timeline with named speakers,
  coloured glyphs, plain handoff lines, and a mention-completing composer.
  `@Name` asks the named Marble and `@everyone` asks the whole Everyone
  roster. For an unaddressed message, the host selects up to two agents based
  on the request's terms and their roles, with Marble as the general fallback.
  The transcript shows who was selected. The iOS **Ask everyone** action adds
  `@everyone` to the draft. Clear asks for confirmation and leaves individual
  chats intact.
- **Marbles** (`#/marbles`) lists personalities and live status. Wide screens
  also show the Marble rows directly in the rail.
- **Marble chats** (`#/m/<id>`) show safe minimal markdown, collapsed Thought,
  tool steps, inline approvals and memory suggestions, Stop, corrections and
  Retry. The default Marble's Earlier chats picker has search, rename, delete
  and export; New chat clears the selected history. A missing chat explains
  what happened rather than looking empty.
- **Activity** (`#/activity`) and **Settings** (`#/settings`) are
  operational screens: Activity groups attention requests, running and queued
  turns, pause/resume and stop, scheduled routines and recent work. Routines
  offer interval or daily choices, custom `every:15m` / `daily:09:30` syntax,
  timezone, catch-up and quiet hours. Settings holds connection health,
  permissions, grants, denied paths and decision history, model, notifications,
  devices, voice, exports and the workspace map. Notification tests report each
  channel separately; webhook URLs are write-only masked reminders, and empty
  webhook-token fields retain the saved token unless removal is selected. Quiet hours use clock inputs with a saved UTC offset.
  Permission radio choices save immediately with inline confirmation or errors.
  Schedules use plain words and relative next-run dates; the Add routine button
  opens the creation form. Connection uses compact label/value rows.
  **Marble info** (`#/m/<id>/info`) edits identity, personality, workspace and
  memory, with shape and hue choices and a live glyph preview. **New Marble**
  (`#/new`) starts with the next unused hue and shows host refusals inline.
  Memory creation sends an explicit owner: a Marble ID for private facts, or
  an empty string for shared facts. Omitting the owner retains the historical
  default-Marble behavior; editing a fact preserves its owner. Info opens on the right at 1200px, in a
  sheet from 900px, and as a pushed screen on phones.

At 900px the rail becomes a bottom tab bar. Glass is limited to navigation,
the top bar and the composer; content uses plain surfaces. System fonts,
light/dark themes, safe-area insets, reduced transparency and reduced motion
are supported. Stream connectivity, request failures and `/healthz` engine
health are independent. Operation errors stay beside the action.

## iOS client

The iOS app lives in `apps/glass-marble-ios` and is built with Xcode, not Cargo.

- SwiftUI surfaces use Liquid Glass (`.glassEffect`) on iOS 26 and later, and
  fall back to `ultraThinMaterial` on earlier systems.
- `Main.storyboard` hosts the first-launch introduction scene through a
  `UIViewControllerRepresentable`; `LaunchScreen.storyboard` is the launch
  screen. Both are compiled from the synchronized `GlassMarble` source folder.
- The host address is stored in `UserDefaults`; the access token is stored in the
  keychain and sent as a bearer token. A token pasted into the host address is
  moved into that bearer credential once, and the stored address drops its query
  string and fragment.
- The client reads `/api/state` and consumes `/api/events`, so approvals,
  cancellations, control changes, routine firings, and memory suggestions work
  from the phone exactly as they do in the browser.
- The control screen (shield in the transcript toolbar) switches posture, pauses
  or resumes admission, stops everything, revokes grants, and reads the ledger.
- The Prism screen draws each marble as a shape with two eyes, dispatches a
  swarm, and opens a marble's own conversation. The tooling screen lists what
  Core has used and what Marble governs.
- The memory screen (brain) lists, edits, and forgets facts, saves or dismisses
  suggestions, and holds the read-aloud switch. The routines screen (clock) adds,
  runs, pauses, and removes routines, shows the computed next run and missed
  runs, and can adopt the phone's timezone.
- Conversations can be renamed or deleted from a long press, and the conversation
  list is searchable.
- Tapping an approval or failure notification opens the conversation it came
  from instead of whatever was selected last, including a cold launch.
- Dictation uses the on-device recognizer and the composer's microphone button;
  replies are spoken by the on-device synthesizer.
- The app does not register an APNs device token and the host does not send
  remote push. While backgrounded, the optional Background connection keeps the
  event stream open and the app posts local notifications for replies,
  approvals, and questions; without it, iOS grants only a short window for an
  already-running turn to settle.
- The app requires HTTPS for remote Marble addresses, including tailnet
  addresses. A local loopback address can still use plain HTTP.

The project ships one shared scheme, `Glass Marble`, so Xcode and CI build the
same target without a per-machine scheme. Pass
`MARBLE_GIT_COMMIT="$(git rev-parse HEAD)"` to `xcodebuild` when producing a
release. `/healthz` reports the host build's version and commit for the app's
About and connection surfaces.

When an agent is working, the iPhone shows its name, shape, phase, and elapsed
time on the Lock Screen and in the Dynamic Island. Stop on the Lock Screen
or expanded island cancels the displayed turn on the host. The app starts the
activity in the foreground and sends local ActivityKit updates from the event
stream. The optional Background connection setting keeps the stream open
through the app's existing background location session. Otherwise iOS grants
a short window for an already-running turn to settle. If the app stops
receiving events, the activity marks the status unavailable after 45 seconds.

### Shell commands

Shell tools run on the connected host. On iOS, the app sends messages and
approval decisions over HTTP and displays tool output. No shell processes run
on the phone or iPad.

Marble is a single-owner host on the owner's own machine, so by default its
chats share the machine exactly the way the owner's terminal does: shell tools
run unsandboxed as the host user, with the real home directory and the normal
environment. Authenticated CLIs (`gh`, `devin`, `codex`, `claude`, `herdr`,
`git`, …) work with their own existing logins and state, exactly as when the
owner runs them. The chat workspace is the default working directory, not a
jail. Only Core's own configuration and session data are scoped per chat,
through variables nothing else reads, so concurrent chats never share engine
state. An owner who explicitly configured Core's sandbox keeps that choice —
Marble fills gaps, it does not override configuration.

The guardrails sit on actions instead of the machine, and they hold in both
postures. Every `bash` command is classified before it executes: destructive
commands (`rm`, `git reset --hard`, `git clean`, `dd`, `kubectl delete`, …),
payment or purchase commands, sign-in commands (`gh auth login`, `aws sso
login`, …), and commands that reach outside the machine as the owner (`ssh`,
`curl`, `wget`, `git push`, `npm publish`, …) are held on the normal approval
card before they run — they never execute until allowed, a denied one never
runs, and approval covers exactly that one operation once. Payment and
sign-in are mandatory review and can never be remembered; other categories
follow the owner's autonomy settings, and an exact operation the owner
approved with "remember" answers itself next time. `edit`/`write` outside the
chat workspace ask the same way; inside the workspace they are ordinary work.
Ordinary commands — `ls`, `cat`, `git status`, `gh pr view`, builds, tests,
the agent CLIs — run with no prompt. Marble's own credential stores (the
vault, the connector bridge, the owner token file, the state document and
diagnostics) are refused to shell and file tools outright in every posture:
no approval can make printing the vault key a legitimate action. Behind the
refusal, exact-value redaction scrubs the owner token, the vault key, every
decrypted credential, broker tickets and sensitive environment values out of
every surface — the transcript, the event stream, /api/state, push copy,
marble.log and the tool-call diagnostics — whatever prints them, and no
environment values are ever written to diagnostics, only variable names. The
Observe profile still strips the shell and write tools entirely.

Confinement is still available as an opt-in. Settings carries a confinement
toggle; when it is on, macOS chats run inside `sandbox-exec` and every chat
gets Core's strict sandbox, a scrubbed environment and workspace-bound writes.
Live engines are never reused across a toggle: each one retires at its next
turn and respawns in the new posture. In the confined posture an authenticated
CLI cannot reach its own config directory or token by default, so operators
opt in per CLI: `POST /api/control/cli-tools` with `{"cliTools":["gh"]}`
records the allowance in the control document. An allowed CLI keeps exactly
its own credential — its config directories (`~/.config/<name>` and
`~/.<name>`) stay readable and its token variables survive the scrub — while
every other secret stays scrubbed and every unrelated directory stays jailed.
Names are lowercase tool names, at most 16 entries. For chat shells the
cli-tools allowance only means anything with confinement on; unconfined
shells already share the machine. Saved skills always run in the strict
sandbox, so their declared CLIs need this allowance in every posture. Which
CLIs actually work confined follows from their layouts: `gh`
and `claude` keep everything under `~/.config` and work; `codex` authenticates
from `~/.codex/auth.json`, which the pin covers, but writes session state back
into the same read-only directory, so it cannot open or resume sessions
confined; `devin` keeps its credentials in `~/.local/share/devin` — outside
the pin entirely — and writes a state database, so it does not work confined;
`herdr` works only if its configuration is confined to `~/.config/herdr`.
Confined or not, the strict Linux jail also keeps `/proc` and `/sys` out of
the readable set: `/proc/<pid>/environ` exposes the environment — and with it
the credentials — of every host process, which is exactly what the jail
exists to prevent, so a confined command that reaches for `/proc/self` fails
by design while ordinary commands run unaffected.

Linux hosts use Glass Core’s configured sandbox policy for shell tools when
the owner set one. Saved connections use the host credential broker so OAuth
rotation stays in the shared Core store. Update Glass Core alongside Marble on
macOS if you use a saved connection.

Build and run:

```text
open apps/glass-marble-ios/GlassMarble.xcodeproj
```

Select a development team, choose a simulator or device, and run. The first
launch shows the storyboard introduction; open host settings and enter the
address printed by `glass-marble serve`.

## Build and run

```text
cargo build -p glass-marble --locked
cargo test -p glass-marble --locked
```

One-shot message, one durable turn:

```text
glass-marble "summarise the workspace" --cwd .
```

The one-shot path denies governed tools unless `--approve` is passed, because no
surface is present to answer an approval. Serving takes `--profile observe`,
`--profile workspace` (default), or `--profile unattended`.

Serve the assistant:

```text
glass-marble serve --cwd /path/to/project --port 4783
```

Restore after a bad edit, a corrupt document, or a mistaken deletion. Stop the
service first, because it holds the document in memory and writes it back on the
next change:

```text
glass-marble restore --from ~/marble-export.json
```

## Verification

Local checks for this product:

```text
cargo test -p glass-marble --locked
cargo clippy -p glass-marble --all-targets -- -D warnings
cargo fmt -p glass-marble
```

The adapter tests use `crates/glass-dev/tests/fixtures/fake_glass_core_runtime.py`, so they need
`python3` and no provider account. They cover mixed-session negotiation, tool
execution and denial, per-message durable task identity, live approvals, control
classification, and ledger recording. Queue tests cover paused admission,
in-order dispatch, typed-message priority, and the presence block that explains
the wait. HTTP and state tests cover grants, token authentication,
cross-origin rejection, body limits, event replay, the turn route, presence,
memory commands, suggestion decisions, routines, notification and voice
settings, local webhook delivery, lean state, paged and searched history,
conversation rename/delete, and model selection. Persistence tests cover
export, backup recovery, and restore from a backup or an export file.

`.github/workflows/glass-marble.yml` runs the same checks on Linux and adds the
part a Rust-only loop cannot: a signing-free simulator build of the iOS target by
its shared scheme, on a macOS runner with an Xcode that carries the iOS 26 SDK
the Liquid Glass APIs need. It runs on changes to the crate, the runtime client, the iOS app, or
the lockfile, so a Swift break is caught in review rather than on a phone.

Not covered by those checks: a live provider turn against a real `glass-core`
binary, an actual APNs delivery (it needs a real key, topic, and device), and
steering on a real turn (the route and target matching are unit-tested, but the
local runtime never sees a provider that supports it). The simulator build
proves the Swift compiles; it does not exercise the app against a host. The
engine is restarted against the fixture, but a real `glass-core` crash is not
reproduced here.

## Design note: when one session is not enough

Every turn in this design runs in one `glass-core` session, because that is what
the host protocol offers today: one runtime process, one mixed-ownership
session, one turn at a time. That is the right shape for an assistant that is
mostly idle, and it is why a busy host answers `202 queued` instead of pretending
to run two things at once. It is the wrong shape for two people asking for
something at the same time, and it is worth naming the options before building
one.

*A small session pool.* Two or three runtime processes, each with its own
workspace and sessions directory, and a work queue that hands a turn to a free
one. Turns stop waiting behind each other, and a crash takes out one session
rather than the whole assistant. The cost is real: memory and provider
connections multiply, the "one conversation, one session" mapping has to become
explicit, and the control layer, cancel table, and presence document all have to
be keyed per session. Anything a person sees — approvals, presence, the ledger —
has to keep saying *which* session it is talking about.

*Human priority instead of parallelism.* Keep one session and make the queue
honest: typed messages jump ahead of routine firings, a person can preempt a
routine mid-turn by stopping it, and presence says why the wait is long. This is
much smaller, keeps one durable history, and covers the case that actually
happens on a personal host — one person, one assistant, several routines. That
is what this crate does: the turn queue holds a human lane and a routine lane,
the worker drains the human lane first, and presence reports both counts plus
the lane it takes next. The cost is that a long conversation starves scheduled
work instead of interleaving it, so a routine that came due at 09:00 can wait
until the conversation ends; the alternative hides that trade-off rather than
making it visible.

The pool is now built, deliberately small and keyed rather than free-floating.
Eight lanes, one per default Marble and each started on first use, let a
long task, a hand-off and another chat run at once without letting one process
spawn engines without bound. The
mapping stays explicit: the conversation record names the lane that owns it, so
history, corrections, and later turns never land on an engine that has not heard
of the chat. Approvals, the cancel table, presence, and the ledger were already
keyed by conversation and task, so no surface has to guess which engine it is
talking about: the cancel registry holds every lane's running turns, presence
counts them together, and a lean poll reports each conversation's own running
turn. Human priority is unchanged inside a lane — typed messages still drain
before routine firings — so parallelism adds capacity without weakening the
queue's promise that a person's message runs before scheduled work.
