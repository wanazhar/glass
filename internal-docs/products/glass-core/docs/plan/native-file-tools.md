# Direct native file tools

Implementation record. Scope and verification statements describe the recorded checkpoint. See the [current guides](../../../../../products/glass-core/docs/INDEX.md) for supported user behavior.

Expose read/edit/write using the existing bounded revision-checked file engine.
Keep bash for search, pipelines, builds, tests and processes. Schemas stay compact;
advanced CLI helpers remain available. No duplicate file implementation.

Contracts: workspace confinement and no-follow paths; read-only profile refuses
mutations; hook/mod/extension authorization precedes execution; read-before-write
tracks native reads; previews do not claim writes; native calls retain issue order
and service input while running. File errors are ordinary repairable tool results.
Reserve builtin names against extension/mod shadowing. Existing planning mode stays
inspect-only. Validate release provider-wire and PTYs at 20x8/40x24/80x30, final
workspace tests, clippy and performance smoke, then Luna medium review.

## Verification

Completed against `target/release/glass-core`:

- 824 workspace tests pass; strict workspace clippy with all targets passes.
- Direct provider dispatch passes writable/read-only headless cases and PTYs
  at 20x8, 40x24 and 80x30, outside Git repositories. Exercises blind overwrite
  refusal, native reads, preview/apply, create-only writes, stale revisions,
  line edits, workspace escape refusal and durable paired tool records.
- Tool repair, background jobs, tooling foundation, context inspection,
  neuralnets and agent smoke regressions pass.
- Offline performance smoke passes, including input/redraw and 12,000-record
  history. Report: `/tmp/gc-direct-files-performance.json` (local measurement).
- GPT-6-Luna medium reviewed dispatch, cancellation, permissions, schemas and
  presentation; no blocker found. Read-before-write can precede the read-only
  permission error for unread existing files; both refuse the mutation.

No PATH binary installation or publication was performed.

## Follow-up bug hunt

Two GPT-6-Luna medium agents audited runtime/tool contracts and UI/UX; a separate
Luna medium agent reviewed the fixes. Confirmed and corrected:

- Hook halt now cancels the turn across native, shell and inline dispatch,
  preserving a result for each skipped call and preventing provider continuation.
- Native edit/write results include the existing stale-read advisory.
- Native refusal cards retain tool/path identity; file paths use a file marker.
- The no-color terminal writer buffers incomplete CSI sequences (64-byte cap),
  preserving emphasis across fragmented Crossterm output and scroll redraws.
- Updated stale UI smoke expectations for Escape and attachment selection.

Regression coverage includes native/bash hook halt batches, native stale reads,
refusal identity, fragmented SGR, and exact scrolling cells/styles in both color
modes. Final workspace suite: 826 tests; strict all-target clippy passes.

Final optimized release validation passed: exact wheel roundtrip cell/style
comparisons at five sizes with NO_COLOR both enabled and unset; direct native
file tools at 20x8/40x24/80x30; hook halt batches; broad UI polish flow; offline
performance thresholds. Local evidence logs use `/tmp/gc-hunt-release-*.log`;
performance report is `/tmp/gc-hunt-performance.json`.

## Second bug hunt

Two Luna medium agents audited additional runtime and UI paths; an independent
Luna medium reviewer found no blocker in the corrections:

- Opening a background completion from Attention now uses a non-owning job
  observer. Closing it preserves completed logs and running sibling jobs; the
  main session handle retains cleanup ownership.
- Terminal sanitization renders bidi formatting controls as visible Unicode
  escapes. Natural RTL text and emoji joiners remain intact, as do raw JSON/model
  data. This prevents invisible direction overrides from spoofing displayed paths.

Added unit coverage for observer cleanup and bidi handling and a release PTY
regression for Attention, sibling jobs, and escaped output at 80x30/40x24/20x8.
Workspace tests: 828 pass. Strict all-target clippy passes.

Second-round final release checks passed: Attention inspector and bidi CLI/JSON
fidelity at all three sizes, native files/jobs, exact no-color scroll roundtrip at
five sizes, and performance thresholds. Evidence: `/tmp/gc-hunt2-release-*.log`
and `/tmp/gc-hunt2-performance.json`.

## Third bug hunt

Two Luna medium hunters and an independent Luna medium reviewer checked runtime
ownership and transcript navigation. Corrections:

