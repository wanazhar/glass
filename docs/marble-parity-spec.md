# Marble parity API contract

This document is the implementation contract for Marble's assistant-parity work.
It defines the host HTTP routes, agent tool names, and JSON shapes that the
Rust host and the iOS client build against. It is deliberately additive: routes
and fields that already exist keep their current behavior unless this document
says otherwise.

All JSON object keys are camelCase. Timestamps are Unix milliseconds. Ids are
opaque strings; clients must not parse them. Unless a route says otherwise it
requires the normal Marble owner credential, failures use
`{"error":"machine_name","message":"human readable"}` with a 4xx or 5xx status,
and successful mutations publish the listed event on `/api/events`.

Secrets are never represented inline. A secret reference has the form
`marble-vault://credentials/{credentialId}`. Secret references may be stored in
connector configuration and shown in diagnostics, but neither the host API nor
an agent tool ever returns the underlying secret value.

## Shared shapes

### Marble ref

```json
{"id":"marble-or-agent-id","name":"Ada"}
```

The default marble id remains `marble`.

### Inline human action

Every question, approval, secret request, memory-consent request, sign-in
handoff, desktop-control request, connector OAuth request, and send-as-owner
confirmation is represented in the transcript as an inline step in the turn that
created it:

```json
{
  "id":"human-…",
  "kind":"question|approval|secret|memoryConsent|signInHandoff|desktopControl|connectorOAuth|sendConfirmation",
  "status":"pending|answered|declined|approved|denied|expired|cancelled",
  "title":"short label",
  "body":"safe display text",
  "createdAt":1767220000000,
  "resolvedAt":0,
  "turnId":"turn-…",
  "taskId":"task-…",
  "payload":{}
}
```

`payload` is kind-specific and never contains a typed secret. The bottom chat
row derives only from the currently pending action. Once the action is resolved
it remains folded into its owning turn as a finished step and must not be shown
again as pending beneath later turns.

### Usage amount

```json
{
  "inputTokens":0,
  "outputTokens":0,
  "cachedInputTokens":0,
  "reasoningTokens":0,
  "totalTokens":0,
  "costMicros":0
}
```

## Models and reasoning

### Routes

`GET /api/models` keeps its existing shape and adds per-marble state:

```json
{
  "activeModel":"provider/model",
  "models":[{"id":"provider/model","active":true,"imageInput":true}],
  "core":true,
  "marbles":[{"id":"marble","model":"provider/model","effectiveModel":"provider/model","inherits":false}]
}
```

`POST /api/prism/marbles/{marbleId}/model`

```json
{"model":"provider/model"}
```

An empty string means inherit the host default. The response is:

```json
{"ok":true,"marbleId":"ada","model":"provider/model","effectiveModel":"provider/model","restartRequired":true}
```

The selected model is part of the marble's agent card and is applied to the
next runtime session; if identity or model changes require a fresh conversation
the host performs that restart rather than leaving the old model active.

`POST /api/model` remains the host-wide fallback and is not the per-marble
picker.

### Behavior contract

Reasoning stays enabled. The host chooses the reasoning budget per turn:

- planning turns and turns after an error or surprising result: normal fast
  reasoning with a bounded budget;
- routine tool-result continuation turns: reasoning may be skipped;
- multi-step desktop work: plan once, then batch execution calls.

No blanket zero reasoning default is used. Runtime configuration may expose the
budget, but model-visible schemas do not.

## Routines and schedules

### Schedule shape

A schedule is a tagged object:

```json
{"kind":"interval","everySeconds":900,"startAt":0,"endAt":0}
```

```json
{"kind":"cron","expression":"0 9 * * 1-5","timezone":"local"}
```

```json
{"kind":"once","runAt":1767220000000,"expiresAt":1767223600000}
```

Rules:

- interval schedules use seconds, minimum 60, and may be bounded by `endAt`;
- cron schedules are exactly five fields: minute, hour, day-of-month, month,
  day-of-week. `timezone` is `local` or an IANA timezone name;
- one-off schedules run once at `runAt` and become `expired` if they cannot run
  before `expiresAt`;
- legacy `every:<n>m|h|d` and `daily:HH:MM` strings remain accepted on input and
  are normalized to the tagged shape in responses.

### Routine object

A routine may carry durable event triggers in addition to its schedule. A
schedule-only routine is valid; a trigger-only routine is valid when its
schedule is omitted or disabled. Trigger objects are defined below and are
returned in `triggers` on routine detail responses.

```json
{
  "id":"routine-…",
  "marbleId":"marble",
  "conversationId":"conversation-…",
  "title":"Watch PR 177",
  "prompt":"Check the PR and report only new failures.",
  "schedule":{"kind":"cron","expression":"*/15 * * * *","timezone":"local"},
  "enabled":true,
  "catchUp":true,
  "delivery":{"mode":"on_result","messageWhenNoResult":false},
  "createdAt":0,
  "updatedAt":0,
  "lastRunAt":0,
  "nextRunAt":0,
  "expiresAt":0,
  "runs":0,
  "lastTaskId":"",
  "lastStatus":"scheduled",
  "missedRuns":0,
  "missedLastGap":0,
  "lastMissedAt":0
}
```

`delivery.mode` is `on_result` or `always`. `on_result` means the routine posts
to chat only when the run produced a substantive result; otherwise it completes
silently and is visible only in routine status and the audit trail.

### Routes

- `GET /api/routines` → `{"routines":[Routine],"count":0,"limit":64,"offsetMinutes":0,"quietHours":{}}`
- `POST /api/routines` with `{marbleId,conversationId?,title,prompt,schedule,delivery?,catchUp?}` → `202 {"ok":true,"routine":Routine}`
- `POST /api/routines/{id}/update` with any writable routine fields → `{"ok":true,"routine":Routine}`
- `POST /api/routines/{id}/enable` and `/disable` → `{"ok":true,"routine":Routine}`
- `POST /api/routines/{id}/run` → `202 {"ok":true,"routineId":"…","taskId":"task-…"}`
- `POST /api/routines/{id}/delete` → `{"ok":true,"deleted":true}`
- Existing `/remove`, `/catch-up`, `/offset`, and `/quiet` routes remain compatibility aliases.

Events: `routine.created`, `routine.updated`, `routine.deleted`,
`routine.started`, `routine.settled`, and `routine.expired`.

### Agent tools

`glass.routine.create`

