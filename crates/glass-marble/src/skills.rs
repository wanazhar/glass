//! Durable files carried by skills, and their tightly bounded execution.
//!
//! Skill text is prompt data; file bytes are workspace data. The product
//! document stores only metadata, while this module owns validation, atomic
//! storage, materialization into the chat workspace, and execution through a
//! fresh strict Core sandbox helper.

use crate::memory::{Skill, SkillFile};
use crate::store::{StateStore, write_durably};
use crate::tools::ToolOutcome;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const MAX_SKILL_FILES: usize = 16;
pub const MAX_SKILL_FILE_BYTES: usize = 256 * 1024;
pub const MAX_SKILL_INPUT_CHARS: usize = 16 * 1024;

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 160
        && !path.starts_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part.len() <= 64)
        && path.chars().all(|ch| !ch.is_control() && ch != '\u{7f}')
}

fn media_type(path: &str) -> String {
    match path.rsplit('.').next().unwrap_or_default() {
        "sh" | "bash" => "text/x-shellscript",
        "py" => "text/x-python",
        "js" => "text/javascript",
        "json" => "application/json",
        "md" => "text/markdown",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
    .into()
}

fn sha256(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reject content shaped like a credential before it becomes a durable,
/// shareable skill file. This is deliberately conservative and only scans for
/// unambiguous token forms; it is not a secret redaction system.
pub fn contains_obvious_secret(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("-----begin")
        && (lower.contains("private key-----") || lower.contains("openssh private key-----"))
        || text.contains("ghp_")
        || text.contains("github_pat_")
        || text.contains("gho_")
        || text.contains("ghu_")
        || text.contains("xoxb-")
        || text.contains("xoxp-")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("access_token=")
        || lower.contains("secret_token=")
}

fn skill_root(store: &StateStore, skill_id: &str) -> Result<PathBuf, String> {
    if skill_id.is_empty()
        || skill_id.len() > 96
        || !skill_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("invalid skill id".into());
    }
    store
        .data_dir()
        .map(|dir| dir.join("skills").join(skill_id))
        .ok_or_else(|| "skill storage is unavailable".into())
}

fn file_path(store: &StateStore, skill_id: &str, path: &str) -> Result<PathBuf, String> {
    if !valid_path(path) {
        return Err(
            "file paths are relative, at most 160 bytes, and may not contain dot segments".into(),
        );
    }
    Ok(skill_root(store, skill_id)?.join(path))
}

fn set_executable(path: &Path, executable: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    let _ = executable;
    Ok(())
}

/// Validate one incoming file exactly as a write would, without touching the
/// store. Save flows validate the whole batch before mutating anything, so a
/// rejected save leaves the existing skill byte-for-byte intact.
pub fn validate_file(
    store: &StateStore,
    skill_id: &str,
    carried: usize,
    path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return Err("a skill file is at most 256 KiB".into());
    }
    if contains_obvious_secret(bytes) {
        return Err(
            "skill files must not contain credentials; store them in the credential vault instead"
                .into(),
        );
    }
    if carried >= MAX_SKILL_FILES {
        return Err(format!("a skill carries at most {MAX_SKILL_FILES} files"));
    }
    file_path(store, skill_id, path)?;
    Ok(())
}

/// Write one validated file and return its durable metadata, without touching
/// any skill record. The caller assembles the full metadata list and saves it
/// once, so a failure mid-batch cannot leave a half-replaced skill behind.
pub fn write_file(
    store: &StateStore,
    skill_id: &str,
    path: &str,
    bytes: &[u8],
    executable: bool,
) -> Result<SkillFile, String> {
    let destination = file_path(store, skill_id, path)?;
    write_durably(&destination, bytes).map_err(|error| error.to_string())?;
    set_executable(&destination, executable).map_err(|error| error.to_string())?;
    Ok(SkillFile {
        path: path.into(),
        media_type: media_type(path),
        sha256: sha256(bytes),
        executable,
        size: bytes.len() as u64,
        updated_at: crate::worker::now_millis(),
    })
}

