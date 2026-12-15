//! Background snapshot actor for the TUI.
//!
//! The research consensus (Pleiades, Mastra Code, zerostack) is that model
//! streams, tools, and workspace queries must never occupy the terminal
//! task. This module applies that rule to Glass: a worker thread owns the
//! expensive refresh pass — file listing, git status, agent history,
//! process table, test runs — and publishes immutable display snapshots
//! through a `watch` channel. The render loop reads the latest snapshot
//! without ever blocking on the workspace lock, and a latency budget keeps
//! slow git repositories from freezing key handling.

use crate::tui::state::{DebugSessionRow, DevTuiState, ProcessRow};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub struct ToolJob {
    pub id: u64,
    pub call: crate::development::ToolCall,
    pub context: crate::tools::DevelopmentToolContext,
    code_debug_stop: Option<super::code_debug::Stop>,
}

pub struct ToolJobResult {
    pub id: u64,
    pub tool: String,
    pub result: Result<serde_json::Value, String>,
}

pub struct VisualJobResult {
    pub id: u64,
    pub columns: u16,
    pub rows: u16,
    pub result: Result<serde_json::Value, String>,
}

/// Commands the UI sends to the worker.
enum ActorRequest {
    /// Recompute every snapshot field immediately.
    Refresh,
    /// Recompute only conversation tail fields (cheap, high frequency).
    RefreshConversation,
    Tool(Box<ToolJob>),
    DebugConsole {
        request: super::debug_console::Request,
        reply: Sender<Result<super::debug_console::Response, String>>,
    },
    GitSigning {
        request: super::git_signing::Request,
        reply: Sender<Result<super::git_signing::Response, String>>,
    },
    SelectiveStash {
        request: super::selective_stash::Request,
        reply: Sender<Result<super::selective_stash::Response, String>>,
    },
    GitResolve {
        request: super::git_resolve::Request,
        reply: Sender<Result<super::git_resolve::Response, String>>,
    },
    DebugWorkflows {
        request: super::debug_workflows::Request,
        reply: Sender<Result<super::debug_workflows::Response, String>>,
    },
    Coverage {
        request: super::coverage::Request,
        reply: Sender<Result<super::coverage::Response, String>>,
    },
    LanguageRoute {
        path: String,
        reply: Sender<Result<String, String>>,
    },
    CodeStructure {
        request: super::code_structure::Request,
        reply: Sender<Result<super::code_structure::Response, String>>,
    },
    TestExplorer {
        request: super::test_explorer::Request,
        reply: Sender<Result<super::test_explorer::Response, String>>,
    },
    SaveEditor {
        buffer: crate::development::EditorBuffer,
        reply: Sender<Result<crate::development::EditorBuffer, String>>,
    },
    RepositoryAssets {
        request: super::repository_assets::Request,
        reply: Sender<Result<super::repository_assets::Response, String>>,
    },
    DebugAdvanced {
        request: super::debug_advanced::Request,
        reply: Sender<Result<super::debug_advanced::Response, String>>,
    },
    CodeHierarchy {
        request: super::code_hierarchy::Request,
        reply: Sender<Result<super::code_hierarchy::Response, String>>,
    },
    CodeAssist {
        request: super::code_assist::Request,
        reply: Sender<Result<super::code_assist::Response, String>>,
    },
    DebugSettings {
        request: super::code_watches::Request,
        reply: Sender<Result<super::code_watches::Response, String>>,
    },
    InspectCodeDebug {
        stop: super::code_debug::Stop,
        query: super::code_debug::Query,
        reply: Sender<Result<super::code_debug::Inspection, String>>,
    },
    ProjectSearch(Sender<Result<super::project_search::Archives, String>>),
    CodeSearch {
        pattern: String,
        scope: String,
        regex: bool,
        reply: Sender<Result<super::code_search::SearchResults, String>>,
    },
    PreviewCodeReplacement {
        pattern: String,
        scope: String,
        regex: bool,
        replacement: String,
        reply: Sender<Result<super::code_search::ReplacementPreview, String>>,
    },
    RefactorActions {
        request: super::refactors::Request,
        reply: Sender<Result<super::problems::QuickFixes, String>>,
    },
    ProblemQuickFixes {
        diagnostic: crate::development::LanguageDiagnostic,
        reply: Sender<Result<super::problems::QuickFixes, String>>,
    },
    ApplyCodeReplacement {
        preview: Arc<super::code_search::ReplacementPreview>,
        reply: Sender<Result<usize, String>>,
    },
    GitRecovery {
        path: Option<String>,
        reply: Sender<Result<crate::git::GitRecovery, String>>,
    },
    EditGitConflict {
        edit: super::git_recovery::ConflictEdit,
        reply: Sender<Result<crate::git::GitRecovery, String>>,
    },
    GitHistory {
        tip: Option<String>,
        path: Option<String>,
        reply: Sender<Result<crate::git::GitHistory, String>>,
    },
    GitBlame {
        path: String,
        start: usize,
        reply: Sender<Result<crate::git::blame::BlameSnapshot, String>>,
    },
    GitStash {
        request: super::git_history::StashRequest,
        reply: Sender<Result<super::git_history::StashResult, String>>,
    },
    GitWorktree {
        request: super::git_worktrees::Request,
        reply: Sender<Result<super::git_worktrees::Response, String>>,
    },
    PrReview {
        request: super::pr_review::Request,
        reply: Sender<Result<super::pr_review::Response, String>>,
    },
    RepoManager {
        request: super::repository_manager::Request,
        reply: Sender<Result<super::repository_manager::Response, String>>,
    },
    GitTools {
        request: super::git_tools::Request,
        reply: Sender<Result<super::git_tools::Response, String>>,
    },
    GitSync {
        request: super::git_sync::Request,
        reply: Sender<Result<super::git_sync::Response, String>>,
    },
    GitCommitAction {
        request: super::git_actions::Request,
        reply: Sender<Result<super::git_actions::Response, String>>,
    },
    CommitReview {
        head: String,
        base: Option<String>,
        paths: Vec<String>,
        reply: Sender<Result<crate::git::GitCommitReview, String>>,
    },
    BranchComparison {
        base: String,
        target: String,
        reply: Sender<Result<crate::git::GitBranchComparison, String>>,
    },
    ComparisonSource {
        commit: String,
        path: String,
        reply: Sender<Result<String, String>>,
    },
    Screenshot {
        id: u64,
        columns: u16,
        rows: u16,
    },
    ShutDown,
}

/// One refresh pass result. Cheap to clone; the UI keeps the latest.
/// Browser supervision outcome for one pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BrowserHealth {
    #[default]
    Unknown,
    /// Connected and healthy.
    Connected,
    /// Disconnected after an explicit stop request.
    Disconnected,
    /// Was connected earlier; the endpoint stopped responding.
    Crashed {
        last_process_id: Option<u32>,
        last_revision: Option<u64>,
        last_backend: Option<String>,
    },
}

fn browser_backend_from_runtime_state(state: &serde_json::Value) -> Option<String> {
    state
        .pointer("/browserBackend")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

type BrowserIdentity = (Option<u32>, Option<u64>, Option<String>);

fn browser_health_from_runtime_state(
    state: &serde_json::Value,
    last_browser: &mut Option<BrowserIdentity>,
) -> BrowserHealth {
    let connected = state
        .pointer("/connected")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if connected {
        let process_id = state
            .pointer("/browserProcessId")
            .and_then(serde_json::Value::as_u64)
            .map(|pid| pid as u32);
        let revision = state
            .pointer("/browserRevision")
            .and_then(serde_json::Value::as_u64);
        *last_browser = Some((
            process_id,
            revision,
            browser_backend_from_runtime_state(state),
        ));
        BrowserHealth::Connected
    } else if state
        .pointer("/stoppedByRequest")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        last_browser.take();
        BrowserHealth::Disconnected
    } else if let Some(previous) = last_browser.take() {
        BrowserHealth::Crashed {
            last_process_id: previous.0,
            last_revision: previous.1,
            last_backend: previous.2,
        }
    } else {
        BrowserHealth::Unknown
    }
}