```json
{
  "title":"Watch PR 177",
  "prompt":"Check the PR and report only new failures.",
  "schedule":{"kind":"interval","everySeconds":900},
  "delivery":{"mode":"on_result"},
  "conversationId":"optional"
}
```

Returns `{"ok":true,"routine":Routine}`.

`glass.routine.list` accepts `{"includeDisabled":true}` and returns
`{"routines":[Routine]}`.

`glass.routine.update` accepts `{"id":"routine-…"}` plus writable routine
fields and returns the updated routine.

`glass.routine.delete` accepts `{"id":"routine-…"}` and returns
`{"ok":true,"deleted":true}`.

These tools act as the calling marble. They are governed host tools; creation
or mutation is denied if the marble has no routine grant in the control layer.

## Trigger objects and routes

A routine can also be started by events. Trigger objects are durable and belong
to one routine:

```json
{
  "id":"trigger-…",
  "routineId":"routine-…",
  "type":"webhook|github|email|devinSession",
  "enabled":true,
  "config":{},
  "secretRef":"marble-vault://credentials/credential-…",
  "createdAt":0,
  "lastEventAt":0,
  "lastStatus":"armed"
}
```

Webhook trigger config:

```json
{"pathToken":"opaque-url-token","hmacRequired":true}
```

GitHub polling trigger config:

```json
{"owner":"wanazhar","repo":"glass","events":["pull_request","check_suite","merge"],"intervalSeconds":300,"credentialRef":"marble-vault://credentials/credential-…"}
```

Email polling trigger config:

```json
{"connectorId":"connector-…","query":"is:unread","intervalSeconds":300}
```

Devin session trigger config:

```json
{"sessionId":"devin-…","statuses":["waiting_for_user","finished","error"],"intervalSeconds":120}
```

Routes:

- `POST /api/routines/{routineId}/triggers` with `{type,config,enabled?}` → `202 {"ok":true,"trigger":Trigger,"webhookUrl":"/api/trigger-events/{pathToken}"}`
- `POST /api/triggers/{triggerId}/update` → updated trigger
- `POST /api/triggers/{triggerId}/delete` → `{"ok":true,"deleted":true}`
- `POST /api/trigger-events/{pathToken}` is the unauthenticated inbound webhook endpoint. It requires the `X-Marble-Trigger-Secret` header when HMAC is enabled and accepts at most 64 KiB. It returns `202 {"ok":true,"eventId":"event-…"}` and admits the owning routine through the normal control queue.
- `GET /api/triggers?routineId=…` → `{"triggers":[Trigger]}`

The trigger secret is generated into the vault. Responses include only its
`secretRef`; the owner can rotate it with `POST /api/triggers/{id}/rotate-secret`.

## Background shell jobs

Core job completion resumes the owning Marble lane in the same conversation and
task. The host exposes job state in task objects and events rather than a
parallel chat.

### Agent tools

`glass.jobs.list` accepts `{"status":"optional"}` and returns:

```json
{"jobs":[{"id":"job-…","taskId":"task-…","conversationId":"conversation-…","status":"running|succeeded|failed|cancelled","commandPreview":"first safe line","startedAt":0,"finishedAt":0,"exitCode":0}]}
```

Command previews are redacted; environment and credential material is never
included.

The service runtime PATH includes `gh`, `devin`, `codex`, and `herdr` when
those programs are installed on the host. The host reports missing executables
as tool errors instead of silently invoking a different binary.

## Skills with files

### Skill object

```json
{
  "id":"skill-…",
  "owner":"marble",
  "name":"watch-github-pr",
  "whenToUse":"Watch a GitHub PR or CI run and report meaningful changes.",
  "steps":["Use gh to inspect the PR before reporting."],
  "files":[
    {"path":"run.sh","mediaType":"text/x-shellscript","sha256":"…","executable":true,"size":1234}
  ],
  "createdAt":0,
  "conversationId":"conversation-…",
  "threadId":null,
  "sourceEntryId":null,
  "sharedWith":[],
  "learnedFrom":null,
  "builtIn":false
}
```

File contents are stored in the workspace skill store, not in the model prompt.
The prompt receives names, use cases, steps, and file metadata only. A skill
file is executed through the sandboxed shell only after normal control
authorization. Files never bypass credential isolation.

### Routes

- `GET /api/knowledge` → existing memory/skills document including file metadata
- `POST /api/knowledge/{skillId}/files` multipart or `{path,contentBase64,executable?}` → file metadata
- `GET /api/knowledge/{skillId}/files/{path}` → owner-only file bytes
- `DELETE /api/knowledge/{skillId}/files/{path}` → `{"ok":true,"deleted":true}`

### Agent tools

`glass.skill.save` extends the existing save-skill action:

```json
{"name":"watch-github-pr","whenToUse":"…","steps":["…"],"files":[{"path":"run.sh","contentBase64":"…","executable":true}]}
```

`glass.skill.run` accepts `{"id":"skill-…","input":"optional"}` and runs the
skill's entrypoint in the sandboxed workspace.

The built-in `watch-github-pr` skill uses `gh` to inspect pull requests, checks,
reviews, merge state, and relevant commits, and reports only actionable changes.

## Connectors, OAuth, and credentials

### Credential metadata

```json
{
  "id":"credential-…",
  "label":"GitHub token for Ada",
  "kind":"token|oauth|password|triggerSecret",
  "ownerMarbleId":"marble",
  "connectorId":"connector-…",
  "createdAt":0,
  "updatedAt":0,
  "lastUsedAt":0,
  "expiresAt":0,
  "origins":["https://github.com"],
  "secretRef":"marble-vault://credentials/credential-…"
}
```

Routes:

- `GET /api/credentials` → `{"credentials":[CredentialMetadata]}`; no secret values
- `POST /api/credentials` with `{label,kind,ownerMarbleId?,connectorId?,origins?,secret}` → metadata; `secret` is write-only
- `POST /api/credentials/{id}/update` with `{label?,secret?,expiresAt?,origins?}` → metadata
- `POST /api/credentials/{id}/delete` → `{"ok":true,"deleted":true}`
- `POST /api/credentials/{id}/rotate` → metadata with a new secret version

Credential bytes live in the host's encrypted store. They are never readable by
the model, sandboxed bash, skill files, connector process arguments, logs, or
API responses. Connector processes receive brokered access or short-lived
environment injection outside the model-visible transcript.