/// Remove file directories belonging to no live or restorable skill. Deleted
/// skills keep their files while they sit in the recently-deleted window —
/// a restore must bring back a runnable skill, not an empty shell — so the
/// files only become orphans when the window expires.
pub fn sweep_orphaned_files(store: Option<&StateStore>, live: &[String]) {
    let Some(store) = store else {
        return;
    };
    let Some(parent) = store.data_dir().map(|dir| dir.join("skills")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() || live.iter().any(|id| id == &name) {
            continue;
        }
        if entry.path().is_dir() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Store or replace one file and return its durable metadata.
pub fn put_file(
    store: &StateStore,
    skill: &mut Skill,
    path: &str,
    bytes: &[u8],
    executable: bool,
) -> Result<SkillFile, String> {
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return Err("a skill file is at most 256 KiB".into());
    }
    if contains_obvious_secret(bytes) {
        return Err(
            "skill files must not contain credentials; store them in the credential vault instead"
                .into(),
        );
    }
    if !skill.files.iter().any(|file| file.path == path) && skill.files.len() >= MAX_SKILL_FILES {
        return Err(format!("a skill carries at most {MAX_SKILL_FILES} files"));
    }
    let destination = file_path(store, &skill.id, path)?;
    write_durably(&destination, bytes).map_err(|error| error.to_string())?;
    set_executable(&destination, executable).map_err(|error| error.to_string())?;
    let metadata = SkillFile {
        path: path.into(),
        media_type: media_type(path),
        sha256: sha256(bytes),
        executable,
        size: bytes.len() as u64,
        updated_at: crate::worker::now_millis(),
    };
    skill.files.retain(|file| file.path != path);
    skill.files.push(metadata.clone());
    skill
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(metadata)
}

pub fn read_file(store: &StateStore, skill: &Skill, path: &str) -> Result<Vec<u8>, String> {
    if !skill.files.iter().any(|file| file.path == path) {
        return Err("unknown skill file".into());
    }
    let path = file_path(store, &skill.id, path)?;
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SKILL_FILE_BYTES {
        return Err("skill file exceeds the 256 KiB bound".into());
    }
    Ok(bytes)
}

pub fn delete_file(store: &StateStore, skill: &mut Skill, path: &str) -> Result<bool, String> {
    let before = skill.files.len();
    skill.files.retain(|file| file.path != path);
    if skill.files.len() == before {
        return Ok(false);
    }
    let path = file_path(store, &skill.id, path)?;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.to_string()),
    }
}

/// Remove storage belonging to a deleted skill. Metadata deletion stays
/// authoritative even if cleanup of an already-missing file is impossible.
pub fn remove_skill_files(store: Option<&StateStore>, skill_id: &str) {
    if let Some(store) = store
        && let Ok(root) = skill_root(store, skill_id)
    {
        let _ = std::fs::remove_dir_all(root);
    }
}

struct Materialized {
    root: PathBuf,
}

