# Resident debugger service

Glass Dev owns each debug adapter, DAP connection, debuggee PTY, and bounded
state history. Stdio adapters such as debugpy and `lldb-dap` use framed DAP
directly. TCP-only adapters such as Delve use an explicitly configured loopback
address; Glass still starts and stops the adapter process and rejects non-local
TCP endpoints.

## Reverse requests and process ownership

The initialize request advertises `supportsRunInTerminalRequest`. An adapter
`runInTerminal` request is validated, answered, and launched through the Glass
PTY process manager with exact argv values rather than shell interpolation.
The requested working directory must remain under the canonical workspace.
Arguments, environment, process count, output, and protocol queues are bounded.
The resulting process ID, PTY snapshot, output, and lifecycle remain observable
through `glass.debug.inspect` and `glass.debug.processes`. Stopping or dropping
the debugger owner terminates its debuggee process tree.

Unsupported reverse requests receive an unsuccessful DAP response and produce
a `glass/reverseRequest` event instead of deadlocking the adapter. `startDebugging`
is intentionally unsupported until nested session authority and ownership are
defined.

## Configuration and surfaces

Trusted project configuration may define a DAP adapter in `glass.toml`:

```toml
[dap.go]
command = "dlv"
args = ["dap", "--listen=127.0.0.1:38697"]
tcp_address = "127.0.0.1:38697"
connect_timeout_ms = 10000
```

The configured adapter runs as the launching OS user; project configuration
does not sandbox it. MCP, the resident engine, daemon, and TUI calls share the
`glass.debug.*` router. The TUI exposes named
sessions, launch/attach, breakpoint and execution controls, threads, stack,
scopes, variables, watches, console evaluation, events, supervised processes,
and a complete session snapshot. Browser/runtime causal links are recorded by
the development graph and replay service rather than invented by the debugger.

Press **F5** in Code to open Run and Debug. The menu lists detected and
configured test suites, saved commands, and DAP launch profiles. It can
rerun an unresolved failed check or filter the detected Cargo suite by the
name of the saved Rust `#[test]` at the cursor. Saved Python test functions
and methods in `Test*` classes select a pytest node ID. Saved JavaScript and
TypeScript `test`/`it` calls select their file and full test name, including
static enclosing `describe` names. Direct `jest` and `vitest` package test
scripts are supported through npm, pnpm, or Yarn. Custom test-script wrappers
keep the whole-suite action. Install the project's runner before launching.

Pytest parameterized functions run all their parameter cases. JavaScript
`.each` tests use the static title and its placeholders to select the family.
Names computed from variables or interpolated template strings have no
cursor action. Syntax parsing excludes comments and unrelated helper functions.
Dirty buffers must be saved before a cursor action appears. The confirmation
shows the selected target; existing failed-test reruns keep that selector.
Selection arguments are passed directly to the runner without a shell.

The selector follows [pytest node IDs](https://docs.pytest.org/en/stable/how-to/usage.html),
[Jest name and path filters](https://jestjs.io/docs/cli), and
[Vitest filtering](https://vitest.dev/guide/filtering.html).

Press **F9** in a saved Code buffer to toggle a breakpoint at the cursor.
Glass keeps the breakpoint by file and line across workspace restarts and
sends all saved breakpoints when a launch profile starts. An open circle
marks a saved breakpoint. A filled circle means the selected adapter
verified it. Edit breakpoints before launching to use the updated set.

In Code Normal mode, press **Space**, then **d** to open Debug Actions over
SSH. Use **b** to toggle a breakpoint, **r** to choose a run target, **c** to
continue, **n** to step over, **i** to step into, **o** to step out, and **v**
to inspect the stopped thread. The inspector shows the call stack and
locals for the selected frame. Use **j/k** to select a frame, **u/d** to
select a value, **l** to open fields or elements marked with **+**, and
**h** to return to the parent value. **Enter** jumps to the selected frame's
source. **q** or **Esc** closes the inspector.
The same actions are available through **Ctrl-K** in Code.

Use **Space d t** or **Breakpoint conditions** in the Code palette to set a
condition at the current saved source line. **Tab** switches between the
boolean condition and hit-condition fields, **Enter** saves, and **Esc**
cancels. Empty fields clear the corresponding condition. Hit conditions use
the selected adapter's expression syntax. Saving enables that breakpoint and
updates the selected live adapter when available. Saved conditions are sent
on subsequent profile launches. Adapters must advertise support for the
requested condition types; unsupported conditions produce an error.

Use **Space d w** or **Watch expressions** in the Code palette to manage up to
16 expressions for the workspace. **a** adds, **Enter** edits, **x** removes,
and **u/d** selects a watch. **j/k** changes the stopped frame. Each expression
shows its value or evaluation error, refreshing when the selected frame or
stop changes. **v** opens locals; **w** returns to watches from the inspector.
Expressions persist across workspace restarts. Each expression is a single
line of up to 512 bytes. Evaluation runs through the debug adapter and may
execute code according to that adapter's language semantics. Results from a
changed or resumed stop are discarded.

With a stopped profile selected, **F5** continues execution, **F10** steps
over, **F11** steps into, and **Shift-F11** steps out. You can still choose a
run target with **Space d r**. Execution controls use the workspace's
confirmation prompt, where **y** approves and **n** cancels.

Add a `launch` table to an adapter to list it in the menu. Glass passes the
table to the adapter as DAP launch arguments. With `follow_source = true`,
Glass opens the top stopped frame when its source is in the workspace and
the focused editor buffer has no unsaved changes.

```toml
[dap.native]
command = "lldb-dap"
follow_source = true

[dap.native.launch]
program = "/absolute/path/to/program"
stopOnEntry = true
```

## Certification truth

The local deterministic suite proves framing limits, malformed input,
adapter crash, timeout, unsupported reverse requests, real reverse requests,
loopback TCP, disconnect cleanup, and orphan process-tree cleanup. A real
debugpy lifecycle test covers breakpoints, threads, stack, scopes, variables,
watch evaluation, continue, termination, and cleanup when debugpy is installed.

Linux CI installs pinned debugpy 1.8.21 and Delve 1.27.1 plus the runner's LLDB
package, then runs real source-level lifecycle tests for all three materially
different adapter families. These are native claims only after that job passes;
an environment-gated test that skips because an adapter is absent is not
certification evidence. Delve uses its documented streaming TCP DAP transport;
debugpy and LLDB use stdio.