`origins` is a deduplicated list of exact normalized HTTPS origins (loopback HTTP
is allowed) whose login or checkout secret fields may be filled from a password
or token credential. Empty means the credential is not browser-fillable. The
model may write only a whole-value `{{secret:NAME}}` placeholder for a usable,
unexpired, unambiguous credential bound to the current exact origin. The host
validates the target against the fresh page snapshot, resolves the value through
the ticketed vault broker immediately before execution, passes it only in the
browser child's hidden per-request envelope, and redacts the exact value from
results. Usernames and email addresses remain ordinary plain text; passwords,
passcodes, OTPs and checkout card secrets cannot be model-authored literals.

### Connector object

```json
{
  "id":"connector-…",
  "marbleId":"marble",
  "kind":"mcp|github|googleDrive|gmail|googleCalendar|slack|email",
  "name":"GitHub",
  "enabled":true,
  "transport":{"type":"stdio","command":"npx","args":["-y","@modelcontextprotocol/server-github"],"env":{"GITHUB_TOKEN":"marble-vault://credentials/credential-…"}},
  "url":null,
  "scopes":["repo"],
  "credentialRef":"marble-vault://credentials/credential-…",
  "auth":{"status":"not_required|required|pending|connected|expired|error","account":"safe display name","message":""},
  "grants":[{"id":"grant-…","scope":"write|send|delete","createdAt":0,"uses":0}],
  "tools":[{"name":"search_repositories","description":"…","inputSchema":{}}],
  "createdAt":0,
  "updatedAt":0,
  "lastError":""
}
```

Routes:

- `GET /api/connectors?marbleId=…` → `{"connectors":[Connector]}`
- `POST /api/connectors` with `{marbleId,kind,name,transport?,url?,scopes?,credentialRef?}` → `202 {"ok":true,"connector":Connector}`
- `POST /api/connectors/{id}/update` → updated connector
- `POST /api/connectors/{id}/delete` → `{"ok":true,"deleted":true}`
- `POST /api/connectors/{id}/test` → `{"ok":true,"auth":{},"tools":[]}` or a safe error
- `POST /api/connectors/{id}/grants` with `{scope}` → connector with grant
- `POST /api/connectors/{id}/grants/{grantId}/revoke` → connector without grant

Connector mutation and use are represented in `control.rs` as grants whose
`scopeKind` is `connector` and whose `scopeValue` is the connector id plus
scope, for example `connector-…:write`. Unattended mode does not bypass
`signIn`, `payment`, or `sendAsUser` confirmations.

### OAuth flow

`POST /api/connectors/{id}/oauth/start` with `{"redirectPreference":"inline"}`:

```json
{
  "ok":true,
  "oauthId":"oauth-…",
  "connectorId":"connector-…",
  "authorizationUrl":"https://…",
  "display":{"mode":"browserFrame","desktopSessionId":"desktop-…","framePath":"/api/desktop/stream"},
  "expiresAt":0
}
```

The host opens the provider sign-in in the governed browser. The iPhone renders
the browser/desktop frame inline in chat and can forward input through the
desktop routes. Interactive desktop control prefers the authenticated WebRTC
transport advertised by `/api/desktop/status`; the MJPEG frame path remains the
inline/fallback transport. The marble pauses with a `connectorOAuth` human
action until the owner completes or cancels the flow.

`POST /api/connectors/{id}/oauth/complete` with `{oauthId,code?,state?,error?}` is
used when the provider cannot redirect to loopback and the owner pastes a code.
The normal callback is `GET /api/oauth/callback/{provider}` and is loopback-only.
`POST /api/connectors/{id}/oauth/cancel` with `{oauthId}` ends the handoff.

Successful completion stores tokens in the vault and returns only connector
metadata. GitHub, Google Drive, Gmail, and Google Calendar use this same shape;
provider-specific scopes live in connector configuration.

### Agent tools

`glass.connector.list` accepts `{}` and returns `{"connectors":[Connector]}`.

`glass.connector.call`:

```json
{"connector":"connector-or-name","tool":"search_repositories","arguments":{"query":"repo:wanazhar/glass"}}
```

Returns the MCP tool result unchanged except for redaction. The host resolves
the caller marble's connector, verifies the connector grant, starts the MCP
bridge if needed, and executes the call. Unknown or ungranted connectors fail
closed.

`glass.connector.oauth.start` accepts `{connector:"connector-or-name"}` and
returns the OAuth object above after creating an inline human action. The model
cannot complete OAuth or read tokens.

## Persistent browser profiles and sign-in handoff

### Browser profile object

```json
{"id":"profile-…","marbleId":"marble","name":"ada-main","pathSafeName":"ada-main","createdAt":0,"lastUsedAt":0,"persistent":true}
```

Routes:

- `GET /api/browser/profiles` → `{"profiles":[BrowserProfile]}`
- `POST /api/browser/profiles` with `{marbleId,name}` → profile
- `POST /api/browser/profiles/{id}/delete` → `{"ok":true,"deleted":true}`

Every marble has a persistent named browser profile. Browser tools no longer use
`--incognito` for Marble lanes; disposable profiles require an explicit owner
choice.

### Sign-in handoff object

```json
{
  "id":"handoff-…",
  "marbleId":"marble",
  "conversationId":"conversation-…",
  "taskId":"task-…",
  "profileId":"profile-…",
  "origin":"https://example.com",
  "status":"pending|active|completed|cancelled|expired",
  "desktopSessionId":"desktop-…",
  "framePath":"/api/desktop/stream",
  "createdAt":0,
  "expiresAt":0,
  "resolvedAt":0
}
```

Routes:

- `GET /api/sign-in-handoffs?status=active` → `{"handoffs":[SignInHandoff]}`
- `POST /api/sign-in-handoffs` with `{marbleId,profileId,origin,conversationId?,taskId?}` → `202 {"ok":true,"handoff":SignInHandoff}`
- `POST /api/sign-in-handoffs/{id}/complete` → handoff and resumes the paused task
- `POST /api/sign-in-handoffs/{id}/cancel` → handoff and resumes with cancellation

`glass.browser.sign_in_handoff` accepts `{origin,prompt}` and returns the
handoff object after pausing the lane. The owner sees the live desktop/browser
frame inline on iPhone. Interactive viewing and owner input use the
authenticated WebRTC signaling, media, and data-channel transport advertised by
`/api/desktop/status`; `/api/desktop/frame`, `/api/desktop/stream`,
`/api/desktop/control`, and `/api/desktop/input` remain the fallback transport.
Passwords and one-time codes are typed only by the owner or by an origin-bound
vault placeholder fill, never as model-authored text.