impl Drop for Materialized {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn materialize(
    store: &StateStore,
    skill: &Skill,
    workspace: &Path,
) -> Result<Materialized, String> {
    let root = workspace.join(format!(
        ".marble-skill-{}",
        crate::next_request_id().replace('-', "")
    ));
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let materialized = Materialized { root };
    for file in &skill.files {
        let bytes = read_file(store, skill, &file.path)?;
        if sha256(&bytes) != file.sha256 {
            return Err(format!(
                "skill file {} failed integrity verification",
                file.path
            ));
        }
        let destination = materialized.root.join(&file.path);
        write_durably(&destination, &bytes).map_err(|error| error.to_string())?;
        set_executable(&destination, file.executable).map_err(|error| error.to_string())?;
    }
    Ok(materialized)
}

fn entrypoint(skill: &Skill) -> Result<&SkillFile, String> {
    let executables: Vec<_> = skill.files.iter().filter(|file| file.executable).collect();
    if executables.len() == 1 {
        return Ok(executables[0]);
    }
    for preferred in ["run.sh", "run.py", "main.sh", "main.py"] {
        if let Some(file) = executables.iter().find(|file| file.path == preferred) {
            return Ok(file);
        }
    }
    if executables.is_empty() {
        Err("this skill has no executable entrypoint".into())
    } else {
        Err(
            "this skill has several executable files; keep exactly one entrypoint executable"
                .into(),
        )
    }
}

fn core_binary() -> PathBuf {
    for variable in ["GLASS_CORE_BIN", "GLASS_CORE_BINARY"] {
        if let Some(configured) = std::env::var_os(variable)
            && !configured.is_empty()
        {
            return PathBuf::from(configured);
        }
    }
    if let Ok(current) = std::env::current_exe() {
        // Cargo links test binaries under build/<pkg>/<hash>/out rather than
        // deps, so walk the ancestors until the profile directory that holds
        // the sibling binary turns up; production installs keep both binaries
        // side by side and match on the first step.
        for candidate in current
            .ancestors()
            .map(|directory| directory.join("glass-core"))
        {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join("glass-core");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("glass-core")
}

/// Execute a skill's entrypoint inside a fresh strict Core sandbox. The input
/// is passed as argv[1] and `MARBLE_SKILL_INPUT`; neither is interpreted by a
/// shell. The temporary materialization is removed before this returns.
/// The CLIs one skill run may actually see: the operator's allowance is the
/// ceiling, the skill's own declaration the request. A skill that never
/// declared `gh` has no business in its credential directory — however the
/// run was authored — and an operator who never allowed `gh` overrules a
/// declaration all the same.
pub fn effective_skill_cli(allowance: &[String], declared: &[String]) -> Vec<String> {
    allowance
        .iter()
        .filter(|name| declared.iter().any(|item| item == *name))
        .cloned()
        .collect()
}

struct BoundedOutput {
    stdout: String,
    stderr: String,
    exit_code: Option<i64>,
    timed_out: bool,
}

fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

/// Whether Core's strict filesystem allowlist can keep Marble's protected
/// stores out of one skill run. Landlock and seatbelt rules are allowlists:
/// once a broad parent is pinned there is no nested deny, so a credential
/// store placed inside one of those parents cannot be isolated and the run
/// must fail closed instead of pretending the posture is safe.
fn credential_isolation_error(
    store: &StateStore,
    workspace: &Path,
    cli: &[String],
) -> Option<String> {
    let data_dir = store.data_dir()?;
    let data_dir = canonical_path(data_dir);
    let workspace = canonical_path(workspace);
    let mut protected = vec![
        data_dir.join("vault"),
        data_dir.join("connectors"),
        data_dir.join("diagnostics"),
        data_dir.join("product-state.json"),
    ];
    // Startup publishes the complete protected set, including token files
    // that may live outside the data directory. Keep those exact entries in
    // the preflight instead of rediscovering only the conventional paths.
    if let Ok(value) = std::env::var("GLASS_PROTECTED_PATHS") {
        protected.extend(
            value
                .split(':')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(PathBuf::from),
        );
    }
    let protected = protected
        .iter()
        .map(|path| canonical_path(path))
        .collect::<Vec<_>>();
    let mut broad = vec![
        PathBuf::from("/usr"),
        PathBuf::from("/bin"),
        PathBuf::from("/sbin"),
        PathBuf::from("/lib"),
        PathBuf::from("/lib64"),
        PathBuf::from("/etc"),
        PathBuf::from("/opt"),
        PathBuf::from("/run"),
        PathBuf::from("/dev"),
        PathBuf::from("/var/tmp"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        broad.push(home.join(".cache"));
        broad.push(home.join(".cargo"));
        broad.push(home.join(".rustup"));
        for name in cli {
            broad.push(home.join(".config").join(name));
            broad.push(home.join(format!(".{name}")));
        }
    }
    // Core pins the resolved parent of operator CLI launchers so their
    // executables work in the jail. If a protected store lives beneath one of
    // those parents, that pin would expose it too.
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            for tool in ["gh", "devin", "codex", "herdr"] {
                let executable = directory.join(tool);
                if executable.is_file()
                    && let Some(parent) = executable
                        .canonicalize()
                        .ok()
                        .and_then(|resolved| resolved.parent().map(Path::to_path_buf))
                {
                    broad.push(parent);
                }
            }
        }
    }
    let exposed = protected.iter().any(|path| {
        paths_overlap(path, &workspace)
            || broad
                .iter()
                .any(|root| path == root || path.starts_with(root))
    });
    exposed.then(|| {
        "skill credential storage overlaps a path the strict sandbox must allow; refusing to run".into()
    })
}

/// Execute a skill's entrypoint inside a fresh strict Core sandbox. Saved
/// skills are reusable agent-authored code, so they never inherit Marble's
/// ambient host authority — even when ordinary chat engines are unconfined.
/// Only the operator-allowed CLIs the skill declared keep their conventional
/// credential files and variables. Input is passed as argv[1] and
/// `MARBLE_SKILL_INPUT` uninterpreted by any shell, output is bounded, the
/// run times out at 30 seconds, and the materialized copy is removed before
/// returning.
pub fn run_skill(
    store: &StateStore,
    skill: &Skill,
    workspace: &Path,
    input: &str,
    cli: &[String],
) -> ToolOutcome {
    if input.chars().count() > MAX_SKILL_INPUT_CHARS {
        return ToolOutcome::error("skill input is at most 16,000 characters");
    }
    if skill.files.is_empty() {
        return ToolOutcome::error("this skill has no files to run");
    }
    if let Some(error) = credential_isolation_error(store, workspace, cli) {
        return ToolOutcome::error(error);
    }
    let entry = match entrypoint(skill) {
        Ok(entry) => entry.clone(),
        Err(error) => return ToolOutcome::error(error),
    };
    let materialized = match materialize(store, skill, workspace) {
        Ok(materialized) => materialized,
        Err(error) => return ToolOutcome::error(format!("could not materialize skill: {error}")),
    };
    let program = materialized.root.join(&entry.path);
    let scratch = materialized.root.join("tmp");
    if let Err(error) = std::fs::create_dir_all(&scratch) {
        return ToolOutcome::error(format!(
            "could not create the skill scratch directory: {error}"
        ));
    }
    let mut command = std::process::Command::new(core_binary());
    command.arg("sandbox-run");
    for name in cli {
        command.arg("--allow-cli").arg(name);
    }
    command
        .arg("--")
        .arg(&program)
        .current_dir(workspace)
        .env("MARBLE_SKILL_INPUT", input)
        // `sandbox-run` derives the temp allowances before it execs. Pointing
        // TMPDIR inside this run's materialization keeps the host's real
        // /tmp — and any host state stored beneath it — outside the strict
        // read/write allowlist while mktemp and friends keep working.
        .env("TMPDIR", &scratch)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if !input.is_empty() {
        command.arg(input);
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(error) => {
            return ToolOutcome::error(format!(
                "could not start the sandboxed skill runner: {error}"
            ));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = match serde_json::from_str(stdout.trim()) {
        Ok(parsed) => parsed,
        Err(_) => {
            return ToolOutcome::error(format!(
                "sandboxed skill runner did not return a result envelope: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(1000)
                    .collect::<String>()
            ));
        }
    };
    let result = BoundedOutput {
        stdout: parsed["stdout"].as_str().unwrap_or_default().to_string(),
        stderr: parsed["stderr"].as_str().unwrap_or_default().to_string(),
        exit_code: parsed["exitCode"].as_i64(),
        timed_out: parsed["timedOut"].as_bool() == Some(true),
    };
    let body = result.stdout.trim();
    let stderr = result.stderr.trim();
    let detail = if body.is_empty() { stderr } else { body };
    if result.timed_out {
        ToolOutcome::error(format!("skill timed out after 30 seconds\n{detail}"))
    } else if result.exit_code == Some(0) {
        ToolOutcome::ok(if detail.is_empty() {
            "skill completed without output".to_string()
        } else {
            detail.to_string()
        })
    } else {
        ToolOutcome::error(format!(
            "skill exited with {}\n{}",
            result
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "no status".into()),
            detail
        ))
    }
}

/// Built-in PR watch runbook. Input is `<pr-url-or-number> [seen-head-sha]`.
/// The script prints compact JSON only when the PR needs attention; when the
/// supplied head is current and nothing is actionable it prints the sentinel
/// the model can use with an `on_result` routine.
pub const WATCH_GITHUB_PR_SCRIPT: &str = r#"#!/bin/sh
set -eu
input="${1:-${MARBLE_SKILL_INPUT:-}}"
set -- $input
pr="${1:-}"
seen_head="${2:-}"
if [ -z "$pr" ]; then
  echo "usage: watch-github-pr <pr-url-or-number> [seen-head-sha]" >&2
  exit 2
fi
tmp=$(mktemp -d 2>/dev/null || mktemp -d -t marble-pr)
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
if ! gh pr view "$pr" --json number,title,url,state,isDraft,mergeStateStatus,reviewDecision,headRefOid,baseRefName,author,updatedAt,reviews,statusCheckRollup,commits >"$tmp/pr.json" 2>"$tmp/view.err"; then
  cat "$tmp/view.err" >&2
  exit 1
fi
if ! gh pr checks "$pr" --json name,state,bucket,link,description,workflow,startedAt,completedAt >"$tmp/checks.json" 2>"$tmp/checks.err"; then
  printf '[]' >"$tmp/checks.json"
fi
python3 - "$tmp/pr.json" "$tmp/checks.json" "$seen_head" <<'PY'
import json, sys
with open(sys.argv[1], encoding='utf-8') as f:
    pr = json.load(f)
try:
    with open(sys.argv[2], encoding='utf-8') as f:
        checks = json.load(f)
except Exception:
    checks = []
seen_head = sys.argv[3].strip()
head = pr.get('headRefOid') or ''
state = (pr.get('state') or '').upper()
merge_state = (pr.get('mergeStateStatus') or '').upper()
review_decision = (pr.get('reviewDecision') or '').upper()
failed = [c for c in checks if (c.get('bucket') or c.get('state') or '').lower() in {'fail','failure','error','cancelled','timed_out'}]
pending = [c for c in checks if (c.get('bucket') or c.get('state') or '').lower() in {'pending','in_progress','queued','waiting','requested'}]
changes = [r for r in pr.get('reviews') or [] if (r.get('state') or '').upper() == 'CHANGES_REQUESTED']
actionable = []
if seen_head and head and seen_head != head:
    actionable.append('new commits')
if failed:
    actionable.append('failing checks')
if changes:
    actionable.append('changes requested')
if merge_state in {'DIRTY','CONFLICTING'}:
    actionable.append('merge conflicts')
if state in {'MERGED','CLOSED'}:
    actionable.append(state.lower())
if seen_head and head == seen_head and not actionable:
    print('NO_ACTIONABLE_CHANGES')
    raise SystemExit(0)
# Without a remembered head this is the first observation. Report only a state
# a person would act on; a healthy open PR stays quiet.
if not seen_head and not actionable:
    print('NO_ACTIONABLE_CHANGES')
    raise SystemExit(0)
out = {
    'actionable': sorted(set(actionable)),
    'number': pr.get('number'),
    'title': pr.get('title'),
    'url': pr.get('url'),
    'state': state.lower(),
    'draft': bool(pr.get('isDraft')),
    'head': head,
    'mergeState': merge_state.lower() or 'unknown',
    'reviewDecision': review_decision.lower() or 'none',
    'failingChecks': [{'name': c.get('name'), 'url': c.get('link'), 'detail': c.get('description')} for c in failed[:8]],
    'pendingChecks': [c.get('name') for c in pending[:8]],
    'changeRequests': [{'author': (r.get('author') or {}).get('login'), 'submittedAt': r.get('submittedAt')} for r in changes[-4:]],
    'commitCount': len(pr.get('commits') or []),
    'updatedAt': pr.get('updatedAt'),
}
print(json.dumps(out, separators=(',', ':')))
PY
"#;

/// Install or refresh built-in skills without counting them as user memory.
/// Built-ins are immutable through the API and shared by every Marble, while
/// their files live in the same integrity-checked store as user skills.
pub fn ensure_builtin_skills(
    memory: &mut crate::memory::MemoryState,
    store: &StateStore,
) -> Result<bool, String> {
    let id = "skill-builtin-watch-github-pr";
    let bytes = WATCH_GITHUB_PR_SCRIPT.as_bytes();
    let digest = sha256(bytes);
    let existing_index = memory.skills.iter().position(|skill| skill.id == id);
    let mut changed = false;
    if existing_index.is_none() {
        memory.skills.push(Skill {
            id: id.into(),
            owner: "marble".into(),
            name: "watch-github-pr".into(),
            when_to_use: "Watch a GitHub PR or CI run and report meaningful changes.".into(),
            steps: vec![
                "Run this skill with the PR URL or number; include the last reported head SHA when one is known.".into(),
                "Treat NO_ACTIONABLE_CHANGES as no result, so an on-result routine stays silent.".into(),
                "Report only new commits, failing checks, requested changes, conflicts, merge, or closure; include the head SHA for the next watch.".into(),
            ],
            created_at: crate::worker::now_millis(),
            conversation_id: String::new(),
            thread_id: None,
            source_entry_id: None,
            shared_with: Vec::new(),
            learned_from: None,
            files: Vec::new(),
            cli: vec!["gh".into()],
            built_in: true,
        });
        changed = true;
    }
    let index = memory
        .skills
        .iter()
        .position(|skill| skill.id == id)
        .expect("built-in inserted");
    if !memory.skills[index].built_in {
        memory.skills[index].built_in = true;
        changed = true;
    }
    let current_matches = memory.skills[index]
        .files
        .iter()
        .any(|file| file.path == "run.sh" && file.sha256 == digest && file.executable)
        && read_file(store, &memory.skills[index], "run.sh")
            .is_ok_and(|stored| sha256(&stored) == digest);
    if !current_matches {
        let mut skill = memory.skills[index].clone();
        let metadata = put_file(store, &mut skill, "run.sh", bytes, true)?;
        skill.files.retain(|file| file.path != "run.sh");
        skill.files.push(metadata);
        memory.skills[index] = skill;
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_relative_and_bounded() {
        assert!(valid_path("run.sh"));
        assert!(valid_path("scripts/run.sh"));
        assert!(!valid_path("../run.sh"));
        assert!(!valid_path("/tmp/run.sh"));
        assert!(!valid_path("scripts/../run.sh"));
        assert!(!valid_path("scripts\\run.sh"));
    }

    #[test]
    fn obvious_credentials_are_refused() {
        assert!(contains_obvious_secret(b"token=github_pat_abc"));
        assert!(contains_obvious_secret(
            b"-----BEGIN OPENSSH PRIVATE KEY-----"
        ));
        assert!(!contains_obvious_secret(b"echo use a credential reference"));
    }

    fn test_store(root: &Path) -> StateStore {
        StateStore::in_data_dir(root)
    }

    fn test_skill(id: &str) -> Skill {
        Skill {
            id: id.into(),
            owner: "marble".into(),
            name: "fixture".into(),
            when_to_use: "tests".into(),
            steps: vec!["run".into()],
            created_at: 1,
            conversation_id: String::new(),
            thread_id: None,
            source_entry_id: None,
            shared_with: Vec::new(),
            learned_from: None,
            files: Vec::new(),
            cli: Vec::new(),
            built_in: false,
        }
    }

    #[test]
    fn stored_files_round_trip_with_integrity_and_modes() {
        let root = std::env::temp_dir().join(format!("skill-store-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-fixture");
        let metadata = put_file(&store, &mut skill, "run.sh", b"#!/bin/sh\n", true).unwrap();
        assert!(metadata.executable);
        assert_eq!(read_file(&store, &skill, "run.sh").unwrap(), b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join("skills/skill-fixture/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o700,
                "an executable skill file is executable on disk"
            );
        }
        assert!(delete_file(&store, &mut skill, "run.sh").unwrap());
        assert!(skill.files.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// The sandbox runner is the real glass-core binary: without it these
    /// tests prove nothing, and a silent pass is exactly how the sandbox
    /// regressed invisibly before. Skipping is explicit and logged.
    fn assert_core_binary() {
        if std::env::var_os("GLASS_MARBLE_ALLOW_SKIPS").is_some() {
            eprintln!(
                "skipping a glass-core-dependent test: no built glass-core binary \
                 (GLASS_MARBLE_ALLOW_SKIPS is set)"
            );
            return;
        }
        panic!(
            "these tests need the glass-core binary: run `cargo build -p glass-core` first, \
             or set GLASS_MARBLE_ALLOW_SKIPS=1 to skip explicitly"
        );
    }

    #[test]
    fn a_skill_runs_sandboxed_and_receives_its_input() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        let root = std::env::temp_dir().join(format!("skill-run-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-runner");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            b"#!/bin/sh\necho \"skill ran: $1/$MARBLE_SKILL_INPUT\"\n",
            true,
        )
        .unwrap();
        let outcome = run_skill(&store, &skill, &workspace, "hello", &[]);
        assert!(
            outcome.text.contains("skill ran: hello/hello"),
            "the script ran inside the sandbox with argv and env input: {:?}",
            outcome
        );
        assert!(!outcome.is_error, "the skill succeeded: {:?}", outcome);

        // The materialization directory is gone once the run returns.
        assert!(
            std::fs::read_dir(&workspace).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".marble-skill-")),
            "the materialized skill copy is temporary"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failing_skill_reports_its_exit() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        let root = std::env::temp_dir().join(format!("skill-fail-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-failing");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            b"#!/bin/sh\necho nope >&2\nexit 3\n",
            true,
        )
        .unwrap();
        let outcome = run_skill(&store, &skill, &workspace, "", &[]);
        assert!(
            outcome.is_error,
            "a nonzero exit is an error: {:?}",
            outcome
        );
        assert!(
            outcome.text.contains('3'),
            "the exit code is reported: {}",
            outcome.text
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_allowed_cli_keeps_exactly_its_own_credentials_inside_the_sandbox() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        // `testcli` collides with nothing real: its config dir and token are
        // the generic mechanism end to end — no special casing involved.
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap();
        let config = home.join(".config").join("testcli");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("creds"), "marker-secret").unwrap();
        // SAFETY: the variable is write-once before any spawn in this test and
        // no other test depends on its absence — the scrub removes it without
        // an allowance either way.
        unsafe { std::env::set_var("TESTCLI_TOKEN", "testcli-token-value") };
        let root = std::env::temp_dir().join(format!("skill-cli-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-cli-probe");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            b"#!/bin/sh\necho \"token=${TESTCLI_TOKEN:-missing}\"\ncat \"$HOME/.config/testcli/creds\" 2>/dev/null || echo unreadable\n",
            true,
        )
        .unwrap();

        let bare = run_skill(&store, &skill, &workspace, "", &[]);
        assert!(
            bare.text.contains("token=missing"),
            "without an allowance the scrub hides the credential: {bare:?}"
        );
        assert!(
            bare.text.contains("unreadable"),
            "without an allowance the jail hides the config directory: {bare:?}"
        );
        assert!(
            !bare.text.contains("marker-secret"),
            "no credential material leaks: {bare:?}"
        );

        let allowed = run_skill(&store, &skill, &workspace, "", &["testcli".to_string()]);
        assert!(
            allowed.text.contains("token=testcli-token-value"),
            "an explicit allowance keeps exactly this CLI's variables: {allowed:?}"
        );
        assert!(
            allowed.text.contains("marker-secret"),
            "an explicit allowance keeps exactly this CLI's config readable: {allowed:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&config);
    }

    #[test]
    fn effective_skill_cli_is_the_intersection_of_allowance_and_declaration() {
        let allowance = vec!["gh".to_string(), "devin".to_string()];
        // A skill declaring nothing sees nothing, however much the operator allows.
        assert!(super::effective_skill_cli(&allowance, &[]).is_empty());
        // A declared and allowed CLI passes; an undeclared one does not.
        let declared = vec!["gh".to_string(), "codex".to_string()];
        assert_eq!(
            super::effective_skill_cli(&allowance, &declared),
            vec!["gh".to_string()],
            "codex is declared but not operator-allowed, gh is both"
        );
        // Operator-allowed but undeclared stays out of reach.
        let declared = vec!["devin".to_string()];
        assert_eq!(
            super::effective_skill_cli(&allowance, &declared),
            vec!["devin".to_string()]
        );
    }

    #[test]
    fn builtin_watch_github_pr_installs_and_stays_consistent() {
        let root = std::env::temp_dir().join(format!("skill-builtin-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let store = test_store(&root);
        let mut memory = crate::memory::MemoryState::default();
        assert!(ensure_builtin_skills(&mut memory, &store).unwrap());
        // A second pass with unchanged script is a no-op.
        assert!(!ensure_builtin_skills(&mut memory, &store).unwrap());
        let skill = memory
            .skills
            .iter()
            .find(|skill| skill.id == "skill-builtin-watch-github-pr")
            .expect("the built-in runbook is installed");
        assert!(skill.built_in);
        let file = skill
            .files
            .iter()
            .find(|file| file.path == "run.sh")
            .expect("the runbook carries its script");
        assert!(file.executable);
        // The script only reports actionable states and stays quiet otherwise.
        assert!(WATCH_GITHUB_PR_SCRIPT.contains("NO_ACTIONABLE_CHANGES"));
        assert!(WATCH_GITHUB_PR_SCRIPT.contains("gh pr view"));
        assert!(WATCH_GITHUB_PR_SCRIPT.contains("gh pr checks"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skills_never_inherit_ambient_host_credentials() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        let root = std::env::temp_dir().join(format!("skill-posture-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-posture-probe");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            br#"#!/bin/sh
echo "probe=${MARBLE_PROBE_TOKEN:-missing}"
"#,
            true,
        )
        .unwrap();
        // SAFETY: write-once probe for this test; the name is credential-shaped
        // on purpose because strict skill runs must scrub exactly this class of
        // ambient host authority even when chat engines themselves are unconfined.
        unsafe { std::env::set_var("MARBLE_PROBE_TOKEN", "probe-token-value") };

        let outcome = run_skill(&store, &skill, &workspace, "", &[]);
        unsafe { std::env::remove_var("MARBLE_PROBE_TOKEN") };
        assert!(!outcome.is_error, "the skill run succeeds: {outcome:?}");
        assert!(
            outcome.text.contains("probe=missing"),
            "saved skills do not inherit ambient credential variables: {outcome:?}"
        );
        assert!(!outcome.text.contains("probe-token-value"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_skill_cannot_read_marble_credential_storage() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        let root = std::env::temp_dir().join(format!("skill-vault-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        let vault = root.join("vault");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(vault.join("vault.key"), "vault-canary-never-leak").unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-vault-probe");
        let key = vault.join("vault.key");
        let script = format!(
            "#!/bin/sh\nif cat {} 2>/dev/null; then echo STORE_READ; else echo STORE_DENIED; fi\n",
            key.display()
        );
        put_file(&store, &mut skill, "run.sh", script.as_bytes(), true).unwrap();

        let outcome = run_skill(&store, &skill, &workspace, "", &[]);

        assert!(
            !outcome.is_error,
            "the probe itself completes so the denial is observable: {outcome:?}"
        );
        assert!(
            outcome.text.contains("STORE_DENIED"),
            "the strict sandbox denies the Marble vault even beneath the host temp directory: {outcome:?}"
        );
        assert!(
            !outcome.text.contains("vault-canary-never-leak")
                && !outcome.text.contains("STORE_READ"),
            "no credential-store bytes reach the skill result: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_runs_fail_closed_when_credential_storage_overlaps_the_workspace() {
        let root = std::env::temp_dir().join(format!("skill-overlap-{}", crate::next_request_id()));
        let workspace = root.join("vault");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-overlap-probe");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            b"#!/bin/sh
echo no\n",
            true,
        )
        .unwrap();

        let outcome = run_skill(&store, &skill, &workspace, "", &[]);

        assert!(outcome.is_error);
        assert!(
            outcome.text.contains("credential storage overlaps"),
            "an unisolatable credential store refuses the run closed: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_skill_output_is_bounded() {
        if !core_binary().is_file() && core_binary().as_path() == std::path::Path::new("glass-core")
        {
            assert_core_binary();
            return;
        }
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: python3 is unavailable");
            return;
        }
        let root = std::env::temp_dir().join(format!("skill-output-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = test_store(&root);
        let mut skill = test_skill("skill-output-probe");
        put_file(
            &store,
            &mut skill,
            "run.sh",
            br#"#!/bin/sh
python3 -c 'import sys; sys.stdout.write("x" * 200000)'
"#,
            true,
        )
        .unwrap();

        let outcome = run_skill(&store, &skill, &workspace, "", &[]);

        assert!(!outcome.is_error, "the chatty child completes: {outcome:?}");
        assert!(
            outcome.text.contains("… output truncated"),
            "oversized output is marked truncated: {:.80}",
            outcome.text
        );
        assert!(
            outcome.text.chars().count() <= 25 * 1024,
            "the host keeps only a bounded display prefix, got {} chars",
            outcome.text.chars().count()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn watch_github_pr_runs_with_a_fake_gh_in_the_sandbox() {
        // A fake gh on PATH proves the built-in runbook's executable and
        // output path end to end inside the strict sandbox without touching a
        // real account. Real gh credentials remain available only when the
        // operator allows the declared gh CLI.
        let root = std::env::temp_dir().join(format!("skill-watch-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        let bin = root.join("bin");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("gh"),
            b"#!/bin/sh\nif [ \"$1\" = \"pr\" ] && [ \"$2\" = \"view\" ]; then\n  echo '{\"number\":7,\"title\":\"t\",\"url\":\"https://example/pr/7\",\"state\":\"MERGED\",\"isDraft\":false,\"mergeStateStatus\":\"CLEAN\",\"reviewDecision\":\"APPROVED\",\"headRefOid\":\"abc123\",\"baseRefName\":\"main\",\"author\":{\"login\":\"x\"},\"updatedAt\":\"2024-01-01T00:00:00Z\",\"reviews\":[],\"statusCheckRollup\":[],\"commits\":[]}'\n  exit 0\nfi\nif [ \"$1\" = \"pr\" ] && [ \"$2\" = \"checks\" ]; then\n  echo '[]'\n  exit 0\nfi\necho unexpected >&2\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(bin.join("gh")).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(bin.join("gh"), permissions).unwrap();
        }
        let store = test_store(&root);
        let mut memory = crate::memory::MemoryState::default();
        assert!(ensure_builtin_skills(&mut memory, &store).unwrap());
        let skill = memory
            .skills
            .iter()
            .find(|skill| skill.id == "skill-builtin-watch-github-pr")
            .expect("the built-in runbook is installed")
            .clone();

        // SAFETY: PATH is process-global; the prepended directory holds only
        // the fake gh, the window is this one run, and the original value is
        // restored before the test ends.
        let original_path = std::env::var_os("PATH");
        let mut paths = std::collections::VecDeque::from(vec![bin.clone()]);
        if let Some(original) = &original_path {
            paths.extend(std::env::split_paths(original));
        }
        let joined = std::env::join_paths(paths).unwrap();
        unsafe { std::env::set_var("PATH", &joined) };
        let outcome = run_skill(&store, &skill, &workspace, "7", &[]);
        unsafe {
            match &original_path {
                Some(original) => std::env::set_var("PATH", original),
                None => std::env::remove_var("PATH"),
            }
        }
        assert!(
            !outcome.is_error,
            "the runbook completes against the fake gh: {outcome:?}"
        );
        assert!(
            outcome.text.contains("\"number\":7") && outcome.text.contains("merged"),
            "the runbook reports what gh printed — it really ran: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
