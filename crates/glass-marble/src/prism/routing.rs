//! Marble-owned tools: discovery, asking, hand-offs, orchestration and
//! putting images, files and charts into a reply.
//!
//! Nothing here waits on another Marble. An ask or delegation returns a
//! ticket at once; when the target settles, the asker resumes in a new turn
//! with the answer. A hand-off ends Lead's turn and the target replies in
//! Lead's chat.

use super::{PrismMarble, PrismPool};
use crate::attachments::{AttachmentRecord, AttachmentStore};
use crate::state::{HandoffEntry, TranscriptEntry};
use crate::toolbook;
use crate::tools::{
    BOARD_UPDATE, BROWSER_SIGN_IN_HANDOFF, CHANNEL_DRAFT, CHANNEL_LIST, CHANNEL_SEND, CHART_CREATE,
    CLI_LIST, CLI_READ, CLI_SEND, CLI_START, CLI_STATUS, CLI_STOP, CONNECTOR_CALL, CONNECTOR_LIST,
    CONNECTOR_OAUTH_START, COUNCIL_CONVENE, COUNCIL_CRITIQUE, COUNCIL_DECIDE, COUNCIL_PROPOSE,
    COUNCIL_VOTE, MARBLE_ASK, MARBLE_DELEGATE, MARBLE_HANDOFF, MARBLE_LIST, MEDIA_GENERATE_IMAGE,
    MEDIA_UPLOAD_DRIVE, MEMORY_RECALL, MEMORY_REMEMBER, PAGE_CREATE, PAGE_LIST, PAGE_UPDATE,
    REPLY_ATTACH, ROUTINE_CREATE, ROUTINE_DELETE, ROUTINE_LIST, ROUTINE_UPDATE, SCREEN_CAPTURE,
    SKILL_RUN, SKILL_SAVE, TASK_CREATE, TASK_LIST, TASK_UPDATE, TOOLS_DESCRIBE, TOOLS_LIST,
    TOOLS_TIP, TRANSCRIPT_SEARCH, ToolOutcome, ToolScope, USAGE_GET, WORKER_LIST, WORKER_STEER,
    WORKER_STOP,
};
use crate::worker::now_millis;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Routed chains stop here: A may route to B and B may route to C, but C answers.
/// With the four-target delegation fanout this bounds one nested delegation
/// tree to 20 tickets instead of letting every nested turn fan out forever.
pub(crate) const MAX_ROUTE_DEPTH: usize = 2;
/// Asks one turn may start.
const MAX_ASKS: usize = 3;
/// Marbles one delegation may brief.
const MAX_DELEGATES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteMode {
    Ask,
    Handoff,
    Delegate,
    /// The asker resuming with answers; carries the chain, delivers nothing.
    FollowUp,
}

impl RouteMode {
    fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Handoff => "handoff",
            Self::Delegate => "delegate",
            Self::FollowUp => "followUp",
        }
    }
}

/// Internal Ask/Delegate work belongs to the ticket that caused it, not to
/// whatever private chat the target Marble last used. It is keyed by the exact
/// ticket thread and target, and rows remain visible through their thread ids
/// without contaminating the target's roster chat or becoming an Everyone round.
pub(crate) fn ticket_session(
    mode: RouteMode,
    marble_id: &str,
    thread: Option<&str>,
) -> Option<String> {
    if matches!(mode, RouteMode::Ask | RouteMode::Delegate) {
        thread.map(|thread| crate::everyone::ticket_session_id(marble_id, thread))
    } else {
        None
    }
}

fn scope_conversation_fallback(state: &crate::state::ProductState, marble_id: &str) -> String {
    state
        .prism
        .get(marble_id)
        .map(|marble| marble.conversation_id.clone())
        .filter(|conversation| !conversation.is_empty())
        .or_else(|| {
            state
                .conversations
                .iter()
                .find(|conversation| !conversation.archived)
                .map(|conversation| conversation.id.clone())
        })
        .unwrap_or_default()
}

fn sign_in_host(origin: &str) -> String {
    url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| origin.to_string())
}

/// One routed turn: who asked, where the answer goes, and the ask chain.
#[derive(Debug, Clone)]
pub(crate) struct Ticket {
    pub mode: RouteMode,
    pub asker_id: String,
    pub asker_task: String,
    pub asker_conversation: String,
    pub entry: HandoffEntry,
    /// Marble ids upstream of the routed turn, asker last.
    pub chain: Vec<String>,
    pub device_time_zone: Option<String>,
    pub everyone: bool,
    pub everyone_thread: Option<String>,
    /// The person's request that caused this routed chain, carried verbatim
    /// through nested asks so a follow-up never loses the task it is answering.
    pub original_request: String,
    /// Attachments produced by routed teammates, carried into the follow-up's
    /// own reply so a screenshot or file is not lost inside a private ticket.
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
    /// Durable board controller this routed worker belongs to, empty for an
    /// ordinary ask/delegate ticket.
    pub board_task_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoutedBrief {
    pub target_id: String,
    pub target_name: String,
    pub batch_id: String,
    pub instruction: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RoutedResult {
    pub target_id: String,
    pub target_name: String,
    pub batch_id: String,
    pub instruction: String,
    pub text: String,
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
}

/// Answers an asker is waiting for before it resumes.
#[derive(Clone, Debug, Default)]
pub(crate) struct Batch {
    pub expected: usize,
    pub results: Vec<RoutedResult>,
    pub mode: Option<RouteMode>,
    pub asker_id: String,
    pub asker_conversation: String,
    pub chain: Vec<String>,
    pub device_time_zone: Option<String>,
    pub everyone: bool,
    pub everyone_thread: Option<String>,
    pub original_request: String,
    pub briefs: Vec<RoutedBrief>,
}

fn cli_tool_error(error: crate::cli::CliError) -> ToolOutcome {
    ToolOutcome::error(format!("{}: {}", error.code(), error.message()))
}

fn names(list: &[String]) -> String {
    match list {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn request_recorded_for_task(state: &crate::state::ProductState, task_id: &str) -> Option<String> {
    // The task record carries the owner's operational input verbatim. The
    // transcript row is display copy and may have ordinary addresses or
    // credential-shaped text redacted, so routing must never reconstruct a
    // delegation's original-request context from it when the task input is
    // available. Legacy rows whose task prompt is empty fall back to the
    // transcript because that is the only context they have.
    state
        .tasks
        .iter()
        .find(|task| task.id == task_id && !task.prompt.trim().is_empty())
        .map(|task| task.prompt.clone())
        .or_else(|| {
            state
                .transcript
                .iter()
                .rev()
                .find(|entry| {
                    entry.task_id == task_id
                        && entry.kind == "user"
                        && !entry.text.trim().is_empty()
                })
                .map(|entry| entry.text.clone())
        })
}

fn context_block(original_request: &str) -> String {
    if original_request.trim().is_empty() {
        "The person's original request is not available in the transcript; use the ticket below as the complete request context.".to_owned()
    } else {
        format!("The person's original request, verbatim:\n{original_request}")
    }
}

pub(crate) fn board_task_worker_started(
    state: &mut crate::state::ProductState,
    board_task_id: &str,
    worker_task_id: &str,
    marble_id: &str,
) {
    if board_task_id.is_empty() {
        return;
    }
    let now = now_millis();
    state.set_task_status(board_task_id, "running");
    let worker_id = format!("worker-task-{board_task_id}");
    if let Some(details) = state
        .task_details
        .iter_mut()
        .find(|details| details.task_id == board_task_id)
    {
        details.worker_id = worker_id.clone();
        details.owner_marble_id = marble_id.into();
        details.updated_at = now;
        if details.started_at == 0 {
            details.started_at = now;
        }
        let item = json!({
            "id": worker_task_id,
            "title": details.title,
            "status": "running",
            "updatedAt": now,
        });
        if let Some(existing) = details
            .items
            .iter_mut()
            .find(|existing| existing["id"].as_str() == Some(worker_task_id))
        {
            *existing = item;
        } else {
            details.items.push(item);
        }
        details.progress = json!({"workerTaskId":worker_task_id,"state":"running"});
    }
    match state
        .workers
        .iter_mut()
        .find(|worker| worker.id == worker_id)
    {
        Some(worker) => {
            worker.status = "running".into();
            worker.updated_at = now;
            if !worker.task_ids.iter().any(|id| id == worker_task_id) {
                worker.task_ids.push(worker_task_id.into());
            }
        }
        None => state.workers.push(crate::state::WorkerRecord {
            id: worker_id,
            marble_id: marble_id.into(),
            kind: "delegate".into(),
            status: "running".into(),
            task_ids: vec![worker_task_id.into()],
            created_at: now,
            updated_at: now,
            last_error: String::new(),
        }),
    }
}

pub(crate) fn board_task_worker_settled(
    state: &mut crate::state::ProductState,
    board_task_id: &str,
    worker_task_id: &str,
    status: &str,
    error: &str,
) {
    if board_task_id.is_empty() {
        return;
    }
    let now = now_millis();
    let internal = if status == "succeeded" {
        "completed"
    } else {
        status
    };
    state.set_task_status(board_task_id, internal);
    if let Some(details) = state
        .task_details
        .iter_mut()
        .find(|details| details.task_id == board_task_id)
    {
        details.updated_at = now;
        details.finished_at = now;
        details.error = glass_redaction::redact_text(error);
        let item_status = if internal == "completed" {
            "succeeded"
        } else {
            internal
        };
        if let Some(existing) = details
            .items
            .iter_mut()
            .find(|existing| existing["id"].as_str() == Some(worker_task_id))
        {
            existing["status"] = json!(item_status);
            existing["updatedAt"] = json!(now);
            if !details.error.is_empty() {
                existing["error"] = json!(details.error);
            }
        }
        details.progress = json!({"workerTaskId":worker_task_id,"state":item_status});
    }
    let worker_id = format!("worker-task-{board_task_id}");
    if let Some(worker) = state
        .workers
        .iter_mut()
        .find(|worker| worker.id == worker_id)
    {
        worker.status = "stopped".into();
        worker.updated_at = now;
        worker.last_error = if internal == "failed" {
            glass_redaction::redact_text(error)
        } else {
            String::new()
        };
    }
}

fn cleanup_generated_image(workspace: &Path, output: &str) {
    let path = workspace.join(output);
    let parent = path.parent().map(Path::to_path_buf);
    let _ = std::fs::remove_file(path);
    if let Some(parent) = parent
        && parent
            .file_name()
            .is_some_and(|name| name == ".marble-media")
    {
        let _ = std::fs::remove_dir(parent);
    }
}

/// Independently validate Core's generated file before Marble treats it as an
/// attachment. Core is the credential boundary, not a trust boundary for file
/// shape: the workspace is writable by agent tools, so type, size, dimensions,
/// and symlink behavior are checked again here.
fn validated_generated_image(
    path: &Path,
    expected_media: &str,
    expected_width: u64,
    expected_height: u64,
) -> Result<Vec<u8>, String> {
    use std::io::Read as _;

    let directory = path
        .parent()
        .ok_or("the generated image path is invalid".to_string())?;
    let directory_metadata = std::fs::symlink_metadata(directory)
        .map_err(|_| "the generated image directory is unavailable".to_string())?;
    if directory_metadata.file_type().is_symlink() || !directory_metadata.is_dir() {
        return Err("the generated image directory is unsafe".into());
    }
    let link_metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "the generated image could not be read".to_string())?;
    if link_metadata.file_type().is_symlink() || !link_metadata.is_file() {
        return Err("the generated image is not a regular file".into());
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "the generated image could not be read".to_string())?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take((crate::attachments::MAX_IMAGE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "the generated image could not be read".to_string())?;
    if bytes.is_empty() || bytes.len() > crate::attachments::MAX_IMAGE_BYTES {
        return Err("the generated image exceeds the 8 MiB image limit".into());
    }
    let actual_media = crate::attachments::detect_image_media_type(&bytes)
        .ok_or("the generated image is not a supported image format".to_string())?;
    if actual_media != expected_media {
        return Err("the generated image type did not match Core's metadata".into());
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|_| "the generated image is invalid".to_string())?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| "the generated image dimensions are invalid".to_string())?;
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > 32_000_000
        || u64::from(width) != expected_width
        || u64::from(height) != expected_height
    {
        return Err("the generated image dimensions did not match Core's metadata".into());
    }
    Ok(bytes)
}

impl PrismPool {
    fn desktop_workspace(&self, scope: &ToolScope, fallback: &Path) -> PathBuf {
        let state = self.lock_state();
        desktop_workspace(&state, self.store.as_deref(), scope, fallback)
    }

    fn marble_by_id(&self, id: &str) -> Option<PrismMarble> {
        let state = self.lock_state();
        if id == "marble" {
            Some(state.prism.default_marble())
        } else {
            state.prism.get(id).cloned()
        }
    }

    fn marble_by_name(&self, name: &str) -> Option<PrismMarble> {
        let name = name.trim().trim_start_matches('@');
        self.lock_state()
            .prism
            .marbles
            .iter()
            .find(|marble| marble.name.eq_ignore_ascii_case(name) || marble.id == name)
            .cloned()
    }

    fn desktop_control_payload(&self) -> Value {
        let Some(desktop) = &self.desktop else {
            return json!({"holder":{"kind":null},"queue":[]});
        };
        let (user_holds_control, owner, queue, needs_user) = desktop.arbiter.snapshot();
        let state = self.lock_state();
        let marble_name = |id: &str| {
            if id == "marble" {
                state.prism.default_marble().name
            } else {
                state
                    .prism
                    .get(id)
                    .map(|marble| marble.name.clone())
                    .unwrap_or_else(|| id.to_owned())
            }
        };
        let holder = if user_holds_control {
            json!({"kind":"user"})
        } else if let Some((marble, _task)) = owner {
            json!({"kind":"marble","marble":marble,"name":marble_name(&marble)})
        } else {
            json!({"kind":null})
        };
        let queue = queue
            .iter()
            .map(|marble| json!({"marble":marble,"name":marble_name(marble)}))
            .collect::<Vec<_>>();
        let mut payload = json!({"holder":holder,"queue":queue});
        if let Some((marble, reason)) = needs_user {
            payload["needsUser"] = json!({"reason":reason,"marble":marble});
        }
        payload
    }

    /// The tools `marble` holds right now, as its manual lists them.
    pub(crate) fn held_tools(
        &self,
        marble: &PrismMarble,
        group_round: bool,
    ) -> Vec<toolbook::ToolInfo> {
        let (read_only, alone) = {
            let state = self.lock_state();
            (
                !state.control.profile.allows_writes(),
                state
                    .prism
                    .marbles
                    .iter()
                    .all(|other| other.id == marble.id),
            )
        };
        self.held_tools_scoped(marble, read_only, alone, group_round)
    }

    /// `held_tools` with the control posture already read out of the state
    /// lock, so a caller holding that lock does not deadlock on it.
    fn held_tools_scoped(
        &self,
        marble: &PrismMarble,
        read_only: bool,
        alone: bool,
        group_round: bool,
    ) -> Vec<toolbook::ToolInfo> {
        let all = crate::tools::AgentTools {
            native: crate::tools::all_native_tools(),
            allowed: crate::tools::ToolRouter::catalog()
                .into_iter()
                .map(|tool| tool.name)
                .collect(),
            pebbles: None,
        };
        let policy = marble.card.as_ref().map_or(&all, |card| &card.tools);
        let browser = self.browser.as_ref().map(|pool| {
            pool.tools()
                .iter()
                .map(|tool| format!("glass.browser.{}", tool.name.trim_start_matches("browser_")))
                .collect::<Vec<_>>()
        });
        let mut tools = toolbook::effective_tools_in_group(
            policy,
            marble.id == "lead",
            browser.as_deref().unwrap_or_default(),
            group_round,
        );
        if !cfg!(target_os = "linux") || self.desktop.is_none() {
            tools.retain(|tool| !crate::desktop::DESKTOP_TOOLS.contains(&tool.name.as_str()));
        } else {
            for name in crate::desktop::DESKTOP_TOOLS {
                if let Some(entry) = tools.iter_mut().find(|entry| entry.name == *name) {
                    *entry = toolbook::desktop_info(name);
                }
            }
        }
        if policy.browser()
            && let Some(browser) = &self.browser
        {
            for tool in browser.tools() {
                let name = format!("glass.browser.{}", tool.name.trim_start_matches("browser_"));
                if let Some(entry) = tools.iter_mut().find(|entry| entry.name == name) {
                    *entry = toolbook::browser_info(tool);
                }
            }
        }
        if alone {
            tools.retain(|tool| {
                !matches!(
                    tool.name.as_str(),
                    MARBLE_ASK | MARBLE_HANDOFF | MARBLE_DELEGATE
                )
            });
        }
        if read_only {
            tools.retain(|tool| {
                !crate::tools::CORE_WRITE_TOOLS.contains(&tool.name.as_str())
                    && !crate::tools::is_write_tool(&tool.name)
            });
        }
        tools
    }

    /// One Marble-owned tool call from `owner`'s engine rooted at `root`.
    pub fn marble_tool(
        self: &Arc<Self>,
        owner: &str,
        root: &Path,
        scope: &ToolScope,
        name: &str,
        arguments: &Value,
    ) -> ToolOutcome {
        let Some(marble) = self.marble_by_id(owner) else {
            return ToolOutcome::error("this Marble was removed from the roster");
        };
        let group_round = crate::everyone::is_group_round_session(&scope.conversation_id);
        let mut held = self.held_tools(&marble, group_round);
        if crate::everyone::is_council_session(&scope.conversation_id) {
            held.retain(|tool| {
                !matches!(
                    tool.name.as_str(),
                    MARBLE_ASK | MARBLE_HANDOFF | MARBLE_DELEGATE
                )
            });
        }
        if crate::everyone::is_cheap_council_session(&scope.conversation_id) {
            held.retain(|tool| matches!(tool.name.as_str(), COUNCIL_CRITIQUE | COUNCIL_VOTE));
        }
        if !held.iter().any(|tool| tool.name == name) {
            return ToolOutcome::error(format!(
                "you do not hold {name}. Call glass.tools.list to see your tools{}",
                if name == MARBLE_HANDOFF || (name == MARBLE_DELEGATE && !group_round) {
                    "; only Lead hands off and orchestrates outside a group round, so ask with glass.marble.ask or answer yourself"
                } else {
                    ""
                }
            ));
        }
        let outcome = match name {
            TOOLS_LIST => ToolOutcome::ok(toolbook::list_answer(&held)),
            TOOLS_DESCRIBE => {
                let wanted = arguments["name"].as_str().unwrap_or_default();
                match toolbook::describe_answer(&held, wanted) {
                    Ok(text) => ToolOutcome::ok(text),
                    Err(error) => ToolOutcome::error(error),
                }
            }
            TOOLS_TIP => self.save_tip(&marble, arguments),
            MARBLE_LIST => self.roster(&marble),
            MARBLE_ASK => self.route(&marble, scope, RouteMode::Ask, arguments),
            MARBLE_HANDOFF => self.route(&marble, scope, RouteMode::Handoff, arguments),
            MARBLE_DELEGATE => self.route(&marble, scope, RouteMode::Delegate, arguments),
            REPLY_ATTACH => self.attach_path(&marble, root, scope, arguments),
            CHART_CREATE => self.chart(scope, arguments),
            SCREEN_CAPTURE => self.capture(scope, arguments),
            ROUTINE_CREATE => self.routine_create(&marble, scope, arguments),
            ROUTINE_LIST => self.routine_list(&marble, arguments),
            ROUTINE_UPDATE => self.routine_update(&marble, arguments),
            ROUTINE_DELETE => self.routine_delete(&marble, arguments),
            SKILL_SAVE => self.skill_save(&marble, scope, arguments),
            SKILL_RUN => self.skill_run(&marble, root, arguments),
            CONNECTOR_LIST => self.connector_list(&marble),
            CONNECTOR_CALL => self.connector_call(&marble, arguments),
            CHANNEL_LIST => self.channel_list(&marble),
            CHANNEL_DRAFT => self.channel_draft(&marble, arguments),
            CHANNEL_SEND => self.channel_send(&marble, scope, arguments),
            PAGE_CREATE => self.page_create(&marble, scope, arguments),
            PAGE_UPDATE => self.page_update(&marble, arguments),
            PAGE_LIST => self.page_list(&marble),
            MEDIA_GENERATE_IMAGE => self.media_generate_image(&marble, root, scope, arguments),
            MEDIA_UPLOAD_DRIVE => self.media_upload_drive(&marble, root, scope, arguments),
            CONNECTOR_OAUTH_START => self.connector_oauth_start(&marble, scope, arguments),
            BROWSER_SIGN_IN_HANDOFF => {
                self.browser_sign_in_handoff(&marble, root, scope, arguments)
            }
            MEMORY_RECALL => self.memory_recall(&marble, scope, arguments),
            MEMORY_REMEMBER => self.memory_remember(&marble, scope, arguments),
            TRANSCRIPT_SEARCH => self.transcript_search(scope, arguments),
            USAGE_GET => self.usage_get(&marble, root),
            TASK_CREATE => self.task_create(&marble, scope, arguments),
            TASK_LIST => self.task_list(&marble, scope, arguments),
            TASK_UPDATE => self.task_update(&marble, scope, arguments),
            WORKER_LIST => self.worker_list(),
            WORKER_STEER => self.worker_control(&marble, arguments, false),
            WORKER_STOP => self.worker_control(&marble, arguments, true),
            BOARD_UPDATE => self.team_board_update(&marble, arguments),
            COUNCIL_CONVENE | COUNCIL_PROPOSE | COUNCIL_CRITIQUE | COUNCIL_VOTE
            | COUNCIL_DECIDE => self.council_tool(&marble, scope, name, arguments),
            CLI_START => self.cli_start(&marble, scope, arguments),
            CLI_SEND => self.cli_send(arguments),
            CLI_READ => self.cli_read(arguments),
            CLI_STATUS => self.cli_status(arguments),
            CLI_STOP => self.cli_stop(arguments),
            CLI_LIST => self.cli_list(),
            name if crate::desktop::DESKTOP_TOOLS.contains(&name) => self
                .desktop
                .as_ref()
                .map(|desktop| {
                    let workspace = self.desktop_workspace(scope, root);
                    desktop.execute(&marble.id, scope, &workspace, name, arguments)
                })
                .unwrap_or_else(|| ToolOutcome::error("No desktop on this host.")),
            _ => ToolOutcome::error(format!("{name} is not a Marble tool")),
        };
        let outcome = if crate::desktop::DESKTOP_TOOLS.contains(&name) {
            self.maybe_attach_desktop_capture(scope, name, arguments, outcome)
        } else {
            outcome
        };
        if crate::desktop::DESKTOP_TOOLS.contains(&name) {
            let app = arguments["app"]
                .as_str()
                .or_else(|| arguments["desktopEntryId"].as_str())
                .unwrap_or("Desktop");
            self.events.publish(
                &scope.conversation_id,
                &scope.task_id,
                "desktop.step",
                desktop_step_event_data(&marble.id, name, app, outcome.is_error),
            );
            self.events
                .publish("", "", "desktop.control", self.desktop_control_payload());
        }
        teach(name, outcome)
    }

    fn cli_start(&self, marble: &PrismMarble, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        let required = |key: &str| -> Result<String, ToolOutcome> {
            match arguments.get(key).and_then(Value::as_str) {
                Some(value) if !value.is_empty() => Ok(value.to_string()),
                _ => Err(ToolOutcome::error(format!("{key} is required"))),
            }
        };
        let optional = |key: &str| -> Result<Option<String>, ToolOutcome> {
            match arguments.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) if !value.is_empty() => Ok(Some(value.clone())),
                Some(Value::String(_)) => Ok(None),
                _ => Err(ToolOutcome::error(format!("{key} must be a string"))),
            }
        };
        let cli_kind = match required("cli") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let workspace = match required("workspace") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let prompt = match required("prompt") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let model = match optional("model") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let profile = match optional("profile") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let request = crate::cli::CliCreateRequest {
            marble_id: marble.id.clone(),
            conversation_id: (!scope.conversation_id.is_empty())
                .then(|| scope.conversation_id.clone()),
            task_id: (!scope.task_id.is_empty()).then(|| scope.task_id.clone()),
            cli: cli_kind,
            model,
            profile,
            workspace: PathBuf::from(workspace),
            prompt,
        };
        match cli.create(request) {
            Ok(session) => ToolOutcome::ok(json!({"ok":true,"session":session}).to_string()),
            Err(error) => cli_tool_error(error),
        }
    }

    fn cli_send(&self, arguments: &Value) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        let Some(session) = arguments["session"].as_str().filter(|id| !id.is_empty()) else {
            return ToolOutcome::error("session is required");
        };
        let Some(text) = arguments["text"].as_str().filter(|text| !text.is_empty()) else {
            return ToolOutcome::error("text is required");
        };
        match cli.send(session, text) {
            Ok(session) => ToolOutcome::ok(json!({"ok":true,"session":session}).to_string()),
            Err(error) => cli_tool_error(error),
        }
    }