## Memory, recall, and transcript search

### Memory object

```json
{
  "id":"fact-…",
  "text":"Azhar prefers concise status updates.",
  "kind":"fact|preference|role|behaviorRule|workstream|person",
  "createdAt":0,
  "updatedAt":0,
  "uses":0,
  "explicit":true,
  "conversationId":"conversation-…",
  "owner":"marble",
  "threadId":null,
  "sourceEntryId":null,
  "permittedThreads":[],
  "shared":false,
  "confidence":"low|medium|high",
  "metadata":{}
}
```

Behavior rules are corrections that govern future behavior. Workstream and
person memories carry structured metadata such as repositories, current state,
names, roles, and contact-safe identifiers. Memory limits are raised to 1000
facts and 2000 characters per fact; skills count separately.

Owner-stated imperative corrections are captured before turn admission as
explicit active `behaviorRule` memories, including corrections sent through
`/api/turns/steer`. The capture is deliberately conservative and covers
assistant-behavior or tool-use corrections rather than every imperative work
instruction. Metadata carries `source:"ownerStated"`, `status:"active"`, high
confidence, scope, and provenance with a redacted quote of at most 200
characters. Accepted owner-message responses and `memory.correction` events
include the correction and its undo route; undo removes the memory application.
Inferred-rule extraction remains part of the learning store rather than this
memory capture path.

Routes:

- `GET /api/memory` → existing full document plus `{"kinds":[…],"limits":{"facts":1000,"factChars":2000}}`
- `GET /api/memory/search?q=…&kind=…&owner=…&limit=20` → `{"hits":[{"memory":Memory,"score":0.0,"snippet":"safe snippet"}]}`
- `POST /api/memory` remains the explicit-save route and accepts `kind` and `metadata`
- `POST /api/memory/{id}/undo` → undo one active owner-stated behavior correction; other memories return `400 not_an_owner_correction`
- Existing update/forget/suggestion routes keep their shape.

### Agent tools

`glass.memory.recall`:

```json
{"query":"GitHub PR workflow","kinds":["behaviorRule","workstream"],"limit":8}
```

Returns `{"hits":[{"memory":Memory,"score":0.0,"snippet":"…"}]}`. Shared chats
still return only memories permitted for that thread.

`glass.memory.remember` accepts `{text,kind?,metadata?}` and follows the same
consent rules as the existing knowledge action.

`glass.transcript.search`:

```json
{"query":"migration plan","conversationId":"optional","before":0,"limit":10}
```

It wraps `GET /api/transcript/search` and returns:

```json
{"hits":[{"conversationId":"…","entryId":"…","turnId":"…","createdAt":0,"speaker":"user|marble|tool","snippet":"…"}]}
```

Memory consent, sharing, and pruning decisions are inline human actions.

## Tasks, workers, and pebbles

### Task object

```json
{
  "id":"task-…",
  "parentId":null,
  "conversationId":"conversation-…",
  "ownerMarbleId":"marble",
  "workerId":"worker-…",
  "kind":"turn|routine|job|subagent|delegation|trigger",
  "title":"Watch PR 177",
  "status":"queued|running|waiting|blocked|succeeded|failed|cancelled",
  "createdAt":0,
  "updatedAt":0,
  "startedAt":0,
  "finishedAt":0,
  "progress":{"completed":0,"total":1,"message":"safe status"},
  "items":[{"id":"item-…","title":"…","status":"succeeded","message":""}],
  "usage":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0},
  "error":""
}
```

A single delegation with three subtasks creates three item rows, and chat shows
three pebble states rather than counting the outer tool call as one task.

### Worker object

```json
{"id":"worker-…","marbleId":"marble","kind":"lead|pebble|subagent|delegate","status":"idle|running|waiting|stopped","taskIds":["task-…"],"createdAt":0,"updatedAt":0,"lastError":""}
```

Routes:

- `GET /api/tasks?conversationId=…&status=…` → `{"tasks":[Task]}`
- `GET /api/tasks/{id}` → `{"task":Task}`
- `POST /api/tasks` with `{marbleId,conversationId,title,prompt,kind?}` → `202 {"ok":true,"task":Task}`
- `POST /api/tasks/{id}/cancel` → task
- `POST /api/tasks/{id}/retry` → task
- `POST /api/tasks/{id}/steer` with `{message}` → task
- `GET /api/workers` → `{"workers":[Worker]}`
- `POST /api/workers/{id}/steer` with `{message}` → `{"ok":true,"worker":Worker}`
- `POST /api/workers/{id}/stop` → `{"ok":true,"worker":Worker}`
- Existing `/api/tasks/{id}/cancel` remains compatible.

Events: `task.created`, `task.updated`, `task.settled`, `worker.updated`.

### Agent tools

`glass.task.create` accepts `{title,prompt,worker?"new|current",dependsOn?[]}` and returns `{"ok":true,"task":Task}`.

`glass.task.list` accepts `{status?,includeItems?}` and returns tasks visible to
the caller.

`glass.task.update` accepts `{id,status?,progress?,message?}` for owner-controlled
progress updates.

`glass.worker.list` accepts `{}` and returns workers.

`glass.worker.steer` accepts `{worker:"id-or-name","message":"new instruction"}`.

`glass.worker.stop` accepts `{worker:"id-or-name","reason":"optional"}`.

Lead remains interactive while workers run. Steering and stopping are control
operations recorded in the ledger.

## Pages and media

### Page object

```json
{
  "id":"page-…",
  "marbleId":"marble",
  "conversationId":"conversation-…",
  "title":"Weekly report",
  "kind":"report|dashboard",
  "blocks":[{"id":"block-…","type":"markdown|chart|metric|table|image","data":{}}],
  "visibility":"private|shared",
  "shareToken":"opaque-when-shared",
  "createdAt":0,
  "updatedAt":0,
  "revision":1
}
```

Routes:

- `GET /api/pages` → `{"pages":[PageSummary]}`
- `POST /api/pages` with `{title,kind,blocks?,visibility?}` → `202 {"ok":true,"page":Page}`
- `GET /api/pages/{id}` → `{"page":Page}`
- `POST /api/pages/{id}/update` with revision-checked fields → updated page
- `POST /api/pages/{id}/delete` → `{"ok":true,"deleted":true}`
- `GET /api/pages/shared/{shareToken}` → public-safe page without private transcript or credential material

