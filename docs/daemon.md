# Local daemons

Glass has two local daemon surfaces. They share a command shape but not an
authority model:

- `glass daemon ...` is the durable Glass Dev workspace daemon. It owns
  project workspaces and their resident services.
- `glass-browser daemon ...` is the browser-only MCP daemon. It accepts local
  MCP clients and gives each connection an isolated browser/session namespace.

Neither daemon opens a TCP listener or provides remote access. Platform
certification is recorded only after the corresponding native CI job passes.

## Glass Dev workspace daemon

### Project-session registry

The development daemon uses a Unix-domain socket on Linux/macOS and a byte-mode
named pipe on Windows. Its registry contains at most eight workspace actors.
Each actor owns one `DevelopmentWorkspace`, its resident services, and a
64-command queue. Registry borrows cover only lookup/open/list/close; a long
operation in one workspace cannot hold a global workspace-state lock. A 50 ms
actor tick advances autonomous task DAGs without client polling.

Development clients that name the same durable workspace attach to the same
authoritative browser service and resident resources. The workspace actor, not
the socket connection, owns that identity.

### Start and stop

```console
glass daemon start
glass daemon status
glass daemon doctor
glass daemon logs
glass daemon stop
```

Use `--socket PATH` and `--status PATH` to set explicit endpoint and status
paths. On Unix the defaults are under the per-user runtime or local-data
directory; on Windows the pipe name is derived from the per-user local-data
path.

`daemon start` retains the spawned child until the status file confirms that
the same process owns the requested endpoint. If the process exits early,
startup reports that exit; if readiness times out after three seconds, Glass
terminates and reaps the child before returning the timeout.

### Access control

The Unix socket has mode `0600`. On Linux, Glass checks `SO_PEERCRED`; only
the same operating-system user may connect. On macOS, socket ownership and
mode provide the local access boundary.

On Windows, Glass derives a stable per-user pipe name, requires the
`\\.\pipe\glass-dev-*` namespace, rejects remote pipe clients, claims the
first pipe instance, and requires the private 256-bit daemon token written
next to the status file. Named-pipe endpoints vanish when their owner exits;
stale status is rejected using the recorded PID.

Windows CI natively proves start/status/stop, workspace open, a confined tool
call, fresh-client reconnect, endpoint rejection, and cleanup. Cross-compiling
on Unix is useful source evidence but is never reported as native proof.

### Workspace protocol

The native daemon protocol provides `workspace.open`, `workspace.list`,
`workspace.inspect`, `workspace.tool`, `workspace.events`, and
`workspace.close`. Long-running work and every mutation use
`operation.submit`, `operation.inspect`, `operation.list`,
`operation.events`, `operation.cancel`, and `operation.reconcile`. Close
explicitly shuts the actor down and reaps owned resources; it does not delete
project files or persistent timeline data.

A retained workspace actor owns buffers, PTYs, language servers, resident-agent
sessions, task DAGs, kernels, debuggers, experiments, and its browser service.
Glass Core is the resident agent engine. New socket clients inspect the same
actor and its resources. The registry keeps a workspace entry until its actor
acknowledges shutdown after dropping its owned workspace. Concurrent close
requests are serialized. If shutdown cannot be sent or acknowledged, the entry
remains available for retry or reconciliation.

### Recoverable operations

`operation.submit` requires a client-generated request ID, actor, tool call,
workspace revision guard, and mutation declaration. It immediately returns a
stable workspace-scoped operation ID. Repeating the request ID is idempotent:
the daemon returns the existing operation and never starts a duplicate.

Each retained record moves through `queued`, `running`, then exactly one of
`succeeded`, `failed`, `cancelled`, or `indeterminate`. Records include bounded
timestamps, actor and operation type, revisions before/after, result reference,
failure reason, cancellation intent, and whether a failed observation is safe
to retry. The registry retains at most 128 operations and 512 operation events.
External clients may disconnect, reconnect, inspect the same actor, resume
`operation.events` from the returned `cursor`, and reconcile the terminal
result without guessing whether an effect occurred. `hasMore` indicates
another page.

Running cancellation is cooperative at the Glass tool boundary. A cancel
request is recorded immediately; the owned synchronous tool is still joined
and its resources reaped. A successful worker result becomes `succeeded` and
an ordinary worker error becomes `failed`, even when cancellation was
requested while it was running. The operation becomes `cancelled` when
cancellation prevents a queued operation from starting. If the worker cannot
report an authoritative outcome, the operation becomes `indeterminate` and is
never presented as success. Daemon shutdown cancels queued/running operations
and waits for the owned worker before acknowledging shutdown.