- Foreground shell completion stops remaining members of its owned process group
  before joining output readers, avoiding hangs when ordinary background children
  retain stdout/stderr. Persistent processes should use bash jobs. Descendants
  that deliberately escape the process group can still retain inherited pipes.
- When both output streams overflow, the result exposes both saved log paths
  without combining or copying the files.
- Search positions the viewport at matching text instead of overriding it with
  the end of an expanded tool card.
- Session switches reset live reasoning, parked views, and expanded-card state.

`scripts/smoke-pipes-search.py` exercises inherited pipes, both overflow paths, and
search placement through the actual binary at 80x30, 40x24, and 20x8.

Third-round verification: 830 workspace tests pass serially, strict all-target
Clippy passes, and the actual release binary passes the new regression,
presentation, native files/jobs, CLI workflow, scrolling, and performance checks.
The parallel test run hit a transient inherited session-lock failure in the
compaction reopen test; the complete serial run passed. Release prompt startup
median was under 8 ms; visible key latency under 0.2 ms. Evidence:
`/tmp/gc-round3-*.log` and `/tmp/gc-round3-performance.json`.

## Fourth bug hunt

Two Luna medium hunters checked runtime recovery and UI state; an independent
Luna medium reviewer reviewed the fixes. Recovery now snapshots completed results
before retry, prefers the latest matching result, consumes each replay once, and
ends replay after the first valid batch. Newly issued identical tool calls then
execute normally instead of receiving stale cached results.

Spill hashing now uses a 32 KiB buffer instead of loading the whole saved log.
Blob range reads seek and read only the requested range, and oversized lengths
cannot wrap the range calculation. Unique atomic temporary files permit concurrent
identical writes; stale names left by crashes are skipped safely. New Rust tests
cover saturated ranges and concurrent deduplication. `smoke-retry-fresh.py` verifies
one safe replay followed by fresh execution at 80x30, 40x24, and 20x8. It reproduced
the stale replay defect against the preceding release.

The UI hunter found no new behavior defect, and the motion/input suite passed.
Outdated reader action labels and navigation fixture record assumptions were
updated to exercise the current UI and metadata format.

Final fourth-round evidence: 832 workspace tests pass serially; strict all-target
Clippy and the optimized build pass. The unchanged release binary passes retry
freshness, inherited-pipe/dual-spill/search, reader, navigation, native files/jobs,
motion, daily-use polish, and performance checks. No-color exact scrolling is
also checked at five sizes. Release prompt startup medians stay under 6 ms and
visible key latency under 0.15 ms. Logs: `/tmp/gc-round4-*.log`; performance artifact:
`/tmp/gc-round4-performance.json`. Reader and navigation are now included in the
roadmap release acceptance runner alongside the new recovery regression.

## Fifth bug hunt

Two Luna medium hunters checked runtime and UI state; an independent Luna medium
reviewer accepted the corrections. Confirmed fixes:

- Foreground output drains use nonblocking reads and a 100 ms grace period after
  shell completion. A detached descendant cannot hold the drain joins open.
  Buffered output is retained; cutoff is explicitly marked incomplete/truncated.
  Setup/read failures retain their actual error and a separate I/O diagnostic.
  Detached processes are not claimed to have been terminated.
- Job polling rejects manually supplied offsets inside UTF-8 characters and
  directs callers to the previous `next_offset`; valid incremental polling keeps
  complete Unicode scalars intact.
- Live transcript search refresh retains viewport and selected match instead of
  navigating back to the first result on every streamed delta. The gated release
  PTY regression reproduced the jump on the preceding release, then passed with
  the fix through both streaming updates and turn completion at 80x30/40x24/20x8.

New Rust regressions cover escaped-child capture, invalid Unicode cursors, and
live search refresh. `smoke-stream-search.py` is included in release acceptance;
`smoke-pipes-search.py` now also checks detached pipes and explicit cutoff output.

Final fifth-round evidence: 835 workspace tests, strict all-target Clippy, optimized
build, and all targeted release PTYs pass. Coverage includes streaming search,
ordinary/detached pipe capture, Unicode job polling, native files/jobs, retry
freshness, reader actions, motion/busy input, and no-color exact scroll roundtrips.
Performance thresholds pass both alongside the PTYs and in an isolated rerun;
isolated worst startup median was 5.37 ms, key latency 0.124 ms, and redraw
0.311 ms. Evidence: `/tmp/gc-round5-*.log` and
`/tmp/gc-round5-performance-isolated.json`.