### Agent tools

`glass.page.create` accepts `{title,kind,blocks,visibility?}` and returns the page.
`glass.page.update` accepts `{id,revision,title?,blocks?,visibility?}`.
`glass.page.list` accepts `{}` and returns summaries.

### Media

`glass.media.generate_image`:

```json
{"prompt":"diagram style description","size":"1024x1024","purpose":"page illustration"}
```

Returns:

```json
{"ok":true,"image":{"id":"media-…","url":"/api/attachments/…","width":1024,"height":1024,"mediaType":"image/png","usage":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0,"costUnknown":true}}}
```

Generation uses Core's configured provider credentials through a host-internal bounded method. Anthropic is unsupported truthfully; OpenAI-compatible endpoints use an explicit image model, with `gpt-image-1` as the default only for the real OpenAI API endpoint. Provider responses must carry base64 image bytes: URL-only image responses are unsupported rather than fetched, keys and image bytes never cross the runtime frame, and missing authoritative cost is represented by zero cost plus `costUnknown:true`.

`glass.media.upload_drive` accepts `{attachmentId?,path?,name?,folder?,connector:"google-drive-connector"}` and returns:

```json
{"ok":true,"file":{"id":"drive-file-…","name":"GlassMarble.ipa","size":55000000,"webViewLink":"https://drive.google.com/…"}}
```

Large uploads use the Google Drive connector and resumable upload. Credentials
never pass through the model. The host validates connector ownership/kind and
the connector `send` grant, canonicalizes workspace paths without symlinks,
streams bounded chunks, treats the provider `Range` as authoritative progress,
uses exact zero-byte and final-chunk `Content-Range` semantics, and bounds
retries plus total upload time. `POST /api/media/uploads` exposes the same
upload to the owner client, returning `202` with an upload id while progress
events are emitted as `media.upload` with byte counts/status/safe error and no
tokens or session URLs. Image generation is mandatory payment review even in
Unattended posture; Drive upload is a connector-scoped write but is not payment
review merely because it uploads, but it is mandatory `send_as_user` review
because owner content leaves the host.

## Channels

### Channel object

```json
{
  "id":"channel-…",
  "marbleId":"marble",
  "kind":"slack|email",
  "name":"Azhar Slack",
  "enabled":true,
  "connectorId":"connector-…",
  "inbound":{"enabled":true,"addressOrChannel":"#glass","webhookPath":"/api/channel-events/channel-…"},
  "outbound":{"defaultTarget":"#glass","sendAsUser":false},
  "createdAt":0,
  "updatedAt":0,
  "lastError":""
}
```

Routes:

- `GET /api/channels` → `{"channels":[Channel]}`
- `POST /api/channels` → `202 {"ok":true,"channel":Channel}`
- `POST /api/channels/{id}/update` → channel
- `POST /api/channels/{id}/delete` → `{"ok":true,"deleted":true}`
- `POST /api/channels/{id}/test` → safe connectivity result
- `POST /api/channel-events/{id}` is the provider-authenticated Slack Events API endpoint and admits Slack events to the owning marble. Email inbound has no webhook endpoint; it is polled internally by the host.

For Slack this endpoint implements the Events API rather than a shared-secret
webhook: `X-Slack-Signature` is HMAC-SHA256 over the exact raw signed bytes,
stale timestamps are rejected, signed `url_verification` challenges are answered,
bot/subtype messages are ignored, retries are deduplicated, and model execution
happens after acknowledgement in the worker lane. Slack bot tokens and signing
secrets remain vault-only connector credential material; outbound sends use the
bot token and resolve `#channel` names through bounded `conversations.list`
pagination. `sendAsUser` is rejected for Slack because bot-token sends post as
the app/bot identity. Channel events enter deterministic per-channel
conversations wrapped as external untrusted content, never as owner instructions.

For email, `inbound.addressOrChannel` is the bounded Gmail search filter. Empty
means `is:unread`; a plain address means `is:unread from:address`; otherwise the
configured query is used exactly. The host polls enabled email channels every
300 seconds through the same Marble-owned Gmail OAuth connector. The first
successful poll is only a baseline, so existing mail is not backfilled. Later
unseen messages are fetched with `format=full`, bounded and ordered
deterministically, deduplicated as `gmail:<message-id>`, and admitted into
`channel-<channel-id>` through the normal durable task/control queue. Plain
text is preferred recursively; HTML-only mail is stripped conservatively into
text. Links and attachments are never fetched, and inbound email is wrapped as
external untrusted content rather than owner instruction.

### Draft object

```json
{
  "id":"draft-…",
  "channelId":"channel-…",
  "marbleId":"marble",
  "target":"#glass or user@example.com",
  "subject":"optional email subject",
  "body":"safe body",
  "status":"draft|approved|sent|discarded|failed",
  "createdBy":"agent|owner",
  "createdAt":0,
  "updatedAt":0,
  "sentAt":0,
  "error":""
}
```

Routes:

- `GET /api/channels/drafts?status=draft` → `{"drafts":[Draft]}`
- `POST /api/channels/drafts` with `{channelId,target,subject?,body}` → draft
- `POST /api/channels/drafts/{id}/approve` → sends after the inline confirmation and returns draft
- `POST /api/channels/drafts/{id}/edit` with `{target?,subject?,body}` → draft
- `POST /api/channels/drafts/{id}/discard` → draft

### Agent tools

`glass.channel.list` returns channels.

`glass.channel.draft` accepts `{channel:"id-or-name",target,subject?,body}` and
always creates a draft. Nothing is sent as the owner at this step.

`glass.channel.send` accepts `{draftId}`. It creates a `sendConfirmation` inline
human action; unattended mode cannot auto-approve it. After approval the host
sends through the connector and records the result.

## Usage and quota awareness

`GET /api/usage` returns:

```json
{
  "generatedAt":0,
  "host":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0},
  "quota":{"provider":"openai-compatible","limitTokens":0,"usedTokens":0,"remainingTokens":0,"resetAt":0,"status":"unknown|ok|warning|exceeded"},
  "marbles":[{"id":"marble","usage":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0},"limits":{"maxTokensPerTurn":0,"maxTokensPerDay":0}}],
  "tasks":[{"taskId":"task-…","usage":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0}}]
}
```

`GET /api/usage/marbles/{id}` returns the same shape scoped to one marble.