If an operation worker panics, Glass marks that operation `indeterminate` and
reopens the workspace actor from its durable root, restoring the resident-agent
broker settings. A poisoned operation registry is recovered under its mutex;
active records become `indeterminate` before the poison flag is cleared, so
inspection and later operations can continue.

Each request and response is limited to 1 MiB. When a result exceeds the
response limit, the daemon sends a bounded error response with the valid
request ID and continues reading that client's stream. Direct `workspace.tool`
remains available for bounded observations. It rejects mutations and known
long-running tool families with an instruction to submit an operation.

### Workspace events

`workspace.events` accepts `workspaceId`, an optional exclusive `since`
sequence (default `0`), and a `limit` from 1 through 256 (default 128). Each
workspace retains the newest 512 event envelopes across client disconnects.
Responses include `cursor`, `hasMore`, `oldestSequence`, `newestSequence`,
`capacity`, cumulative `droppedEvents`, and `lostBefore` when the requested
cursor predates retained history. Resume from `cursor`, the last delivered
sequence; `newestSequence` is the buffer high-water mark, not a page cursor.

Event kinds include `workspace.changed`, `agent.event`, `task.changed`,
`process.output`, `browser.revision`, `lsp.diagnostics`,
`debugger.stopped`, `test.completed`, `git.changed`, and
`experiment.changed`. Envelopes contain sequence, timestamp, workspace and
tool-call identity, and success only. They deliberately omit command output,
prompts, secrets, and private reasoning; clients retrieve governed details
through the authoritative tool or inspection API. The stream is a bounded
reconnect cursor, not an unbounded audit log or a server-pushed network
subscription.

## Browser-only MCP daemon

The `glass-browser` daemon is Unix-only in the current source. It accepts local
clients on a mode-`0600` Unix socket and starts one isolated MCP child session
per connection. At most four client sessions are active. Each client may have
four in-flight requests, and the daemon has a sixteen-request global limit.

### Reuse one live MCP session

Keep one MCP process and transport connection open for a sequence of related
operations. The MCP bridge starts its browser runtime session lazily on the
first browser tool call and retains it in the connection's session store; later
calls on that connection reuse the same owned browser process and active
target. The stdio server closes that owned session when its input reaches EOF.

Reconnects are intentionally not a browser-session handoff: a new stdio
process or daemon socket connection gets a new session namespace and must
observe again before acting. This boundary prevents one client from adopting
another client's endpoint or browser state. The daemon is a local MCP
transport and lifecycle owner, not a general-purpose Chrome WebSocket broker.

### Status and recovery

The browser daemon status document follows
[glass-daemon-v1.schema.json](schema/glass-daemon-v1.schema.json). It includes
the process ID, protocol version, Unix transport, active client-session count,
current mutation lease owner, active workflow request IDs, and recovery state.
The daemon never writes a lease token to status or logs. `glass-browser daemon
logs` returns at most 64 KiB from the local log file.

When the browser daemon stops or restarts, active workflow requests become
interrupted. A caller must reconcile each request from its checkpoint before
it resumes. The daemon stores recovery data in a versioned record. The doctor
command reports this state as `reconciliation_required`. After reconciliation,
acknowledge every request:

```console
glass-browser daemon acknowledge-recovery --request-id REQUEST_ID [...]
```

Glass rejects partial, unknown, and duplicate acknowledgements.
Acknowledgement does not resume a workflow and does not grant a lease.

### Mutation leases

Clients must negotiate the `localDaemon` capability before they use browser
daemon lease operations. Use these MCP methods:

```text
glass/lease/acquire  {"ttlMs": 100..900000}
glass/lease/renew    {"token": "...", "ttlMs": 100..900000}
glass/lease/release  {"token": "..."}
```

One client may hold the mutation lease for `daemon-default`. Observation
operations do not require the lease. Mutation requests must send the token as
`arguments.leaseToken`. A disconnected client releases its lease after its
active requests finish. The lease owner is tied to the local socket connection.
Do not write the lease token to a log or file.

## Failure and shutdown matrix

| State | Meaning | Operator action |
|---|---|---|
| stale status, dead PID | prior daemon did not cleanly remove metadata | run `daemon doctor`; start performs bounded stale-state recovery |
| socket exists but is not compatible | another local service or malformed endpoint owns the path | do not connect or delete blindly; inspect ownership and use explicit paths |
| lease expired/disconnected | browser-daemon mutation authority is gone | acquire a new lease after observing current state |
| `reconciliation_required` | browser daemon stopped with active workflow requests | reconcile every request checkpoint, then acknowledge exact IDs |
| project session evicted | resident project resources were closed | reopen the root and restart required processes |

Stop the daemon before uninstalling the owning package. A forced package
removal does not stop an already running daemon process or remove its local
data.