#[derive(Debug, Clone)]
pub struct AgentChrome {
    pub id: crate::AgentId,
    pub status: crate::AgentStatus,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub session_file: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DisplaySnapshot {
    pub version: u64,
    /// Highest agent event sequence folded into the conversation projection.
    pub conversation_cursor: u64,
    pub agents: String,
    /// Transient Core secret prompts; never part of AgentSnapshot or storage.
    pub pending_secret_inputs: Vec<(
        crate::AgentId,
        crate::resident_harness::ResidentSecretInputRequest,
    )>,
    /// Transient Core action approvals; never part of AgentSnapshot or storage.
    pub pending_approval_inputs: Vec<(
        crate::AgentId,
        crate::resident_harness::ResidentApprovalInputRequest,
    )>,
    /// Typed lifecycle state for each resident agent; the TUI uses this to
    /// replace optimistic "thinking" copy when a turn actually settles.
    pub agent_states: Vec<(crate::AgentId, crate::AgentStatus)>,
    pub(super) task_attention_items: Vec<super::state::AttentionItem>,
    pub thread_picker_items: Vec<super::state::ThreadPickerItem>,
    pub editor_proposals: Vec<crate::development::EditorProposal>,
    pub harnesses: String,
    pub agent_conversation: String,
    pub conversation_items: Vec<super::projection::ConversationEntry>,
    /// Conversation projections partitioned by their process-local resident agent.
    pub agent_conversations: std::collections::BTreeMap<crate::AgentId, AgentConversation>,
    /// Core-owned slash command catalogues returned by each resident session.
    pub core_command_catalogues: std::collections::BTreeMap<crate::AgentId, CoreCommandCatalogue>,
    /// Core-owned provider/model catalogues returned by each resident session.
    pub core_model_catalogues: std::collections::BTreeMap<crate::AgentId, CoreModelCatalogue>,
    /// Safe display-only fields from Core's session/describe response.
    pub core_session_settings: std::collections::BTreeMap<crate::AgentId, CoreSessionSettings>,
    pub agent_chrome: Vec<AgentChrome>,
    pub tasks: String,
    pub editor: String,
    pub lsp: String,
    pub processes: String,
    pub process_entries: Vec<ProcessRow>,
    pub git: String,
    pub git_entries: Vec<crate::git::GitStatusEntry>,
    pub git_branch: String,
    pub git_dirty: bool,
    pub git_ahead: u64,
    pub git_behind: u64,
    pub git_conflicts: Vec<String>,
    pub github: crate::github::GitHubStatus,
    pub github_review: String,
    pub tests: String,
    pub(super) run_targets: Vec<super::run_menu::RunTarget>,
    pub(super) problems: Vec<super::problems::Problem>,
    pub kernels: String,
    pub debugger: String,
    pub debug_sessions: Vec<DebugSessionRow>,
    pub(super) debug_profile_frames: Vec<(String, crate::debugger::ProfileFrame)>,
    pub(super) debug_stops: Vec<super::code_debug::Stop>,
    pub(super) saved_breakpoints: crate::debug_breakpoints::SavedBreakpoints,
    pub(super) breakpoints_read_at: Option<Instant>,
    pub(super) verified_breakpoints:
        std::collections::BTreeMap<String, crate::debugger::VerifiedBreakpoints>,
    pub replay: String,
    pub workflow: String,
    pub workspace_status: String,
    pub experiments: String,
    pub files: Vec<String>,
    pub ignored_files: Option<Vec<String>>,
    pub browser: String,
    pub root: String,
    pub project_revision: u64,
    pub generation: u64,
    pub skills_count: usize,
    pub tools_count: usize,
    /// Wall-clock duration of the pass, for the latency meter.
    pub duration: Duration,
    /// Browser supervision verdict for this pass.
    pub browser_health: BrowserHealth,
}

#[derive(Debug, Clone, Default)]
pub struct CoreCommandCatalogue {
    pub commands: Vec<serde_json::Value>,
    pub presentation_version: u16,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CoreModelCatalogue {
    pub provider: Option<String>,
    pub current_model: Option<String>,
    pub models: Vec<serde_json::Value>,
    pub error: Option<String>,
}

/// Safe, display-only subset of the selected Core session manifest.
/// Credentials, endpoints, instructions, and workspace paths are deliberately
/// excluded from the UI projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreSessionSettings {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub max_tokens: Option<u64>,
    pub image_input: Option<bool>,
    pub tool_mode: Option<String>,
    pub reasoning_budget: Option<u64>,
    pub error: Option<String>,
}

fn core_command_catalogues(
    events: &[crate::AgentEvent],
) -> std::collections::BTreeMap<crate::AgentId, CoreCommandCatalogue> {
    let mut catalogues = std::collections::BTreeMap::<crate::AgentId, CoreCommandCatalogue>::new();
    for event in events {
        if event.kind != "response"
            || event
                .payload
                .get("operation")
                .and_then(serde_json::Value::as_str)
                != Some("coreCommands")
        {
            continue;
        }
        let catalogue = catalogues.entry(event.agent_id.clone()).or_default();
        if event.payload.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            catalogue.presentation_version = event
                .payload
                .pointer("/result/commandPresentationVersion")
                .and_then(serde_json::Value::as_u64)
                .filter(|version| *version == 1)
                .unwrap_or_default() as u16;
            catalogue.commands = event
                .payload
                .pointer("/result/commands")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            catalogue.error = None;
        } else {
            catalogue.error = event
                .payload
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .or_else(|| Some("Glass Core did not return its command catalogue".into()));
        }
    }
    catalogues
}

fn core_model_catalogues(
    events: &[crate::AgentEvent],
) -> std::collections::BTreeMap<crate::AgentId, CoreModelCatalogue> {
    let mut catalogues = std::collections::BTreeMap::<crate::AgentId, CoreModelCatalogue>::new();
    for event in events {
        if event.kind != "response"
            || event
                .payload
                .get("operation")
                .and_then(serde_json::Value::as_str)
                != Some("models")
        {
            continue;
        }
        let catalogue = catalogues.entry(event.agent_id.clone()).or_default();
        if event.payload.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            let result = &event.payload["result"];
            catalogue.provider = result
                .get("provider")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            catalogue.current_model = result
                .get("currentModel")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            catalogue.models = result
                .get("models")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            catalogue.error = None;
        } else {
            catalogue.current_model = None;
            catalogue.error = event
                .payload
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .or_else(|| Some("Glass Core did not return its model catalogue".into()));
        }
    }
    catalogues
}

fn core_session_settings(
    events: &[crate::AgentEvent],
) -> std::collections::BTreeMap<crate::AgentId, CoreSessionSettings> {
    let mut settings = std::collections::BTreeMap::new();
    for event in events {
        if event.kind != "response"
            || event
                .payload
                .get("operation")
                .and_then(serde_json::Value::as_str)
                != Some("hello")
        {
            continue;
        }
        let setting = if event.payload.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
        {
            let value = &event.payload["result"];
            CoreSessionSettings {
                provider: value
                    .get("provider")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                model: value
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                max_tokens: value.get("maxTokens").and_then(serde_json::Value::as_u64),
                image_input: value.get("imageInput").and_then(serde_json::Value::as_bool),
                tool_mode: value
                    .get("toolMode")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                reasoning_budget: value
                    .get("reasoningBudget")
                    .and_then(serde_json::Value::as_u64),
                error: None,
            }
        } else {
            CoreSessionSettings {
                error: event
                    .payload
                    .pointer("/error/message")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some("Glass Core session details are unavailable".into())),
                ..Default::default()
            }
        };
        settings.insert(event.agent_id.clone(), setting);
    }
    settings
}