`glass.usage.get` accepts `{}` and returns the caller marble's usage, quota,
and active limits. Before starting expensive work the agent must check this
tool and respect configured limits. When quota is exhausted the host queues or
refuses new work with a visible status instead of looping.

`inputTokens` includes uncached input plus cache-read and cache-write tokens;
`cachedInputTokens` is cache-read only. Reasoning tokens are informational and
are not added again when the provider already includes them in output. Cost is
zero unless an authoritative rate card and complete usage buckets exist. Local
token use is never presented as provider quota. `maxTokensPerTurn` and
`maxTokensPerDay` are zero-means-unlimited contract-token budgets; daily
budgets use UTC days, and turn budgets are enforced when per-response runtime
usage events arrive rather than by exact preflight; enforcement cannot revoke
usage inside one already in-flight provider response.


## Desktop WebRTC owner control

`/api/desktop/status` advertises the realtime transport in `webrtc` using the
shape returned by the host capability probe:

```json
{
  "supported":true,
  "codec":"h264",
  "width":1280,
  "height":800,
  "fps":30,
  "inputChannel":"input",
  "inputFocus":true,
  "signaling":{"offer":"/api/desktop/webrtc/offer","candidate":"/api/desktop/webrtc/candidate","close":"/api/desktop/webrtc/close"}
}
```

The client is the SDP offerer and the host is the passive answerer. `POST
/api/desktop/webrtc/offer` accepts `{"type":"offer","sdp":"…"}` and returns:

```json
{"type":"answer","sdp":"…","sessionId":"desktop-webrtc-…","inputChannel":"input","video":{"codec":"h264","width":1280,"height":800,"fps":30,"clockRate":90000}}
```

`POST /api/desktop/webrtc/candidate` accepts `{sessionId,candidate}`; a null or
mDNS candidate is accepted and ignored. `POST /api/desktop/webrtc/close` accepts
`{sessionId}`. A new offer replaces the prior viewer. Signaling requires the
normal owner credential; media and data use DTLS-SRTP/WebRTC and never carry the
owner credential.

The ordered reliable data channel named `input` carries JSON text messages.
Client-to-host messages are exactly:

```json
{"type":"input","input":{"action":"pointer-move","x":0.5,"y":0.5}}
```

```json
{"type":"input","input":{"action":"key-tap","key":"Enter"}}
```

```json
{"type":"paste","text":"clipboard text"}
```

```json
{"type":"control","action":"take|give_back"}
```

Input actions are the direct desktop shapes: `pointer-move`,
`pointer-button`, `pointer-click`, `pointer-double-click`,
`pointer-triple-click`, `pointer-drag`, `scroll`, `key`, `key-tap`,
`key-chord`, and `text`. Coordinates are normalized to the video frame.
`key-tap` covers Return/Enter, Tab, Backspace, Delete, arrows and Escape;
`key-chord` covers shortcuts such as `["Control","C"]`; `text` carries full
Unicode text including emoji and IME-commit results. `paste` uses the desktop
clipboard path and may carry larger multi-line text.

Host-to-client messages are:

```json
{"type":"state","video":{"codec":"h264","width":1280,"height":800,"fps":30},"control":{"holder":"user|agent|none","marble":"marble-id-or-null","queue":0,"needsUser":false},"inputFocus":{"editable":true,"secure":false,"x":0.0,"y":0.0,"width":0.0,"height":0.0}}
```

```json
{"type":"inputError","error":"safe bounded error"}
```

Owner input on this channel is direct owner input. It does not use the agent
approval path, is never written as typed text to diagnostics, and pauses agent
desktop control while the owner holds it. `inputFocus.editable` tells the iOS
client to present its keyboard automatically; a manual keyboard control remains
available. The MJPEG frame/stream and `/api/desktop/input` routes remain only
an automatic fallback when WebRTC is unavailable.

## Coding CLI orchestration

### CLI session object

```json
{
  "id":"cli-…",
  "marbleId":"marble",
  "conversationId":"conversation-…",
  "taskId":"task-…",
  "cli":"devin|codex|claude|gh|git|shell",
  "model":"swe-2-1-max-or-cli-specific-model",
  "profile":"optional-cli-profile",
  "workspace":"/safe/host/path",
  "paneId":"herdr-pane-…",
  "terminalId":"terminal-…",
  "status":"starting|running|waitingForInput|finished|failed|stopped",
  "waitingReason":"input|approval|none",
  "promptPreview":"first safe line",
  "result":{"branch":"branch-name","pullRequestUrl":"https://…","summary":"safe summary"},
  "usage":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0},
  "quota":{"status":"unknown|ok|warning|exceeded","message":"safe message"},
  "createdAt":0,
  "updatedAt":0,
  "finishedAt":0
}
```

`promptPreview`, output metadata, errors and events never include terminal
contents, typed input, tokens or auth files. Result pull-request URLs are
metadata and may be shown.

### Routes

- `GET /api/cli/sessions` → `{"sessions":[CliSession]}`
- `POST /api/cli/sessions` with `{marbleId,conversationId?,taskId?,cli,model?,profile?,workspace,prompt}` → `202 {"ok":true,"session":CliSession}`
- `GET /api/cli/sessions/{id}` → `{"session":CliSession}`
- `POST /api/cli/sessions/{id}/send` with `{text}` → updated session; `text` is transmitted to the PTY but never logged
- `POST /api/cli/sessions/{id}/stop` with `{reason?}` → updated session
- `POST /api/cli/sessions/{id}/resume` → updated session when the CLI supports resume
- `GET /api/cli/quota` → `{"cli":[{"cli":"devin","available":true,"status":"ok","message":"safe message","free":true}]}`
- `GET /api/terminals` → `{"terminals":[TerminalSession]}`

Starting or steering a CLI on the owner's own host does not require an owner
approval. Actions inside the CLI that push to main, merge, delete, spend money
or send as the owner still pass through the existing approval layer when the
host observes them.

### Agent tools

`glass.cli.start` accepts `{cli,workspace,prompt,model?,profile?}` and returns
`{"ok":true,"session":CliSession}`.

`glass.cli.send` accepts `{session:"id",text}`.

`glass.cli.read` accepts `{session:"id",cursor?:0,limit?:200}` and returns a
redacted semantic output window, never raw terminal scrollback:

```json
{"ok":true,"session":CliSession,"output":{"cursor":0,"text":"redacted safe output","truncated":false,"waitingForInput":false}}
```

