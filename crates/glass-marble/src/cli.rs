//! Coding-CLI session orchestration through Herdr panes.
//!
//! Marble owns the session registry and HTTP contract; Herdr owns the terminal
//! multiplexer lifecycle. Prompts and terminal bytes are transported to the CLI
//! process but are never written to diagnostics or the durable host journal.

use crate::events::EventBus;
use crate::state::ProductState;
use crate::store::StateStore;
use crate::terminal::{HerdrTerminalSpawn, TerminalManager};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const CLI_SESSION_ACTIVE_LIMIT: usize = 16;
const CLI_SESSION_RETAINED_LIMIT: usize = 32;
const MAX_CLI_PROMPT_BYTES: usize = 64 * 1024;
const MAX_CLI_TEXT_BYTES: usize = 64 * 1024;
const MAX_CLI_READ_CHARS: usize = 64 * 1024;
const HERDR_COMMAND_TIMEOUT: Duration = Duration::from_secs(35);
const HERDR_QUICK_TIMEOUT: Duration = Duration::from_secs(8);
const HERDR_MONITOR_INTERVAL: Duration = Duration::from_millis(900);
const CLI_USAGE_SCAN_INTERVAL_MS: u64 = 5_000;
const CLI_USAGE_SCAN_CHUNK_BYTES: usize = 1024 * 1024;
const CLI_USAGE_FINAL_GRACE: Duration = Duration::from_millis(150);
const MAX_HERDR_CAPTURE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
enum ForegroundSignal {
    Terminate,
    Kill,
}

#[derive(Debug, Clone)]
pub struct CliError {
    code: &'static str,
    message: String,
}

impl CliError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub cost_micros: u64,
}