#[derive(Debug, Clone, Default)]
pub struct AgentConversation {
    pub text: String,
    pub items: Vec<super::projection::ConversationEntry>,
    /// Private provider reasoning shown only in the explicit reasoning view.
    pub reasoning: String,
    /// Bounded, display-safe view of Core's latest durable task graph response.
    pub core_task_graph: Option<CoreTaskGraph>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreTaskGraph {
    pub sequence: Option<u64>,
    pub tasks: Vec<CoreTaskRow>,
    pub has_more: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreTaskRow {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub parent: Option<String>,
    pub background: bool,
    pub dependency_count: usize,
    pub dependencies: Vec<String>,
}

fn bounded_task_label(value: &serde_json::Value, fallback: &str) -> String {
    value
        .as_str()
        .map(|text| {
            text.chars()
                .filter(|character| !character.is_control())
                .take(128)
                .collect::<String>()
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn core_task_graph(events: &[crate::AgentEvent]) -> Option<CoreTaskGraph> {
    let event = events.iter().rev().find(|event| {
        event.kind == "response"
            && event
                .payload
                .get("operation")
                .and_then(serde_json::Value::as_str)
                == Some("coreTaskGraph")
    })?;
    if event.payload.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let message = event
            .payload
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .map(|message| {
                message
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(192)
                    .collect()
            });
        return Some(CoreTaskGraph {
            error: message.or_else(|| Some("Core task graph request failed".into())),
            ..CoreTaskGraph::default()
        });
    }
    let result = &event.payload["result"];
    let rows = result
        .get("tasks")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .take(128)
        .map(|task| CoreTaskRow {
            id: bounded_task_label(&task["id"], "?"),
            kind: bounded_task_label(&task["kind"], "?"),
            status: bounded_task_label(&task["status"], "?"),
            parent: task["owner"].as_str().map(|parent| {
                parent
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(128)
                    .collect()
            }),
            background: task["background"].as_bool().unwrap_or(false),
            dependency_count: task["dependencyCount"]
                .as_u64()
                .map(|count| count as usize)
                .unwrap_or_else(|| task["on"].as_array().map_or(0, std::vec::Vec::len)),
            dependencies: task["on"]
                .as_array()
                .into_iter()
                .flatten()
                .take(8)
                .filter_map(|dependency| {
                    dependency
                        .as_str()
                        .or_else(|| dependency["id"].as_str())
                        .map(|id| {
                            id.chars()
                                .filter(|character| !character.is_control())
                                .take(128)
                                .collect::<String>()
                        })
                })
                .filter(|id| !id.is_empty())
                .collect(),
        })
        .collect();
    Some(CoreTaskGraph {
        sequence: result.get("sequence").and_then(serde_json::Value::as_u64),
        tasks: rows,
        has_more: result
            .get("hasMore")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        error: None,
    })
}

fn agent_conversations(
    events: &[crate::AgentEvent],
) -> std::collections::BTreeMap<crate::AgentId, AgentConversation> {
    let mut grouped = std::collections::BTreeMap::<crate::AgentId, Vec<crate::AgentEvent>>::new();
    for event in events {
        grouped
            .entry(event.agent_id.clone())
            .or_default()
            .push(event.clone());
    }
    grouped
        .into_iter()
        .map(|(id, events)| {
            let items = crate::tui::projection::conversation_entries(&events);
            let reasoning = crate::tui::projection::conversation_reasoning(&events);
            let text = if items.is_empty() {
                String::new()
            } else {
                crate::tui::projection::conversation(&events)
            };
            (
                id,
                AgentConversation {
                    text,
                    items,
                    reasoning,
                    core_task_graph: core_task_graph(&events),
                },
            )
        })
        .collect()
}

impl DisplaySnapshot {
    /// True when every projection still holds its initial empty value.
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && self.git.is_empty() && self.files.is_empty()
    }
}

/// Shared flag set by the UI when a render consumed a stale frame.
pub struct SnapshotWorker {
    handle: Option<JoinHandle<()>>,
    requests: Sender<ActorRequest>,
    snapshots: Arc<std::sync::Mutex<Option<DisplaySnapshot>>>,
    dirty: Arc<AtomicBool>,
    last_applied: Option<DisplaySnapshot>,
    /// Highest agent event sequence already folded into the conversation.
    conversation_cursor: Arc<std::sync::atomic::AtomicU64>,
    job_results: Receiver<ToolJobResult>,
    visual_results: Receiver<VisualJobResult>,
    next_job_id: u64,
    next_visual_id: u64,
    refresh_requested: Arc<AtomicBool>,
    conversation_requested: Arc<AtomicBool>,
    visual_requested: Arc<AtomicBool>,
}

impl SnapshotWorker {
    pub(super) fn refactor_actions(
        &self,
        request: super::refactors::Request,
    ) -> Result<Receiver<Result<super::problems::QuickFixes, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::RefactorActions { request, reply })
            .map_err(|_| "Refactor worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn problem_quick_fixes(
        &self,
        diagnostic: crate::development::LanguageDiagnostic,
    ) -> Result<Receiver<Result<super::problems::QuickFixes, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::ProblemQuickFixes { diagnostic, reply })
            .map_err(|_| "Snapshot worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub(super) fn repository_assets(
        &self,
        request: super::repository_assets::Request,
    ) -> Result<Receiver<Result<super::repository_assets::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::RepositoryAssets { request, reply })
            .map_err(|_| "Repository asset worker stopped".to_owned())?;
        Ok(result)
    }
    pub(super) fn debug_advanced(
        &self,
        request: super::debug_advanced::Request,
    ) -> Result<Receiver<Result<super::debug_advanced::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::DebugAdvanced { request, reply })
            .map_err(|_| "Debugger worker stopped".to_owned())?;
        Ok(result)
    }
    pub(super) fn code_hierarchy(
        &self,
        request: super::code_hierarchy::Request,
    ) -> Result<Receiver<Result<super::code_hierarchy::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::CodeHierarchy { request, reply })
            .map_err(|_| "Hierarchy worker stopped".to_owned())?;
        Ok(result)
    }
    pub(super) fn debug_console(
        &self,
        request: super::debug_console::Request,
    ) -> Result<Receiver<Result<super::debug_console::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::DebugConsole { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn git_signing(
        &self,
        request: super::git_signing::Request,
    ) -> Result<Receiver<Result<super::git_signing::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::GitSigning { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn selective_stash(
        &self,
        request: super::selective_stash::Request,
    ) -> Result<Receiver<Result<super::selective_stash::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::SelectiveStash { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn git_resolve(
        &self,
        request: super::git_resolve::Request,
    ) -> Result<Receiver<Result<super::git_resolve::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::GitResolve { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn debug_workflows(
        &self,
        request: super::debug_workflows::Request,
    ) -> Result<Receiver<Result<super::debug_workflows::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::DebugWorkflows { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn coverage(
        &self,
        request: super::coverage::Request,
    ) -> Result<Receiver<Result<super::coverage::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::Coverage { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn language_route(
        &self,
        path: String,
    ) -> Result<Receiver<Result<String, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::LanguageRoute { path, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn code_structure(
        &self,
        request: super::code_structure::Request,
    ) -> Result<Receiver<Result<super::code_structure::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::CodeStructure { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn test_explorer(
        &self,
        request: super::test_explorer::Request,
    ) -> Result<Receiver<Result<super::test_explorer::Response, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::TestExplorer { request, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn save_editor(
        &self,
        buffer: crate::development::EditorBuffer,
    ) -> Result<Receiver<Result<crate::development::EditorBuffer, String>>, String> {
        let (reply, rx) = channel();
        self.requests
            .send(ActorRequest::SaveEditor { buffer, reply })
            .map_err(|e| e.to_string())?;
        Ok(rx)
    }
    pub(super) fn code_assist(
        &self,
        request: super::code_assist::Request,
    ) -> Result<Receiver<Result<super::code_assist::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::CodeAssist { request, reply })
            .map_err(|_| "Language worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn debug_settings(
        &self,
        request: super::code_watches::Request,
    ) -> Result<Receiver<Result<super::code_watches::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::DebugSettings { request, reply })
            .map_err(|_| "Debug settings worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn inspect_code_debug(
        &self,
        stop: super::code_debug::Stop,
        query: super::code_debug::Query,
    ) -> Result<Receiver<Result<super::code_debug::Inspection, String>>, String> {
        let (reply, response) = channel();
        self.requests
            .send(ActorRequest::InspectCodeDebug { stop, query, reply })
            .map_err(|_| "Workspace worker stopped".to_owned())?;
        Ok(response)
    }

    /// Spawn the worker for one workspace. The state is only used for its
    /// shared workspace handle; the UI retains its own clone.
    pub fn spawn(state: &DevTuiState) -> Self {
        let workspace = state.workspace.clone();
        let (request_tx, request_rx) = channel::<ActorRequest>();
        let (job_result_tx, job_result_rx) = channel::<ToolJobResult>();
        let (visual_result_tx, visual_result_rx) = channel::<VisualJobResult>();
        let refresh_requested = Arc::new(AtomicBool::new(false));
        let conversation_requested = Arc::new(AtomicBool::new(false));
        let worker_refresh_requested = Arc::clone(&refresh_requested);
        let worker_conversation_requested = Arc::clone(&conversation_requested);
        let visual_requested = Arc::new(AtomicBool::new(false));
        let worker_visual_requested = Arc::clone(&visual_requested);
        let snapshots = Arc::new(std::sync::Mutex::new(None::<DisplaySnapshot>));
        let dirty = Arc::new(AtomicBool::new(true));
        let snapshot_sink = Arc::clone(&snapshots);
        let dirty_flag = Arc::clone(&dirty);
        let conversation_cursor = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let worker_cursor = Arc::clone(&conversation_cursor);
        let handle = std::thread::Builder::new()
            .name("glass-snapshot".into())
            .spawn(move || {
                worker_loop(
                    workspace,
                    request_rx,
                    job_result_tx,
                    visual_result_tx,
                    worker_refresh_requested,
                    worker_conversation_requested,
                    worker_visual_requested,
                    snapshot_sink,
                    dirty_flag,
                    worker_cursor,
                );
            })
            .expect("failed to spawn snapshot worker");
        Self {
            handle: Some(handle),
            requests: request_tx,
            snapshots,
            dirty,
            last_applied: None,
            conversation_cursor,
            job_results: job_result_rx,
            visual_results: visual_result_rx,
            next_job_id: 1,
            next_visual_id: 1,
            refresh_requested,
            conversation_requested,
            visual_requested,
        }
    }

    /// Ask for a full refresh pass.
    pub fn request_refresh(&self) {
        if !self.refresh_requested.swap(true, Ordering::AcqRel)
            && self.requests.send(ActorRequest::Refresh).is_err()
        {
            self.refresh_requested.store(false, Ordering::Release);
        }
        self.dirty.store(true, Ordering::Release);
    }

    /// Ask for a cheap conversation-tail pass.
    pub fn request_conversation(&self) {
        if !self.conversation_requested.swap(true, Ordering::AcqRel)
            && self
                .requests
                .send(ActorRequest::RefreshConversation)
                .is_err()
        {
            self.conversation_requested.store(false, Ordering::Release);
        }
    }

    /// Queue a governed tool call without occupying the terminal task.
    pub fn submit_tool(
        &mut self,
        call: crate::development::ToolCall,
        context: crate::tools::DevelopmentToolContext,
    ) -> Result<u64, String> {
        self.submit_tool_at_debug_stop(call, context, None)
    }

    pub(super) fn submit_tool_at_debug_stop(
        &mut self,
        call: crate::development::ToolCall,
        context: crate::tools::DevelopmentToolContext,
        code_debug_stop: Option<super::code_debug::Stop>,
    ) -> Result<u64, String> {
        let id = self.next_job_id;
        self.next_job_id = self.next_job_id.saturating_add(1);
        self.requests
            .send(ActorRequest::Tool(Box::new(ToolJob {
                id,
                call,
                context,
                code_debug_stop,
            })))
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(id)
    }

    pub(super) fn project_search_archives(
        &self,
    ) -> Result<Receiver<Result<super::project_search::Archives, String>>, String> {
        let (send, receive) = channel();
        self.requests
            .send(ActorRequest::ProjectSearch(send))
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(receive)
    }

    pub(super) fn submit_code_search(
        &self,
        pattern: String,
        scope: String,
        regex: bool,
    ) -> Result<Receiver<Result<super::code_search::SearchResults, String>>, String> {
        let (reply, receiver) = channel();
        self.requests
            .send(ActorRequest::CodeSearch {
                pattern,
                scope,
                regex,
                reply,
            })
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(receiver)
    }

    pub(super) fn preview_code_replacement(
        &self,
        pattern: String,
        scope: String,
        regex: bool,
        replacement: String,
    ) -> Result<Receiver<Result<super::code_search::ReplacementPreview, String>>, String> {
        let (reply, receiver) = channel();
        self.requests
            .send(ActorRequest::PreviewCodeReplacement {
                pattern,
                scope,
                regex,
                replacement,
                reply,
            })
            .map_err(|_| "Snapshot worker stopped".to_string())?;
        Ok(receiver)
    }

    pub(super) fn apply_code_replacement(
        &self,
        preview: Arc<super::code_search::ReplacementPreview>,
    ) -> Result<Receiver<Result<usize, String>>, String> {
        let (reply, receiver) = channel();
        self.requests
            .send(ActorRequest::ApplyCodeReplacement { preview, reply })
            .map_err(|_| "Snapshot worker stopped".to_string())?;
        Ok(receiver)
    }

    pub(super) fn submit_git_recovery(
        &self,
        path: Option<String>,
    ) -> Result<Receiver<Result<crate::git::GitRecovery, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitRecovery { path, reply })
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(result)
    }

    pub(super) fn submit_git_blame(
        &self,
        path: String,
        start: usize,
    ) -> Result<Receiver<Result<crate::git::blame::BlameSnapshot, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitBlame { path, start, reply })
            .map_err(|_| "Git blame worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn pr_review(
        &self,
        request: super::pr_review::Request,
    ) -> Result<Receiver<Result<super::pr_review::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::PrReview { request, reply })
            .map_err(|_| "PR review worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn repository_manager(
        &self,
        request: super::repository_manager::Request,
    ) -> Result<Receiver<Result<super::repository_manager::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::RepoManager { request, reply })
            .map_err(|_| "Repository worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn git_tools(
        &self,
        request: super::git_tools::Request,
    ) -> Result<Receiver<Result<super::git_tools::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitTools { request, reply })
            .map_err(|_| "Git maintenance worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn git_sync(
        &self,
        request: super::git_sync::Request,
    ) -> Result<Receiver<Result<super::git_sync::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitSync { request, reply })
            .map_err(|_| "Remote worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn commit_action(
        &self,
        request: super::git_actions::Request,
    ) -> Result<Receiver<Result<super::git_actions::Response, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitCommitAction { request, reply })
            .map_err(|_| "Git worker stopped".to_owned())?;
        Ok(result)
    }

    pub(super) fn edit_git_conflict(
        &self,
        edit: super::git_recovery::ConflictEdit,
    ) -> Result<Receiver<Result<crate::git::GitRecovery, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::EditGitConflict { edit, reply })
            .map_err(|_| "Git worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub(super) fn submit_git_worktree(
        &self,
        request: super::git_worktrees::Request,
    ) -> Result<Receiver<Result<super::git_worktrees::Response, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::GitWorktree { request, reply })
            .map_err(|_| "Git worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub(super) fn submit_git_stash(
        &self,
        request: super::git_history::StashRequest,
    ) -> Result<Receiver<Result<super::git_history::StashResult, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::GitStash { request, reply })
            .map_err(|_| "Git worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub(super) fn submit_git_history(
        &self,
        tip: Option<String>,
        path: Option<String>,
    ) -> Result<Receiver<Result<crate::git::GitHistory, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::GitHistory { tip, path, reply })
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(result)
    }

    pub(super) fn submit_commit_review(
        &self,
        head: String,
        base: Option<String>,
        paths: Vec<String>,
    ) -> Result<Receiver<Result<crate::git::GitCommitReview, String>>, String> {
        let (reply, result) = channel();
        self.requests
            .send(ActorRequest::CommitReview {
                head,
                base,
                paths,
                reply,
            })
            .map_err(|_| "snapshot worker stopped".to_string())?;
        Ok(result)
    }

    pub(super) fn submit_branch_comparison(
        &self,
        base: String,
        target: String,
    ) -> Result<Receiver<Result<crate::git::GitBranchComparison, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::BranchComparison {
                base,
                target,
                reply,
            })
            .map_err(|_| "snapshot worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub(super) fn submit_comparison_source(
        &self,
        commit: String,
        path: String,
    ) -> Result<Receiver<Result<String, String>>, String> {
        let (reply, receipt) = channel();
        self.requests
            .send(ActorRequest::ComparisonSource {
                commit,
                path,
                reply,
            })
            .map_err(|_| "snapshot worker stopped".to_owned())?;
        Ok(receipt)
    }

    pub fn try_job_result(&self) -> Result<Option<ToolJobResult>, String> {
        match self.job_results.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("tool worker stopped".into()),
        }
    }

    pub fn submit_screenshot(&mut self, columns: u16, rows: u16) -> Option<u64> {
        if self.visual_requested.swap(true, Ordering::AcqRel) {
            return None;
        }
        let id = self.next_visual_id;
        self.next_visual_id = self.next_visual_id.saturating_add(1);
        if self
            .requests
            .send(ActorRequest::Screenshot { id, columns, rows })
            .is_err()
        {
            self.visual_requested.store(false, Ordering::Release);
            return None;
        }
        Some(id)
    }

    pub fn try_visual_result(&self) -> Result<Option<VisualJobResult>, String> {
        match self.visual_results.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("visual worker stopped".into()),
        }
    }

    /// Take the freshest snapshot when one is newer than the last applied;
    /// `None` when current. Never blocks on the worker.
    pub fn take_pending(&mut self) -> Option<DisplaySnapshot> {
        let latest = self.snapshots.lock().ok().and_then(|slot| slot.clone())?;
        let changed = self
            .last_applied
            .as_ref()
            .is_none_or(|applied| applied.version != latest.version);
        if !changed {
            return None;
        }
        self.last_applied = Some(latest.clone());
        Some(latest)
    }

    /// True while a requested pass has not produced a snapshot yet.
    pub fn is_busy(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Highest agent event sequence already folded into the conversation.
    pub fn conversation_cursor(&self) -> u64 {
        self.conversation_cursor.load(Ordering::Acquire)
    }
}