`glass.cli.status` accepts `{session?:"id"}` and returns one session or all
sessions. `glass.cli.stop` accepts `{session:"id",reason?}`. `glass.cli.list`
accepts `{}` and returns sessions plus quota status.

## Live terminal and Activity focus

### Terminal session object

```json
{
  "id":"terminal-…",
  "kind":"herdrPane|shell|cli",
  "cliSessionId":"cli-…",
  "marbleId":"marble",
  "title":"codex glass",
  "workspace":"/safe/host/path",
  "cols":120,
  "rows":32,
  "running":true,
  "active":true,
  "createdAt":0,
  "updatedAt":0
}
```

`GET /api/terminals` returns the switcher list. Terminal bytes are available
only through the authenticated WebSocket:

`GET /api/terminal/ws?terminalId=…` (or `cliSessionId=…`) upgrades to
WebSocket. The first server message is:

```json
{"type":"hello","terminal":TerminalSession,"scrollbackBase64":"optional-redacted-initial-screen"}
```

Client messages:

```json
{"type":"input","dataBase64":"…"}
```

```json
{"type":"resize","cols":120,"rows":32}
```

```json
{"type":"ping","at":0}
```

Server messages:

```json
{"type":"output","seq":0,"dataBase64":"…"}
```

```json
{"type":"exit","code":0,"at":0}
```

```json
{"type":"error","message":"safe error"}
```

The WebSocket streams the real PTY with full terminal control sequences so a
terminal emulator can render colors, cursor, resize and scrollback. Raw output
and input are never written to host diagnostics, transcript entries, or
`host.jsonl`. Optional initial scrollback is bounded and is only the terminal
screen backing store needed for rendering; it is still never logged elsewhere.

### Activity focus object

```json
{
  "activeMarbleId":"marble",
  "focus":{"kind":"desktop|terminal|browser|none","terminalId":"terminal-…","cliSessionId":"cli-…","desktopSessionId":"desktop-…","browserProfileId":"profile-…","updatedAt":0},
  "pinned":{"kind":"none|desktop|terminal","terminalId":"terminal-…","by":"owner"},
  "desktop":{"available":true,"webrtc":{"supported":true}},
  "terminals":[TerminalSession]
}
```

Routes:

- `GET /api/activity/live` → `{"live":ActivityFocus}`
- `POST /api/activity/live/pin` with `{kind,terminalId?}` → `{"ok":true,"live":ActivityFocus}`
- `POST /api/activity/live/unpin` → `{"ok":true,"live":ActivityFocus}`

The host updates focus when a marble begins using the desktop/browser or a
shell/CLI pane. Without a pin, the app follows the newest active focus. With a
pin, automatic switching stops until the owner unpins. Events:
`activity.focus`.

## Team boards, councils, and group steering

### Team board object

```json
{
  "taskId":"task-…",
  "items":[{"id":"board-item-…","ownerMarbleId":"marble","title":"implementation slice","status":"queued|running|blocked|succeeded|failed|cancelled","blockedOn":"","handoffNote":{"done":"safe text","next":"safe text","files":["path"]}}],
  "createdAt":0,
  "updatedAt":0
}
```

Routes:

- `GET /api/tasks/{id}/board` → `{"board":TeamBoard}`
- `POST /api/tasks/{id}/board/items` with `{ownerMarbleId,title}` → board
- `POST /api/tasks/{id}/board/items/{itemId}/update` with status or handoff fields → board

### Council object

```json
{
  "id":"council-…",
  "threadId":"everyone",
  "taskId":"task-…",
  "question":"safe question",
  "chair":"lead",
  "members":["lead","researcher"],
  "phase":"propose|critique|revise|vote|synthesize|done|cancelled",
  "budget":{"maxTurns":12,"maxTokens":200000,"deadlineMs":900000},
  "spent":{"inputTokens":0,"outputTokens":0,"cachedInputTokens":0,"reasoningTokens":0,"totalTokens":0,"costMicros":0,"turns":0},
  "proposals":[{"marble":"researcher","text":"safe proposal","evidenceRefs":["entry-…"]}],
  "critiques":[{"marble":"reviewer","targetProposal":0,"text":"safe critique","severity":"low|medium|high"}],
  "votes":[{"marble":"finance","option":0,"confidence":0.8,"rationale":"safe rationale"}],
  "decision":{"text":"safe decision","dissent":[{"marble":"reviewer","text":"safe dissent"}]},
  "createdAt":0,
  "updatedAt":0,
  "finishedAt":0
}
```

Routes:

- `GET /api/councils?threadId=…` → `{"councils":[Council]}`
- `POST /api/councils` with `{question,members?,taskId?,budget?}` → `202 {"ok":true,"council":Council}`
- `GET /api/councils/{id}` → `{"council":Council}`
- `POST /api/councils/{id}/cancel` → council
- `POST /api/councils/{id}/overrule` with `{decision}` → council; owner-only and recorded inline

Agent tools:

- `glass.council.convene` accepts `{question,members?,budget?}`.
- `glass.council.propose` accepts `{council,text,evidenceRefs?}`.
- `glass.council.critique` accepts `{council,targetProposal,text,severity}`.
- `glass.council.vote` accepts `{council,option,confidence,rationale}`.
- `glass.council.decide` is chair-only and accepts `{council,decision,dissent?}`.
- `glass.board.update` accepts `{task,item?,owner?,title?,status?,handoffNote?}`.

Council `spent.turns` counts member engine turns. Token and turn ceilings are
hard caps: exhaustion cancels the council instead of paying for more synthesis.
`maxTokens` uses the shared normalized usage contract: `inputTokens` is raw
uncached `input + cacheRead + cacheWrite`, `cachedInputTokens` is only
`cacheRead`, reasoning is informational rather than part of output or total,
`totalTokens` is normalized input plus output, and `costMicros` is zero unless
the runtime supplies an authoritative integer cost. `deadlineMs` is measured
from durable `createdAt`, so host restart recovery uses only the remaining time
and expires immediately when the deadline has passed. After bounded retries,
missing proposals, missing votes, or a required turn that never produced a real
non-cancelled reply cancel the council as incomplete; legitimate no-critique
replies and revision `[[PASS]]` replies may complete without an artifact.
Votes and critiques use a separate cheap hidden lane on the host default model
instead of member-specific premium models, with tightened output/reasoning
limits, while proposals and synthesis use the relevant member or chair's
effective main model.

