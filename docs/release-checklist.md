# Release checklist

Status: Current repository process

## Canonical release procedure (mandatory)

This is the only supported release path. Copy these gates into a new
versioned section of the [internal release checklist] before starting. Do not
mark a gate complete from intent: every checked box must have command output,
a workflow URL, or a registry/GitHub record in the [internal release
evidence]. A pushed commit, pushed tag, dry run, or green partial job is not
publication proof.

### Gate 0 — approval and one candidate version

- [ ] Obtain explicit approval for the exact `VERSION`, source push, signed tag,
      crates.io publication, GitHub Release, and issue update.
- [ ] Choose one stable `VERSION` and release date. Do not reuse a failed
      candidate tag or silently change the version during the run.
- [ ] Update the workspace/package versions, `Cargo.lock`, Rust client metadata,
      changelog, release notes, [internal release evidence], feature-parity
      metadata, and every current-version assertion in the validation scripts.
- [ ] Confirm the release notes contain the required headings and no
      pre-publication wording such as “unpublished”, “candidate”, “not ready”,
      or “do not publish”. Run the release-note generator and validator before
      tagging.

### Gate 0A — semantic current-documentation audit

Structural validators and link checks do not prove that a prose statement about
the current release is true. Complete this audit before the candidate is pushed
or tagged. A clean result from the existing validators is not a substitute.

- [ ] Run the dynamic audit, which derives `VERSION`, identifies the prior
      stable tag, enumerates every non-ignored Markdown file, and writes a
      complete report:

```console
AUDIT_REPORT="${TMPDIR:-/tmp}/glass-release-documentation.json"
python3 scripts/check-release-documentation.py \
  --require-previous-version \
  --report "$AUDIT_REPORT"
```

- [ ] Review every `semantic_audit_hits` entry in the JSON report, including
      hits in a document that is otherwise current. The report classifies each
      hit as `current`, `historical`, `record`, or `generated`; record any `TEST/EXAMPLE`
      disposition separately. Every current publication/version claim must name
      `VERSION` and agree with package metadata, registry state, and the release
      evidence. Every historical hit must be visibly scoped and must not be
      phrased as the current/latest release.
- [ ] Preserve the complete JSON report and its `semantic_audit_hit_count` in
      the [internal release evidence] or as an attached audit artifact. A
      truncated terminal excerpt, an unreviewed pager result, or “no matches” is not
      evidence that the audit was completed.
- [ ] Compare user-facing shortcut/key tables and help text against the
      implementation and tests (`crates/glass-dev/src/tui/`), including
      responsive phone routes, aliases, palette keys, editor keys, and browser
      history keys. Update README, architecture guides, and in-app help as one
      surface; do not audit only the README. Run
      `python3 scripts/check-tui-shortcuts.py`; its inventory is consumed by
      in-app help and checks the required public markers.
- [ ] Resolve every current-document link and run `scripts/release-certify.sh`
      after the semantic review. It is the common local/CI source gate and
      includes version sync, release truth, documentation, package, rustdoc,
      and fuzz-workspace validation. The release-truth audit discovers every
      non-ignored Markdown file; it does not use a hand-maintained document
      list.
- [ ] Record the exact source set, search command, hit count, classifications,
      unresolved count (`0`), and validator output in
      the [internal release evidence] before Gate 1. “No matches” is not
      evidence unless the searched file set and exclusions are recorded.

### Gate 1 — validate the candidate source before any tag

Run the common source gate once, not a second hand-maintained copy of its
individual commands:

```console
scripts/release-certify.sh
cargo deny check
cargo audit
```

- [ ] Run the recorded live-browser and PTY suites where the [internal release
      evidence] requires them; record the target, architecture, browser, Rust toolchain,
      and exact commands.
- [ ] Inspect the two package archives produced by `scripts/release-certify.sh`
      and review their file lists; do not package the same candidate a second
      time:

```console
ls target/package/glass-browser-*.crate target/package/glass-dev-*.crate
```

- [ ] Run both crates.io publish dry runs without uploading:

```console
cargo publish --package glass-browser --locked --dry-run --no-verify
cargo publish --package glass-dev --locked --dry-run --no-verify \
  --config 'patch.crates-io.glass-browser.path="crates/glass-browser"'
```

- [ ] Run the clean-install/upgrade smoke test from the previous published
      version. Do not treat a local `cargo install --path` as a registry test.
- [ ] Confirm the working tree contains no generated profiles, screenshots,
      logs, package archives, or unrelated changes.
- [ ] Re-run Gate 0A after the final documentation/release-note edits and before
      committing the source. Any later change to a current guide, README, help
      text, or shortcut table invalidates this proof and requires a fresh audit.

### Gate 2 — commit and prove the exact source

- [ ] Commit the candidate with the release metadata and documentation only
      after Gate 1 passes.
- [ ] Push the release commit to `main`; capture `SOURCE_SHA` and verify
      `origin/main` resolves to that exact SHA.
- [ ] Wait for the complete main CI workflow for `SOURCE_SHA`. Query the run's
      `headSha` and `conclusion`; do not accept “the latest CI is green” when it
      tested a different commit. Require the successful exact-source
      `release-certification` artifact and the matching fuzz certification.
- [ ] Confirm branch CI and fuzz runs are the source of truth for `SOURCE_SHA`;
      tag pushes do not start a second full source matrix.