impl Drop for SnapshotWorker {
    fn drop(&mut self) {
        let _ = self.requests.send(ActorRequest::ShutDown);
        // Always reap the worker, including an in-flight tool call. The TUI
        // declares its terminal guard after this worker, so raw mode and the
        // alternate screen are restored before this join can wait.
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    workspace: crate::SharedDevelopmentWorkspace,
    requests: Receiver<ActorRequest>,
    job_results: Sender<ToolJobResult>,
    visual_results: Sender<VisualJobResult>,
    refresh_requested: Arc<AtomicBool>,
    conversation_requested: Arc<AtomicBool>,
    visual_requested: Arc<AtomicBool>,
    snapshots: Arc<std::sync::Mutex<Option<DisplaySnapshot>>>,
    dirty: Arc<AtomicBool>,
    conversation_cursor: Arc<std::sync::atomic::AtomicU64>,
) {
    // GitHub review probes are cached independently of cheap local snapshots;
    // this keeps the render loop local while still refreshing remote state.
    let mut github_review = crate::github::GitHubReviewCache::default();
    let mut seeded = false;
    let mut conversation_events = Vec::new();
    let mut conversation_tail = String::new();
    let mut github_probe = crate::github::GitHubProbeCache::default();
    let mut last_browser: Option<(Option<u32>, Option<u64>, Option<String>)> = None;
    let mut snapshot_version = 0u64;
    loop {
        let request = if seeded {
            match requests.recv_timeout(Duration::from_millis(250)) {
                Ok(request) => request,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => ActorRequest::Refresh,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match requests.recv() {
                Ok(request) => request,
                Err(_) => break,
            }
        };
        match request {
            ActorRequest::ShutDown => break,
            ActorRequest::Screenshot { id, columns, rows } => {
                visual_requested.store(false, Ordering::Release);
                let result = workspace
                    .lock()
                    .and_then(|locked| locked.browser().screenshot())
                    .map_err(|error| error.to_string());
                let _ = visual_results.send(VisualJobResult {
                    id,
                    columns,
                    rows,
                    result,
                });
            }
            ActorRequest::Tool(job) => {
                let tool = job.call.name.clone();
                let result = (|| {
                    let mut locked = workspace.lock().map_err(|error| error.to_string())?;
                    if let Some(stop) = &job.code_debug_stop {
                        stopped_profile(&mut locked, stop)?;
                    }
                    locked
                        .execute_tool(&job.call, &job.context)
                        .map_err(|error| error.to_string())
                })();
                let _ = job_results.send(ToolJobResult {
                    id: job.id,
                    tool,
                    result,
                });
            }
            ActorRequest::RepositoryAssets { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::repository_assets::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::DebugAdvanced { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::debug_advanced::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::CodeHierarchy { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::code_hierarchy::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::DebugConsole { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::debug_console::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitSigning { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::git_signing::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::SelectiveStash { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::selective_stash::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitResolve { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::git_resolve::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::DebugWorkflows { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::debug_workflows::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::Coverage { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::coverage::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::LanguageRoute { path, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| {
                        if ws.customization().config().lsp.is_empty()
                            && ws.language().names().next().is_none()
                        {
                            Ok(String::new())
                        } else {
                            crate::language_routes::resolve(&mut ws, &path)
                        }
                    });
                let _ = reply.send(result);
            }
            ActorRequest::CodeStructure { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::code_structure::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::TestExplorer { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::test_explorer::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::SaveEditor { buffer, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| crate::editor_save::save(&mut ws, &buffer));
                let _ = reply.send(result);
            }
            ActorRequest::CodeAssist { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut ws| super::code_assist::execute(&mut ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::DebugSettings { request, reply } => {
                let result =
                    workspace
                        .lock()
                        .map_err(|e| e.to_string())
                        .and_then(|mut workspace| {
                            super::code_watches::execute(&mut workspace, request)
                        });
                let _ = reply.send(result);
            }
            ActorRequest::InspectCodeDebug { stop, query, reply } => {
                let result = (|| {
                    let mut locked = workspace.lock().map_err(|error| error.to_string())?;
                    let debugger = stopped_profile(&mut locked, &stop)?;
                    let (stack, locals, watches) = match query {
                        super::code_debug::Query::Stack(frame, expressions) => {
                            let stack = debugger
                                .editor_stack(stop.event.thread_id)
                                .map_err(|error| error.to_string())?;
                            let frame =
                                frame.or_else(|| stack["stackFrames"].get(0)?["id"].as_i64());
                            let locals = frame.map_or_else(
                                || Ok(serde_json::json!({"variables":[]})),
                                |frame| {
                                    debugger
                                        .editor_locals(frame)
                                        .map_err(|error| error.to_string())
                                },
                            );
                            let mut watches = Vec::new();
                            for expression in expressions.into_iter().take(16) {
                                let value = debugger
                                    .evaluate(&expression, frame, "watch")
                                    .map(|value| {
                                        value["result"]
                                            .as_str()
                                            .unwrap_or("No value reported")
                                            .chars()
                                            .filter(|c| !c.is_control())
                                            .take(4096)
                                            .collect()
                                    })
                                    .map_err(|error| {
                                        let text = match error {
                                            crate::debugger::DebugError::Adapter(detail) => detail
                                                .strip_prefix("evaluate: ")
                                                .unwrap_or(&detail)
                                                .to_owned(),
                                            other => other.to_string(),
                                        };
                                        text.chars().filter(|c| !c.is_control()).take(512).collect()
                                    });
                                debugger
                                    .profile_frame()
                                    .map_err(|error| error.to_string())?;
                                if debugger.profile_stop() != Some(stop.event) {
                                    return Err(
                                        "Stopped thread changed during watch evaluation".into()
                                    );
                                }
                                watches.push(super::code_debug::WatchValue { expression, value });
                            }
                            (Some(stack), locals, Some(watches))
                        }
                        super::code_debug::Query::Children(reference) => (
                            None,
                            debugger
                                .editor_variables(reference)
                                .map_err(|error| error.to_string()),
                            None,
                        ),
                    };
                    stopped_profile(&mut locked, &stop)?;
                    Ok(super::code_debug::Inspection {
                        stack,
                        locals,
                        watches,
                    })
                })();
                let _ = reply.send(result);
            }
            ActorRequest::ProjectSearch(reply) => {
                let sources = workspace
                    .lock()
                    .and_then(|mut workspace| workspace.agents().project_search_journals());
                let _ = reply.send(
                    sources
                        .map(super::project_search::read_archives)
                        .map_err(|error| error.to_string()),
                );
            }
            ActorRequest::CodeSearch {
                pattern,
                scope,
                regex,
                reply,
            } => {
                let call = crate::development::ToolCall {
                    id: "code-search".into(),
                    name: "glass.file.grep".into(),
                    arguments: serde_json::json!({
                        "path":scope,
                        "regex":regex,
                        "ignoreCase":true,
                        "context":3,
                        "limit":100
                    }),
                };
                let result = workspace
                    .lock()
                    .and_then(|mut workspace| {
                        crate::development::agent::grep_tool_files(
                            workspace.project_mut(),
                            &call,
                            &pattern,
                            true,
                        )
                    })
                    .map_err(|error| error.to_string())
                    .and_then(|value| {
                        serde_json::from_value(value).map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::PreviewCodeReplacement {
                pattern,
                scope,
                regex,
                replacement,
                reply,
            } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|mut locked| {
                        super::code_search::preview_replacement(
                            locked.project_mut(),
                            &pattern,
                            &scope,
                            regex,
                            &replacement,
                        )
                    });
                let _ = reply.send(result);
            }
            ActorRequest::ApplyCodeReplacement { preview, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|mut locked| {
                        let count = super::code_search::apply_replacement(locked.project_mut(), &preview)?;
                        if let Some(plan) = &preview.resource {
                            let mut retired = std::collections::BTreeSet::new();
                            for node in &plan.nodes {
                                if node.content.is_none() {
                                    retired.insert(node.path.clone());
                                }
                                if let Some(origin) = &node.origin && origin != &node.path {
                                    retired.insert(origin.clone());
                                }
                            }
                            let names: Vec<_> = locked.language().names().map(str::to_owned).collect();
                            for name in names {
                                if let Ok(client) = locked.language().client_mut(&name) {
                                    for path in &retired {
                                        if let Err(error) = client.retire_editor_document(path) {
                                            tracing::warn!(%error, "file refactor committed but LSP close failed");
                                        }
                                    }
                                    for node in &plan.nodes {
                                        if let Some(content) = &node.content && let Err(error) = client.sync_document_with_content(&node.path, content) {
                                            tracing::warn!(%error, "file refactor committed but LSP refresh failed");
                                        }
                                    }
                                }
                            }
                        }
                        Ok(count)
                    });
                let _ = reply.send(result);
            }
            ActorRequest::GitRecovery { path, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| {
                        super::git_recovery::read_recovery(&workspace, path.as_deref())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::EditGitConflict { edit, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|mut workspace| {
                        super::git_recovery::apply_choice(&mut workspace, edit)
                    });
                let _ = reply.send(result);
            }
            ActorRequest::GitWorktree { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| {
                        let git = workspace.git().ok_or("Git repository unavailable")?;
                        super::git_worktrees::execute(git, request)
                    });
                let _ = reply.send(result);
            }
            ActorRequest::PrReview { request, reply } => {
                let root = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .map(|ws| ws.project().root().to_path_buf());
                let result = root.and_then(|root| super::pr_review::execute(&root, request));
                let _ = reply.send(result);
            }
            ActorRequest::RepoManager { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|ws| super::repository_manager::execute(&ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitTools { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|ws| super::git_tools::execute(&ws, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitSync { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| super::git_sync::execute(&workspace, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitCommitAction { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| super::git_actions::execute(&workspace, request));
                let _ = reply.send(result);
            }
            ActorRequest::GitStash { request, reply } => {
                use super::git_history::{StashRequest, StashResult};
                let result = (|| {
                    let locked = workspace.lock().map_err(|error| error.to_string())?;
                    let git = locked.git().cloned().ok_or("Git repository unavailable")?;
                    let mutation =
                        matches!(request, StashRequest::Apply(_) | StashRequest::Create(_));
                    if mutation && locked.project().buffers().any(|buffer| buffer.dirty) {
                        return Err(
                            "Save or discard unsaved Code buffers before changing stashes".into(),
                        );
                    }
                    if !mutation {
                        drop(locked);
                    }
                    match request {
                        StashRequest::List => git.stash_entries().map(StashResult::List),
                        StashRequest::Diff(id) => git.stash_diff(&id).map(StashResult::Diff),
                        StashRequest::Apply(id) => git
                            .apply_stash(&id)
                            .map(|()| StashResult::Changed("Stash applied and kept in the list")),
                        StashRequest::Create(untracked) => {
                            git.stash_workspace_changes(untracked).map(|()| {
                                StashResult::Changed("Stash creation finished · list refreshed")
                            })
                        }
                    }
                    .map_err(|error| error.to_string())
                })();
                let _ = reply.send(result);
            }
            ActorRequest::GitHistory { tip, path, reply } => {
                let result = workspace
                    .lock()
                    .map(|locked| locked.git().cloned())
                    .map_err(|error| error.to_string())
                    .and_then(|git| git.ok_or_else(|| "Git repository unavailable".into()))
                    .and_then(|git| {
                        git.history(tip.as_deref(), path.as_deref())
                            .map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::GitBlame { path, start, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|error| error.to_string())
                    .and_then(|workspace| {
                        let git = workspace
                            .git()
                            .cloned()
                            .ok_or("Git repository unavailable")?;
                        let content = workspace
                            .project()
                            .buffer_or_file_content(&path)
                            .map_err(|error| error.to_string())?;
                        Ok((git, content))
                    })
                    .and_then(|(git, content)| {
                        git.blame_snapshot(&path, content, start)
                            .map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::CommitReview {
                head,
                base,
                paths,
                reply,
            } => {
                let result = workspace
                    .lock()
                    .map(|locked| locked.git().cloned())
                    .map_err(|error| error.to_string())
                    .and_then(|git| git.ok_or_else(|| "Git repository unavailable".into()))
                    .and_then(|git| {
                        match base {
                            Some(base) if paths.is_empty() => {
                                git.compare_history_tips(&base, &head)
                            }
                            Some(base) => git.compare_history_paths(&base, &head, &paths),
                            None => git.commit_review(&head),
                        }
                        .map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::BranchComparison {
                base,
                target,
                reply,
            } => {
                let result = workspace
                    .lock()
                    .map(|locked| locked.git().cloned())
                    .map_err(|error| error.to_string())
                    .and_then(|git| git.ok_or_else(|| "Git repository unavailable".into()))
                    .and_then(|git| {
                        git.branch_comparison(&base, &target)
                            .map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::ComparisonSource {
                commit,
                path,
                reply,
            } => {
                let result = workspace
                    .lock()
                    .map(|locked| locked.git().cloned())
                    .map_err(|error| error.to_string())
                    .and_then(|git| git.ok_or_else(|| "Git repository unavailable".into()))
                    .and_then(|git| {
                        git.comparison_source(&commit, &path)
                            .map_err(|error| error.to_string())
                    });
                let _ = reply.send(result);
            }
            ActorRequest::RefactorActions { request, reply } => {
                let result = workspace
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|mut workspace| super::refactors::execute(&mut workspace, request));
                let _ = reply.send(result);
            }
            ActorRequest::ProblemQuickFixes { diagnostic, reply } => {
                let result =
                    workspace
                        .lock()
                        .map_err(|err| err.to_string())
                        .and_then(|mut workspace| {
                            super::problems::diagnostic_fixes(&mut workspace, &diagnostic)
                        });
                let _ = reply.send(result);
            }
            ActorRequest::RefreshConversation => {
                conversation_requested.store(false, Ordering::Release);
                // Cheap fast path: fold only new events, then re-render the
                // bounded event history so streaming deltas coalesce.
                let Ok(mut locked) = workspace.lock() else {
                    continue;
                };
                let cursor = conversation_cursor.load(Ordering::Acquire);
                if let Ok(events) = locked.agents().history(cursor)
                    && !events.is_empty()
                {
                    let highest = events
                        .iter()
                        .map(|event| event.sequence)
                        .max()
                        .unwrap_or(cursor);
                    conversation_events.extend(events);
                    let items = crate::tui::projection::conversation_entries(&conversation_events);
                    let by_agent = agent_conversations(&conversation_events);
                    conversation_tail = if items.is_empty() {
                        "No conversation yet. Press Enter or start typing to compose a message."
                            .into()
                    } else {
                        crate::tui::projection::conversation(&conversation_events)
                    };
                    conversation_cursor.store(highest, Ordering::Release);
                    if let Ok(mut slot) = snapshots.lock()
                        && let Some(snapshot) = slot.as_mut()
                    {
                        snapshot.conversation_items = items;
                        snapshot.agent_conversations = by_agent;
                        snapshot.core_command_catalogues =
                            core_command_catalogues(&conversation_events);
                        snapshot.core_model_catalogues =
                            core_model_catalogues(&conversation_events);
                        snapshot.core_session_settings =
                            core_session_settings(&conversation_events);
                        snapshot.conversation_cursor = highest;
                    }
                }
                if let Ok(mut slot) = snapshots.lock()
                    && let Some(snapshot) = slot.as_mut()
                {
                    snapshot_version = snapshot_version.saturating_add(1);
                    snapshot.version = snapshot_version;
                    snapshot.agent_conversation = conversation_tail.clone();
                }
                dirty.store(false, Ordering::Release);
            }
            ActorRequest::Refresh => {
                // Coalesce requests throughout the pass, including timer-driven passes.
                // Clearing this before compute queues back-to-back snapshots and can
                // starve editor operations waiting for the workspace between passes.
                refresh_requested.store(true, Ordering::Release);
                let started = Instant::now();
                let mut snapshot = compute_snapshot(
                    &workspace,
                    &mut seeded,
                    &mut github_probe,
                    &mut github_review,
                );
                snapshot_version = snapshot_version.saturating_add(1);
                snapshot.version = snapshot_version;
                snapshot.duration = started.elapsed();
                // Supervise the browser endpoint between passes.
                let state = workspace
                    .lock()
                    .ok()
                    .and_then(|locked| locked.browser().state().ok());
                match state {
                    Some(state) => {
                        snapshot.browser_health =
                            browser_health_from_runtime_state(&state, &mut last_browser);
                    }
                    None => {
                        if let Some(previous) = last_browser.take() {
                            snapshot.browser_health = BrowserHealth::Crashed {
                                last_process_id: previous.0,
                                last_revision: previous.1,
                                last_backend: previous.2,
                            };
                        }
                    }
                }
                if let Ok(latest) = workspace
                    .lock()
                    .and_then(|mut locked| locked.agents().history(0))
                {
                    conversation_events = latest;
                    let items = crate::tui::projection::conversation_entries(&conversation_events);
                    let by_agent = agent_conversations(&conversation_events);
                    conversation_tail = if items.is_empty() {
                        "No conversation yet. Press Enter or start typing to compose a message."
                            .into()
                    } else {
                        crate::tui::projection::conversation(&conversation_events)
                    };
                    snapshot.conversation_items = items;
                    snapshot.agent_conversations = by_agent;
                    snapshot.core_command_catalogues =
                        core_command_catalogues(&conversation_events);
                    snapshot.core_model_catalogues = core_model_catalogues(&conversation_events);
                    snapshot.core_session_settings = core_session_settings(&conversation_events);
                    let highest = conversation_events
                        .iter()
                        .map(|event| event.sequence)
                        .max()
                        .unwrap_or_default();
                    conversation_cursor.store(highest, Ordering::Release);
                }
                snapshot.conversation_cursor = conversation_cursor.load(Ordering::Acquire);
                snapshot.agent_conversation = conversation_tail.clone();
                if let Ok(mut slot) = snapshots.lock() {
                    *slot = Some(snapshot);
                }
                dirty.store(false, Ordering::Release);
                refresh_requested.store(false, Ordering::Release);
            }
        }
    }
}

/// One full snapshot pass. Mirrors DevTuiState::refresh but never touches
/// UI-only fields (selection, scroll, status).
fn stopped_profile<'a>(
    workspace: &'a mut crate::workspace::DevelopmentWorkspace,
    stop: &super::code_debug::Stop,
) -> Result<&'a mut crate::debugger::DebuggerSession, String> {
    let debugger = workspace
        .debugger_mut(&stop.session)
        .map_err(|error| error.to_string())?;
    debugger
        .profile_frame()
        .map_err(|error| error.to_string())?;
    if debugger.adapter_pid() == stop.pid && debugger.profile_stop() == Some(stop.event) {
        Ok(debugger)
    } else {
        Err("Stopped thread changed · choose the action again".into())
    }
}

fn compute_snapshot(
    workspace: &crate::SharedDevelopmentWorkspace,
    seeded: &mut bool,
    github_probe: &mut crate::github::GitHubProbeCache,
    github_review: &mut crate::github::GitHubReviewCache,
) -> DisplaySnapshot {
    let mut snapshot = DisplaySnapshot::default();
    let Ok(mut locked) = workspace.lock() else {
        snapshot.git = "Workspace lock failed".into();
        return snapshot;
    };
    *seeded = true;
    let (files, ignored) = super::file_browser::read(&locked);
    snapshot.files = files;
    snapshot.ignored_files = Some(ignored);
    snapshot.harnesses = crate::harness::summary();
    let agent_snapshots = locked.agents().list();
    snapshot.pending_secret_inputs = locked.agents().pending_secret_inputs().unwrap_or_default();
    snapshot.pending_approval_inputs = locked
        .agents()
        .pending_approval_inputs()
        .unwrap_or_default();
    let task_snapshots = locked.tasks();
    let picker_tasks = task_snapshots
        .as_ref()
        .map(Vec::as_slice)
        .unwrap_or_default();
    snapshot.task_attention_items = super::state::project_task_attention(picker_tasks);
    snapshot.editor_proposals = locked.project().editor_proposals();
    snapshot.agent_states = agent_snapshots
        .as_ref()
        .map(|agents| {
            agents
                .iter()
                .map(|agent| (agent.id.clone(), agent.status))
                .collect()
        })
        .unwrap_or_default();
    snapshot.thread_picker_items = agent_snapshots
        .as_ref()
        .map(|agents| super::state::project_thread_picker_items(agents, picker_tasks))
        .unwrap_or_default();
    snapshot.agent_chrome = agent_snapshots
        .as_ref()
        .map(|agents| {
            agents
                .iter()
                .map(|agent| AgentChrome {
                    id: agent.id.clone(),
                    status: agent.status,
                    model: agent.model.clone(),
                    thinking: agent.thinking.clone(),
                    session_file: agent.session_file.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    snapshot.agents = match agent_snapshots {
        Ok(agents) if agents.is_empty() => "No Glass workspace agents. Core conversations appear in the Agent workspace.".into(),
        Ok(agents) => agents
            .iter()
            .map(|agent| {
                format!(
                    "{}  {}  {} · {}\n  target {} · model {} · thinking {} · events {} · dropped {}{}\n  evidence {}",
                    agent.id.as_str(),
                    agent.status.label(),
                    agent.role,
                    agent.task,
                    agent.worktree.display(),
                    agent.model.as_deref().unwrap_or("default"),
                    agent.thinking.as_deref().unwrap_or("default"),
                    agent.event_count,
                    agent.dropped_event_count,
                    agent
                        .last_error
                        .as_deref()
                        .map(|error| format!(" · {error}"))
                        .unwrap_or_default(),
                    agent
                        .evidence
                        .iter()
                        .rev()
                        .take(3)
                        .map(|evidence| evidence.to_string())
                        .collect::<Vec<_>>()
                        .join(" · ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Err(error) => format!("Agent registry failed: {error}"),
    };
    snapshot.agent_conversation = match locked.agents().history(0) {
        Ok(events) if events.is_empty() => {
            snapshot.conversation_items.clear();
            snapshot.agent_conversations.clear();
            snapshot.core_command_catalogues.clear();
            snapshot.core_model_catalogues.clear();
            snapshot.core_session_settings.clear();
            "No conversation yet. Press Enter or start typing to compose a message.".into()
        }
        Ok(events) => {
            snapshot.conversation_items = crate::tui::projection::conversation_entries(&events);
            snapshot.agent_conversations = agent_conversations(&events);
            snapshot.core_command_catalogues = core_command_catalogues(&events);
            snapshot.core_model_catalogues = core_model_catalogues(&events);
            snapshot.core_session_settings = core_session_settings(&events);
            crate::tui::projection::conversation(&events)
        }
        Err(error) => format!("Conversation unavailable: {error}"),
    };
    let core_threads = snapshot
        .thread_picker_items
        .iter()
        .map(|thread| {
            let title = thread
                .title
                .chars()
                .filter(|character| !character.is_control())
                .take(120)
                .collect::<String>();
            format!(
                "CORE · {} · {} · {}",
                thread.status,
                title,
                thread.agent_id.as_str()
            )
        })
        .collect::<Vec<_>>();
    let workspace_tasks = match task_snapshots {
        Ok(tasks) if tasks.is_empty() => String::new(),
        Ok(tasks) => tasks
            .iter()
            .map(|task| {
                let glyph = match task.state {
                    crate::TaskState::Succeeded => "✓",
                    crate::TaskState::Failed | crate::TaskState::Cancelled => "×",
                    crate::TaskState::Blocked => "!",
                    crate::TaskState::Running | crate::TaskState::Verifying => "●",
                    _ => "○",
                };
                let worktree = task.managed_worktree.as_ref().map_or_else(String::new, |receipt| {
                    format!("\n  worktree {} · {}\n  {}", receipt.state.label(), receipt.branch(), task.worktree.display())
                });
                let error = task.last_error.as_ref().map_or_else(String::new, |error| format!("\n  {error}"));
                format!(
                    "{glyph} {}  {}  {}{worktree}{error}\n  goal {}\n  agent {} · attempt {} · model {} · thinking {}\n  depends {}\n  verification {}\n  evidence {}",
                    task.id.as_str(),
                    task.state.label(),
                    task.title,
                    task.goal,
                    task.assigned_agent
                        .as_ref()
                        .map(|agent| agent.as_str())
                        .unwrap_or("unassigned"),
                    task.attempt,
                    task.model.as_deref().unwrap_or("default"),
                    task.thinking.as_deref().unwrap_or("default"),
                    task.dependencies
                        .iter()
                        .map(|dependency| dependency.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    serde_json::to_string(&task.verification).unwrap_or_default(),
                    task.evidence
                        .iter()
                        .rev()
                        .take(3)
                        .map(|evidence| {
                            format!(
                                "{}={}",
                                evidence.kind,
                                evidence
                                    .passed
                                    .map_or("?".to_string(), |passed| passed.to_string())
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" · ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Err(error) => format!("Workspace task flows unavailable · {error}"),
    };
    let mut task_sections = Vec::new();
    if !core_threads.is_empty() {
        task_sections.push(format!("CORE CONVERSATIONS\n{}", core_threads.join("\n")));
    }
    if !workspace_tasks.is_empty() {
        task_sections.push(format!("GLASS WORKSPACE FLOWS\n{workspace_tasks}"));
    }
    snapshot.tasks = if task_sections.is_empty() {
        "No Core conversations yet. Type a message in Agent to start one.".into()
    } else {
        task_sections.join("\n\n")
    };
    match locked.project_mut().processes().list_checked() {
        Ok(items) => {
            snapshot.process_entries = items.iter().map(ProcessRow::from_snapshot).collect();
            snapshot.processes = if items.is_empty() {
                "No managed terminals. Start the detected development command from More.".into()
            } else {
                items
                    .into_iter()
                    .map(|item| {
                        format!(
                            "{} {} · health {} · pid {} · {}\n  {}",
                            if matches!(item.health, crate::development::ProcessHealth::Healthy) {
                                "●"
                            } else {
                                "○"
                            },
                            item.name,
                            item.health.label(),
                            item.pid.map_or_else(|| "—".into(), |pid| pid.to_string()),
                            if item.pty { "PTY" } else { "pipes" },
                            item.detected_urls
                                .first()
                                .map_or(item.command.as_str(), String::as_str),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            };
        }
        Err(error) => {
            snapshot.process_entries.clear();
            snapshot.processes = format!("Process state failed: {error}");
        }
    }
    snapshot.lsp = {
        let language = locked.language();
        let servers = language.names().collect::<Vec<_>>();
        let event_count = language.events(0).len();
        if servers.is_empty() {
            "No language server active · diagnostics unavailable".into()
        } else {
            format!("● {} · {} recent events", servers.join(" · "), event_count)
        }
    };
    let _ = locked.tests_mut().poll();
    let test_runs = locked.tests().results().rev().take(32).collect::<Vec<_>>();
    use super::run_menu::RunTarget;
    let config = locked.customization().config();
    snapshot.run_targets.clear();
    snapshot.problems = super::problems::project_problems(
        locked.project().root(),
        locked.project().diagnostics(),
        &test_runs,
    );
    if let Some((suite, filter)) = snapshot.problems.iter().find_map(|problem| {
        problem
            .suite
            .as_ref()
            .map(|suite| (suite, &problem.test_filter))
    }) {
        snapshot.run_targets.push(RunTarget::Tests {
            suite: suite.clone(),
            filter: filter.clone(),
            rerun: true,
            supports_filter: None,
        });
    }
    snapshot
        .run_targets
        .extend(locked.tests().suites().map(|suite| RunTarget::Tests {
            suite: suite.id.clone(),
            filter: None,
            rerun: false,
            supports_filter: crate::testing::supports_cursor(suite).then_some(suite.framework),
        }));
    snapshot.run_targets.extend(
        config
            .commands
            .keys()
            .take(64)
            .cloned()
            .map(RunTarget::Command),
    );
    snapshot.run_targets.extend(
        config
            .dap
            .iter()
            .filter(|(_, adapter)| adapter.launch.is_some())
            .take(64)
            .map(|(name, _)| RunTarget::Debug(name.clone())),
    );
    snapshot.tests = if test_runs.is_empty() {
        "No test runs".into()
    } else {
        test_runs
            .iter()
            .map(|run| {
                format!(
                    "{} {} · {} · {} ms · {} cases",
                    if run.exit_code == Some(0) {
                        "✓"
                    } else {
                        "×"
                    },
                    run.suite_id,
                    run.state.label(),
                    run.duration_ms.unwrap_or_default(),
                    run.cases.len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let kernels = locked.kernels().snapshots().cloned().collect::<Vec<_>>();
    snapshot.kernels = if kernels.is_empty() {
        "No persistent kernels".into()
    } else {
        kernels
            .iter()
            .map(|kernel| {
                format!(
                    "{} {} · {} · {} executions · rev {}",
                    if matches!(kernel.state, crate::kernels::KernelState::Ready) {
                        "●"
                    } else {
                        "○"
                    },
                    kernel.name,
                    kernel.kind.label(),
                    kernel.executions,
                    kernel.workspace_revision
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let debugger_names = locked
        .debugger_names()
        .map(str::to_string)
        .collect::<Vec<_>>();
    snapshot.debug_profile_frames.clear();
    snapshot.saved_breakpoints = locked.project().saved_breakpoints().unwrap_or_default();
    snapshot.breakpoints_read_at = Some(Instant::now());
    let debug_rows = debugger_names
        .iter()
        .filter_map(|name| {
            let debugger = locked.debugger_mut(name).ok()?;
            if let Ok(Some(frame)) = debugger.profile_frame() {
                snapshot.debug_profile_frames.push((name.clone(), frame));
            }
            if let Some(event) = debugger.profile_stop() {
                snapshot.debug_stops.push(super::code_debug::Stop {
                    session: name.clone(),
                    pid: debugger.adapter_pid(),
                    event,
                });
            }
            let verified = debugger.verified_breakpoints();
            if !verified.is_empty() {
                snapshot.verified_breakpoints.insert(name.clone(), verified);
            }
            debugger.snapshot().ok().map(|value| (name.clone(), value))
        })
        .collect::<Vec<_>>();
    snapshot.debug_sessions = debug_rows
        .iter()
        .map(|(name, value)| DebugSessionRow {
            name: name.clone(),
            state: value.state,
            pid: value.adapter_process_id,
            breakpoints: value.breakpoints.values().map(Vec::len).sum::<usize>(),
            watches: value.watches.len(),
        })
        .collect();
    snapshot.debugger = if debug_rows.is_empty() {
        "No debugger sessions. Ctrl-K opens Debug actions.".into()
    } else {
        debug_rows
            .iter()
            .map(|(name, value)| {
                format!(
                    "● {} · {} · pid {} · {} breakpoints · {} watches · {} threads/processes",
                    name,
                    value.state.label(),
                    value.adapter_process_id,
                    value.breakpoints.values().map(Vec::len).sum::<usize>(),
                    value.watches.len(),
                    value.debuggee_processes.len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    snapshot.replay = locked
        .intelligence()
        .replay(0, 128)
        .map(|events| {
            if events.is_empty() {
                "No observable replay events".into()
            } else {
                events
                    .iter()
                    .rev()
                    .take(24)
                    .rev()
                    .map(|event| {
                        format!(
                            "{} {} · {} · {} · rev {}",
                            event.sequence,
                            event.actor,
                            event.subsystem,
                            event.kind,
                            event.workspace_revision
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        })
        .unwrap_or_else(|error| format!("Replay failed: {error}"));
    snapshot.workflow = locked
        .browser()
        .list_workflows()
        .map(|value| crate::tui::projection::workflow(Some(&value)))
        .unwrap_or_else(|error| format!("Workflow state failed: {error}"));
    snapshot.browser = locked
        .browser()
        .state()
        .map(|value| {
            let connected = value
                .get("connected")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let policy = value
                .get("policyPreset")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("development");
            let revision = value
                .get("browserRevision")
                .and_then(serde_json::Value::as_u64)
                .map_or_else(|| "—".into(), |value| value.to_string());
            if connected {
                format!("● connected · policy {policy} · revision {revision}")
            } else {
                format!("○ detached · policy {policy} · browser start required")
            }
        })
        .unwrap_or_else(|error| format!("Browser state failed: {error}"));
    let git = git_projection(&mut locked);
    snapshot.git = git.text;
    snapshot.git_entries = git.entries;
    snapshot.git_branch = git.branch;
    snapshot.git_dirty = git.dirty;
    snapshot.git_ahead = git.ahead;
    snapshot.git_behind = git.behind;
    snapshot.git_conflicts = git.conflicts;
    snapshot.workspace_status = workspace_status_projection(&mut locked);
    let root = locked.root().to_path_buf();
    snapshot.root = root.display().to_string();
    snapshot.project_revision = locked.project().revision();
    snapshot.generation = locked.generation();
    snapshot.skills_count = locked.customization().skills().count();
    snapshot.tools_count = locked.customization().config().tools.len();
    drop(locked);
    snapshot.github = github_probe.probe(&root);
    snapshot.github_review = github_review.review(&root).display();
    snapshot
}

struct GitProjection {
    text: String,
    entries: Vec<crate::git::GitStatusEntry>,
    branch: String,
    dirty: bool,
    ahead: u64,
    behind: u64,
    conflicts: Vec<String>,
}

fn git_projection(workspace: &mut crate::DevelopmentWorkspace) -> GitProjection {
    workspace
        .git()
        .map(|git| match git.status() {
            Ok(status) => {
                let entries = status.sorted_entries();
                let header = format!(
                    "branch {} · ↑{} ↓{} · upstream {}",
                    status.branch.as_deref().unwrap_or("detached"),
                    status.ahead,
                    status.behind,
                    status.upstream.as_deref().unwrap_or("none")
                );
                let lines = entries
                    .iter()
                    .map(|entry| {
                        format!(
                            "{}{} {}{}",
                            if entry.untracked { "?" } else { "●" },
                            if status.conflicts.contains(&entry.path) {
                                "!"
                            } else {
                                " "
                            },
                            entry.index_status,
                            entry.path
                        )
                    })
                    .collect::<Vec<_>>();
                let text = if lines.is_empty() {
                    format!("{header}\n✓ working tree clean")
                } else {
                    format!("{header}\n{}", lines.join("\n"))
                };
                GitProjection {
                    text,
                    entries,
                    branch: status.branch.unwrap_or_else(|| "detached".into()),
                    dirty: !status.conflicts.is_empty()
                        || status.ahead > 0
                        || status.behind > 0
                        || status.entries.iter().any(|entry| {
                            entry.untracked
                                || entry.index_status != ' '
                                || entry.worktree_status != ' '
                        }),
                    ahead: status.ahead,
                    behind: status.behind,
                    conflicts: status.conflicts,
                }
            }
            Err(error) => GitProjection {
                text: format!("Git state failed: {error}"),
                entries: Vec::new(),
                branch: String::new(),
                dirty: false,
                ahead: 0,
                behind: 0,
                conflicts: Vec::new(),
            },
        })
        .unwrap_or(GitProjection {
            text: "Not a Git repository".into(),
            entries: Vec::new(),
            branch: String::new(),
            dirty: false,
            ahead: 0,
            behind: 0,
            conflicts: Vec::new(),
        })
}

fn workspace_status_projection(workspace: &mut crate::DevelopmentWorkspace) -> String {
    let detection = workspace.project().detection().clone();
    let agent_count = workspace
        .agents()
        .list()
        .map(|items| items.len())
        .unwrap_or(0);
    let task_count = workspace.tasks().map(|items| items.len()).unwrap_or(0);
    let kernel_count = workspace.kernels().snapshots().count();
    let debugger_count = workspace.debugger_names().count();
    let project_line = if detection.languages.is_empty() {
        "○ project type unknown".to_string()
    } else {
        format!("✓ {} project", detection.languages.join("/"))
    };
    let dev_hint = detection
        .dev_command
        .as_deref()
        .map(|command| format!("● run `{command}`"))
        .unwrap_or_else(|| "○ configure a dev command".into());
    let app_hint = detection
        .browser_url
        .as_deref()
        .map(|url| format!("● open Browser {url}"))
        .unwrap_or_else(|| "○ open Browser after a URL is detected".into());
    format!(
        "WELCOME · {}\n{}\n\n✓ workspace ready\n\nNEXT ACTIONS\n◆ Ctrl-K · guided Glass workspace actions\n◆ / · discover Core commands and Glass workspace actions\n◆ start detected preview server to see its Browser URL\n◆ Enter · open the selected file in Code\n{}\n{}\n\nSTATE\nroot {}\ngeneration {} · project revision {}\nresident: {} workspace agents · {} workspace tasks · {} kernels · {} debuggers",
        detection.git_branch.as_deref().unwrap_or("no branch"),
        project_line,
        dev_hint,
        app_hint,
        workspace.root().display(),
        workspace.generation(),
        workspace.project().revision(),
        agent_count,
        task_count,
        kernel_count,
        debugger_count,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_health_reads_backend_from_the_runtime_state_contract() {
        assert_eq!(
            browser_backend_from_runtime_state(&serde_json::json!({
                "browserBackend": "native",
                "backend": "chromium"
            })),
            Some("native".into())
        );
        assert_eq!(
            browser_backend_from_runtime_state(&serde_json::json!({
                "browserBackend": "chromium"
            })),
            Some("chromium".into())
        );
        assert_eq!(
            browser_backend_from_runtime_state(&serde_json::json!({}),),
            None
        );
    }

    #[test]
    fn intentional_browser_stop_does_not_become_a_recovery_offer() {
        let mut last_browser = Some((None, Some(2), Some("native".into())));
        assert_eq!(
            browser_health_from_runtime_state(
                &serde_json::json!({"connected":false,"stoppedByRequest":true}),
                &mut last_browser,
            ),
            BrowserHealth::Disconnected
        );
        assert!(last_browser.is_none());
    }

    #[test]
    fn unrequested_browser_disconnect_still_reports_crash_provenance() {
        let mut last_browser = Some((None, Some(9), Some("native".into())));
        assert_eq!(
            browser_health_from_runtime_state(
                &serde_json::json!({"connected":false,"stoppedByRequest":false}),
                &mut last_browser,
            ),
            BrowserHealth::Crashed {
                last_process_id: None,
                last_revision: Some(9),
                last_backend: Some("native".into()),
            }
        );
        assert!(last_browser.is_none());
    }

    #[test]
    fn core_session_settings_keep_only_the_display_allowlist() {
        let agent = crate::AgentId::parse("agent-0001").unwrap();
        let values = core_session_settings(&[crate::AgentEvent {
            sequence: 1,
            agent_id: agent.clone(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation":"hello",
                "ok":true,
                "result":{
                    "provider":"openai",
                    "model":"gpt-test",
                    "maxTokens":8192,
                    "imageInput":true,
                    "toolMode":"mixed",
                    "reasoningBudget":2048,
                    "instructions":"must not surface",
                    "baseUrl":"https://private.invalid",
                    "apiKeyEnv":"PRIVATE_KEY",
                    "cwd":"/private/project"
                }
            }),
        }]);
        assert_eq!(
            values[&agent],
            CoreSessionSettings {
                provider: Some("openai".into()),
                model: Some("gpt-test".into()),
                max_tokens: Some(8192),
                image_input: Some(true),
                tool_mode: Some("mixed".into()),
                reasoning_budget: Some(2048),
                error: None,
            }
        );
    }

    #[test]
    fn core_command_catalogues_keep_latest_session_result_and_errors() {
        let agent = crate::AgentId::parse("agent-0001").unwrap();
        let event = |sequence, payload| crate::AgentEvent {
            sequence,
            agent_id: agent.clone(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload,
        };
        let catalogues = core_command_catalogues(&[
            event(
                1,
                serde_json::json!({
                    "operation":"coreCommands",
                    "ok":true,
                    "result":{"commandPresentationVersion":1,"commands":[{"name":"status"}]}
                }),
            ),
            event(
                2,
                serde_json::json!({
                    "operation":"coreCommands",
                    "ok":true,
                    "result":{"commandPresentationVersion":1,"commands":[{"name":"status"},{"name":"model"}]}
                }),
            ),
        ]);
        assert_eq!(catalogues[&agent].commands.len(), 2);
        assert_eq!(catalogues[&agent].commands[1]["name"], "model");
        assert_eq!(catalogues[&agent].presentation_version, 1);

        let catalogues = core_command_catalogues(&[event(
            3,
            serde_json::json!({
                "operation":"coreCommands",
                "ok":false,
                "error":{"message":"catalogue unavailable"}
            }),
        )]);
        assert_eq!(
            catalogues[&agent].error.as_deref(),
            Some("catalogue unavailable")
        );
    }

    #[test]
    fn agent_conversation_projection_partitions_events_by_owner() {
        let agent_a = crate::AgentId::parse("agent-0001").unwrap();
        let agent_b = crate::AgentId::parse("agent-0002").unwrap();
        let event = |sequence, agent_id: crate::AgentId, text: &str| crate::AgentEvent {
            sequence,
            agent_id,
            timestamp_ms: 0,
            kind: "message_end".into(),
            payload: serde_json::json!({"message":{"role":"assistant","content":[{"type":"text","text":text}]}}),
        };
        let grouped = agent_conversations(&[
            event(1, agent_a.clone(), "private to A"),
            event(2, agent_b.clone(), "private to B"),
        ]);
        assert!(grouped[&agent_a].text.contains("private to A"));
        assert!(!grouped[&agent_a].text.contains("private to B"));
        assert!(grouped[&agent_b].text.contains("private to B"));
        assert!(!grouped[&agent_b].text.contains("private to A"));
    }

    #[test]
    fn durable_task_graph_snapshot_keeps_only_safe_bounded_fields() {
        let agent_id = crate::AgentId::parse("agent-0001").unwrap();
        let conversation = agent_conversations(&[crate::AgentEvent {
            sequence: 1,
            agent_id: agent_id.clone(),
            timestamp_ms: 0,
            kind: "response".into(),
            payload: serde_json::json!({
                "operation":"coreTaskGraph", "ok":true,
                "result":{"sequence":4,"tasks":[{
                    "id":"generation-4", "kind":"gc.generation", "status":"waiting",
                    "owner":"parent-1", "background":true, "dependencyCount":1,
                    "input":{"text":"must not be projected"},
                    "checkpoint":{"private":"must not be projected"},
                    "outcome":{"private":"must not be projected"}
                }]}
            }),
        }])
        .remove(&agent_id)
        .unwrap();
        let graph = conversation.core_task_graph.unwrap();
        assert_eq!(graph.sequence, Some(4));
        assert_eq!(graph.tasks.len(), 1);
        assert_eq!(graph.tasks[0].id, "generation-4");
        assert_eq!(graph.tasks[0].parent.as_deref(), Some("parent-1"));
        assert!(graph.tasks[0].background);
        assert_eq!(graph.tasks[0].dependency_count, 1);
        assert!(graph.tasks[0].dependencies.is_empty());
        assert!(!format!("{graph:?}").contains("must not be projected"));
    }

    #[test]
    fn snapshot_worker_publishes_and_applies_without_blocking_ui() {
        let root = std::env::temp_dir().join(format!("glass-snapshot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        let store = crate::thread_store::ThreadStore::open(&root).unwrap();
        store
            .create(crate::thread_store::ThreadRecord {
                thread_id: crate::thread_store::random_id("thread").unwrap(),
                title: "reopened conversation".into(),
                role: "builder".into(),
                created_at_ms: 1,
                origin: crate::thread_store::CreationOrigin::Glass,
                composer_draft: None,
                follow_up_queue: None,
                last_git_commit: None,
                managed_worktree: None,
                send_attempts: Vec::new(),
                #[cfg(windows)]
                send_attempts_opaque: None,
                runs: vec![crate::thread_store::RunRecord {
                    run_id: crate::thread_store::random_id("run").unwrap(),
                    engine: "glass-core".into(),
                    core_session_id: Some("fixture-session-reference".into()),
                    core_session_path: None,
                    classification: crate::thread_store::RunClassification::RecoveryPending,
                }],
            })
            .unwrap();
        let state = crate::tui::state::DevTuiState::open(
            &root,
            glass_browser::cli::args::TuiLayout::Desktop,
        )
        .unwrap();
        let mut worker = SnapshotWorker::spawn(&state);
        worker.request_refresh();
        let deadline = Instant::now() + Duration::from_secs(10);
        let snapshot = loop {
            if let Some(snapshot) = worker.take_pending() {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "worker never published");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(!snapshot.files.is_empty());
        assert!(snapshot.git.contains("branch") || snapshot.git.contains("Git"));
        assert!(snapshot.workspace_status.contains("WELCOME"));
        assert!(!snapshot.tasks.is_empty());
        assert!(!snapshot.processes.is_empty());
        assert!(!snapshot.browser.is_empty());
        assert_eq!(snapshot.agent_states.len(), 1);
        assert_eq!(
            snapshot.agent_states[0].1,
            if cfg!(windows) {
                crate::AgentStatus::Unavailable
            } else {
                crate::AgentStatus::RecoveryPending
            }
        );
        assert_eq!(
            snapshot.agent_chrome[0].status,
            if cfg!(windows) {
                crate::AgentStatus::Unavailable
            } else {
                crate::AgentStatus::RecoveryPending
            }
        );
        assert!(snapshot.agents.contains(if cfg!(windows) {
            "unavailable"
        } else {
            "recovery pending"
        }));
        // The conversation cursor starts at zero and only moves when events exist.
        let cursor = worker.conversation_cursor();
        worker.request_conversation();
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(worker.conversation_cursor() >= cursor);
        drop(worker);
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }
}