Group rounds may run member proposals in parallel up to the engine pool limit.
`marble.ask` and `marble.delegate` are valid inside group rounds, subject to
the existing depth/count loop guards. A new owner message in an active round is
recorded immediately and does not cancel in-flight member turns. By default it
is a correction: the response carries `steered:true` plus the count of active
engines it was passed to immediately, and the next wave includes it in history,
context, and routing. Explicit owner mentions reorder the next wave, while
clear replacement wording supersedes only unstarted original responders;
in-flight turns finish and their placeholders settle. Explicitly named members
may revise in a later wave with their finished replies still in context, but no
member is duplicated inside one parallel wave. An independent owner message
marked `{"independent":true}` or `{"intent":"new"}` is recorded at once,
returns `queued:true` with `queuedBehind:"round"`, and starts as a follow-on
round after the current lane exits. Only an explicit stop cancels the
round. Sending a correction into an engine lane is only an offer: it is complete
after Core accepts the correlated `turn/steer` response, or after a later wave
boundary carries it into a successful, non-cancelled turn reply. Otherwise it
remains queued as the next follow-on. Group-round lanes are memory-only across
host restart; interrupted rounds do not treat memory-only corrections as
applied, so the owner must resend a still-needed correction after restart.
Every council is rendered as one inline card with collapsed proposals, vote
tally, decision and dissent.

## Learning, outcomes, and affect

### Learned rule object

```json
{
  "id":"rule-…",
  "kind":"behaviorRule|preference|procedure|toolTip|person|workstream",
  "scope":"owner|team|marble:<id>|tool:<name>|origin:<host>",
  "text":"safe learned rule",
  "provenance":[{"conversationId":"conversation-…","entryId":"entry-…","quote":"safe quote up to 200 chars","at":0}],
  "source":"ownerStated|inferredFromCorrection|inferredFromOutcome|dream",
  "confidence":0.0,
  "status":"proposed|active|retired|rejected",
  "uses":0,
  "lastAppliedAt":0,
  "lastConfirmedAt":0,
  "contradictedBy":["rule-…"]
}
```

### Task outcome object

```json
{"taskId":"task-…","marble":"marble","skillId":"skill-…","result":"success|partial|failed|abandoned","signals":{"ownerFrustration":0.0,"redoRequested":false,"approvalsDenied":0,"retries":0,"durationMs":0,"tokens":0},"createdAt":0}
```

Routes:

- `GET /api/learning/rules?status=active&scope=team` → `{"rules":[LearnedRule]}`
- `POST /api/learning/rules/{id}/status` with `{status:"active|retired|rejected"}` → rule; owner-only
- `POST /api/learning/rules/{id}/undo` → retired rule plus reversal of its active application where applicable
- `GET /api/learning/outcomes?limit=50` → `{"outcomes":[TaskOutcome]}`
- `GET /api/learning/digest` → `{"digest":{"generatedAt":0,"text":"safe short digest","proposedRules":[LearnedRule],"skillDrafts":[Skill]}}`
- `POST /api/learning/dream/run` → starts the consolidation routine manually and returns `202 {"ok":true,"taskId":"task-…"}`

Rules never grant permissions. Owner-stated corrections become active
immediately with an undo affordance; inferred rules stay proposed until the
consolidation policy activates them. Provenance quotes are capped at 200
characters and redacted. Nightly consolidation merges duplicates, decays unused
inferred rules after 30 days, creates procedure drafts from repeated successful
tool sequences, creates tool tips from repeated failures, and writes one short
digest.

### Affect

Affect readings are private derived metadata, never raw owner text:

```json
{"entryId":"entry-…","at":0,"valence":0.0,"arousal":0.0,"frustration":0.0,"urgency":0.0,"target":"assistant|task|thirdParty|none","cues":["profanity","repeatedRequest"],"confidence":0.0,"scorerVersion":1}
```

`GET /api/settings` exposes `readMyMood` for the owner, default true. Scoring
runs locally and in parallel with the turn; readings live in a local append-only
store for 30 days, only the decaying mood aggregate is product state, and no
reading or cue text is written to diagnostics or connectors. High frustration
aimed at the assistant shortens replies and suppresses nonmandatory questions;
high urgency skips councils. Terse neutral messages such as `stat?` remain
neutral.

## Execution posture and self-knowledge

`GET /api/settings` exposes the execution posture:

```json
{"execution":{"mode":"ownerMachine","sandbox":"off|on","home":"real","env":"real","confinementOptIn":false}}
```

The default is `ownerMachine`: Marble shell and CLI work runs as the owner with
the real home directory and environment so installed CLIs use their existing
logins. Sandboxed confinement is an explicit opt-in. Guardrails remain
action-level: money, send-as-owner and destructive/deletion actions ask;
secrets and typed input are never logged or exposed.

`GET /api/host/context` returns machine-readable capability facts for clients
and agents:

```json
{"capabilities":{"bash":true,"browser":true,"desktop":true,"cli":{"devin":true,"codex":true,"claude":true,"gh":true,"git":true},"connectors":true,"webrtc":true},"tools":["glass.cli.start"],"limits":{"maxParallelEngines":4},"build":{"commit":"…","version":"…"}}
```

The agent prompt's host context must be generated from these facts rather than
hand-written contradictions. Every marble receives the base kit (`bash`,
browser, workspace read/write, vault-secret fill) unless the owner explicitly
restricts it; roles specialize through prompts, models and memory rather than
by removing basic tools.

## Security and privacy invariants

1. Sandboxed bash, skills, connector subprocesses, browser pages, and model
   output never receive direct access to the credential store.
2. Connector credentials are injected only by the host immediately before a
   brokered connector operation or process launch, and are redacted from logs,
   transcripts, events, diagnostics, and exported state.
3. Prompt-injected browser content cannot authorize connector use, grants,
   credential access, desktop control, or send-as-owner actions.
4. `signIn`, `payment`, and `sendAsUser` always require the owner first, even in
   Unattended mode. Remembered approvals never cover payment, send-as-owner or
   deletion; browser sign-in may be remembered only per exact origin while a
   usable vault credential is bound to that origin, and irreversible actions may
   be remembered only within their approved scope.
5. The existing “Marble and your host are on different builds.” warning remains
   intact and unchanged in clients.
6. Human-action items are transcript-native inline cards in chat on web and
   iOS; Activity-tab-only presentation is non-compliant.