impl CliUsage {
    fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cached_input_tokens == 0
            && self.reasoning_tokens == 0
            && self.total_tokens == 0
            && self.cost_micros == 0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUsageScanState {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_ref: String,
    #[serde(default)]
    pub path: PathBuf,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub next_scan_at: u64,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub codex_response_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claude_output_tokens: BTreeMap<String, u64>,
    #[serde(skip)]
    pub scanning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliQuota {
    pub status: String,
    pub message: String,
}

impl Default for CliQuota {
    fn default() -> Self {
        Self {
            status: "unknown".into(),
            message: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliQuotaReport {
    pub cli: String,
    pub available: bool,
    pub status: String,
    pub message: String,
    pub free: bool,
}

impl CliQuotaReport {
    fn session_quota(&self) -> CliQuota {
        CliQuota {
            status: self.status.clone(),
            message: self.message.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_request_url: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliSession {
    pub id: String,
    pub marble_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub cli: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub workspace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
    pub status: String,
    pub waiting_reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub prompt_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<CliResult>,
    pub usage: CliUsage,
    pub quota: CliQuota,
    pub created_at: u64,
    pub updated_at: u64,
    pub finished_at: u64,
}

impl CliSession {
    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "starting" | "running" | "waitingForInput"
        )
    }

    fn final_status(&self) -> bool {
        matches!(self.status.as_str(), "finished" | "failed" | "stopped")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliReadOutput {
    pub cursor: u64,
    pub text: String,
    pub truncated: bool,
    pub waiting_for_input: bool,
}

#[derive(Debug, Clone)]
pub struct CliCreateRequest {
    pub marble_id: String,
    pub conversation_id: Option<String>,
    pub task_id: Option<String>,
    pub cli: String,
    pub model: Option<String>,
    pub profile: Option<String>,
    pub workspace: PathBuf,
    pub prompt: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliRuntime {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub herdr_workspace_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub herdr_tab_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub herdr_pane_id: String,
    #[serde(skip)]
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_session_id: Option<String>,
    #[serde(skip)]
    pub result_collected: bool,
    #[serde(skip)]
    pub closing: bool,
    #[serde(skip)]
    pub shell_observed_running: bool,
    #[serde(skip)]
    pub shell_started_at: u64,
    #[serde(skip)]
    pub terminal_recovery_not_before: u64,
    #[serde(skip)]
    pub read_version: u64,
    #[serde(skip)]
    pub read_snapshot: String,
    #[serde(skip)]
    pub read_window_truncated: bool,
    #[serde(skip)]
    pub read_needs_baseline: bool,
    #[serde(skip)]
    pub read_baseline_captured: bool,
    #[serde(skip)]
    pub read_baseline: String,
    /// Runtime-only exact input lines used to remove terminal echo before reads.
    #[serde(skip)]
    pub submitted_echo_lines: Vec<String>,
    /// Durable exact-session usage cursor. It stores ids, offsets and numeric
    /// dedupe state only, never transcript text.
    #[serde(default)]
    pub usage_scan: CliUsageScanState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliSessionRecord {
    pub session: CliSession,
    #[serde(default)]
    pub runtime: CliRuntime,
}

#[derive(Debug, Default)]
struct CliManagerInner {
    sessions: BTreeMap<String, CliSession>,
    runtime: BTreeMap<String, CliRuntime>,
    recovery_started: bool,
}

fn recovered_agent_target(
    cli: &str,
    profile: Option<&str>,
    session_id: &str,
    pane_id: &str,
) -> String {
    if !is_agent_cli(cli) {
        return String::new();
    }
    if profile.is_some_and(|profile| !profile.is_empty()) {
        return pane_id.to_string();
    }
    format!("marble-{}", short_id(session_id))
}

fn agent_status_mapping(status: &str) -> (&'static str, &'static str) {
    match status {
        "working" => ("running", "none"),
        "blocked" | "idle" | "done" => ("waitingForInput", "input"),
        _ => ("running", "none"),
    }
}

/// Durable CLI session registry backed by Herdr workspaces and panes.
#[derive(Debug, Clone)]
pub struct CliManager {
    inner: Arc<Mutex<CliManagerInner>>,
    terminals: TerminalManager,
    events: EventBus,
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
}

impl CliManager {
    pub fn new(
        events: EventBus,
        terminals: TerminalManager,
        state: Arc<Mutex<ProductState>>,
        store: Option<Arc<StateStore>>,
    ) -> Self {
        let mut initial = CliManagerInner::default();
        for record in state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cli_sessions
            .iter()
        {
            let mut runtime = record.runtime.clone();
            if runtime.herdr_pane_id.is_empty()
                && let Some(pane_id) = record.session.pane_id.as_deref()
            {
                runtime.herdr_pane_id = pane_id.to_string();
            }
            if runtime.agent_name.is_empty() {
                runtime.agent_name = recovered_agent_target(
                    &record.session.cli,
                    record.session.profile.as_deref(),
                    &record.session.id,
                    &runtime.herdr_pane_id,
                );
            }
            let mut session = record.session.clone();
            if session.active() {
                session.terminal_id = None;
                runtime.read_needs_baseline = true;
            }
            initial.sessions.insert(record.session.id.clone(), session);
            initial.runtime.insert(record.session.id.clone(), runtime);
        }
        Self {
            inner: Arc::new(Mutex::new(initial)),
            terminals,
            events,
            state,
            store,
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, CliManagerInner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn list(&self, active_only: bool, marble_id: Option<&str>) -> Vec<CliSession> {
        let mut sessions: Vec<_> = self
            .lock_inner()
            .sessions
            .values()
            .filter(|session| {
                (!active_only || session.active())
                    && marble_id.is_none_or(|id| session.marble_id == id)
            })
            .cloned()
            .collect();
        sessions.sort_by(|left, right| {
            right
                .active()
                .cmp(&left.active())
                .then_with(|| right.updated_at.cmp(&left.updated_at))
                .then_with(|| right.id.cmp(&left.id))
        });
        sessions
    }

    pub fn get(&self, id: &str) -> Option<CliSession> {
        self.lock_inner().sessions.get(id).cloned()
    }

    pub fn read(
        &self,
        id: &str,
        cursor: Option<u64>,
        limit: usize,
    ) -> Result<(CliSession, CliReadOutput), CliError> {
        let (session, runtime) = self.session_runtime(id)?;
        if runtime.herdr_pane_id.is_empty() {
            return Err(CliError::new(
                "cli_not_ready",
                "CLI pane has not finished starting",
            ));
        }
        let limit = limit.clamp(1, 500);
        if session.final_status()
            && let Some(output) = self.cached_read_output(id, cursor, limit, &session)
        {
            return Ok((session, output));
        }
        let args = if is_agent_cli(&session.cli) {
            if runtime.agent_name.is_empty() {
                return Err(CliError::new(
                    "cli_not_ready",
                    "CLI agent has not finished starting",
                ));
            }
            vec![
                "agent".to_string(),
                "read".to_string(),
                runtime.agent_name.clone(),
                "--source".to_string(),
                "recent-unwrapped".to_string(),
                "--lines".to_string(),
                "501".to_string(),
            ]
        } else {
            vec![
                "pane".to_string(),
                "read".to_string(),
                runtime.herdr_pane_id.clone(),
                "--source".to_string(),
                "recent-unwrapped".to_string(),
                "--lines".to_string(),
                "501".to_string(),
            ]
        };
        let raw = match herdr_text(&args, HERDR_QUICK_TIMEOUT) {
            Ok(raw) => raw,
            Err(error) => {
                if let Some(output) = self.cached_read_output(id, cursor, limit, &session) {
                    return Ok((session, output));
                }
                return Err(error);
            }
        };
        let redacted = self.sanitized_semantic_output(id, &raw);
        self.remember_read_output(id, &redacted);
        let output = self
            .cached_read_output(id, cursor, limit, &session)
            .ok_or_else(|| CliError::new("cli_not_ready", "CLI output is not available"))?;
        Ok((session, output))
    }

    fn remember_submitted_input(&self, id: &str, text: &str) {
        let lines = input_echo_lines(text);
        if lines.is_empty() {
            return;
        }
        self.update_runtime_ephemeral(id, |runtime| {
            runtime.submitted_echo_lines.extend(lines.clone());
            runtime.result_collected = false;
        });
    }

    fn sanitized_semantic_output(&self, id: &str, raw: &str) -> String {
        let (echo_lines, needs_baseline, baseline_captured, baseline) = self
            .lock_inner()
            .runtime
            .get(id)
            .map(|runtime| {
                (
                    runtime.submitted_echo_lines.clone(),
                    runtime.read_needs_baseline,
                    runtime.read_baseline_captured,
                    runtime.read_baseline.clone(),
                )
            })
            .unwrap_or_default();
        let mut semantic = raw.to_string();
        if needs_baseline {
            if !baseline_captured {
                let (captured, _) = bounded_lines(raw, 500);
                self.update_runtime_ephemeral(id, |runtime| {
                    runtime.read_baseline = captured;
                    runtime.read_baseline_captured = true;
                });
                semantic.clear();
            } else if baseline.is_empty() {
                semantic = raw.to_string();
            } else {
                semantic = strip_baseline_overlap(raw, &baseline);
            }
        }
        glass_redaction::redact_text(&strip_submitted_echo_lines(&semantic, &echo_lines))
    }

    fn remember_read_output(&self, id: &str, redacted: &str) {
        let (snapshot, truncated) = bounded_lines(redacted, 500);
        self.update_runtime_ephemeral(id, |runtime| {
            let changed =
                runtime.read_snapshot != snapshot || runtime.read_window_truncated != truncated;
            if runtime.read_version == 0 || changed {
                runtime.read_version = runtime.read_version.saturating_add(1);
                runtime.read_snapshot = snapshot;
                runtime.read_window_truncated = truncated;
            }
        });
    }

    fn cached_read_output(
        &self,
        id: &str,
        cursor: Option<u64>,
        limit: usize,
        session: &CliSession,
    ) -> Option<CliReadOutput> {
        let runtime = self.lock_inner().runtime.get(id).cloned()?;
        if runtime.read_version == 0 && runtime.read_snapshot.is_empty() {
            return None;
        }
        let (window, window_truncated) = bounded_lines(&runtime.read_snapshot, limit);
        let include_window = match cursor {
            None | Some(0) => true,
            Some(previous) => previous < runtime.read_version,
        };
        let truncated = include_window && (window_truncated || runtime.read_window_truncated);
        Some(CliReadOutput {
            cursor: runtime.read_version,
            text: if include_window {
                window
            } else {
                String::new()
            },
            truncated,
            waiting_for_input: session.status == "waitingForInput",
        })
    }

    fn ensure_profile_not_busy(
        &self,
        cli: &str,
        profile: &str,
        exclude_session: Option<&str>,
    ) -> Result<(), CliError> {
        let inner = self.lock_inner();
        if cli_profile_conflict(&inner, cli, profile, exclude_session) {
            return Err(CliError::new(
                "cli_profile_busy",
                "another active Marble CLI session already uses this profile",
            ));
        }
        Ok(())
    }

    pub fn create(&self, request: CliCreateRequest) -> Result<CliSession, CliError> {
        let prepared = validate_create(request)?;
        if let Some(profile) = prepared
            .profile
            .as_deref()
            .filter(|profile| !profile.is_empty())
        {
            self.ensure_profile_not_busy(&prepared.cli, profile, None)?;
            ensure_sw_profile_credentials(&prepared.cli, profile)?;
        }
        let quota_report = probe_cli_quota(
            &prepared.cli,
            prepared.model.as_deref(),
            prepared.profile.as_deref(),
        );
        if !quota_report.available {
            return Err(CliError::new(
                "cli_unavailable",
                quota_report.message.clone(),
            ));
        }
        if quota_report.status == "exceeded" {
            return Err(CliError::new(
                "cli_quota_exceeded",
                quota_report.message.clone(),
            ));
        }
        let now = crate::worker::now_millis();
        let id = format!("cli-{}", crate::next_request_id());
        let agent_name = format!("marble-{}", short_id(&id));
        let session = CliSession {
            id: id.clone(),
            marble_id: prepared.marble_id.clone(),
            conversation_id: prepared.conversation_id.clone(),
            task_id: prepared.task_id.clone(),
            cli: prepared.cli.clone(),
            model: prepared.model.clone().unwrap_or_default(),
            profile: prepared.profile.clone(),
            workspace: prepared.workspace.display().to_string(),
            pane_id: None,
            terminal_id: None,
            status: "starting".into(),
            waiting_reason: "none".into(),
            error: String::new(),
            prompt_preview: prompt_preview(&prepared.prompt),
            result: None,
            usage: CliUsage::default(),
            quota: quota_report.session_quota(),
            created_at: now,
            updated_at: now,
            finished_at: 0,
        };
        {
            let mut inner = self.lock_inner();
            prune_cli_sessions(&mut inner);
            if let Some(profile) = session.profile.as_deref()
                && cli_profile_conflict(&inner, &session.cli, profile, None)
            {
                return Err(CliError::new(
                    "cli_profile_busy",
                    "another active Marble CLI session already uses this profile",
                ));
            }
            let active = inner
                .sessions
                .values()
                .filter(|session| session.active())
                .count();
            if active >= CLI_SESSION_ACTIVE_LIMIT {
                return Err(CliError::new(
                    "cli_capacity_reached",
                    "the host already runs the maximum number of CLI sessions",
                ));
            }
            inner.sessions.insert(id.clone(), session.clone());
            inner.runtime.insert(
                id.clone(),
                CliRuntime {
                    agent_name: agent_name.clone(),
                    ..CliRuntime::default()
                },
            );
        }
        self.sync_durable();
        self.publish_session(&session);
        let worker = self.clone();
        let worker_id = id.clone();
        if std::thread::Builder::new()
            .name(format!("marble-cli-start-{}", short_id(&id)))
            .spawn(move || worker.start_session(worker_id, prepared, None))
            .is_err()
        {
            let _ = self.finish_session(&id, "failed", "could not start the CLI worker thread");
        }
        Ok(session)
    }

    pub fn send(&self, id: &str, text: &str) -> Result<CliSession, CliError> {
        if text.is_empty() || text.len() > MAX_CLI_TEXT_BYTES {
            return Err(CliError::new(
                "invalid_cli_input",
                "text must be non-empty and at most 65536 bytes",
            ));
        }
        let (session, runtime) = self.session_runtime(id)?;
        if !session.active() {
            return Err(CliError::new(
                "cli_not_running",
                "CLI session is not active",
            ));
        }
        if is_agent_cli(&session.cli) {
            if runtime.agent_name.is_empty() {
                return Err(CliError::new(
                    "cli_not_ready",
                    "CLI agent has not finished starting",
                ));
            }
            self.remember_submitted_input(id, text);
            self.submit_agent_prompt(id, &runtime.agent_name, text)
                .map_err(|error| {
                    if error.code == "agent_not_found" {
                        CliError::new("cli_not_running", "CLI agent is no longer running")
                    } else {
                        error
                    }
                })?;
            self.update_session(id, |session| {
                session.status = "running".into();
                session.waiting_reason = "none".into();
            });
        } else {
            if runtime.herdr_pane_id.is_empty() {
                return Err(CliError::new(
                    "cli_not_ready",
                    "CLI pane has not finished starting",
                ));
            }
            self.remember_submitted_input(id, text);
            self.herdr_json(
                &[
                    "pane".into(),
                    "run".into(),
                    runtime.herdr_pane_id.clone(),
                    text.to_string(),
                ],
                HERDR_QUICK_TIMEOUT,
            )?;
        }
        self.get(id)
            .ok_or_else(|| CliError::new("cli_not_found", "CLI session was not found"))
    }

    pub fn stop(&self, id: &str, reason: Option<&str>) -> Result<CliSession, CliError> {
        let (session, runtime) = self.session_runtime(id)?;
        if session.final_status() {
            return Ok(session);
        }
        self.mark_closing(id);
        self.stop_cli_processes(&session, &runtime);
        if !runtime.herdr_workspace_id.is_empty() {
            let _ = self.herdr_json(
                &[
                    "workspace".into(),
                    "close".into(),
                    runtime.herdr_workspace_id.clone(),
                ],
                HERDR_QUICK_TIMEOUT,
            );
        }
        if let Some(terminal_id) = &session.terminal_id {
            let _ = self.terminals.stop(terminal_id);
        }
        let detail = reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .unwrap_or("stopped by owner");
        self.finish_session(id, "stopped", detail)
    }

    pub fn resume(&self, id: &str) -> Result<CliSession, CliError> {
        let (session, runtime) = self.session_runtime(id)?;
        if session.active() {
            return Ok(session);
        }
        if !is_agent_cli(&session.cli) {
            return Err(CliError::new(
                "cli_resume_unsupported",
                "only devin, codex, and claude sessions can be resumed",
            ));
        }
        let Some(session_ref) = runtime.resume_session_id.clone() else {
            return Err(CliError::new(
                "cli_resume_unavailable",
                "this CLI did not expose a resumable session id",
            ));
        };
        let request = CliCreateRequest {
            marble_id: session.marble_id.clone(),
            conversation_id: session.conversation_id.clone(),
            task_id: session.task_id.clone(),
            cli: session.cli.clone(),
            model: (!session.model.is_empty()).then_some(session.model.clone()),
            profile: session.profile.clone(),
            workspace: PathBuf::from(&session.workspace),
            prompt: session.prompt_preview.clone(),
        };
        let workspace = request.workspace.canonicalize().map_err(|error| {
            CliError::new(
                "invalid_workspace",
                format!("workspace is unavailable: {error}"),
            )
        })?;
        if !workspace.is_dir() {
            return Err(CliError::new(
                "invalid_workspace",
                "CLI workspace is not a directory",
            ));
        }
        let updated = {
            let mut inner = self.lock_inner();
            if let Some(profile) = session.profile.as_deref()
                && cli_profile_conflict(&inner, &session.cli, profile, Some(id))
            {
                return Err(CliError::new(
                    "cli_profile_busy",
                    "another active Marble CLI session already uses this profile",
                ));
            }
            let Some(record) = inner.sessions.get_mut(id) else {
                return Err(CliError::new("cli_not_found", "CLI session was not found"));
            };
            record.status = "starting".into();
            record.waiting_reason = "none".into();
            record.error.clear();
            record.finished_at = 0;
            record.pane_id = None;
            record.terminal_id = None;
            record.updated_at = crate::worker::now_millis();
            record.clone()
        };
        self.sync_durable();
        self.publish_session(&updated);
        self.mark_runtime_reset(id);
        let worker = self.clone();
        let worker_id = id.to_string();
        let resume_args = resume_args(&session.cli, &session_ref);
        std::thread::Builder::new()
            .name(format!("marble-cli-resume-{}", short_id(id)))
            .spawn(move || worker.start_session(worker_id, request, Some(resume_args)))
            .map_err(|error| {
                CliError::new(
                    "cli_start_failed",
                    format!("could not start the CLI worker thread: {error}"),
                )
            })?;
        self.get(id)
            .ok_or_else(|| CliError::new("cli_not_found", "CLI session was not found"))
    }

    fn session_runtime(&self, id: &str) -> Result<(CliSession, CliRuntime), CliError> {
        let inner = self.lock_inner();
        let session = inner
            .sessions
            .get(id)
            .cloned()
            .ok_or_else(|| CliError::new("cli_not_found", "CLI session was not found"))?;
        let runtime = inner.runtime.get(id).cloned().unwrap_or_default();
        Ok((session, runtime))
    }

    fn start_session(
        &self,
        id: String,
        request: CliCreateRequest,
        resume_arguments: Option<Vec<String>>,
    ) {
        if let Err(error) = self.start_session_inner(&id, &request, resume_arguments) {
            if self.session_is_final(&id) {
                self.cleanup_failed_start(&id);
                return;
            }
            let message = error.message().to_string();
            self.cleanup_failed_start(&id);
            let _ = self.finish_session(&id, "failed", &message);
        }
    }

    fn session_is_final(&self, id: &str) -> bool {
        self.lock_inner()
            .sessions
            .get(id)
            .is_some_and(CliSession::final_status)
    }

    fn herdr_control_target(pane_id: &str) -> String {
        pane_id.to_string()
    }

    fn ensure_session_terminal(&self, id: &str, session: &CliSession, runtime: &CliRuntime) {
        if runtime.closing || runtime.herdr_pane_id.is_empty() {
            return;
        }
        let terminal_running = session
            .terminal_id
            .as_deref()
            .and_then(|terminal_id| self.terminals.get(terminal_id))
            .is_some_and(|terminal| terminal.running);
        if terminal_running {
            return;
        }
        let now = crate::worker::now_millis();
        if now < runtime.terminal_recovery_not_before {
            return;
        }
        let initial_scrollback = self.terminal_recovery_scrollback(id, session);
        let target = Self::herdr_control_target(&runtime.herdr_pane_id);
        let spawn = HerdrTerminalSpawn::new(
            target,
            PathBuf::from(&session.workspace),
            Some(session.marble_id.clone()),
            "cli",
        )
        .titled(format!("{} CLI", cli_label(&session.cli)))
        .cli_session(id)
        .size(120, 32)
        .seed_scrollback(initial_scrollback);
        let Ok(terminal) = self.terminals.spawn_herdr_control(spawn) else {
            self.update_runtime_ephemeral(id, |runtime| {
                runtime.terminal_recovery_not_before = now + 5_000;
            });
            return;
        };
        self.update_runtime_ephemeral(id, |runtime| {
            runtime.terminal_recovery_not_before = now + 2_000;
        });
        self.update_session(id, |session| {
            session.terminal_id = Some(terminal.id.clone());
        });
    }

    fn stop_requested_error(&self, id: &str) -> Result<(), CliError> {
        if self.session_is_final(id) {
            return Err(CliError::new(
                "cli_stop_requested",
                "CLI session was stopped",
            ));
        }
        Ok(())
    }

    fn start_session_inner(
        &self,
        id: &str,
        request: &CliCreateRequest,
        resume_arguments: Option<Vec<String>>,
    ) -> Result<(), CliError> {
        let create = self.workspace_create(request)?;
        let result = create.get("result").cloned().unwrap_or(create);
        let workspace_id = string_path(&result, &["workspace", "workspace_id"])
            .or_else(|| string_path(&result, &["workspace", "id"]))
            .or_else(|| string_path(&result, &["workspace_id"]))
            .ok_or_else(|| {
                CliError::new(
                    "herdr_invalid_response",
                    "Herdr did not return a workspace id",
                )
            })?;
        let pane_id = string_path(&result, &["root_pane", "pane_id"])
            .or_else(|| string_path(&result, &["rootPane", "pane_id"]))
            .ok_or_else(|| {
                CliError::new("herdr_invalid_response", "Herdr did not return a pane id")
            })?;
        let tab_id = string_path(&result, &["tab", "tab_id"])
            .or_else(|| string_path(&result, &["tab", "id"]))
            .or_else(|| string_path(&result, &["tab_id"]))
            .ok_or_else(|| {
                CliError::new("herdr_invalid_response", "Herdr did not return a tab id")
            })?;
        self.update_runtime(id, |runtime| {
            runtime.herdr_workspace_id = workspace_id.clone();
            runtime.herdr_tab_id = tab_id.clone();
            runtime.herdr_pane_id = pane_id.clone();
        });
        self.update_session(id, |session| {
            session.pane_id = Some(pane_id.clone());
        });
        self.stop_requested_error(id)?;

        let control_target = Self::herdr_control_target(&pane_id);
        let terminal = self
            .terminals
            .spawn_herdr_control(
                HerdrTerminalSpawn::new(
                    control_target,
                    request.workspace.clone(),
                    Some(request.marble_id.clone()),
                    "cli",
                )
                .titled(format!("{} CLI", cli_label(&request.cli)))
                .cli_session(id)
                .size(120, 32),
            )
            .map_err(|error| CliError::new("cli_terminal_start_failed", error.message()))?;
        self.update_session(id, |session| {
            session.terminal_id = Some(terminal.id.clone());
        });
        self.stop_requested_error(id)?;

        let resume_mode = resume_arguments.is_some();
        if is_agent_cli(&request.cli) {
            let runtime = self
                .lock_inner()
                .runtime
                .get(id)
                .cloned()
                .unwrap_or_default();
            let mut argv = vec![
                "agent".to_string(),
                "start".to_string(),
                runtime.agent_name.clone(),
                "--kind".to_string(),
                request.cli.clone(),
                "--pane".to_string(),
                pane_id.clone(),
                "--timeout".to_string(),
                "30000".to_string(),
            ];
            let agent_args =
                resume_arguments.unwrap_or_else(|| agent_start_args(request.model.as_deref()));
            let mut agent_target = runtime.agent_name.clone();
            let started = if let Some(profile) = request
                .profile
                .as_deref()
                .filter(|profile| !profile.is_empty())
            {
                let command = profile_launch_command(&request.cli, profile, &agent_args)?;
                self.wait_for_shell_vehicle(id, &pane_id)?;
                self.remember_submitted_input(id, &command);
                self.herdr_json(
                    &["pane".into(), "run".into(), pane_id.clone(), command],
                    HERDR_QUICK_TIMEOUT,
                )?;
                agent_target = pane_id.clone();
                self.update_runtime_ephemeral(id, |runtime| {
                    runtime.agent_name = pane_id.clone();
                });
                self.wait_for_unmanaged_agent(id, &agent_target, &request.cli)?
            } else {
                if !agent_args.is_empty() {
                    argv.push("--".to_string());
                    argv.extend(agent_args);
                }
                let started = self.herdr_json(&argv, HERDR_COMMAND_TIMEOUT)?;
                if !managed_agent_ready(&started) {
                    return Err(CliError::new(
                        "cli_start_failed",
                        "Herdr agent start returned before the managed CLI was interactive",
                    ));
                }
                started
            };
            self.stop_requested_error(id)?;
            if let Some(session_ref) = find_agent_session_id(&started) {
                self.update_runtime(id, |runtime| {
                    runtime.resume_session_id = Some(session_ref);
                });
                self.refresh_cli_usage(id, true);
            }
            if !resume_mode {
                self.remember_submitted_input(id, &request.prompt);
                self.submit_agent_prompt(id, &agent_target, &request.prompt)?;
                self.stop_requested_error(id)?;
            }
            self.update_session(id, |session| {
                session.status = if resume_mode {
                    "waitingForInput"
                } else {
                    "running"
                }
                .into();
                session.waiting_reason = if resume_mode { "input" } else { "none" }.into();
            });
        } else {
            let command = match request.cli.as_str() {
                "gh" => format!("gh {}", request.prompt),
                "git" => format!("git {}", request.prompt),
                _ => request.prompt.clone(),
            };
            self.wait_for_shell_vehicle(id, &pane_id)?;
            self.remember_submitted_input(id, &command);
            self.herdr_json(
                &["pane".into(), "run".into(), pane_id.clone(), command],
                HERDR_QUICK_TIMEOUT,
            )?;
            self.update_runtime_ephemeral(id, |runtime| {
                runtime.shell_started_at = crate::worker::now_millis();
                runtime.shell_observed_running = false;
            });
            self.update_session(id, |session| {
                session.status = "running".into();
                session.waiting_reason = "none".into();
            });
        }
        self.stop_requested_error(id)?;
        self.start_monitor(id)
    }

    pub fn recover_active_sessions(&self) {
        let pending: Vec<String> = {
            let mut inner = self.lock_inner();
            if inner.recovery_started {
                return;
            }
            inner.recovery_started = true;
            inner
                .sessions
                .values()
                .filter(|session| session.active())
                .map(|session| session.id.clone())
                .collect()
        };
        for id in pending {
            let worker = self.clone();
            let worker_id = id.clone();
            if std::thread::Builder::new()
                .name(format!("marble-cli-recover-{}", short_id(&id)))
                .spawn(move || worker.recover_session(worker_id))
                .is_err()
            {
                let _ = self.finish_session(&id, "failed", "could not recover the CLI session");
            }
        }
    }

    fn agent_get_value(&self, target: &str) -> Result<Value, CliError> {
        self.herdr_json(
            &["agent".into(), "get".into(), target.to_string()],
            HERDR_QUICK_TIMEOUT,
        )
    }

    fn agent_read_text(&self, target: &str, lines: usize) -> Result<String, CliError> {
        herdr_text(
            &[
                "agent".into(),
                "read".into(),
                target.to_string(),
                "--source".into(),
                "recent-unwrapped".into(),
                "--lines".into(),
                lines.to_string(),
            ],
            HERDR_QUICK_TIMEOUT,
        )
    }

    fn pane_read_text(&self, pane_id: &str, lines: usize) -> Result<String, CliError> {
        herdr_text(
            &[
                "pane".into(),
                "read".into(),
                pane_id.to_string(),
                "--source".into(),
                "recent-unwrapped".into(),
                "--lines".into(),
                lines.to_string(),
            ],
            HERDR_QUICK_TIMEOUT,
        )
    }

    fn shell_vehicle_ready(&self, pane_id: &str) -> bool {
        let shell_idle = self
            .herdr_json(
                &["pane".into(), "process-info".into(), pane_id.to_string()],
                HERDR_QUICK_TIMEOUT,
            )
            .ok()
            .and_then(|value| pane_shell_is_idle(&value));
        if shell_idle != Some(true) {
            return false;
        }
        self.pane_read_text(pane_id, 24)
            .ok()
            .is_some_and(|text| text.chars().any(|character| !character.is_whitespace()))
    }

    fn wait_for_shell_vehicle(&self, id: &str, pane_id: &str) -> Result<(), CliError> {
        let deadline = Instant::now() + HERDR_COMMAND_TIMEOUT;
        loop {
            self.stop_requested_error(id)?;
            if self.shell_vehicle_ready(pane_id) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(CliError::new(
                    "cli_not_ready",
                    "Herdr shell pane did not show a live shell prompt before the startup timeout",
                ));
            }
            std::thread::sleep(Duration::from_millis(180));
        }
    }

    fn submit_agent_prompt(&self, id: &str, target: &str, text: &str) -> Result<(), CliError> {
        let before = self
            .agent_get_value(target)
            .ok()
            .map(|value| agent_observation(&value));
        let before_read = self.agent_read_text(target, 160).unwrap_or_default();
        let result = self.herdr_json(
            &[
                "agent".into(),
                "prompt".into(),
                target.to_string(),
                text.to_string(),
            ],
            HERDR_QUICK_TIMEOUT,
        );
        match result {
            Ok(_) => Ok(()),
            Err(error)
                if matches!(
                    error.code(),
                    "herdr_timeout" | "timeout" | "agent_prompt_stalled"
                ) =>
            {
                self.stop_requested_error(id)?;
                let reconciled =
                    self.agent_prompt_confirmed(target, text, before.as_ref(), &before_read);
                let confirmed = error.code() == "agent_prompt_stalled" || reconciled;
                if confirmed {
                    return Ok(());
                }
                Err(CliError::new(
                    "cli_input_uncertain",
                    format!(
                        "{}; Herdr reconciliation did not confirm that the input was accepted. Read the session or check status before deciding what to send next; do not retry the same input blindly",
                        error.message()
                    ),
                ))
            }
            Err(error) => Err(error),
        }
    }

    fn agent_prompt_confirmed(
        &self,
        target: &str,
        text: &str,
        before: Option<&AgentObservation>,
        before_read: &str,
    ) -> bool {
        let after = self
            .agent_get_value(target)
            .ok()
            .map(|value| agent_observation(&value));
        if let Some(after) = after.as_ref()
            && let Some(before) = before
        {
            if after
                .completion_seq
                .zip(before.completion_seq)
                .is_some_and(|(after, before)| after > before)
                || after
                    .state_change_seq
                    .zip(before.state_change_seq)
                    .is_some_and(|(after, before)| after > before)
            {
                return true;
            }
            if !matches!(before.status.as_str(), "working" | "blocked")
                && matches!(after.status.as_str(), "working" | "blocked")
            {
                return true;
            }
        }
        let echo = input_echo_lines(text);
        if echo.is_empty() {
            return false;
        }
        let before_count = echo_sequence_count(before_read, &echo);
        let Ok(after_read) = self.agent_read_text(target, 160) else {
            return false;
        };
        echo_sequence_count(&after_read, &echo) > before_count
    }

    fn wait_for_unmanaged_agent(
        &self,
        id: &str,
        target: &str,
        expected_kind: &str,
    ) -> Result<Value, CliError> {
        let deadline = Instant::now() + HERDR_COMMAND_TIMEOUT;
        let args = ["agent".to_string(), "get".to_string(), target.to_string()];
        loop {
            self.stop_requested_error(id)?;
            match self.herdr_json(&args, HERDR_QUICK_TIMEOUT) {
                Ok(value) => {
                    if unmanaged_agent_ready(&value, expected_kind) {
                        return Ok(value);
                    }
                    if let Some(actual) = find_agent_kind(&value)
                        && actual != expected_kind
                    {
                        return Err(CliError::new(
                            "cli_start_failed",
                            format!("Herdr detected {actual} instead of {expected_kind}"),
                        ));
                    }
                }
                Err(error)
                    if matches!(
                        error.code(),
                        "agent_not_found" | "herdr_command_failed" | "herdr_timeout"
                    ) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(CliError::new(
                    "herdr_timeout",
                    "Herdr did not detect the isolated CLI agent in the pane before the startup timeout",
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn start_monitor(&self, id: &str) -> Result<(), CliError> {
        let monitor = self.clone();
        let monitor_id = id.to_string();
        std::thread::Builder::new()
            .name(format!("marble-cli-monitor-{}", short_id(id)))
            .spawn(move || monitor.monitor_session(monitor_id))
            .map_err(|error| {
                CliError::new(
                    "cli_start_failed",
                    format!("could not start the CLI monitor thread: {error}"),
                )
            })?;
        Ok(())
    }

    fn recover_session(&self, id: String) {
        let (session, runtime) = match self.session_runtime(&id) {
            Ok(pair) => pair,
            Err(_) => return,
        };
        if !session.active() {
            return;
        }
        if runtime.herdr_pane_id.is_empty() || runtime.herdr_workspace_id.is_empty() {
            let _ = self.finish_session(
                &id,
                "failed",
                "the host restarted before the CLI finished starting",
            );
            return;
        }
        if is_agent_cli(&session.cli) {
            if runtime.agent_name.is_empty() {
                let _ = self.finish_session(
                    &id,
                    "failed",
                    "the host restarted before the CLI agent was ready",
                );
                return;
            }
            let args = [
                "agent".to_string(),
                "get".to_string(),
                runtime.agent_name.clone(),
            ];
            let value = match self.herdr_json(&args, HERDR_QUICK_TIMEOUT) {
                Ok(value) => Some(value),
                Err(error) if error.code == "server_not_running" => {
                    if start_herdr_server().is_ok() {
                        self.herdr_json(&args, HERDR_QUICK_TIMEOUT).ok()
                    } else {
                        None
                    }
                }
                Err(error) if error.code == "agent_not_found" => {
                    let _ = self.finish_session(&id, "finished", "");
                    return;
                }
                Err(error) => {
                    let _ = self.finish_session(&id, "failed", error.message());
                    return;
                }
            };
            let Some(value) = value else {
                let _ = self.finish_session(&id, "failed", "Herdr is unavailable");
                return;
            };
            if let Some(session_ref) = find_agent_session_id(&value) {
                self.update_runtime(&id, |runtime| {
                    runtime.resume_session_id = Some(session_ref);
                });
            }
            if self.pane_has_shell_foreground(&runtime.herdr_pane_id) {
                self.finish_process_exit(&id, "finished", "CLI session finished");
                return;
            }
            let mut status = find_agent_status(&value).unwrap_or_else(|| "unknown".into());
            if status == "unknown" && find_completion_seq(&value).is_some() {
                status = "done".into();
            }
            self.apply_agent_status(&id, &status, &runtime.agent_name);
        }
        if self.session_is_final(&id) {
            return;
        }
        let initial_scrollback = self.terminal_recovery_scrollback(&id, &session);
        let target = Self::herdr_control_target(&runtime.herdr_pane_id);
        let spawn = HerdrTerminalSpawn::new(
            target,
            PathBuf::from(&session.workspace),
            Some(session.marble_id.clone()),
            "cli",
        )
        .titled(format!("{} CLI", cli_label(&session.cli)))
        .cli_session(&id)
        .size(120, 32)
        .seed_scrollback(initial_scrollback);
        match self.terminals.spawn_herdr_control(spawn) {
            Ok(terminal) => {
                if self.session_is_final(&id) {
                    let _ = self.terminals.stop(&terminal.id);
                    return;
                }
                self.update_session(&id, |session| {
                    session.terminal_id = Some(terminal.id.clone());
                });
                if self.session_is_final(&id) {
                    let _ = self.terminals.stop(&terminal.id);
                    return;
                }
                if self.start_monitor(&id).is_err() {
                    let _ = self.finish_session(
                        &id,
                        "failed",
                        "could not start the CLI monitor thread",
                    );
                }
            }
            Err(error) => {
                let _ = self.finish_session(&id, "failed", error.message());
            }
        }
    }

    fn apply_agent_status(&self, id: &str, status: &str, agent_name: &str) {
        if status == "unknown" {
            return;
        }
        let (next_status, waiting) = agent_status_mapping(status);
        if matches!(status, "working" | "blocked") {
            self.update_runtime_ephemeral(id, |runtime| {
                runtime.result_collected = false;
            });
        }
        self.update_session(id, |session| {
            session.status = next_status.into();
            session.waiting_reason = waiting.into();
        });
        if matches!(status, "idle" | "done") {
            self.collect_agent_result(id, agent_name);
        }
    }

    fn workspace_create(&self, request: &CliCreateRequest) -> Result<Value, CliError> {
        let label = format!("Marble {} CLI", cli_label(&request.cli));
        let args = vec![
            "workspace".to_string(),
            "create".to_string(),
            "--cwd".to_string(),
            request.workspace.display().to_string(),
            "--label".to_string(),
            label,
            "--no-focus".to_string(),
        ];
        match self.herdr_json(&args, HERDR_QUICK_TIMEOUT) {
            Ok(value) => Ok(value),
            Err(error)
                if error.code == "server_not_running" || error.code == "herdr_unavailable" =>
            {
                if error.code == "herdr_unavailable" {
                    return Err(error);
                }
                start_herdr_server()?;
                self.herdr_json(&args, HERDR_QUICK_TIMEOUT)
            }
            Err(error) => Err(error),
        }
    }

    fn stop_cli_processes(&self, session: &CliSession, runtime: &CliRuntime) {
        if runtime.herdr_pane_id.is_empty() {
            return;
        }
        if is_agent_cli(&session.cli) && !runtime.agent_name.is_empty() {
            let _ = self.herdr_json(
                &[
                    "agent".into(),
                    "send-keys".into(),
                    runtime.agent_name.clone(),
                    "ctrl+c".into(),
                ],
                HERDR_QUICK_TIMEOUT,
            );
            if self.wait_for_pane_shell(&runtime.herdr_pane_id, Duration::from_millis(1_200)) {
                return;
            }
        }
        if !self.signal_pane_foreground(&runtime.herdr_pane_id, ForegroundSignal::Terminate) {
            return;
        }
        if self.wait_for_pane_shell(&runtime.herdr_pane_id, Duration::from_millis(900)) {
            return;
        }
        // The process-group id is reread inside this helper immediately before
        // the kill, so a recycled foreground id is never signalled blindly.
        let _ = self.signal_pane_foreground(&runtime.herdr_pane_id, ForegroundSignal::Kill);
    }

    fn wait_for_pane_shell(&self, pane_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.herdr_json(
                &["pane".into(), "process-info".into(), pane_id.to_string()],
                HERDR_QUICK_TIMEOUT,
            ) {
                Ok(value) if pane_shell_is_idle(&value) == Some(true) => return true,
                Err(error) if error.code == "pane_not_found" => return true,
                _ => {}
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn signal_pane_foreground(&self, pane_id: &str, signal: ForegroundSignal) -> bool {
        let Ok(value) = self.herdr_json(
            &["pane".into(), "process-info".into(), pane_id.to_string()],
            HERDR_QUICK_TIMEOUT,
        ) else {
            return false;
        };
        let Some(process_group) = foreground_stop_target(&value) else {
            return false;
        };
        let Ok(process_group) = i32::try_from(process_group) else {
            return false;
        };
        #[cfg(unix)]
        {
            let signal = match signal {
                ForegroundSignal::Terminate => libc::SIGTERM,
                ForegroundSignal::Kill => libc::SIGKILL,
            };
            // Safety: the negative pid form targets exactly the process group
            // that Herdr reread as this pane's foreground group. It never
            // targets the pane shell itself; shell foreground means the CLI
            // already exited.
            unsafe { libc::kill(-process_group, signal) == 0 }
        }
        #[cfg(not(unix))]
        {
            let _ = (process_group, signal);
            false
        }
    }

    fn pane_has_shell_foreground(&self, pane_id: &str) -> bool {
        if pane_id.is_empty() {
            return false;
        }
        self.herdr_json(
            &["pane".into(), "process-info".into(), pane_id.to_string()],
            HERDR_QUICK_TIMEOUT,
        )
        .ok()
        .is_some_and(|value| pane_shell_is_idle(&value) == Some(true))
    }

    fn finish_process_exit(&self, id: &str, status: &str, message: &str) {
        let Ok((session, runtime)) = self.session_runtime(id) else {
            return;
        };
        self.mark_closing(id);
        if is_agent_cli(&session.cli) && !runtime.agent_name.is_empty() {
            self.collect_agent_result(id, &runtime.agent_name);
        }
        if !runtime.herdr_workspace_id.is_empty() {
            let _ = self.herdr_json(
                &[
                    "workspace".into(),
                    "close".into(),
                    runtime.herdr_workspace_id.clone(),
                ],
                HERDR_QUICK_TIMEOUT,
            );
        }
        if let Some(terminal_id) = &session.terminal_id {
            let _ = self.terminals.stop(terminal_id);
        }
        let _ = self.finish_session(id, status, message);
    }

    fn monitor_session(&self, id: String) {
        loop {
            std::thread::sleep(HERDR_MONITOR_INTERVAL);
            let (session, runtime) = match self.session_runtime(&id) {
                Ok(pair) => pair,
                Err(_) => return,
            };
            if session.final_status() || runtime.closing {
                return;
            }
            self.ensure_session_terminal(&id, &session, &runtime);
            if is_agent_cli(&session.cli) {
                self.refresh_cli_usage(&id, false);
                if runtime.agent_name.is_empty() {
                    continue;
                }
                match self.herdr_json(
                    &["agent".into(), "get".into(), runtime.agent_name.clone()],
                    HERDR_QUICK_TIMEOUT,
                ) {
                    Ok(value) => {
                        if self.pane_has_shell_foreground(&runtime.herdr_pane_id) {
                            self.finish_process_exit(&id, "finished", "CLI session finished");
                            return;
                        }
                        if let Some(session_ref) = find_agent_session_id(&value) {
                            self.update_runtime(&id, |runtime| {
                                runtime.resume_session_id = Some(session_ref);
                            });
                            self.refresh_cli_usage(&id, false);
                        }
                        let mut status =
                            find_agent_status(&value).unwrap_or_else(|| "unknown".into());
                        if status == "unknown" && find_completion_seq(&value).is_some() {
                            status = "done".into();
                        }
                        self.apply_agent_status(&id, &status, &runtime.agent_name);
                    }
                    Err(error) if error.code == "agent_not_found" => {
                        self.finish_process_exit(&id, "finished", "CLI session finished");
                        return;
                    }
                    Err(_) => {}
                }
            } else {
                if runtime.herdr_pane_id.is_empty() {
                    continue;
                }
                match self.herdr_json(
                    &[
                        "pane".into(),
                        "process-info".into(),
                        runtime.herdr_pane_id.clone(),
                    ],
                    HERDR_QUICK_TIMEOUT,
                ) {
                    Ok(value) => match pane_shell_is_idle(&value) {
                        Some(false) => {
                            self.update_runtime_ephemeral(&id, |runtime| {
                                runtime.shell_observed_running = true;
                            });
                            self.update_session(&id, |session| {
                                session.status = "running".into();
                                session.waiting_reason = "none".into();
                            });
                        }
                        Some(true) => {
                            let started = if runtime.shell_started_at == 0 {
                                session.created_at
                            } else {
                                runtime.shell_started_at
                            };
                            let startup_elapsed =
                                crate::worker::now_millis().saturating_sub(started) >= 1_200;
                            if runtime.shell_observed_running || startup_elapsed {
                                self.collect_shell_result(&id, &runtime.herdr_pane_id);
                                self.mark_closing(&id);
                                if !runtime.herdr_workspace_id.is_empty() {
                                    let _ = self.herdr_json(
                                        &[
                                            "workspace".into(),
                                            "close".into(),
                                            runtime.herdr_workspace_id.clone(),
                                        ],
                                        HERDR_QUICK_TIMEOUT,
                                    );
                                }
                                if let Some(terminal_id) = &session.terminal_id {
                                    let _ = self.terminals.stop(terminal_id);
                                }
                                let _ =
                                    self.finish_session(&id, "finished", "CLI command finished");
                                return;
                            }
                        }
                        None => {}
                    },
                    Err(error) if error.code == "pane_not_found" => {
                        let _ = self.finish_session(&id, "failed", "CLI pane is no longer running");
                        return;
                    }
                    Err(_) => {}
                }
            }
        }
    }

    fn terminal_recovery_scrollback(&self, id: &str, session: &CliSession) -> Vec<u8> {
        if let Some(scrollback) = session
            .terminal_id
            .as_deref()
            .and_then(|terminal_id| self.terminals.scrollback(terminal_id))
            .filter(|scrollback| !scrollback.is_empty())
        {
            return scrollback;
        }
        self.semantic_terminal_seed(id)
    }

    fn semantic_terminal_seed(&self, id: &str) -> Vec<u8> {
        let Ok((session, runtime)) = self.session_runtime(id) else {
            return Vec::new();
        };
        let text = if is_agent_cli(&session.cli) && !runtime.agent_name.is_empty() {
            self.agent_read_text(&runtime.agent_name, 500).or_else(|_| {
                if runtime.herdr_pane_id.is_empty() {
                    Err(CliError::new(
                        "cli_read_failed",
                        "CLI recovery output is unavailable",
                    ))
                } else {
                    self.pane_read_text(&runtime.herdr_pane_id, 500)
                }
            })
        } else if runtime.herdr_pane_id.is_empty() {
            return Vec::new();
        } else {
            self.pane_read_text(&runtime.herdr_pane_id, 500)
        };
        let Ok(text) = text else {
            return Vec::new();
        };
        let redacted = self.sanitized_semantic_output(id, &text);
        if redacted.trim().is_empty() {
            return Vec::new();
        }
        let mut terminal_text = redacted.replace('\n', "\r\n");
        if !terminal_text.ends_with("\r\n") {
            terminal_text.push_str("\r\n");
        }
        terminal_text.into_bytes()
    }

    fn collect_shell_result(&self, id: &str, pane_id: &str) {
        let already_collected = self
            .lock_inner()
            .runtime
            .get(id)
            .is_some_and(|runtime| runtime.result_collected);
        if already_collected {
            return;
        }
        self.update_runtime_ephemeral(id, |runtime| {
            runtime.result_collected = true;
        });
        let Ok(text) = herdr_text(
            &[
                "pane".into(),
                "read".into(),
                pane_id.to_string(),
                "--source".into(),
                "recent-unwrapped".into(),
                "--lines".into(),
                "160".into(),
            ],
            HERDR_QUICK_TIMEOUT,
        ) else {
            return;
        };
        let redacted = self.sanitized_semantic_output(id, &text);
        self.remember_read_output(id, &redacted);
        let result = parse_cli_result(&redacted);
        if result.branch.is_some()
            || result.pull_request_url.is_some()
            || !result.summary.is_empty()
        {
            self.update_session(id, |session| {
                session.result = Some(result.clone());
            });
        }
    }

    fn collect_agent_result(&self, id: &str, agent_name: &str) {
        let already_collected = self
            .lock_inner()
            .runtime
            .get(id)
            .is_some_and(|runtime| runtime.result_collected);
        if already_collected {
            return;
        }
        self.update_runtime_ephemeral(id, |runtime| {
            runtime.result_collected = true;
        });
        let text = herdr_text(
            &[
                "agent".into(),
                "read".into(),
                agent_name.to_string(),
                "--source".into(),
                "recent-unwrapped".into(),
                "--lines".into(),
                "160".into(),
            ],
            HERDR_QUICK_TIMEOUT,
        )
        .or_else(|_| {
            let pane_id = self
                .lock_inner()
                .runtime
                .get(id)
                .map(|runtime| runtime.herdr_pane_id.clone())
                .unwrap_or_default();
            if pane_id.is_empty() {
                return Err(CliError::new(
                    "cli_read_failed",
                    "CLI final output is unavailable",
                ));
            }
            herdr_text(
                &[
                    "pane".into(),
                    "read".into(),
                    pane_id,
                    "--source".into(),
                    "recent-unwrapped".into(),
                    "--lines".into(),
                    "160".into(),
                ],
                HERDR_QUICK_TIMEOUT,
            )
        });
        let Ok(text) = text else {
            return;
        };
        let redacted = self.sanitized_semantic_output(id, &text);
        self.remember_read_output(id, &redacted);
        let result = parse_cli_result(&redacted);
        if result.branch.is_some()
            || result.pull_request_url.is_some()
            || !result.summary.is_empty()
        {
            self.update_session(id, |session| {
                session.result = Some(result.clone());
            });
        }
    }

    fn refresh_cli_usage(&self, id: &str, final_scan: bool) {
        let now = crate::worker::now_millis();
        let Some((cli, profile, session_ref, mut scan)) = ({
            let inner = self.lock_inner();
            let Some(session) = inner.sessions.get(id) else {
                return;
            };
            if !matches!(session.cli.as_str(), "codex" | "claude") {
                return;
            }
            let runtime = inner.runtime.get(id).cloned().unwrap_or_default();
            let Some(session_ref) = runtime
                .resume_session_id
                .filter(|session_ref| !session_ref.is_empty())
            else {
                return;
            };
            if runtime.usage_scan.scanning {
                return;
            }
            Some((
                session.cli.clone(),
                session.profile.clone(),
                session_ref,
                runtime.usage_scan,
            ))
        }) else {
            return;
        };

        if scan.session_ref != session_ref {
            scan = CliUsageScanState {
                session_ref: session_ref.clone(),
                ..CliUsageScanState::default()
            };
            let replacement = scan.clone();
            self.update_runtime(id, |runtime| {
                if runtime.resume_session_id.as_deref() == Some(session_ref.as_str()) {
                    runtime.usage_scan = replacement;
                }
            });
        }
        if !final_scan && scan.next_scan_at > now {
            return;
        }

        if scan.path.as_os_str().is_empty() {
            let resolved = cli_usage_home(&cli, profile.as_deref())
                .and_then(|home| find_exact_usage_file(&cli, &home, &session_ref));
            if let Some(path) = resolved
                && let Ok(metadata) = std::fs::metadata(&path)
                && metadata.is_file()
            {
                scan.path = path;
                scan.offset = metadata.len();
            }
            scan.next_scan_at = now.saturating_add(CLI_USAGE_SCAN_INTERVAL_MS);
            let replacement = scan.clone();
            self.update_runtime(id, |runtime| {
                if runtime.resume_session_id.as_deref() == Some(session_ref.as_str()) {
                    runtime.usage_scan = replacement;
                }
            });
            return;
        }

        let scan = {
            let mut inner = self.lock_inner();
            let Some(runtime) = inner.runtime.get_mut(id) else {
                return;
            };
            if runtime.usage_scan.scanning
                || runtime.resume_session_id.as_deref() != Some(session_ref.as_str())
                || runtime.usage_scan.session_ref != session_ref
                || runtime.usage_scan.path.as_os_str().is_empty()
            {
                return;
            }
            runtime.usage_scan.scanning = true;
            runtime.usage_scan.clone()
        };

        let outcome = scan_usage_file(&cli, &scan);
        let mut next_scan = scan;
        let mut delta = CliUsage::default();
        if let Some(outcome) = outcome {
            next_scan.offset = outcome.end_offset;
            next_scan.codex_response_ids = outcome.codex_response_ids;
            next_scan.claude_output_tokens = outcome.claude_output_tokens;
            delta = outcome.delta;
        }
        next_scan.scanning = false;
        next_scan.next_scan_at = now.saturating_add(CLI_USAGE_SCAN_INTERVAL_MS);
        self.apply_usage_scan_update(id, next_scan, delta);
    }

    fn apply_usage_scan_update(&self, id: &str, scan: CliUsageScanState, delta: CliUsage) {
        let updated_session = {
            let mut inner = self.lock_inner();
            let scan_valid = if let Some(runtime) = inner.runtime.get_mut(id) {
                runtime.usage_scan.scanning = false;
                let valid = runtime.resume_session_id.as_deref() == Some(scan.session_ref.as_str())
                    && runtime.usage_scan.session_ref == scan.session_ref
                    && runtime.usage_scan.path == scan.path;
                if valid {
                    runtime.usage_scan = scan;
                }
                valid
            } else {
                false
            };
            if scan_valid && !delta.is_zero() {
                inner.sessions.get_mut(id).map(|session| {
                    add_cli_usage(&mut session.usage, &delta);
                    session.updated_at = crate::worker::now_millis();
                    session.clone()
                })
            } else {
                None
            }
        };
        self.sync_durable();
        if let Some(session) = updated_session {
            self.publish_session(&session);
        }
    }

    fn scan_cli_usage_before_finish(&self, id: &str) {
        let supported = {
            let inner = self.lock_inner();
            inner.sessions.get(id).is_some_and(|session| {
                matches!(session.cli.as_str(), "codex" | "claude")
                    && inner
                        .runtime
                        .get(id)
                        .and_then(|runtime| runtime.resume_session_id.as_ref())
                        .is_some_and(|session_ref| !session_ref.is_empty())
            })
        };
        if !supported {
            return;
        }
        for attempt in 0..2 {
            self.refresh_cli_usage(id, true);
            if attempt == 0 {
                std::thread::sleep(CLI_USAGE_FINAL_GRACE);
            }
        }
    }

    fn update_session(&self, id: &str, update: impl FnOnce(&mut CliSession)) -> Option<CliSession> {
        let session = {
            let mut inner = self.lock_inner();
            let session = inner.sessions.get_mut(id)?;
            let before = session.clone();
            update(session);
            if *session == before {
                return Some(before);
            }
            session.updated_at = crate::worker::now_millis();
            session.clone()
        };
        self.sync_durable();
        self.publish_session(&session);
        Some(session)
    }

    fn update_runtime(&self, id: &str, update: impl FnOnce(&mut CliRuntime)) {
        let changed = {
            let mut inner = self.lock_inner();
            if let Some(runtime) = inner.runtime.get_mut(id) {
                let before = runtime.clone();
                update(runtime);
                *runtime != before
            } else {
                false
            }
        };
        if changed {
            self.sync_durable();
        }
    }

    fn sync_durable(&self) {
        let snapshot = {
            let inner = self.lock_inner();
            let records: Vec<_> = inner
                .sessions
                .values()
                .map(|session| CliSessionRecord {
                    session: session.clone(),
                    runtime: inner.runtime.get(&session.id).cloned().unwrap_or_default(),
                })
                .collect();
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.cli_sessions == records {
                return;
            }
            state.cli_sessions = records;
            state.bump();
            state.clone()
        };
        if let Some(store) = &self.store
            && let Err(error) = store.save(&snapshot)
        {
            tracing::warn!(%error, "could not persist CLI session registry");
        }
    }

    fn update_runtime_ephemeral(&self, id: &str, update: impl FnOnce(&mut CliRuntime)) {
        let mut inner = self.lock_inner();
        if let Some(runtime) = inner.runtime.get_mut(id) {
            update(runtime);
        }
    }

    fn mark_closing(&self, id: &str) {
        self.update_runtime_ephemeral(id, |runtime| {
            runtime.closing = true;
        });
    }

    fn mark_runtime_reset(&self, id: &str) {
        self.update_runtime(id, |runtime| {
            let agent_name = runtime.agent_name.clone();
            let resume_session_id = runtime.resume_session_id.clone();
            let submitted_echo_lines = runtime.submitted_echo_lines.clone();
            let read_needs_baseline = runtime.read_needs_baseline;
            let read_baseline_captured = runtime.read_baseline_captured;
            let read_baseline = runtime.read_baseline.clone();
            let usage_scan = runtime.usage_scan.clone();
            *runtime = CliRuntime {
                agent_name,
                resume_session_id,
                submitted_echo_lines,
                read_needs_baseline,
                read_baseline_captured,
                read_baseline,
                usage_scan,
                ..CliRuntime::default()
            };
        });
    }

    fn finish_session(
        &self,
        id: &str,
        status: &str,
        message: &str,
    ) -> Result<CliSession, CliError> {
        self.scan_cli_usage_before_finish(id);
        let now = crate::worker::now_millis();
        let message = clean_message(message, 180);
        let session = self.update_session(id, |session| {
            session.status = status.into();
            session.waiting_reason = "none".into();
            session.finished_at = now;
            if status == "failed" && !message.is_empty() {
                session.error = message.clone();
            }
        });
        session.ok_or_else(|| CliError::new("cli_not_found", "CLI session was not found"))
    }

    fn cleanup_failed_start(&self, id: &str) {
        let (session, runtime) = match self.session_runtime(id) {
            Ok(pair) => pair,
            Err(_) => return,
        };
        if !runtime.herdr_workspace_id.is_empty() {
            let _ = self.herdr_json(
                &[
                    "workspace".into(),
                    "close".into(),
                    runtime.herdr_workspace_id.clone(),
                ],
                HERDR_QUICK_TIMEOUT,
            );
        }
        if let Some(terminal_id) = session.terminal_id {
            let _ = self.terminals.stop(&terminal_id);
        }
    }

    fn publish_session(&self, session: &CliSession) {
        let conversation = session.conversation_id.clone().unwrap_or_default();
        let task = session.task_id.clone().unwrap_or_default();
        self.events.publish(
            &conversation,
            &task,
            "cli.session",
            serde_json::to_value(session).unwrap_or_else(|_| json!({"id":session.id})),
        );
    }

    fn herdr_json(&self, args: &[String], timeout: Duration) -> Result<Value, CliError> {
        herdr_json(args, timeout)
    }
}

fn add_cli_usage(total: &mut CliUsage, delta: &CliUsage) {
    total.input_tokens = total.input_tokens.saturating_add(delta.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(delta.output_tokens);
    total.cached_input_tokens = total
        .cached_input_tokens
        .saturating_add(delta.cached_input_tokens);
    total.reasoning_tokens = total
        .reasoning_tokens
        .saturating_add(delta.reasoning_tokens);
    total.cost_micros = total.cost_micros.saturating_add(delta.cost_micros);
    total.total_tokens = total.input_tokens.saturating_add(total.output_tokens);
}

fn expand_cli_home_path(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return path;
    };
    if text == "~" {
        return home;
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home.join(rest);
    }
    path
}

fn cli_usage_home(cli: &str, profile: Option<&str>) -> Option<PathBuf> {
    if let Some(profile) = profile.filter(|profile| !profile.is_empty()) {
        return sw_profile_dir(cli, profile).ok();
    }
    let (environment_key, default_directory) = match cli {
        "codex" => ("CODEX_HOME", ".codex"),
        "claude" => ("CLAUDE_CONFIG_DIR", ".claude"),
        _ => return None,
    };
    if let Some(path) = std::env::var_os(environment_key)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
    {
        return Some(expand_cli_home_path(path));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(default_directory))
}

fn codex_rollout_file_matches(file_name: &str, thread_id: &str) -> bool {
    if thread_id.is_empty() || !file_name.starts_with("rollout-") || !file_name.ends_with(".jsonl")
    {
        return false;
    }
    let stem = &file_name[..file_name.len() - ".jsonl".len()];
    stem.ends_with(&format!("-{thread_id}")) || stem.contains(&format!("-{thread_id}_"))
}

fn usage_file_matches(cli: &str, path: &Path, session_ref: &str) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    match cli {
        "codex" => codex_rollout_file_matches(file_name, session_ref),
        "claude" => file_name == format!("{session_ref}.jsonl"),
        _ => false,
    }
}

fn collect_exact_usage_files(
    cli: &str,
    directory: &Path,
    session_ref: &str,
    depth: usize,
    matches: &mut Vec<PathBuf>,
) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_exact_usage_files(cli, &path, session_ref, depth - 1, matches);
        } else if file_type.is_file() && usage_file_matches(cli, &path, session_ref) {
            matches.push(path);
        }
    }
}

fn find_exact_usage_file(cli: &str, home: &Path, session_ref: &str) -> Option<PathBuf> {
    if session_ref.is_empty() {
        return None;
    }
    let root = match cli {
        "codex" => home.join("sessions"),
        "claude" => home.join("projects"),
        _ => return None,
    };
    let mut matches = Vec::new();
    collect_exact_usage_files(cli, &root, session_ref, 4, &mut matches);
    (matches.len() == 1).then(|| matches.remove(0))
}

struct CliUsageFileScan {
    end_offset: u64,
    delta: CliUsage,
    codex_response_ids: BTreeSet<String>,
    claude_output_tokens: BTreeMap<String, u64>,
}

fn scan_usage_file(cli: &str, scan: &CliUsageScanState) -> Option<CliUsageFileScan> {
    let metadata = std::fs::metadata(&scan.path).ok()?;
    if !metadata.is_file() || metadata.len() < scan.offset {
        return None;
    }
    let mut end_offset = scan.offset;
    let mut delta = CliUsage::default();
    let mut codex_response_ids = scan.codex_response_ids.clone();
    let mut claude_output_tokens = scan.claude_output_tokens.clone();
    let available = metadata.len().saturating_sub(scan.offset);
    if available > 0 {
        let wanted = available.min(CLI_USAGE_SCAN_CHUNK_BYTES as u64) as usize;
        let mut file = std::fs::File::open(&scan.path).ok()?;
        file.seek(SeekFrom::Start(scan.offset)).ok()?;
        let mut bytes = vec![0_u8; wanted];
        file.read_exact(&mut bytes).ok()?;
        let complete = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|position| position + 1)
            .unwrap_or(0);
        if complete > 0 {
            parse_usage_lines(
                cli,
                &bytes[..complete],
                &mut codex_response_ids,
                &mut claude_output_tokens,
                &mut delta,
            );
            end_offset = scan.offset.saturating_add(complete as u64);
        }
    }
    Some(CliUsageFileScan {
        end_offset,
        delta,
        codex_response_ids,
        claude_output_tokens,
    })
}

fn parse_usage_lines(
    cli: &str,
    bytes: &[u8],
    codex_response_ids: &mut BTreeSet<String>,
    claude_output_tokens: &mut BTreeMap<String, u64>,
    delta: &mut CliUsage,
) {
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        match cli {
            "codex" => parse_codex_usage_line(line, codex_response_ids, delta),
            "claude" => parse_claude_usage_line(line, claude_output_tokens, delta),
            _ => {}
        }
    }
}

fn usage_number(object: &Value, key: &str) -> u64 {
    json_u64(object.get(key)).unwrap_or(0)
}

fn parse_codex_usage_line(line: &[u8], response_ids: &mut BTreeSet<String>, delta: &mut CliUsage) {
    if !line
        .windows(b"token_usage_record".len())
        .any(|window| window == b"token_usage_record")
    {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if value.get("type").and_then(Value::as_str) != Some("token_usage_record") {
        return;
    }
    let Some(payload) = value.get("payload") else {
        return;
    };
    let Some(usage) = payload.get("usage") else {
        return;
    };
    let Some(response_id) = payload
        .get("response_id")
        .and_then(Value::as_str)
        .filter(|response_id| !response_id.is_empty())
    else {
        return;
    };
    if !response_ids.insert(response_id.to_string()) {
        return;
    }
    delta.input_tokens = delta
        .input_tokens
        .saturating_add(usage_number(usage, "input_tokens"));
    delta.cached_input_tokens = delta
        .cached_input_tokens
        .saturating_add(usage_number(usage, "cached_input_tokens"));
    delta.output_tokens = delta
        .output_tokens
        .saturating_add(usage_number(usage, "output_tokens"));
    delta.reasoning_tokens = delta
        .reasoning_tokens
        .saturating_add(usage_number(usage, "reasoning_output_tokens"));
}

fn parse_claude_usage_line(
    line: &[u8],
    output_tokens: &mut BTreeMap<String, u64>,
    delta: &mut CliUsage,
) {
    if !line
        .windows(b"usage".len())
        .any(|window| window == b"usage")
    {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    if value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "assistant")
    {
        return;
    }
    let Some(message) = value.get("message") else {
        return;
    };
    let Some(usage) = message.get("usage") else {
        return;
    };
    let key = message
        .get("id")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .or_else(|| {
            value
                .get("requestId")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
        })
        .or_else(|| {
            value
                .get("uuid")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
        });
    let Some(key) = key else {
        return;
    };
    let output = usage_number(usage, "output_tokens");
    if let Some(previous) = output_tokens.get_mut(key) {
        if output > *previous {
            delta.output_tokens = delta.output_tokens.saturating_add(output - *previous);
            *previous = output;
        }
        return;
    }
    output_tokens.insert(key.to_string(), output);
    let input = usage_number(usage, "input_tokens");
    let cache_creation = usage_number(usage, "cache_creation_input_tokens");
    let cache_read = usage_number(usage, "cache_read_input_tokens");
    delta.input_tokens = delta
        .input_tokens
        .saturating_add(input)
        .saturating_add(cache_creation)
        .saturating_add(cache_read);
    delta.cached_input_tokens = delta.cached_input_tokens.saturating_add(cache_read);
    delta.output_tokens = delta.output_tokens.saturating_add(output);
}

fn sw_json_command(executable: &Path, args: &[String], timeout: Duration) -> Option<Value> {
    let program = executable.to_str()?;
    let output = command_output(program, args, timeout).ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<Value>(stdout.trim()).ok()
}

fn sw_quota_list_snapshot(executable: &Path, cli: &str, profile: Option<&str>) -> Option<Value> {
    let help = sw_help(executable, &["quota", "list", "--help"])?;
    for flag in ["--harness", "--profile", "--json"] {
        if !sw_help_has_flag(&help, flag) {
            return None;
        }
    }
    let mut args = vec![
        "quota".to_string(),
        "list".to_string(),
        "--harness".to_string(),
        cli.to_string(),
    ];
    if let Some(profile) = profile {
        args.push("--profile".to_string());
        args.push(profile.to_string());
    }
    args.push("--json".to_string());
    sw_json_command(executable, &args, Duration::from_secs(8))
}

fn sw_quota_active_snapshot(
    executable: &Path,
    profile: Option<&str>,
    refresh: bool,
) -> Option<Value> {
    let help = sw_help(executable, &["quota", "active", "--help"])?;
    for flag in ["--profile", "--refresh", "--json"] {
        if !sw_help_has_flag(&help, flag) {
            return None;
        }
    }
    let mut args = vec!["quota".to_string(), "active".to_string()];
    if let Some(profile) = profile {
        args.push("--profile".to_string());
        args.push(profile.to_string());
    }
    if refresh {
        args.push("--refresh".to_string());
    }
    args.push("--json".to_string());
    sw_json_command(
        executable,
        &args,
        if refresh {
            Duration::from_secs(35)
        } else {
            Duration::from_secs(8)
        },
    )
}

fn quota_rank(status: &str) -> u8 {
    match status {
        "exceeded" | "exhausted" => 3,
        "warning" | "warn" => 2,
        "ok" => 1,
        _ => 0,
    }
}

fn quota_report_from_windows(
    cli: &str,
    windows: &[(String, Option<f64>, String, Option<String>)],
    source: &str,
) -> CliQuotaReport {
    if windows.is_empty() {
        return CliQuotaReport {
            cli: cli.into(),
            available: true,
            status: "unknown".into(),
            message: format!("{source} did not contain a trusted quota measurement"),
            free: false,
        };
    }
    let mut rank = 0_u8;
    let mut highest = 0.0_f64;
    let mut details = Vec::new();
    for (window, percent, status, resets_at) in windows.iter().take(4) {
        rank = rank.max(quota_rank(status));
        if let Some(percent) = percent {
            highest = highest.max(*percent);
            let mut detail = format!("{window} {percent:.0}% used");
            if let Some(resets_at) = resets_at {
                detail.push_str(&format!(", resets at {resets_at}"));
            }
            details.push(detail);
        } else {
            details.push(format!("{window} status {status}"));
        }
    }
    if highest >= 100.0 {
        rank = rank.max(3);
    } else if highest >= 85.0 {
        rank = rank.max(2);
    } else if rank == 0 && windows.iter().any(|(_, percent, _, _)| percent.is_some()) {
        rank = 1;
    }
    let (status, prefix) = match rank {
        3 => ("exceeded", "quota is exhausted"),
        2 => ("warning", "quota is close to its limit"),
        1 => ("ok", "quota is available"),
        _ => ("unknown", "quota state is unknown"),
    };
    CliQuotaReport {
        cli: cli.into(),
        available: true,
        status: status.into(),
        message: format!("{prefix} in the {source} snapshot: {}", details.join("; ")),
        free: false,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct SwQuotaWindow {
    name: String,
    used_percent: Option<f64>,
    remaining_percent: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct SwQuotaSnapshot {
    status: String,
    source: String,
    cache_status: String,
    fetched_at: Option<i64>,
    missing_probe_identity: bool,
    windows: Vec<SwQuotaWindow>,
}

fn json_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn clean_quota_metadata(value: &str) -> String {
    let cleaned = value
        .chars()
        .filter(|character| !character.is_control())
        .take(96)
        .collect::<String>();
    glass_redaction::redact_text(&cleaned)
}

fn json_percent(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn parse_timestamp_value(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    if let Some(number) = value.as_f64() {
        return Some(number as i64);
    }
    let text = value.as_str()?.trim();
    if let Ok(number) = text.parse::<i64>() {
        return Some(number);
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|timestamp| timestamp.timestamp())
}

fn first_row_text(rows: &[&Value], key: &str) -> String {
    rows.iter()
        .find_map(|row| json_text(row, key))
        .unwrap_or_default()
}

fn reset_text(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(text) = value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        if let Ok(seconds) = text.parse::<i64>()
            && let Some(timestamp) = chrono::DateTime::from_timestamp(seconds, 0)
        {
            return Some(timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string());
        }
        return Some(clean_quota_metadata(text));
    }
    let seconds = value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))?;
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|timestamp| timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn parse_sw_quota_rows(value: &Value) -> Option<SwQuotaSnapshot> {
    let rows = value.as_array()?;
    if rows.is_empty() {
        return None;
    }
    let row_refs = rows.iter().collect::<Vec<_>>();
    let windows = rows
        .iter()
        .map(|row| SwQuotaWindow {
            name: json_text(row, "limit")
                .or_else(|| json_text(row, "name"))
                .map(|name| clean_quota_metadata(&name))
                .unwrap_or_else(|| "quota".into()),
            used_percent: json_percent(row.get("used_percent")),
            remaining_percent: json_percent(row.get("remaining_percent")),
            resets_at: reset_text(row.get("resets_at")),
        })
        .collect();
    Some(SwQuotaSnapshot {
        status: first_row_text(&row_refs, "status"),
        source: first_row_text(&row_refs, "source"),
        cache_status: first_row_text(&row_refs, "cache"),
        fetched_at: rows
            .iter()
            .find_map(|row| parse_timestamp_value(row.get("fetched_at"))),
        missing_probe_identity: false,
        windows,
    })
}

fn parse_sw_quota_active(value: &Value) -> Option<SwQuotaSnapshot> {
    if !value.is_object() {
        return None;
    }
    let windows = value
        .get("limits")
        .and_then(Value::as_array)
        .map(|limits| {
            limits
                .iter()
                .map(|limit| SwQuotaWindow {
                    name: json_text(limit, "name")
                        .map(|name| clean_quota_metadata(&name))
                        .unwrap_or_else(|| "quota".into()),
                    used_percent: json_percent(limit.get("used_percent")),
                    remaining_percent: json_percent(limit.get("remaining_percent")),
                    resets_at: reset_text(limit.get("resets_at")),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let source = json_text(value, "source").unwrap_or_default();
    let missing_probe_identity = source == "codex_app_server"
        && value.get("app_server_url").is_none()
        && value.get("codex_home").is_none();
    Some(SwQuotaSnapshot {
        status: json_text(value, "status").unwrap_or_default(),
        source,
        cache_status: json_text(value, "cache_status").unwrap_or_default(),
        fetched_at: parse_timestamp_value(value.get("fetched_at")),
        missing_probe_identity,
        windows,
    })
}

fn unix_time_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn sw_quota_cache_ttl_seconds() -> i64 {
    let path = sw_state_dir().join("config.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|config| {
            config
                .get("codex")?
                .get("quota_cache_ttl_seconds")?
                .as_i64()
        })
        .filter(|ttl| *ttl > 0)
        .unwrap_or(300)
        .min(86_400)
}

fn sw_quota_snapshot_fresh(snapshot: &SwQuotaSnapshot) -> bool {
    sw_quota_snapshot_fresh_with_ttl(snapshot, sw_quota_cache_ttl_seconds())
}

fn sw_quota_snapshot_fresh_with_ttl(snapshot: &SwQuotaSnapshot, ttl_seconds: i64) -> bool {
    let Some(fetched_at) = snapshot.fetched_at else {
        return false;
    };
    let age = unix_time_seconds().saturating_sub(fetched_at);
    (-120..=ttl_seconds).contains(&age)
}

fn sw_quota_failed_refresh(snapshot: &SwQuotaSnapshot) -> bool {
    snapshot.cache_status == "preserved_after_failed_refresh"
}

fn sw_unknown_quota_report(cli: &str, reason: &str) -> CliQuotaReport {
    CliQuotaReport {
        cli: cli.into(),
        available: true,
        status: "unknown".into(),
        message: format!(
            "sw reported {reason}; no trusted provider quota measurement is available"
        ),
        free: false,
    }
}

fn sw_quota_report_from_snapshot(cli: &str, snapshot: &SwQuotaSnapshot) -> CliQuotaReport {
    let trusted_status = matches!(snapshot.status.as_str(), "ok" | "quota_known");
    if !trusted_status {
        let reason = if snapshot.status == "stale_legacy" {
            "stale legacy quota data"
        } else {
            "unknown quota data"
        };
        return sw_unknown_quota_report(cli, reason);
    }
    if snapshot.missing_probe_identity {
        return sw_unknown_quota_report(cli, "stale legacy quota data");
    }
    if snapshot.source == "local_estimate" {
        return sw_unknown_quota_report(cli, "only local run-count estimates");
    }
    if sw_quota_failed_refresh(snapshot) {
        return sw_unknown_quota_report(cli, "that the latest quota refresh failed");
    }
    let windows = snapshot
        .windows
        .iter()
        .filter_map(|window| {
            let used = window.used_percent.or_else(|| {
                window
                    .remaining_percent
                    .filter(|remaining| remaining.is_finite())
                    .map(|remaining| 100.0 - remaining)
            })?;
            if !used.is_finite() {
                return None;
            }
            Some((
                window.name.clone(),
                Some(used),
                "ok".to_string(),
                window.resets_at.clone(),
            ))
        })
        .collect::<Vec<_>>();
    if windows.is_empty() {
        return sw_unknown_quota_report(cli, "no numeric provider usage windows");
    }
    quota_report_from_windows(cli, &windows, "sw quota")
}

fn sw_profile_bare_name(cli: &str, profile: Option<&str>) -> Result<Option<String>, CliError> {
    profile
        .map(|profile| split_sw_profile(cli, profile).map(|(_, bare)| bare.to_string()))
        .transpose()
}

fn sw_quota_report(cli: &str, profile: Option<&str>) -> Option<CliQuotaReport> {
    let executable = executable_path("sw")?;
    let bare_profile = match sw_profile_bare_name(cli, profile) {
        Ok(profile) => profile,
        Err(_) => return Some(profile_quota_unavailable(cli)),
    };
    if cli != "codex" {
        let selected_profile = bare_profile.or_else(|| sw_active_profile(cli))?;
        let cached = sw_quota_list_snapshot(&executable, cli, Some(&selected_profile));
        return cached
            .as_ref()
            .and_then(parse_sw_quota_rows)
            .as_ref()
            .map(|snapshot| sw_quota_report_from_snapshot(cli, snapshot));
    }
    let (parsed_cached, active_profile) = if let Some(profile) = bare_profile.as_deref() {
        let cached = sw_quota_list_snapshot(&executable, cli, Some(profile));
        (
            cached.as_ref().and_then(parse_sw_quota_rows),
            Some(profile.to_string()),
        )
    } else {
        let cached = sw_quota_active_snapshot(&executable, None, false);
        (cached.as_ref().and_then(parse_sw_quota_active), None)
    };
    if let Some(snapshot) = &parsed_cached
        && (sw_quota_failed_refresh(snapshot)
            || (sw_quota_snapshot_fresh(snapshot) && snapshot.status != "stale_legacy"))
    {
        return Some(sw_quota_report_from_snapshot(cli, snapshot));
    }
    if let Some(active) = sw_quota_active_snapshot(&executable, active_profile.as_deref(), true)
        && let Some(snapshot) = parse_sw_quota_active(&active)
    {
        return Some(sw_quota_report_from_snapshot(cli, &snapshot));
    }
    if parsed_cached.is_some() {
        return Some(sw_unknown_quota_report(
            cli,
            "that a fresh quota refresh did not return usable data",
        ));
    }
    None
}

fn sw_state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("SW_DIR") {
        let path = PathBuf::from(path);
        if let Some(text) = path.to_str()
            && let Some(home) = std::env::var_os("HOME")
        {
            if text == "~" {
                return PathBuf::from(home);
            }
            if let Some(rest) = text.strip_prefix("~/") {
                return PathBuf::from(home).join(rest);
            }
        }
        return path;
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sw-cli")
}

fn sw_active_profile(cli: &str) -> Option<String> {
    let path = sw_state_dir().join("harnesses").join(cli).join(".active");
    std::fs::read_to_string(path).ok().and_then(|content| {
        content
            .lines()
            .next()
            .map(str::trim)
            .filter(|profile| !profile.is_empty())
            .map(str::to_string)
    })
}

fn codex_profile_is_global_active(profile: Option<&str>) -> bool {
    let Some(profile) = profile else {
        return true;
    };
    let Ok(Some(bare)) = sw_profile_bare_name("codex", Some(profile)) else {
        return false;
    };
    match sw_active_profile("codex") {
        Some(active) => active == bare,
        None => bare == "default",
    }
}

fn profile_quota_unavailable(cli: &str) -> CliQuotaReport {
    CliQuotaReport {
        cli: cli.into(),
        available: true,
        status: "unknown".into(),
        message: format!(
            "no trusted sw quota snapshot is available for this {cli} profile; the active global account was not substituted"
        ),
        free: false,
    }
}

fn cli_catalog_probe_model(cli: &str) -> Option<&'static str> {
    (cli == "devin").then_some("swe-2-1-max")
}

pub fn probe_all_cli_quota() -> Vec<CliQuotaReport> {
    ["devin", "codex", "claude", "gh", "git", "shell"]
        .iter()
        .map(|cli| probe_cli_quota(cli, cli_catalog_probe_model(cli), None))
        .collect()
}

pub fn probe_cli_quota(cli: &str, model: Option<&str>, profile: Option<&str>) -> CliQuotaReport {
    let executable_name = if cli == "shell" { "sh" } else { cli };
    let executable = executable_path(executable_name);
    let available = executable.is_some();
    if matches!(cli, "shell" | "git" | "gh") {
        return CliQuotaReport {
            cli: cli.into(),
            available,
            status: if available { "ok" } else { "unknown" }.into(),
            message: if available {
                "local executable use is unmetered; no provider quota applies".into()
            } else {
                format!("{cli} is not installed on this host")
            },
            free: available,
        };
    }
    if !available {
        return CliQuotaReport {
            cli: cli.into(),
            available: false,
            status: "unknown".into(),
            message: format!("{cli} is not installed on this host"),
            free: false,
        };
    }
    match cli {
        "devin" => {
            if model == Some("swe-2-1-max") {
                CliQuotaReport {
                    cli: cli.into(),
                    available: true,
                    status: "ok".into(),
                    message: "swe-2-1-max is free on this host".into(),
                    free: true,
                }
            } else {
                CliQuotaReport {
                    cli: cli.into(),
                    available: true,
                    status: "unknown".into(),
                    message: if model.is_none() {
                        "no model was specified; only swe-2-1-max is known to be free on this host"
                            .into()
                    } else {
                        "only swe-2-1-max is known to be free on this host; Devin CLI exposes no non-secret pre-dispatch quota snapshot for other models".into()
                    },
                    free: false,
                }
            }
        }
        "codex" => {
            if profile.is_some() {
                match sw_quota_report(cli, profile) {
                    Some(report)
                        if report.status != "unknown"
                            || !codex_profile_is_global_active(profile) =>
                    {
                        report
                    }
                    _ if codex_profile_is_global_active(profile) => {
                        probe_codex_quota(executable.as_deref())
                    }
                    _ => profile_quota_unavailable(cli),
                }
            } else if let Some(report) =
                sw_quota_report(cli, None).filter(|report| report.status != "unknown")
            {
                report
            } else {
                probe_codex_quota(executable.as_deref())
            }
        }
        "claude" => {
            if profile.is_some() {
                sw_quota_report(cli, profile).unwrap_or_else(|| profile_quota_unavailable(cli))
            } else {
                sw_quota_report(cli, None)
                    .unwrap_or_else(|| probe_claude_quota(executable.as_deref()))
            }
        }
        _ => CliQuotaReport {
            cli: cli.into(),
            available,
            status: "unknown".into(),
            message: "this CLI exposes no usage or limit information".into(),
            free: false,
        },
    }
}

fn probe_claude_quota(executable: Option<&Path>) -> CliQuotaReport {
    let signed_in = executable
        .and_then(|path| path.to_str())
        .and_then(|program| {
            command_output(
                program,
                &["auth".to_string(), "status".to_string()],
                Duration::from_secs(2),
            )
            .ok()
            .map(|output| output.status.success())
        })
        .unwrap_or(false);
    CliQuotaReport {
        cli: "claude".into(),
        available: true,
        status: "unknown".into(),
        message: if signed_in {
            "Claude Code is signed in, but plan usage is exposed only inside interactive sessions; no non-secret pre-dispatch quota snapshot is available".into()
        } else {
            "Claude Code is installed but not signed in, and no non-secret pre-dispatch quota snapshot is available".into()
        },
        free: false,
    }
}

fn probe_codex_quota(executable: Option<&Path>) -> CliQuotaReport {
    let Some(executable) = executable else {
        return CliQuotaReport {
            cli: "codex".into(),
            available: false,
            status: "unknown".into(),
            message: "codex is not installed on this host".into(),
            free: false,
        };
    };
    match codex_rate_limits_probe(executable) {
        Ok(result) => codex_quota_report(&result),
        Err(message) => CliQuotaReport {
            cli: "codex".into(),
            available: true,
            status: "unknown".into(),
            message: format!(
                "Codex quota could not be probed without reading auth or config files: {message}"
            ),
            free: false,
        },
    }
}

fn codex_rate_limits_probe(executable: &Path) -> Result<Value, &'static str> {
    let mut child = Command::new(executable)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "the Codex app-server could not be started")?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("the Codex app-server input stream was unavailable");
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("the Codex app-server output stream was unavailable");
    };
    let initialize = json!({
        "method":"initialize",
        "id":1,
        "params":{
            "clientInfo":{
                "name":"glass_marble",
                "title":"Glass Marble",
                "version":env!("CARGO_PKG_VERSION"),
            }
        }
    });
    if stdin
        .write_all(initialize.to_string().as_bytes())
        .and_then(|_| stdin.write_all(b"\n"))
        .and_then(|_| stdin.flush())
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err("the Codex app-server did not accept initialization");
    }
    let (sender, receiver) = mpsc::channel::<Result<Value, ()>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            match read_bounded_line(&mut reader, &mut line) {
                Ok(true) if !line.is_empty() => {
                    let parsed = serde_json::from_slice::<Value>(&line).map_err(|_| ());
                    if sender.send(parsed).is_err() {
                        return;
                    }
                }
                Ok(true) => {}
                Ok(false) => return,
                Err(()) => {
                    let _ = sender.send(Err(()));
                    return;
                }
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(6);
    let outcome = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Err("the app-server probe timed out before returning rate limits");
        }
        let message = match receiver.recv_timeout(remaining) {
            Ok(Ok(message)) => message,
            Ok(Err(())) => break Err("the app-server probe returned invalid data"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                break Err("the app-server probe timed out before returning rate limits");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("the app-server exited before returning rate limits");
            }
        };
        if message.get("id").and_then(Value::as_u64) == Some(1) {
            if message.get("error").is_some() {
                break Err("the app-server rejected initialization");
            }
            let initialized = json!({"method":"initialized"});
            let read_limits = json!({"method":"account/rateLimits/read","id":2});
            if stdin
                .write_all(initialized.to_string().as_bytes())
                .and_then(|_| stdin.write_all(b"\n"))
                .and_then(|_| stdin.write_all(read_limits.to_string().as_bytes()))
                .and_then(|_| stdin.write_all(b"\n"))
                .and_then(|_| stdin.flush())
                .is_err()
            {
                break Err("the app-server did not accept the quota request");
            }
            continue;
        }
        if message.get("id").and_then(Value::as_u64) == Some(2) {
            if message.get("error").is_some() {
                break Err("the app-server rejected the quota request");
            }
            if let Some(result) = message.get("result").cloned() {
                break Ok(result);
            }
            break Err("the app-server returned no rate-limit snapshot");
        }
    };
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

fn read_bounded_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool, ()> {
    const MAX_LINE_BYTES: usize = 1024 * 1024;
    line.clear();
    loop {
        let available = reader.fill_buf().map_err(|_| ())?;
        if available.is_empty() {
            return Ok(!line.is_empty());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let end = newline.unwrap_or(available.len());
        if line.len().saturating_add(end) > MAX_LINE_BYTES {
            return Err(());
        }
        line.extend_from_slice(&available[..end]);
        let consume = end + usize::from(newline.is_some());
        reader.consume(consume);
        if newline.is_some() {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(true);
        }
    }
}

fn codex_quota_report(result: &Value) -> CliQuotaReport {
    let rate_limits = result
        .get("rateLimits")
        .or_else(|| result.get("rate_limits"))
        .cloned();
    let Some(rate_limits) = rate_limits else {
        return CliQuotaReport {
            cli: "codex".into(),
            available: true,
            status: "unknown".into(),
            message: "the Codex app-server returned no rate-limit snapshot".into(),
            free: false,
        };
    };
    let ordinary_allowed = result
        .get("ordinaryUsageAllowed")
        .or_else(|| result.get("ordinary_usage_allowed"))
        .and_then(Value::as_bool);
    let spend_reached = rate_limits
        .get("spendControlReached")
        .or_else(|| rate_limits.get("spend_control_reached"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit_reached = rate_limits
        .get("rateLimitReachedType")
        .or_else(|| rate_limits.get("rate_limit_reached_type"))
        .is_some_and(|value| !value.is_null());
    let mut parts = Vec::new();
    let mut highest_used = 0.0_f64;
    for (key, label) in [("primary", "primary"), ("secondary", "secondary")] {
        let Some(window) = rate_limits.get(key) else {
            continue;
        };
        let used = window
            .get("usedPercent")
            .or_else(|| window.get("used_percent"))
            .and_then(Value::as_f64);
        if let Some(used) = used {
            highest_used = highest_used.max(used);
            parts.push(format!("{label} {:.0}% used", used));
        }
    }
    let detail = if parts.is_empty() {
        "no window percentages were reported".to_string()
    } else {
        parts.join("; ")
    };
    let exceeded =
        ordinary_allowed == Some(false) || spend_reached || limit_reached || highest_used >= 100.0;
    let status = if exceeded {
        "exceeded"
    } else if highest_used >= 85.0 {
        "warning"
    } else if ordinary_allowed == Some(false) {
        "exceeded"
    } else {
        "ok"
    };
    let prefix = match status {
        "exceeded" => "Codex quota is exhausted",
        "warning" => "Codex quota is close to its limit",
        _ => "Codex quota is available",
    };
    CliQuotaReport {
        cli: "codex".into(),
        available: true,
        status: status.into(),
        message: format!("{prefix}: {detail}"),
        free: false,
    }
}

fn executable_path(name: &str) -> Option<PathBuf> {
    if name == "devin"
        && let Some(home) = std::env::var_os("HOME")
    {
        let local = PathBuf::from(home).join(".local/bin/devin");
        if is_executable_file(&local) {
            return Some(local);
        }
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|path| is_executable_file(path))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn validate_create(mut request: CliCreateRequest) -> Result<CliCreateRequest, CliError> {
    request.cli = request.cli.trim().to_ascii_lowercase();
    if !matches!(
        request.cli.as_str(),
        "devin" | "codex" | "claude" | "gh" | "git" | "shell"
    ) {
        return Err(CliError::new(
            "invalid_cli",
            "cli must be devin, codex, claude, gh, git, or shell",
        ));
    }
    request.prompt = request.prompt.trim().to_string();
    if request.prompt.is_empty() || request.prompt.len() > MAX_CLI_PROMPT_BYTES {
        return Err(CliError::new(
            "invalid_cli_prompt",
            "prompt must be non-empty and at most 65536 bytes",
        ));
    }
    request.workspace = request.workspace.canonicalize().map_err(|error| {
        CliError::new(
            "invalid_workspace",
            format!("workspace is unavailable: {error}"),
        )
    })?;
    if !request.workspace.is_dir() {
        return Err(CliError::new(
            "invalid_workspace",
            "CLI workspace is not a directory",
        ));
    }
    validate_identifier("marbleId", &request.marble_id, 128)?;
    if let Some(conversation) = &request.conversation_id {
        validate_identifier("conversationId", conversation, 128)?;
    }
    if let Some(task) = &request.task_id {
        validate_identifier("taskId", task, 128)?;
    }
    if let Some(model) = &request.model {
        validate_identifier("model", model, 128)?;
        if !is_agent_cli(&request.cli) {
            return Err(CliError::new(
                "invalid_cli_model",
                "model is supported only for devin, codex, and claude",
            ));
        }
    }
    if let Some(profile) = &request.profile {
        validate_identifier("profile", profile, 128)?;
        if !matches!(request.cli.as_str(), "codex" | "claude") {
            return Err(CliError::new(
                "invalid_cli_profile",
                "profile is supported only for codex and claude",
            ));
        }
        split_sw_profile(&request.cli, profile)?;
    }
    Ok(request)
}

fn validate_identifier(name: &str, value: &str, max: usize) -> Result<(), CliError> {
    if value.is_empty()
        || value.len() > max
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(CliError::new(
            "invalid_cli_field",
            format!("{name} must be 1..={max} non-whitespace characters"),
        ));
    }
    Ok(())
}

fn is_agent_cli(cli: &str) -> bool {
    matches!(cli, "devin" | "codex" | "claude")
}

fn cli_label(cli: &str) -> &'static str {
    match cli {
        "devin" => "Devin",
        "codex" => "Codex",
        "claude" => "Claude",
        "gh" => "GitHub",
        "git" => "Git",
        _ => "Shell",
    }
}

fn agent_start_args(model: Option<&str>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = model.filter(|model| !model.is_empty()) {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '@' | '%' | '_' | '+' | '=' | ':' | ',' | '.' | '/' | '-'
                )
        })
    {
        return value.to_string();
    }
    let mut quoted = String::from("'");
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

fn sw_help(executable: &Path, args: &[&str]) -> Option<String> {
    let program = executable.to_str()?;
    let args = args
        .iter()
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    let output = command_output(program, &args, Duration::from_secs(2)).ok()?;
    if !output.status.success() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(text)
}

fn sw_help_has_flag(help: &str, flag: &str) -> bool {
    help.split_whitespace().any(|token| {
        token.trim_matches(|character| matches!(character, '[' | ']' | '(' | ')' | ',' | '.'))
            == flag
    })
}

fn validate_sw_profile_component(cli: &str, account: &str) -> Result<(), CliError> {
    if account.is_empty()
        || account == "."
        || account == ".."
        || account.contains('/')
        || account.contains('\\')
        || account.chars().any(char::is_control)
    {
        return Err(CliError::new(
            "invalid_cli_profile",
            format!("profile must be a bare account reference or {cli}/<account>"),
        ));
    }
    Ok(())
}

fn split_sw_profile<'a>(cli: &str, profile: &'a str) -> Result<(bool, &'a str), CliError> {
    if let Some((provider, account)) = profile.split_once('/') {
        if provider != cli {
            return Err(CliError::new(
                "invalid_cli_profile",
                format!("profile must be a bare account reference or {cli}/<account>"),
            ));
        }
        validate_sw_profile_component(cli, account)?;
        return Ok((true, account));
    }
    validate_sw_profile_component(cli, profile)?;
    Ok((false, profile))
}

fn normalized_profile_key(cli: &str, profile: &str) -> String {
    split_sw_profile(cli, profile)
        .map(|(_, bare)| bare.to_string())
        .unwrap_or_else(|_| profile.to_string())
}

fn cli_profile_conflict(
    inner: &CliManagerInner,
    cli: &str,
    profile: &str,
    exclude_session: Option<&str>,
) -> bool {
    let wanted = normalized_profile_key(cli, profile);
    inner.sessions.values().any(|session| {
        session.active()
            && Some(session.id.as_str()) != exclude_session
            && session.cli == cli
            && session
                .profile
                .as_deref()
                .is_some_and(|existing| normalized_profile_key(cli, existing) == wanted)
    })
}

fn sw_profile_dir(cli: &str, profile: &str) -> Result<PathBuf, CliError> {
    let (_, bare) = split_sw_profile(cli, profile)?;
    let profile_dir = sw_state_dir()
        .join("harnesses")
        .join(cli)
        .join("profiles")
        .join(bare);
    let metadata = std::fs::metadata(&profile_dir).map_err(|_| {
        CliError::new(
            "cli_profile_unavailable",
            format!("the requested {cli} profile is not saved in sw"),
        )
    })?;
    if !metadata.is_dir() {
        return Err(CliError::new(
            "cli_profile_unavailable",
            format!("the requested {cli} profile is not a saved sw profile"),
        ));
    }
    profile_dir.canonicalize().map_err(|_| {
        CliError::new(
            "cli_profile_unavailable",
            format!("the requested {cli} profile path is not usable"),
        )
    })
}

fn sw_profile_credential_file(cli: &str) -> &'static str {
    match cli {
        "codex" => "auth.json",
        "claude" => ".credentials.json",
        _ => "",
    }
}

fn ensure_sw_profile_credentials(cli: &str, profile: &str) -> Result<(), CliError> {
    let profile_dir = sw_profile_dir(cli, profile)?;
    let credential_file = sw_profile_credential_file(cli);
    if credential_file.is_empty() || !profile_dir.join(credential_file).is_file() {
        return Err(CliError::new(
            "cli_profile_unavailable",
            format!("the requested {cli} profile has no saved credentials in sw"),
        ));
    }
    Ok(())
}

fn profile_launch_command(
    cli: &str,
    profile: &str,
    agent_args: &[String],
) -> Result<String, CliError> {
    // The sw profile directory is the canonical miniature CLI home. Copying
    // credentials into a longer-lived private home would fork one-time
    // rotating OAuth tokens, so the CLI writes refresh state back here.
    let profile_dir = sw_profile_dir(cli, profile)?;
    let executable = executable_path(cli).ok_or_else(|| {
        CliError::new(
            "cli_unavailable",
            format!("{cli} is not installed on this host"),
        )
    })?;
    profile_launch_command_for_paths(cli, &profile_dir, &executable, agent_args)
}

fn profile_launch_command_for_paths(
    cli: &str,
    profile_dir: &Path,
    executable: &Path,
    agent_args: &[String],
) -> Result<String, CliError> {
    let environment_key = match cli {
        "codex" => "CODEX_HOME",
        "claude" => "CLAUDE_CONFIG_DIR",
        _ => {
            return Err(CliError::new(
                "invalid_cli",
                format!("{cli} does not support sw profile launch"),
            ));
        }
    };
    let profile_dir = profile_dir.display().to_string();
    let mut words = vec![
        "env".to_string(),
        format!("{}={}", environment_key, shell_quote(&profile_dir)),
        shell_quote(&executable.display().to_string()),
    ];
    words.extend(agent_args.iter().map(|arg| shell_quote(arg)));
    Ok(words.join(" "))
}

fn resume_args(cli: &str, session_ref: &str) -> Vec<String> {
    match cli {
        "codex" => vec!["resume".into(), session_ref.into()],
        "devin" | "claude" => vec!["--resume".into(), session_ref.into()],
        _ => Vec::new(),
    }
}

fn prune_cli_sessions(inner: &mut CliManagerInner) {
    let excess = inner
        .sessions
        .len()
        .saturating_sub(CLI_SESSION_RETAINED_LIMIT);
    if excess == 0 {
        return;
    }
    let mut finished: Vec<(u64, String)> = inner
        .sessions
        .values()
        .filter(|session| session.final_status())
        .map(|session| (session.created_at, session.id.clone()))
        .collect();
    finished.sort();
    for (_, id) in finished.into_iter().take(excess) {
        inner.sessions.remove(&id);
        inner.runtime.remove(&id);
    }
}

fn short_id(id: &str) -> String {
    id.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(12)
        .collect()
}

fn bounded_lines(text: &str, limit: usize) -> (String, bool) {
    let lines = text.lines().collect::<Vec<_>>();
    let mut truncated = lines.len() > limit;
    let start = lines.len().saturating_sub(limit);
    let mut output = lines[start..].join("\n");
    if text.ends_with('\n') && !output.is_empty() {
        output.push('\n');
    }
    let characters = output.chars().count();
    if characters > MAX_CLI_READ_CHARS {
        output = output
            .chars()
            .skip(characters - MAX_CLI_READ_CHARS)
            .collect();
        truncated = true;
    }
    (output, truncated)
}

fn input_echo_lines(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn strip_submitted_echo_lines(raw: &str, echo_lines: &[String]) -> String {
    if echo_lines.is_empty() {
        return raw.to_string();
    }
    let mut remaining = BTreeMap::<&str, usize>::new();
    for line in echo_lines {
        *remaining.entry(line.as_str()).or_insert(0) += 1;
    }
    let mut output = String::with_capacity(raw.len());
    for part in raw.split_inclusive('\n') {
        let without_newline = part.strip_suffix('\n').unwrap_or(part);
        let line = without_newline
            .strip_suffix('\r')
            .unwrap_or(without_newline);
        if let Some(count) = remaining.get_mut(line)
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        output.push_str(part);
    }
    output
}

fn strip_baseline_overlap(raw: &str, baseline: &str) -> String {
    if baseline.is_empty() {
        return raw.to_string();
    }
    let baseline_lines: Vec<&str> = baseline.lines().collect();
    let snapshot_lines: Vec<&str> = raw.lines().collect();
    if snapshot_lines.is_empty() {
        return String::new();
    }
    let max_overlap = baseline_lines.len().min(snapshot_lines.len());
    for overlap in (1..=max_overlap).rev() {
        if baseline_lines[baseline_lines.len() - overlap..] == snapshot_lines[..overlap] {
            let mut output = snapshot_lines[overlap..].join("\n");
            if !output.is_empty() && raw.ends_with('\n') {
                output.push('\n');
            }
            return output;
        }
    }
    // Without a confident overlap the snapshot may still contain pre-restart
    // echoed input. Losing a little history is safer than returning typed text.
    String::new()
}

fn prompt_preview(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    glass_redaction::redact_text(
        &line
            .chars()
            .filter(|character| !character.is_control())
            .take(160)
            .collect::<String>(),
    )
}

fn clean_message(message: &str, max_chars: usize) -> String {
    glass_redaction::redact_text(
        &message
            .chars()
            .filter(|character| !character.is_control())
            .take(max_chars)
            .collect::<String>(),
    )
}

fn string_path(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str().map(str::to_owned)
}

fn find_agent_session_id(value: &Value) -> Option<String> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["agent_session", "agentSession"] {
            if let Some(session) = container.get(key) {
                if let Some(id) = session.get("value").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    return Some(id.to_string());
                }
                if let Some(id) = session.as_str()
                    && !id.is_empty()
                {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

fn json_u64(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64)
}

fn foreground_stop_target(value: &Value) -> Option<u64> {
    let info = value
        .get("result")
        .and_then(|result| result.get("process_info"))
        .or_else(|| value.get("process_info"))
        .or_else(|| {
            value
                .get("result")
                .and_then(|result| result.get("processInfo"))
        })
        .or_else(|| value.get("processInfo"))?;
    let shell_pid = json_u64(info.get("shell_pid").or_else(|| info.get("shellPid")))?;
    let foreground_group = json_u64(
        info.get("foreground_process_group_id")
            .or_else(|| info.get("foregroundProcessGroupId")),
    )?;
    if foreground_group == 0 || foreground_group == shell_pid {
        return None;
    }
    let processes = info
        .get("foreground_processes")
        .or_else(|| info.get("foregroundProcesses"))
        .and_then(Value::as_array)?;
    (!processes.is_empty()).then_some(foreground_group)
}

fn pane_shell_is_idle(value: &Value) -> Option<bool> {
    let info = value
        .get("result")
        .and_then(|result| result.get("process_info"))
        .or_else(|| value.get("process_info"))
        .or_else(|| {
            value
                .get("result")
                .and_then(|result| result.get("processInfo"))
        })
        .or_else(|| value.get("processInfo"))?;
    let shell_pid = json_u64(info.get("shell_pid").or_else(|| info.get("shellPid")))?;
    let foreground_group = json_u64(
        info.get("foreground_process_group_id")
            .or_else(|| info.get("foregroundProcessGroupId")),
    )?;
    if shell_pid == 0 || foreground_group == 0 {
        return None;
    }
    let processes = info
        .get("foreground_processes")
        .or_else(|| info.get("foregroundProcesses"))
        .and_then(Value::as_array)?;
    if processes.is_empty() {
        return Some(false);
    }
    Some(
        foreground_group == shell_pid
            && processes
                .iter()
                .all(|process| json_u64(process.get("pid")) == Some(shell_pid)),
    )
}

#[derive(Debug, Clone, Default)]
struct AgentObservation {
    status: String,
    state_change_seq: Option<u64>,
    completion_seq: Option<u64>,
}

fn agent_observation(value: &Value) -> AgentObservation {
    AgentObservation {
        status: find_agent_status(value).unwrap_or_else(|| "unknown".into()),
        state_change_seq: find_state_change_seq(value),
        completion_seq: find_completion_seq(value),
    }
}

fn echo_sequence_count(output: &str, echo_lines: &[String]) -> usize {
    if echo_lines.is_empty() {
        return 0;
    }
    let needle = echo_lines.join("\n");
    if needle.is_empty() {
        return 0;
    }
    output.match_indices(&needle).count()
}

fn find_state_change_seq(value: &Value) -> Option<u64> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["state_change_seq", "stateChangeSeq"] {
            if let Some(sequence) = container.get(key).and_then(Value::as_u64) {
                return Some(sequence);
            }
        }
    }
    None
}

fn managed_agent_ready(value: &Value) -> bool {
    find_launch_pending(value) != Some(true) && find_interactive_ready(value) == Some(true)
}

fn unmanaged_agent_ready(value: &Value, expected_kind: &str) -> bool {
    find_agent_kind(value).as_deref() == Some(expected_kind)
        && matches!(
            find_agent_status(value).as_deref(),
            Some("idle" | "working" | "blocked" | "done")
        )
}

fn find_agent_kind(value: &Value) -> Option<String> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        if let Some(kind) = container.get("agent").and_then(Value::as_str) {
            return Some(kind.to_string());
        }
    }
    None
}

fn find_launch_pending(value: &Value) -> Option<bool> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["launch_pending", "launchPending"] {
            if let Some(pending) = container.get(key).and_then(Value::as_bool) {
                return Some(pending);
            }
        }
    }
    None
}

fn find_interactive_ready(value: &Value) -> Option<bool> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["interactive_ready", "interactiveReady"] {
            if let Some(ready) = container.get(key).and_then(Value::as_bool) {
                return Some(ready);
            }
        }
    }
    None
}

fn find_completion_seq(value: &Value) -> Option<u64> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["completion_seq", "completionSeq"] {
            if let Some(sequence) = container.get(key).and_then(Value::as_u64) {
                return Some(sequence);
            }
        }
    }
    None
}

fn find_agent_status(value: &Value) -> Option<String> {
    for container in [
        value.get("result").and_then(|value| value.get("agent")),
        value.get("result"),
        value.get("agent"),
        Some(value),
    ] {
        let Some(container) = container else {
            continue;
        };
        for key in ["agent_status", "agentStatus", "status"] {
            if let Some(status) = container.get(key).and_then(Value::as_str)
                && !status.is_empty()
            {
                return Some(status.to_string());
            }
        }
    }
    None
}

fn parse_cli_result(text: &str) -> CliResult {
    let safe = glass_redaction::redact_text(text);
    let mut pull_request_url = None;
    let mut branch = None;
    for token in safe.split_whitespace() {
        let trimmed = token.trim_matches(|character: char| {
            matches!(
                character,
                '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';' | ':'
            )
        });
        if pull_request_url.is_none()
            && trimmed.starts_with("https://github.com/")
            && trimmed.contains("/pull/")
        {
            pull_request_url = Some(trimmed.to_string());
        }
    }
    for line in safe.lines().rev().take(80) {
        let lower = line.to_ascii_lowercase();
        for marker in ["branch:", "branch ", "created branch", "on branch"] {
            if let Some(position) = lower.find(marker) {
                let rest = line[position + marker.len()..].trim();
                let candidate = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .trim_matches(|character: char| {
                        matches!(character, '`' | '\'' | '"' | ',' | '.' | ';' | ':')
                    });
                if !candidate.is_empty()
                    && candidate.len() <= 160
                    && !candidate.contains("://")
                    && candidate.chars().all(|character| !character.is_control())
                {
                    branch = Some(candidate.to_string());
                    break;
                }
            }
        }
        if branch.is_some() {
            break;
        }
    }
    let summary = safe
        .lines()
        .map(str::trim)
        .rfind(|line| {
            !line.is_empty()
                && !line.contains("https://github.com/")
                && line.len() > 12
                && line.chars().all(|character| !character.is_control())
        })
        .map(|line| line.chars().take(240).collect::<String>())
        .unwrap_or_default();
    CliResult {
        branch,
        pull_request_url,
        summary,
    }
}

fn start_herdr_server() -> Result<(), CliError> {
    let mut command = Command::new("herdr");
    command
        .arg("server")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CliError::new("herdr_unavailable", "herdr is not installed on this host")
        } else {
            CliError::new(
                "herdr_start_failed",
                format!("could not start the Herdr server: {error}"),
            )
        }
    })?;
    std::thread::sleep(Duration::from_millis(500));
    Ok(())
}

fn herdr_json(args: &[String], timeout: Duration) -> Result<Value, CliError> {
    let output = command_output("herdr", args, timeout)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with('{'))
        .unwrap_or(text)
        .trim();
    let value: Value = serde_json::from_str(line).map_err(|_| {
        CliError::new(
            "herdr_invalid_response",
            if output.status.success() {
                "Herdr returned a non-JSON response"
            } else {
                "Herdr command failed without a JSON error"
            },
        )
    })?;
    if let Some(error) = value.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("herdr_command_failed");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Herdr command failed");
        return Err(herdr_error(code, message));
    }
    if !output.status.success() {
        return Err(CliError::new(
            "herdr_command_failed",
            format!("Herdr exited with status {}", output.status),
        ));
    }
    Ok(value)
}

