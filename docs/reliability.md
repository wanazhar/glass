# Reliability laboratory

The reliability laboratory is a local release-checking tool. It stores scenario
definitions, fixture controls, independent side-effect oracles, and replay
evidence with the source code.

The source declares Linux x86-64, Linux arm64, macOS x86-64, and macOS arm64.
The current local reliability evidence is Linux ARM64 only; it is not a claim
that the other targets have passed native verification.
Windows receives browser-free source/contract checks. Native Windows browser
and PTY reliability are not certified.

## Contracts

| Contract | Purpose |
|---|---|
| Scenario v1 | Define fixtures, operations, expected state, counters, forbidden outcomes, and budgets. |
| Fixture v1 | Define deterministic controls, faults, and independent oracles. |
| Replay v1 | Bind redacted events and observations to one scenario and environment. |
| Capability suite v1 | Group scenarios for matrix validation. |

The schemas are in [docs/schema](schema/reliability-scenario-v1.schema.json).

The checked-in fixtures are:

- `crates/glass-browser/tests/fixtures/reliability-scenario-v1.json`;
- `crates/glass-browser/tests/fixtures/reliability-fixture-v1.json`;
- `crates/glass-browser/tests/fixtures/reliability-lab.html`; and
- `crates/glass-browser/tests/fixtures/reliability-submit.json`.

The fixture tests target replacement, renaming, duplication, reordering,
movement, overlays, frame detachment, delayed effects, and counted submit
effects. The fixture does not use Glass decision logic.

Validate the checked-in deterministic matrix and write its inventory report:

```console
python3 scripts/check-reliability-matrix.py reliability-matrix.json
```

This validates scenario coverage, target rows, workflow sources, forbidden
outcomes, and independent fixture oracles. The inventory explicitly reports
`runtime_certification: not_run`; it does not turn static contract validation
into runtime certification.

## Run a scenario

Set up a local fixture server. Then run:

```console
glass certify run \
  --scenario scenario.json \
  --fixture crates/glass-browser/tests/fixtures/reliability-fixture-v1.json \
  --url http://127.0.0.1:8000/fixture.html \
  --workflow-root tests/fixtures \
  --output evidence.json
```

The runner:

1. validates the manifest;
2. navigates to the local fixture;
3. runs only allowlisted fixture controls;
4. writes redacted evidence; and
5. reports the independent oracle result.

The runner rejects workflow sources outside `--workflow-root`.

The capability-suite smoke test can persist its redacted evidence by setting
`GLASS_RELIABILITY_EVIDENCE_DIR`. A local checkout can merge those files and
run the scorecard against the local binary:

```console
python3 scripts/merge-reliability-evidence.py \
  evidence/reliability-matrix.json evidence/reliability
python3 scripts/certify-reliability-matrix.py \
  evidence/reliability-matrix.json \
  --scenarios crates/glass-browser/tests/fixtures/reliability-capability-suite-v1.json \
  --binary target/debug/glass \
  --version 0.3.14 \
  --output evidence/reliability-scorecards.json
```

The local scorecard requires all six scenarios, both redacted replay and
independent oracle evidence, and a complete clean run for the evidence it is
given. A local scorecard is not a cross-platform or published-release claim.

Renderer and browser disconnect probes are unsupported for release
certification when the browser cannot provide a complete post-fault oracle.
A denied raw-CDP path is also non-certifying.

Run the browser smoke tests:

```console
GLASS_E2E=1 cargo test --test browser_smoke reliability_lab_controls
GLASS_E2E=1 cargo test --test browser_smoke reliability_runner_generates_live_fixture_evidence
```

## Offline commands

Inspect a plan without Chrome:

```console
glass certify plan \
  --scenario crates/glass-browser/tests/fixtures/reliability-scenario-v1.json \
  --fixture crates/glass-browser/tests/fixtures/reliability-fixture-v1.json
```

Validate a replay:

```console
glass certify replay \
  --scenario crates/glass-browser/tests/fixtures/reliability-scenario-v1.json \
  --input replay.json
```

Compare two replays:

```console
glass certify replay-diff \
  --scenario crates/glass-browser/tests/fixtures/reliability-scenario-v1.json \
  --before baseline.json --after candidate.json
```

Evaluate release evidence:

```console
glass certify release \
  --version 0.3.14 \
  --scenarios scenarios.json \
  --observations observations.json \
  --replays replays.json
```

The release command fails closed when:

- a scenario is missing;
- a hash does not match;
- oracle or runtime evidence is incomplete;
- a budget is invalid;
- a forbidden outcome is present;
- a run fails, is indeterminate, or is unsupported; or
- a replay does not match its observation.

A safe refusal passes only when the declared terminal state and independent
oracle agree.

## Limits

The laboratory uses local deterministic fixtures. It does not discover public
sites. It does not publish a scorecard.

Use the [read-only real-site procedure](reliability-real-site.md) for manual
read-only evidence. Do not put credentials, cookies, page values, or
unredacted traces in evidence bundles.