    fn cli_read(&self, arguments: &Value) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        let Some(session) = arguments["session"].as_str().filter(|id| !id.is_empty()) else {
            return ToolOutcome::error("session is required");
        };
        let cursor = match arguments.get("cursor") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64() {
                Some(cursor) => Some(cursor),
                None => return ToolOutcome::error("cursor must be an unsigned integer"),
            },
        };
        let limit = match arguments.get("limit") {
            None | Some(Value::Null) => 200,
            Some(value) => match value.as_u64().and_then(|limit| usize::try_from(limit).ok()) {
                Some(limit) => limit,
                None => return ToolOutcome::error("limit must be an unsigned integer"),
            },
        };
        match cli.read(session, cursor, limit) {
            Ok((session, output)) => {
                ToolOutcome::ok(json!({"ok":true,"session":session,"output":output}).to_string())
            }
            Err(error) => cli_tool_error(error),
        }
    }

    fn cli_status(&self, arguments: &Value) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        match arguments.get("session") {
            None | Some(Value::Null) => {
                let sessions = cli.list(false, None);
                ToolOutcome::ok(json!({"ok":true,"sessions":sessions}).to_string())
            }
            Some(Value::String(id)) if !id.is_empty() => match cli.get(id) {
                Some(session) => ToolOutcome::ok(json!({"ok":true,"session":session}).to_string()),
                None => ToolOutcome::error("cli_not_found: CLI session was not found"),
            },
            _ => ToolOutcome::error("session must be a string"),
        }
    }

    fn cli_stop(&self, arguments: &Value) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        let Some(session) = arguments["session"].as_str().filter(|id| !id.is_empty()) else {
            return ToolOutcome::error("session is required");
        };
        let reason = match arguments.get("reason") {
            None | Some(Value::Null) => None,
            Some(Value::String(reason)) => Some(reason.as_str()),
            _ => return ToolOutcome::error("reason must be a string"),
        };
        match cli.stop(session, reason) {
            Ok(session) => ToolOutcome::ok(json!({"ok":true,"session":session}).to_string()),
            Err(error) => cli_tool_error(error),
        }
    }

    fn cli_list(&self) -> ToolOutcome {
        let Some(cli) = self.cli_manager() else {
            return ToolOutcome::error("coding CLI orchestration is unavailable on this host");
        };
        ToolOutcome::ok(
            json!({
                "ok":true,
                "sessions":cli.list(false,None),
                "cli":crate::cli::probe_all_cli_quota(),
            })
            .to_string(),
        )
    }

    fn routine_create(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let title = arguments["title"].as_str().unwrap_or_default();
        let prompt = arguments["prompt"].as_str().unwrap_or_default();
        let schedule = match arguments.get("schedule") {
            None => None,
            Some(value) if value.is_null() => None,
            Some(value) => match crate::routine::parse_schedule_value(value) {
                Some(schedule) => Some(schedule),
                None => {
                    return ToolOutcome::error(
                        "schedule must be a tagged interval/cron/once object or a legacy schedule string",
                    );
                }
            },
        };
        let delivery = match arguments.get("delivery").cloned() {
            None => crate::routine::RoutineDelivery::on_result(),
            Some(value) => match serde_json::from_value::<crate::routine::RoutineDelivery>(value) {
                Ok(delivery) => delivery,
                Err(error) => return ToolOutcome::error(format!("delivery is invalid: {error}")),
            },
        };
        let conversation_id = arguments
            .get("conversationId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| (!scope.conversation_id.is_empty()).then(|| scope.conversation_id.clone()));
        let catch_up = arguments
            .get("catchUp")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let outcome = {
            let mut state = self.lock_state();
            let outcome = state.routines.add_with_optional_schedule(
                &marble.id,
                title,
                prompt,
                schedule,
                conversation_id,
                delivery,
                catch_up,
            );
            if outcome.is_ok() {
                state.bump();
            }
            (outcome, state.clone())
        };
        let (outcome, snapshot) = outcome;
        match outcome {
            Ok(routine) => {
                self.persist(&snapshot);
                let detail = snapshot.routines.routine_document(&routine);
                self.events.publish(
                    &scope.conversation_id,
                    &scope.task_id,
                    "routine.created",
                    detail.clone(),
                );
                ToolOutcome::ok(json!({"ok":true,"routine":detail}).to_string())
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn routine_list(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let include_disabled = arguments
            .get("includeDisabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let state = self.lock_state();
        let routines = state
            .routines
            .routines
            .iter()
            .filter(|routine| routine.marble_id == marble.id)
            .filter(|routine| include_disabled || routine.enabled)
            .map(|routine| state.routines.routine_document(routine))
            .collect::<Vec<_>>();
        ToolOutcome::ok(json!({"routines":routines}).to_string())
    }

    fn routine_update(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let id = arguments["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            return ToolOutcome::error("id is required");
        }
        let schedule = match arguments.get("schedule") {
            None => None,
            Some(value) if value.is_null() => Some(None),
            Some(value) => match crate::routine::parse_schedule_value(value) {
                Some(schedule) => Some(Some(schedule)),
                None => return ToolOutcome::error("schedule is invalid"),
            },
        };
        let delivery = match arguments.get("delivery").cloned() {
            None => None,
            Some(value) => match serde_json::from_value::<crate::routine::RoutineDelivery>(value) {
                Ok(delivery) => Some(delivery),
                Err(error) => return ToolOutcome::error(format!("delivery is invalid: {error}")),
            },
        };
        let conversation_id = arguments.get("conversationId").map(|value| {
            value
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
        });
        let patch = crate::routine::RoutinePatch {
            marble_id: None,
            title: arguments
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned),
            prompt: arguments
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_owned),
            schedule,
            conversation_id,
            enabled: arguments.get("enabled").and_then(Value::as_bool),
            catch_up: arguments.get("catchUp").and_then(Value::as_bool),
            delivery,
        };
        let outcome = {
            let mut state = self.lock_state();
            if state
                .routines
                .get(id)
                .is_some_and(|routine| routine.marble_id != marble.id)
            {
                return ToolOutcome::error("that routine belongs to a different Marble");
            }
            let outcome = state.routines.update(id, patch);
            if outcome.is_ok() {
                state.bump();
            }
            (outcome, state.clone())
        };
        let (outcome, snapshot) = outcome;
        match outcome {
            Ok(routine) => {
                self.persist(&snapshot);
                let detail = snapshot.routines.routine_document(&routine);
                self.events
                    .publish("", "", "routine.updated", detail.clone());
                ToolOutcome::ok(json!({"ok":true,"routine":detail}).to_string())
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn routine_delete(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let id = arguments["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            return ToolOutcome::error("id is required");
        }
        let (deleted, removed_triggers, snapshot) = {
            let mut state = self.lock_state();
            if state
                .routines
                .get(id)
                .is_some_and(|routine| routine.marble_id != marble.id)
            {
                return ToolOutcome::error("that routine belongs to a different Marble");
            }
            let removed_triggers = state
                .routines
                .triggers_for_routine(id)
                .into_iter()
                .filter(|trigger| trigger.kind == crate::triggers::TriggerType::Webhook)
                .collect::<Vec<_>>();
            let deleted = state.routines.remove(id);
            if deleted {
                for trigger in &removed_triggers {
                    state.credentials.retain(|credential| {
                        credential.secret_ref != trigger.secret_ref
                            || credential.kind != "triggerSecret"
                    });
                }
                state.bump();
            }
            (deleted, removed_triggers, state.clone())
        };
        if !deleted {
            return ToolOutcome::error("unknown routine");
        }
        for trigger in &removed_triggers {
            crate::triggers::delete_webhook_secret(self.store.as_deref(), trigger);
        }
        self.persist(&snapshot);
        self.events
            .publish("", "", "routine.deleted", json!({"id":id,"deleted":true}));
        ToolOutcome::ok(json!({"ok":true,"deleted":true}).to_string())
    }

    pub(crate) fn publish_board_task(&self, board_task_id: &str, kind: &str) {
        if board_task_id.is_empty() {
            return;
        }
        let (task, worker) = {
            let state = self.lock_state();
            let task = state
                .tasks
                .iter()
                .find(|task| task.id == board_task_id)
                .map(|task| state.task_document(task));
            let worker_id = format!("worker-task-{board_task_id}");
            let worker = state
                .worker_documents()
                .into_iter()
                .find(|worker| worker["id"].as_str() == Some(worker_id.as_str()));
            (task, worker)
        };
        if let Some(task) = task {
            let conversation = task["conversationId"].as_str().unwrap_or_default();
            self.events
                .publish(conversation, board_task_id, kind, json!({"task":task}));
        }
        if let Some(worker) = worker {
            self.events.publish(
                "",
                board_task_id,
                "worker.updated",
                json!({"worker":worker}),
            );
        }
    }

    fn task_create(
        self: &Arc<Self>,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let title = arguments["title"].as_str().unwrap_or_default().trim();
        let prompt = arguments["prompt"].as_str().unwrap_or_default().trim();
        if title.is_empty() || prompt.is_empty() {
            return ToolOutcome::error("title and prompt are required");
        }
        if prompt.len() > 16 * 1024 {
            return ToolOutcome::error("prompt exceeds 16 KiB");
        }
        let worker_mode = arguments
            .get("worker")
            .and_then(Value::as_str)
            .unwrap_or("current");
        if !matches!(worker_mode, "current" | "new") {
            return ToolOutcome::error("worker must be current or new");
        }
        let dependencies = arguments
            .get("dependsOn")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if dependencies.len() > 8 || dependencies.iter().any(|id| id.is_empty()) {
            return ToolOutcome::error("dependsOn accepts at most eight task ids");
        }
        let board_id = format!("task-board-{}", crate::next_request_id());
        let now = now_millis();
        let worker_id = if worker_mode == "new" {
            format!("worker-task-{board_id}")
        } else {
            format!("worker-{}", marble.id)
        };
        let (waiting, dependency_failed) = {
            let state = self.lock_state();
            let mut waiting = false;
            let mut failed = false;
            for id in &dependencies {
                match state
                    .tasks
                    .iter()
                    .find(|task| task.id == *id)
                    .map(|task| task.status.as_str())
                {
                    Some("completed") => {}
                    Some("failed" | "cancelled" | "interrupted") => failed = true,
                    _ => waiting = true,
                }
            }
            (waiting, failed)
        };
        let unknown_dependency = {
            let state = self.lock_state();
            dependencies
                .iter()
                .find(|id| !state.tasks.iter().any(|task| task.id == **id))
                .cloned()
        };
        if let Some(id) = unknown_dependency {
            return ToolOutcome::error(format!("unknown dependency task {id}"));
        }
        let status = if worker_mode == "current" {
            "running"
        } else if dependency_failed {
            "failed"
        } else if waiting {
            "waiting"
        } else {
            "queued"
        };
        let document = {
            let mut state = self.lock_state();
            state.upsert_task(crate::state::TaskRecord {
                id: board_id.clone(),
                conversation_id: scope.conversation_id.clone(),
                marble_id: marble.id.clone(),
                status: status.into(),
                owner: if worker_mode == "new" {
                    "delegate"
                } else {
                    "agent"
                }
                .into(),
                prompt: prompt.to_string(),
                at: now,
                routine_id: String::new(),
            });
            if let Some(details) = state
                .task_details
                .iter_mut()
                .find(|details| details.task_id == board_id)
            {
                details.title = title.chars().take(120).collect();
                details.kind = "board".into();
                details.owner_marble_id = marble.id.clone();
                details.worker_id = worker_id.clone();
                details.progress = json!({
                    "dependsOn": dependencies,
                    "message": if dependency_failed {
                        "a dependency did not succeed"
                    } else if waiting {
                        "waiting for dependencies"
                    } else {
                        ""
                    },
                });
                if status == "running" {
                    details.started_at = now;
                }
            }
            if worker_mode == "new" {
                state.workers.push(crate::state::WorkerRecord {
                    id: worker_id.clone(),
                    marble_id: marble.id.clone(),
                    kind: "delegate".into(),
                    status: if dependency_failed {
                        "stopped"
                    } else if waiting {
                        "waiting"
                    } else {
                        "idle"
                    }
                    .into(),
                    task_ids: vec![board_id.clone()],
                    created_at: now,
                    updated_at: now,
                    last_error: if dependency_failed {
                        "a dependency did not succeed".into()
                    } else {
                        String::new()
                    },
                });
            }
            state.bump();
            let snapshot = state.clone();
            let document = state
                .tasks
                .iter()
                .find(|task| task.id == board_id)
                .map(|task| state.task_document(task));
            drop(state);
            self.persist(&snapshot);
            document
        };
        let Some(document) = document else {
            return ToolOutcome::error("the board task could not be persisted");
        };
        self.events.publish(
            &scope.conversation_id,
            &board_id,
            "task.created",
            json!({"task":document}),
        );
        if worker_mode == "new" {
            self.publish_worker_event(&worker_id);
        }
        if worker_mode == "new" && !dependency_failed {
            self.launch_board_worker(
                marble.clone(),
                scope.clone(),
                board_id.clone(),
                title.to_string(),
                prompt.to_string(),
                waiting,
            );
        }
        ToolOutcome::ok(json!({"ok":true,"task":document}).to_string())
    }

    fn launch_board_worker(
        self: &Arc<Self>,
        marble: PrismMarble,
        scope: ToolScope,
        board_id: String,
        title: String,
        prompt: String,
        waiting: bool,
    ) {
        let pool = Arc::clone(self);
        std::thread::spawn(move || {
            if waiting {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let (ready, failed) = {
                        let state = pool.lock_state();
                        let dependencies = state
                            .task_details
                            .iter()
                            .find(|details| details.task_id == board_id)
                            .and_then(|details| details.progress.get("dependsOn").cloned())
                            .and_then(|value| value.as_array().cloned())
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|value| value.as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        if state
                            .tasks
                            .iter()
                            .find(|task| task.id == board_id)
                            .is_none_or(|task| {
                                matches!(
                                    task.status.as_str(),
                                    "completed" | "failed" | "cancelled" | "interrupted"
                                )
                            })
                        {
                            return;
                        }
                        let mut ready = true;
                        let mut failed = false;
                        for dependency in dependencies {
                            match state
                                .tasks
                                .iter()
                                .find(|task| task.id == dependency)
                                .map(|task| task.status.as_str())
                            {
                                Some("completed") => {}
                                Some("failed" | "cancelled" | "interrupted") | None => {
                                    ready = false;
                                    failed = true;
                                    break;
                                }
                                _ => {
                                    ready = false;
                                    break;
                                }
                            }
                        }
                        (ready, failed)
                    };
                    if failed {
                        let mut state = pool.lock_state();
                        state.set_task_status(&board_id, "failed");
                        if let Some(details) = state
                            .task_details
                            .iter_mut()
                            .find(|details| details.task_id == board_id)
                        {
                            details.error = "a dependency did not succeed".into();
                            details.progress["message"] = json!("a dependency did not succeed");
                        }
                        if let Some(worker) = state
                            .workers
                            .iter_mut()
                            .find(|worker| worker.id == format!("worker-task-{board_id}"))
                        {
                            worker.status = "stopped".into();
                            worker.updated_at = now_millis();
                            worker.last_error = "a dependency did not succeed".into();
                        }
                        state.bump();
                        let snapshot = state.clone();
                        drop(state);
                        pool.persist(&snapshot);
                        pool.publish_board_task(&board_id, "task.settled");
                        return;
                    }
                    if ready {
                        break;
                    }
                }
            }
            if waiting {
                let snapshot = {
                    let mut state = pool.lock_state();
                    state.set_task_status(&board_id, "queued");
                    if let Some(worker) = state
                        .workers
                        .iter_mut()
                        .find(|worker| worker.id == format!("worker-task-{board_id}"))
                    {
                        worker.status = "idle".into();
                        worker.updated_at = now_millis();
                    }
                    if let Some(details) = state
                        .task_details
                        .iter_mut()
                        .find(|details| details.task_id == board_id)
                    {
                        details.progress["message"] = json!("");
                        details.updated_at = now_millis();
                    }
                    state.bump();
                    state.clone()
                };
                pool.persist(&snapshot);
                pool.publish_board_task(&board_id, "task.updated");
            }
            let already_settled = {
                let state = pool.lock_state();
                state
                    .tasks
                    .iter()
                    .find(|task| task.id == board_id)
                    .is_none_or(|task| {
                        matches!(
                            task.status.as_str(),
                            "completed" | "failed" | "cancelled" | "interrupted"
                        )
                    })
            };
            if already_settled {
                return;
            }
            let thread = format!("board-{board_id}");
            let entry = HandoffEntry {
                batch_id: format!("ticket-{}", crate::next_request_id()),
                worker_task_id: String::new(),
                thread_id: thread.clone(),
                from: marble.id.clone(),
                from_name: marble.name.clone(),
                to: marble.id.clone(),
                to_name: marble.name.clone(),
                instruction: title.clone(),
                status: "asked".into(),
                summary: String::new(),
                mode: RouteMode::Delegate.name().into(),
                note: format!("{} started board task {}.", marble.name, title),
            };
            let ticket = Ticket {
                mode: RouteMode::Delegate,
                asker_id: marble.id.clone(),
                asker_task: scope.task_id.clone(),
                asker_conversation: scope.conversation_id.clone(),
                entry,
                chain: vec![marble.id.clone()],
                device_time_zone: scope.device_time_zone.clone(),
                everyone: false,
                everyone_thread: Some(thread.clone()),
                original_request: prompt.clone(),
                attachments: Vec::new(),
                board_task_id: board_id.clone(),
            };
            let worker_prompt = format!(
                "[Marble board task]

Title: {title}

Complete this durable board task and report the result. Do not create another board task for the same work.

Task:
{prompt}"
            );
            pool.spawn_routed(marble, worker_prompt, Some(thread), ticket);
        });
    }

    fn task_list(&self, marble: &PrismMarble, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let status = arguments
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let include_items = arguments
            .get("includeItems")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let state = self.lock_state();
        let tasks = state
            .tasks
            .iter()
            .rev()
            .filter(|task| {
                (task.conversation_id == scope.conversation_id
                    || task.marble_id == marble.id
                    || state
                        .task_details
                        .iter()
                        .find(|details| details.task_id == task.id)
                        .is_some_and(|details| details.owner_marble_id == marble.id))
                    && (status.is_empty()
                        || task.status == status
                        || (status == "succeeded" && task.status == "completed"))
            })
            .take(100)
            .map(|task| {
                let mut document = state.task_document(task);
                if !include_items && let Some(object) = document.as_object_mut() {
                    object.remove("items");
                }
                document
            })
            .collect::<Vec<_>>();
        ToolOutcome::ok(json!({"ok":true,"tasks":tasks}).to_string())
    }

    fn task_update(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let id = arguments["id"].as_str().unwrap_or_default().trim();
        if id.is_empty() {
            return ToolOutcome::error("id is required");
        }
        let now = now_millis();
        let outcome = {
            let mut state = self.lock_state();
            let Some(index) = state.tasks.iter().position(|task| task.id == id) else {
                return ToolOutcome::error("unknown task");
            };
            let owned = state.tasks[index].marble_id == marble.id
                || marble.id == "lead"
                || state
                    .task_details
                    .iter()
                    .find(|details| details.task_id == id)
                    .is_some_and(|details| details.owner_marble_id == marble.id);
            if !owned {
                return ToolOutcome::error("this task belongs to another worker");
            }
            let board_task = state
                .task_details
                .iter()
                .find(|details| details.task_id == id)
                .is_some_and(|details| details.kind == "board");
            if !board_task {
                return ToolOutcome::error("only durable board tasks can be updated");
            }
            if let Some(status) = arguments.get("status").and_then(Value::as_str) {
                if !matches!(
                    status,
                    "queued"
                        | "running"
                        | "waiting"
                        | "blocked"
                        | "succeeded"
                        | "failed"
                        | "cancelled"
                ) {
                    return ToolOutcome::error("unknown task status");
                }
                let internal = if status == "succeeded" {
                    "completed"
                } else {
                    status
                };
                state.tasks[index].status = internal.into();
            }
            state.sync_task_details(id);
            if let Some(details) = state
                .task_details
                .iter_mut()
                .find(|details| details.task_id == id)
            {
                if let Some(progress) = arguments.get("progress").and_then(Value::as_object) {
                    if !details.progress.is_object() {
                        details.progress = json!({});
                    }
                    if let Some(existing) = details.progress.as_object_mut() {
                        for (key, value) in progress {
                            existing.insert(key.clone(), value.clone());
                        }
                    }
                }
                if let Some(message) = arguments.get("message").and_then(Value::as_str) {
                    if !details.progress.is_object() {
                        details.progress = json!({});
                    }
                    details.progress["message"] = json!(glass_redaction::redact_text(message));
                }
                details.updated_at = now;
            }
            state.bump();
            let snapshot = state.clone();
            let document = state
                .tasks
                .iter()
                .find(|task| task.id == id)
                .map(|task| state.task_document(task));
            drop(state);
            self.persist(&snapshot);
            document
        };
        let Some(document) = outcome else {
            return ToolOutcome::error("the task disappeared");
        };
        let settled = matches!(
            document["status"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        );
        self.events.publish(
            &scope.conversation_id,
            id,
            if settled {
                "task.settled"
            } else {
                "task.updated"
            },
            json!({"task":document}),
        );
        ToolOutcome::ok(json!({"ok":true,"task":document}).to_string())
    }

    fn team_board_update(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let task_id = arguments["task"].as_str().unwrap_or_default().trim();
        if task_id.is_empty() {
            return ToolOutcome::error("task is required");
        }
        let item_id = arguments
            .get("item")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        if let Some(status) = arguments.get("status").and_then(Value::as_str)
            && !crate::team::valid_status(status)
        {
            return ToolOutcome::error("unknown board item status");
        }
        let handoff_note = match crate::team::clean_handoff_note(arguments.get("handoffNote")) {
            Ok(note) => note,
            Err(error) => return ToolOutcome::error(error),
        };
        let outcome = {
            let mut state = self.lock_state();
            let Some(task) = state.tasks.iter().find(|task| task.id == task_id).cloned() else {
                return ToolOutcome::error("unknown task");
            };
            let task_owner = if task.marble_id.is_empty() {
                "marble"
            } else {
                task.marble_id.as_str()
            };
            let valid_owners = state
                .prism
                .marbles
                .iter()
                .map(|marble| marble.id.clone())
                .collect::<std::collections::HashSet<_>>();
            let valid_owner = |owner: &str| owner == "marble" || valid_owners.contains(owner);
            let now = now_millis();
            if !state
                .team_boards
                .iter()
                .any(|board| board.task_id == task_id)
            {
                state
                    .team_boards
                    .push(crate::team::TeamBoard::new(task_id, now));
            }
            let result = {
                let Some(board) = state
                    .team_boards
                    .iter_mut()
                    .find(|board| board.task_id == task_id)
                else {
                    return ToolOutcome::error("unknown task board");
                };
                if let Some(item_id) = item_id {
                    let existing = board.items.iter().find(|item| item.id == item_id).cloned();
                    let Some(existing) = existing else {
                        return ToolOutcome::error("unknown board item");
                    };
                    let controls_item = existing.owner_marble_id == marble.id
                        || marble.id == "lead"
                        || task_owner == marble.id;
                    if !controls_item {
                        return ToolOutcome::error("this board item belongs to another Marble");
                    }
                    let owner = arguments
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::trim);
                    if let Some(owner) = owner
                        && !valid_owner(owner)
                    {
                        return ToolOutcome::error("unknown owner Marble");
                    }
                    crate::team::update_item(
                        board,
                        item_id,
                        crate::team::TeamBoardItemUpdate {
                            owner,
                            title: arguments.get("title").and_then(Value::as_str),
                            status: arguments.get("status").and_then(Value::as_str),
                            blocked_on: arguments.get("blockedOn").and_then(Value::as_str),
                            handoff_note,
                        },
                        now,
                    )
                } else {
                    let owner = arguments
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|owner| !owner.is_empty())
                        .unwrap_or(marble.id.as_str());
                    if !valid_owner(owner) {
                        return ToolOutcome::error("unknown owner Marble");
                    }
                    if owner != marble.id && marble.id != "lead" && task_owner != marble.id {
                        return ToolOutcome::error(
                            "only Lead or the task owner can assign a board item to another Marble",
                        );
                    }
                    let title = arguments
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let id = crate::team::add_item(board, owner, title, now)
                        .map(|index| board.items[index].id.clone());
                    match id {
                        Ok(id) => crate::team::update_item(
                            board,
                            &id,
                            crate::team::TeamBoardItemUpdate {
                                status: arguments.get("status").and_then(Value::as_str),
                                blocked_on: arguments.get("blockedOn").and_then(Value::as_str),
                                handoff_note,
                                ..Default::default()
                            },
                            now,
                        ),
                        Err(error) => Err(error),
                    }
                }
            };
            match result {
                Ok(()) => {
                    let board = state
                        .team_boards
                        .iter()
                        .find(|board| board.task_id == task_id)
                        .cloned()
                        .expect("board exists after mutation");
                    state.bump();
                    Ok((board, state.clone()))
                }
                Err(error) => Err(error.to_string()),
            }
        };
        let (board, snapshot) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => return ToolOutcome::error(error),
        };
        self.persist(&snapshot);
        let document = board.document();
        self.publish_task_event(task_id, "task.updated");
        ToolOutcome::ok(json!({"ok":true,"board":document}).to_string())
    }

    fn worker_list(&self) -> ToolOutcome {
        let state = self.lock_state();
        ToolOutcome::ok(json!({"ok":true,"workers":state.worker_documents()}).to_string())
    }

    fn worker_control(&self, marble: &PrismMarble, arguments: &Value, stop: bool) -> ToolOutcome {
        let wanted = arguments["worker"].as_str().unwrap_or_default().trim();
        if wanted.is_empty() {
            return ToolOutcome::error("worker is required");
        }
        let message = if stop {
            arguments
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        } else {
            arguments["message"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        if !stop && message.is_empty() {
            return ToolOutcome::error("message is required");
        }
        let target = {
            let state = self.lock_state();
            state
                .worker_documents()
                .into_iter()
                .find(|worker| {
                    worker["id"].as_str() == Some(wanted)
                        || worker["marbleId"].as_str() == Some(wanted)
                        || state.prism.marbles.iter().any(|candidate| {
                            candidate.name.eq_ignore_ascii_case(wanted)
                                && worker["marbleId"].as_str() == Some(candidate.id.as_str())
                        })
                })
                .and_then(|worker| {
                    let task_id = worker["taskIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .rev()
                        .find(|id| {
                            state.tasks.iter().any(|task| {
                                task.id == *id
                                    && (matches!(task.status.as_str(), "queued" | "running")
                                        || (stop
                                            && matches!(
                                                task.status.as_str(),
                                                "waiting" | "blocked"
                                            )))
                            })
                        })?
                        .to_string();
                    Some((
                        worker["id"].as_str().unwrap_or_default().to_string(),
                        worker["marbleId"].as_str().unwrap_or_default().to_string(),
                        task_id,
                    ))
                })
        };
        let Some((target_worker, target_marble, task_id)) = target else {
            return ToolOutcome::error("that worker has no running task");
        };
        if target_marble != marble.id && marble.id != "lead" {
            return ToolOutcome::error("only Lead controls another Marble's workers");
        }
        if stop {
            let direct_cancel = {
                let mut state = self.lock_state();
                let cancellable = state
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id)
                    .is_some_and(|task| {
                        matches!(task.status.as_str(), "waiting" | "blocked")
                            || (task.id.starts_with("task-board-")
                                && task.status == "queued"
                                && state
                                    .task_details
                                    .iter()
                                    .find(|details| details.task_id == task.id)
                                    .is_none_or(|details| {
                                        details
                                            .progress
                                            .get("workerTaskId")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .is_empty()
                                    }))
                    });
                if !cancellable {
                    false
                } else {
                    state.set_task_status(&task_id, "cancelled");
                    state.record_task_control(&task_id, "stop", &message);
                    if let Some(worker) = state
                        .workers
                        .iter_mut()
                        .find(|worker| worker.id == target_worker)
                    {
                        worker.status = "stopped".into();
                        worker.updated_at = now_millis();
                    }
                    state.bump();
                    let snapshot = state.clone();
                    drop(state);
                    self.persist(&snapshot);
                    true
                }
            };
            if direct_cancel {
                if task_id.starts_with("task-board-") {
                    self.publish_board_task(&task_id, "task.settled");
                } else {
                    self.publish_task_event(&task_id, "task.settled");
                    self.publish_worker_event(&target_worker);
                }
                let state = self.lock_state();
                let worker = state
                    .worker_documents()
                    .into_iter()
                    .find(|worker| worker["id"].as_str() == Some(target_worker.as_str()))
                    .unwrap_or_else(
                        || json!({"id":target_worker,"marbleId":target_marble,"status":"stopped"}),
                    );
                return ToolOutcome::ok(json!({"ok":true,"worker":worker}).to_string());
            }
        }
        let (request, child_pebble) = {
            let state = self.lock_state();
            if task_id.starts_with("pebble-") {
                let details = state
                    .task_details
                    .iter()
                    .find(|details| details.task_id == task_id);
                let parent_id = details
                    .map(|details| details.parent_id.clone())
                    .unwrap_or_default();
                let child_id = details
                    .and_then(|details| details.progress.get("childTaskId").and_then(Value::as_str))
                    .map(str::to_owned)
                    .or_else(|| task_id.strip_prefix("pebble-").map(str::to_owned))
                    .unwrap_or_default();
                let parent = state.tasks.iter().find(|task| task.id == parent_id);
                if child_id.is_empty() || parent.is_none() {
                    return ToolOutcome::error("the pebble's parent turn is not running");
                }
                let parent = parent.unwrap();
                (
                    crate::conversation::SteerRequest {
                        conversation_id: parent.conversation_id.clone(),
                        task_id: parent.id.clone(),
                        text: message.clone(),
                        pebble: Some(crate::conversation::PebbleControlRequest {
                            task_id: child_id,
                            action: if stop { "stop".into() } else { "steer".into() },
                            text: message.clone(),
                        }),
                        delivery: None,
                    },
                    true,
                )
            } else {
                (
                    crate::conversation::SteerRequest {
                        conversation_id: state
                            .tasks
                            .iter()
                            .find(|task| task.id == task_id)
                            .map(|task| task.conversation_id.clone())
                            .unwrap_or_default(),
                        task_id: task_id.clone(),
                        text: message.clone(),
                        pebble: None,
                        delivery: None,
                    },
                    false,
                )
            }
        };
        let queued = if stop && !child_pebble {
            self.cancels.request(&task_id)
        } else {
            self.steer(&target_marble, request)
        };
        if !queued {
            return ToolOutcome::error("the worker lane is unavailable");
        }
        let snapshot = {
            let mut state = self.lock_state();
            state.record_task_control(&task_id, if stop { "stop" } else { "steer" }, &message);
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        if task_id.starts_with("task-board-") {
            self.publish_board_task(&task_id, "task.updated");
        } else {
            self.publish_task_event(&task_id, "task.updated");
        }
        self.publish_worker_event(&target_worker);
        self.events.publish(
            "",
            &task_id,
            if stop { "worker.stop" } else { "worker.steer" },
            json!({"worker":wanted,"taskId":task_id}),
        );
        let state = self.lock_state();
        let worker = state
            .worker_documents()
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(target_worker.as_str()))
            .unwrap_or_else(
                || json!({"id":target_worker,"marbleId":target_marble,"status":"running"}),
            );
        ToolOutcome::ok(json!({"ok":true,"worker":worker}).to_string())
    }

    fn memory_recall(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let query = arguments["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return ToolOutcome::error("query is required");
        }
        let kinds = arguments
            .get("kinds")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(8)
            .clamp(1, 50) as usize;
        let state = self.lock_state();
        let thread = state.task_threads.get(&scope.task_id).map(String::as_str);
        let shared_chat = crate::everyone::is_thread_scoped_session(&scope.conversation_id);
        let hits = state
            .memory
            .search(query, &kinds, Some(&marble.id), limit, thread, shared_chat);
        ToolOutcome::ok(json!({"hits":hits}).to_string())
    }

    fn memory_remember(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let text = arguments["text"].as_str().unwrap_or_default();
        let kind = arguments
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("fact");
        let metadata = arguments.get("metadata").cloned();
        let (outcome, snapshot) = {
            let mut state = self.lock_state();
            let outcome = state.memory.remember_with_metadata(
                text,
                kind,
                &scope.conversation_id,
                true,
                &marble.id,
                metadata,
            );
            if outcome.is_ok() {
                state.bump();
            }
            (outcome, state.clone())
        };
        match outcome {
            Ok(fact) => {
                self.persist(&snapshot);
                self.events.publish(
                    &scope.conversation_id,
                    &scope.task_id,
                    "memory",
                    json!({"remembered":fact.id,"kind":fact.kind}),
                );
                ToolOutcome::ok(json!({"ok":true,"memory":fact}).to_string())
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    /// Usage is local durable accounting plus the honest provider-quota shape.
    /// A fresh bounded Core status call supplies only the provider identity;
    /// no provider-quota numbers are inferred from local use.
    fn usage_get(&self, marble: &PrismMarble, root: &Path) -> ToolOutcome {
        let auth = self
            .core_binary
            .as_ref()
            .zip(self.data_dir())
            .and_then(|(binary, data)| {
                crate::core_ops::call(
                    binary,
                    root,
                    &data.join("core-ops").join("usage"),
                    "auth/status",
                    json!({}),
                )
                .ok()
            });
        let state = self.lock_state();
        let mut document = crate::usage::scoped_marble_usage(&state, &marble.id, auth.as_ref());
        document["ok"] = json!(true);
        ToolOutcome::ok(document.to_string())
    }

    fn transcript_search(&self, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let query = arguments["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return ToolOutcome::error("query is required");
        }
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(10)
            .clamp(1, 30) as usize;
        let conversation = arguments
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let before = arguments.get("before").and_then(Value::as_u64).unwrap_or(0);
        let state = self.lock_state();
        let shared_chat = crate::everyone::is_thread_scoped_session(&scope.conversation_id);
        let thread = state
            .task_threads
            .get(&scope.task_id)
            .map(String::as_str)
            .or_else(|| crate::everyone::scoped_thread(&scope.conversation_id));
        let hits = state
            .search_transcript(query, 100)
            .into_iter()
            .filter(|entry| conversation.is_empty() || entry.conversation_id == conversation)
            .filter(|entry| {
                !shared_chat
                    || state.shared_transcript_entry_visible(
                        entry,
                        &scope.conversation_id,
                        thread,
                    )
            })
            .filter(|entry| before == 0 || entry.at < before)
            .take(limit)
            .map(|entry| {
                let snippet: String = entry.text.chars().take(500).collect();
                json!({
                    "conversationId":entry.conversation_id,
                    "entryId":entry.id,
                    "turnId":entry.task_id,
                    "createdAt":entry.at,
                    "speaker":if entry.speaker.is_empty(){entry.kind.clone()}else{entry.speaker.clone()},
                    "snippet":snippet,
                })
            })
            .collect::<Vec<_>>();
        ToolOutcome::ok(json!({"hits":hits}).to_string())
    }

    fn connector_oauth_start(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let wanted = arguments["connector"].as_str().unwrap_or_default().trim();
        if wanted.is_empty() {
            return ToolOutcome::error("connector is required");
        }
        let connector = {
            let state = self.lock_state();
            state
                .connectors
                .iter()
                .find(|connector| {
                    connector.marble_id == marble.id
                        && (connector.id == wanted || connector.name.eq_ignore_ascii_case(wanted))
                })
                .cloned()
        };
        let Some(connector) = connector else {
            return ToolOutcome::error("unknown connector for this Marble");
        };
        if crate::oauth::OAuthProvider::for_connector_kind(&connector.kind).is_none() {
            return ToolOutcome::error("this connector does not use host-run OAuth");
        }
        let Some(store) = self.store.as_deref() else {
            return ToolOutcome::error("connector storage is unavailable");
        };
        let port = self.oauth_redirect_port();
        if port == 0 {
            return ToolOutcome::error("the Marble HTTP listener is not ready for OAuth");
        }
        let provider = crate::oauth::OAuthProvider::for_connector_kind(&connector.kind)
            .map(|provider| provider.callback_slug())
            .unwrap_or("oauth");
        let redirect_uri = format!("http://127.0.0.1:{port}/api/oauth/callback/{provider}");
        let (state_value, authorization_url, expires_at) =
            match crate::oauth::start_flow(store, &connector, &redirect_uri) {
                Ok(flow) => flow,
                Err(error) => return ToolOutcome::error(glass_redaction::redact_text(&error)),
            };
        let flow_id = format!("oauth-{}", crate::next_request_id());
        let (flow, snapshot) = {
            let mut state = self.lock_state();
            let now = now_millis();
            let superseded = state
                .oauth_flows
                .iter_mut()
                .filter(|flow| flow.connector_id == connector.id && flow.status == "pending")
                .map(|flow| {
                    flow.status = "cancelled".into();
                    flow.resolved_at = now;
                    (flow.id.clone(), flow.state.clone())
                })
                .collect::<Vec<_>>();
            for (old_id, old_state) in superseded {
                crate::oauth::clear_pending_secret(store, &old_state);
                state.resolve_human_actions("connectorOAuth", "oauthId", &old_id, "cancelled");
            }
            let flow = crate::accounts::OAuthFlowRecord {
                id: flow_id,
                connector_id: connector.id.clone(),
                marble_id: connector.marble_id.clone(),
                provider: connector.kind.clone(),
                authorization_url,
                state: state_value,
                redirect_uri,
                status: "pending".into(),
                account: None,
                error: String::new(),
                created_at: now,
                expires_at,
                resolved_at: 0,
            };
            state.oauth_flows.push(flow.clone());
            if let Some(stored) = state
                .connectors
                .iter_mut()
                .find(|stored| stored.id == connector.id)
            {
                stored.auth.status = "pending".into();
                stored.auth.message = "Finish sign-in in the inline browser frame.".into();
                stored.updated_at = now;
            }
            let action_conversation = if scope.conversation_id.is_empty() {
                scope_conversation_fallback(&state, &marble.id)
            } else {
                scope.conversation_id.clone()
            };
            state.push_human_action(
                "connectorOAuth",
                &format!("Connect {}", connector.name),
                "Open the authorization page inline and approve access. The host stores tokens only in its encrypted vault.",
                &action_conversation,
                &scope.task_id,
                json!({
                    "oauthId":flow.id,
                    "connectorId":connector.id,
                    "provider":connector.kind,
                }),
            );
            state.bump();
            (flow, state.clone())
        };
        self.persist(&snapshot);
        self.events.publish(
            "",
            "",
            "connector.oauth.started",
            json!({"oauthId":flow.id,"connectorId":connector.id}),
        );
        let mut response = flow.response();
        if let Some(display) = response.get_mut("display").and_then(Value::as_object_mut) {
            let session = self.desktop.as_ref().and_then(|desktop| {
                desktop.api_status()["sessionId"]
                    .as_str()
                    .filter(|session| !session.is_empty())
                    .map(str::to_owned)
            });
            display.insert("desktopSessionId".into(), json!(session));
        }
        self.open_connector_browser(marble, &flow);
        let deadline = flow.expires_at;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let now = now_millis();
            let (status, error, connector) = {
                let state = self.lock_state();
                let stored = state.oauth_flows.iter().find(|stored| stored.id == flow.id);
                let connector = stored.and_then(|stored| {
                    state
                        .connectors
                        .iter()
                        .find(|connector| connector.id == stored.connector_id)
                        .cloned()
                });
                (
                    stored
                        .map(|stored| stored.status.clone())
                        .unwrap_or_else(|| "cancelled".into()),
                    stored
                        .map(|stored| stored.error.clone())
                        .unwrap_or_default(),
                    connector,
                )
            };
            if status == "pending" {
                if now <= deadline {
                    continue;
                }
                self.expire_connector_oauth_flows();
                continue;
            }
            match status.as_str() {
                "completed" => {
                    if let Some(object) = response.as_object_mut() {
                        object.insert("status".into(), json!("completed"));
                        if let Some(connector) = connector {
                            object.insert("connector".into(), json!(connector));
                        }
                    }
                    return ToolOutcome::ok(response.to_string());
                }
                "cancelled" => {
                    return ToolOutcome::error("the person cancelled connector sign-in");
                }
                "expired" => return ToolOutcome::error("connector sign-in expired"),
                "failed" => {
                    let detail = error.trim();
                    if detail.is_empty() {
                        return ToolOutcome::error("connector sign-in failed");
                    }
                    return ToolOutcome::error(format!(
                        "connector sign-in failed: {}",
                        detail.chars().take(300).collect::<String>()
                    ));
                }
                _ => return ToolOutcome::error("connector sign-in did not complete"),
            }
        }
    }

    /// Expire due connector OAuth flows from an agent lane. The server has the
    /// same minute-level maintenance sweep, but a lane waiting on the owner
    /// must observe expiry promptly rather than up to a minute later.
    fn expire_connector_oauth_flows(&self) {
        let now = now_millis();
        let Some((expired, connectors, snapshot)) = ({
            let mut state = self.lock_state();
            let expired = crate::accounts::expire_oauth_flow_records(&mut state, now);
            if expired.is_empty() {
                None
            } else {
                let connectors = expired
                    .iter()
                    .filter_map(|(flow_id, _, connector_id)| {
                        state
                            .connectors
                            .iter()
                            .find(|connector| connector.id == *connector_id)
                            .cloned()
                            .map(|connector| (flow_id.clone(), connector))
                    })
                    .collect::<Vec<_>>();
                Some((expired, connectors, state.clone()))
            }
        }) else {
            return;
        };
        if let Some(store) = self.store.as_deref() {
            for (_, flow_state, _) in &expired {
                crate::oauth::clear_pending_secret(store, flow_state);
            }
        }
        self.persist(&snapshot);
        for (flow_id, connector) in &connectors {
            self.events.publish(
                "",
                "",
                "connector.oauth.resolved",
                json!({"connector":connector,"oauthId":flow_id}),
            );
        }
    }

    /// Close an OAuth handoff when the host cannot even dispatch its browser
    /// launch. Without this the owner would see a pending card until expiry
    /// for a failure the host already knows about.
    fn fail_connector_oauth_launch(&self, flow_id: &str) {
        crate::browser_handoff::resolve_browser_launch_failure(
            &self.state,
            self.store.as_deref(),
            &self.events,
            Some(flow_id),
            None,
        );
    }

    /// Open connector authorization in the same persistent headed profile the
    /// Marble uses for governed browsing. The authorization URL itself is not
    /// written to diagnostics or connector errors: it carries the OAuth CSRF
    /// state, and a browser launch failure only needs a safe generic cause.
    fn open_connector_browser(
        &self,
        marble: &PrismMarble,
        flow: &crate::accounts::OAuthFlowRecord,
    ) {
        let Some(browser) = self.browser.clone() else {
            self.fail_connector_oauth_launch(&flow.id);
            return;
        };
        let (profile, changed_snapshot) = {
            let mut state = self.lock_state();
            let mut created = false;
            if state
                .browser_profiles
                .iter()
                .all(|profile| profile.marble_id != marble.id)
            {
                let name = crate::accounts::default_profile_name(&marble.id);
                if let Ok(profile) = crate::accounts::new_browser_profile(&marble.id, &name) {
                    state.browser_profiles.push(profile);
                    state.bump();
                    created = true;
                }
            }
            let profile = state
                .browser_profiles
                .iter()
                .filter(|profile| profile.marble_id == marble.id)
                .max_by_key(|profile| {
                    (profile.last_used_at, profile.created_at, profile.id.clone())
                })
                .map(|profile| profile.path_safe_name.clone());
            let changed = created.then(|| state.clone());
            (profile, changed)
        };
        let Some(profile) = profile else {
            self.fail_connector_oauth_launch(&flow.id);
            return;
        };
        if let Some(snapshot) = changed_snapshot {
            self.persist(&snapshot);
        }
        let mut options = crate::browser::BrowserSessionOptions {
            profile: Some(profile),
            headed: true,
            context: Some(flow.id.clone()),
            ..Default::default()
        };
        if let Some(desktop) = &self.desktop {
            desktop.ensure_background();
            let status = desktop.api_status();
            options.display = status
                .get("displayId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| std::env::var("DISPLAY").ok());
            options.xauthority = status
                .get("xauthorityPath")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("XAUTHORITY").map(std::path::PathBuf::from));
        }
        let workspace = self
            .store
            .as_deref()
            .and_then(|store| store.data_dir().map(std::path::PathBuf::from))
            .unwrap_or_else(|| std::env::temp_dir().join("glass-marble-browser"))
            .join("host-browser")
            .join(&marble.id);
        if std::fs::create_dir_all(&workspace).is_err() {
            self.fail_connector_oauth_launch(&flow.id);
            return;
        }
        let state = std::sync::Arc::clone(&self.state);
        let store = self.store.clone();
        let events = self.events.clone();
        let flow_id = flow.id.clone();
        let url = flow.authorization_url.clone();
        std::thread::spawn(move || {
            let result = browser.call_with_options(
                &workspace,
                "browser_navigate",
                json!({"url":url}),
                &[],
                &options,
            );
            let failed = match &result {
                Err(_) => true,
                Ok(value) => value["isError"] == true,
            };
            if !failed {
                return;
            }
            crate::browser_handoff::resolve_browser_launch_failure(
                &state,
                store.as_deref(),
                &events,
                Some(&flow_id),
                None,
            );
        });
    }

    fn wait_for_sign_in_handoff_status(
        &self,
        handoff: &crate::accounts::SignInHandoffRecord,
    ) -> &'static str {
        let deadline = handoff.expires_at;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let now = now_millis();
            let (status, snapshot) = {
                let mut state = self.lock_state();
                let mut expired = false;
                if let Some(stored) = state
                    .sign_in_handoffs
                    .iter_mut()
                    .find(|stored| stored.id == handoff.id)
                    && crate::accounts::handoff_open(&stored.status)
                    && stored.expires_at <= now
                {
                    stored.status = "expired".into();
                    stored.resolved_at = now;
                    expired = true;
                }
                if expired {
                    state.resolve_human_actions(
                        "signInHandoff",
                        "signInHandoffId",
                        &handoff.id,
                        "expired",
                    );
                    state.bump();
                }
                let status = state
                    .sign_in_handoffs
                    .iter()
                    .find(|stored| stored.id == handoff.id)
                    .map(|stored| stored.status.clone())
                    .unwrap_or_else(|| "cancelled".into());
                (status, expired.then(|| state.clone()))
            };
            if let Some(snapshot) = snapshot {
                self.persist(&snapshot);
            }
            match status.as_str() {
                "completed" => return "completed",
                "cancelled" => return "cancelled",
                "expired" => return "expired",
                _ if now > deadline => return "expired",
                _ => {}
            }
        }
    }

    /// Raise the existing inline sign-in handoff for a conservative,
    /// browser-generated owner-only security challenge. Unlike an interactive
    /// sign-in request, the page already contains the challenge, so this must
    /// not navigate away from it or open a replacement origin tab.
    pub(crate) fn browser_security_challenge_handoff(
        self: &Arc<Self>,
        owner: &str,
        scope: &ToolScope,
        challenge: crate::browser_challenge::BrowserSecurityChallenge,
    ) -> ToolOutcome {
        let Some(marble) = self.marble_by_id(owner) else {
            return ToolOutcome::error("this Marble was removed from the roster");
        };
        let (handoff, snapshot, created) = {
            let mut state = self.lock_state();
            if state
                .browser_profiles
                .iter()
                .all(|profile| profile.marble_id != marble.id)
            {
                let name = crate::accounts::default_profile_name(&marble.id);
                if let Ok(profile) = crate::accounts::new_browser_profile(&marble.id, &name) {
                    state.browser_profiles.push(profile);
                }
            }
            let Some(index) = state
                .browser_profiles
                .iter()
                .position(|profile| {
                    profile.marble_id == marble.id
                        && challenge
                            .profile
                            .as_deref()
                            .is_none_or(|active| profile.path_safe_name == active)
                })
                .or_else(|| {
                    state
                        .browser_profiles
                        .iter()
                        .position(|profile| profile.marble_id == marble.id)
                })
            else {
                return ToolOutcome::error("browser profile storage is unavailable");
            };
            state.browser_profiles[index].last_used_at = now_millis();
            let profile = state.browser_profiles[index].clone();
            if let Some(existing) = state
                .sign_in_handoffs
                .iter()
                .find(|stored| {
                    crate::accounts::handoff_open(&stored.status)
                        && stored.profile_id == profile.id
                        && stored.origin == challenge.origin
                        && stored.conversation_id == scope.conversation_id
                        && stored.task_id == scope.task_id
                })
                .cloned()
            {
                (existing, state.clone(), false)
            } else {
                let mut handoff = crate::accounts::new_sign_in_handoff(
                    &marble.id,
                    &profile.id,
                    &challenge.origin,
                    Some(&scope.conversation_id),
                    Some(&scope.task_id),
                );
                if let Some(desktop) = &self.desktop {
                    let status = desktop.api_status();
                    handoff.desktop_session_id = status["sessionId"]
                        .as_str()
                        .filter(|session| !session.is_empty())
                        .map(str::to_owned);
                    if status["available"].as_bool().unwrap_or(false) {
                        handoff.status = "active".into();
                    }
                }
                let host = sign_in_host(&handoff.origin);
                let (title, body) = match challenge.kind {
                    crate::browser_challenge::BrowserSecurityChallengeKind::Captcha => (
                        "Your turn: security check".to_owned(),
                        format!(
                            "Marble reached a captcha or anti-bot challenge on {host}. Complete it in the live browser frame; Marble will wait and will not try to solve it."
                        ),
                    ),
                    crate::browser_challenge::BrowserSecurityChallengeKind::TwoFactor => (
                        "Your turn: verification code".to_owned(),
                        format!(
                            "Marble reached a required one-time verification code on {host}. Enter it yourself in the live browser frame; Marble will wait and will not type the code."
                        ),
                    ),
                    crate::browser_challenge::BrowserSecurityChallengeKind::Passkey => (
                        "Your turn: passkey or security key".to_owned(),
                        format!(
                            "Marble reached required passkey or security-key verification on {host}. Complete it yourself in the live browser frame; Marble will wait."
                        ),
                    ),
                };
                state.sign_in_handoffs.push(handoff.clone());
                state.push_human_action(
                    "signInHandoff",
                    &title,
                    &body,
                    &scope.conversation_id,
                    &scope.task_id,
                    json!({
                        "signInHandoffId":handoff.id,
                        "profileId":handoff.profile_id,
                        "origin":handoff.origin,
                        "reason":challenge.kind.as_str(),
                    }),
                );
                state.bump();
                (handoff, state.clone(), true)
            }
        };
        if created {
            self.persist(&snapshot);
            self.events.publish(
                &scope.conversation_id,
                &scope.task_id,
                "signInHandoff.created",
                json!({"handoff":handoff}),
            );
        }
        match self.wait_for_sign_in_handoff_status(&handoff) {
            "completed" => ToolOutcome::ok(
                json!({"ok":true,"status":"completed","handoffId":handoff.id,"origin":handoff.origin})
                    .to_string(),
            ),
            "cancelled" => {
                ToolOutcome::error("the person cancelled the browser security handoff")
            }
            _ => ToolOutcome::error("the browser security handoff expired"),
        }
    }

    fn browser_sign_in_handoff(
        &self,
        marble: &PrismMarble,
        root: &Path,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let origin = match crate::accounts::normalize_origin(
            arguments["origin"].as_str().unwrap_or_default(),
        ) {
            Ok(origin) => origin,
            Err(error) => return ToolOutcome::error(error),
        };
        let prompt = arguments["prompt"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(1000)
            .collect::<String>();
        let Some(browser) = self.browser.as_ref() else {
            return ToolOutcome::error("browser session is unavailable");
        };
        let (profile, handoff, snapshot) = {
            let mut state = self.lock_state();
            if state
                .browser_profiles
                .iter()
                .all(|profile| profile.marble_id != marble.id)
            {
                let name = crate::accounts::default_profile_name(&marble.id);
                if let Ok(profile) = crate::accounts::new_browser_profile(&marble.id, &name) {
                    state.browser_profiles.push(profile);
                }
            }
            let Some(index) = state
                .browser_profiles
                .iter()
                .position(|profile| profile.marble_id == marble.id)
            else {
                return ToolOutcome::error("browser profile storage is unavailable");
            };
            state.browser_profiles[index].last_used_at = now_millis();
            let profile = state.browser_profiles[index].clone();
            let mut handoff = crate::accounts::new_sign_in_handoff(
                &marble.id,
                &profile.id,
                &origin,
                Some(&scope.conversation_id),
                Some(&scope.task_id),
            );
            if let Some(desktop) = &self.desktop {
                let status = desktop.api_status();
                handoff.desktop_session_id = status["sessionId"]
                    .as_str()
                    .filter(|session| !session.is_empty())
                    .map(str::to_owned);
                if status["available"].as_bool().unwrap_or(false) {
                    handoff.status = "active".into();
                }
            }
            state.sign_in_handoffs.push(handoff.clone());
            let body = if prompt.is_empty() {
                format!(
                    "Marble needs the signed-in browser session for {}. Use the inline browser frame; passwords and codes stay with you.",
                    handoff.origin
                )
            } else {
                prompt.clone()
            };
            state.push_human_action(
                "signInHandoff",
                &format!("Sign in to {}", sign_in_host(&handoff.origin)),
                &body,
                &scope.conversation_id,
                &scope.task_id,
                json!({
                    "signInHandoffId":handoff.id,
                    "profileId":handoff.profile_id,
                    "origin":handoff.origin,
                }),
            );
            state.bump();
            (profile, handoff, state.clone())
        };
        let status = self.desktop.as_ref().map(|desktop| desktop.api_status());
        let display = status
            .as_ref()
            .and_then(|status| status["displayId"].as_str())
            .map(str::to_owned)
            .or_else(|| std::env::var("DISPLAY").ok());
        let xauthority = status
            .as_ref()
            .and_then(|status| status["xauthorityPath"].as_str())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("XAUTHORITY").map(PathBuf::from));
        let options = crate::browser::BrowserSessionOptions {
            profile: Some(profile.path_safe_name.clone()),
            headed: display.is_some(),
            display,
            xauthority,
            context: Some(handoff.id.clone()),
        };
        let (restricted, hosts) = snapshot.control.browser_policy();
        let navigation = browser.execute_configured_with_options(
            root,
            "glass.browser.navigate",
            json!({"url":origin}),
            restricted,
            &hosts,
            &options,
        );
        if navigation.is_error {
            crate::browser_handoff::resolve_browser_launch_failure(
                &self.state,
                self.store.as_deref(),
                &self.events,
                None,
                Some(&handoff.id),
            );
            return ToolOutcome::error(format!(
                "the sign-in page could not be opened: {}",
                navigation.text
            ));
        }
        self.persist(&snapshot);
        self.events.publish(
            &scope.conversation_id,
            &scope.task_id,
            "signInHandoff.created",
            json!({"handoff":handoff}),
        );
        match self.wait_for_sign_in_handoff_status(&handoff) {
            "completed" => ToolOutcome::ok(
                json!({"ok":true,"status":"completed","handoffId":handoff.id,"origin":handoff.origin})
                    .to_string(),
            ),
            "cancelled" => {
                ToolOutcome::error("the person cancelled the browser sign-in handoff")
            }
            _ => ToolOutcome::error("the browser sign-in handoff expired"),
        }
    }

    fn channel_list(&self, marble: &PrismMarble) -> ToolOutcome {
        let state = self.lock_state();
        let channels: Vec<Value> = state
            .channels
            .iter()
            .filter(|channel| channel.marble_id == marble.id)
            .map(crate::channels::Channel::document)
            .collect();
        if channels.is_empty() {
            return ToolOutcome::ok(
                "No channels are configured for you yet. The person can add one from Marble's channel settings.",
            );
        }
        ToolOutcome::ok(json!({"channels":channels}).to_string())
    }

    /// Create one agent-owned exact draft. The network send is deliberately
    /// impossible here: only the owner approval route can move the draft into
    /// the connector send path.
    fn create_agent_channel_draft(
        &self,
        marble: &PrismMarble,
        arguments: &Value,
    ) -> Result<(crate::channels::ChannelDraft, crate::state::ProductState), String> {
        let reference = arguments["channel"].as_str().unwrap_or_default().trim();
        if reference.is_empty() {
            return Err("channel is required".into());
        }
        let body = arguments["body"]
            .as_str()
            .ok_or_else(|| "body is required".to_string())?;
        let mut state = self.lock_state();
        let Some(channel) = crate::channels::channel_by_ref(&state, &marble.id, reference) else {
            return Err("unknown channel for this Marble".into());
        };
        if !channel.enabled {
            return Err("this channel is disabled".into());
        }
        let draft = crate::channels::build_draft(
            &state,
            &channel,
            "agent",
            arguments["target"].as_str(),
            arguments["subject"].as_str(),
            body,
        )?;
        state.channel_drafts.push(draft.clone());
        crate::channels::prune_channel_drafts(&mut state);
        state.bump();
        Ok((draft, state.clone()))
    }

    fn channel_draft(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        match self.create_agent_channel_draft(marble, arguments) {
            Ok((draft, snapshot)) => {
                self.persist(&snapshot);
                self.events.publish(
                    "",
                    "",
                    "channel.draft.created",
                    json!({"draft":crate::channels::draft_document(&draft)}),
                );
                ToolOutcome::ok(
                    json!({"ok":true,"sent":false,"draft":crate::channels::draft_document(&draft)})
                        .to_string(),
                )
            }
            Err(error) => ToolOutcome::error(error),
        }
    }

    /// Surface the exact durable draft as an inline owner decision. This
    /// function returns before the decision; approval is a host route, not a
    /// tool approval unattended mode can answer.
    fn channel_send(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let mut created_draft = None;
        let draft = if let Some(draft_id) = arguments["draftId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let state = self.lock_state();
            let Some(draft) = state
                .channel_drafts
                .iter()
                .find(|draft| draft.id == draft_id)
                .cloned()
            else {
                return ToolOutcome::error("unknown channel draft");
            };
            if draft.marble_id != marble.id {
                return ToolOutcome::error("this draft belongs to another Marble");
            }
            draft
        } else {
            match self.create_agent_channel_draft(marble, arguments) {
                Ok((draft, snapshot)) => {
                    self.persist(&snapshot);
                    self.events.publish(
                        "",
                        "",
                        "channel.draft.created",
                        json!({"draft":crate::channels::draft_document(&draft)}),
                    );
                    created_draft = Some(draft.clone());
                    draft
                }
                Err(error) => return ToolOutcome::error(error),
            }
        };
        if !draft.approvable() {
            return ToolOutcome::error(format!(
                "draft `{}` is {}; edit it back to draft before asking for approval again",
                draft.id, draft.status
            ));
        }
        let (action, snapshot, channel, already_pending, draft) = {
            let mut state = self.lock_state();
            let Some(current) = state
                .channel_drafts
                .iter()
                .find(|current| current.id == draft.id)
                .cloned()
            else {
                return ToolOutcome::error("unknown channel draft");
            };
            if current != draft {
                return ToolOutcome::error(
                    "the draft changed before confirmation; ask for approval again",
                );
            }
            let draft = current;
            if !draft.approvable() {
                return ToolOutcome::error(format!(
                    "draft `{}` is {}; edit it back to draft before asking for approval again",
                    draft.id, draft.status
                ));
            }
            let Some(channel) = state
                .channels
                .iter()
                .find(|channel| channel.id == draft.channel_id)
                .cloned()
            else {
                return ToolOutcome::error("the draft's channel no longer exists");
            };
            if !channel.enabled {
                return ToolOutcome::error("this channel is disabled");
            }
            if crate::channels::has_pending_confirmation(&state, &draft.id) {
                (None, state.clone(), channel, true, draft)
            } else {
                let (title, body) = crate::channels::confirmation_copy(&draft, &channel);
                let action_conversation = if scope.conversation_id.is_empty() {
                    scope_conversation_fallback(&state, &marble.id)
                } else {
                    scope.conversation_id.clone()
                };
                let action = state.push_human_action(
                    "sendConfirmation",
                    &title,
                    &body,
                    &action_conversation,
                    &scope.task_id,
                    crate::channels::confirmation_payload(&draft),
                );
                state.bump();
                (Some(action), state.clone(), channel, false, draft)
            }
        };
        if created_draft.is_none() || !already_pending {
            self.persist(&snapshot);
        }
        if let Some(action) = action {
            self.events.publish(
                &action.conversation_id,
                &scope.task_id,
                "channel.sendConfirmation.created",
                json!({
                    "draftId":draft.id,
                    "channelId":channel.id,
                    "action":action,
                }),
            );
        }
        ToolOutcome::ok(
            json!({
                "ok":true,
                "sent":false,
                "status":"pendingConfirmation",
                "alreadyPending":already_pending,
                "draftId":draft.id,
                "message":"Nothing has been sent. The owner must approve this exact draft inline first."
            })
            .to_string(),
        )
    }

    /// Create one durable Page in the caller Marble's current conversation.
    /// The tool is synchronous because a Page is local product content; sharing
    /// only creates the opaque public-link capability in the same document.
    fn page_create(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let Some(title) = arguments["title"].as_str() else {
            return ToolOutcome::error("title is required");
        };
        let Some(kind) = arguments["kind"].as_str() else {
            return ToolOutcome::error("kind is required");
        };
        let blocks = match crate::pages::parse_blocks(arguments.get("blocks")) {
            Ok(blocks) => blocks,
            Err(error) => return ToolOutcome::error(error),
        };
        let visibility = match arguments.get("visibility") {
            None | Some(Value::Null) => None,
            Some(Value::String(visibility)) => Some(visibility.as_str()),
            Some(_) => return ToolOutcome::error("visibility must be private or shared"),
        };
        let (page, snapshot) = {
            let mut state = self.lock_state();
            if state.pages.len() >= crate::pages::MAX_PAGES {
                return ToolOutcome::error(format!(
                    "the host keeps at most {} Pages; update or delete one first",
                    crate::pages::MAX_PAGES
                ));
            }
            let conversation_id = if scope.conversation_id.is_empty() {
                scope_conversation_fallback(&state, &marble.id)
            } else {
                scope.conversation_id.clone()
            };
            let page = match crate::pages::build_page(
                &marble.id,
                &conversation_id,
                title,
                kind,
                blocks,
                visibility,
            ) {
                Ok(page) => page,
                Err(error) => return ToolOutcome::error(error),
            };
            state.pages.push(page.clone());
            state.bump();
            (page, state.clone())
        };
        self.persist(&snapshot);
        self.events
            .publish("", "", "page.created", json!({"page":page.document()}));
        ToolOutcome::ok(json!({"ok":true,"page":page.document()}).to_string())
    }

    /// Revision-checked Page update. A Marble may update only its own Pages;
    /// the owner HTTP route remains the cross-roster management surface.
    fn page_update(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let id = arguments["id"].as_str().unwrap_or_default().trim();
        if id.is_empty() {
            return ToolOutcome::error("id is required");
        }
        let Some(revision) = arguments["revision"].as_u64() else {
            return ToolOutcome::error("revision is required");
        };
        let title = match arguments.get("title") {
            None => None,
            Some(Value::Null) => None,
            Some(Value::String(title)) => Some(title.as_str()),
            Some(_) => return ToolOutcome::error("title must be a string"),
        };
        let blocks = match arguments.get("blocks") {
            None => None,
            Some(value) => match crate::pages::parse_blocks(Some(value)) {
                Ok(blocks) => Some(blocks),
                Err(error) => return ToolOutcome::error(error),
            },
        };
        let visibility = match arguments.get("visibility") {
            None => None,
            Some(Value::Null) => None,
            Some(Value::String(visibility)) => Some(visibility.as_str()),
            Some(_) => return ToolOutcome::error("visibility must be private or shared"),
        };
        let (page, snapshot, changed) = {
            let mut state = self.lock_state();
            let Some(index) = state.pages.iter().position(|page| page.id == id) else {
                return ToolOutcome::error("unknown Page");
            };
            if state.pages[index].marble_id != marble.id {
                return ToolOutcome::error("this Page belongs to another Marble");
            }
            if state.pages[index].revision != revision {
                return ToolOutcome::error(
                    "the Page changed; fetch it again and retry with the current revision",
                );
            }
            let changed = match crate::pages::apply_update(
                &mut state.pages[index],
                title,
                blocks,
                visibility,
            ) {
                Ok(changed) => changed,
                Err(error) => return ToolOutcome::error(error),
            };
            if changed {
                state.bump();
            }
            (
                state.pages[index].clone(),
                changed.then(|| state.clone()),
                changed,
            )
        };
        if let Some(snapshot) = snapshot {
            self.persist(&snapshot);
            self.events
                .publish("", "", "page.updated", json!({"page":page.document()}));
        }
        ToolOutcome::ok(json!({"ok":true,"changed":changed,"page":page.document()}).to_string())
    }

    fn page_list(&self, marble: &PrismMarble) -> ToolOutcome {
        let state = self.lock_state();
        let mut pages: Vec<Value> = state
            .pages
            .iter()
            .filter(|page| page.marble_id == marble.id)
            .map(crate::pages::Page::summary)
            .collect();
        pages.sort_by(|left, right| {
            (
                right["updatedAt"].as_u64().unwrap_or_default(),
                right["createdAt"].as_u64().unwrap_or_default(),
            )
                .cmp(&(
                    left["updatedAt"].as_u64().unwrap_or_default(),
                    left["createdAt"].as_u64().unwrap_or_default(),
                ))
        });
        ToolOutcome::ok(json!({"pages":pages}).to_string())
    }

    /// Generate an image inside Core, where the provider credential lives, and
    /// move only the resulting bytes into Marble's attachment store. The
    /// temporary workspace file exists solely because runtime frames are bounded.
    fn media_generate_image(
        &self,
        marble: &PrismMarble,
        root: &Path,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let Some(binary) = self.core_binary.clone() else {
            return ToolOutcome::error(
                "image generation is unavailable because the host has no Core binary configured",
            );
        };
        let Some(data) = self.data_dir() else {
            return ToolOutcome::error("this host keeps no attachments");
        };
        let workspace_root = {
            let state = self.lock_state();
            desktop_workspace(&state, self.store.as_deref(), scope, root)
        };
        let workspace = match workspace_root.canonicalize() {
            Ok(workspace) => workspace,
            Err(_) => return ToolOutcome::error("the Marble workspace is unavailable"),
        };
        let output = format!(".marble-media/generated-{}.img", crate::next_request_id());
        let storage = data.join("core-ops").join("media");
        let result = crate::core_ops::call_with_timeout(
            &binary,
            &workspace,
            &storage,
            "media/generate_image",
            json!({
                "prompt": arguments["prompt"].as_str().unwrap_or_default(),
                "size": arguments["size"].as_str().unwrap_or_default(),
                "purpose": arguments["purpose"].as_str().unwrap_or_default(),
                "outputPath": output.as_str(),
                "workspace": workspace.to_string_lossy(),
            }),
            std::time::Duration::from_secs(130),
        );
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                cleanup_generated_image(&workspace, &output);
                return ToolOutcome::error(error);
            }
        };
        let width = result["width"].as_u64().unwrap_or_default();
        let height = result["height"].as_u64().unwrap_or_default();
        let media_type = result["mediaType"].as_str().unwrap_or_default();
        if result["ok"].as_bool() != Some(true)
            || result["path"].as_str() != Some(output.as_str())
            || width == 0
            || height == 0
            || !matches!(media_type, "image/png" | "image/jpeg" | "image/webp")
        {
            cleanup_generated_image(&workspace, &output);
            return ToolOutcome::error("Core returned an invalid generated-image result");
        }
        let generated = workspace.join(&output);
        let bytes = match validated_generated_image(&generated, media_type, width, height) {
            Ok(bytes) => bytes,
            Err(error) => {
                cleanup_generated_image(&workspace, &output);
                return ToolOutcome::error(error);
            }
        };
        cleanup_generated_image(&workspace, &output);
        if bytes.len() as u64 != result["bytes"].as_u64().unwrap_or_default() {
            return ToolOutcome::error("the generated image bytes did not match Core's metadata");
        }
        let extension = match media_type {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            _ => "webp",
        };
        let record = match self.keep_attachment(
            scope,
            &format!("generated-image.{extension}"),
            Some(media_type),
            &bytes,
        ) {
            Ok(record) => record,
            Err(error) => return ToolOutcome::error(error),
        };
        let usage = &result["usage"];
        let number = |key: &str| usage[key].as_u64().unwrap_or_default();
        let usage = json!({
            "inputTokens": number("inputTokens"),
            "outputTokens": number("outputTokens"),
            "cachedInputTokens": number("cachedInputTokens"),
            "reasoningTokens": number("reasoningTokens"),
            "totalTokens": number("totalTokens"),
            "costMicros": number("costMicros"),
            "costUnknown": usage["costUnknown"].as_bool().unwrap_or(true),
        });
        if !scope.task_id.is_empty() {
            let snapshot = {
                let mut state = self.lock_state();
                let entry = state.task_usage.entry(scope.task_id.clone()).or_default();
                entry.note_marble(&marble.id);
                entry.add_usage(
                    usage["inputTokens"].as_u64().unwrap_or(0),
                    usage["outputTokens"].as_u64().unwrap_or(0),
                    usage["cachedInputTokens"].as_u64().unwrap_or(0),
                    0,
                    usage["reasoningTokens"].as_u64().unwrap_or(0),
                    usage["costMicros"].as_u64().unwrap_or(0),
                    !usage["costUnknown"].as_bool().unwrap_or(true),
                    now_millis(),
                );
                state.bump();
                state.clone()
            };
            self.persist(&snapshot);
        }
        ToolOutcome::ok(
            json!({
                "ok": true,
                "image": {
                    "id": record.id,
                    "url": record.url(),
                    "width": width,
                    "height": height,
                    "mediaType": media_type,
                    "usage": usage,
                }
            })
            .to_string(),
        )
    }

    fn media_upload_drive(
        &self,
        marble: &PrismMarble,
        root: &Path,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let Some(store) = self.store.clone() else {
            return ToolOutcome::error("connector storage is unavailable");
        };
        let workspace_root = {
            let state = self.lock_state();
            desktop_workspace(&state, self.store.as_deref(), scope, root)
        };
        let workspace = match workspace_root.canonicalize() {
            Ok(workspace) => workspace,
            Err(_) => return ToolOutcome::error("the Marble workspace is unavailable"),
        };
        let prepared = {
            let state = self.lock_state();
            crate::media::prepare_drive_upload(
                &state,
                &store,
                &workspace,
                Some(scope),
                &marble.id,
                arguments,
            )
        };
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return ToolOutcome::error(error),
        };
        let grant_index = crate::connectors::grant_allows(&prepared.connector, "send");
        let snapshot = {
            let mut state = self.lock_state();
            if let Some(stored) = state
                .connectors
                .iter_mut()
                .find(|stored| stored.id == prepared.connector.id)
            {
                if let Some(grant_index) = grant_index
                    && let Some(grant) = stored.grants.get_mut(grant_index)
                {
                    grant.uses = grant.uses.saturating_add(1);
                }
                stored.updated_at = now_millis();
                state.bump();
            }
            state.clone()
        };
        self.persist(&snapshot);

        let upload_id = format!("upload-{}", crate::next_request_id());
        let result = crate::media::run_drive_upload(
            &store,
            prepared.clone(),
            &self.events,
            &scope.conversation_id,
            &scope.task_id,
            &upload_id,
        );
        let snapshot = {
            let mut state = self.lock_state();
            if let Some(stored) = state
                .connectors
                .iter_mut()
                .find(|stored| stored.id == prepared.connector.id)
            {
                stored.last_sync_at = Some(now_millis());
                stored.updated_at = now_millis();
                match &result {
                    Ok(_) => {
                        stored.last_error.clear();
                        stored.auth.status = "connected".into();
                        stored.auth.message.clear();
                    }
                    Err(error) => {
                        stored.last_error = glass_redaction::redact_text(error)
                            .chars()
                            .take(500)
                            .collect();
                        stored.auth.status = "error".into();
                        stored.auth.message = stored.last_error.clone();
                    }
                }
                state.bump();
            }
            state.clone()
        };
        self.persist(&snapshot);
        match result {
            Ok(file) => ToolOutcome::ok(json!({"ok":true,"file":file}).to_string()),
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn connector_list(&self, marble: &PrismMarble) -> ToolOutcome {
        let state = self.lock_state();
        let connectors: Vec<&crate::connectors::Connector> = state
            .connectors
            .iter()
            .filter(|connector| connector.marble_id == marble.id)
            .collect();
        if connectors.is_empty() {
            return ToolOutcome::ok(
                "No connectors are configured for you yet. The person can add one from Marble's connector settings.",
            );
        }
        ToolOutcome::ok(json!({"connectors": connectors}).to_string())
    }

    fn connector_call(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let wanted = arguments["connector"].as_str().unwrap_or_default().trim();
        let tool = arguments["tool"].as_str().unwrap_or_default().trim();
        if wanted.is_empty() || tool.is_empty() {
            return ToolOutcome::error("connector and tool are required");
        }
        let arguments_value = arguments
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments_value.is_object() || arguments_value.to_string().len() > 64 * 1024 {
            return ToolOutcome::error("connector arguments must be a bounded JSON object");
        }
        let resolution = {
            let state = self.lock_state();
            let connector = state.connectors.iter().find(|connector| {
                connector.marble_id == marble.id
                    && (connector.id == wanted || connector.name.eq_ignore_ascii_case(wanted))
            });
            connector.map(|connector| {
                let description = connector
                    .tools
                    .iter()
                    .find(|item| item.name == tool)
                    .map(|item| item.description.clone())
                    .unwrap_or_default();
                let scope = crate::connectors::required_connector_scope(tool, &description);
                (connector.clone(), scope)
            })
        };
        let Some((connector, scope)) = resolution else {
            return ToolOutcome::error("unknown connector for this Marble");
        };
        if !connector.enabled {
            return ToolOutcome::error("this connector is disabled");
        }
        let Some(grant_index) = crate::connectors::grant_allows(&connector, scope) else {
            return ToolOutcome::error(format!(
                "connector `{}` requires the `{scope}` grant",
                connector.name
            ));
        };
        let Some(store) = self.store.as_deref() else {
            return ToolOutcome::error("connector storage is unavailable");
        };
        let snapshot = {
            let mut state = self.lock_state();
            if let Some(stored) = state
                .connectors
                .iter_mut()
                .find(|stored| stored.id == connector.id)
                && let Some(grant) = stored.grants.get_mut(grant_index)
            {
                grant.uses = grant.uses.saturating_add(1);
                stored.updated_at = now_millis();
            }
            // Credentials are referenced anywhere in the connector shape —
            // the top-level ref or inside transport env/headers — so usage
            // tracking scans the whole configuration rather than one field.
            for credential_id in crate::connectors::credential_references(&connector) {
                if let Some(credential) = state
                    .credentials
                    .iter_mut()
                    .find(|credential| credential.id == credential_id)
                {
                    credential.last_used_at = Some(now_millis());
                }
            }
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        let result =
            match crate::oauth::call_connector_tool(store, &connector, tool, &arguments_value) {
                Ok(Some(result)) => Ok(result),
                Ok(None) => crate::connectors::call_bridge_tool(
                    store,
                    &marble.id,
                    &connector,
                    tool,
                    &arguments_value,
                ),
                Err(error) => Err(error),
            };
        let snapshot = {
            let mut state = self.lock_state();
            if let Some(stored) = state
                .connectors
                .iter_mut()
                .find(|stored| stored.id == connector.id)
            {
                stored.last_sync_at = Some(now_millis());
                stored.updated_at = now_millis();
                match &result {
                    Ok(_) => {
                        stored.last_error.clear();
                        stored.auth.status = "connected".into();
                        stored.auth.message.clear();
                    }
                    Err(error) => {
                        stored.last_error = glass_redaction::redact_text(error)
                            .chars()
                            .take(500)
                            .collect();
                        stored.auth.status = "error".into();
                        stored.auth.message = stored.last_error.clone();
                    }
                }
                state.bump();
            }
            state.clone()
        };
        self.persist(&snapshot);
        match result {
            Ok(output) => ToolOutcome::ok(output),
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn skill_save(
        &self,
        marble: &PrismMarble,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        use base64::Engine;
        let normalize_skill_text =
            |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = normalize_skill_text(arguments["name"].as_str().unwrap_or_default());
        let when_to_use = normalize_skill_text(arguments["whenToUse"].as_str().unwrap_or_default());
        let Some(steps) = arguments["steps"].as_array() else {
            return ToolOutcome::error("steps must be an array");
        };
        let steps: Vec<String> = steps
            .iter()
            .filter_map(Value::as_str)
            .map(normalize_skill_text)
            .collect();
        let mut files = Vec::new();
        if let Some(items) = arguments.get("files").and_then(Value::as_array) {
            if items.len() > crate::skills::MAX_SKILL_FILES {
                return ToolOutcome::error(format!(
                    "a skill carries at most {} files",
                    crate::skills::MAX_SKILL_FILES
                ));
            }
            for item in items {
                let path = item["path"].as_str().unwrap_or_default();
                let encoded = item["contentBase64"].as_str().unwrap_or_default();
                let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
                    Ok(bytes) => bytes,
                    Err(_) => return ToolOutcome::error(format!("{path} is not valid base64")),
                };
                if files.iter().any(|(other, _, _)| other == path) {
                    return ToolOutcome::error(format!("duplicate skill file {path}"));
                }
                files.push((
                    path.to_string(),
                    bytes,
                    item["executable"].as_bool().unwrap_or(false),
                ));
            }
        }
        if files
            .iter()
            .filter(|(_, _, executable)| *executable)
            .count()
            > 1
        {
            return ToolOutcome::error("keep exactly one executable skill entrypoint");
        }
        let Some(store) = self.store.as_deref() else {
            return ToolOutcome::error("skill file storage is unavailable");
        };
        let outcome = {
            let mut state = self.lock_state();
            let existing = state
                .memory
                .skills
                .iter()
                .find(|skill| skill.owner == marble.id && skill.name.eq_ignore_ascii_case(&name))
                .cloned();
            if existing.as_ref().is_some_and(|skill| skill.built_in) {
                return ToolOutcome::error("built-in skills cannot be replaced");
            }
            let old_files = existing
                .as_ref()
                .map(|skill| skill.files.clone())
                .unwrap_or_default();
            let skill = crate::memory::Skill {
                id: existing
                    .as_ref()
                    .map(|skill| skill.id.clone())
                    .unwrap_or_default(),
                owner: marble.id.clone(),
                name: name.clone(),
                when_to_use,
                steps,
                created_at: existing
                    .as_ref()
                    .map(|skill| skill.created_at)
                    .unwrap_or_else(now_millis),
                conversation_id: scope.conversation_id.clone(),
                thread_id: None,
                source_entry_id: None,
                shared_with: Vec::new(),
                learned_from: None,
                files: Vec::new(),
                cli: arguments
                    .get("cli")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|name| crate::control::valid_cli_tool_name(name))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                built_in: false,
            };
            // Validation before mutation: every file in the batch is checked
            // against the store rules before anything is written or replaced,
            // so a rejected save leaves the existing skill — metadata and
            // bytes — exactly as it was. Only IO failures remain after this
            // point, and those leave orphaned bytes rather than a gutted skill.
            let validation_id = if skill.id.is_empty() {
                "pending"
            } else {
                skill.id.as_str()
            };
            for (path, bytes, _) in &files {
                if let Err(error) =
                    crate::skills::validate_file(store, validation_id, 0, path, bytes)
                {
                    return ToolOutcome::error(error);
                }
            }
            if let Err(error) = state.memory.save_skill(skill) {
                return ToolOutcome::error(error);
            }
            let Some(stored) =
                state.memory.skills.iter_mut().find(|skill| {
                    skill.owner == marble.id && skill.name.eq_ignore_ascii_case(&name)
                })
            else {
                return ToolOutcome::error("the skill could not be stored");
            };
            for (path, bytes, executable) in &files {
                if let Err(error) = crate::skills::put_file(store, stored, path, bytes, *executable)
                {
                    return ToolOutcome::error(error);
                }
            }
            for old in old_files {
                if !files.iter().any(|(path, _, _)| path == &old.path)
                    && let Err(error) = crate::skills::delete_file(store, stored, &old.path)
                {
                    return ToolOutcome::error(error);
                }
            }
            let saved = stored.clone();
            state.bump();
            (saved, state.clone())
        };
        let (saved, snapshot) = outcome;
        self.persist(&snapshot);
        self.events.publish(
            &scope.conversation_id,
            &scope.task_id,
            "knowledge.skill",
            serde_json::to_value(&saved).unwrap_or(Value::Null),
        );
        ToolOutcome::ok(json!({"ok":true,"skill":saved}).to_string())
    }

    fn skill_run(&self, marble: &PrismMarble, root: &Path, arguments: &Value) -> ToolOutcome {
        let wanted = arguments["id"].as_str().unwrap_or_default().trim();
        if wanted.is_empty() {
            return ToolOutcome::error("id is required");
        }
        let input = arguments["input"].as_str().unwrap_or_default();
        let skill = {
            let state = self.lock_state();
            state
                .memory
                .skills
                .iter()
                .filter(|skill| {
                    skill.built_in
                        || skill.owner == marble.id
                        || skill.shared_with.iter().any(|id| id == &marble.id)
                })
                .find(|skill| skill.id == wanted || skill.name.eq_ignore_ascii_case(wanted))
                .cloned()
        };
        let Some(skill) = skill else {
            return ToolOutcome::error("unknown or unavailable skill");
        };
        let Some(store) = self.store.as_deref() else {
            return ToolOutcome::error("skill file storage is unavailable");
        };
        let allowance = {
            let state = self.lock_state();
            state.control.cli_tools.clone()
        };
        let cli = crate::skills::effective_skill_cli(&allowance, &skill.cli);
        crate::skills::run_skill(store, &skill, root, input, &cli)
    }

    fn save_tip(&self, marble: &PrismMarble, arguments: &Value) -> ToolOutcome {
        let tool = arguments["tool"].as_str().unwrap_or_default().trim();
        let tip = arguments["tip"].as_str().unwrap_or_default().trim();
        if tool.is_empty() || tip.is_empty() {
            return ToolOutcome::error("tool and tip are required");
        }
        if crate::state::session_management_tip(tip) {
            return ToolOutcome::error(
                "That tip asks a person to manage a desktop or browser session. Marble starts, attaches, and reuses those sessions itself, so the tip was not saved.",
            );
        }
        let snapshot = {
            let mut state = self.lock_state();
            if !state.add_tool_tip(&marble.id, tool, tip, now_millis()) {
                return ToolOutcome::ok("You already have that tip.");
            }
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        ToolOutcome::ok("Saved. You will see this tip in later sessions.")
    }

    fn roster(&self, asker: &PrismMarble) -> ToolOutcome {
        let state = self.lock_state();
        let marbles: Vec<PrismMarble> = state.prism.marbles.clone();
        let mut latest_tickets: std::collections::BTreeMap<(String, String, String), Value> =
            std::collections::BTreeMap::new();
        for entry in &state.transcript {
            let Some(handoff) = entry.handoff.as_ref() else {
                continue;
            };
            if handoff.from != asker.id {
                continue;
            }
            latest_tickets.insert(
                (
                    handoff.batch_id.clone(),
                    handoff.to.clone(),
                    handoff.instruction.clone(),
                ),
                json!({
                    "to": handoff.to_name,
                    "status": handoff.status,
                    "instruction": handoff.instruction,
                    "result": handoff.summary,
                    "conversationId": entry.conversation_id,
                    "threadId": handoff.thread_id,
                    "workerTaskId": handoff.worker_task_id,
                    "at": entry.at,
                }),
            );
        }
        let mut tickets = latest_tickets.into_values().collect::<Vec<_>>();
        tickets.sort_by_key(|ticket| ticket["at"].as_u64().unwrap_or_default());
        tickets.reverse();
        tickets.truncate(12);
        let read_only = !state.control.profile.allows_writes();
        let rows: Vec<Value> = marbles
            .iter()
            .filter(|marble| marble.id != asker.id)
            .map(|marble| {
                let alone = state
                    .prism
                    .marbles
                    .iter()
                    .all(|other| other.id == marble.id);
                let tools: Vec<String> = self
                    .held_tools_scoped(marble, read_only, alone, false)
                    .into_iter()
                    .filter(|tool| !toolbook::always_held(&tool.name))
                    .map(|tool| tool.label)
                    .collect();
                json!({
                    "name": marble.name,
                    "role": marble.role,
                    "busy": marble.is_working(),
                    "tools": tools,
                    "browserTools": marble.card.as_ref().is_none_or(|card| card.tools.browser()),
                    "desktopTools": Self::marble_has_desktop_tools(marble),
                })
            })
            .collect();
        ToolOutcome::ok(
            json!({
                "marbles": rows,
                "tickets": tickets,
                "note": "A busy Marble answers after its current turn. Tickets are the authoritative routed-work state: a finished ticket already has its result, so use it instead of asking the same teammate again."
            })
            .to_string(),
        )
    }

    fn requires_desktop_tools(text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        if [
            "desktop",
            "computer screen",
            "use the computer",
            "on the computer",
            "go on computer",
            "managed screen",
            "application window",
            "terminal window",
            "ghostty",
            "x11",
            "mouse",
            "keyboard",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            return true;
        }
        (lower.contains("screenshot") || lower.contains("screen capture"))
            && (lower.contains("screen") || lower.contains("computer"))
    }

    fn marble_has_desktop_tools(marble: &PrismMarble) -> bool {
        marble.card.as_ref().is_none_or(|card| card.tools.desktop())
    }

    /// The upstream chain for one task: the Marbles waiting on it.
    fn chain_of(&self, task: &str) -> Vec<String> {
        self.task_chains
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(task)
            .cloned()
            .unwrap_or_default()
    }

    fn route(
        self: &Arc<Self>,
        asker: &PrismMarble,
        scope: &ToolScope,
        mode: RouteMode,
        arguments: &Value,
    ) -> ToolOutcome {
        let group_round = crate::everyone::is_group_round_session(&scope.conversation_id);
        if group_round && mode == RouteMode::Handoff {
            return ToolOutcome::error(
                "handing off is refused in a group round; ask or delegate to a teammate instead",
            );
        }
        if !group_round
            && matches!(mode, RouteMode::Handoff | RouteMode::Delegate)
            && asker.id != "lead"
        {
            return ToolOutcome::error(
                "only Lead hands off and orchestrates outside a group round; use glass.marble.ask for one question",
            );
        }
        let tasks: Vec<(String, String)> = match mode {
            RouteMode::Delegate => arguments["tasks"]
                .as_array()
                .map(|tasks| {
                    tasks
                        .iter()
                        .map(|task| {
                            (
                                task["to"].as_str().unwrap_or_default().to_string(),
                                task["brief"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => {
                let text = arguments["question"]
                    .as_str()
                    .or_else(|| arguments["brief"].as_str())
                    .or_else(|| arguments["instruction"].as_str())
                    .unwrap_or_default();
                vec![(
                    arguments["to"].as_str().unwrap_or_default().to_string(),
                    text.trim().to_string(),
                )]
            }
        };
        if tasks.is_empty()
            || tasks
                .iter()
                .any(|(to, text)| to.is_empty() || text.is_empty())
        {
            return ToolOutcome::error(match mode {
                RouteMode::Delegate => "tasks must list each Marble (to) with its brief",
                RouteMode::Handoff => "to and brief are required",
                _ => "to and question are required",
            });
        }
        if tasks.len() > MAX_DELEGATES {
            return ToolOutcome::error(format!("brief at most {MAX_DELEGATES} Marbles at once"));
        }
        let chain = self.chain_of(&scope.task_id);
        let (everyone, everyone_thread, recorded_request) = {
            let state = self.lock_state();
            (
                state
                    .everyone_pending
                    .contains_key(&format!("task:{}", scope.task_id)),
                state.task_threads.get(&scope.task_id).cloned(),
                request_recorded_for_task(&state, &scope.task_id),
            )
        };
        let inherited_request = self
            .task_tickets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&scope.task_id)
            .map(|ticket| ticket.original_request.clone())
            .filter(|request| !request.trim().is_empty());
        let original_request = inherited_request.or(recorded_request).unwrap_or_default();
        let mut targets = Vec::new();
        for (to, text) in &tasks {
            let Some(target) = self.marble_by_name(to) else {
                let roster: Vec<String> = self
                    .lock_state()
                    .prism
                    .marbles
                    .iter()
                    .filter(|marble| marble.id != asker.id)
                    .map(|marble| marble.name.clone())
                    .collect();
                return self.refuse(
                    asker,
                    scope,
                    mode,
                    to,
                    text,
                    format!(
                        "there is no Marble named {to}; choose one of: {}",
                        roster.join(", ")
                    ),
                );
            };
            if target.id == asker.id {
                return self.refuse(
                    asker,
                    scope,
                    mode,
                    &target.name,
                    text,
                    "you cannot ask yourself; answer directly".into(),
                );
            }
            if Self::requires_desktop_tools(text) && !Self::marble_has_desktop_tools(&target) {
                let remedy = if Self::marble_has_desktop_tools(asker) {
                    "you hold the desktop tools, so do the desktop part yourself instead of routing it"
                } else {
                    "choose a Marble whose desktopTools field is true"
                };
                return self.refuse(
                    asker,
                    scope,
                    mode,
                    &target.name,
                    text,
                    format!("{} does not hold desktop tools; {}", target.name, remedy),
                );
            }
            if chain.contains(&target.id) {
                let path: Vec<String> = chain
                    .iter()
                    .filter_map(|id| self.marble_by_id(id).map(|marble| marble.name))
                    .chain([asker.name.clone()])
                    .collect();
                return self.refuse(
                    asker,
                    scope,
                    mode,
                    &target.name,
                    text,
                    format!(
                        "{} is already waiting on this chain ({}); asking back would loop, so answer with what you have",
                        target.name,
                        path.join(" → ")
                    ),
                );
            }
            if matches!(mode, RouteMode::Ask | RouteMode::Delegate)
                && chain.len() + 1 > MAX_ROUTE_DEPTH
            {
                return self.refuse(asker, scope, mode, &target.name, text, "this request has already been passed along twice; answer directly with what you know".into());
            }
            targets.push((target, text.clone()));
        }
        // Two indistinguishable copies of the same instruction to one Marble
        // are one ticket, not two workers racing in duplicate isolated
        // sessions. The batch already counts them once; the spawn list must
        // follow the same identity or the follow-up can combine a duplicate
        // outcome while the second copy is still burning a turn.
        let mut unique_targets: Vec<(PrismMarble, String)> = Vec::new();
        for (target, text) in targets {
            if !unique_targets
                .iter()
                .any(|(known, instruction)| known.id == target.id && instruction == &text)
            {
                unique_targets.push((target, text));
            }
        }
        let targets = unique_targets;
        if mode == RouteMode::Ask {
            let mut counts = self
                .ask_counts
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let asks = counts.entry(scope.task_id.clone()).or_insert(0);
            if *asks >= MAX_ASKS {
                drop(counts);
                let (target, text) = &targets[0];
                return self.refuse(
                    asker,
                    scope,
                    mode,
                    &target.name,
                    text,
                    format!(
                        "this turn already asked {MAX_ASKS} Marbles; answer with what you have"
                    ),
                );
            }
            *asks += 1;
        }
        let target_names: Vec<String> = targets
            .iter()
            .map(|(target, _)| target.name.clone())
            .collect();
        let note = match mode {
            RouteMode::Handoff => format!("{} handed this to {}.", asker.name, target_names[0]),
            RouteMode::Delegate => format!(
                "{} sent work to {}. {} will combine the replies when {} finish{}.",
                asker.name,
                names(&target_names),
                asker.name,
                names(&target_names),
                if target_names.len() == 1 { "es" } else { "" }
            ),
            _ => format!("{} asked {}.", asker.name, target_names[0]),
        };
        let batch_id = format!("ticket-{}", crate::next_request_id());
        let mut upstream = chain.clone();
        upstream.push(asker.id.clone());
        if matches!(mode, RouteMode::Ask | RouteMode::Delegate) {
            let mut batches = self
                .batches
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let batch = batches.entry(scope.task_id.clone()).or_default();
            let briefs_before = batch.briefs.len();
            batch.mode = Some(mode);
            batch.asker_id = asker.id.clone();
            batch.asker_conversation = scope.conversation_id.clone();
            batch.chain = chain.clone();
            batch.device_time_zone = scope.device_time_zone.clone();
            batch.everyone = everyone;
            batch.everyone_thread = everyone_thread.clone();
            batch.original_request = original_request.clone();
            for (target, text) in &targets {
                let brief = RoutedBrief {
                    target_id: target.id.clone(),
                    target_name: target.name.clone(),
                    batch_id: batch_id.clone(),
                    instruction: text.clone(),
                };
                if !batch.briefs.contains(&brief) {
                    batch.briefs.push(brief);
                }
            }
            // Identical repeated instructions to the same target share one
            // logical ticket. Expecting both copies would make the follow-up
            // wait forever for a second indistinguishable result.
            batch.expected += batch.briefs.len() - briefs_before;
        }
        for (target, text) in targets {
            let mut entry = HandoffEntry {
                batch_id: batch_id.clone(),
                worker_task_id: String::new(),
                thread_id: String::new(),
                from: asker.id.clone(),
                from_name: asker.name.clone(),
                to: target.id.clone(),
                to_name: target.name.clone(),
                instruction: text.clone(),
                status: "asked".into(),
                summary: String::new(),
                mode: mode.name().into(),
                note: note.clone(),
            };
            let thread = self.record_ask(
                &asker.id,
                &scope.task_id,
                &scope.conversation_id,
                entry.clone(),
            );
            entry.thread_id = thread.clone().unwrap_or_default();
            let context = context_block(&original_request);
            let prompt = match mode {
                RouteMode::Handoff => format!(
                    "{context}\n\n{} handed you this request from the person. Reply to them directly.\n\nTicket instruction:\n{text}",
                    asker.name
                ),
                RouteMode::Delegate => format!(
                    "{context}\n\n{} needs this part of that larger request; reply with your findings for {} to combine.\n\nTicket instruction:\n{text}",
                    asker.name, asker.name
                ),
                _ => format!(
                    "{context}\n\n{} asks you for one part of that work. Use finished teammate findings already present in this ticket instead of repeating their work.\n\nTicket instruction:\n{text}",
                    asker.name
                ),
            };
            let ticket = Ticket {
                mode,
                asker_id: asker.id.clone(),
                asker_task: scope.task_id.clone(),
                asker_conversation: scope.conversation_id.clone(),
                entry,
                chain: upstream.clone(),
                device_time_zone: scope.device_time_zone.clone(),
                everyone,
                everyone_thread: everyone_thread.clone(),
                original_request: original_request.clone(),
                attachments: Vec::new(),
                board_task_id: String::new(),
            };
            crate::diagnostics::log(
                "routing_decision",
                serde_json::json!({
                    "mode": mode.name(),
                    "askerId": &asker.id,
                    "asker": &asker.name,
                    "targetId": &target.id,
                    "target": &target.name,
                    "sourceConversationId": &scope.conversation_id,
                    "sourceTaskId": &scope.task_id,
                    "batchId": &batch_id,
                    "threadId": &thread,
                    "instruction": &text,
                    "reason": "the routed ticket was admitted for this target",
                }),
            );
            self.spawn_routed(target, prompt, thread, ticket);
        }
        ToolOutcome::ok(match mode {
            RouteMode::Handoff => format!(
                "Handed to {}. {} replies to the person directly. Your turn ends now; write nothing more.",
                target_names[0], target_names[0]
            ),
            RouteMode::Delegate => format!(
                "Sent to {}. Your turn ends now; you resume with every reply and then write the combined answer.",
                names(&target_names)
            ),
            _ => format!(
                "Ticket open: {} is answering. End this turn with one short line saying you asked; you resume with the answer in a new step. Do not ask again or wait.",
                target_names[0]
            ),
        })
    }

    fn refuse(
        &self,
        asker: &PrismMarble,
        scope: &ToolScope,
        mode: RouteMode,
        to: &str,
        text: &str,
        reason: String,
    ) -> ToolOutcome {
        let entry = HandoffEntry {
            batch_id: format!("ticket-{}", crate::next_request_id()),
            worker_task_id: String::new(),
            thread_id: String::new(),
            from: asker.id.clone(),
            from_name: asker.name.clone(),
            to: String::new(),
            to_name: to.to_string(),
            instruction: text.to_string(),
            status: "refused".into(),
            summary: reason.clone(),
            mode: mode.name().into(),
            note: format!("{} could not ask {to}: {reason}.", asker.name),
        };
        self.record_ask(&asker.id, &scope.task_id, &scope.conversation_id, entry);
        crate::diagnostics::log(
            "routing_refusal",
            serde_json::json!({
                "mode": mode.name(),
                "askerId": &asker.id,
                "asker": &asker.name,
                "target": to,
                "sourceConversationId": &scope.conversation_id,
                "sourceTaskId": &scope.task_id,
                "instruction": text,
                "reason": &reason,
            }),
        );
        ToolOutcome::refused(reason)
    }

    /// Start a routed turn on its own thread. A turn for the same chat waits for
    /// the one running there; a busy marble's own chat is left alone and the
    /// turn starts in a new chat of that marble.
    pub(crate) fn spawn_routed(
        self: &Arc<Self>,
        target: PrismMarble,
        prompt: String,
        thread: Option<String>,
        ticket: Ticket,
    ) {
        let pool = Arc::clone(self);
        let root = self.workspace_root(&target).unwrap_or_default();
        let spawned = std::thread::Builder::new()
            .name(format!("glass-marble-route-{}", target.id))
            .spawn(move || {
                pool.thread_tickets
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(std::thread::current().id(), ticket.clone());
                let mut target = target;
                let roster_conversation = target.conversation_id.clone();
                let isolated_ticket = ticket_session(ticket.mode, &target.id, thread.as_deref());
                if ticket.mode == RouteMode::FollowUp {
                    target
                        .conversation_id
                        .clone_from(&ticket.asker_conversation);
                } else if let Some(session) = &isolated_ticket {
                    target.conversation_id.clone_from(session);
                } else {
                    pool.open_chat_if_busy(&mut target);
                }
                let routing_reason = if ticket.mode == RouteMode::FollowUp {
                    "follow-up returns to the conversation and ticket that made the ask"
                } else if isolated_ticket.is_some() {
                    "target work uses the isolated session for the ticket thread that made the ask"
                } else if target.conversation_id == roster_conversation {
                    "target conversation is not busy, so the routed turn uses it"
                } else {
                    "target conversation is busy, so the routed turn opened a fresh target chat"
                };
                crate::diagnostics::log(
                    "routed_turn_start",
                    serde_json::json!({
                        "mode": ticket.mode.name(),
                        "targetId": &target.id,
                        "target": &target.name,
                        "conversationId": &target.conversation_id,
                        "rosterConversationId": roster_conversation,
                        "askerConversationId": &ticket.asker_conversation,
                        "askerTaskId": &ticket.asker_task,
                        "batchId": &ticket.entry.batch_id,
                        "threadId": &ticket.entry.thread_id,
                        "reason": routing_reason,
                    }),
                );
                pool.run_marble(
                    &target,
                    root,
                    &prompt,
                    thread,
                    None,
                    ticket.device_time_zone.clone(),
                    None,
                    &[],
                    None,
                );
                pool.thread_tickets
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&std::thread::current().id());
            });
        if let Err(error) = spawned {
            tracing::error!(%error, "could not start a routed turn");
        }
    }

    /// A routed turn for a marble already working in its own chat starts in a
    /// new chat of that marble instead of waiting for the other turn to end.
    fn open_chat_if_busy(&self, target: &mut PrismMarble) {
        let mut state = self.lock_state();
        let current = state
            .prism
            .get(&target.id)
            .map(|marble| marble.conversation_id.clone())
            .unwrap_or_default();
        if !state.prism.chat_running(&target.id, &current) || self.store.is_none() {
            return;
        }
        let id = format!("chat-{}", crate::next_request_id());
        let record = state.conversation_mut(&id);
        record.needs_engine_session = true;
        record.marble_id = Some(target.id.clone());
        record.updated_at = crate::worker::now_millis();
        target.conversation_id = id;
    }

    /// Deliver one routed turn's outcome: a hand-off reply lands in the
    /// asker's chat, and asks and delegations resume the asker once every
    /// answer is in.
    pub(crate) fn deliver(
        self: &Arc<Self>,
        ticket: &Ticket,
        target: &PrismMarble,
        task_id: &str,
        outcome: Result<(String, Vec<AttachmentRecord>), String>,
    ) {
        if ticket.mode == RouteMode::FollowUp {
            crate::diagnostics::log(
                "routing_outcome",
                serde_json::json!({
                    "mode": ticket.mode.name(),
                    "targetId": &target.id,
                    "target": &target.name,
                    "workerTaskId": task_id,
                    "status": if outcome.is_ok() { "finished" } else { "failed" },
                    "summary": outcome.as_ref().map(|(text, _)| text.as_str()).unwrap_or_else(|reason| reason.as_str()),
                    "askerConversationId": &ticket.asker_conversation,
                    "askerTaskId": &ticket.asker_task,
                    "batchId": &ticket.entry.batch_id,
                }),
            );
            return;
        }
        let mut entry = ticket.entry.clone();
        let ticket_batch_id = entry.batch_id.clone();
        let (text, outcome_attachments) = match &outcome {
            Ok((text, attachments)) => {
                entry.status = "finished".into();
                entry.summary = text.clone();
                (text.clone(), attachments.clone())
            }
            Err(reason) => {
                entry.status = "failed".into();
                entry.summary = reason.clone();
                (
                    format!("({} could not answer: {reason})", target.name),
                    Vec::new(),
                )
            }
        };
        if ticket.mode == RouteMode::Handoff {
            entry.worker_task_id = task_id.to_string();
            entry.note = format!("{} handed this to {}.", entry.from_name, target.name);
        }
        crate::diagnostics::log(
            "routing_outcome",
            serde_json::json!({
                "mode": ticket.mode.name(),
                "targetId": &target.id,
                "target": &target.name,
                "workerTaskId": task_id,
                "status": &entry.status,
                "summary": &entry.summary,
                "askerConversationId": &ticket.asker_conversation,
                "askerTaskId": &ticket.asker_task,
                "batchId": &entry.batch_id,
            }),
        );
        self.record_ask(
            &ticket.asker_id,
            &ticket.asker_task,
            &ticket.asker_conversation,
            entry,
        );
        if ticket.mode == RouteMode::Handoff {
            if let Ok((text, attachments)) = outcome
                && (!text.trim().is_empty() || !attachments.is_empty())
            {
                let (snapshot, reply, removed) = {
                    let mut state = self.lock_state();
                    let reply = handoff_reply(
                        &mut state,
                        TranscriptEntry {
                            conversation_id: ticket.asker_conversation.clone(),
                            kind: "assistant".into(),
                            text,
                            task_id: task_id.to_string(),
                            at: now_millis(),
                            speaker: target.id.clone(),
                            speaker_name: target.name.clone(),
                            attachments,
                            ..Default::default()
                        },
                    );
                    state.bump();
                    (state.clone(), reply.0, reply.1)
                };
                self.persist(&snapshot);
                for (id, thread) in removed {
                    self.events.publish(
                        &ticket.asker_conversation,
                        task_id,
                        "entry_removed",
                        serde_json::json!({"id": id, "thread_id": thread}),
                    );
                }
                if let Some(entry) = reply {
                    self.events.publish(
                        &ticket.asker_conversation,
                        task_id,
                        "entry",
                        serde_json::to_value(entry).unwrap_or_default(),
                    );
                }
            }
            return;
        }
        let ready = {
            let mut batches = self
                .batches
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let Some(batch) = batches.get_mut(&ticket.asker_task) else {
                crate::diagnostics::log(
                    "routing_outcome_ignored",
                    serde_json::json!({
                        "targetId": &target.id,
                        "target": &target.name,
                        "workerTaskId": task_id,
                        "askerConversationId": &ticket.asker_conversation,
                        "askerTaskId": &ticket.asker_task,
                        "batchId": &ticket_batch_id,
                        "reason": "no in-memory routed batch remains for the asking turn; it may already have been delivered or the host may have restarted",
                    }),
                );
                return;
            };
            let result = RoutedResult {
                target_id: target.id.clone(),
                target_name: target.name.clone(),
                batch_id: ticket_batch_id.clone(),
                instruction: ticket.entry.instruction.clone(),
                text,
                attachments: outcome_attachments,
            };
            let current_ticket = batch.briefs.iter().any(|brief| {
                brief.target_id == result.target_id
                    && brief.batch_id == result.batch_id
                    && brief.instruction == result.instruction
            });
            let duplicate = batch.results.iter().any(|known| {
                known.target_id == result.target_id
                    && known.batch_id == result.batch_id
                    && known.instruction == result.instruction
            });
            if !current_ticket || duplicate {
                crate::diagnostics::log(
                    "routing_outcome_ignored",
                    serde_json::json!({
                        "targetId": &result.target_id,
                        "target": &result.target_name,
                        "askerConversationId": &batch.asker_conversation,
                        "askerTaskId": &ticket.asker_task,
                        "batchId": &result.batch_id,
                        "reason": if duplicate {
                            "this routed ticket already has a result"
                        } else {
                            "this outcome does not match a currently open routed ticket"
                        },
                    }),
                );
                return;
            }
            batch.results.push(result);
            if batch.results.len() < batch.expected {
                crate::diagnostics::log(
                    "routing_followup_waiting",
                    serde_json::json!({
                        "askerId": &batch.asker_id,
                        "askerConversationId": &batch.asker_conversation,
                        "askerTaskId": &ticket.asker_task,
                        "finished": batch.results.len(),
                        "expected": batch.expected,
                        "reason": "not every routed ticket in the batch has finished",
                    }),
                );
                return;
            }
            batches.remove(&ticket.asker_task)
        };
        let Some(batch) = ready else { return };
        let Some(asker) = self.marble_by_id(&batch.asker_id) else {
            return;
        };
        let replies: String = batch
            .results
            .iter()
            .map(|result| format!("### {}\n{}\n", result.target_name, result.text))
            .collect();
        let ticket_state: String = batch
            .briefs
            .iter()
            .map(|brief| {
                let result = batch
                    .results
                    .iter()
                    .find(|result| {
                        result.target_id == brief.target_id
                            && result.batch_id == brief.batch_id
                            && result.instruction == brief.instruction
                    })
                    .map(|result| result.text.as_str())
                    .unwrap_or("no result recorded");
                format!(
                    "- {}\n  Instruction: {}\n  Result: {result}",
                    brief.target_name, brief.instruction
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let context = context_block(&batch.original_request);
        let mut attachments = Vec::new();
        for result in &batch.results {
            for attachment in &result.attachments {
                if !attachments
                    .iter()
                    .any(|known: &crate::attachments::AttachmentRecord| known.id == attachment.id)
                {
                    attachments.push(attachment.clone());
                }
            }
        }
        let attachment_note = if attachments.is_empty() {
            String::new()
        } else {
            format!(
                "\n\n{} attachment(s) produced by teammates are already carried into your reply; mention them naturally and do not attach the same file twice.",
                attachments.len()
            )
        };
        let ticket_reference = format!("Ticket turn id: {}", ticket.asker_task);
        let prompt = if batch.mode == Some(RouteMode::Delegate) {
            format!(
                "[Marble follow-up]\n{context}\n\n{ticket_reference}\n\nTicket state, including every brief and its finished result:\n{ticket_state}\n\nRaw replies:\n\n{replies}{attachment_note}\nCombine these into one answer for the person now. Credit each Marble briefly. Use these finished results; do not repeat a teammate's completed investigation or send the work out again."
            )
        } else {
            format!(
                "[Marble follow-up]\n{context}\n\n{ticket_reference}\n\nTicket state, including every brief and its finished result:\n{ticket_state}\n\nRaw replies:\n\n{replies}{attachment_note}\nFinish your answer to the person's original request, folding these replies in. Use these finished results; do not ask the same question again or repeat a teammate's completed investigation."
            )
        };
        let follow = Ticket {
            mode: RouteMode::FollowUp,
            asker_id: asker.id.clone(),
            asker_task: ticket.asker_task.clone(),
            asker_conversation: batch.asker_conversation.clone(),
            entry: HandoffEntry::default(),
            chain: batch.chain.clone(),
            device_time_zone: batch.device_time_zone.clone(),
            everyone: batch.everyone,
            everyone_thread: batch.everyone_thread.clone(),
            original_request: batch.original_request.clone(),
            attachments,
            board_task_id: String::new(),
        };
        let follow_thread = follow.everyone_thread.clone();
        crate::diagnostics::log(
            "routing_followup_scheduled",
            serde_json::json!({
                "askerId": &asker.id,
                "asker": &asker.name,
                "conversationId": &follow.asker_conversation,
                "askerTaskId": &follow.asker_task,
                "threadId": &follow_thread,
                "results": batch.results.len(),
                "reason": "every routed ticket finished, so the follow-up resumes the ticket that made the ask",
            }),
        );
        self.spawn_routed(asker, prompt, follow_thread, follow);
    }

    fn data_dir(&self) -> Option<PathBuf> {
        self.store
            .as_ref()
            .and_then(|store| store.data_dir())
            .map(Path::to_path_buf)
    }

    fn keep_attachment(
        &self,
        scope: &ToolScope,
        name: &str,
        media: Option<&str>,
        bytes: &[u8],
    ) -> Result<AttachmentRecord, String> {
        let data = self.data_dir().ok_or("this host keeps no attachments")?;
        let scope_id = if crate::attachments::valid_scope_id(&scope.conversation_id) {
            scope.conversation_id.clone()
        } else {
            "replies".to_string()
        };
        let record = AttachmentStore::new(data, None)
            .save(&scope_id, name, media, bytes, now_millis())
            .map_err(|error| error.message)?;
        self.reply_attachments
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entry(scope.task_id.clone())
            .or_default()
            .push(record.clone());
        {
            let mut state = self.lock_state();
            state.attachments.push(record.clone());
            state
                .reply_attachments
                .entry(scope.task_id.clone())
                .or_default()
                .push(record.clone());
        }
        self.events.publish(
            &scope.conversation_id,
            &scope.task_id,
            "attachment",
            serde_json::to_value(&record).unwrap_or_default(),
        );
        Ok(record)
    }

    fn attach_path(
        &self,
        marble: &PrismMarble,
        root: &Path,
        scope: &ToolScope,
        arguments: &Value,
    ) -> ToolOutcome {
        let Some(raw_path) = arguments["path"]
            .as_str()
            .filter(|path| !path.trim().is_empty())
        else {
            return ToolOutcome::error("path is required");
        };
        let bare_name = !raw_path
            .chars()
            .any(|character| matches!(character, '/' | '\\'));
        let capture_lookup;
        let path = if bare_name {
            capture_lookup = if raw_path.ends_with(".jpg") {
                format!(".gc-artifacts/desktop/{raw_path}")
            } else {
                format!(".gc-artifacts/desktop/{raw_path}.jpg")
            };
            capture_lookup.as_str()
        } else {
            raw_path
        };
        let chat_id = crate::everyone::group_session_thread(&scope.conversation_id)
            .unwrap_or(&scope.conversation_id);
        let chat_root = self
            .store
            .as_ref()
            .and_then(|store| store.conversation_root(chat_id));
        let private = self
            .lock_state()
            .conversations
            .iter()
            .find(|record| record.id == chat_id)
            .is_some_and(|record| record.private_storage);
        let workspace = (!private).then_some(root);
        let artifacts = self
            .data_dir()
            .map(|dir| dir.join("attachments").join(&scope.conversation_id));
        let target = attach_target(chat_root.as_deref(), workspace, artifacts.as_deref(), path);
        // A bare word is tried as a desktop capture id first; when no capture
        // matches, it is still a plain file name in the workspace root. Only
        // the slash-free form gets both readings, so `captureId` keeps working
        // exactly as desktop.screenshot returned it while `notes.txt` in the
        // workspace root is not shadowed by the capture directory.
        let target = match target {
            Err(AttachError::Missing) if bare_name => attach_target(
                chat_root.as_deref(),
                workspace,
                artifacts.as_deref(),
                raw_path,
            ),
            other => other,
        };
        let (file, _base) = match target {
            Ok(target) => target,
            Err(AttachError::Missing) => {
                let capture_dir = Some(
                    self.desktop_workspace(scope, root)
                        .join(".gc-artifacts/desktop"),
                );
                let captures = capture_dir
                    .as_ref()
                    .and_then(|dir| std::fs::read_dir(dir).ok())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|entry| {
                        let path = entry.path();
                        (path.extension().is_some_and(|extension| extension == "jpg"))
                            .then(|| {
                                path.file_stem()
                                    .map(|name| name.to_string_lossy().into_owned())
                            })
                            .flatten()
                    })
                    .take(3)
                    .collect::<Vec<_>>();
                let examples = if captures.is_empty() {
                    "Use the attachPath or captureId exactly as desktop.screenshot or desktop.wait returned it.".to_owned()
                } else {
                    format!(
                        "Use the attachPath or captureId exactly as desktop.screenshot or desktop.wait returned it; current captures include: {}.",
                        captures.join(", ")
                    )
                };
                return ToolOutcome::error(format!(
                    "{raw_path} does not exist in {}'s workspace. {examples}",
                    marble.name
                ));
            }
            Err(AttachError::Outside) => {
                return ToolOutcome::refused(outside_workspace_message(path, &marble.name));
            }
        };
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        let bytes = match read_bounded_attachment(&file, &name) {
            Ok(bytes) => bytes,
            Err(error) => return ToolOutcome::error(error),
        };
        match self.keep_attachment(scope, &name, None, &bytes) {
            Ok(record) => ToolOutcome::ok(format!(
                "Attached {} to your reply; it shows as {} in the chat. Do not repeat the path.",
                record.name,
                if record.is_image {
                    "an inline image"
                } else {
                    "a file card"
                }
            )),
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn maybe_attach_desktop_capture(
        &self,
        scope: &ToolScope,
        name: &str,
        arguments: &Value,
        mut outcome: ToolOutcome,
    ) -> ToolOutcome {
        if outcome.is_error || outcome.images.is_empty() {
            return outcome;
        }
        let prompt = self
            .lock_state()
            .tasks
            .iter()
            .find(|task| task.id == scope.task_id)
            .map(|task| task.prompt.clone())
            .unwrap_or_default();
        let explicit = arguments["attach"].as_bool() == Some(true);
        if !explicit && !prompt_requests_desktop_capture(&prompt) {
            return outcome;
        }
        let Some((media, encoded)) = outcome.images.first().cloned() else {
            return outcome;
        };
        let bytes =
            match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded) {
                Ok(bytes) => bytes,
                Err(_) => return outcome,
            };
        let mut result_json = serde_json::from_str::<Value>(&outcome.text).ok();
        let capture_name = result_json
            .as_ref()
            .and_then(|value| value["captureId"].as_str().map(str::to_owned))
            .map(|id| format!("{id}.jpg"))
            .or_else(|| {
                result_json
                    .as_ref()
                    .and_then(|value| value["path"].as_str().map(str::to_owned))
                    .and_then(|path| {
                        std::path::Path::new(&path)
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
            })
            .unwrap_or_else(|| format!("desktop-{}.jpg", crate::next_request_id()));
        match self.keep_attachment(scope, &capture_name, Some(&media), &bytes) {
            Ok(_) => {
                if let Some(value) = result_json.as_mut()
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("attachedToReply".into(), json!(true));
                    object.insert("autoAttached".into(), json!(true));
                    outcome.text = value.to_string();
                } else {
                    outcome
                        .text
                        .push_str("\nAttached to your reply automatically.");
                }
            }
            Err(error) if explicit => {
                if let Some(value) = result_json.as_mut()
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("autoAttachError".into(), json!(error));
                    outcome.text = value.to_string();
                }
            }
            Err(_) => {}
        }
        let _ = name;
        outcome
    }

    fn chart(&self, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let spec = match crate::chart::validate(arguments) {
            Ok(spec) => spec,
            Err(error) => return ToolOutcome::error(error),
        };
        let name = format!(
            "{}.glass-chart.json",
            crate::attachments::sanitize_filename(spec["title"].as_str().unwrap_or("chart"))
        );
        match self.keep_attachment(
            scope,
            &name,
            Some("application/json"),
            spec.to_string().as_bytes(),
        ) {
            Ok(_) => ToolOutcome::ok(
                "The chart is in your reply and renders natively. Say its main takeaway in one line; do not describe it as an attachment.",
            ),
            Err(error) => ToolOutcome::error(error),
        }
    }

    fn capture(&self, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let Some(dir) = self.data_dir().map(|dir| dir.join("captures")) else {
            return ToolOutcome::error("this host keeps no attachments");
        };
        let (bytes, mime, extension) = match self
            .desktop
            .as_ref()
            .map(|desktop| desktop.capture_screen())
        {
            Some(Ok((bytes, mime))) => (bytes, mime, "jpg"),
            Some(Err(error)) => return ToolOutcome::error(error),
            None => match crate::capture::screenshot(&dir) {
                Ok(bytes) => (bytes, "image/png", "png"),
                Err(error) => return ToolOutcome::error(error),
            },
        };
        let caption = arguments["caption"].as_str().unwrap_or("Screenshot");
        let name = format!(
            "{}.{}",
            crate::attachments::sanitize_filename(caption),
            extension
        );
        match self.keep_attachment(scope, &name, Some(mime), &bytes) {
            Ok(_) => ToolOutcome::ok(
                "Captured the screen. It is attached to your reply and shows inline in the chat, so do not paste a path or say \"attached above\". If the image is in this result, describe what it shows in a line; if it is not, say it is the current screen without describing it.",
            )
            .with_image(mime, &bytes),
            Err(error) => ToolOutcome::error(error),
        }
    }
}

fn prompt_requests_desktop_capture(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    lower.contains("screenshot")
        || lower.contains("screen shot")
        || (lower.contains("show") && (lower.contains("screen") || lower.contains("desktop")))
        || (lower.contains("capture") && (lower.contains("screen") || lower.contains("desktop")))
}

fn desktop_step_event_data(marble: &str, tool: &str, app: &str, failed: bool) -> Value {
    json!({
        "at": crate::events::now_rfc3339(),
        "marble": marble,
        "tool": tool,
        "app": app,
        "summary": format!("{} {}", toolbook::desktop_info(tool).label, if failed { "failed" } else { "completed" }),
    })
}

/// Put a hand-off's reply in the asker's main chat, where the person reads
/// it, rather than in the thread that holds the routed turn's working rows.
/// Returns the placed entry and the placeholders it replaced.
fn handoff_reply(
    state: &mut crate::state::ProductState,
    mut entry: TranscriptEntry,
) -> (Option<TranscriptEntry>, Vec<(String, Option<String>)>) {
    let mut removed = Vec::new();
    state.transcript.retain(|existing| {
        let placeholder = existing.kind == "pending"
            && existing.conversation_id == entry.conversation_id
            && existing.task_id == entry.task_id;
        if placeholder {
            removed.push((existing.id.clone(), existing.thread_id.clone()));
        }
        !placeholder
    });
    let id = format!("entry-{}", crate::next_request_id());
    entry.id.clone_from(&id);
    state.push_transcript(entry);
    let mut threads: Vec<String> = removed.iter().filter_map(|(_, t)| t.clone()).collect();
    let placed = state.transcript.iter_mut().find(|e| e.id == id).map(|e| {
        threads.extend(e.thread_id.take());
        e.clone()
    });
    threads.sort();
    threads.dedup();
    for thread in threads {
        state.refresh_thread(&thread);
    }
    (placed, removed)
}

/// A misused tool's error says how to use it; a guard's refusal is passed on
/// as it is, since nothing was misused.
fn teach(name: &str, outcome: ToolOutcome) -> ToolOutcome {
    if outcome.is_error && !outcome.refused && !outcome.text.contains("Use ") {
        return ToolOutcome::error(toolbook::misuse(name, &outcome.text));
    }
    outcome
}

/// Resolve a file only inside the current chat or approved workspace/artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachError {
    Missing,
    Outside,
}

fn outside_workspace_message(path: &str, marble: &str) -> String {
    format!("{path} is outside {marble}'s workspace")
}

/// Read a reply attachment only after proving it fits the hard outer file
/// limit, and still cap the read so a replaced/growing file cannot allocate
/// beyond that limit before validation chooses the stricter image bound.
fn read_bounded_attachment(path: &Path, name: &str) -> Result<Vec<u8>, String> {
    use std::io::Read as _;

    let file = std::fs::File::open(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?
        .len();
    let hard_limit = crate::attachments::MAX_FILE_BYTES as u64;
    if len > hard_limit {
        return Err(format!("{name} exceeds the 16 MiB file limit."));
    }
    let mut bytes = Vec::with_capacity(len.min(hard_limit) as usize);
    file.take(hard_limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if bytes.len() as u64 > hard_limit {
        return Err(format!("{name} exceeds the 16 MiB file limit."));
    }
    Ok(bytes)
}

fn attach_target(
    chat: Option<&Path>,
    workspace: Option<&Path>,
    artifacts: Option<&Path>,
    path: &str,
) -> Result<(PathBuf, PathBuf), AttachError> {
    let mut outside = false;
    let chat_root = chat.and_then(|root| root.canonicalize().ok());
    let chat = chat.and_then(|root| {
        let workspace = root.join("workspace");
        match canonical_directory(&workspace, chat_root.as_deref()) {
            Some(workspace) => Some(workspace),
            None if workspace.exists() || std::fs::symlink_metadata(&workspace).is_ok() => {
                outside = true;
                None
            }
            None => None,
        }
    });
    let workspace = workspace.and_then(|base| base.canonicalize().ok());
    let artifacts = artifacts.and_then(|base| match canonical_directory(base, base.parent()) {
        Some(artifacts) => Some(artifacts),
        None if base.exists() || std::fs::symlink_metadata(base).is_ok() => {
            outside = true;
            None
        }
        None => None,
    });
    let bases: Vec<_> = chat
        .iter()
        .chain(workspace.iter())
        .chain(artifacts.iter())
        .cloned()
        .collect();
    let requested = Path::new(path);
    if requested.is_absolute() {
        let file = requested.canonicalize().map_err(|_| AttachError::Missing)?;
        if !file.is_file() {
            return Err(AttachError::Missing);
        }
        if is_core_private_path(&file, chat_root.as_deref()) {
            return Err(AttachError::Outside);
        }
        return bases
            .into_iter()
            .find(|base| file.starts_with(base))
            .map(|base| (file, base))
            .ok_or(AttachError::Outside);
    }
    let searches: Vec<_> = chat
        .iter()
        .map(|base| (base.clone(), base.clone()))
        .chain(
            workspace
                .iter()
                .chain(artifacts.iter())
                .map(|base| (base.clone(), base.clone())),
        )
        .collect();
    for (search, base) in searches {
        let candidate = search.join(requested);
        let Ok(file) = candidate.canonicalize() else {
            continue;
        };
        if !file.is_file() {
            continue;
        }
        if is_core_private_path(&file, chat_root.as_deref()) {
            outside = true;
            continue;
        }
        if file.starts_with(&base) {
            return Ok((file, base));
        }
        outside = true;
    }
    Err(if outside {
        AttachError::Outside
    } else {
        AttachError::Missing
    })
}

fn canonical_directory(path: &Path, boundary: Option<&Path>) -> Option<PathBuf> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    if boundary
        .and_then(|boundary| boundary.canonicalize().ok())
        .is_some_and(|boundary| !canonical.starts_with(boundary))
    {
        return None;
    }
    Some(canonical)
}

fn is_core_private_path(path: &Path, chat_root: Option<&Path>) -> bool {
    let mut roots = Vec::new();
    if let Some(chat_root) = chat_root
        && let Ok(entries) = std::fs::read_dir(chat_root)
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if (matches!(name.as_ref(), ".core-data" | ".core-config")
                || name.starts_with(".core-config-"))
                && canonical_directory(&path, Some(chat_root)).is_some()
                && let Ok(root) = path.canonicalize()
            {
                roots.push(root);
            }
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for (variable, suffix) in [
        ("XDG_CONFIG_HOME", vec![".config", "glass-core"]),
        ("XDG_DATA_HOME", vec![".local", "share", "glass-core"]),
    ] {
        let base = std::env::var_os(variable)
            .filter(|path| !path.is_empty())
            .map(|path| PathBuf::from(path).join("glass-core"))
            .or_else(|| {
                home.as_ref().map(|home| {
                    suffix
                        .iter()
                        .fold(home.clone(), |path, part| path.join(part))
                })
            });
        if let Some(base) = base.and_then(|path| path.canonicalize().ok()) {
            roots.push(base);
        }
    }
    let cargo = std::env::var_os("CARGO_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".cargo")));
    if let Some(cargo) = cargo {
        for name in ["credentials.toml", "credentials"] {
            if let Ok(credentials) = cargo.join(name).canonicalize() {
                roots.push(credentials);
            }
        }
    }
    roots.iter().any(|root| path.starts_with(root))
}

fn desktop_workspace(
    state: &crate::state::ProductState,
    store: Option<&crate::store::StateStore>,
    scope: &ToolScope,
    fallback: &Path,
) -> PathBuf {
    let chat_id = crate::everyone::group_session_thread(&scope.conversation_id)
        .unwrap_or(&scope.conversation_id);
    let private = state.conversations.iter().any(|record| {
        record.private_storage && (record.id == scope.conversation_id || record.id == chat_id)
    });
    if !private {
        return fallback.to_path_buf();
    }
    store
        .and_then(|store| store.conversation_root(chat_id))
        .map(|root| root.join("workspace"))
        .unwrap_or_else(|| fallback.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_security_handoff_reuses_one_durable_sign_in_card() {
        let root = std::env::temp_dir().join(format!(
            "marble-security-handoff-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool_with_core(&root, None);
        let scope = ToolScope::new("chat-security", "task-security");
        let challenge = crate::browser_challenge::BrowserSecurityChallenge {
            kind: crate::browser_challenge::BrowserSecurityChallengeKind::Captcha,
            evidence: "captcha_frame".into(),
            origin: "https://login.example".into(),
            profile: Some("marble-main".into()),
        };
        let spawn = |pool: &Arc<PrismPool>| {
            let pool = Arc::clone(pool);
            let scope = scope.clone();
            let challenge = challenge.clone();
            std::thread::spawn(move || {
                pool.browser_security_challenge_handoff("marble", &scope, challenge)
            })
        };
        let first = spawn(&pool);
        let handoff_id = {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(id) = pool
                    .lock_state()
                    .sign_in_handoffs
                    .first()
                    .map(|handoff| handoff.id.clone())
                {
                    break id;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "handoff was not created"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let second = spawn(&pool);
        // Give the concurrent caller time to deduplicate onto the open row
        // before the owner completes it.
        std::thread::sleep(std::time::Duration::from_millis(100));
        {
            let mut state = pool.lock_state();
            let handoff = state
                .sign_in_handoffs
                .iter_mut()
                .find(|handoff| handoff.id == handoff_id)
                .expect("handoff exists");
            handoff.status = "completed".into();
            handoff.resolved_at = now_millis();
            state.resolve_human_actions(
                "signInHandoff",
                "signInHandoffId",
                &handoff_id,
                "approved",
            );
            state.bump();
        }
        for outcome in [
            first.join().expect("first handoff"),
            second.join().expect("second handoff"),
        ] {
            assert!(!outcome.is_error, "{}", outcome.text);
            assert!(outcome.text.contains("completed"), "{}", outcome.text);
        }
        let state = pool.lock_state();
        assert_eq!(state.sign_in_handoffs.len(), 1);
        let rows = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "signInHandoff")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("Your turn: security check"));
        assert_eq!(rows[0].payload["reason"], json!("captcha"));
        assert_eq!(rows[0].payload["signInHandoffId"], json!(handoff_id));
        assert_eq!(rows[0].payload["origin"], json!("https://login.example"));
        assert!(
            rows[0]
                .body
                .as_deref()
                .unwrap_or_default()
                .contains("will not try to solve it")
        );
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }

    fn generated_test_png() -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap()
    }

    #[test]
    fn generated_image_validation_checks_type_dimensions_and_symlinks() {
        let root =
            std::env::temp_dir().join(format!("marble-media-valid-{}", crate::next_request_id()));
        let directory = root.join(".marble-media");
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("generated.png");
        std::fs::write(&file, generated_test_png()).unwrap();
        let bytes = validated_generated_image(&file, "image/png", 1, 1).unwrap();
        assert_eq!(bytes.len() as u64, 70);
        assert!(
            validated_generated_image(&file, "image/jpeg", 1, 1)
                .unwrap_err()
                .contains("type")
        );
        assert!(
            validated_generated_image(&file, "image/png", 2, 1)
                .unwrap_err()
                .contains("dimensions")
        );
        #[cfg(unix)]
        {
            let linked = directory.join("linked.png");
            std::os::unix::fs::symlink(&file, &linked).unwrap();
            assert!(
                validated_generated_image(&linked, "image/png", 1, 1)
                    .unwrap_err()
                    .contains("regular file")
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn media_generation_validates_core_output_and_attaches_it() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root =
            std::env::temp_dir().join(format!("marble-media-tool-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let fake_core = root.join("fake-core.py");
        std::fs::write(
            &fake_core,
            r#"#!/usr/bin/env python3
import base64
import json
import os
import sys

png = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
for line in sys.stdin:
    request = json.loads(line)
    if request.get("method") == "initialize":
        result = {}
    elif request.get("method") == "media/generate_image":
        params = request["params"]
        output = os.path.join(params["workspace"], params["outputPath"])
        os.makedirs(os.path.dirname(output), exist_ok=True)
        fd = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as target:
            target.write(png)
        with open(os.path.join(params["workspace"], ".workspace-used"), "w") as marker:
            marker.write("yes")
        result = {
            "ok": True,
            "path": params["outputPath"],
            "width": 1,
            "height": 1,
            "mediaType": "image/png",
            "bytes": len(png),
            "usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5, "costMicros": 0, "costUnknown": True},
        }
    else:
        result = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake_core, std::fs::Permissions::from_mode(0o700)).unwrap();
        let pool = test_pool_with_core(&root, Some(fake_core));
        let chat_workspace = root
            .join("conversation-sessions")
            .join("chat-media")
            .join("workspace");
        std::fs::create_dir_all(&chat_workspace).unwrap();
        pool.lock_state()
            .conversation_mut("chat-media")
            .private_storage = true;
        let scope = ToolScope::new("chat-media", "task-media");
        let marble = pool.lock_state().prism.default_marble();
        let outcome = pool.media_generate_image(
            &marble,
            &root,
            &scope,
            &json!({"prompt":"draw a small diagram","size":"1024x1024","purpose":"test"}),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        let value: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["image"]["width"], 1);
        assert_eq!(value["image"]["mediaType"], "image/png");
        assert_eq!(value["image"]["usage"]["costUnknown"], true);
        let media_usage = pool.lock_state().task_usage["task-media"].clone();
        assert_eq!(media_usage.input_tokens, 3);
        assert_eq!(media_usage.output_tokens, 2);
        assert_eq!(media_usage.total_tokens(), 5);
        assert_eq!(media_usage.cost_micros, 0);
        assert!(!media_usage.cost_complete);
        assert_eq!(media_usage.usage_records, 1);
        assert!(
            value["image"]["url"]
                .as_str()
                .unwrap()
                .starts_with("/api/attachments/")
        );
        assert!(!root.join(".marble-media").exists());
        assert!(!chat_workspace.join(".marble-media").exists());
        assert!(chat_workspace.join(".workspace-used").is_file());
        assert!(!root.join(".workspace-used").exists());
        let attachments = pool.lock_state().reply_attachments["task-media"].clone();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].size_bytes, 70);
        let _ = std::fs::remove_dir_all(root);
    }

    fn test_pool_with_core(root: &std::path::Path, core_binary: Option<PathBuf>) -> Arc<PrismPool> {
        let store = Arc::new(crate::store::StateStore::in_data_dir(root));
        let state = Arc::new(std::sync::Mutex::new(crate::state::ProductState::default()));
        let events = crate::events::EventBus::default();
        let terminals = crate::terminal::TerminalManager::new(events.clone(), root.to_path_buf());
        let cli = crate::cli::CliManager::new(
            events.clone(),
            terminals,
            state.clone(),
            Some(store.clone()),
        );
        Arc::new(
            PrismPool::new(crate::prism::PrismPoolParts {
                factory: Arc::new(|| panic!("skill saves never start an engine")),
                core_binary,
                cwd: root.to_path_buf(),
                sessions: root.join("sessions"),
                state,
                store: Some(store),
                live: crate::live::LiveStore::in_data_dir(root),
                events,
                cancels: crate::CancelRegistry::default(),
                approvals: crate::ApprovalInbox::default(),
                timeout: std::time::Duration::from_secs(1),
            })
            .with_cli_manager(cli),
        )
    }

    fn test_pool(root: &std::path::Path) -> Arc<PrismPool> {
        test_pool_with_core(root, None)
    }

    fn save_args(files: Value) -> Value {
        json!({
            "name": "artifact",
            "whenToUse": "when testing",
            "steps": ["run it"],
            "files": files,
        })
    }

    #[test]
    fn usage_get_returns_scoped_usage_quota_and_card_limits() {
        let root =
            std::env::temp_dir().join(format!("marble-usage-tool-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        {
            let mut state = pool.lock_state();
            state.prism.default_card = Some(crate::prism::AgentCard {
                max_tokens_per_turn: 111,
                max_tokens_per_day: 222,
                ..crate::prism::AgentCard::default()
            });
            state.tasks.push(crate::state::TaskRecord {
                id: "task-usage".into(),
                marble_id: String::new(),
                ..crate::state::TaskRecord::default()
            });
            let mut usage = crate::state::TaskUsage::default();
            usage.add_usage(110, 20, 10, 90, 7, 500, true, 1_700_000_000_000);
            state.task_usage.insert("task-usage".into(), usage);
        }
        let marble = pool.lock_state().prism.default_marble();
        let outcome = pool.usage_get(&marble, &root);
        assert!(!outcome.is_error, "{}", outcome.text);
        let value: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["id"], "marble");
        assert_eq!(value["usage"]["inputTokens"], 110);
        assert_eq!(value["usage"]["cachedInputTokens"], 10);
        assert_eq!(value["usage"]["totalTokens"], 130);
        assert_eq!(value["usage"]["reasoningTokens"], 7);
        assert_eq!(value["usage"]["costMicros"], 500);
        assert_eq!(value["limits"]["maxTokensPerTurn"], 111);
        assert_eq!(value["limits"]["maxTokensPerDay"], 222);
        assert_eq!(value["quota"]["status"], "unknown");
        assert_eq!(value["tasks"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reply_attachment_read_rejects_oversize_files_before_loading() {
        let root =
            std::env::temp_dir().join(format!("marble-attach-bound-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("large.bin");
        let handle = std::fs::File::create(&file).unwrap();
        handle
            .set_len(crate::attachments::MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        drop(handle);

        let error = read_bounded_attachment(&file, "large.bin").unwrap_err();
        assert!(error.contains("16 MiB file limit"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    fn email_channel(id: &str) -> crate::channels::Channel {
        crate::channels::Channel {
            id: id.into(),
            marble_id: "marble".into(),
            kind: crate::channels::CHANNEL_KIND_EMAIL.into(),
            name: "Owner mail".into(),
            enabled: true,
            connector_id: None,
            inbound: crate::channels::ChannelInbound {
                enabled: false,
                address_or_channel: String::new(),
                webhook_path: None,
                resolved_channel_id: None,
                processed_events: Vec::new(),
                email_initialized: false,
                next_email_poll_at: 0,
            },
            outbound: crate::channels::ChannelOutbound {
                default_target: "owner@example.com".into(),
                send_as_user: true,
            },
            created_at: 1,
            updated_at: 1,
            last_error: String::new(),
        }
    }

    #[test]
    fn cli_start_binds_the_calling_marble_and_scope_not_caller_supplied_ids() {
        let root =
            std::env::temp_dir().join(format!("marble-cli-context-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scope = ToolScope::new("chat-cli-context", "task-cli-context");

        let outcome = pool.marble_tool(
            "marble",
            &root,
            &scope,
            CLI_START,
            &json!({
                "cli":"shell",
                "workspace":root,
                "prompt":"printf context-probe",
                "marbleId":"forged-marble",
                "conversationId":"forged-conversation",
                "taskId":"forged-task"
            }),
        );
        assert!(!outcome.is_error, "cli.start failed: {outcome:?}");
        let body: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["session"]["marbleId"], "marble");
        assert_eq!(body["session"]["conversationId"], "chat-cli-context");
        assert_eq!(body["session"]["taskId"], "task-cli-context");
        let session = body["session"]["id"].as_str().unwrap().to_string();
        let _ = pool.marble_tool(
            "marble",
            &root,
            &scope,
            CLI_STOP,
            &json!({"session":session,"reason":"context test complete"}),
        );
        let listed = pool.marble_tool("marble", &root, &scope, CLI_LIST, &json!({}));
        assert!(!listed.is_error, "cli.list failed: {listed:?}");
        let listed: Value = serde_json::from_str(&listed.text).unwrap();
        assert!(listed["sessions"].is_array());
        assert_eq!(listed["cli"].as_array().map(Vec::len), Some(6));
    }

    #[test]
    fn channel_send_only_creates_an_exact_pending_confirmation() {
        let root =
            std::env::temp_dir().join(format!("marble-channel-send-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        pool.lock_state().channels.push(email_channel("channel-1"));
        let scope = ToolScope::new("chat", "task-channel");

        let outcome = pool.marble_tool(
            "marble",
            &root,
            &scope,
            CHANNEL_SEND,
            &json!({
                "channel":"Owner mail",
                "subject":"Exact subject",
                "body":"\npassword: abc123\nExact body with owner@example.com\n"
            }),
        );
        assert!(!outcome.is_error, "channel.send failed: {outcome:?}");
        let body: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(body["sent"], false);
        assert_eq!(body["status"], "pendingConfirmation");
        let draft_id = body["draftId"].as_str().unwrap().to_string();

        let state = pool.lock_state();
        assert_eq!(state.channel_drafts.len(), 1);
        let draft = &state.channel_drafts[0];
        assert_eq!(draft.id, draft_id);
        assert_eq!(draft.status, "draft");
        assert_eq!(draft.created_by, "agent");
        assert_eq!(draft.target, "owner@example.com");
        assert_eq!(draft.subject.as_deref(), Some("Exact subject"));
        assert_eq!(
            draft.body,
            "\npassword: abc123\nExact body with owner@example.com\n"
        );
        let rows: Vec<_> = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "sendConfirmation")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status.as_deref(), Some("pending"));
        assert_eq!(rows[0].payload["draftId"].as_str(), Some(draft_id.as_str()));
        assert_eq!(rows[0].payload["channelId"].as_str(), Some("channel-1"));
        assert_eq!(
            rows[0].payload["target"].as_str(),
            Some("owner@example.com")
        );
        drop(state);

        let again = pool.marble_tool(
            "marble",
            &root,
            &scope,
            CHANNEL_SEND,
            &json!({"draftId":draft_id}),
        );
        assert!(!again.is_error, "channel.send draftId failed: {again:?}");
        let again: Value = serde_json::from_str(&again.text).unwrap();
        assert_eq!(again["sent"], false);
        assert_eq!(again["alreadyPending"], true);
        assert_eq!(
            pool.lock_state()
                .transcript
                .iter()
                .filter(|entry| entry.kind == "sendConfirmation")
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn channel_draft_never_creates_a_send_confirmation() {
        let root =
            std::env::temp_dir().join(format!("marble-channel-draft-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        pool.lock_state().channels.push(email_channel("channel-1"));
        let scope = ToolScope::new("chat", "task-channel-draft");
        let outcome = pool.marble_tool(
            "marble",
            &root,
            &scope,
            CHANNEL_DRAFT,
            &json!({"channel":"channel-1","body":"Draft only"}),
        );
        assert!(!outcome.is_error, "channel.draft failed: {outcome:?}");
        let body: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(body["sent"], false);
        assert_eq!(body["draft"]["status"], "draft");
        assert!(
            pool.lock_state()
                .transcript
                .iter()
                .all(|entry| entry.kind != "sendConfirmation")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn page_tools_create_list_and_revision_checked_update() {
        let root = std::env::temp_dir().join(format!("marble-pages-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scope = ToolScope::new("chat-pages", "task-pages");
        let outcome = pool.marble_tool(
            "marble",
            &root,
            &scope,
            PAGE_CREATE,
            &json!({
                "title":"Weekly report",
                "kind":"report",
                "visibility":"shared",
                "blocks":[{"id":"intro","type":"markdown","data":{"text":" exact text\n"}}]
            }),
        );
        assert!(!outcome.is_error, "page.create failed: {outcome:?}");
        let created: Value = serde_json::from_str(&outcome.text).unwrap();
        let page_id = created["page"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["page"]["conversationId"], "chat-pages");
        assert_eq!(created["page"]["revision"], 1);
        assert!(created["page"]["shareToken"].as_str().is_some());
        assert_eq!(
            pool.lock_state().pages[0].blocks[0].data["text"],
            " exact text\n"
        );

        let list = pool.marble_tool("marble", &root, &scope, PAGE_LIST, &json!({}));
        assert!(!list.is_error, "page.list failed: {list:?}");
        let list: Value = serde_json::from_str(&list.text).unwrap();
        assert_eq!(list["pages"].as_array().unwrap().len(), 1);
        assert!(list["pages"][0].get("blocks").is_none());
        assert_eq!(list["pages"][0]["blockCount"], 1);

        let stale = pool.marble_tool(
            "marble",
            &root,
            &scope,
            PAGE_UPDATE,
            &json!({"id":page_id,"revision":99,"visibility":"private"}),
        );
        assert!(stale.is_error);
        assert!(stale.text.contains("current revision"));

        let update = pool.marble_tool(
            "marble",
            &root,
            &scope,
            PAGE_UPDATE,
            &json!({"id":page_id,"revision":1,"visibility":"private"}),
        );
        assert!(!update.is_error, "page.update failed: {update:?}");
        let updated: Value = serde_json::from_str(&update.text).unwrap();
        assert_eq!(updated["changed"], true);
        assert_eq!(updated["page"]["revision"], 2);
        assert!(updated["page"].get("shareToken").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rejected_skill_save_leaves_the_existing_skill_byte_for_byte_intact() {
        let root =
            std::env::temp_dir().join(format!("marble-skill-save-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scope = ToolScope::new("chat", "task");
        let valid = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"#!/bin/sh\necho hi\n",
        );
        let first = pool.marble_tool(
            "marble",
            &root,
            &scope,
            SKILL_SAVE,
            &save_args(json!([{"path":"run.sh","contentBase64":valid,"executable":true}])),
        );
        assert!(!first.is_error, "the original save succeeds: {first:?}");

        // The replacement batch carries one valid file and one file the store
        // must refuse: the secret-content rule rejects the whole save.
        let secret = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"token is ghp_0123456789abcdefghijklmnop",
        );
        let overwritten = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"#!/bin/sh\necho corrupted\n",
        );
        let rejected = pool.marble_tool(
            "marble",
            &root,
            &scope,
            SKILL_SAVE,
            &save_args(json!([
                {"path":"run.sh","contentBase64":overwritten,"executable":true},
                {"path":"notes.txt","contentBase64":secret}
            ])),
        );
        assert!(rejected.is_error, "the batch is rejected: {rejected:?}");

        let state = pool.lock_state();
        let skill = state
            .memory
            .skills
            .iter()
            .find(|skill| skill.name == "artifact")
            .expect("the original skill survives");
        assert_eq!(
            skill.files.len(),
            1,
            "the rejected batch added no file metadata: {:?}",
            skill.files
        );
        assert_eq!(skill.files[0].path, "run.sh");
        let store = crate::store::StateStore::in_data_dir(&root);
        let bytes = crate::skills::read_file(&store, skill, "run.sh").unwrap();
        assert_eq!(
            bytes, b"#!/bin/sh\necho hi\n",
            "the original bytes are untouched"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn transcript_snippets(outcome: &ToolOutcome) -> Vec<String> {
        assert!(!outcome.is_error, "transcript search failed: {outcome:?}");
        let body: Value = serde_json::from_str(&outcome.text).unwrap();
        body["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["snippet"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn shared_thread_transcript_search_cannot_reveal_private_or_other_thread_rows() {
        let root =
            std::env::temp_dir().join(format!("marble-shared-search-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let (scope, thread_id) = {
            let mut state = pool.lock_state();
            state.prism.install_template();
            let thread = state.start_everyone_thread("migration thread");
            let other = state.start_everyone_thread("other thread");
            let session = crate::everyone::ticket_session_id("lead", &thread.id);
            let scope = ToolScope::new(session, "task-ticket-search");
            state.bind_thread(&scope.task_id, Some(&thread.id));
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
                kind: "user".into(),
                text: "please compare the migration plan".into(),
                thread_id: Some(thread.id.clone()),
                task_id: "task-public".into(),
                at: 1,
                ..Default::default()
            });
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: scope.conversation_id.clone(),
                kind: "assistant".into(),
                text: "the shared migration plan uses two phases".into(),
                task_id: scope.task_id.clone(),
                at: 2,
                ..Default::default()
            });
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
                kind: "assistant".into(),
                text: "another thread migration plan stays out".into(),
                thread_id: Some(other.id.clone()),
                task_id: "task-other".into(),
                at: 3,
                ..Default::default()
            });
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: "chat-private".into(),
                kind: "assistant".into(),
                text: "the private migration plan must stay hidden".into(),
                task_id: "task-private".into(),
                at: 4,
                ..Default::default()
            });
            (scope, thread.id)
        };
        assert!(crate::everyone::is_ticket_session(&scope.conversation_id));
        assert_eq!(
            crate::everyone::scoped_thread(&scope.conversation_id),
            Some(thread_id.as_str())
        );

        let outcome = pool.marble_tool(
            "lead",
            &root,
            &scope,
            TRANSCRIPT_SEARCH,
            &json!({"query":"migration plan","limit":10}),
        );
        let snippets = transcript_snippets(&outcome);
        assert!(
            snippets
                .iter()
                .any(|snippet| snippet.contains("shared migration plan")),
            "shared rows are searchable: {snippets:?}"
        );
        assert!(
            snippets
                .iter()
                .any(|snippet| snippet.contains("please compare the migration plan")),
            "public thread rows are searchable: {snippets:?}"
        );
        assert!(
            !snippets
                .iter()
                .any(|snippet| snippet.contains("private migration plan")),
            "private rows are hidden: {snippets:?}"
        );
        assert!(
            !snippets
                .iter()
                .any(|snippet| snippet.contains("another thread migration plan")),
            "other shared threads are hidden: {snippets:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_root_transcript_search_cannot_reveal_private_rows() {
        let root =
            std::env::temp_dir().join(format!("marble-root-search-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scope = ToolScope::new("everyone-session-lobby__lead", "task-root-search");
        {
            let mut state = pool.lock_state();
            state.prism.install_template();
            crate::everyone::ensure_conversation(&mut state);
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
                kind: "assistant".into(),
                text: "the shared root migration plan is visible".into(),
                task_id: scope.task_id.clone(),
                at: 1,
                ..Default::default()
            });
            let thread = state.start_everyone_thread("separate root thread");
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
                kind: "assistant".into(),
                text: "the threaded root migration plan stays in its thread".into(),
                thread_id: Some(thread.id),
                task_id: "task-threaded-root".into(),
                at: 2,
                ..Default::default()
            });
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: "chat-private".into(),
                kind: "assistant".into(),
                text: "the private root migration plan is hidden".into(),
                task_id: "task-private-root".into(),
                at: 3,
                ..Default::default()
            });
        }

        let outcome = pool.marble_tool(
            "lead",
            &root,
            &scope,
            TRANSCRIPT_SEARCH,
            &json!({"query":"migration plan","limit":10}),
        );
        let snippets = transcript_snippets(&outcome);
        assert!(
            snippets
                .iter()
                .any(|snippet| snippet.contains("shared root migration plan")),
            "shared root rows are searchable: {snippets:?}"
        );
        assert!(
            !snippets
                .iter()
                .any(|snippet| snippet.contains("private root migration plan")),
            "private rows are hidden: {snippets:?}"
        );
        assert!(
            !snippets
                .iter()
                .any(|snippet| snippet.contains("threaded root migration plan")),
            "threaded rows stay out of the root search: {snippets:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn routed_requests_use_the_task_prompt_not_redacted_display_text() {
        let root =
            std::env::temp_dir().join(format!("marble-route-input-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scope = ToolScope::new("chat-route-input", "task-route-input");
        let original = "send the notes to alice@example.com";
        {
            let mut state = pool.lock_state();
            state.prism.install_template();
            state.tasks.push(crate::state::TaskRecord {
                id: scope.task_id.clone(),
                conversation_id: scope.conversation_id.clone(),
                status: "running".into(),
                owner: "agent".into(),
                prompt: original.into(),
                ..Default::default()
            });
            state.push_transcript(crate::state::TranscriptEntry {
                conversation_id: scope.conversation_id.clone(),
                kind: "user".into(),
                text: original.into(),
                task_id: scope.task_id.clone(),
                at: 1,
                ..Default::default()
            });
        }

        let outcome = pool.marble_tool(
            "lead",
            &root,
            &scope,
            MARBLE_ASK,
            &json!({"to":"Engineer","question":"check the recipient"}),
        );
        assert!(!outcome.is_error, "the ask is admitted: {outcome:?}");
        let batches = pool
            .batches
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let batch = batches.get(&scope.task_id).expect("the ask opens a batch");
        assert_eq!(batch.original_request, original);
        assert!(
            !batch.original_request.contains("[redacted-email]"),
            "routing keeps the authoritative input rather than display redaction"
        );
        drop(batches);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn desktop_step_events_include_timestamp_and_turn_identity() {
        let events = crate::events::EventBus::default();
        let event = events.publish(
            "chat",
            "task",
            "desktop.step",
            desktop_step_event_data("Lead", crate::desktop::DESKTOP_SCREENSHOT, "Firefox", false),
        );
        let encoded = crate::events::EventBus::encode(&event);
        assert_eq!(encoded["conversationId"], "chat");
        assert_eq!(encoded["taskId"], "task");
        assert_eq!(encoded["data"]["tool"], crate::desktop::DESKTOP_SCREENSHOT);
        assert_eq!(encoded["data"]["app"], "Firefox");
        assert!(
            encoded["data"]["at"]
                .as_str()
                .is_some_and(|at| at.ends_with('Z'))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_desktop_screenshot_path_is_attachable_from_the_active_chat_workspace() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let data = std::env::temp_dir().join(format!(
            "marble-private-desktop-workspace-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&data).unwrap();
        let store = crate::store::StateStore::in_data_dir(&data);
        let chat_root = store.conversation_root("chat-private").unwrap();
        let workspace = chat_root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut state = crate::state::ProductState::default();
        state.conversation_mut("chat-private").private_storage = true;
        let scope = ToolScope::new("chat-private", "task");
        let engine = data.join("engine-workspace");
        std::fs::create_dir_all(&engine).unwrap();

        let active = desktop_workspace(&state, Some(&store), &scope, &engine);
        assert_eq!(active, workspace);
        let socket = data.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let jpeg = [0xff, 0xd8, 0xff, 0xd9];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, jpeg);
        let server = std::thread::spawn(move || {
            // The proxy attaches to the managed desktop before dispatching, so
            // answer the attach-time status probes as a current protocol-3
            // agent until the frame request arrives.
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-1\"}}\n",
                std::process::id()
            );
            for _ in 0..8 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                match serde_json::from_str::<Value>(&line).unwrap()["action"]
                    .as_str()
                    .unwrap_or_default()
                {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "frame" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(format!("{{\"jpeg\":\"{encoded}\"}}\n").as_bytes())
                            .unwrap();
                        return;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the frame action never reached the agent");
        });
        let desktop = crate::desktop::DesktopProxy::new(socket)
            .with_manager(std::env::current_exe().unwrap(), workspace.clone());
        let outcome = desktop.execute(
            "lead",
            &scope,
            &active,
            crate::desktop::DESKTOP_SCREENSHOT,
            &json!({"sessionId":"session-1"}),
        );
        assert!(!outcome.is_error);
        assert_eq!(outcome.images.len(), 1);
        assert_eq!(outcome.images[0].0, "image/jpeg");
        assert_eq!(
            base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                &outcome.images[0].1
            )
            .unwrap(),
            jpeg.to_vec()
        );
        let result: Value = serde_json::from_str(&outcome.text).unwrap();
        let screenshot = std::path::PathBuf::from(result["path"].as_str().unwrap());
        assert!(screenshot.starts_with(&workspace));
        assert_eq!(std::fs::read(&screenshot).unwrap(), jpeg);
        assert!(attach_target(Some(&chat_root), None, None, screenshot.to_str().unwrap()).is_ok());
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn screenshot_requests_are_detected_for_desktop_auto_attach() {
        assert!(prompt_requests_desktop_capture(
            "open text editor, type hello, take a screenshot and send it in chat"
        ));
        assert!(prompt_requests_desktop_capture("show me my screen"));
        assert!(!prompt_requests_desktop_capture("type hello in the editor"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn requested_desktop_screenshots_are_attached_without_a_second_tool_turn() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let root =
            std::env::temp_dir().join(format!("marble-auto-attach-{}", crate::next_request_id()));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let socket = root.join("desktop-agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let jpeg = [0xff, 0xd8, 0xff, 0xd9];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, jpeg);
        let server = std::thread::spawn(move || {
            let status = format!(
                "{{\"agentProtocol\":3,\"agentPid\":{},\"sessionId\":\"session-attach\",\"frameSeq\":7}}\n",
                std::process::id()
            );
            for _ in 0..8 {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                match serde_json::from_str::<Value>(&line).unwrap()["action"]
                    .as_str()
                    .unwrap_or_default()
                {
                    "status" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(status.as_bytes())
                            .unwrap();
                    }
                    "frame" => {
                        stream
                            .try_clone()
                            .unwrap()
                            .write_all(format!("{{\"jpeg\":\"{encoded}\"}}\n").as_bytes())
                            .unwrap();
                        return;
                    }
                    other => panic!("unexpected desktop action {other}"),
                }
            }
            panic!("the frame action never reached the agent");
        });

        let mut state = crate::state::ProductState::default();
        state.prism.install_template();
        state.tasks.push(crate::state::TaskRecord {
            id: "task-attach".into(),
            conversation_id: "chat-attach".into(),
            marble_id: "lead".into(),
            status: "running".into(),
            owner: "agent".into(),
            prompt: "open text editor, type hello, take a screenshot and send it in chat".into(),
            at: 0,
            routine_id: String::new(),
        });
        let store = crate::store::StateStore::in_data_dir(&root);
        let desktop = Arc::new(
            crate::desktop::DesktopProxy::new(socket)
                .with_manager(std::env::current_exe().unwrap(), workspace.clone()),
        );
        let pool = PrismPool::new(crate::prism::PrismPoolParts {
            factory: Arc::new(|| -> std::process::Command {
                panic!("tool routing must not start an engine")
            }),
            core_binary: None,
            cwd: workspace.clone(),
            sessions: root.join("sessions"),
            state: Arc::new(Mutex::new(state)),
            store: Some(Arc::new(store)),
            live: crate::live::LiveStore::in_data_dir(&root),
            events: crate::events::EventBus::default(),
            cancels: crate::worker::CancelRegistry::default(),
            approvals: crate::conversation::ApprovalInbox::default(),
            timeout: Duration::from_secs(1),
        })
        .with_desktop_proxy(Some(desktop));
        let pool = Arc::new(pool);
        let scope = ToolScope::new("chat-attach", "task-attach");
        let outcome = pool.marble_tool(
            "lead",
            &workspace,
            &scope,
            crate::desktop::DESKTOP_SCREENSHOT,
            &json!({}),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        server.join().unwrap();
        let result: Value = serde_json::from_str(&outcome.text).unwrap();
        assert_eq!(result["autoAttached"], true);
        assert_eq!(result["attachedToReply"], true);
        assert_eq!(
            pool.reply_attachments
                .lock()
                .unwrap()
                .get("task-attach")
                .map(Vec::len),
            Some(1)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_refused_ask_stays_refused_rather_than_misused() {
        let refused = teach(
            MARBLE_ASK,
            ToolOutcome::refused("Finance is already waiting"),
        );
        assert!(refused.refused && refused.is_error);
        assert_eq!(refused.text, "Finance is already waiting");
        let misused = teach(MARBLE_ASK, ToolOutcome::error("to is required"));
        assert!(!misused.refused && misused.text.contains("Use glass.marble.ask like this"));
    }

    #[test]
    fn attach_finds_a_relative_file_in_the_chat_workspace_first() {
        let dir = std::env::temp_dir().join(format!("marble-attach-{}", std::process::id()));
        let chat = dir.join("chat/workspace");
        let root = dir.join("root");
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(chat.join("hello.swift"), "print(1)").unwrap();
        std::fs::write(root.join("notes.md"), "n").unwrap();
        let chat_root = dir.join("chat");
        let (file, base) =
            attach_target(Some(&chat_root), Some(&root), None, "hello.swift").unwrap();
        assert!(file.ends_with("chat/workspace/hello.swift"));
        assert!(file.starts_with(base));
        let (file, base) = attach_target(Some(&chat_root), Some(&root), None, "notes.md").unwrap();
        assert!(file.ends_with("root/notes.md") && file.starts_with(base));
        let absolute = chat.join("hello.swift");
        let (file, base) = attach_target(
            Some(&chat_root),
            Some(&root),
            None,
            absolute.to_str().unwrap(),
        )
        .unwrap();
        assert!(file.starts_with(base));
        assert_eq!(
            attach_target(Some(&chat_root), Some(&root), None, "missing.txt"),
            Err(AttachError::Missing)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn attaching_a_file_under_a_secrets_directory_in_the_workspace_is_allowed() {
        let dir =
            std::env::temp_dir().join(format!("marble-attach-secrets-{}", std::process::id()));
        let chat = dir.join("chat");
        let file = chat.join("workspace/secrets/README.md");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "not a credential").unwrap();
        assert!(attach_target(Some(&chat), None, None, "secrets/README.md").is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn attaching_another_chats_stored_file_is_outside_the_workspace() {
        let dir =
            std::env::temp_dir().join(format!("marble-attach-private-{}", std::process::id()));
        let current = dir.join("conversation-sessions/current");
        let other = dir.join("conversation-sessions/other");
        let workspace = dir.join("marble-workspace");
        let artifacts = dir.join("attachments/current");
        for root in [&current, &other, &workspace, &artifacts] {
            std::fs::create_dir_all(root).unwrap();
        }
        let file = other.join("artifact.png");
        std::fs::write(&file, b"private").unwrap();
        let result = attach_target(
            Some(&current),
            None,
            Some(&artifacts),
            file.to_str().unwrap(),
        );
        assert_eq!(result, Err(AttachError::Outside));
        assert_eq!(
            outside_workspace_message(file.to_str().unwrap(), "Researcher"),
            format!("{} is outside Researcher's workspace", file.display())
        );
        let capture = current.join("workspace/captures/screen.png");
        std::fs::create_dir_all(capture.parent().unwrap()).unwrap();
        std::fs::write(&capture, b"capture").unwrap();
        assert!(
            attach_target(
                Some(&current),
                None,
                Some(&artifacts),
                "captures/screen.png"
            )
            .is_ok()
        );
        std::fs::write(artifacts.join("chart.png"), b"chart").unwrap();
        assert!(attach_target(Some(&current), None, Some(&artifacts), "chart.png").is_ok());
        #[cfg(unix)]
        {
            let link = current.join("workspace/link.png");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(
                attach_target(Some(&current), None, Some(&artifacts), "link.png"),
                Err(AttachError::Outside)
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn attaching_core_private_session_data_is_refused_even_inside_workspace() {
        let dir =
            std::env::temp_dir().join(format!("marble-attach-core-private-{}", std::process::id()));
        let chat = dir.join("conversation-sessions/current");
        let workspace = chat.join("workspace");
        let artifacts = dir.join("attachments/current");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();
        for directory in [".core-config", ".core-data"] {
            let file = chat.join(directory).join("private");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"private").unwrap();
            assert_eq!(
                attach_target(Some(&chat), None, Some(&artifacts), file.to_str().unwrap()),
                Err(AttachError::Outside),
            );
        }
        let scoped_config = chat.join(".core-config-123/glass-core/config.toml");
        std::fs::create_dir_all(scoped_config.parent().unwrap()).unwrap();
        std::fs::write(&scoped_config, b"private").unwrap();
        assert_eq!(
            attach_target(
                Some(&chat),
                None,
                Some(&artifacts),
                scoped_config.to_str().unwrap()
            ),
            Err(AttachError::Outside)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn attaching_from_a_redirected_chat_workspace_is_refused() {
        let dir =
            std::env::temp_dir().join(format!("marble-attach-redirected-{}", std::process::id()));
        let chat = dir.join("chat");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, chat.join("workspace")).unwrap();
        assert_eq!(
            attach_target(Some(&chat), None, None, "secret.txt"),
            Err(AttachError::Outside)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn group_scope(pool: &Arc<PrismPool>, marble: &str, task: &str) -> (ToolScope, String) {
        let thread = {
            let mut state = pool.lock_state();
            if state.prism.get("researcher").is_none() {
                state.prism.install_template();
            }
            let group = crate::threads::GroupThread {
                members: vec![
                    "lead".into(),
                    "researcher".into(),
                    "engineer".into(),
                    "reviewer".into(),
                ],
                goal: "finish the group task".into(),
                done_when: "the answer is complete".into(),
                ..Default::default()
            };
            let thread = state.start_group_thread("Team work", group);
            state.upsert_task(crate::state::TaskRecord {
                id: task.into(),
                conversation_id: crate::threads::GROUP_CONVERSATION.into(),
                marble_id: marble.into(),
                status: "running".into(),
                owner: "prism".into(),
                prompt: "answer as a team".into(),
                ..Default::default()
            });
            state.bind_thread(task, Some(&thread.id));
            thread.id
        };
        (
            ToolScope::new(crate::everyone::session_id(marble, Some(&thread)), task),
            thread,
        )
    }

    #[test]
    fn group_round_peers_can_ask_and_delegate_with_inline_rows() {
        let root = std::env::temp_dir().join(format!(
            "marble-group-peer-route-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let (ask_scope, thread) = group_scope(&pool, "researcher", "task-group-ask");

        let asked = pool.marble_tool(
            "researcher",
            &root,
            &ask_scope,
            MARBLE_ASK,
            &json!({"to":"Engineer","question":"check the implementation constraint"}),
        );
        assert!(!asked.is_error, "a peer ask is admitted: {asked:?}");
        {
            let state = pool.lock_state();
            assert!(
                state.transcript.iter().any(|entry| {
                    entry.kind == "handoff"
                        && entry.task_id == ask_scope.task_id
                        && entry.thread_id.as_deref() == Some(thread.as_str())
                }),
                "the ask posts inline in the group thread"
            );
        }

        let (delegate_scope, _) = group_scope(&pool, "researcher", "task-group-delegate");
        let delegated = pool.marble_tool(
            "researcher",
            &root,
            &delegate_scope,
            MARBLE_DELEGATE,
            &json!({"tasks":[
                {"to":"Engineer","brief":"check the implementation constraint"},
                {"to":"Reviewer","brief":"check the release risk"}
            ]}),
        );
        assert!(
            !delegated.is_error,
            "a peer delegation is admitted inside the group round: {delegated:?}"
        );

        let everyone_scope = ToolScope::new(
            crate::everyone::session_id("researcher", Some("thread-everyone")),
            "task-everyone-delegate",
        );
        let everyone_delegated = pool.marble_tool(
            "researcher",
            &root,
            &everyone_scope,
            MARBLE_DELEGATE,
            &json!({"tasks":[{"to":"Engineer","brief":"check the shared-plane constraint"}]}),
        );
        assert!(
            !everyone_delegated.is_error,
            "peer delegation is also admitted in an Everyone round: {everyone_delegated:?}"
        );

        let outside = ToolScope::new("chat-private", "task-private-delegate");
        let refused = pool.marble_tool(
            "researcher",
            &root,
            &outside,
            MARBLE_DELEGATE,
            &json!({"tasks":[{"to":"Engineer","brief":"check the constraint"}]}),
        );
        assert!(refused.is_error);
        assert!(
            refused.text.contains("only Lead") || refused.text.contains("you do not hold"),
            "outside the group delegation remains Lead orchestration: {refused:?}"
        );

        let (lead_scope, _) = group_scope(&pool, "lead", "task-group-handoff");
        let handoff = pool.marble_tool(
            "lead",
            &root,
            &lead_scope,
            MARBLE_HANDOFF,
            &json!({"to":"Engineer","brief":"take over the group task"}),
        );
        assert!(handoff.is_error);
        assert!(
            handoff
                .text
                .contains("handing off is refused in a group round")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn group_round_peer_routing_keeps_loop_depth_and_count_guards() {
        let root = std::env::temp_dir().join(format!(
            "marble-group-route-guards-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);

        let (cycle_scope, _) = group_scope(&pool, "researcher", "task-group-cycle");
        pool.task_chains
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(cycle_scope.task_id.clone(), vec!["engineer".into()]);
        let cycle = pool.marble_tool(
            "researcher",
            &root,
            &cycle_scope,
            MARBLE_ASK,
            &json!({"to":"Engineer","question":"answer back"}),
        );
        assert!(cycle.is_error);
        assert!(cycle.text.contains("already waiting on this chain"));

        let (depth_scope, _) = group_scope(&pool, "researcher", "task-group-depth");
        pool.task_chains
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                depth_scope.task_id.clone(),
                vec!["lead".into(), "engineer".into()],
            );
        let depth = pool.marble_tool(
            "researcher",
            &root,
            &depth_scope,
            MARBLE_ASK,
            &json!({"to":"Reviewer","question":"check one fact"}),
        );
        assert!(depth.is_error);
        assert!(depth.text.contains("already been passed along twice"));

        let (delegate_depth_scope, _) =
            group_scope(&pool, "researcher", "task-group-delegate-depth");
        pool.task_chains
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                delegate_depth_scope.task_id.clone(),
                vec!["lead".into(), "engineer".into()],
            );
        let delegate_depth = pool.marble_tool(
            "researcher",
            &root,
            &delegate_depth_scope,
            MARBLE_DELEGATE,
            &json!({"tasks":[{"to":"Reviewer","brief":"review one nested slice"}]}),
        );
        assert!(delegate_depth.is_error);
        assert!(
            delegate_depth
                .text
                .contains("already been passed along twice")
        );

        let (fanout_scope, _) = group_scope(&pool, "researcher", "task-group-delegate-fanout");
        let fanout = pool.marble_tool(
            "researcher",
            &root,
            &fanout_scope,
            MARBLE_DELEGATE,
            &json!({"tasks":[
                {"to":"Lead","brief":"one"},
                {"to":"Engineer","brief":"two"},
                {"to":"Reviewer","brief":"three"},
                {"to":"Designer","brief":"four"},
                {"to":"Finance","brief":"five"}
            ]}),
        );
        assert!(fanout.is_error);
        assert!(fanout.text.contains("at most 4 Marbles at once"));

        let (count_scope, _) = group_scope(&pool, "researcher", "task-group-count");
        pool.ask_counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(count_scope.task_id.clone(), MAX_ASKS);
        let count = pool.marble_tool(
            "researcher",
            &root,
            &count_scope,
            MARBLE_ASK,
            &json!({"to":"Engineer","question":"check one fact"}),
        );
        assert!(count.is_error);
        assert!(count.text.contains("already asked"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn board_update_creates_updates_and_protects_item_ownership() {
        let root =
            std::env::temp_dir().join(format!("marble-board-route-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        {
            let mut state = pool.lock_state();
            state.upsert_task(crate::state::TaskRecord {
                id: "task-board".into(),
                conversation_id: "chat".into(),
                marble_id: "lead".into(),
                status: "running".into(),
                owner: "agent".into(),
                ..Default::default()
            });
        }
        let scope = ToolScope::new("chat", "task-board");
        let created = pool.marble_tool(
            "marble",
            &root,
            &scope,
            BOARD_UPDATE,
            &json!({"task":"task-board","title":"implementation slice"}),
        );
        assert!(!created.is_error, "creation succeeds: {created:?}");
        let created: Value = serde_json::from_str(&created.text).unwrap();
        let item_id = created["board"]["items"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            created["board"]["items"][0]["ownerMarbleId"],
            Value::from("marble")
        );
        assert_eq!(
            created["board"]["items"][0]["status"],
            Value::from("queued")
        );

        let updated = pool.marble_tool(
            "marble",
            &root,
            &scope,
            BOARD_UPDATE,
            &json!({
                "task":"task-board",
                "item":item_id,
                "status":"blocked",
                "blockedOn":"waiting on review",
                "handoffNote":{"done":"slice split","next":"wire the client","files":["src/team.rs"]}
            }),
        );
        assert!(!updated.is_error, "update succeeds: {updated:?}");
        assert!(
            pool.events
                .since(0)
                .iter()
                .any(|event| event.kind == "task.updated" && event.task_id == "task-board"),
            "board mutations use the contract task invalidation event"
        );
        {
            let mut state = pool.lock_state();
            let board = state
                .team_boards
                .iter_mut()
                .find(|board| board.task_id == "task-board")
                .expect("the board exists");
            let item = &mut board.items[0];
            assert_eq!(item.status, "blocked");
            assert_eq!(item.blocked_on, "waiting on review");
            assert_eq!(
                item.handoff_note.as_ref().unwrap().files,
                vec!["src/team.rs"]
            );
            item.owner_marble_id = "lead".into();
        }
        let refused = pool.marble_tool(
            "marble",
            &root,
            &scope,
            BOARD_UPDATE,
            &json!({"task":"task-board","item":item_id,"status":"running"}),
        );
        assert!(refused.is_error, "another owner cannot update it");
        assert!(refused.text.contains("belongs to another Marble"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn board_default_marble_manages_tasks_with_an_empty_owner_id() {
        let root = std::env::temp_dir().join(format!(
            "marble-board-default-owner-{}",
            crate::next_request_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let pool = test_pool(&root);
        let scout_id = {
            let mut state = pool.lock_state();
            state.upsert_task(crate::state::TaskRecord {
                id: "task-default-owner".into(),
                conversation_id: "chat".into(),
                marble_id: String::new(),
                status: "running".into(),
                owner: "agent".into(),
                ..Default::default()
            });
            state
                .prism
                .add("Scout", "research", "star", 180, "", "")
                .unwrap()
                .id
                .clone()
        };
        let scope = ToolScope::new("chat", "task-default-owner");

        let assigned = pool.marble_tool(
            "marble",
            &root,
            &scope,
            BOARD_UPDATE,
            &json!({"task":"task-default-owner","owner":scout_id,"title":"research slice"}),
        );
        assert!(
            !assigned.is_error,
            "the default Marble assigns its own task's slices: {assigned:?}"
        );
        let assigned: Value = serde_json::from_str(&assigned.text).unwrap();
        let item_id = assigned["board"]["items"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let updated = pool.marble_tool(
            "marble",
            &root,
            &scope,
            BOARD_UPDATE,
            &json!({"task":"task-default-owner","item":item_id,"status":"running"}),
        );
        assert!(
            !updated.is_error,
            "the default Marble manages another owner's item on its own task: {updated:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_handoff_reply_lands_in_the_main_chat_not_the_working_thread() {
        let mut state = crate::state::ProductState::default();
        state.task_threads.insert("t-r".into(), "thread-r".into());
        state.push_transcript(TranscriptEntry {
            conversation_id: "chat-lead".into(),
            kind: "pending".into(),
            task_id: "t-r".into(),
            ..Default::default()
        });
        let (placed, removed) = handoff_reply(
            &mut state,
            TranscriptEntry {
                conversation_id: "chat-lead".into(),
                kind: "assistant".into(),
                text: "**Five** splits".into(),
                task_id: "t-r".into(),
                speaker: "researcher".into(),
                ..Default::default()
            },
        );
        let placed = placed.unwrap();
        assert_eq!(placed.thread_id, None);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].1.as_deref(), Some("thread-r"));
        let rows: Vec<_> = state
            .transcript
            .iter()
            .filter(|e| e.conversation_id == "chat-lead")
            .map(|e| (e.kind.as_str(), e.thread_id.clone()))
            .collect();
        assert_eq!(rows, [("assistant", None)]);
    }
}