- [ ] The tag release workflow must consume those exact-source certifications;
      it must not rerun the full source suite after the branch push has already
      passed.
- [ ] If CI fails and is rerun, record both the original failed run and the
      successful rerun. A successful rerun does not erase the original failure.

### Gate 3 — generate, sign, and push exactly one tag

- [ ] Generate the tagged release notes from `SOURCE_SHA`:

```console
python3 scripts/generate-release-notes.py \
  --version "$VERSION" \
  --tag "v$VERSION" \
  --commit "$SOURCE_SHA" \
  --repository wanazhar/glass \
  --run-url "https://github.com/wanazhar/glass/actions/runs/$CI_RUN_ID" \
  --output "/tmp/glass-release-notes-$VERSION.md"
```

- [ ] Re-run the release-documentation and release-note validators after
      generating the notes.
- [ ] Re-run the complete Gate 0A semantic documentation audit after generating
      the notes; the exact audited tree must be the tree that is tagged.
- [ ] Create a signed annotated tag on `SOURCE_SHA`, verify it locally with
      `git tag -v`, and verify GitHub reports the tag signature as valid.
- [ ] Push the tag only after the source CI and signature checks pass. Never
      move, delete, or force-update a published or failed release tag.

### Gate 4 — let the exact-tag workflow publish

- [ ] Confirm that `v$VERSION` triggered
      `.github/workflows/crates-release.yml`; capture its exact run ID.
- [ ] Watch the entire run to a terminal `success` conclusion:

```console
gh run watch "$RELEASE_RUN_ID" --exit-status --interval 15
gh run view "$RELEASE_RUN_ID" --json status,conclusion,headSha,jobs
```

- [ ] Confirm the workflow completed validation, package checks, dry runs,
      registry-state checks, ordered publication (`glass-browser` first,
      `glass-dev` second), clean registry installs, and GitHub Release creation.
- [ ] Do not run a separate `cargo publish`, `gh release create`, or manual
      registry upload while the exact-tag workflow is running. If the workflow
      fails, stop and use the recovery rules below.

### Gate 5 — verify public publication and native evidence

- [ ] Query the exact crates.io version endpoint for both crates with an
      explicit user agent. Require HTTP 200, the exact version, and
      `yanked: false`.
- [ ] Search for and clean-install both exact registry versions, then run the
      installed `glass`, `glass-browser`, and `glass-dev` help smoke checks.
- [ ] Verify the GitHub Release for `v$VERSION` is non-draft, non-prerelease,
      marked latest, source-only, and attached to the exact signed tag.
- [ ] Dispatch native certification for the exact tag and exact
      `EXPECTED_SHA`; record the run ID and every job result.
- [ ] Record the fuzz workflow run that tested the release source. If it tested
      a different commit, label it as non-exact-source evidence rather than
      claiming exact-tag fuzz coverage.

### Gate 6 — record and close

- [ ] Add the source SHA, signed tag, CI run, release run, publication
      timestamps, crate states, clean-install result, native run, fuzz run, and
      GitHub Release URL to the [internal release evidence].
- [ ] Mark the versioned checklist section complete only after every Gate 0–5
      proof is recorded.
- [ ] Run `python3 scripts/check-github-releases.py` and the documentation
      validators against the final tree.
- [ ] Confirm `git status --short` is clean and `main` is synchronized with
      `origin/main`.
- [ ] Only now announce the release, close the issue, or start the next
      version.

### Mandatory failure recovery

- **Candidate validation or source CI failure before publication:** stop.
  Fix the source in a new commit and use a new version/tag. Retain the failed
  tag as immutable audit evidence, record the failed workflow, add it to the
  explicit failed-candidate allowlist, and verify that neither crates.io nor
  GitHub has a public release for it.
- **Exact-tag validation failure before publication:** never delete or move the
  tag and never claim the version released. The next candidate must use a new
  version; update the changelog, [internal release evidence], and checklist
  before restarting Gate 0.
- **Partial publication or registry/API ambiguity:** do not bump the version
  merely to hide the state and do not issue an independent duplicate publish.
  Query both registry endpoints and the GitHub Release, then rerun the
  idempotent release/record workflow with explicit approval.

For a failed final-record step after publication, use the idempotent verifier
instead of manually publishing again:

```console
gh workflow run crates-release.yml --ref main \
  -f publish=false -f verify_release_records=true
```

- **Transient CI/API failure:** record the original failure and the rerun.
  “Rerun passed” is valid evidence only when the full rerun concludes
  successfully and its exact SHA is recorded.

### Required release record

Every versioned section must contain these non-empty fields:

| Field | Required value |
|---|---|
| Version/date | Stable `X.Y.Z` and publication date |
| Source | Candidate commit SHA and exact tag commit SHA |
| Signature | Local and GitHub tag-verification result |
| CI | Main CI run ID, exact `headSha`, and terminal conclusion |
| Release workflow | Exact-tag run ID and terminal conclusion |
| Registry | Both crate version endpoints, timestamps, and yanked state |
| Installation | Clean exact-version registry install result |
| Native/fuzz | Exact source run IDs or explicit bounded non-exact evidence |
| GitHub | Non-draft, non-prerelease source-only Release URL |
| Closure | Final clean tree and issue/update record |

The release is incomplete while any required field or gate is blank.

[internal release checklist]: ../internal-docs/docs/release-checklist.md
[internal release evidence]: ../internal-docs/docs/release-evidence.md