fn herdr_error(code: &str, message: &str) -> CliError {
    let code = match code {
        "server_not_running" => "server_not_running",
        "agent_not_found" => "agent_not_found",
        "agent_blocked" => "agent_blocked",
        "agent_busy" => "agent_busy",
        "agent_prompt_stalled" => "agent_prompt_stalled",
        "pane_not_found" => "pane_not_found",
        "timeout" => "herdr_timeout",
        _ => "herdr_command_failed",
    };
    CliError::new(code, clean_message(message, 220))
}

fn herdr_text(args: &[String], timeout: Duration) -> Result<String, CliError> {
    let output = command_output("herdr", args, timeout)?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr
        .lines()
        .filter(|line| line.trim_start().starts_with('{'))
    {
        if let Ok(value) = serde_json::from_str::<Value>(line)
            && let Some(error) = value.get("error")
        {
            let code = error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("herdr_command_failed");
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Herdr command failed");
            return Err(herdr_error(code, message));
        }
    }
    Err(CliError::new(
        "herdr_command_failed",
        format!("Herdr exited with status {}", output.status),
    ))
}

fn read_pipe_capped(reader: &mut impl Read) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                let remaining = MAX_HERDR_CAPTURE_BYTES.saturating_sub(captured.len());
                if remaining > 0 {
                    captured.extend_from_slice(&chunk[..read.min(remaining)]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    captured
}

fn command_output(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<std::process::Output, CliError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                CliError::new("herdr_unavailable", "herdr is not installed on this host")
            } else {
                CliError::new(
                    "herdr_command_failed",
                    format!("could not start herdr: {error}"),
                )
            }
        })?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let stdout_thread =
        std::thread::spawn(move || stdout.as_mut().map(read_pipe_capped).unwrap_or_default());
    let stderr_thread =
        std::thread::spawn(move || stderr.as_mut().map(read_pipe_capped).unwrap_or_default());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(CliError::new("herdr_timeout", "Herdr command timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(CliError::new(
                    "herdr_command_failed",
                    format!("could not wait for herdr: {error}"),
                ));
            }
        }
    };
    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_preview_uses_first_safe_line() {
        assert_eq!(prompt_preview("\n  first line  \nsecond"), "first line");
    }

    #[test]
    fn echoed_input_lines_are_removed_once_before_redaction() {
        let echo = input_echo_lines("first secret\nsecond secret");
        let stripped = strip_submitted_echo_lines(
            "first secret\nagent answer\nsecond secret\nsecond secret\n",
            &echo,
        );
        assert_eq!(stripped, "agent answer\nsecond secret\n");
    }

    #[test]
    fn parses_pull_request_result() {
        let result =
            parse_cli_result("worked\nbranch: feature/test\nhttps://github.com/o/r/pull/2\nDone.");
        assert_eq!(result.branch.as_deref(), Some("feature/test"));
        assert_eq!(
            result.pull_request_url.as_deref(),
            Some("https://github.com/o/r/pull/2")
        );
    }

    #[test]
    fn resume_arguments_match_cli() {
        assert_eq!(resume_args("codex", "abc"), vec!["resume", "abc"]);
        assert_eq!(resume_args("devin", "abc"), vec!["--resume", "abc"]);
    }

    #[test]
    fn cli_catalog_probe_uses_the_known_free_devin_model() {
        assert_eq!(cli_catalog_probe_model("devin"), Some("swe-2-1-max"));
        assert_eq!(cli_catalog_probe_model("codex"), None);
        assert_eq!(cli_catalog_probe_model("claude"), None);
    }

    #[test]
    fn sw_quota_rows_use_only_non_secret_window_data() {
        let rows = serde_json::json!([{
            "harness":"codex",
            "profile":"work",
            "status":"ok",
            "source":"codex_app_server",
            "fetched_at":"2099-01-01T00:00:00Z",
            "limit":"codex:primary",
            "used_percent":20.0,
            "remaining_percent":80.0,
            "resets_at":1799999999,
            "account_email":"private@example.invalid"
        }]);
        let snapshot = parse_sw_quota_rows(&rows).expect("quota rows");
        let report = sw_quota_report_from_snapshot("codex", &snapshot);
        assert_eq!(report.status, "ok");
        assert!(report.message.contains("codex:primary 20% used"));
        assert!(report.message.contains("resets at 2027-01-15T07:59:59Z"));
        assert!(!report.message.contains("private@example.invalid"));
        assert!(!report.message.contains("account_email"));
    }

    #[test]
    fn sw_quota_marks_local_estimates_and_failed_refreshes_unknown() {
        let local = serde_json::json!({
            "status":"quota_unknown",
            "source":"local_estimate",
            "limits":[{
                "name":"local_runs",
                "used_percent":null,
                "remaining_percent":null,
                "resets_at":null,
                "count":2
            }]
        });
        let snapshot = parse_sw_quota_active(&local).expect("local estimate");
        assert_eq!(
            sw_quota_report_from_snapshot("claude", &snapshot).status,
            "unknown"
        );

        let preserved = serde_json::json!({
            "status":"ok",
            "source":"codex_app_server",
            "cache_status":"preserved_after_failed_refresh",
            "limits":[{
                "name":"codex:primary",
                "used_percent":20.0,
                "remaining_percent":80.0,
                "resets_at":null
            }]
        });
        let snapshot = parse_sw_quota_active(&preserved).expect("preserved quota");
        assert_eq!(
            sw_quota_report_from_snapshot("codex", &snapshot).status,
            "unknown"
        );

        let legacy = serde_json::json!({
            "status":"ok",
            "source":"codex_app_server",
            "cache_status":"fresh",
            "limits":[{
                "name":"codex:primary",
                "used_percent":20.0,
                "remaining_percent":80.0,
                "resets_at":null
            }]
        });
        let snapshot = parse_sw_quota_active(&legacy).expect("legacy quota");
        assert!(snapshot.missing_probe_identity);
        assert_eq!(
            sw_quota_report_from_snapshot("codex", &snapshot).status,
            "unknown"
        );
    }

    #[test]
    fn sw_quota_marks_exhausted_normalized_windows() {
        let rows = serde_json::json!([{
            "status":"ok",
            "source":"codex_app_server",
            "limit":"codex:weekly",
            "used_percent":100.0,
            "remaining_percent":0.0,
            "resets_at":null
        }]);
        let snapshot = parse_sw_quota_rows(&rows).expect("quota rows");
        let report = sw_quota_report_from_snapshot("codex", &snapshot);
        assert_eq!(report.status, "exceeded");
        assert!(report.message.contains("codex:weekly 100% used"));
    }

    #[test]
    fn sw_quota_cache_freshness_uses_the_sw_cache_window() {
        let snapshot = |fetched_at| SwQuotaSnapshot {
            status: "ok".into(),
            source: "codex_app_server".into(),
            cache_status: String::new(),
            fetched_at,
            missing_probe_identity: false,
            windows: Vec::new(),
        };
        assert!(sw_quota_snapshot_fresh_with_ttl(
            &snapshot(Some(unix_time_seconds())),
            300
        ));
        assert!(!sw_quota_snapshot_fresh_with_ttl(
            &snapshot(Some(unix_time_seconds() - 301)),
            300
        ));
        assert!(!sw_quota_snapshot_fresh_with_ttl(&snapshot(None), 300));
    }

    #[test]
    fn bounded_output_keeps_the_newest_lines() {
        let (window, truncated) = bounded_lines("one\ntwo\nthree\nfour\n", 2);
        assert_eq!(window, "three\nfour\n");
        assert!(truncated);
    }

    #[test]
    fn readiness_rules_split_managed_and_unmanaged_agents() {
        let managed = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"done",
            "interactive_ready":true
        }}});
        assert!(managed_agent_ready(&managed));
        let pending = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"idle",
            "interactive_ready":true,
            "launch_pending":true
        }}});
        assert!(!managed_agent_ready(&pending));
        let not_interactive = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"idle"
        }}});
        assert!(!managed_agent_ready(&not_interactive));

        let unmanaged_done = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"done"
        }}});
        assert!(unmanaged_agent_ready(&unmanaged_done, "codex"));
        assert!(!unmanaged_agent_ready(&unmanaged_done, "claude"));
        let unmanaged_unknown = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"unknown"
        }}});
        assert!(!unmanaged_agent_ready(&unmanaged_unknown, "codex"));
        let unmanaged_blocked = serde_json::json!({"result":{"agent":{
            "agent":"codex",
            "agent_status":"blocked"
        }}});
        assert!(unmanaged_agent_ready(&unmanaged_blocked, "codex"));
    }

    #[test]
    fn sw_profile_validation_rejects_wrong_provider_and_path_segments() {
        assert_eq!(
            split_sw_profile("codex", "codex/backup").expect("qualified profile"),
            (true, "backup")
        );
        assert_eq!(
            split_sw_profile("codex", "backup").expect("bare profile"),
            (false, "backup")
        );
        assert!(split_sw_profile("codex", "claude/backup").is_err());
        assert!(split_sw_profile("codex", "../backup").is_err());
        assert!(split_sw_profile("codex", "backup/../other").is_err());
        assert!(split_sw_profile("codex", "backup\\other").is_err());
    }

    #[test]
    fn recovery_targets_match_managed_and_profile_backed_launch_shapes() {
        assert_eq!(
            recovered_agent_target("codex", Some("codex/work"), "cli-abcdef123456", "pane-7"),
            "pane-7"
        );
        assert_eq!(
            recovered_agent_target("codex", None, "cli-abcdef123456", "pane-7"),
            "marble-cliabcdef123"
        );
        assert_eq!(
            recovered_agent_target("shell", None, "cli-abcdef123456", "pane-7"),
            ""
        );
    }

    #[test]
    fn blocked_agent_status_waits_for_input_without_claiming_approval() {
        assert_eq!(
            agent_status_mapping("blocked"),
            ("waitingForInput", "input")
        );
        assert_eq!(agent_status_mapping("working"), ("running", "none"));
        assert_eq!(agent_status_mapping("idle"), ("waitingForInput", "input"));
    }

    fn usage_test_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "glass-cli-usage-{label}-{}-{}",
            std::process::id(),
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn codex_usage_scan_deduplicates_responses_and_normalizes_cached_input() {
        let root = usage_test_root("codex");
        let day = root.join("sessions").join("2026").join("12").join("16");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "11111111-2222-4333-8444-555555555555";
        let path = day.join(format!("rollout-2026-12-16T00-00-00-{thread}.jsonl"));
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            find_exact_usage_file("codex", &root, thread),
            Some(path.clone())
        );
        let first = r#"{"type":"token_usage_record","payload":{"response_id":"resp-1","usage":{"input_tokens":100,"cached_input_tokens":30,"cache_write_input_tokens":20,"output_tokens":10,"reasoning_output_tokens":4,"total_tokens":110}}}"#;
        let second = r#"{"type":"token_usage_record","payload":{"response_id":"resp-2","usage":{"input_tokens":50,"cached_input_tokens":0,"cache_write_input_tokens":7,"output_tokens":5,"reasoning_output_tokens":1,"total_tokens":55}}}"#;
        std::fs::write(&path, format!("{first}\n{first}\n{second}\n")).unwrap();
        let scan = CliUsageScanState {
            session_ref: thread.into(),
            path: path.clone(),
            ..CliUsageScanState::default()
        };
        let outcome = scan_usage_file("codex", &scan).expect("codex usage scan");
        assert_eq!(outcome.end_offset, std::fs::metadata(&path).unwrap().len());
        assert_eq!(outcome.delta.input_tokens, 150);
        assert_eq!(outcome.delta.cached_input_tokens, 30);
        assert_eq!(outcome.delta.output_tokens, 15);
        assert_eq!(outcome.delta.reasoning_tokens, 5);
        assert_eq!(outcome.delta.cost_micros, 0);
        assert!(outcome.codex_response_ids.contains("resp-1"));
        assert!(outcome.codex_response_ids.contains("resp-2"));
        let mut total = CliUsage::default();
        add_cli_usage(&mut total, &outcome.delta);
        assert_eq!(total.total_tokens, 165);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn claude_usage_scan_deduplicates_messages_and_adds_output_deltas() {
        let root = usage_test_root("claude");
        let project = root.join("projects").join("-tmp-workspace");
        std::fs::create_dir_all(&project).unwrap();
        let session = "claude-session-1";
        let path = project.join(format!("{session}.jsonl"));
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            find_exact_usage_file("claude", &root, session),
            Some(path.clone())
        );
        let first = r#"{"type":"assistant","uuid":"row-1","requestId":"req-1","message":{"id":"msg-1","role":"assistant","usage":{"input_tokens":10,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}}"#;
        let duplicate = r#"{"type":"assistant","uuid":"row-2","requestId":"req-1","message":{"id":"msg-1","role":"assistant","usage":{"input_tokens":10,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":7}}}"#;
        let second = r#"{"type":"assistant","uuid":"row-3","requestId":"req-2","message":{"id":"msg-2","role":"assistant","usage":{"input_tokens":5,"cache_creation_input_tokens":1,"cache_read_input_tokens":0,"output_tokens":2}}}"#;
        std::fs::write(&path, format!("{first}\n{duplicate}\n{second}\n")).unwrap();
        let scan = CliUsageScanState {
            session_ref: session.into(),
            path: path.clone(),
            ..CliUsageScanState::default()
        };
        let outcome = scan_usage_file("claude", &scan).expect("claude usage scan");
        assert_eq!(outcome.delta.input_tokens, 21);
        assert_eq!(outcome.delta.cached_input_tokens, 3);
        assert_eq!(outcome.delta.output_tokens, 9);
        assert_eq!(outcome.delta.reasoning_tokens, 0);
        assert_eq!(outcome.delta.cost_micros, 0);
        assert_eq!(outcome.claude_output_tokens.get("msg-1"), Some(&7));
        assert_eq!(outcome.claude_output_tokens.get("msg-2"), Some(&2));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn usage_scan_holds_partial_lines_and_persisted_offsets_survive_restart() {
        let root = usage_test_root("restart");
        let path = root.join("rollout-2026-12-16T00-00-00-thread-1.jsonl");
        let first = r#"{"type":"token_usage_record","payload":{"response_id":"resp-1","usage":{"input_tokens":1,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":1,"reasoning_output_tokens":0}}}"#;
        let second = r#"{"type":"token_usage_record","payload":{"response_id":"resp-2","usage":{"input_tokens":2,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":3,"reasoning_output_tokens":0}}}"#;
        let split = second.len() / 2;
        std::fs::write(&path, format!("{first}\n{}", &second[..split])).unwrap();
        let mut scan = CliUsageScanState {
            session_ref: "thread-1".into(),
            path: path.clone(),
            ..CliUsageScanState::default()
        };
        let outcome = scan_usage_file("codex", &scan).expect("first partial scan");
        assert_eq!(outcome.end_offset, first.len() as u64 + 1);
        assert_eq!(outcome.delta.input_tokens, 1);
        scan.offset = outcome.end_offset;
        scan.codex_response_ids = outcome.codex_response_ids;

        let persisted = serde_json::to_string(&scan).expect("serialize scan state");
        let mut restored: CliUsageScanState =
            serde_json::from_str(&persisted).expect("deserialize scan state");
        assert_eq!(restored.offset, first.len() as u64 + 1);
        assert!(restored.codex_response_ids.contains("resp-1"));

        std::fs::write(&path, format!("{first}\n{second}\n")).unwrap();
        let outcome = scan_usage_file("codex", &restored).expect("resumed scan");
        assert_eq!(outcome.delta.input_tokens, 2);
        assert_eq!(outcome.delta.output_tokens, 3);
        assert_eq!(outcome.end_offset, std::fs::metadata(&path).unwrap().len());
        restored.offset = outcome.end_offset;
        assert!(!restored.scanning);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn exact_usage_file_matching_never_uses_newest_or_compressed_files() {
        let root = usage_test_root("exact");
        let day = root.join("sessions").join("2026").join("12").join("16");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "thread-exact";
        let exact = day.join(format!("rollout-2026-12-16T00-00-00-{thread}.jsonl"));
        let other = day.join("rollout-2026-12-16T01-00-00-other-thread.jsonl");
        let compressed = day.join(format!("rollout-2026-12-16T02-00-00-{thread}.jsonl.zst"));
        std::fs::write(&exact, "").unwrap();
        std::fs::write(&other, "").unwrap();
        std::fs::write(&compressed, "").unwrap();
        assert_eq!(find_exact_usage_file("codex", &root, thread), Some(exact));
        assert_eq!(
            find_exact_usage_file("codex", &root, "other-thread"),
            Some(other)
        );
        assert_eq!(find_exact_usage_file("codex", &root, "missing"), None);
        let _ = std::fs::remove_dir_all(root);

        let root = usage_test_root("exact-suffixed");
        let day = root.join("sessions").join("2026").join("12").join("16");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "thread-exact";
        let suffixed = day.join(format!(
            "rollout-2026-12-16T00-00-00-{thread}_rollout-exact.jsonl"
        ));
        std::fs::write(&suffixed, "").unwrap();
        assert_eq!(
            find_exact_usage_file("codex", &root, thread),
            Some(suffixed)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn active_profile_sessions_conflict_across_normalized_profile_forms() {
        let session = CliSession {
            id: "cli-one".into(),
            marble_id: "marble".into(),
            conversation_id: None,
            task_id: None,
            cli: "codex".into(),
            model: String::new(),
            profile: Some("codex/work".into()),
            workspace: "/tmp".into(),
            pane_id: None,
            terminal_id: None,
            status: "running".into(),
            waiting_reason: "none".into(),
            error: String::new(),
            prompt_preview: String::new(),
            result: None,
            usage: CliUsage::default(),
            quota: CliQuota::default(),
            created_at: 1,
            updated_at: 1,
            finished_at: 0,
        };
        let mut inner = CliManagerInner::default();
        inner.sessions.insert(session.id.clone(), session);
        assert!(cli_profile_conflict(&inner, "codex", "work", None));
        assert!(cli_profile_conflict(&inner, "codex", "codex/work", None));
        assert!(!cli_profile_conflict(
            &inner,
            "codex",
            "work",
            Some("cli-one")
        ));
        assert!(!cli_profile_conflict(&inner, "claude", "work", None));
    }

    #[test]
    fn profile_launch_uses_profile_home_without_sw_run() {
        let profile_dir = Path::new("/tmp/sw profiles/codex backup");
        let executable = Path::new("/opt/codex/bin/codex");
        let command = profile_launch_command_for_paths(
            "codex",
            profile_dir,
            executable,
            &["--model".to_string(), "gpt-5.3-codex".to_string()],
        )
        .expect("codex launch command");
        assert_eq!(
            command,
            "env CODEX_HOME='/tmp/sw profiles/codex backup' /opt/codex/bin/codex --model gpt-5.3-codex"
        );
        assert!(!command.contains(" sw "));
        assert!(!command.contains(" run "));

        let command = profile_launch_command_for_paths(
            "claude",
            Path::new("/tmp/claude-profile"),
            Path::new("/usr/local/bin/claude"),
            &[],
        )
        .expect("claude launch command");
        assert_eq!(
            command,
            "env CLAUDE_CONFIG_DIR=/tmp/claude-profile /usr/local/bin/claude"
        );
    }

    #[test]
    fn shell_quote_is_posix_safe() {
        assert_eq!(shell_quote("plain-value"), "plain-value");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
