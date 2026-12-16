//! The agent loop.
//!
//! One shape, no exceptions: stream a turn, run whatever tools it asked for,
//! feed the results back, repeat until it stops asking. Everything else in
//! glass is a detail hanging off this.

use std::path::Path;

use glass_mod_api::{Message, Mod_, ToolCall, ToolOutput, TurnContext};

use crate::compact;
use crate::concurrency;
use crate::ext;
use crate::provider::{self, Event, Provider, Request};
use crate::readguard;
use crate::session::{Record, Session};
use crate::tools::{self, State};
use crate::verify;
use crate::warmer::{CacheSnapshot, Warmer};

fn parallel_bash_call<'a>(
    index: usize,
    calls: &'a std::collections::HashMap<usize, ToolCall>,
    approvals: &'a std::collections::HashMap<usize, crate::sandbox::SessionApprovals>,
) -> Result<(&'a ToolCall, &'a crate::sandbox::SessionApprovals), &'static str> {
    let call = calls
        .get(&index)
        .ok_or("parallel tool batch referenced an unknown call index")?;
    let approval = approvals
        .get(&index)
        .ok_or("parallel tool batch has no approval context for its call index")?;
    Ok((call, approval))
}

#[cfg(test)]
mod parallel_bash_call_tests {
    use super::*;

    #[test]
    fn placeholder_question_detection() {
        assert!(placeholder_question(r#"{"question":"Placeholder"}"#));
        assert!(placeholder_question(r#"{"question":"placeholder."}"#));
        assert!(placeholder_question(r#"{"question":"TBD"}"#));
        assert!(!placeholder_question(
            r#"{"question":"Which region should I deploy to?"}"#
        ));
        assert!(!placeholder_question(
            r#"{"question":"placeholder or not, answer this properly now"}"#
        ));
        assert!(!placeholder_question("not json"));
    }

    #[test]
    fn missing_call_index_returns_an_error() {
        let calls = std::collections::HashMap::new();
        let approvals = std::collections::HashMap::new();

        assert!(matches!(
            parallel_bash_call(7, &calls, &approvals),
            Err("parallel tool batch referenced an unknown call index")
        ));
    }

    #[test]
    fn missing_approval_context_returns_an_error() {
        let calls = std::collections::HashMap::from([(
            7,
            ToolCall {
                id: "bash-7".into(),
                name: "bash".into(),
                arguments: r#"{"command":"true"}"#.into(),
            },
        )]);
        let approvals = std::collections::HashMap::new();

        assert!(matches!(
            parallel_bash_call(7, &calls, &approvals),
            Err("parallel tool batch has no approval context for its call index")
        ));
    }
}

/// Condense tool output to one line for the activity feed.
///
/// The full text is always in the log and always goes to the model; this is
/// only what scrolls past on screen, so it must stay short enough that a long
/// turn does not bury the conversation.
/// True when every question in an ask_user_question call is a bare placeholder
/// word rather than an actual question. Checked loosely on purpose: punctuation
/// and case should not save "placeholder." from rejection.
fn placeholder_question(arguments: &str) -> bool {
    const PLACEHOLDERS: [&str; 6] = [
        "placeholder",
        "todo",
        "tbd",
        "lorem ipsum",
        "question here",
        "your question",
    ];
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return false;
    };
    let mut questions = Vec::new();
    if let Some(question) = value["question"].as_str() {
        questions.push(question);
    }
    if let Some(list) = value["questions"].as_array() {
        for entry in list {
            if let Some(question) = entry["question"].as_str().or_else(|| entry.as_str()) {
                questions.push(question);
            }
        }
    }
    !questions.is_empty()
        && questions.iter().all(|question| {
            let normalized = question
                .trim()
                .trim_end_matches(['.', '?', '!'])
                .to_ascii_lowercase();
            PLACEHOLDERS.contains(&normalized.as_str())
        })
}

fn summarize_output(body: &str) -> String {
    const MAX: usize = 160;
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "(no output)".to_string();
    }
    let first = trimmed.lines().next().unwrap_or("").trim();
    if first.starts_with("[exit ") && !first.starts_with("[exit 0]") {
        let preview = trimmed.lines().skip(1).find(|line| !line.trim().is_empty());
        if let Some(preview) = preview {
            return format!(
                "{}\n{}",
                first.chars().take(48).collect::<String>(),
                preview.trim().chars().take(MAX).collect::<String>()
            );
        }
    }
    let count = trimmed.lines().count();
    let mut s: String = first.chars().take(MAX).collect();
    if count > 1 {
        s.push_str(&format!(" … ({} lines)", count));
    } else if first.chars().count() > MAX {
        s.push('…');
    }
    s
}
/// What one turn produced.
pub struct TurnOutput {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<crate::provider::Usage>,
    /// Latest model request input, separate from aggregated turn usage.
    pub last_input: Option<u32>,
    pub warnings: Vec<String>,
    chat_reasoning: Option<String>,
    chat_response: bool,
    displayed_text_bytes: usize,
}

/// Why the loop stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// The model finished without asking for tools.
    Finished,
    /// The tool-call budget for this turn was exhausted.
    ToolBudget,
    /// The user steered, so the turn stopped early to take the correction.
    Steered,
    Cancelled,
}

impl TurnOutput {
    /// True when the model asked for at least one tool.
    pub fn wants_tools(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// Something the loop wants shown to the user while it is working.
///
/// The agent never writes to the terminal itself: streaming is a UI concern and
/// a headless caller should not have output appearing under it. The observer is
/// how the loop reports progress without depending on a renderer.
pub enum Progress<'a> {
    /// Waiting for the provider to begin its response.
    Waiting,
    /// Assistant text arriving, chunk by chunk.
    Text(&'a str),
    /// Provider-exposed reasoning text or public summary.
    Reasoning(&'a str),
    /// Provider-reported usage for one completed model response stream. This is
    /// an increment, never the aggregate for a multi-round turn.
    Usage {
        usage: crate::provider::Usage,
        rate_card: Option<crate::pricing::RateCard>,
    },
    /// A tool is about to run.
    ToolStart {
        call_id: &'a str,
        name: &'a str,
        command: Option<&'a str>,
    },
    /// A tool finished, with the tail of its output.
    ToolEnd {
        call_id: &'a str,
        summary: String,
        output: &'a str,
    },
    /// Context was compacted.
    Compacted { kept: usize, dropped: usize },
    /// The user interrupted the turn with a correction.
    Steered(&'a str),
    /// A write was refused because the file had not been read.
    BlockedByGuard(&'a str),
    /// A transient provider failure is being retried.
    Retrying {
        attempt: u8,
        delay_s: u64,
        reason: String,
    },
    /// A provider notice such as an automatic model fallback.
    ProviderNotice(&'a str),
    /// A failed provider stream with a caller-safe cause.
    ProviderFailure(&'a str),
}

/// Run `f` with the host-tool bridge an extension may use during a hook.
///
/// Only `bash` and `state` are exposed: those are the tools the model already
/// has, so nesting cannot widen an extension's reach beyond the base surface.
/// Used by `run_tool` and by `rewrite_tool_result` (auto-verify runs the
/// project's verifier from inside that hook). Callback-shaped so the mutable
/// borrow of `state` cannot outlive the call.
fn with_tool_bridge<R>(
    workspace: &std::path::Path,
    state: &mut State,
    call_id: &str,
    secrets: &crate::secrets::SecretVault,
    f: impl FnOnce(&mut dyn FnMut(&str, &str) -> String) -> R,
) -> R {
    let workspace = workspace.to_path_buf();
    let id = format!("{call_id}-nested");
    let mut bridge = move |tool: &str, args: &str| -> String {
        let inner = ToolCall {
            id: id.clone(),
            name: tool.to_string(),
            arguments: args.to_string(),
        };
        match tool {
            "bash" => {
                let outcome = tools::bash_owned_sensitive(
                    &inner,
                    &workspace,
                    &std::sync::atomic::AtomicBool::new(false),
                    &crate::sandbox::SessionApprovals::default(),
                    None,
                    secrets.has_redactors(),
                );
                let _ = crate::requests::take_tool_child_environment(&id);
                secrets.redact(&outcome.body)
            }
            "state" => state.apply(&inner).body,
            other => format!("error: extensions may only call bash or state, not `{other}`"),
        }
    };
    f(&mut bridge)
}

enum StreamUpdate {
    Event(Event),
    Pricing(String, Option<crate::pricing::RateCard>),
    Retry {
        attempt: u8,
        delay_s: u64,
        reason: String,
    },
}
struct StreamWorker {
    receiver: std::sync::mpsc::Receiver<StreamUpdate>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Drop for StreamWorker {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Send provider updates through the bounded queue without leaving the reader
/// thread stuck in `SyncSender::send` after its consumer is cancelled or
/// dropped. A slow consumer still applies backpressure; the producer checks
/// cancellation while waiting for capacity.
fn send_stream_update(
    tx: &std::sync::mpsc::SyncSender<StreamUpdate>,
    cancel: &std::sync::atomic::AtomicBool,
    mut update: StreamUpdate,
    trace_id: u64,
    runtime_turn_hash: Option<&str>,
) -> bool {
    let mut blocked_at: Option<std::time::Instant> = None;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            if trace_id != 0
                && let Some(started) = blocked_at
            {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "provider_stream_queue_wait_cancelled",
                    Some(started.elapsed().as_micros()),
                    runtime_turn_hash,
                );
            }
            return false;
        }
        match tx.try_send(update) {
            Ok(()) => {
                if trace_id != 0
                    && let Some(started) = blocked_at
                {
                    crate::requests::diagnostic_phase(
                        trace_id,
                        "agent",
                        "provider_stream_queue_wait_complete",
                        Some(started.elapsed().as_micros()),
                        runtime_turn_hash,
                    );
                }
                return true;
            }
            Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                update = returned;
                blocked_at.get_or_insert_with(std::time::Instant::now);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
}

pub type HostExecutor<'a> =
    Box<dyn FnMut(&ToolCall, &mut dyn FnMut(&mut Option<String>), u64) -> HostToolOutcome + 'a>;

pub struct HostToolOutcome {
    pub outcome: tools::Outcome,
    pub attachments: Vec<Record>,
}
impl HostToolOutcome {
    pub fn plain(outcome: tools::Outcome) -> Self {
        Self {
            outcome,
            attachments: Vec::new(),
        }
    }
}
type HostedExecution<'a> = (Vec<(String, String, String)>, HostExecutor<'a>);

pub struct Agent<'a> {
    on_text_block: Option<TextBlockSink<'a>>,
    text_block_sequence: u64,
    hosted: Option<HostedExecution<'a>>,
    mixed_hosted: Option<HostedExecution<'a>>,
    host_attachments: Vec<Record>,
    /// Tool results since this request began or its last goal check.
    goal_check_results: usize,
    /// Goal checks given on this request, so later ones can ask for the answer.
    goal_checks: usize,
    /// Identical web reads made on this request. Kept here, not read from the
    /// transcript, so a read compaction dropped still counts as done.
    request_reads: std::collections::HashMap<String, usize>,
    pub provider: &'a dyn Provider,
    pub session: &'a mut Session,
    pub state: &'a mut State,
    checklist_error: Option<String>,
    pub mods: &'a [Box<dyn Mod_>],
    /// External extensions. Separate from `mods` because they are child
    /// processes on a pipe rather than in-process trait objects.
    pub extensions: &'a mut ext::Registry,
    pub workspace: &'a Path,
    pub image_input: bool,
    pub max_tokens: u32,
    pub reasoning: Option<u32>,
    /// Whether ordinary tool-result rounds suppress provider reasoning while
    /// planning and error recovery still use the configured bounded budget.
    adaptive_reasoning: bool,
    /// Set after a clean tool batch; cleared by an error, validation repair,
    /// cancellation, or other surprise that deserves a deliberate next step.
    skip_reasoning_round: bool,
    /// Cap on tool calls per turn, so a confused model cannot loop forever.
    pub max_tool_rounds: usize,
    /// Model-invoked context tools (checkpoint/rewind/wait): off by default,
    /// enabled by `checkpoint_tools = true` in config. Appending is done in
    /// `tool_set` so a disabled feature costs zero schema bytes and an
    /// enabled one joins the frozen declared list at session start.
    pub checkpoint_tools: bool,
    /// Base system prompt, with mod contributions appended per request.
    base_prompt: String,
    /// Skill catalogue, appended after the prompt.
    catalogue: Option<String>,
    /// Who sent this turn and what it renders; never checkpointed.
    client_context: String,
    /// Project instructions from AGENTS.md / CLAUDE.md.
    project_instructions: Option<String>,
    /// Called as the loop makes progress. `None` disables reporting entirely.
    pub on_progress: Option<ProgressSink<'a>>,
    /// Interactive user-input channel, borrowed from the existing terminal reader.
    /// Headless/ACP agents leave this unset and never advertise elicitation support.
    input_keys: Option<&'a crate::input::KeyReader>,
    human: Option<HumanDecision<'a>>,
    /// Host negotiated masked secret entry over a verified Connect ingress.
    masked_secret_input: bool,
    host_secure_transport: bool,
    approved_calls: std::collections::HashMap<String, String>,
    /// Cached system-prompt contribution from extensions.
    ext_prompt: String,
    /// Size of the cacheable prefix, recomputed each request.
    prefix_bytes: usize,
    /// A correction the user typed mid-turn, applied before the next request.
    steer: Option<String>,
    /// Files the model has demonstrably read. Feeds the read-before-write guard.
    reads: readguard::ReadSet,
    /// Cache warmer, when the REPL provides one. The Agent owns
    /// no credentials, so the warmer is injected rather than built.
    pub warmer: Option<&'a Warmer>,
    stream_factory: Option<crate::warmer::ProviderFactory>,
    active_trace_id: Option<u64>,
    runtime_turn_hash: Option<String>,
    recovering: bool,
    read_only: bool,
    /// Host-selected subset of Core's native tools for a mixed session;
    /// `None` keeps every native tool.
    native_allow: Option<std::collections::HashSet<String>>,
    /// Whether a mixed session also offers Core's browser tools.
    mixed_browser: bool,
    automatic_memory: bool,
    /// Pre-tool-use shell hook (wave E); None = no hook configured.
    pre_tool_hook: Option<crate::hooks_shell::PreToolUse>,
    /// Post-write hook registry; the built-in verify pipeline runs after a
    /// write and the outcome is recorded on the turn.
    post_write_hooks: crate::hooks_shell::HookRegistry,
    /// Circuit breaker for paid summaries: three consecutive failures stop
    /// the paid path for the session while deterministic compaction continues.
    breaker: compact::Breaker,
    /// Whether this turn already spent its one context-overflow recovery.
    overflow_recovered: bool,
    empty_recovered: bool,
    empty_correction: bool,
    /// Throttled partial-output sidecar, when the session wants one.
    live: Option<crate::partial::Writer>,
    /// Repeated-tool-call detection across the current turn.
    loop_window: crate::loop_detect::LoopWindow,
    /// Count of tool calls run in this turn, for the read-staleness hint.
    tool_call_index: u64,
    /// Execution start for every call that reached a tool chip, keyed because
    /// concurrent batches finish out of order.
    tool_starts: std::collections::HashMap<String, std::time::Instant>,
    /// Exact child environment captured on bash worker threads, keyed by tool
    /// call id until the central finishing path writes its diagnostic row.
    worker_tool_environments: std::collections::HashMap<String, serde_json::Value>,
    /// Hashed schema identities for the exact provider tool catalogue in the
    /// current request; included in local diagnostics only after a failure.
    active_tool_catalog: Option<serde_json::Value>,
    /// Original request-local schemas used to validate the response from the
    /// exact provider request that offered them. Connect availability can
    /// change while a session is open.
    request_tool_schemas: Option<Vec<(String, serde_json::Value)>>,
    /// Backend from the most recent successful browser tool result.
    browser_backend: Option<String>,
    /// The cancellation token every extension tool call this turn runs
    /// under. Tripped when the user steers, so a slow extension stops
    /// waiting for results the turn no longer needs.
    turn_cancel: crate::ext::Cancel,
}

/// Lines of a written file echoed back to the model.
///
/// Bounded because a generated file can be thousands of lines; the model can
/// always read more with `bash`, and the point is to show that the write
/// landed, not to replace the file in the context.
const VERIFY_TAIL_LINES: usize = 40;

/// A progress callback.
type HumanDecision<'a> = Box<dyn Fn(&serde_json::Value) -> Result<serde_json::Value, String> + 'a>;

pub type ProgressSink<'a> = Box<dyn Fn(Progress<'_>) + 'a>;
type TextBlockSink<'a> = Box<dyn FnMut(&str) + 'a>;

impl Drop for Agent<'_> {
    /// The turn is over however it ended: the partial-output sidecar had a
    /// reason to exist only while the turn was running. A file that survives
    /// this is therefore evidence of a kill, which is exactly the signal the
    /// next open acts on.
    fn drop(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.finish();
        }
    }
}

impl<'a> Agent<'a> {
    /// Report a progress event if an observer is attached.
    fn emit(&self, p: Progress<'_>) {
        if let Some(f) = &self.on_progress {
            f(p);
        }
    }

    fn publish_stream_text(&mut self, out: &mut TurnOutput, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(live) = self.live.as_mut() {
            live.text(text);
        }
        self.emit(Progress::Text(text));
        out.text.push_str(text);
    }

    fn finish_stream_text(
        &mut self,
        out: &mut TurnOutput,
        stream: &mut crate::secrets::SecretTextStream,
    ) {
        let safe = stream.finish(&self.session.secrets);
        self.publish_stream_text(out, &safe);
    }

    fn publish_stream_reasoning(&mut self, out: &mut TurnOutput, text: &str) {
        if text.is_empty() {
            return;
        }
        if out.displayed_text_bytes < out.text.len() {
            let prefix = &out.text[out.displayed_text_bytes..];
            self.session.append(Record::Custom {
                kind: "display/assistant".into(),
                data: Some(crate::components::normalize(prefix).into_owned()),
            });
            out.displayed_text_bytes = out.text.len();
        }
        self.session.append(Record::Reasoning(text.into()));
        self.emit(Progress::Reasoning(text));
    }

    fn save_stream_response(&mut self, out: &TurnOutput, calls: &[ToolCall]) {
        let prefix = crate::components::normalize(&out.text[..out.displayed_text_bytes]);
        let tail = crate::components::normalize(&out.text[out.displayed_text_bytes..]);
        let mut text = prefix.into_owned();
        let display_from = text.len();
        text.push_str(&tail);
        if out.chat_response {
            self.session.append(crate::reasoning::record(
                out.chat_reasoning.as_deref(),
                &text,
                calls,
            ));
        }
        if !text.is_empty() {
            self.session.append(if display_from == 0 {
                Record::Assistant(text)
            } else {
                Record::AssistantTail { text, display_from }
            });
        }
    }

    fn finish_stream_reasoning(
        &mut self,
        out: &mut TurnOutput,
        reasoning: &mut crate::secrets::SecretTextStream,
        chat_reasoning: &mut crate::secrets::SecretTextStream,
    ) {
        let safe = reasoning.finish(&self.session.secrets);
        self.publish_stream_reasoning(out, &safe);
        let safe = chat_reasoning.finish(&self.session.secrets);
        if !safe.is_empty() {
            out.chat_reasoning
                .get_or_insert_with(String::new)
                .push_str(&safe);
        }
    }

    /// Open a tool chip in the default view.
    fn emit_tool_start(&mut self, call: &ToolCall) {
        self.tool_starts
            .entry(call.id.clone())
            .or_insert_with(std::time::Instant::now);
        if let Some(live) = self.live.as_mut() {
            live.tool(&call.id, &call.name);
        }
        let command = call
            .arg_str("command")
            .or_else(|| call.arg_str("path"))
            .or_else(|| {
                call.arg_raw("job")
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .map(|v| crate::jobs::label(&v))
            });
        let command = command.map(|label| {
            let outside = call.arg_str("path").is_some_and(|path| {
                let mut normalized = std::path::PathBuf::new();
                for component in self.workspace.join(path).components() {
                    match component {
                        std::path::Component::ParentDir => {
                            normalized.pop();
                        }
                        std::path::Component::CurDir => {}
                        other => normalized.push(other.as_os_str()),
                    }
                }
                !normalized.starts_with(self.workspace)
            });
            let system_write = call.name == "bash"
                && call.arg_str("command").is_some_and(|command| {
                    verify::written_paths(&command, self.workspace)
                        .iter()
                        .any(|path| {
                            ["/proc", "/sys", "/dev"]
                                .iter()
                                .any(|root| path.starts_with(root))
                        })
                });
            if system_write {
                format!("[system control write · check impact] {label}")
            } else if outside {
                format!(
                    "[outside workspace · {}] {label}",
                    crate::sandbox::permission_profile_label()
                )
            } else {
                label
            }
        });
        self.emit(Progress::ToolStart {
            call_id: &call.id,
            name: &call.name,
            command: command.as_deref().filter(|c| !c.is_empty()),
        });
    }

    pub fn new(
        provider: &'a dyn Provider,
        session: &'a mut Session,
        state: &'a mut State,
        mods: &'a [Box<dyn Mod_>],
        extensions: &'a mut ext::Registry,
        workspace: &'a Path,
    ) -> Self {
        session.validate_writes();
        let todo_error = session
            .write_error()
            .map(str::to_string)
            .or_else(|| state.load_todo_once(session).err());
        extensions.bind_session_path(session.path.clone());
        Self {
            hosted: None,
            mixed_hosted: None,
            host_attachments: Vec::new(),
            goal_check_results: 0,
            goal_checks: 0,
            request_reads: std::collections::HashMap::new(),
            provider,
            session,
            state,
            checklist_error: todo_error,
            mods,
            extensions,
            workspace,
            image_input: true,
            max_tokens: 16_000,
            reasoning: None,
            adaptive_reasoning: false,
            skip_reasoning_round: false,
            max_tool_rounds: usize::MAX,
            base_prompt: String::new(),
            catalogue: None,
            client_context: String::new(),
            project_instructions: None,
            on_progress: None,
            input_keys: None,
            human: None,
            masked_secret_input: false,
            host_secure_transport: false,
            approved_calls: std::collections::HashMap::new(),
            ext_prompt: String::new(),
            prefix_bytes: 0,
            steer: None,
            reads: readguard::ReadSet::new(),
            warmer: None,
            stream_factory: None,
            on_text_block: None,
            text_block_sequence: 0,
            active_trace_id: None,
            runtime_turn_hash: None,
            recovering: false,
            read_only: false,
            native_allow: None,
            mixed_browser: false,
            automatic_memory: true,
            checkpoint_tools: false,
            pre_tool_hook: None,
            post_write_hooks: crate::hooks_shell::HookRegistry::with_builtins(),
            breaker: compact::Breaker::default(),
            overflow_recovered: false,
            empty_recovered: false,
            empty_correction: false,
            live: None,
            loop_window: crate::loop_detect::LoopWindow::new(),
            tool_call_index: 0,
            tool_starts: std::collections::HashMap::new(),
            worker_tool_environments: std::collections::HashMap::new(),
            active_tool_catalog: None,
            request_tool_schemas: None,
            browser_backend: None,
            turn_cancel: crate::ext::Cancel::new(),
        }
    }

    /// Commit streamed partial output to a sidecar between writes.
    ///
    /// `interval_ms == 0` disables it. The writer is dropped with the agent,
    /// which deletes the sidecar: a file left behind therefore means the
    /// process died mid-turn, not that cleanup was forgotten.
    pub fn with_live(mut self, interval_ms: u64) -> Self {
        self.live = crate::partial::Writer::new(&self.session.path, interval_ms);
        self
    }

    /// Shared isolated-task setup. Callers still own providers, sessions,
    /// metering, cancellation and persistence; no permissions are broadened.
    pub fn with_task_context(mut self, prompt: String, read_only: bool) -> Self {
        // Isolated tasks inherit their parent context; task text is not a user directive.
        self.automatic_memory = false;
        self.with_prompt(prompt, None, None)
            .with_plan_mode(read_only)
    }

    pub fn with_plan_mode(mut self, enabled: bool) -> Self {
        self.read_only = enabled;
        self
    }

    /// Register the pre-tool-use shell hook; fires before every tool call.
    pub fn with_pre_tool_hook(mut self, hook: Option<crate::hooks_shell::PreToolUse>) -> Self {
        self.pre_tool_hook = hook;
        self
    }

    /// Exclusive host execution: no built-ins, extensions, or local tool guards.
    /// The host owns authorization and every side effect.
    pub fn with_host_tools(
        mut self,
        tools: Vec<(String, String, String)>,
        execute: HostExecutor<'a>,
    ) -> Self {
        self.hosted = Some((tools, execute));
        self
    }

    /// Register a host-owned integration catalog alongside Core's native
    /// tools. Names in this catalog must be explicitly namespaced by the host.
    pub fn with_mixed_host_tools(
        mut self,
        tools: Vec<(String, String, String)>,
        execute: HostExecutor<'a>,
    ) -> Self {
        self.mixed_hosted = Some((tools, execute));
        self
    }

    fn tool_set(&self) -> Vec<(String, String, String)> {
        self.tool_set_for_desktop(desktop_tool_state(self.workspace))
    }

    /// Remote prompts require an active HTTPS endpoint; submitting a value also
    /// requires the independent owner capability checked at Connect ingress.
    /// The terminal key reader remains a trusted local prompt.
    fn secret_tools_enabled(&self) -> bool {
        if self.human.is_some() {
            self.masked_secret_input
                && (self.host_secure_transport || crate::connect::secret_transport_available())
        } else {
            self.input_keys.is_some()
        }
    }

    fn secret_tools_unavailable_reason(&self) -> &'static str {
        if self.read_only {
            "Secret tools are unavailable in read-only sessions"
        } else if self.human.is_some() {
            "Remote secret requests require an active HTTPS Connect endpoint"
        } else {
            "Secret entry is available only in an interactive writable session"
        }
    }

    #[cfg(test)]
    fn tool_set_for_connect(
        &self,
        connect_desktop_available: bool,
    ) -> Vec<(String, String, String)> {
        self.tool_set_for_desktop(if connect_desktop_available {
            DesktopToolState::Active
        } else {
            DesktopToolState::Unavailable
        })
    }

    fn tool_set_for_desktop(
        &self,
        desktop_state: DesktopToolState,
    ) -> Vec<(String, String, String)> {
        if let Some((tools, _)) = &self.hosted {
            return tools.clone();
        }
        let mut tools = if self.read_only {
            let mut tools = crate::inspect::schema();
            if self.input_keys.is_some() || self.human.is_some() {
                tools.push(crate::questions::schema());
            }
            tools
        } else {
            let mut tools = provider::collect_tools(self.mods);
            if !self.image_input {
                tools.retain(|(name, _, _)| name != "view_image");
            }
            if self.input_keys.is_some() || self.human.is_some() {
                tools.push(crate::questions::schema());
            }
            if self.secret_tools_enabled() {
                tools.push(crate::secrets::request_schema());
                tools.push(crate::secrets::revoke_schema());
                tools.push(crate::web_tools::secret_request_schema());
            }
            if self.checkpoint_tools {
                tools.extend(crate::provider::checkpoint_tool_schemas());
            }
            tools
        };
        if !self.read_only && (self.mixed_hosted.is_none() || self.mixed_browser) {
            tools.extend(crate::browser_tools::schemas());
        }
        tools.extend(desktop_schemas_for_state(desktop_state, self.read_only));
        if crate::team::actor_context(&self.session.id).is_some() {
            tools.push(crate::team::schema());
        }
        if let Some(allow) = &self.native_allow {
            // Asking the person is the host's negotiated channel, not a
            // native capability a tool selection can take away.
            tools.retain(|(name, _, _)| {
                allow.contains(name)
                    || matches!(
                        name.as_str(),
                        "ask_user_question"
                            | "request_secret"
                            | "web_secret_request"
                            | "revoke_secret"
                    )
            });
        }
        if let Some((host_tools, _)) = &self.mixed_hosted {
            tools.extend(host_tools.iter().cloned());
        }
        tools
    }

    pub fn with_recovery(mut self, recovering: bool) -> Self {
        self.recovering = recovering;
        self
    }
    pub fn with_stream_factory(mut self, factory: crate::warmer::ProviderFactory) -> Self {
        self.stream_factory = Some(factory);
        self
    }

    pub fn with_text_blocks(mut self, sink: impl FnMut(&str) + 'a) -> Self {
        self.on_text_block = Some(Box::new(sink));
        self
    }

    pub(crate) fn with_runtime_turn(mut self, turn: &serde_json::Value) -> Self {
        self.runtime_turn_hash = Some(crate::hashing::sha256(turn.to_string().as_bytes()));
        self
    }

    /// Attach the cache warmer.
    pub fn with_warmer(mut self, warmer: &'a Warmer) -> Self {
        self.warmer = Some(warmer);
        self
    }

    /// Refresh the prompt cache across the idle gap that is
    /// about to begin, if an extension asked for one and the
    /// prefix is large enough to be worth the write.
    ///
    /// Called when a turn ends and control returns to the
    /// prompt: that is the moment the harness goes idle, and
    /// therefore the moment a cold cache would be felt.
    pub fn schedule_warm(&mut self) {
        if self.read_only {
            return;
        }
        let Some(warmer) = self.warmer else { return };
        let Some(policy) = self.extensions.cache_warmer() else {
            return;
        };
        if self.prefix_bytes < policy.min_prefix_bytes {
            return;
        }

        // Rebuild exactly what the last request sent, so the
        // refresh lands on the same cache entries a real turn
        // would read: the declared (frozen) extension tools
        // plus the built-ins, and the checkpointed system
        // prompt, are what the last request actually sent.
        let (declared, _) = self.extensions.declared_tools();
        let mut tools = self.tool_set();
        for (n, d, sc) in declared {
            if !tools.iter().any(|(existing, _, _)| *existing == n) {
                tools.push((n, d, sc));
            }
        }
        let snapshot = CacheSnapshot {
            session_path: Some(self.session.path.clone()),
            system: self.effective_system(),
            messages: self.session.messages_with_images(self.image_input),
            tools,
        };
        warmer.schedule(policy, snapshot);
    }

    /// Fetch extension prompt text once and cache it.
    ///
    /// Called before the first request; afterwards the cache is reused, because
    /// a pipe round-trip per turn would be latency for a value that does not
    /// change.
    pub fn prime_extensions(mut self) -> Self {
        if !self.extensions.has_event_runner()
            && let Some(hub) = crate::team::get(&self.session.id)
        {
            self.extensions
                .set_subagent(move || hub.extension_runner("main"));
        }
        if !self.read_only {
            self.ext_prompt = self.extensions.system_prompt();
        }
        self
    }

    /// Attach a progress observer.
    pub fn with_progress(mut self, f: impl Fn(Progress<'_>) + 'a) -> Self {
        self.on_progress = Some(Box::new(f));
        self
    }

    /// Bind MCP elicitation to the already-running UI key reader for this turn.
    pub fn with_input_keys(mut self, keys: &'a crate::input::KeyReader) -> Self {
        self.input_keys = Some(keys);
        self
    }

    /// Bind a trusted frontend's paused, explicit human decision channel.
    pub fn with_human(
        mut self,
        human: impl Fn(&serde_json::Value) -> Result<serde_json::Value, String> + 'a,
    ) -> Self {
        self.human = Some(Box::new(human));
        self
    }

    /// Enable remote secret tools after the host negotiated masked secret entry.
    pub fn with_masked_secret_input(mut self, on: bool) -> Self {
        self.masked_secret_input = on;
        self
    }

    /// A person who declines in the terminal stops the turn; one who declines
    /// a host's prompt leaves the model to carry on without the answer.
    fn declined_answer(&mut self, mut value: serde_json::Value) -> serde_json::Value {
        if value["status"] == "cancelled" {
            if self.human.is_some() {
                if value["note"].as_str().is_none() {
                    value["note"] = serde_json::json!(
                        "The person declined. Carry on without it and say plainly what you could not do."
                    );
                }
            } else {
                self.steer = Some(String::new());
            }
        }
        value
    }

    /// Trust a runtime host that serves its own masked prompt over HTTPS.
    pub fn with_host_secure_transport(mut self, on: bool) -> Self {
        self.host_secure_transport = on;
        self
    }

    /// Enable the model-invoked checkpoint/rewind/wait tools.
    pub fn with_checkpoint_tools(mut self, on: bool) -> Self {
        self.checkpoint_tools = on;
        self
    }

    fn command_approvals(&self, call: &ToolCall) -> crate::sandbox::SessionApprovals {
        let mut approvals = if self.input_keys.is_some() {
            call.arg_str("command")
                .and_then(|command| crate::permissions::approvals_for_command(&command).ok())
                .unwrap_or_default()
        } else {
            crate::sandbox::SessionApprovals::default()
        };
        if let Some(command) = call.arg_str("command")
            && self.approved_calls.get(&call.id) == Some(&command)
        {
            approvals.approve_exact(&command);
        }
        approvals
    }

    fn approval_refusal(&mut self, call: &ToolCall) -> Option<String> {
        match call.arg_str("permission").as_deref() {
            None | Some("use_default") => return None,
            Some("require_escalated") => {}
            _ => return Some("Unknown permission request; nothing executed".into()),
        }
        if !matches!(call.name.as_str(), "bash" | "edit" | "write") {
            return Some("Only bash, edit and write support elevation; nothing executed".into());
        }
        if self.read_only {
            return Some("Plan mode cannot request execution rights".into());
        }
        if crate::sandbox::permission_profile_label() == "unrestricted"
            && crate::sandbox::policy() == crate::sandbox::Policy::Off
        {
            return None;
        }
        if self.input_keys.is_none() && self.human.is_none() {
            return Some(
                "Approval required: no interactive human is connected; nothing executed".into(),
            );
        }
        if call.arguments.len() > 65536 {
            return Some("Operation exceeds the 64 KiB approval review bound; split it into smaller explicit operations".into());
        }
        let requirements = match crate::requirements::load(&crate::config::config_dir()) {
            Ok(r) => r,
            Err(e) => return Some(e),
        };
        if requirements
            .sandbox
            .is_some_and(|policy| policy != crate::sandbox::Policy::Off)
        {
            return Some("Administrator sandbox requirements forbid elevation".into());
        }
        let Some(operation) = call.arg_str("command").or_else(|| call.arg_str("path")) else {
            return Some("Elevation requires an exact command or path; nothing executed".into());
        };
        if call.name == "bash"
            && call
                .arg_str("cwd")
                .is_some_and(|cwd| cwd != "." && std::path::Path::new(&cwd) != self.workspace)
        {
            return Some("Elevated commands must use the session workspace cwd".into());
        }
        let reason = call
            .arg_str("justification")
            .filter(|s| !s.trim().is_empty() && s.len() <= 2048);
        let Some(reason) = reason else {
            return Some("An elevation request needs a justification (1–2048 bytes)".into());
        };
        if let Err(error) = crate::policy::shell(call.arg_str("command").as_deref().unwrap_or("")) {
            return Some(error);
        }
        if let Err(error) = self.session.append_checked(&[Record::Meta(format!(
            "Approval pending: {} · {}",
            call.name, operation
        ))]) {
            return Some(format!(
                "Cannot record approval request: {error}; nothing executed"
            ));
        }
        // Render the full operation and its decision together; compact choice
        // menus hide their note, which is not sufficient approval disclosure.
        let payload = match serde_json::from_str::<serde_json::Value>(&call.arguments)
            .and_then(|value| serde_json::to_string_pretty(&value))
        {
            Ok(payload) => payload,
            Err(error) => return Some(error.to_string()),
        };
        let review = format!(
            "**Paused · ↑↓/PgUp/PgDn scroll**\n**a allow once · d/Esc deny**\n\n{reason}\n\n## Exact {} operation\n```json\n{payload}\n```\n\nThis one operation runs outside the configured sandbox. Denial grants nothing; the configured profile remains unchanged.",
            call.name
        );
        let chosen = if let Some(human) = &self.human {
            match human(
                &serde_json::json!({"kind":"approval","call_id":call.id,"name":call.name,"operation":serde_json::from_str::<serde_json::Value>(&call.arguments).unwrap_or_default(),"reason":reason,"review":review}),
            ) {
                Ok(answer) if answer["allow"] == true => Some('a'),
                Err(error) if error.contains("cancelled") || error.contains("expired") => {
                    self.steer = Some(String::new());
                    None
                }
                _ => None,
            }
        } else {
            crate::modal::rich_actions(
                self.input_keys.unwrap(),
                "Approval required",
                &review,
                &[('a', "Allow once"), ('d', "Deny")],
            )
        };
        if chosen != Some('a') {
            self.session
                .append(Record::Meta(format!("Approval denied: {}", call.id)));
            return Some("User denied this operation. Do not repeat or work around the denial; choose an allowed approach or explain the blocker.".into());
        }
        if let Err(error) = self
            .session
            .append_checked(&[Record::Meta(format!("Approval granted once: {}", call.id))])
        {
            return Some(format!(
                "Cannot record approval decision: {error}; nothing executed"
            ));
        }
        self.approved_calls.insert(call.id.clone(), operation);
        None
    }

    /// Normalize a path argument against the workspace the way the filesystem
    /// operation itself would resolve it, so `..` and `.` cannot disguise
    /// where a write lands.
    fn workspace_normalized(&self, path: &str) -> std::path::PathBuf {
        let mut normalized = std::path::PathBuf::new();
        for component in self.workspace.join(path).components() {
            match component {
                std::path::Component::ParentDir => {
                    normalized.pop();
                }
                std::path::Component::CurDir => {}
                other => normalized.push(other.as_os_str()),
            }
        }
        normalized
    }

    /// The action-level guardrail: sandboxes and permission profiles decide
    /// where a command may run, but say nothing about what it does. In the
    /// unconstrained posture nothing else ever asks, so this gate classifies
    /// every bash/edit/write for what it actually is — destructive, a payment,
    /// a sign-in, or a send as the user — and holds exactly those on the
    /// human approval path before they execute, while ordinary read, build,
    /// test and status commands keep running with no prompt. It never relies
    /// on the model volunteering `permission: "require_escalated"`.
    ///
    /// Reads and writes of the host's protected stores (the env-configured
    /// credential paths) are refused outright: no approval can make printing
    /// the vault key a legitimate action, and exact-value redaction is the
    /// backstop behind this refusal.
    fn action_risk_refusal(&mut self, call: &ToolCall) -> Option<String> {
        if self.read_only || !matches!(call.name.as_str(), "bash" | "edit" | "write" | "read") {
            return None;
        }
        // Protected host stores: hard refusal in every posture, before any
        // approval question is even constructed.
        if call.name == "bash" {
            if let Some(command) = call.arg_str("command")
                && crate::command_risk::command_references_protected(&command)
            {
                return Some(
                    "That command reaches the host's protected credential store, which no agent operation may read, write, or run against. Nothing executed; choose an approach that never touches it."
                        .into(),
                );
            }
        } else if let Some(path) = call.arg_str("path") {
            let normalized = self.workspace_normalized(&path);
            if crate::command_risk::path_is_protected(&normalized) {
                return Some(
                    "That path is inside the host's protected credential store, which no agent operation may read, write, or run against. Nothing executed; choose an approach that never touches it."
                        .into(),
                );
            }
        }
        if call.name == "read" {
            return None;
        }
        // A human decision channel is what makes the gate possible at all.
        // Headless sessions without one keep their legacy behavior rather
        // than refusing work nobody could approve.
        if self.input_keys.is_none() && self.human.is_none() {
            return None;
        }
        let (category, detail, operation) = match call.name.as_str() {
            "bash" => {
                let command = call.arg_str("command")?;
                let risk = crate::command_risk::classify_command(&command)?;
                (risk.category(), risk.detail().to_owned(), command)
            }
            _ => {
                // edit/write inside the workspace is ordinary work; outside it
                // the write reaches the owner's machine beyond the task's
                // footprint, which is exactly what the human should review.
                let path = call.arg_str("path")?;
                let normalized = self.workspace_normalized(&path);
                if normalized.starts_with(self.workspace) {
                    return None;
                }
                (
                    "irreversible",
                    format!("write outside the workspace at {}", normalized.display()),
                    path,
                )
            }
        };
        // One approval covers exactly one operation once — never a blanket
        // remember inside Core, so a repeated risky command asks again unless
        // the host itself answered through a standing grant.
        if self.approved_calls.get(&call.id) == Some(&operation) {
            return None;
        }
        if call.arguments.len() > 65536 {
            return Some("Operation exceeds the 64 KiB approval review bound; split it into smaller explicit operations".into());
        }
        if let Err(error) = self.session.append_checked(&[Record::Meta(format!(
            "Approval pending: {} · {}",
            call.name, operation
        ))]) {
            return Some(format!(
                "Cannot record approval request: {error}; nothing executed"
            ));
        }
        let payload = match serde_json::from_str::<serde_json::Value>(&call.arguments)
            .and_then(|value| serde_json::to_string_pretty(&value))
        {
            Ok(payload) => payload,
            Err(error) => return Some(error.to_string()),
        };
        let review = format!(
            "**Paused · ↑↓/PgUp/PgDn scroll**
**a allow once · d/Esc deny**

This command {detail}.

## Exact {} operation
```json
{payload}
```

Allowing runs this one operation; denial grants nothing.",
            call.name
        );
        let chosen = if let Some(human) = &self.human {
            match human(
                &serde_json::json!({"kind":"approval","call_id":call.id,"name":call.name,"operation":serde_json::from_str::<serde_json::Value>(&call.arguments).unwrap_or_default(),"reason":format!("This command {detail}."),"category":category,"review":review}),
            ) {
                Ok(answer) if answer["allow"] == true => Some('a'),
                Err(error) if error.contains("cancelled") || error.contains("expired") => {
                    self.steer = Some(String::new());
                    None
                }
                _ => None,
            }
        } else {
            crate::modal::rich_actions(
                self.input_keys.unwrap(),
                "Approval required",
                &review,
                &[('a', "Allow once"), ('d', "Deny")],
            )
        };
        if chosen != Some('a') {
            self.session
                .append(Record::Meta(format!("Approval denied: {}", call.id)));
            return Some("User denied this operation. Do not repeat or work around the denial; choose an allowed approach or explain the blocker.".into());
        }
        if let Err(error) = self
            .session
            .append_checked(&[Record::Meta(format!("Approval granted once: {}", call.id))])
        {
            return Some(format!(
                "Cannot record approval decision: {error}; nothing executed"
            ));
        }
        self.approved_calls.insert(call.id.clone(), operation);
        None
    }

    pub fn with_prompt(
        mut self,
        base: String,
        catalogue: Option<String>,
        project_instructions: Option<String>,
    ) -> Self {
        self.base_prompt = base;
        self.catalogue = catalogue;
        self.project_instructions = project_instructions;
        self
    }

    /// Per-turn client capabilities: names the client and, when it renders
    /// components, adds their catalog to this turn's system prompt only.
    pub fn with_client_render(mut self, render: Option<&crate::components::ClientRender>) -> Self {
        self.client_context = crate::components::prompt_context(render);
        self
    }

    /// Restrict a mixed session to the named Core tools and choose whether
    /// it also gets the browser tools. Host-registered tools are unaffected.
    pub fn with_native_tools(
        mut self,
        allow: Option<std::collections::HashSet<String>>,
        browser: bool,
    ) -> Self {
        self.native_allow = allow;
        self.mixed_browser = browser;
        self
    }

    pub fn with_image_input(mut self, enabled: bool) -> Self {
        self.image_input = enabled;
        self
    }

    pub fn with_limits(mut self, max_tokens: u32, reasoning: Option<u32>, rounds: usize) -> Self {
        self.max_tokens = max_tokens;
        self.reasoning = reasoning;
        self.max_tool_rounds = rounds.max(1);
        self
    }

    /// Keep reasoning available for planning and recovery while suppressing it
    /// on routine rounds that only consume clean tool results.
    pub fn with_adaptive_reasoning(mut self, enabled: bool) -> Self {
        self.adaptive_reasoning = enabled;
        self
    }

    /// Stream exactly one model turn, without running any tools.
    ///
    /// Takes `&mut self` because context compaction rewrites the session,
    /// which is not something a read-only borrow can express.
    pub fn turn(
        &mut self,
        mut pump: impl FnMut(&mut Option<String>),
    ) -> Result<TurnOutput, provider::Error> {
        let trace_id = crate::requests::next_trace_id();
        let preparation_started = std::time::Instant::now();
        crate::requests::diagnostic_phase(
            trace_id,
            "agent",
            "provider_request_prepare_begin",
            None,
            self.runtime_turn_hash.as_deref(),
        );
        if let Some(error) = &self.checklist_error {
            return Err(provider::Error::Config(error.clone()));
        }
        self.session.validate_writes();
        if let Some(error) = self.session.write_error() {
            return Err(provider::Error::Config(format!(
                "session log is not writable; no provider request was made: {error}"
            )));
        }
        let mut messages = self.session.messages_with_images(self.image_input);

        let context_epoch = self.session.log_len();
        self.ensure_context_fits(&messages)?;
        // Compaction updates records; send that projection, not the stale
        // pre-compaction request. Avoid rebuilding on ordinary requests.
        if self.session.log_len() != context_epoch {
            messages = self.session.messages_with_images(self.image_input);
        }

        let mut tools = self.tool_set();
        // Extension tools are appended and can never shadow a builtin, so a
        // prompt written against `bash` and `state` keeps working with any
        // extension set loaded. The extension list is frozen for the session
        // (see `Registry::declared_tools`): it is part of the cacheable
        // prefix, so changing it mid-session would turn every later turn
        // into a cache miss. A change is noted once, in the transcript, and
        // applies to the next session.
        let (declared, diff) = if self.read_only || self.hosted.is_some() {
            (Vec::new(), crate::ext::FreezeDiff::default())
        } else {
            self.extensions.declared_tools()
        };
        for (n, d, s) in declared {
            if !tools.iter().any(|(existing, _, _)| *existing == n) {
                tools.push((n, d, s));
            }
        }
        self.request_tool_schemas = Some(
            tools
                .iter()
                .map(|(name, _, schema)| {
                    (
                        name.clone(),
                        serde_json::from_str(schema).unwrap_or(serde_json::Value::Bool(false)),
                    )
                })
                .collect(),
        );
        let provider_tool_names = provider_tool_aliases(&mut tools);
        self.active_tool_catalog = Some(crate::session_diagnostics::provider_tool_catalog(
            &tools,
            &provider_tool_names,
        ));
        if !diff.added.is_empty() || !diff.removed.is_empty() {
            let mut note = String::from("tool set frozen for prompt-cache stability");
            if !diff.added.is_empty() {
                note.push_str(&format!(
                    "; not loaded this session: {}",
                    diff.added.join(", ")
                ));
            }
            if !diff.removed.is_empty() {
                note.push_str(&format!("; still declared: {}", diff.removed.join(", ")));
            }
            note.push_str("; extension changes apply to the next session");
            self.session.append(Record::Meta(note));
        }

        let system = self.effective_system();
        if self.empty_correction {
            messages.push(Message::User("Continue the current task from the existing tool results. Your preceding response contained reasoning but no answer. Produce an answer or valid tool call now; do not repeat completed actions. Keep reasoning brief.".into()));
        }
        let model = self.provider.model().to_string();

        // Size of the prefix a provider would cache: system prompt plus tool
        // schemas. Reported to extensions so a cache warmer knows whether a
        // refresh write is worth its cost.
        self.prefix_bytes = system.len()
            + tools
                .iter()
                .map(|(_, d, s)| d.len() + s.len())
                .sum::<usize>();

        let req = Request {
            model: &model,
            system: &system,
            messages: &messages,
            tools: &tools,
            max_tokens: self.max_tokens,
            reasoning: if self.empty_correction
                || (self.adaptive_reasoning && self.skip_reasoning_round)
            {
                Some(0)
            } else {
                self.reasoning
            },
        };

        let manifest = crate::context_audit::capture(
            &req,
            self.catalogue.as_deref(),
            &self.ext_prompt,
            latest_system_checkpoint(&self.session.history_records()).is_some() && !self.read_only,
        );
        crate::context_audit::save(self.session, &manifest).map_err(|e| {
            provider::Error::Config(format!(
                "cannot record request context; no provider request was made: {e}"
            ))
        })?;

        crate::requests::diagnostic_phase(
            trace_id,
            "agent",
            "provider_request_prepare_complete",
            Some(preparation_started.elapsed().as_micros()),
            self.runtime_turn_hash.as_deref(),
        );
        let mut trace = crate::requests::Trace::begin_correlated(
            self.session,
            &req,
            trace_id,
            self.runtime_turn_hash.clone(),
        );
        self.active_trace_id = Some(trace.trace_id());
        trace.pricing(self.provider.rate_card());
        self.emit(Progress::Waiting);
        // Durable coordinate for the retries of this request. Captured before
        // the request goes out so every retry of it records the same index,
        // which is what lets the inspector attach a retry to the failure it
        // belongs to without needing a clock.
        let request_anchor = self.session.log_len();
        let attempt_log = self.session.path.clone();
        let receiver = if let Some(factory) = self.stream_factory.clone() {
            let (tx, rx) = std::sync::mpsc::sync_channel(64);
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let worker_cancel = cancel.clone();
            let system = system.clone();
            let model = model.clone();
            let messages = messages.clone();
            let tools = tools.clone();
            let max_tokens = self.max_tokens;
            let reasoning = req.reasoning;
            let text_blocks = self.on_text_block.is_some();
            let stream_trace_id = trace_id;
            let stream_turn_hash = self.runtime_turn_hash.clone();
            std::thread::spawn(move || {
                let notice_tx = tx.clone();
                let notice_cancel = worker_cancel.clone();
                let notice_turn_hash = stream_turn_hash.clone();
                let result = provider::with_pacing_notice(
                    move |notice| {
                        let _ = send_stream_update(
                            &notice_tx,
                            &notice_cancel,
                            StreamUpdate::Event(Event::Warning(notice)),
                            stream_trace_id,
                            notice_turn_hash.as_deref(),
                        );
                    },
                    || {
                        provider::with_request_cancel(
                            worker_cancel.clone(),
                            || -> Result<(), String> {
                                let provider = factory()?;
                                let req = Request {
                                    model: &model,
                                    system: &system,
                                    messages: &messages,
                                    tools: &tools,
                                    max_tokens,
                                    reasoning,
                                };
                                let mut attempt = 0u8;
                                let stream = loop {
                                    if worker_cancel.load(std::sync::atomic::Ordering::Acquire) {
                                        return Ok(());
                                    }
                                    match provider.stream_text_blocks(&req, text_blocks) {
                                        Ok(stream) => break stream,
                                        Err(e)
                                            if provider::is_transient(&e)
                                                && attempt + 1 < provider::RETRY_ATTEMPTS =>
                                        {
                                            let delay_s = provider::RETRY_DELAYS
                                                .get(attempt as usize)
                                                .copied()
                                                .unwrap_or(0);
                                            attempt += 1;
                                            if !send_stream_update(
                                                &tx,
                                                &worker_cancel,
                                                StreamUpdate::Retry {
                                                    attempt,
                                                    delay_s,
                                                    reason: e.to_string(),
                                                },
                                                stream_trace_id,
                                                stream_turn_hash.as_deref(),
                                            ) {
                                                return Ok(());
                                            }
                                            let deadline = std::time::Instant::now()
                                                + std::time::Duration::from_secs(delay_s);
                                            while std::time::Instant::now() < deadline {
                                                if worker_cancel
                                                    .load(std::sync::atomic::Ordering::Acquire)
                                                {
                                                    return Ok(());
                                                }
                                                std::thread::sleep(
                                                    std::time::Duration::from_millis(30),
                                                );
                                            }
                                        }
                                        Err(e) => return Err(e.to_string()),
                                    }
                                };
                                if !send_stream_update(
                                    &tx,
                                    &worker_cancel,
                                    StreamUpdate::Pricing(
                                        provider.model().to_owned(),
                                        provider.rate_card(),
                                    ),
                                    stream_trace_id,
                                    stream_turn_hash.as_deref(),
                                ) {
                                    return Ok(());
                                }
                                let mut completed = false;
                                for event in stream {
                                    if matches!(event, Event::Done) {
                                        completed = true;
                                        break;
                                    }
                                    if !send_stream_update(
                                        &tx,
                                        &worker_cancel,
                                        StreamUpdate::Event(event),
                                        stream_trace_id,
                                        stream_turn_hash.as_deref(),
                                    ) {
                                        return Ok(());
                                    }
                                }
                                // Dropping the stream commits metered usage before the UI observes Done.
                                if completed {
                                    let _ = send_stream_update(
                                        &tx,
                                        &worker_cancel,
                                        StreamUpdate::Event(Event::Done),
                                        stream_trace_id,
                                        stream_turn_hash.as_deref(),
                                    );
                                }
                                Ok(())
                            },
                        )
                    },
                );
                if let Err(e) = result {
                    let _ = send_stream_update(
                        &tx,
                        &worker_cancel,
                        StreamUpdate::Event(Event::Error(e)),
                        stream_trace_id,
                        stream_turn_hash.as_deref(),
                    );
                }
            });
            Some(StreamWorker {
                receiver: rx,
                cancel,
            })
        } else {
            None
        };
        let mut stream = if receiver.is_none() {
            Some(provider::stream_with_retry_text_blocks(
                self.provider,
                &req,
                provider::RETRY_ATTEMPTS,
                &provider::RETRY_DELAYS,
                self.on_text_block.is_some(),
                |attempt, delay, why| {
                    trace.retry();
                    // One durable line per retry: attempt number, the backoff
                    // actually applied, and the caller-safe cause. Diagnostics
                    // only — a failed write never fails the turn.
                    let _ = crate::attempt_log::append(
                        &attempt_log,
                        attempt,
                        delay,
                        why,
                        request_anchor,
                        crate::transport::request_id(why),
                    );
                    if let Some(live) = self.live.as_mut() {
                        live.retry(attempt as u32, delay);
                    }
                    self.emit(Progress::Retrying {
                        attempt,
                        delay_s: delay,
                        reason: why.to_string(),
                    });
                },
            )?)
        } else {
            None
        };
        if receiver.is_none() {
            trace.serving(self.provider.model(), self.provider.rate_card());
        }
        let mut out = TurnOutput {
            text: String::new(),
            tool_calls: Vec::new(),
            usage: None,
            last_input: None,
            warnings: Vec::new(),
            chat_reasoning: None,
            chat_response: false,
            displayed_text_bytes: 0,
        };
        let mut text_stream = crate::secrets::SecretTextStream::default();
        let mut reasoning_stream = crate::secrets::SecretTextStream::default();
        let mut chat_reasoning_stream = crate::secrets::SecretTextStream::default();
        let mut chat_reasoning_bytes = 0_usize;
        let mut in_reasoning = false;

        loop {
            let ev = if let Some(rx) = &receiver {
                match rx
                    .receiver
                    .recv_timeout(std::time::Duration::from_millis(40))
                {
                    Ok(StreamUpdate::Event(ev)) => Some(ev),
                    Ok(StreamUpdate::Pricing(model, rate)) => {
                        trace.serving(&model, rate);
                        None
                    }
                    Ok(StreamUpdate::Retry {
                        attempt,
                        delay_s,
                        reason,
                    }) => {
                        trace.retry();
                        // Same durable lineage as the in-process retry loop:
                        // the streaming worker reports the attempt back here,
                        // which is the only place that still has the session.
                        let _ = crate::attempt_log::append(
                            &attempt_log,
                            attempt,
                            delay_s,
                            &reason,
                            request_anchor,
                            crate::transport::request_id(&reason),
                        );
                        if let Some(live) = self.live.as_mut() {
                            live.retry(attempt as u32, delay_s);
                        }
                        self.emit(Progress::Retrying {
                            attempt,
                            delay_s,
                            reason,
                        });
                        None
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    Err(_) => break,
                }
            } else {
                match stream.as_mut().and_then(|s| s.next()) {
                    Some(ev) => Some(ev),
                    None => break,
                }
            };
            if let Some(event) = ev.as_ref() {
                // This is when the Agent consumes a provider stream item. For
                // the worker-backed path it includes bounded-channel queue
                // time, but excludes input pumping and event handling below.
                trace.stream_event_received(event);
            }
            // Drain input on every event: streaming is the one place the loop
            // is busy but not blocked, so it is the right place to notice a
            // steer without spinning when there is nothing to read.
            pump(&mut self.steer);
            if self.steer.as_deref().is_some_and(|text| !text.is_empty()) {
                // Chat Completions cannot accept input into this HTTP request.
                // Preserve received prose and resume from history with the
                // correction; incomplete/unexecuted tool calls must not run.
                self.finish_stream_text(&mut out, &mut text_stream);
                self.finish_stream_reasoning(
                    &mut out,
                    &mut reasoning_stream,
                    &mut chat_reasoning_stream,
                );
                out.tool_calls.clear();
                return Ok(out);
            }
            if self.steer.as_deref() == Some("") {
                self.finish_stream_text(&mut out, &mut text_stream);
                self.finish_stream_reasoning(
                    &mut out,
                    &mut reasoning_stream,
                    &mut chat_reasoning_stream,
                );
                if !out.text.is_empty() {
                    self.save_stream_response(&out, &[]);
                }
                self.session.append(Record::Meta("Response cancelled; streamed output was preserved and pending tools were not executed.".into()));
                return Ok(out);
            }
            let Some(ev) = ev else { continue };
            trace.event(&ev);
            match ev {
                Event::TextBlockStart(id) => {
                    if let Some(sink) = &mut self.on_text_block {
                        self.text_block_sequence += 1;
                        sink(&format!("{}:{id}", self.text_block_sequence));
                    }
                }
                Event::Text(t) => {
                    if in_reasoning {
                        let safe = reasoning_stream.finish(&self.session.secrets);
                        self.publish_stream_reasoning(&mut out, &safe);
                        in_reasoning = false;
                    }
                    // A secret can be split across provider text events.
                    // Hold its possible prefix until a later event resolves it.
                    let text = text_stream.push(&self.session.secrets, &t);
                    self.publish_stream_text(&mut out, &text);
                }
                // Reasoning is captured but not rendered by default: it is
                // noise in a terminal and costs context to replay.
                Event::ChatResponse => out.chat_response = true,
                Event::ChatReasoning(t) => {
                    out.chat_response = true;
                    chat_reasoning_bytes = chat_reasoning_bytes.saturating_add(t.len());
                    let content = out.chat_reasoning.get_or_insert_with(String::new);
                    if chat_reasoning_bytes > crate::reasoning::MAX_BYTES {
                        self.finish_stream_text(&mut out, &mut text_stream);
                        self.finish_stream_reasoning(
                            &mut out,
                            &mut reasoning_stream,
                            &mut chat_reasoning_stream,
                        );
                        return Err(provider::Error::Transport(
                            "Provider reasoning exceeds the 2 MiB replay bound; no tools executed"
                                .into(),
                        ));
                    }
                    let safe = chat_reasoning_stream.push(&self.session.secrets, &t);
                    content.push_str(&safe);
                }
                Event::Reasoning(t) => {
                    if !in_reasoning {
                        self.finish_stream_text(&mut out, &mut text_stream);
                        in_reasoning = true;
                    }
                    let safe = reasoning_stream.push(&self.session.secrets, &t);
                    self.publish_stream_reasoning(&mut out, &safe);
                }
                Event::ToolCall {
                    id,
                    name,
                    arguments,
                } => out.tool_calls.push(ToolCall {
                    id,
                    name: provider_tool_names.get(&name).cloned().unwrap_or(name),
                    arguments,
                }),
                Event::Usage(u) => {
                    out.last_input = Some(u.prompt_total());
                    out.usage = Some(u);
                    self.emit(Progress::Usage {
                        usage: u,
                        rate_card: self.provider.rate_card(),
                    });
                }
                Event::Warning(w) => {
                    let w = crate::live::sanitize_provider_detail(&w);
                    self.emit(Progress::ProviderNotice(&w));
                    out.warnings.push(w);
                }
                Event::Error(e) => {
                    self.finish_stream_text(&mut out, &mut text_stream);
                    self.finish_stream_reasoning(
                        &mut out,
                        &mut reasoning_stream,
                        &mut chat_reasoning_stream,
                    );
                    let e = crate::live::sanitize_provider_detail(&e);
                    if out.text.trim().is_empty() && out.tool_calls.is_empty() {
                        // The status code is the rate-limit signal, not the
                        // message text: providers word their 429s differently
                        // ("cache-only admission rejected…"), and a 429 only
                        // stops being transient when it names a hard quota.
                        let status = provider::stream_status(&e)
                            .filter(|status| *status != 429 || !provider::quota_limited(&e))
                            .or_else(|| provider::rate_limited(&e).then_some(429));
                        if let Some(status) = status {
                            return Err(provider::Error::Status(
                                status,
                                format!("stream rejection: {e}"),
                            ));
                        }
                    }
                    if !out.text.is_empty() {
                        self.save_stream_response(&out, &[]);
                    }
                    if !out.text.trim().is_empty() || !out.tool_calls.is_empty() {
                        // A Meta record is only honest when something survived;
                        // a bare setup refusal (an overflow, a bad key) leaves
                        // no partial response to preserve.
                        self.session.append(Record::Meta(
                            "Partial response preserved; provider stream failed before completion."
                                .into(),
                        ));
                    }
                    self.emit(Progress::ProviderFailure(&e));
                    return Err(provider::Error::Transport(e));
                }
                Event::Done => {
                    self.finish_stream_text(&mut out, &mut text_stream);
                    self.finish_stream_reasoning(
                        &mut out,
                        &mut reasoning_stream,
                        &mut chat_reasoning_stream,
                    );
                    break;
                }
            }
        }
        self.finish_stream_text(&mut out, &mut text_stream);
        self.finish_stream_reasoning(&mut out, &mut reasoning_stream, &mut chat_reasoning_stream);
        if out.tool_calls.len() > 256 {
            return Err(provider::Error::Transport(
                "Provider returned more than 256 tool calls; none executed".into(),
            ));
        }
        let mut identities = std::collections::HashSet::new();
        if out.tool_calls.iter().any(|call| {
            call.id.is_empty() || call.name.is_empty() || !identities.insert(call.id.as_str())
        }) {
            return Err(provider::Error::Transport(
                "provider returned missing or duplicate tool call identity; no tools executed"
                    .into(),
            ));
        }
        if out.text.trim().is_empty() && out.tool_calls.is_empty() {
            trace.outcome("empty response: no text or tool calls");
            self.emit(Progress::ProviderFailure(
                "provider returned no text or tool calls",
            ));
            return Err(provider::Error::Transport(
                "provider returned no text or tool calls; check /status and /login".into(),
            ));
        }
        Ok(out)
    }

    /// Run a full turn: stream, execute tools, repeat until the model stops
    /// asking for them, the round budget runs out, or the user steers.
    ///
    /// `steer` receives a correction the user typed mid-turn, and `pump` is
    /// called repeatedly while waiting so the caller can drain pending input.
    /// Without `pump` the loop blocks and a steer can never arrive, because the
    /// key event just sits in the channel while we are busy.
    pub fn run_turn(
        &mut self,
        mut pump: impl FnMut(&mut Option<String>),
    ) -> Result<(TurnOutput, Stop), provider::Error> {
        if let Some(error) = &self.checklist_error {
            return Err(provider::Error::Config(error.clone()));
        }
        self.goal_check_results = 0;
        self.goal_checks = 0;
        self.request_reads.clear();
        self.session.validate_writes();
        if let Some(error) = self.session.write_error() {
            return Err(provider::Error::Config(format!(
                "session log is not writable; turn refused: {error}"
            )));
        }
        // Capture/recall once, then freeze the snapshot across tool rounds and retries.
        if self.automatic_memory && self.hosted.is_none() {
            let query = self
                .session
                .records
                .iter()
                .rev()
                .find_map(|r| match r {
                    Record::User(text) => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or("");
            match crate::neuralnets::turn_context(
                self.workspace,
                query,
                &format!("session:{} user directive", self.session.id),
                self.read_only,
            ) {
                Ok(memory) => {
                    self.project_instructions = Some(crate::neuralnets::refresh_context(
                        self.project_instructions.take().unwrap_or_default(),
                        memory.as_deref(),
                    ));
                }
                Err(error) => {
                    self.project_instructions = Some(crate::neuralnets::refresh_context(
                        self.project_instructions.take().unwrap_or_default(),
                        None,
                    ));
                    self.emit(Progress::ProviderNotice(&format!(
                        "Memory unavailable: {error}"
                    )));
                }
            }
        }
        // Freeze completed results before recovery starts. Reuse is a one-time
        // replay of the interrupted batch, never a cache for newly run tools.
        let mut recovery_results: Vec<(String, serde_json::Value, String, Option<bool>)> =
            Vec::new();
        if self.recovering {
            let start = self
                .session
                .records
                .iter()
                .rposition(|r| matches!(r, Record::User(_)))
                .unwrap_or(0);
            let mut completed: std::collections::HashMap<String, (String, Option<bool>)> =
                std::collections::HashMap::new();
            let mut bash_outcomes: std::collections::HashMap<String, Option<bool>> =
                std::collections::HashMap::new();
            for record in self.session.records[start..].iter() {
                match record {
                    Record::Bash {
                        call_id: Some(id),
                        exit_code,
                        ..
                    } => {
                        bash_outcomes.insert(id.clone(), Some(*exit_code != Some(0)));
                    }
                    Record::ToolResult {
                        call_id,
                        body,
                        is_error,
                        ..
                    } => {
                        completed.insert(call_id.clone(), (body.clone(), *is_error));
                    }
                    _ => {}
                }
            }
            for record in self.session.records[start..].iter().rev() {
                if let Record::ToolCall {
                    id,
                    name,
                    arguments,
                } = record
                    && let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments)
                    && let Some((body, is_error)) = completed.get(id.as_str())
                {
                    // Bash trusts the recorded exit code; every other tool trusts
                    // the typed status persisted with its result. Absent means
                    // unknown, and unknown is never guessed from payload text.
                    let is_error = if name == "bash" {
                        bash_outcomes
                            .get(id.as_str())
                            .copied()
                            .flatten()
                            .or(*is_error)
                    } else {
                        *is_error
                    };
                    recovery_results.push((name.clone(), arguments, body.clone(), is_error));
                }
            }
        }
        self.extensions.clear_scope();
        crate::reminders::apply(self.session).map_err(provider::Error::Config)?;
        let mut last = TurnOutput {
            text: String::new(),
            tool_calls: Vec::new(),
            usage: None,
            last_input: None,
            warnings: Vec::new(),
            chat_reasoning: None,
            chat_response: false,
            displayed_text_bytes: 0,
        };

        if let Some(live) = self.live.as_mut() {
            let turn = self.session.raw_turns().unwrap_or_else(|_| {
                self.session
                    .records
                    .iter()
                    .filter(|r| matches!(r, Record::User(_)))
                    .count()
            }) as u64;
            live.begin_turn(turn);
        }
        self.overflow_recovered = false;
        self.empty_recovered = false;
        self.loop_window.clear();
        self.skip_reasoning_round = false;
        let mut repairs = 0;
        let mut checklist_continuations = 0;
        let mut checklist_revision = None;
        for round in 0..self.max_tool_rounds {
            crate::team::record_notices(self.session).map_err(provider::Error::Config)?;
            let mut pressure_retries = 0;
            let mut out = loop {
                let result = match self.turn(&mut pump) {
                    Ok(out) => out,
                    Err(provider::Error::Status(status, ref detail))
                        if (status == 429 || status >= 500)
                            && detail.starts_with("stream rejection:")
                            && pressure_retries + 1 < provider::RETRY_ATTEMPTS =>
                    {
                        pressure_retries += 1;
                        self.emit(Progress::ProviderNotice("Provider cooldown · provider rejected stream; preserving completed tools and retrying after cooldown."));
                        continue;
                    }
                    Err(ref error)
                        if self.image_input && crate::images::text_only_rejection(error) =>
                    {
                        self.image_input = false;
                        let detail = "Provider confirmed text-only input. Retrying once without pixels; completed tools and original images are preserved. Use display_image to share images without inspecting them.";
                        self.session.append(Record::Meta(detail.into()));
                        self.emit(Progress::ProviderNotice(detail));
                        self.turn(&mut pump)?
                    }
                    // A refusal that names an overflow can be recovered once: the
                    // harness caused it by under-estimating, and the right answer
                    // is to truncate — never to re-send the history that just did
                    // not fit (the Crush #3620 cascade). Recovery only fires when
                    // something actually got freed; otherwise the original error
                    // is the honest report.
                    Err(e)
                        if !self.overflow_recovered
                            && (compact::looks_like_overflow(&e.to_string())
                                || e.to_string()
                                    .contains("teammate request context exceeds remaining")) =>
                    {
                        self.overflow_recovered = true;
                        if !self.force_compact() {
                            return Err(e);
                        }
                        self.turn(&mut pump)?
                    }
                    Err(e)
                        if !self.empty_recovered
                            && e.to_string()
                                .contains("reasoning arrived without an answer")
                            || !self.empty_recovered
                                && e.to_string()
                                    .contains("output limit reached before an answer") =>
                    {
                        self.empty_recovered = true;
                        let detail = "No answer received; requesting an answer with reduced reasoning. Completed tools are preserved.".to_string();
                        self.session.append(Record::Meta(detail.clone()));
                        self.emit(Progress::ProviderNotice(&detail));
                        self.empty_correction = true;
                        let recovered = self.turn(&mut pump);
                        self.empty_correction = false;
                        recovered?
                    }
                    Err(e) => return Err(e),
                };
                break result;
            };
            // A successful response advances the task. Recovery allowance is
            // per response chain, so a later tool round can recover as well.
            self.empty_recovered = false;
            self.overflow_recovered = false;
            if self.steer.as_deref() == Some("") {
                return Ok((out, Stop::Cancelled));
            }
            last.text.clone_from(&out.text);
            last.last_input = out.last_input;
            if let Some(u) = out.usage {
                let total = last.usage.get_or_insert_with(|| crate::provider::Usage {
                    input_known: true,
                    cache_read_known: true,
                    cache_write_known: true,
                    output_known: true,
                    ..Default::default()
                });
                total.input = total.input.saturating_add(u.input);
                total.output = total.output.saturating_add(u.output);
                total.cache_read = total.cache_read.saturating_add(u.cache_read);
                total.cache_write = total.cache_write.saturating_add(u.cache_write);
                total.reasoning = total.reasoning.saturating_add(u.reasoning);
                total.input_known &= u.input_known;
                total.cache_read_known &= u.cache_read_known;
                total.cache_write_known &= u.cache_write_known;
                total.output_known &= u.output_known;
            }
            last.warnings.clone_from(&out.warnings);
            last.tool_calls = out.tool_calls.clone();

            for w in &out.warnings {
                self.session
                    .append(Record::System(format!("provider: {w}")));
            }
            self.save_stream_response(&out, &out.tool_calls);

            // Give mods a look at the finished turn.
            let model = self.provider.model().to_string();
            let current = self.session.messages_with_images(self.image_input);
            let ctx = TurnContext {
                messages: &current,
                model: &model,
                turn_index: round,
            };
            if !self.read_only {
                for m in self.mods {
                    m.on_turn_end(&ctx, &out.text);
                }
                self.extensions.turn_end(&out.text, self.prefix_bytes);
                // An extension may have queued durable entries while
                // handling the turn-end event; land them now rather
                // than at the next tool call, which may never come.
                for (kind, data) in self.extensions.drain_custom() {
                    self.session.append(Record::Custom { kind, data });
                }
            }

            // A steer typed while this turn was running lands here. Checking
            // *before* the tools run is the whole point: the user is objecting
            // to what the model is about to do, so the correction has to arrive
            // before the command executes rather than after it finishes.
            if let Some(steer) = self.steer.take() {
                // Everything still running in this turn stops mattering;
                // extension calls watching the shared token stop waiting.
                self.turn_cancel.cancel();
                if steer.is_empty() {
                    return Ok((last, Stop::Cancelled));
                }
                self.session.append(Record::User(format!(
                    "Follow-up received before the requested actions: {steer}"
                )));
                self.emit(Progress::Steered(&steer));
                return Ok((last, Stop::Steered));
            }

            if !out.wants_tools() {
                let revision = self.state.todo.revision();
                if !self.read_only
                    && self.state.todo.can_continue(&out.text)
                    && !crate::jobs::has_running(self.workspace, &self.session.id)
                    && !crate::team::get(&self.session.id)
                        .is_some_and(|hub| hub.snapshot().iter().any(|a| a.status == "working"))
                {
                    if checklist_continuations < 2 && checklist_revision.as_ref() != Some(&revision)
                    {
                        checklist_continuations += 1;
                        checklist_revision = Some(revision);
                        let notice = "Checklist continuation · unfinished actionable tasks remain; continuing without replaying completed tools.";
                        self.emit(Progress::ProviderNotice(notice));
                        self.session.append_checked(&[Record::System(format!("{notice} Update the existing checklist IDs, do remaining work, and report actual verification. If waiting for the user or another agent, block that task with a reason. {}", self.state.todo.context().unwrap_or_default()))]).map_err(|e|provider::Error::Config(e.to_string()))?;
                        continue;
                    }
                    self.emit(Progress::ProviderNotice("Checklist continuation paused · no progress or continuation allowance reached; inspect /todo. Pending tasks are preserved."));
                }
                self.schedule_warm();
                return Ok((last, Stop::Finished));
            }

            // Validation is separate from execution errors: reject a malformed
            // batch before any side effect, resolve every call, then re-ask.
            let tool_validation_started = std::time::Instant::now();
            let schemas = self.request_tool_schemas.as_deref().unwrap_or_default();
            for call in &mut out.tool_calls {
                if let Some(name) = crate::tool_repair::separator_match(&call.name, schemas) {
                    call.name = name;
                }
                crate::tool_repair::unwrap_encoded_arguments(call, schemas);
            }
            let errors: Vec<_> = out
                .tool_calls
                .iter()
                .map(|call| {
                    crate::tool_repair::validate(call, schemas)
                        .and_then(|_| crate::jobs::validate_task(call, &self.state.todo))
                        .err()
                })
                .collect();
            if let Some(trace_id) = self.active_trace_id {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "tool_validation_complete",
                    Some(tool_validation_started.elapsed().as_micros()),
                    self.runtime_turn_hash.as_deref(),
                );
            }
            if errors.iter().any(Option::is_some) {
                self.skip_reasoning_round = false;
                repairs += 1;
                let exhausted = repairs > crate::tool_repair::MAX_REPAIRS;
                let outcome = if exhausted {
                    "Tool repair exhausted; rejected batch did not execute".to_string()
                } else {
                    format!(
                        "Tool repair {repairs}/{} · rejected batch did not execute",
                        crate::tool_repair::MAX_REPAIRS
                    )
                };
                let detail = crate::tool_repair::rejection_summary(&out.tool_calls, &errors);
                let notice = if detail.is_empty() {
                    outcome
                } else {
                    format!("{outcome} · {detail}")
                };
                self.emit(Progress::ProviderNotice(&notice));
                for (call, error) in out.tool_calls.iter().zip(errors) {
                    self.session
                        .append_checked(&[Record::ToolCall {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        }])
                        .map_err(|e| {
                            provider::Error::Config(format!(
                                "cannot record rejected tool call: {e}"
                            ))
                        })?;
                    self.emit_tool_start(call);
                    let error = error.unwrap_or_else(|| "another call in this batch was invalid; resubmit this call with the corrected batch".into());
                    self.finish_tool(
                        call,
                        tools::Outcome::err(crate::tool_repair::feedback(
                            &error,
                            repairs.min(crate::tool_repair::MAX_REPAIRS),
                        )),
                    );
                }
                self.session.append(Record::Meta(notice));
                if exhausted {
                    return Err(provider::Error::Config("tool call repair exhausted after two correction requests; no calls in the rejected batch executed; use /retry or switch model".into()));
                }
                continue;
            }
            // Only consecutive rejected batches mean the model is stuck.
            repairs = 0;

            // Independent calls run together. Correctness comes from the
            // plan, not from hope: same-path writes are serialized, destructive
            // commands run alone, and results are reassembled in call order so
            // the transcript is identical to a sequential run.
            let tool_intent_started = std::time::Instant::now();
            if let Some(trace_id) = self.active_trace_id {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "tool_intent_recording_begin",
                    None,
                    self.runtime_turn_hash.as_deref(),
                );
            }
            let mut executable = Vec::new();
            for call in &out.tool_calls {
                let cached = if recovery_results.is_empty() {
                    None
                } else {
                    serde_json::from_str::<serde_json::Value>(&call.arguments)
                        .ok()
                        .and_then(|arguments| {
                            recovery_results.iter().position(|(name, value, _, _)| {
                                name == &call.name && value == &arguments
                            })
                        })
                        .map(|index| recovery_results.remove(index))
                };
                if let Err(error) = self.session.append_checked(&[Record::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                }]) {
                    return Err(provider::Error::Config(format!(
                        "cannot record tool intent; action was not run: {error}"
                    )));
                }
                if let Some((body, is_error)) = cached.map(|entry| (entry.2, entry.3)) {
                    self.session.append_tool_result(
                        Record::ToolResult {
                            name: call.name.clone(),
                            call_id: call.id.clone(),
                            body,
                            is_error,
                        },
                        is_error,
                    );
                    self.session.append(Record::Meta(format!(
                        "Reused completed {} result during recovery; action was not run again.",
                        call.name
                    )));
                } else {
                    let mut executable_call = call.clone();
                    // Execute the same parsed object that validation examined.
                    // Canonical keys also resolve escaped/duplicate JSON keys
                    // consistently; raw arguments remain in the intent record.
                    executable_call.arguments = crate::tool_repair::wire_arguments(&call.arguments);
                    if let Some(body) = self.repeated_read(&executable_call) {
                        self.session.append_tool_result(
                            Record::ToolResult {
                                name: call.name.clone(),
                                call_id: call.id.clone(),
                                body,
                                is_error: Some(true),
                            },
                            Some(true),
                        );
                    } else {
                        executable.push(executable_call);
                    }
                }
            }
            if let Some(trace_id) = self.active_trace_id {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "tool_intent_recording_complete",
                    Some(tool_intent_started.elapsed().as_micros()),
                    self.runtime_turn_hash.as_deref(),
                );
            }
            // Beyond this first valid batch, identical calls are intentional
            // fresh reads/checks and must observe current workspace state.
            recovery_results.clear();
            self.recovering = false;
            let tool_batch_started = std::time::Instant::now();
            if let Some(trace_id) = self.active_trace_id {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "tool_batch_begin",
                    None,
                    self.runtime_turn_hash.as_deref(),
                );
            }
            self.run_tool_batch(&executable, &mut |slot| pump(slot));
            if self.adaptive_reasoning {
                self.skip_reasoning_round = !self.batch_had_errors(&executable);
            }
            if let Some(trace_id) = self.active_trace_id {
                crate::requests::diagnostic_phase(
                    trace_id,
                    "agent",
                    "tool_batch_complete",
                    Some(tool_batch_started.elapsed().as_micros()),
                    self.runtime_turn_hash.as_deref(),
                );
            }
            if self.steer.is_none() {
                for record in std::mem::take(&mut self.host_attachments) {
                    self.session.append(record);
                }
                // After the whole batch, so the nudge never splits a call
                // from its result.
                self.goal_check_results += executable
                    .iter()
                    .filter(|call| call.name != "state")
                    .count();
                if let Some(check) = crate::guidance::goal_check(self.goal_check_results) {
                    self.goal_check_results = 0;
                    self.goal_checks += 1;
                    self.session
                        .append(Record::System(crate::guidance::goal_check_text(
                            check,
                            self.goal_checks,
                        )));
                }
            }
            if let Some(steer) = self.steer.take() {
                // Still-running extension tools (and bash workers) stop
                // waiting; their results report the cancellation honestly.
                self.turn_cancel.cancel();
                for call in &out.tool_calls {
                    if !self
                        .session
                        .records
                        .iter()
                        .any(|r| matches!(r,Record::ToolResult{call_id,..} if call_id==&call.id))
                    {
                        self.session.append_tool_result(
                            Record::ToolResult {
                                name: call.name.clone(),
                                call_id: call.id.clone(),
                                body: "Cancelled before execution; no tool result.".into(),
                                is_error: None,
                            },
                            None,
                        );
                    }
                }
                for record in std::mem::take(&mut self.host_attachments) {
                    self.session.append(record);
                }
                if steer.is_empty() {
                    self.session.append(Record::Meta(
                        "Cancelled: tool execution stopped; remaining tools skipped.".into(),
                    ));
                    return Ok((last, Stop::Cancelled));
                }
                self.session
                    .append(Record::User(format!("Follow-up: {steer}")));
                self.emit(Progress::Steered(&steer));
                return Ok((last, Stop::Steered));
            }

            // Yield deterministically after a registered finite job. A small
            // model cannot spend another request deciding to poll or sleep.
            // All calls in the accepted batch already have recorded results.
            if executable.iter().any(|call| {
                call.name == "bash"
                    && call
                        .arg_raw("job")
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                        .is_some_and(|job| {
                            matches!(job["action"].as_str(), Some("start" | "watch"))
                                && job["notify"] != false
                        })
            }) && crate::jobs::has_watches(self.workspace, &self.session.id)
            {
                let notice = "Process running · host will resume this conversation on completion. No model polling or waiting request is needed.";
                self.session.append(Record::Meta(notice.into()));
                self.emit(Progress::ProviderNotice(notice));
                return Ok((last, Stop::Finished));
            }

            if round + 1 == self.max_tool_rounds {
                return Ok((last, Stop::ToolBudget));
            }
        }
        Ok((last, Stop::ToolBudget))
    }

    /// Whether any result in the executed batch reported failure. Bash uses
    /// its typed exit record; every other tool uses the typed error flag.
    fn batch_had_errors(&self, executable: &[ToolCall]) -> bool {
        executable.iter().any(|call| {
            self.session
                .records
                .iter()
                .rev()
                .any(|record| match record {
                    Record::ToolResult {
                        call_id,
                        is_error: Some(true),
                        ..
                    } => call_id == &call.id,
                    Record::Bash {
                        call_id: Some(call_id),
                        exit_code,
                        ..
                    } => call_id == &call.id && exit_code != &Some(0),
                    _ => false,
                })
        })
    }

    /// The refusal for a web read already made twice on this request, which
    /// compaction may have hidden from the model; `None` runs the call.
    fn repeated_read(&mut self, call: &ToolCall) -> Option<String> {
        if !matches!(call.name.as_str(), "web_fetch" | "web_search") {
            return None;
        }
        let count = self
            .request_reads
            .entry(format!("{}\0{}", call.name, call.arguments))
            .or_default();
        *count += 1;
        (*count > crate::guidance::REPEATED_READS).then(|| {
            format!(
                "Not run: you already made this exact {} call {} times for this request. What it returned is in your notes or the summary of earlier work. Use what you have: record anything still needed in your state notes, try a different source for a real gap, or answer now and say what stays unconfirmed.",
                call.name,
                crate::guidance::REPEATED_READS
            )
        })
    }

    /// Record one call in the loop window and emit the single reminder when
    /// the repeat threshold is crossed. Called at every execution site so
    /// the count matches what actually runs, independent of batching mode.
    fn loop_guard(&mut self, call: &ToolCall) {
        self.tool_call_index = self.tool_call_index.saturating_add(1);
        if self.loop_window.record(&call.name, &call.arguments) {
            let reminder = crate::loop_detect::reminder(&call.name);
            self.emit(Progress::ProviderNotice(&reminder));
            self.session.append(Record::Meta(reminder));
        }
    }

    /// Execute a batch of tool calls, fanning out where it is safe.
    ///
    /// Results are re-inserted in call order, so the model sees the same
    /// transcript it would have seen one call at a time. A `bash` call still
    /// runs on a worker thread so the UI stays live and a steer can land.
    fn run_tool_batch(&mut self, calls: &[ToolCall], pump: &mut impl FnMut(&mut Option<String>)) {
        if let Some((schemas, mut execute)) = self.hosted.take() {
            for call in calls {
                pump(&mut self.steer);
                if self.steer.is_some() {
                    break;
                }
                self.emit_tool_start(call);
                let sequence = self.session.log_len() as u64;
                let outcome = execute(
                    call,
                    &mut |slot| {
                        pump(slot);
                    },
                    sequence,
                );
                self.host_attachments.extend(outcome.attachments);
                self.finish_tool(call, outcome.outcome);
                pump(&mut self.steer);
                if self.steer.is_some() {
                    break;
                }
            }
            self.hosted = Some((schemas, execute));
            return;
        }
        if let Some((schemas, mut execute)) = self.mixed_hosted.take() {
            if let Some(index) = calls.iter().position(|call| {
                matches!(call.name.as_str(), "ask_user_question" | "request_secret")
            }) {
                let question = &calls[index];
                self.run_tool_batch(std::slice::from_ref(question), pump);
                for (other_index, call) in calls.iter().enumerate() {
                    if other_index != index {
                        self.finish_tool(
                            call,
                            tools::Outcome::err(
                                "Not executed: process the user's question answer before proposing further tools",
                            ),
                        );
                    }
                }
                self.mixed_hosted = Some((schemas, execute));
                return;
            }
            for call in calls {
                pump(&mut self.steer);
                if self.steer.is_some() {
                    break;
                }
                if schemas.iter().any(|(name, _, _)| name == &call.name) {
                    self.loop_guard(call);
                    self.emit_tool_start(call);
                    let sequence = self.session.log_len() as u64;
                    let outcome = execute(call, &mut |slot| pump(slot), sequence);
                    self.host_attachments.extend(outcome.attachments);
                    self.finish_tool(call, outcome.outcome);
                } else {
                    self.run_tool_batch(std::slice::from_ref(call), pump);
                }
                pump(&mut self.steer);
                if self.steer.is_some() {
                    break;
                }
            }
            self.mixed_hosted = Some((schemas, execute));
            return;
        }
        // Tool-call arrays do not establish dependencies. A question gates
        // the whole batch, including mutations listed before the question.
        if let Some(index) = calls
            .iter()
            .position(|call| matches!(call.name.as_str(), "ask_user_question" | "request_secret"))
        {
            let question = &calls[index];
            self.loop_guard(question);
            self.run_tool_pumped_or_inline(question, pump);
            for (other_index, call) in calls.iter().enumerate() {
                if other_index != index {
                    self.finish_tool(call,tools::Outcome::err("Not executed: process the user's question answer before proposing further tools"));
                }
            }
            return;
        }
        if calls.iter().any(|c| c.name == "teammate") {
            for call in calls {
                if call.name == "teammate" {
                    pump(&mut self.steer);
                    if self.steer.is_some() {
                        break;
                    }
                    self.loop_guard(call);
                    self.run_tool(call);
                } else {
                    self.run_tool_batch(std::slice::from_ref(call), pump);
                }
            }
            return;
        }
        if self.read_only {
            for call in calls {
                pump(&mut self.steer);
                if self.steer.is_some() {
                    break;
                }
                let outcome =
                    run_read_only_tool(call, self.workspace, crate::desktop::execute_tool);
                self.finish_tool(call, outcome);
            }
            return;
        }
        if calls.is_empty() {
            return;
        }

        if calls.iter().any(|call| {
            crate::files::is_tool(&call.name)
                || call.name == "ask_user_question"
                || call.name == "request_secret"
                || call.arg_raw("permission").is_some()
        }) || !self.mods.is_empty()
            || !self.extensions.is_empty()
            || calls
                .iter()
                .any(|c| c.name == "bash" && self.read_before_write_refusal(c).is_some())
        {
            for call in calls {
                if self.steer.is_some() {
                    break;
                }
                self.loop_guard(call);
                self.run_tool_pumped_or_inline(call, pump);
            }
            return;
        }

        let bash_indices: Vec<usize> = calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name == "bash")
            .map(|(i, _)| i)
            .collect();

        if calls.len() == 1 || bash_indices.len() == calls.len() {
            // Nothing to overlap: run in order.
            for call in calls {
                if self.steer.is_some() {
                    break;
                }
                self.loop_guard(call);
                self.run_tool_pumped_or_inline(call, pump);
            }
            return;
        }

        // Plan only the bash calls; the rest are microseconds and run inline.
        let cmds: Vec<(usize, String)> = bash_indices
            .iter()
            .filter_map(|&i| {
                calls
                    .get(i)
                    .and_then(|c| c.arg_str("command"))
                    .map(|cmd| (i, cmd))
            })
            .collect();
        let mut plan = concurrency::plan_bash(&cmds, self.workspace);

        // An extension can declare that its own tool must not overlap, which is
        // the only way it can protect shared state without knowing about the
        // built-in tools. Everything else keeps the class we inferred.
        for call in calls.iter().filter(|c| c.name != "bash") {
            if self.extensions.tool_concurrency(&call.name)
                == Some(ext::protocol::ExtConcurrency::Serial)
            {
                plan = plan.with_serial(calls.iter().position(|c| std::ptr::eq(c, call)));
            }
        }

        if !plan.needs_parallelism() {
            for call in calls {
                if self.steer.is_some() {
                    break;
                }
                self.loop_guard(call);
                self.run_tool_pumped_or_inline(call, pump);
            }
            return;
        }

        // The action gate is a main-thread decision path: it records the
        // exact operation, asks the connected human, and mutates the session
        // approval ledger. Fanout must therefore preflight every risky shell
        // call before any worker starts. A refusal is carried into the batch
        // as that call's result; it is never a reason to skip the gate.
        let mut preflight_refusals: std::collections::HashMap<usize, String> =
            std::collections::HashMap::new();
        for &index in &bash_indices {
            if self.steer.is_some() {
                break;
            }
            if let Some(call) = calls.get(index)
                && let Some(reason) = self.action_risk_refusal(call)
            {
                preflight_refusals.insert(index, reason);
            }
        }
        if self.steer.is_some() {
            return;
        }

        // Chips open up front for the fanned-out commands: they are all
        // issued before any of them can finish, and the results are
        // reported in call order below. A call refused at preflight has no
        // start chip because it never starts, matching the sequential path.
        for (index, call) in calls.iter().enumerate() {
            if call.name == "bash" && !preflight_refusals.contains_key(&index) {
                self.emit_tool_start(call);
            }
        }

        let workspace = self.workspace.to_path_buf();
        let by_index: std::collections::HashMap<usize, ToolCall> = calls
            .iter()
            .enumerate()
            .map(|(i, c)| (i, c.clone()))
            .collect();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let owner = self.session.id.clone();
        let sensitive_capture = self.session.secrets.has_redactors();
        let (tx, rx) = std::sync::mpsc::channel();
        let approvals: std::collections::HashMap<_, _> = calls
            .iter()
            .enumerate()
            .map(|(i, call)| (i, self.command_approvals(call)))
            .collect();
        std::thread::spawn(move || {
            let results = concurrency::execute(&plan, concurrency::MAX_PARALLEL, |i| {
                if let Some(reason) = preflight_refusals.get(&i) {
                    return (tools::Outcome::err(reason.clone()), None);
                }
                let (inner, approval) = match parallel_bash_call(i, &by_index, &approvals) {
                    Ok(call) => call,
                    Err(error) => return (tools::Outcome::err(error), None),
                };
                if worker_cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return (tools::Outcome::err("Cancelled before execution"), None);
                }
                let outcome = tools::bash_owned_sensitive(
                    inner,
                    &workspace,
                    &worker_cancel,
                    approval,
                    Some(&owner),
                    sensitive_capture,
                );
                let environment = crate::requests::take_tool_child_environment(&inner.id);
                (outcome, environment)
            });
            let _ = tx.send(results);
        });
        let results = loop {
            match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(r) => break r,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    pump(&mut self.steer);
                    if self.steer.is_some() {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                Err(_) => return,
            }
        };

        // Report in call order. `_` is the batch index; the results are already
        // sorted, so this is the same order the model would have seen inline.
        let mut by_batch: std::collections::HashMap<
            usize,
            Result<(tools::Outcome, Option<serde_json::Value>), _>,
        > = results.into_iter().collect();
        for (i, call) in calls.iter().enumerate() {
            match by_batch.remove(&i) {
                Some(Ok((out, environment))) => {
                    if let Some(environment) = environment {
                        self.worker_tool_environments
                            .insert(call.id.clone(), environment);
                    }
                    self.apply_bash_result(call, out)
                }
                Some(Err(concurrency::ToolPanicked)) => self.apply_bash_result(
                    call,
                    tools::Outcome::err(
                        "Tool execution panicked after it started; the result is unknown and was not retried.",
                    ),
                ),
                None if self.steer.is_none() => {
                    self.loop_guard(call);
                    self.run_tool_pumped_or_inline(call, pump);
                }
                None => {}
            }
        }
    }

    /// Run one call, on a worker thread when it is a bash command that could
    /// block, inline otherwise.
    fn run_tool_pumped_or_inline(
        &mut self,
        call: &ToolCall,
        pump: &mut impl FnMut(&mut Option<String>),
    ) {
        if call.arg_raw("permission").is_some()
            || matches!(call.name.as_str(), "ask_user_question" | "request_secret")
        {
            pump(&mut self.steer);
            if self.steer.is_some() {
                self.finish_tool(call,tools::Outcome::err("Skipped before interaction because the user interrupted or steered the task"));
                return;
            }
        }
        if let Some(reason) = self.approval_refusal(call) {
            self.finish_tool(call, tools::Outcome::err(reason));
            return;
        }
        if let Some(reason) = self.action_risk_refusal(call) {
            self.finish_tool(call, tools::Outcome::err(reason));
            return;
        }
        if call.name == "ask_user_question" {
            self.emit_tool_start(call);
            // Degenerate output guard: a tired model sometimes asks the literal
            // word "Placeholder" instead of a question. The person cannot
            // answer that, so the call is rejected before it ever reaches them
            // with feedback that says what a real question looks like.
            if placeholder_question(&call.arguments) {
                self.finish_tool(
                    call,
                    tools::Outcome::err(
                        "That question text is a placeholder, not a question. Ask the real question                          in full words, or carry on without asking if the answer is not needed."
                    ),
                );
                return;
            }
            let outcome = serde_json::from_str(&call.arguments)
                .map_err(|e| e.to_string())
                .and_then(|value| {
                    if let Some(human) = &self.human {
                        crate::questions::remote(&value, |request| {
                            human(&serde_json::json!({"kind":"question","request":request}))
                        })
                    } else {
                        crate::questions::run(&value, self.input_keys)
                    }
                });
            match outcome {
                Ok(value) => {
                    let value = self.declined_answer(value);
                    self.finish_tool(call, tools::Outcome::ok(value.to_string()));
                }
                Err(error) => {
                    if error.contains("cancelled") || error.contains("expired") {
                        self.steer = Some(String::new());
                    }
                    self.finish_tool(call, tools::Outcome::err(error));
                }
            }
            return;
        }
        if call.name == "request_secret" {
            self.emit_tool_start(call);
            if self.read_only || !self.secret_tools_enabled() {
                self.finish_tool(
                    call,
                    tools::Outcome::err(self.secret_tools_unavailable_reason()),
                );
                return;
            }
            let outcome = serde_json::from_str(&call.arguments)
                .map_err(|_| "Invalid secret request".to_owned())
                .and_then(|value| crate::secrets::SecretRequest::parse(&value))
                .and_then(|request| {
                    if !self
                        .tool_set()
                        .iter()
                        .any(|(name, _, _)| name == &request.tool_name)
                    {
                        return Err(
                            "The requested secret consumer is not available in this session".into(),
                        );
                    }
                    let secret = if let Some(human) = &self.human {
                        let mut response = human(&serde_json::json!({
                            "kind":"secret",
                            "request":{
                                "purpose":&request.purpose,
                                "destination":&request.destination,
                                "tool":&request.tool_name,
                                "operation":&request.operation
                            }
                        }))?;
                        let submitted_secret = match std::mem::replace(
                            &mut response["secret"],
                            serde_json::Value::Null,
                        ) {
                            serde_json::Value::String(secret) => {
                                Some(zeroize::Zeroizing::new(secret))
                            }
                            _ => None,
                        };
                        if response["status"] == "cancelled" {
                            let mut cancelled = serde_json::json!({"status":"cancelled"});
                            if let Some(note) = response.get("note").and_then(|note| note.as_str())
                            {
                                cancelled["note"] = serde_json::json!(note);
                            }
                            return Ok(cancelled);
                        }
                        if response["status"] != "answered" {
                            return Err("Secret response was not accepted".into());
                        }
                        submitted_secret.ok_or("Secret response was incomplete")?
                    } else if let Some(keys) = self.input_keys {
                        let Some(secret) = crate::secrets::prompt(&request, keys) else {
                            return Ok(serde_json::json!({"status":"cancelled"}));
                        };
                        secret
                    } else {
                        return Err("No interactive human is connected to enter this secret".into());
                    };
                    let scope = request.scope(&self.session.id);
                    let secret_ref = self.session.secrets.issue_zeroizing(scope, secret)?;
                    Ok(serde_json::json!({
                        "status":"provided",
                        "secretRef":secret_ref,
                        "destination":request.destination,
                        "tool":request.tool_name,
                        "operation":request.operation,
                        "expiresInSeconds":300
                    }))
                });
            match outcome {
                Ok(value) => {
                    let value = self.declined_answer(value);
                    self.finish_tool(call, tools::Outcome::ok(value.to_string()));
                }
                Err(error) => self.finish_tool(call, tools::Outcome::err(error)),
            }
            return;
        }
        if call.name == "web_secret_request" {
            if self.read_only || !self.secret_tools_enabled() {
                self.finish_tool(
                    call,
                    tools::Outcome::err(self.secret_tools_unavailable_reason()),
                );
                return;
            }
            self.run_secret_web_pumped(call, pump);
            return;
        }
        if call.name == "revoke_secret" {
            self.emit_tool_start(call);
            if self.read_only || !self.secret_tools_enabled() {
                self.finish_tool(
                    call,
                    tools::Outcome::err(self.secret_tools_unavailable_reason()),
                );
                return;
            }
            let outcome = serde_json::from_str::<serde_json::Value>(&call.arguments)
                .map_err(|_| "Invalid secretRef".to_owned())
                .and_then(|value| {
                    let handle = value["secretRef"]
                        .as_str()
                        .filter(|handle| handle.len() <= 96 && handle.starts_with("secret_"))
                        .ok_or_else(|| "Invalid secretRef".to_owned())?;
                    Ok(
                        serde_json::json!({"revoked":self.session.secrets.revoke(handle)})
                            .to_string(),
                    )
                });
            self.finish_tool(
                call,
                match outcome {
                    Ok(body) => tools::Outcome::ok(body),
                    Err(error) => tools::Outcome::err(error),
                },
            );
            return;
        }
        if call.name == "view_image" && !self.image_input {
            self.finish_tool(
                call,
                tools::Outcome::err("Image input is disabled for this model"),
            );
        } else if crate::files::is_tool(&call.name) {
            self.run_file_pumped(call, pump);
        } else if call.name == "bash"
            || crate::web_tools::is_tool(&call.name)
            || crate::desktop::is_tool(&call.name)
            || crate::browser_tools::is_tool(&call.name)
            || self.extensions.has_tool(&call.name)
        {
            self.run_tool_pumped(call, pump);
        } else {
            self.run_tool(call);
        }
    }

    /// Native IO runs off the input thread. Preserve results even when steered:
    /// atomic commits must never become unobserved background mutations.
    fn run_file_pumped(&mut self, call: &ToolCall, pump: &mut impl FnMut(&mut Option<String>)) {
        self.emit_tool_start(call);
        if let Some(verdict) = self.pre_tool_verdict(call) {
            match verdict {
                crate::hooks_shell::Verdict::Block(reason) => {
                    return self.finish_tool(call, tools::Outcome::err(reason));
                }
                crate::hooks_shell::Verdict::Halt(reason) => {
                    self.steer = Some(String::new());
                    self.session.append(Record::Meta(
                        "error: pre-tool-use hook cancelled the rest of the turn".into(),
                    ));
                    return self.finish_tool(call, tools::Outcome::err(reason));
                }
                crate::hooks_shell::Verdict::Warn(warning) => self
                    .session
                    .append(Record::Meta(format!("hook warning: {warning}"))),
                crate::hooks_shell::Verdict::Allow => {}
            }
        }
        if let Some(reason) = self.authorization_refusal(call) {
            return self.finish_tool(call, tools::Outcome::err(reason));
        }
        if let Some(reason) = self.read_before_write_refusal(call) {
            return self.finish_tool(call, tools::Outcome::err(reason));
        }
        let granted = call
            .arg_str("path")
            .is_some_and(|path| self.approved_calls.get(&call.id) == Some(&path));
        let workspace = self.workspace.to_path_buf();
        let session_path = self.session.path.clone();
        let worker = self.reads.native_call(call, self.workspace);
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::files::tool_cancellable_approved_for_session(
                &worker,
                &workspace,
                &worker_cancel,
                granted,
                &session_path,
            ));
        });
        let outcome = loop {
            match rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(result) => break result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    pump(&mut self.steer);
                    if self.steer.is_some() {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                Err(_) => {
                    break tools::Outcome::err(
                        "Native file worker failed; re-read before retrying a mutation",
                    );
                }
            }
        };
        if outcome.exit_code == Some(0) {
            self.reads
                .observe_native(call, &outcome.body, self.workspace, self.tool_call_index);
        }
        let mut body = outcome.body;
        if matches!(call.name.as_str(), "edit" | "write")
            && let Some(path) = call.arg_str("path")
            && let Some(hint) = self
                .reads
                .staleness_hint(&self.workspace.join(path), self.tool_call_index)
        {
            body.push_str(&format!("\n{hint}"));
        }
        let before = self.state.clone();
        with_tool_bridge(
            self.workspace,
            &mut *self.state,
            &call.id,
            &self.session.secrets,
            |bridge| {
                self.extensions
                    .rewrite_tool_result(&call.id, &call.name, &mut body, bridge)
            },
        );
        if let Err(error) = self.persist_state_change(before) {
            body.push_str(&format!("\n{error}"));
        }
        self.finish_tool(
            call,
            tools::Outcome {
                body,
                truncated: outcome.truncated,
                exit_code: outcome.exit_code,
                spill: outcome.spill,
            },
        );
        for (kind, data) in self.extensions.drain_custom() {
            self.session.append(Record::Custom { kind, data });
        }
    }

    fn authorization_refusal(&mut self, call: &ToolCall) -> Option<String> {
        if let Err(reason) = self
            .extensions
            .authorize(&call.id, &call.name, &call.arguments)
        {
            return Some(reason);
        }
        self.mods.iter().find_map(|m| m.authorize(call).err())
    }

    /// Run a tool while continuing to service input.
    ///
    /// The tool itself is blocking — a `cargo build` can take minutes — so it
    /// runs on a worker thread and the main thread pumps input meanwhile. That
    /// keeps the UI live and lets a steer be observed, though it does not
    /// preempt the command itself: `bash` has its own timeout for that.
    fn run_tool_pumped(&mut self, call: &ToolCall, pump: &mut impl FnMut(&mut Option<String>)) {
        if call.name != "bash"
            && !crate::web_tools::is_tool(&call.name)
            && !crate::desktop::is_tool(&call.name)
            && !crate::browser_tools::is_tool(&call.name)
            && !self.extensions.has_tool(&call.name)
        {
            self.run_tool(call);
            return;
        }

        // The hook gate runs here for bash (this path skips `run_tool`)
        // and inside `run_tool` for everything else.
        if let Some(verdict) = self.pre_tool_verdict(call) {
            match verdict {
                crate::hooks_shell::Verdict::Block(reason) => {
                    self.session.append(Record::Meta(format!(
                        "hook blocked {name}: {reason}",
                        name = call.name
                    )));
                    return self.finish_tool(
                        call,
                        tools::Outcome::err(format!("blocked by pre-tool-use hook: {reason}")),
                    );
                }
                crate::hooks_shell::Verdict::Halt(reason) => {
                    self.steer = Some(String::new());
                    self.session.append(Record::Meta(format!(
                        "hook halting turn at {name}: {reason}",
                        name = call.name
                    )));
                    self.session.append(Record::Meta(
                        "error: pre-tool-use hook cancelled the rest of the turn".into(),
                    ));
                    return self.finish_tool(
                        call,
                        tools::Outcome::err(format!(
                            "blocked by pre-tool-use hook (turn cancelled): {reason}"
                        )),
                    );
                }
                crate::hooks_shell::Verdict::Warn(warning) => {
                    self.session
                        .append(Record::Meta(format!("hook warning: {warning}")));
                }
                crate::hooks_shell::Verdict::Allow => {}
            }
        }

        if let Some(reason) = self.authorization_refusal(call) {
            self.finish_tool(call, tools::Outcome::err(format!("Blocked: {reason}")));
            return;
        }

        // The chip opens here rather than in `run_tool`, because a bash
        // call on this path never reaches it: it goes straight to a
        // worker thread. Without this the harness's primary tool is
        // invisible in the default view.
        self.emit_tool_start(call);

        if self.extensions.has_tool(&call.name) {
            self.run_ext_observably(call, pump);
            return;
        }
        if crate::web_tools::is_tool(&call.name) {
            self.run_web_observably(call, pump);
            return;
        }
        if crate::desktop::is_tool(&call.name) {
            self.run_desktop_observably(call, pump);
            return;
        }
        if crate::browser_tools::is_tool(&call.name) {
            self.run_browser_observably(call, pump);
            return;
        }
        // Read-before-write is checked here rather than in `run_tool`, because a
        // bash call on this path never passes through `run_tool`: it goes
        // straight to a worker thread. Checking in one place and dispatching
        // from another is how a guard ends up silently not applying.
        if let Some(refusal) = self.read_before_write_refusal(call) {
            self.emit(Progress::BlockedByGuard(&refusal));
            self.finish_tool(call, tools::Outcome::err(refusal));
            return;
        }

        let args = call.arguments.clone();
        let workspace = self.workspace.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let flag = std::sync::Arc::clone(&done);
        let approvals = self.command_approvals(call);
        let owner = self.session.id.clone();
        let sensitive_capture = self.session.secrets.has_redactors();
        let worker_call_id = call.id.clone();
        std::thread::spawn(move || {
            let inner = ToolCall {
                id: worker_call_id,
                name: "bash".into(),
                arguments: args,
            };
            let outcome = tools::bash_owned_sensitive(
                &inner,
                &workspace,
                &worker_cancel,
                &approvals,
                Some(&owner),
                sensitive_capture,
            );
            let environment = crate::requests::take_tool_child_environment(&inner.id);
            let _ = tx.send((outcome, environment));
            flag.store(true, std::sync::atomic::Ordering::Release);
        });

        loop {
            if let Ok((result, environment)) = rx.try_recv() {
                if let Some(environment) = environment {
                    self.worker_tool_environments
                        .insert(call.id.clone(), environment);
                }
                self.apply_bash_result(call, result);
                return;
            }
            if done.load(std::sync::atomic::Ordering::Acquire) && rx.try_recv().is_err() {
                return;
            }
            pump(&mut self.steer);
            // The user corrected course while this command was running. Its
            // output is now irrelevant to what they asked for, and feeding it
            // back would push the model toward the plan they just rejected, so
            // the result is dropped and the loop moves on to the correction.
            if self.steer.is_some() {
                cancel.store(true, std::sync::atomic::Ordering::Release);
                // Wait for the owned process group to stop and preserve its result.
                if let Ok((result, environment)) =
                    rx.recv_timeout(std::time::Duration::from_secs(3))
                {
                    if let Some(environment) = environment {
                        self.worker_tool_environments
                            .insert(call.id.clone(), environment);
                    }
                    self.apply_bash_result(call, result);
                } else {
                    self.finish_tool(
                        call,
                        tools::Outcome::err(
                            "Cancellation requested; worker did not return before timeout",
                        ),
                    );
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Keep the terminal responsive while a read-only web request is in flight.
    /// A steer does not cancel or repeat the request; its bounded result is
    /// recorded once when the HTTP/MCP operation settles.
    fn run_browser_observably(
        &mut self,
        call: &ToolCall,
        pump: &mut impl FnMut(&mut Option<String>),
    ) {
        let inner = call.clone();
        let workspace = self.workspace.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::browser_tools::execute(&inner, &workspace));
        });
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    self.finish_tool(call, result);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.finish_tool(
                        call,
                        tools::Outcome::err("browser worker ended without a result"),
                    );
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            pump(&mut self.steer);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn run_web_observably(&mut self, call: &ToolCall, pump: &mut impl FnMut(&mut Option<String>)) {
        let inner = call.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::web_tools::execute(&inner));
        });
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    self.finish_tool(call, result);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.finish_tool(
                        call,
                        tools::Outcome::err("web request worker ended without a result"),
                    );
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            pump(&mut self.steer);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Consume an approved secret handle before dispatching the exact bounded
    /// HTTPS request on a worker. The raw value remains outside tool arguments,
    /// result events, and the session transcript.
    fn run_secret_web_pumped(
        &mut self,
        call: &ToolCall,
        pump: &mut impl FnMut(&mut Option<String>),
    ) {
        self.emit_tool_start(call);
        let parsed = serde_json::from_str::<serde_json::Value>(&call.arguments)
            .map_err(|_| "Invalid HTTPS secret request".to_owned())
            .and_then(|value| {
                crate::web_tools::parse_secret_request(&value)
                    .map(|(handle, operation, _)| (value, handle, operation))
            });
        let (arguments, handle, operation) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => return self.finish_tool(call, tools::Outcome::err(error)),
        };
        let (secret, destination) = match self.session.secrets.take_web_request_secret(
            &handle,
            &self.session.id,
            &operation,
        ) {
            Ok(value) => value,
            Err(error) => return self.finish_tool(call, tools::Outcome::err(error)),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::web_tools::secret_request(
                &arguments,
                secret,
                &destination,
            ));
        });
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    self.finish_tool(call, result);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.finish_tool(
                        call,
                        tools::Outcome::err("HTTPS secret request worker ended without a result"),
                    );
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            pump(&mut self.steer);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn run_desktop_observably(
        &mut self,
        call: &ToolCall,
        pump: &mut impl FnMut(&mut Option<String>),
    ) {
        let inner = call.clone();
        let workspace = self.workspace.to_path_buf();
        let steer_wait = if call.name == "desktop_launch_app" {
            std::time::Duration::from_secs(10)
        } else {
            std::time::Duration::from_secs(3)
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let session_path = self.session.path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::desktop::execute_tool_for_session(
                &inner,
                &workspace,
                Some(&session_path),
            ));
        });
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    self.finish_tool(call, result);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.finish_tool(
                        call,
                        tools::Outcome::err("desktop request worker ended without a result"),
                    );
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    pump(&mut self.steer);
                    if self.steer.is_some() {
                        // Desktop events are short, atomic operations. Finish the
                        // request before honoring a steer so its result is recorded.
                        if let Ok(result) = rx.recv_timeout(steer_wait) {
                            self.finish_tool(call, result);
                        } else {
                            self.finish_tool(
                                call,
                                tools::Outcome::err(
                                    "desktop request did not finish before timeout",
                                ),
                            );
                        }
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }

    /// Keep input live while an extension runs. Scoped borrowing retains the
    /// registry and the actual state even if the worker fails; one channel
    /// carries the result, and interactive requests return to the UI thread.
    fn run_ext_observably(&mut self, call: &ToolCall, pump: &mut impl FnMut(&mut Option<String>)) {
        let scope = crate::ext::CallScope::from_call(&call.id, self.turn_cancel.clone());
        let cancel = self.turn_cancel.clone();
        let keys = self.input_keys;
        let workspace = self.workspace;
        let owner = self.session.id.clone();
        let sensitive_capture = self.session.secrets.has_redactors();
        let registry = &mut *self.extensions;
        let state = &mut *self.state;
        let session = &mut *self.session;
        let steer = &mut self.steer;
        type InputRequest = (
            String,
            serde_json::Value,
            std::sync::mpsc::Sender<serde_json::Value>,
        );
        let (inputs_tx, inputs_rx) = std::sync::mpsc::channel::<InputRequest>();
        let (state_tx, state_rx) =
            std::sync::mpsc::channel::<(String, std::sync::mpsc::Sender<String>)>();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let interactive = keys.is_some();
        let mut body = std::thread::scope(|threads| {
            let worker = threads.spawn(move || {
                let mut bridge = |tool: &str, arguments: &str| {
                    if tool == "state" {
                        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                        if state_tx.send((arguments.to_owned(), reply_tx)).is_err() {
                            return "error: state writer unavailable".into();
                        }
                        return reply_rx
                            .recv()
                            .unwrap_or_else(|_| "error: state writer unavailable".into());
                    }
                    if tool == "bash" {
                        let nested = ToolCall {
                            id: format!("{}-nested", call.id),
                            name: "bash".into(),
                            arguments: arguments.to_owned(),
                        };
                        return tools::bash_owned_sensitive(
                            &nested,
                            workspace,
                            &scope.cancel.shared_flag(),
                            &crate::sandbox::SessionApprovals::default(),
                            Some(&owner),
                            sensitive_capture,
                        )
                        .body;
                    }
                    format!("error: extensions may only call bash or state, not `{tool}`")
                };
                let output = {
                    if interactive {
                        let mut input = |server: &str, params: &serde_json::Value| {
                            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                            if inputs_tx
                                .send((server.to_owned(), params.clone(), reply_tx))
                                .is_err()
                            {
                                return serde_json::json!({"action":"decline"});
                            }
                            loop {
                                match reply_rx.recv_timeout(std::time::Duration::from_millis(25)) {
                                    Ok(value) => return value,
                                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                                        if !scope.cancel.is_cancelled() => {}
                                    _ => return serde_json::json!({"action":"decline"}),
                                }
                            }
                        };
                        registry
                            .run_tool_with_input_scoped(
                                &scope,
                                &call.name,
                                &call.arguments,
                                &mut bridge,
                                &mut input,
                            )
                            .describe(&call.name)
                    } else {
                        registry
                            .run_tool_scoped(&scope, &call.name, &call.arguments, &mut bridge)
                            .describe(&call.name)
                    }
                };
                let _ = done_tx.send(output);
            });
            let output = loop {
                match done_rx.try_recv() {
                    Ok(body) => break body,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        break "error: extension worker stopped without a result".into();
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                if let Ok((arguments, reply)) = state_rx.try_recv() {
                    let previous = state.clone();
                    let nested = ToolCall {
                        id: format!("{}-nested", call.id),
                        name: "state".into(),
                        arguments,
                    };
                    let mut output = state.apply(&nested).body;
                    if let Err(error) = state.persist(session, previous) {
                        output = format!("error: nested state was rolled back: {error}");
                    }
                    let _ = reply.send(output);
                }
                if let Ok((server, params, reply)) = inputs_rx.try_recv() {
                    let value = if cancel.is_cancelled() {
                        serde_json::json!({"action":"decline"})
                    } else if let Some(keys) = keys {
                        crate::input::mcp_input_callback(keys)(&server, &params)
                    } else {
                        serde_json::json!({"action":"decline"})
                    };
                    let _ = reply.send(value);
                }
                pump(steer);
                if steer.is_some() {
                    cancel.cancel();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            if worker.join().is_err() {
                "error: extension worker panicked; partial state retained for persistence".into()
            } else {
                output
            }
        });
        let before = self.state.clone();
        with_tool_bridge(
            self.workspace,
            &mut *self.state,
            &call.id,
            &self.session.secrets,
            |bridge| {
                self.extensions
                    .rewrite_tool_result(&call.id, &call.name, &mut body, bridge)
            },
        );
        if let Err(error) = self.persist_state_change(before) {
            body = error;
        }
        let exit_code =
            (!(body.starts_with("error:") || body.starts_with("cancelled:"))).then_some(0);
        self.finish_tool(
            call,
            tools::Outcome {
                body,
                truncated: false,
                exit_code,
                spill: None,
            },
        );
        for (kind, data) in self.extensions.drain_custom() {
            self.session.append(Record::Custom { kind, data });
        }
    }

    /// Record a bash result produced on a worker thread.
    fn apply_bash_result(&mut self, call: &ToolCall, outcome: tools::Outcome) {
        let state_before = self.state.clone();
        let mut outcome = outcome;
        outcome.body = self.session.secrets.redact(&outcome.body);
        let command = call
            .arg_str("command")
            .or_else(|| {
                call.arg_raw("job")
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .map(|v| crate::jobs::label(&v))
            })
            .unwrap_or_default();
        let mut body = outcome.body.clone();

        // Verification belongs here, not at the call site: this is the single
        // place every bash result passes through, whether it ran inline or on a
        // worker thread.
        if command.contains("DISPLAY=") || command.contains("XAUTHORITY=") {
            body.push_str(
                "\n[warning: direct DISPLAY/XAUTHORITY use bypasses the managed desktop. Apps launched from bash die when the shell exits (background children are stopped) and their windows are ungoverned. Use desktop_launch_app / desktop_input instead.]",
            );
        }
        let cwd = tools::bash_cwd(call, self.workspace).ok();
        let touched = cwd
            .as_ref()
            .map(|cwd| verify::written_paths(&command, cwd))
            .unwrap_or_default();
        for path in touched.iter().take(16) {
            if let Some(hint) = self.reads.staleness_hint(path, self.tool_call_index) {
                body.push_str(&format!("\n{}: {hint}", path.display()));
            }
        }
        if !touched.is_empty() {
            // Post-write hooks run in registration order over the paths a
            // write touched; the built-in verify pipeline is registered first.
            // The outcome lands on the turn through the tool result below.
            let hooks = &self.post_write_hooks;
            for outcome in hooks.run(&touched, self.workspace, VERIFY_TAIL_LINES) {
                if !outcome.note.is_empty() {
                    body.push_str(&outcome.note);
                }
                if outcome.failed {
                    let message = format!("post-write hook {} failed", outcome.hook);
                    self.session.append(Record::Meta(message));
                }
            }
        }
        // Record what the command read, so a later write can be allowed.
        if outcome.exit_code == Some(0)
            && let Some(cwd) = &cwd
        {
            self.reads
                .observe_at(&command, &outcome.body, cwd, self.tool_call_index);
            // The command just wrote these, so their contents are known.
            for path in crate::verify::written_paths(&command, cwd) {
                self.reads.mark_at(&path, self.tool_call_index);
            }
        }

        body = self.session.secrets.redact(&body);
        let rewritten = with_tool_bridge(
            self.workspace,
            &mut *self.state,
            &call.id,
            &self.session.secrets,
            |bridge| {
                self.extensions
                    .rewrite_tool_result(&call.id, &call.name, &mut body, bridge)
            },
        );
        if let Err(error) = self.persist_state_change(state_before) {
            body.push_str(&format!("\n{error}"));
            outcome.exit_code = None;
        }
        let mut output = ToolOutput::new(body);
        if rewritten {
            output.rewritten = true;
        }
        if !self.read_only {
            for m in self.mods {
                m.on_tool_result(call, &mut output);
            }
        }
        output.body = self.session.secrets.redact(&output.body);
        self.session.append(Record::Bash {
            call_id: Some(call.id.clone()),
            command,
            output: output.body.clone(),
            exit_code: outcome.exit_code,
            truncated: outcome.truncated,
            // Spill paths carry their content address when one exists:
            // a later session re-reads through `blob:<sha256>` (wave D).
            spill: outcome.spill.as_ref().map(|p| {
                crate::tools::blob_reference_for(p).unwrap_or_else(|| p.display().to_string())
            }),
        });
        let is_error = Some(outcome.exit_code != Some(0));
        self.session.append_tool_result(
            Record::ToolResult {
                name: call.name.clone(),
                call_id: call.id.clone(),
                body: output.body.clone(),
                is_error,
            },
            is_error,
        );
        // The chip closes here because this is the funnel every bash
        // result passes through — inline, pumped, or fanned out.
        self.emit(Progress::ToolEnd {
            call_id: &call.id,
            summary: summarize_output(&output.body),
            output: &output.body,
        });
    }

    fn persist_state_change(&mut self, before: State) -> Result<(), String> {
        self.state.persist(self.session, before)
    }

    /// Refuse a write to a file the model has not read.
    ///
    /// A `sed -i` against an unseen file succeeds silently, and the damage only
    /// surfaces turns later at build time, when the cause is no longer obvious.
    /// Creating a new file is never blocked, so this only ever gets in the way
    /// of a genuinely blind overwrite.
    fn read_before_write_refusal(&self, call: &ToolCall) -> Option<String> {
        let targets = if matches!(call.name.as_str(), "edit" | "write") {
            if call.arg_raw("preview").as_deref() == Some("true") {
                return None;
            }
            vec![self.workspace.join(call.arg_str("path")?)]
        } else {
            let command = call.arg_str("command")?;
            verify::written_paths(&command, &tools::bash_cwd(call, self.workspace).ok()?)
        };
        // Kernel/device control writes are commands, not document replacement.
        // Shell policy still authorizes them; unrestricted or explicitly approved calls must not demand
        // a native text read of a write-only kernel interface.
        let control_access = (crate::sandbox::permission_profile_label() == "unrestricted"
            && crate::sandbox::policy() == crate::sandbox::Policy::Off)
            || call
                .arg_str("command")
                .is_some_and(|command| self.command_approvals(call).permits_exact(&command));
        let targets = targets
            .into_iter()
            .filter(|path| {
                !(call.name == "bash"
                    && control_access
                    && ["/proc", "/sys", "/dev"]
                        .iter()
                        .any(|root| path.starts_with(root)))
            })
            .collect::<Vec<_>>();
        let blocked = self.reads.blocked(&targets);
        if blocked.is_empty() {
            return None;
        }
        let names: Vec<String> = blocked.iter().map(|p| p.display().to_string()).collect();
        Some(format!(
            "refused: {} has not been read. Read it first (read, or rg with the path), \
             then retry. Overwriting a file you have not looked at is how changes get lost.",
            names.join(", ")
        ))
    }

    /// Execute one tool call, letting mods veto or rewrite the result.
    /// Shared hook gate: Some(verdict) when a hook is configured and
    /// read-only mode is off, None otherwise. Used by both bash's pumped
    /// path and the ordinary `run_tool` path so every tool call sees one
    /// identical gate.
    fn pre_tool_verdict(&self, call: &ToolCall) -> Option<crate::hooks_shell::Verdict> {
        if self.read_only {
            return None;
        }
        let hook = self.pre_tool_hook.as_ref()?;
        let call_json = serde_json::json!({
            "name": call.name,
            "arguments": serde_json::from_str::<serde_json::Value>(&call.arguments)
                .unwrap_or(serde_json::Value::Null),
        })
        .to_string();
        let matched = crate::hooks_shell::matches(hook, &call.name);
        let started = std::time::Instant::now();
        if matched && let Some(trace_id) = self.active_trace_id {
            crate::requests::diagnostic_phase(
                trace_id,
                "agent",
                "pre_tool_hook_begin",
                None,
                self.runtime_turn_hash.as_deref(),
            );
        }
        let verdict = crate::hooks_shell::run(hook, &call_json);
        if matched && let Some(trace_id) = self.active_trace_id {
            crate::requests::diagnostic_phase(
                trace_id,
                "agent",
                "pre_tool_hook_complete",
                Some(started.elapsed().as_micros()),
                self.runtime_turn_hash.as_deref(),
            );
        }
        Some(verdict)
    }

    fn run_tool(&mut self, call: &ToolCall) {
        self.emit_tool_start(call);
        let state_before = self.state.clone();

        // Pre-tool-use hook (wave E): fires before ANY tool execution —
        // built-ins and extension tools alike — outside read-only mode.
        // Its stdout can only block or pass; it never injects tool output.
        if let Some(verdict) = self.pre_tool_verdict(call) {
            match verdict {
                crate::hooks_shell::Verdict::Block(reason) => {
                    self.session.append(Record::Meta(format!(
                        "hook blocked {name}: {reason}",
                        name = call.name
                    )));
                    return self.finish_tool(
                        call,
                        tools::Outcome::err(format!("blocked by pre-tool-use hook: {reason}")),
                    );
                }
                crate::hooks_shell::Verdict::Halt(reason) => {
                    self.steer = Some(String::new());
                    self.session.append(Record::Meta(format!(
                        "hook halting turn at {name}: {reason}",
                        name = call.name
                    )));
                    self.session.append(Record::Meta(
                        "error: pre-tool-use hook cancelled the rest of the turn".into(),
                    ));
                    return self.finish_tool(
                        call,
                        tools::Outcome::err(format!(
                            "blocked by pre-tool-use hook (turn cancelled): {reason}"
                        )),
                    );
                }
                crate::hooks_shell::Verdict::Warn(warning) => {
                    self.session
                        .append(Record::Meta(format!("hook warning: {warning}")));
                }
                crate::hooks_shell::Verdict::Allow => {}
            }
        }

        // Mods may add tools and may block them; core built-ins are always
        // present but a mod can still refuse to run one.
        let known = crate::files::is_tool(&call.name)
            || call.name == "bash"
            || call.name == "state"
            || (call.name == "teammate" && crate::team::actor_context(&self.session.id).is_some())
            || crate::web_tools::is_tool(&call.name)
            || call.name == "web_secret_request"
            || call.name == "revoke_secret"
            || crate::desktop::is_tool(&call.name)
            || crate::browser_tools::is_tool(&call.name)
            || (self.checkpoint_tools
                && matches!(call.name.as_str(), "checkpoint" | "rewind" | "wait"))
            || self.extensions.has_tool(&call.name)
            || self
                .mods
                .iter()
                .any(|m| m.tools().iter().any(|(n, _, _)| *n == call.name));

        let mut outcome = tools::Outcome {
            body: String::new(),
            truncated: false,
            exit_code: None,
            spill: None,
        };

        if !known {
            let extra: Vec<String> = self
                .mods
                .iter()
                .flat_map(|m| m.tools())
                .map(|(n, _, _)| n)
                .collect();
            let mut avail = vec![
                "read".into(),
                "edit".into(),
                "write".into(),
                "display_image".into(),
                "view_image".into(),
                "bash".into(),
                "state".into(),
            ];
            avail.extend(extra);
            let suggestion = crate::tools::did_you_mean(
                &call.name,
                &avail.iter().map(String::as_str).collect::<Vec<_>>(),
            );
            outcome.body = format!(
                "error: no tool named `{}`.{suggestion} Available tools: {}.",
                call.name,
                avail.join(", ")
            );
        } else if let Err(denied) = self
            .extensions
            .authorize(&call.id, &call.name, &call.arguments)
        {
            outcome.body = format!("blocked by extension: {denied}");
        } else if let Some(denied) = self.mods.iter().find_map(|m| m.authorize(call).err()) {
            outcome.body = format!("blocked: {denied}");
        } else if call.name == "view_image" && !self.image_input {
            outcome = tools::Outcome::err("Image input is disabled for this model");
        } else if crate::files::is_tool(&call.name) {
            if let Some(refusal) = self.read_before_write_refusal(call) {
                return self.finish_tool(call, tools::Outcome::err(refusal));
            }
            outcome = crate::files::tool_cancellable_for_session(
                &self.reads.native_call(call, self.workspace),
                self.workspace,
                &std::sync::atomic::AtomicBool::new(false),
                Some(&self.session.path),
            );
            if outcome.exit_code == Some(0) {
                self.reads.observe_native(
                    call,
                    &outcome.body,
                    self.workspace,
                    self.tool_call_index,
                );
            }
        } else if call.name == "bash" {
            if let Some(refusal) = self.read_before_write_refusal(call) {
                self.emit(Progress::BlockedByGuard(&refusal));
                return self.finish_tool(call, tools::Outcome::err(refusal));
            }
            let r = tools::bash_owned_sensitive(
                call,
                self.workspace,
                &std::sync::atomic::AtomicBool::new(false),
                &self.command_approvals(call),
                Some(&self.session.id),
                self.session.secrets.has_redactors(),
            );

            // Verification happens in apply_bash_result, which every bash
            // result passes through.
            outcome = r;
        } else if crate::web_tools::is_tool(&call.name) {
            outcome = crate::web_tools::execute(call);
        } else if crate::desktop::is_tool(&call.name) {
            outcome = crate::desktop::execute_tool_for_session(
                call,
                self.workspace,
                Some(&self.session.path),
            );
        } else if crate::browser_tools::is_tool(&call.name) {
            outcome = crate::browser_tools::execute(call, self.workspace);
        } else if self.checkpoint_tools
            && matches!(call.name.as_str(), "checkpoint" | "rewind" | "wait")
        {
            // Model-invoked context tools run through their own module.
            // Wait polls the attention summary rather than the model:
            // the same bounded rows /attention shows, no second taxonomy.
            if call.name == "wait" {
                // Bounded one-shot summaries of the same rows /attention
                // renders: at most a handful, no transcript bodies.
                let rows = crate::attention::targets(self.session)
                    .into_iter()
                    .take(8)
                    .map(|v| {
                        v.get("kind")
                            .and_then(|k| k.as_str())
                            .unwrap_or("event")
                            .to_string()
                    })
                    .collect::<Vec<_>>();
                let mut poll = move || rows.first().cloned();
                outcome = crate::checkpoint_tools::run(call, self.session, &mut poll);
            } else {
                let mut noop = || None;
                outcome = crate::checkpoint_tools::run(call, self.session, &mut noop);
            }
        } else if call.name == "teammate" {
            outcome =
                crate::team::execute(&self.session.id, self.read_only, &call.arguments, &call.id);
        } else if call.name == "state" {
            let namespaces = ["guidance", "neuralnets", "capabilities", "items", "todo"]
                .iter()
                .filter(|key| call.arg_raw(key).is_some())
                .count();
            if namespaces > 1 {
                outcome = tools::Outcome::err("Use one state namespace per call");
            } else if let Some(raw) = call.arg_raw("guidance") {
                outcome = match serde_json::from_str(&raw)
                    .map_err(|e| e.to_string())
                    .and_then(|value| crate::guidance::request(&value))
                {
                    Ok(value) => tools::Outcome::ok(value.to_string()),
                    Err(error) => tools::Outcome::err(error),
                };
            } else if let Some(raw) = call.arg_raw("neuralnets") {
                let source = format!("session:{} tool:{}", self.session.id, call.id);
                outcome = match serde_json::from_str(&raw)
                    .map_err(|e| e.to_string())
                    .and_then(|value| {
                        crate::neuralnets::request(
                            self.workspace,
                            &value,
                            Some(&source),
                            self.read_only,
                        )
                    }) {
                    Ok(value) => tools::Outcome::ok(value.to_string()),
                    Err(error) => tools::Outcome::err(error),
                };
            } else if let Some(capabilities) = call.arg_raw("capabilities") {
                outcome = match serde_json::from_str(&capabilities)
                    .map_err(|e| e.to_string())
                    .and_then(|value| self.extensions.capabilities(&value))
                {
                    Ok(value) => tools::Outcome::ok(value.to_string()),
                    Err(error) => tools::Outcome::err(error),
                };
            } else {
                outcome = self.state.apply(call);
            }
        } else if self.extensions.has_tool(&call.name) {
            // The bridge lets an extension call tools on the host while it
            // runs — only `bash` and `state`, the model's own tools.
            //
            // The call runs under a scope the agent loop owns: the token is
            // tripped when the user steers mid-turn, so a slow extension
            // stops waiting instead of outliving the turn it belongs to.
            // The outcome is reported exactly — completed, cooperatively
            // cancelled, killed past its own stop — not flattened into a
            // generic error.
            let scope = crate::ext::CallScope::from_call(&call.id, self.turn_cancel.clone());
            let input_keys = self.input_keys;
            let out = with_tool_bridge(
                self.workspace,
                &mut *self.state,
                &call.id,
                &self.session.secrets,
                |bridge| {
                    if let Some(keys) = input_keys {
                        let mut host_input = crate::input::mcp_input_callback(keys);
                        self.extensions
                            .run_tool_with_input_scoped(
                                &scope,
                                &call.name,
                                &call.arguments,
                                bridge,
                                &mut host_input,
                            )
                            .describe(&call.name)
                    } else {
                        self.extensions
                            .run_tool_scoped(&scope, &call.name, &call.arguments, bridge)
                            .describe(&call.name)
                    }
                },
            );
            outcome.exit_code =
                (!(out.starts_with("error:") || out.starts_with("cancelled:"))).then_some(0);
            outcome.body = out;
        } else {
            // A tool was declared but nothing answered: report that honestly
            // rather than returning a silent empty success.
            outcome.body = format!("error: `{}` did not return a result", call.name);
        }

        let mut body = outcome.body;
        body = self.session.secrets.redact(&body);
        let rewritten = with_tool_bridge(
            self.workspace,
            &mut *self.state,
            &call.id,
            &self.session.secrets,
            |bridge| {
                self.extensions
                    .rewrite_tool_result(&call.id, &call.name, &mut body, bridge)
            },
        );
        // A clear is a mutation too. Persist before acknowledging it, and
        // roll back the in-memory notes if the durable append fails.
        if let Err(error) = self.persist_state_change(state_before) {
            body = error;
            outcome.exit_code = None;
        }
        self.finish_tool(
            call,
            tools::Outcome {
                body,
                truncated: outcome.truncated,
                exit_code: outcome.exit_code,
                spill: outcome.spill,
            },
        );
        // Durable entries the extension queued while running (or
        // authorizing, or rewriting) this call land after its
        // result, in causal order.
        for (kind, data) in self.extensions.drain_custom() {
            self.session.append(Record::Custom { kind, data });
        }
        let _ = rewritten;
    }

    /// Record a tool result and notify mods. The single path every tool
    /// outcome takes, including the ones blocked by a guard.
    fn finish_tool(&mut self, call: &ToolCall, outcome: tools::Outcome) {
        // Checklist cleanup is scoped to a persisted transition in State::persist_with.
        // Other successful tools must never stop fresh delegation.
        let outcome = tools::Outcome {
            body: self.session.secrets.redact(&outcome.body),
            ..outcome
        };
        let duration_ms = self
            .tool_starts
            .remove(&call.id)
            .map(|started| started.elapsed().as_millis());
        crate::requests::log_tool_call(
            &self.session.path,
            &self.session.id,
            self.workspace,
            call,
            &outcome,
            duration_ms,
            self.worker_tool_environments.remove(&call.id),
        );
        if call.name.starts_with("glass.browser.")
            && outcome.exit_code == Some(0)
            && let Ok(result) = serde_json::from_str::<serde_json::Value>(&outcome.body)
            && let Some(backend) = result.get("backend").and_then(serde_json::Value::as_str)
            && matches!(backend, "native" | "chromium")
        {
            self.browser_backend = Some(backend.to_owned());
        }
        if outcome.exit_code.is_none() {
            let backend = if matches!(call.name.as_str(), "web_search" | "web_fetch") {
                Some("core")
            } else {
                self.browser_backend.as_deref()
            };
            crate::session_diagnostics::record_tool_failure(
                self.workspace,
                &self.session.id,
                &call.id,
                &call.name,
                backend,
                &outcome.body,
                self.active_tool_catalog.as_ref(),
            );
        }
        self.approved_calls.remove(&call.id);
        if let Some(live) = self.live.as_mut() {
            live.tool_done();
        }
        let mut output = ToolOutput::new(outcome.body);
        if !self.read_only {
            for m in self.mods {
                m.on_tool_result(call, &mut output);
            }
        }
        output.body = self.session.secrets.redact(&output.body);

        self.emit(Progress::ToolEnd {
            call_id: &call.id,
            summary: summarize_output(&output.body),
            output: &output.body,
        });

        let display_bash = if call.name == "bash" {
            Some((
                call.arg_str("command").unwrap_or_default(),
                output.body.clone(),
            ))
        } else {
            None
        };

        // Log before the result so the transcript reads in causal order.
        if let Some((cmd, shown)) = display_bash {
            self.session.append(Record::Bash {
                call_id: Some(call.id.clone()),
                command: cmd,
                output: shown,
                exit_code: outcome.exit_code,
                truncated: outcome.truncated,
                spill: outcome.spill.as_ref().map(|p| {
                    crate::tools::blob_reference_for(p).unwrap_or_else(|| p.display().to_string())
                }),
            });
        }
        let is_error = Some(outcome.exit_code != Some(0));
        self.session.append_tool_result(
            Record::ToolResult {
                name: call.name.clone(),
                call_id: call.id.clone(),
                body: output.body,
                is_error,
            },
            is_error,
        );
        if !self.read_only
            && let Some(reminder) =
                crate::guidance::progress_reminder(&self.session.records, &self.state.todo)
        {
            self.session.append(Record::System(reminder.into()));
        }
    }

    /// The system prompt to send with a request.
    ///
    /// The last compaction's checkpoint when there is one, else the
    /// freshly assembled prompt. Within a session the two are
    /// identical — the prompt's inputs are fixed at construction —
    /// so the checkpoint only changes behaviour when a session is
    /// resumed after its prompt config changed: the compacted
    /// history keeps the prompt it was made under, until the next
    /// compaction re-captures the current one.
    fn effective_system(&self) -> String {
        let system = if self.hosted.is_some() || self.read_only {
            self.system_prompt()
        } else {
            let system = latest_system_checkpoint(&self.session.history_records())
                .unwrap_or_else(|| self.system_prompt());
            crate::permissions::model_context(
                crate::guidance::teammate_context(
                    crate::guidance::model_context(crate::neuralnets::refresh_context(
                        system,
                        self.project_instructions.as_deref(),
                    )),
                    crate::team::enabled(&self.session.id),
                ),
                self.input_keys.is_some() || self.human.is_some(),
            )
        };
        let mut system = self.refresh_desktop_context(system);
        system.push_str(&self.client_context);
        system
    }

    /// Desktop availability is owned by Connect and can change while a Core
    /// session stays open. Refresh this short prompt suffix alongside the
    /// request-local schemas instead of freezing it into a session checkpoint.
    fn refresh_desktop_context(&self, system: String) -> String {
        let base = system
            .split(DESKTOP_CONTEXT_MARKER)
            .next()
            .unwrap_or(&system)
            .split(crate::components::CONTEXT_MARKER)
            .next()
            .unwrap_or(&system)
            .to_owned();
        if self.hosted.is_some() {
            return base;
        }

        let status = if crate::desktop::service_running() {
            crate::desktop::Desktop::agent_status().ok()
        } else {
            None
        };
        let context = connect_desktop_context(status.as_ref(), self.read_only, self.workspace);
        format!("{base}{DESKTOP_CONTEXT_MARKER}\n{context}")
    }

    /// Assemble the system prompt: base, then mod contributions, then skills.
    fn system_prompt(&self) -> String {
        if self.read_only {
            let preferences = if self.base_prompt == crate::config::BASE_SYSTEM_PROMPT
                || self.base_prompt == crate::inspect::PROMPT
            {
                ""
            } else {
                self.base_prompt.as_str()
            };
            return format!(
                "{}\nUser preferences (planning tools remain read-only): {}\n{}",
                crate::inspect::PROMPT,
                preferences,
                self.project_instructions.as_deref().unwrap_or("")
            );
        }
        let mut p = self.base_prompt.clone();
        p.push_str("\nSlow builds/installs/tests: use bash {command:...,job:{action:\"start\"}} once. The host registers a completion notification automatically. Finish your turn after starting; never sleep, wait or repeatedly poll. On notification continue only the assigned task, inspect the bounded result, and stop if complete. Use job watch with notify:false to disable a notification. Do not restart successful commands. For unfamiliar capabilities, use offered discovery tools before claiming a tool is missing.\n");
        let model = self.provider.model().to_string();
        let ctx = TurnContext {
            messages: &[],
            model: &model,
            turn_index: 0,
        };
        for m in self.mods {
            if let Some(extra) = m.system_prompt(&ctx) {
                p.push_str("\n\n");
                p.push_str(&extra);
            }
        }
        // Extension prompt text is fetched once per session, not per request:
        // it is static config in practice and a pipe round-trip per turn would
        // be pure latency.
        let ext_prompt = self.ext_prompt.clone();
        if !ext_prompt.is_empty() {
            p.push_str(&ext_prompt);
        }
        if let Some(c) = &self.project_instructions {
            p.push_str(c);
        }
        if let Some(c) = &self.catalogue {
            p.push_str("\n\n");
            p.push_str(c);
        }
        p
    }

    /// Compact when the conversation approaches the window limit.
    fn ensure_context_fits(&mut self, messages: &[Message]) -> Result<(), provider::Error> {
        let pressure = provider::pressure(self.provider, messages);
        if pressure < compact::COMPACT_AT {
            return Ok(());
        }

        match compact::plan(&self.session.records, self.state, pressure) {
            compact::Action::None => Ok(()),
            compact::Action::Dropped { kept, dropped } => {
                let rebuilt = compact::rebuild(&self.session.records, self.state);
                self.session.records = rebuilt;
                self.emit(Progress::Compacted { kept, dropped });
                let system = self.system_prompt();
                self.session.append(Record::Compacted {
                    kept,
                    dropped,
                    summary: None,
                    tail_start: 0,
                    system: Some(system),
                });
                Ok(())
            }
            compact::Action::NeedsSummary { prompt } => {
                if let Err(error) = self.summarize(&prompt) {
                    compact::fallback(self.session, self.state, &error.to_string())
                        .map_err(provider::Error::Config)?;
                }
                Ok(())
            }
        }
    }

    /// Free context after a provider refused the request as too large.
    ///
    /// Deterministic only: evict oversized tool results anywhere in the
    /// conversation and drop the middle if there is one. Returns whether
    /// anything changed, because a recovery that freed nothing must report
    /// the original error rather than looping.
    fn force_compact(&mut self) -> bool {
        let evicted =
            compact::evict_oversized(&mut self.session.records, compact::SUMMARY_RECORD_CAP);
        let mut changed = evicted > 0;
        if let compact::Action::Dropped { kept, dropped } =
            compact::plan(&self.session.records, self.state, 1.0)
        {
            self.session.records = compact::rebuild(&self.session.records, self.state);
            let system = self.system_prompt();
            self.session.append(Record::Compacted {
                kept,
                dropped,
                summary: None,
                tail_start: 0,
                system: Some(system),
            });
            self.emit(Progress::Compacted { kept, dropped });
            changed = true;
        } else if evicted > 0 {
            // No structural drop happened, so record the eviction as a meta
            // note rather than a compaction epoch: replay must not treat the
            // conversation as truncated when the records are still here.
            self.session.append(Record::Meta(format!(
                "context recovery: {evicted} oversized tool results evicted"
            )));
            self.emit(Progress::Compacted {
                kept: self.session.records.len(),
                dropped: evicted,
            });
        }
        if provider::pressure(
            self.provider,
            &self.session.messages_with_images(self.image_input),
        ) >= compact::COMPACT_AT
        {
            changed |= compact::fallback(self.session, self.state, "context overflow").is_ok();
        }
        changed
    }

    /// Count a tier-2 failure; announce it when the breaker opens.
    fn note_summary_failure(&mut self) {
        if self.breaker.record_failure() {
            self.session.append(Record::Meta(
                "compaction: model summarization paused after 3 consecutive failures; \
                 deterministic compaction continues for this session"
                    .into(),
            ));
        }
    }

    /// Tier two: spend an API call to summarize the transcript.
    fn summarize(&mut self, prompt: &str) -> Result<(), provider::Error> {
        // Safety net first: shrinking oversized tool results often frees enough
        // room to skip the paid summarization entirely.
        let pressure = provider::pressure(self.provider, &compact::project(&self.session.records));
        let shrunk = compact::shrink_tool_results(&mut self.session.records, pressure);
        if shrunk > 0 {
            self.emit(Progress::Compacted {
                kept: self.session.records.len(),
                dropped: shrunk,
            });
            let system = self.system_prompt();
            self.session.append(Record::Compacted {
                kept: self.session.records.len(),
                dropped: 0,
                summary: Some(format!("{shrunk} tool outputs shrunk")),
                tail_start: 0,
                system: Some(system),
            });
            let after = provider::pressure(self.provider, &compact::project(&self.session.records));
            if after < compact::COMPACT_AT {
                return Ok(());
            }
        }

        // Paid summarization is off for this session after repeated failures;
        // the deterministic passes above still ran, and they are free.
        if self.breaker.is_open() {
            return Err(provider::Error::Transport(
                "model compaction is paused after repeated failures".into(),
            ));
        }

        // Ask for a summary using a bare request with no tools, so the model
        // cannot start calling tools during what should be a read-only turn.
        let tools: Vec<(String, String, String)> = Vec::new();
        let model = self.provider.model().to_string();
        let req = Request {
            model: &model,
            system: "You write precise technical summaries. Follow the instructions exactly.",
            messages: &[Message::User(compact::fit_summary_prompt(
                self.provider,
                prompt,
            ))],
            tools: &tools,
            max_tokens: compact::summary_output_limit(self.provider),
            reasoning: Some(0),
        };

        let manifest = format!(
            "Compaction summary request\n{}",
            crate::context_audit::capture(&req, None, "", false)
        );
        crate::context_audit::save(self.session, &manifest)
            .map_err(|e| provider::Error::Config(format!("cannot record summary context: {e}")))?;

        let mut trace = crate::requests::Trace::compaction(self.session, &req);
        let stream = match provider::stream_with_retry(
            self.provider,
            &req,
            provider::RETRY_ATTEMPTS,
            &provider::RETRY_DELAYS,
            |_, _, _| {},
        ) {
            Ok(stream) => stream,
            Err(e) => {
                self.note_summary_failure();
                return Err(e);
            }
        };
        let mut summary = String::new();
        for ev in stream {
            trace.event(&ev);
            match ev {
                Event::Text(t) => summary.push_str(&t),
                Event::Error(e) => {
                    self.note_summary_failure();
                    return Err(provider::Error::Transport(e));
                }
                Event::Done => break,
                _ => {}
            }
        }
        let summary = summary.trim().to_string();
        if summary.is_empty() {
            // Leave the conversation alone rather than destroying context on a
            // failed summarization.
            self.note_summary_failure();
            return Err(provider::Error::Transport(
                "provider returned an empty compaction summary".into(),
            ));
        }
        self.breaker.record_success();

        let before = self.session.records.len();
        // The surviving tail is the last KEEP_RECENT records; replay needs the
        // index to rebuild this projection instead of reverting to raw history.
        let tail_start = self.session.log_len().saturating_sub(compact::KEEP_RECENT);
        self.session.records = compact::apply_summary(&self.session.records, &summary);
        let kept = self.session.records.len();
        let system = self.system_prompt();
        self.session.append(Record::Compacted {
            kept,
            dropped: before.saturating_sub(kept),
            tail_start,
            summary: Some(summary),
            system: Some(system),
        });
        Ok(())
    }
}

/// Replace tool identifiers rejected by common provider APIs with stable,
/// request-local wire names. The agent restores the original identifier before
/// validation, logging, or execution, so host tool namespaces remain intact.
fn provider_tool_aliases(
    tools: &mut [(String, String, String)],
) -> std::collections::HashMap<String, String> {
    let mut occupied = tools
        .iter()
        .map(|(name, _, _)| name.clone())
        .collect::<std::collections::HashSet<_>>();
    let mut aliases = std::collections::HashMap::new();
    for (name, description, _) in tools {
        if name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            continue;
        }
        let original = name.clone();
        // A readable alias keeps the route legible to the model and anything
        // that shows the name; a stable hash only breaks collisions or length
        // limits without degrading the name to an opaque number.
        let readable = original
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        let alias =
            if !readable.is_empty() && readable.len() <= 64 && occupied.insert(readable.clone()) {
                readable
            } else {
                // Collisions and overlong names still carry the route in a
                // readable form. A short stable hash disambiguates them without
                // ever degrading the catalogue to opaque numbered tool names.
                let mut hash = 0xcbf2_9ce4_8422_2325_u64;
                for byte in original.as_bytes() {
                    hash ^= u64::from(*byte);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
                let suffix = format!("_{hash:08x}");
                let base_len = 64usize.saturating_sub(suffix.len());
                let mut base = readable.chars().take(base_len).collect::<String>();
                if base.is_empty() {
                    base.push_str("glass_route");
                }
                let mut candidate = format!("{base}{suffix}");
                let mut collision = 0_u64;
                while !occupied.insert(candidate.clone()) {
                    collision = collision.saturating_add(1);
                    let suffix = format!("_{hash:08x}_{collision:x}");
                    let base_len = 64usize.saturating_sub(suffix.len());
                    let base = readable.chars().take(base_len).collect::<String>();
                    candidate = format!("{base}{suffix}");
                }
                candidate
            };
        *name = alias.clone();
        // Provider wire names must use the restricted identifier alphabet,
        // but removing the canonical name from the advertised catalogue made
        // hosted tools difficult for models to discover. Preserve the actual
        // route in the human-readable description; returned aliases are still
        // restored before host validation and dispatch.
        *description = format!(
            "Glass route: {original}. Invoke this using the advertised tool name. {description}"
        );
        aliases.insert(alias, original);
    }
    aliases
}

const DESKTOP_CONTEXT_MARKER: &str = "\n\n[Connect desktop capability]";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopToolState {
    Unavailable,
    Manager,
    SessionUnavailable,
    WorkspaceMismatch,
    Active,
}

fn desktop_tool_state(workspace: &Path) -> DesktopToolState {
    if !crate::desktop::service_running() {
        return desktop_tool_state_from_status(None, workspace);
    }
    desktop_tool_state_from_status(Some(crate::desktop::Desktop::agent_status()), workspace)
}

fn desktop_tool_state_from_status(
    status: Option<Result<serde_json::Value, String>>,
    workspace: &Path,
) -> DesktopToolState {
    match status {
        Some(Ok(status)) if !desktop_status_matches_workspace(&status, workspace) => {
            DesktopToolState::WorkspaceMismatch
        }
        Some(Ok(status))
            if status
                .get("sessionId")
                .is_some_and(serde_json::Value::is_null) =>
        {
            DesktopToolState::Manager
        }
        Some(Ok(status))
            if status
                .get("sessionId")
                .is_some_and(serde_json::Value::is_string) =>
        {
            if status["available"].as_bool() == Some(true) {
                DesktopToolState::Active
            } else {
                DesktopToolState::SessionUnavailable
            }
        }
        _ => DesktopToolState::Unavailable,
    }
}

fn desktop_status_matches_workspace(status: &serde_json::Value, workspace: &Path) -> bool {
    let Some(status_workspace) = status["workspaceRoot"].as_str() else {
        return false;
    };
    workspace.canonicalize().ok().is_some_and(|expected| {
        Path::new(status_workspace)
            .canonicalize()
            .is_ok_and(|actual| expected.starts_with(actual))
    })
}

fn desktop_schemas_for_state(
    state: DesktopToolState,
    read_only: bool,
) -> Vec<(String, String, String)> {
    match state {
        DesktopToolState::Unavailable => Vec::new(),
        DesktopToolState::WorkspaceMismatch => {
            crate::provider::desktop_tool_schemas(false)[..1].to_vec()
        }
        DesktopToolState::Manager
        | DesktopToolState::Active
        | DesktopToolState::SessionUnavailable => crate::provider::desktop_tool_schemas(!read_only),
    }
}

fn connect_desktop_context(
    status: Option<&serde_json::Value>,
    read_only: bool,
    workspace: &Path,
) -> String {
    if status.is_some_and(|status| !desktop_status_matches_workspace(status, workspace)) {
        return "The managed desktop belongs to a different or unavailable workspace. Only `desktop_status` is available; no desktop actions are offered across workspace roots.".into();
    }
    let state = match status {
        None => "No managed desktop tools are attached to this session. Browser-only work can use the native `glass-browser` tools. Do not claim desktop control until the desktop tools are listed, and never bypass the manager with DISPLAY/XAUTHORITY shell commands.".to_string(),
        Some(status) => {
            let session_id = status["sessionId"].as_str();
            let lease = status["lease"].as_str().unwrap_or("unknown");
            let fresh = status["available"].as_bool().unwrap_or(false);
            match session_id {
                Some(session_id) => {
                    let tool_names = if read_only {
                        "`desktop_status`, `desktop_screenshot`, `desktop_observe`"
                    } else {
                        "`desktop_status`, `desktop_screenshot`, `desktop_observe`, `desktop_act`, `desktop_input`, `desktop_launch_app`, `desktop_clipboard`, `desktop_windows`, `desktop_files`, `desktop_wait`, `desktop_record`"
                    };
                    let session_id: String = session_id
                        .chars()
                        .take(64)
                        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
                        .collect();
                    let frame = if fresh { "fresh" } else { "stale or unavailable" };
                    let recovery = if fresh { "" } else { " Screenshot calls validate frame freshness; actions validate the session and input lease. Call desktop_screenshot for a current frame before acting; capture recovery is automatic. Do not bypass the manager with DISPLAY/XAUTHORITY shell commands." };
                    format!("Managed session `{session_id}` is present; its latest frame is {frame}; the current input control lease is `{lease}`. Available tools this request: {tool_names}.{recovery}")
                }
                None => {
                    "The desktop manager is attached, but no managed desktop session is active yet. Desktop tools remain listed so a session started during this turn can be used. Call `desktop_status` first; screenshot, observation, and input require an active managed session. Do not launch a replacement display or bypass the manager with DISPLAY/XAUTHORITY shell commands.".to_owned()
                }
            }
        }
    };
    let input = if read_only {
        "Plan/read-only mode offers no desktop input tool."
    } else {
        "Pass the latest `desktop_status.sessionId` to screenshot, observe, input, act, and launch calls. Use `desktop_act` for revision-bound accessible targets; stale IDs are rejected. `desktop_launch_app` lists exact desktopEntryIds before launching, or accepts one command line in its command field when arguments are needed. `desktop_input` and `desktop_launch_app` require the agent lease; when another lease holds control, continue with observation or work that does not need input."
    };
    format!(
        "The managed desktop provides OS-level computer use on the host workspace, shared with the human, standalone GC, and Glass resident agents. The reusable workspace uses persistent GNOME. Check the tools on this request and call `desktop_status` before describing availability; do not infer that desktop control is absent from the presence of browser tools. {state} {input} Routing: a web page belongs in the `browser_*` tools; use the desktop only when the user explicitly asked for the desktop or when sign-in, a payment, or another human handoff genuinely needs the shared screen. Never bypass the manager with DISPLAY/XAUTHORITY shell commands in any situation: bash kills its background children when the command exits, so an app launched through bash dies immediately, and direct X access outside the manager is ungoverned. When available, `desktop_observe` returns a bounded tree with revision-bound targets and `desktop_screenshot` inlines the frame. The desktop never attaches to the host login session."
    )
}

fn run_read_only_tool(
    call: &ToolCall,
    workspace: &Path,
    run_desktop: impl FnOnce(&ToolCall, &Path) -> tools::Outcome,
) -> tools::Outcome {
    match call.name.as_str() {
        "inspect" => crate::inspect::run(call, workspace),
        "desktop_status" | "desktop_screenshot" | "desktop_observe" => run_desktop(call, workspace),
        _ => tools::Outcome::err(
            "Read-only capability boundary: bash and arbitrary execution are unavailable. Use inspect actions list/read/search/git_status/system; use only advertised desktop observation tools if a desktop exists. Do not start a desktop or request write permission for basic inspection",
        ),
    }
}

fn latest_system_checkpoint(records: &[Record]) -> Option<String> {
    records
        .iter()
        .rev()
        .find_map(|record| match record {
            Record::Compacted { system, .. } => Some(system.clone()),
            _ => None,
        })
        .flatten()
}

#[cfg(test)]
mod warm_integration {
    use super::*;
    use crate::ext::Registry;
    use crate::provider::Error;
    use crate::warmer::{ProviderFactory, Warmer};
    use glass_mod_api::Message;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn bounded_provider_stream_send_resumes_after_drain_and_exits_on_cancel() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.try_send(StreamUpdate::Pricing("occupied".into(), None))
            .unwrap();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let producer_cancel = cancelled.clone();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            let delivered = send_stream_update(
                &tx,
                &producer_cancel,
                StreamUpdate::Event(Event::Text("queued".into())),
                0,
                None,
            );
            sent_tx.send(delivered).unwrap();
        });

        assert!(
            sent_rx
                .recv_timeout(std::time::Duration::from_millis(30))
                .is_err(),
            "a full bounded queue must apply backpressure"
        );
        assert!(matches!(rx.recv().unwrap(), StreamUpdate::Pricing(_, _)));
        assert_eq!(
            sent_rx.recv_timeout(std::time::Duration::from_secs(1)),
            Ok(true),
            "the queued update must arrive when the consumer drains"
        );
        assert!(
            matches!(rx.recv().unwrap(), StreamUpdate::Event(Event::Text(text)) if text == "queued")
        );
        producer.join().unwrap();

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.try_send(StreamUpdate::Pricing("occupied".into(), None))
            .unwrap();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let producer_cancel = cancelled.clone();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            let delivered = send_stream_update(
                &tx,
                &producer_cancel,
                StreamUpdate::Event(Event::Text("private".into())),
                0,
                None,
            );
            sent_tx.send(delivered).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        cancelled.store(true, Ordering::Release);
        assert_eq!(
            sent_rx.recv_timeout(std::time::Duration::from_secs(1)),
            Ok(false),
            "cancellation must release the producer even with a full queue"
        );
        producer.join().unwrap();
        assert!(matches!(rx.recv().unwrap(), StreamUpdate::Pricing(_, _)));
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn provider_tool_aliases_keep_host_namespaces_round_trippable() {
        let mut tools = vec![
            ("bash".into(), "shell".into(), "{}".into()),
            (
                "glass_tool_0".into(),
                "reserved native name".into(),
                "{}".into(),
            ),
            (
                "glass.workspace.list".into(),
                "List workspace".into(),
                "{}".into(),
            ),
        ];

        let aliases = provider_tool_aliases(&mut tools);

        assert_eq!(tools[0].0, "bash");
        assert_eq!(tools[1].0, "glass_tool_0");
        assert_eq!(tools[2].0, "glass_workspace_list");
        assert_eq!(
            aliases.get("glass_workspace_list").map(String::as_str),
            Some("glass.workspace.list")
        );
        assert!(tools.iter().all(|(name, _, _)| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }));
        assert!(tools[2].1.starts_with(
            "Glass route: glass.workspace.list. Invoke this using the advertised tool name."
        ));
    }

    #[test]
    fn provider_schema_rejection_writes_private_diagnostic_with_actual_catalog_fingerprint() {
        struct InvalidSchemaProvider {
            calls: std::sync::Mutex<Vec<Vec<(String, String, String)>>>,
        }
        impl Provider for InvalidSchemaProvider {
            fn id(&self) -> &str {
                "diagnostic-provider-fixture"
            }
            fn stream(
                &self,
                request: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                let attempt = {
                    let mut calls = self.calls.lock().unwrap();
                    calls.push(request.tools.to_vec());
                    calls.len() - 1
                };
                if attempt == 0 {
                    let (wire_name, _, _) = request
                        .tools
                        .iter()
                        .find(|(_, description, _)| {
                            description.starts_with("Glass route: glass.browser.start.")
                        })
                        .expect("provider request advertises the browser start route");
                    Ok(Box::new(
                        vec![
                            Event::ToolCall {
                                id: "call-diagnostics".into(),
                                name: wire_name.clone(),
                                arguments: r#"{"headed":"enabled"}"#.into(),
                            },
                            Event::Done,
                        ]
                        .into_iter(),
                    ))
                } else {
                    Ok(Box::new(
                        vec![Event::Text("finished".into()), Event::Done].into_iter(),
                    ))
                }
            }
            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let root = std::env::temp_dir().join(format!(
            "gc-tool-diagnostics-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let schema = r#"{"type":"object","properties":{"headed":{"type":"boolean"}}}"#;
        let provider = InvalidSchemaProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let mut session = Session::create(&root).unwrap();
        session.append(Record::User("open the local page".into()));
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &root,
        )
        .with_mixed_host_tools(
            vec![(
                "glass.browser.start".into(),
                "Start the Glass browser".into(),
                schema.into(),
            )],
            Box::new(|_, _, _| panic!("rejected schema must not reach host dispatch")),
        );
        let (_, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(stop, Stop::Finished);
        drop(agent);
        let path = root.join(".glass/diagnostics.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("enabled"));
        assert!(!text.contains("arguments"));
        let record: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(record["toolName"], "glass.browser.start");
        assert_eq!(record["errorClass"], "tool_validation");
        assert_eq!(record["status"], "error");
        let calls = provider.calls.lock().unwrap();
        assert!(
            calls.len() >= 2,
            "schema repair retries; a last-call length must not be the catalog oracle"
        );
        let rejected = &calls[0];
        // shortcut: this fixture's retry advertises the same tools, so count equality cannot separate the calls; recompute the fingerprint from call 0.
        let mut expected_entries = Vec::new();
        for (wire, description, tool_schema) in rejected {
            let route = description
                .strip_prefix("Glass route: ")
                .and_then(|rest| rest.split_once(". Invoke"))
                .map(|(route, _)| route)
                .unwrap_or(wire);
            expected_entries.push(serde_json::json!({
                "wireName": wire,
                "routeName": route,
                "schemaSha256": crate::hashing::sha256(tool_schema.as_bytes()),
            }));
        }
        let expected_digest =
            crate::hashing::sha256(&serde_json::to_vec(&expected_entries).unwrap());
        assert_eq!(
            record["toolCatalog"]["count"].as_u64().unwrap(),
            rejected.len() as u64
        );
        assert_eq!(
            record["toolCatalog"]["entries"].as_array().unwrap(),
            &expected_entries
        );
        assert_eq!(
            record["toolCatalog"]["sha256"].as_str(),
            Some(expected_digest.as_str())
        );
        let offered = record["toolCatalog"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["routeName"] == "glass.browser.start")
            .expect("the exact route schema fingerprint is retained");
        assert_eq!(offered["wireName"].as_str(), Some("glass_browser_start"));
        assert_eq!(
            offered["schemaSha256"],
            crate::hashing::sha256(schema.as_bytes())
        );
        assert_eq!(record["sessionHash"].as_str().unwrap().len(), 64);
        assert_eq!(record["correlationHash"].as_str().unwrap().len(), 64);
        drop(session);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mixed_host_provider_alias_is_restored_before_execution() {
        struct ProviderSpy {
            request_tools: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
            request_descriptions: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
            requests: AtomicU64,
        }
        impl Provider for ProviderSpy {
            fn id(&self) -> &str {
                "mixed-alias-spy"
            }
            fn stream(
                &self,
                request: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                let names = request
                    .tools
                    .iter()
                    .map(|(name, _, _)| name.clone())
                    .collect::<Vec<_>>();
                self.request_tools.lock().unwrap().push(names.clone());
                self.request_descriptions.lock().unwrap().push(
                    request
                        .tools
                        .iter()
                        .map(|(_, description, _)| description.clone())
                        .collect(),
                );
                let event = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
                    let alias = names
                        .iter()
                        .find(|name| name.as_str() == "glass_browser_observe")
                        .expect("provider request includes a host alias")
                        .clone();
                    Event::ToolCall {
                        id: "host-call".into(),
                        name: alias,
                        arguments: "{}".into(),
                    }
                } else {
                    Event::Text("finished".into())
                };
                Ok(Box::new(vec![event, Event::Done].into_iter()))
            }
            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let dir = std::env::temp_dir().join(format!("gc-mixed-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let provider = ProviderSpy {
            request_tools: Arc::new(std::sync::Mutex::new(Vec::new())),
            request_descriptions: Arc::new(std::sync::Mutex::new(Vec::new())),
            requests: AtomicU64::new(0),
        };
        let host_calls = Arc::new(AtomicU64::new(0));
        let observed = host_calls.clone();
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("inspect the workspace".into()));
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_mixed_host_tools(
            vec![
                (
                    "glass.browser.observe".into(),
                    "Observe the current Glass native browser page".into(),
                    r#"{"type":"object"}"#.into(),
                ),
                (
                    "glass.workspace.list".into(),
                    "List Glass workspaces".into(),
                    r#"{"type":"object"}"#.into(),
                ),
            ],
            Box::new(move |call, _, _| {
                assert_eq!(call.name, "glass.browser.observe");
                observed.fetch_add(1, Ordering::SeqCst);
                HostToolOutcome::plain(tools::Outcome::ok("native page observed".into()))
            }),
        );

        let (_, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(stop, Stop::Finished);
        assert_eq!(host_calls.load(Ordering::SeqCst), 1);
        let requests = provider.request_tools.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|names| names.contains(&"glass_browser_observe".into()))
        );
        assert!(
            requests
                .iter()
                .all(|names| names.contains(&"web_search".into()))
        );
        assert!(
            requests
                .iter()
                .all(|names| names.contains(&"web_fetch".into()))
        );
        drop(requests);
        let descriptions = provider.request_descriptions.lock().unwrap();
        assert!(descriptions.iter().all(|descriptions| {
            descriptions
                .iter()
                .any(|description| description.starts_with("Glass route: glass.browser.observe."))
                && descriptions.iter().any(|description| {
                    description.starts_with("Glass route: glass.workspace.list.")
                })
        }));
        drop(descriptions);
        drop(agent);
        assert!(session.history_records().iter().any(|record| matches!(
            record,
            Record::ToolCall { name, .. } if name == "glass.browser.observe"
        )));
        drop(session);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn latest_checkpoint_including_none_is_authoritative() {
        let checkpoint = |system| Record::Compacted {
            kept: 0,
            dropped: 0,
            summary: None,
            tail_start: 0,
            system,
        };
        assert_eq!(
            latest_system_checkpoint(&[checkpoint(Some("old".into()))]),
            Some("old".into())
        );
        assert_eq!(
            latest_system_checkpoint(&[checkpoint(Some("old".into())), checkpoint(None)]),
            None
        );
        assert_eq!(
            latest_system_checkpoint(&[
                checkpoint(Some("saved".into())),
                Record::Assistant("tail".into())
            ]),
            Some("saved".into())
        );
    }

    /// Does nothing with input. A named function rather
    /// than a closure so it is generic over the borrow
    /// lifetime, which `run_turn` requires.
    fn no_pump(_: &mut Option<String>) {}

    /// A provider that answers immediately and asks for no
    /// tools, so a turn finishes in one round.
    struct MockTurnProvider;

    #[test]
    fn connect_desktop_context_reports_request_local_tools_session_and_lease() {
        let workspace = std::env::current_dir().unwrap();
        let status = serde_json::json!({
            "available": true,
            "sessionId": "desktop-session-1",
            "lease": "human",
            "frameAgeMs": 12,
            "workspaceRoot": workspace
        });
        let writable = connect_desktop_context(Some(&status), false, &workspace);
        assert!(writable.contains("desktop-session-1"));
        assert!(writable.contains("OS-level computer use"));
        assert!(writable.contains("persistent GNOME"));
        assert!(writable.contains("input control lease is `human`"));
        assert!(writable.contains("`desktop_status`, `desktop_screenshot`, `desktop_observe`, `desktop_act`, `desktop_input`, `desktop_launch_app`"));
        assert!(writable.contains("revision-bound accessible targets"));
        assert!(
            writable.contains(
                "accepts one command line in its command field when arguments are needed"
            )
        );
        assert!(
            writable.contains(
                "when another lease holds control, continue with observation or work that does not need input"
            )
        );

        let readonly = connect_desktop_context(Some(&status), true, &workspace);
        assert!(readonly.contains("`desktop_status`, `desktop_screenshot`, `desktop_observe`"));
        assert!(!readonly.contains("`desktop_input`"));
        assert!(!readonly.contains("`desktop_act`"));
        assert!(!readonly.contains("`desktop_launch_app`"));
        assert!(readonly.contains("Plan/read-only mode offers no desktop input tool."));
    }

    #[test]
    fn connect_desktop_context_does_not_claim_a_session_when_none_is_active() {
        let workspace = std::env::current_dir().unwrap();
        let status = serde_json::json!({
            "available": false,
            "sessionId": null,
            "lease": "agent",
            "workspaceRoot": workspace
        });
        let context = connect_desktop_context(Some(&status), false, &workspace);
        assert!(context.contains("no managed desktop session is active"));
        assert!(context.contains("Desktop tools remain listed"));
    }

    #[test]
    fn desktop_tool_discovery_keeps_session_tools_during_capture_recovery() {
        let workspace = std::env::current_dir().unwrap();
        let active = serde_json::json!({
            "workspaceRoot": workspace,
            "sessionId": "desktop-1",
            "available": true
        });
        assert_eq!(
            desktop_tool_state_from_status(Some(Ok(active.clone())), &workspace),
            DesktopToolState::Active
        );
        assert_eq!(
            desktop_schemas_for_state(DesktopToolState::Active, false)
                .iter()
                .map(|tool| tool.0.as_str())
                .collect::<Vec<_>>(),
            [
                "desktop_status",
                "desktop_screenshot",
                "desktop_observe",
                "desktop_act",
                "desktop_input",
                "desktop_launch_app",
                "desktop_clipboard",
                "desktop_windows",
                "desktop_files",
                "desktop_wait",
                "desktop_record"
            ]
        );
        assert_eq!(
            desktop_schemas_for_state(DesktopToolState::Active, true)
                .iter()
                .map(|tool| tool.0.as_str())
                .collect::<Vec<_>>(),
            ["desktop_status", "desktop_screenshot", "desktop_observe"]
        );

        let nested = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let parent = nested.parent().unwrap();
        let nested_status = serde_json::json!({"workspaceRoot": parent});
        assert!(desktop_status_matches_workspace(&nested_status, &nested));

        let stale = serde_json::json!({
            "workspaceRoot": workspace,
            "sessionId": "desktop-1",
            "available": false
        });
        assert_eq!(
            desktop_tool_state_from_status(Some(Ok(stale)), &workspace),
            DesktopToolState::SessionUnavailable
        );
        let no_session = serde_json::json!({
            "workspaceRoot": workspace,
            "sessionId": null,
            "available": false
        });
        assert_eq!(
            desktop_tool_state_from_status(Some(Ok(no_session)), &workspace),
            DesktopToolState::Manager
        );
        let mismatch_root =
            std::env::temp_dir().join(format!("gc-desktop-mismatch-{}", std::process::id()));
        std::fs::create_dir_all(&mismatch_root).unwrap();
        let mismatch = serde_json::json!({
            "workspaceRoot": mismatch_root,
            "sessionId": "desktop-1",
            "available": true
        });
        assert_eq!(
            desktop_tool_state_from_status(Some(Ok(mismatch)), &workspace),
            DesktopToolState::WorkspaceMismatch
        );
        std::fs::remove_dir_all(&mismatch_root).unwrap();
        assert_eq!(
            desktop_tool_state_from_status(Some(Err("unavailable".into())), &workspace),
            DesktopToolState::Unavailable
        );
        assert_eq!(
            desktop_schemas_for_state(DesktopToolState::SessionUnavailable, true)
                .iter()
                .map(|tool| tool.0.as_str())
                .collect::<Vec<_>>(),
            ["desktop_status", "desktop_screenshot", "desktop_observe"]
        );
        assert!(desktop_schemas_for_state(DesktopToolState::Unavailable, false).is_empty());
    }

    #[test]
    fn read_only_desktop_screenshot_is_observational_but_input_is_blocked() {
        let workspace = Path::new(".");
        let screenshot = ToolCall {
            id: "screenshot".into(),
            name: "desktop_screenshot".into(),
            arguments: "{}".into(),
        };
        let mut dispatched = false;
        let outcome = run_read_only_tool(&screenshot, workspace, |call, _| {
            dispatched = call.name == "desktop_screenshot";
            tools::Outcome::ok("frame saved".into())
        });
        assert!(dispatched);
        assert_eq!(outcome.body, "frame saved");

        let observe = ToolCall {
            id: "observe".into(),
            name: "desktop_observe".into(),
            arguments: "{}".into(),
        };
        let mut observed = false;
        let outcome = run_read_only_tool(&observe, workspace, |call, _| {
            observed = call.name == "desktop_observe";
            tools::Outcome::ok(r#"{"revision":1,"nodes":[]}"#.into())
        });
        assert!(observed);
        assert!(outcome.body.contains("revision"));

        let input = ToolCall {
            id: "input".into(),
            name: "desktop_input".into(),
            arguments: r#"{"action":"key","key":"ENTER"}"#.into(),
        };
        let outcome = run_read_only_tool(&input, workspace, |_, _| {
            panic!("read-only mode must not dispatch desktop input")
        });
        assert!(outcome.exit_code.is_none());
        assert!(outcome.body.to_ascii_lowercase().contains("read-only"));

        let act = ToolCall {
            id: "act".into(),
            name: "desktop_act".into(),
            arguments: "{}".into(),
        };
        let outcome = run_read_only_tool(&act, workspace, |_, _| {
            panic!("read-only mode must not dispatch accessibility actions")
        });
        assert!(outcome.exit_code.is_none());

        let launch = ToolCall {
            id: "launch".into(),
            name: "desktop_launch_app".into(),
            arguments: r#"{"action":"launch","sessionId":"s","desktopEntryId":"org.example.App"}"#
                .into(),
        };
        let outcome = run_read_only_tool(&launch, workspace, |_, _| {
            panic!("read-only mode must not dispatch application launches")
        });
        assert!(outcome.exit_code.is_none());
        assert!(outcome.body.to_ascii_lowercase().contains("read-only"));
    }

    #[test]
    fn connect_tools_are_mixed_host_only_and_refresh_from_each_request() {
        let dir = std::env::temp_dir().join(format!(
            "gc-connect-tool-catalog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let host_tools = vec![(
            "glass.workspace.list".into(),
            "List Glass workspaces".into(),
            r#"{"type":"object"}"#.into(),
        )];

        let exclusive = Agent::new(
            &MockTurnProvider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_host_tools(host_tools.clone(), Box::new(|_, _, _| unreachable!()));
        let exclusive_names = exclusive
            .tool_set_for_connect(true)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>();
        assert_eq!(exclusive_names, ["glass.workspace.list"]);
        drop(exclusive);

        let mixed = Agent::new(
            &MockTurnProvider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_mixed_host_tools(host_tools, Box::new(|_, _, _| unreachable!()));
        let mixed_names = mixed
            .tool_set_for_connect(true)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>();
        assert!(mixed_names.contains(&"bash".to_string()));
        assert!(mixed_names.contains(&"glass.workspace.list".to_string()));
        assert!(mixed_names.contains(&"desktop_status".to_string()));
        assert!(mixed_names.contains(&"desktop_screenshot".to_string()));
        assert!(mixed_names.contains(&"desktop_observe".to_string()));
        assert!(mixed_names.contains(&"desktop_act".to_string()));
        assert!(mixed_names.contains(&"desktop_input".to_string()));
        assert!(mixed_names.contains(&"desktop_launch_app".to_string()));
        let standalone_names = mixed
            .tool_set_for_connect(false)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>();
        assert!(!standalone_names.contains(&"desktop_status".to_string()));
        drop(mixed);

        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_preserves_interleaved_stream_segments_and_tool_order() {
        struct InterleavedProvider(std::cell::Cell<bool>);
        impl Provider for InterleavedProvider {
            fn id(&self) -> &str {
                "interleaved"
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                _: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
                let events = if self.0.replace(true) {
                    vec![Event::Text("Final answer".into()), Event::Done]
                } else {
                    vec![
                        Event::Reasoning("Check first".into()),
                        Event::Text("I'll run a check. ".into()),
                        Event::Reasoning("Use a small command".into()),
                        Event::ToolCall {
                            id: "check".into(),
                            name: "bash".into(),
                            arguments: r#"{"command":"printf checked"}"#.into(),
                        },
                        Event::Done,
                    ]
                };
                Ok(Box::new(events.into_iter()))
            }
        }
        let dir = std::env::temp_dir().join(format!(
            "gc-interleaved-{}",
            crate::auth::random(8).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("Check".into()));
        let mut state = State::new();
        let provider = InterleavedProvider(std::cell::Cell::new(false));
        let mut extensions = ext::Registry::empty();
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &[],
                &mut extensions,
                &dir,
            );
            let (_, stop) = agent.run_turn(no_pump).unwrap();
            assert!(matches!(stop, Stop::Finished));
        }
        let page = crate::connect::chat_history(&session.path, usize::MAX).unwrap();
        let transcript: Vec<_> = page["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| {
                let record = &item["record"];
                match record["k"].as_str()? {
                    "assistant" | "reasoning" => record["t"].as_str(),
                    "call" => record["name"].as_str(),
                    _ => None,
                }
            })
            .collect();
        assert_eq!(
            transcript,
            [
                "Check first",
                "I'll run a check. ",
                "Use a small command",
                "bash",
                "Final answer"
            ]
        );
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_mixed_agent_turn_discovers_and_executes_desktop_status() {
        struct DesktopTurnProvider {
            requests: AtomicU64,
            tools_seen: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
        }

        impl Provider for DesktopTurnProvider {
            fn id(&self) -> &str {
                "offline-desktop"
            }

            fn stream(
                &self,
                request: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                self.tools_seen.lock().unwrap().push(
                    request
                        .tools
                        .iter()
                        .map(|(name, _, _)| name.clone())
                        .collect(),
                );
                let event = if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
                    Event::ToolCall {
                        id: "desktop-status".into(),
                        name: "desktop_status".into(),
                        arguments: "{}".into(),
                    }
                } else {
                    Event::Text("The Connect desktop is ready for observation.".into())
                };
                Ok(Box::new(vec![event, Event::Done].into_iter()))
            }

            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "gc-offline-connect-turn-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tools_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = DesktopTurnProvider {
            requests: AtomicU64::new(0),
            tools_seen: tools_seen.clone(),
        };
        let executed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = executed.clone();
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("Check the shared desktop".into()));
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_mixed_host_tools(
            crate::provider::desktop_tool_schemas(true),
            Box::new(move |call, _, _| {
                observed.lock().unwrap().push(call.name.clone());
                HostToolOutcome::plain(tools::Outcome::ok(
                    serde_json::json!({
                        "available": true,
                        "sessionId": "offline-session",
                        "lease": "agent",
                        "frameAgeMs": 4
                    })
                    .to_string(),
                ))
            }),
        );

        let (output, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(stop, Stop::Finished);
        assert!(output.text.contains("ready for observation"));
        assert_eq!(*executed.lock().unwrap(), ["desktop_status"]);
        assert_eq!(tools_seen.lock().unwrap().len(), 2);
        assert!(tools_seen.lock().unwrap().iter().all(|tools| {
            tools.contains(&"desktop_status".to_string())
                && tools.contains(&"desktop_screenshot".to_string())
                && tools.contains(&"desktop_observe".to_string())
                && tools.contains(&"desktop_act".to_string())
                && tools.contains(&"desktop_input".to_string())
        }));

        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bash_rewrite_nested_state_is_persisted() {
        let Some(py) = python() else { return };
        let dir = std::env::temp_dir().join(format!("gc-nested-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("nested.py");
        std::fs::write(&script, r#"
import json,sys
def send(value):
 print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line); kind=r.get('type'); ident=r.get('id')
 if kind=='hello': send({'id':ident,'protocol':1,'name':'nested-state','version':'1','tools':[]})
 elif kind=='tool_result':
  send({'type':'call_tool','call_id':'nested-state','name':'state','arguments':json.dumps({'items':['from rewrite']})})
  reply=json.loads(sys.stdin.readline())
  assert reply['type']=='call_tool_result'
  send({'id':ident,'body':r.get('body','')})
 elif kind=='goodbye': break
 else: send({'id':ident})
"#).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[format!("{py} {}", script.display())], &dir, "mock");
        assert_eq!(extensions.len(), 1);
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            agent.apply_bash_result(
                &ToolCall {
                    id: "bash".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"true"}"#.into(),
                },
                tools::Outcome {
                    body: "[exit 0]\n(no output)".into(),
                    truncated: false,
                    exit_code: Some(0),
                    spill: None,
                },
            );
        }
        assert_eq!(state.items(), &["from rewrite".to_string()]);
        assert!(
            session.history_records().iter().any(
                |r| matches!(r, Record::State(items) if items == &["from rewrite".to_string()])
            )
        );
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn extension_tool_results_record_their_own_outcome() {
        let Some(py) = python() else { return };
        let dir = std::env::temp_dir().join(format!("gc-ext-outcome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ext.py");
        std::fs::write(&script, format!(r#"
import json,sys
def send(value):
 print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line); kind=r.get('type'); ident=r.get('id')
 if kind=='hello': send({{'id':ident,'protocol':{},'name':'outcome','version':'1','tools':[{{'name':'report','description':'d','schema':{{'type':'object'}}}}]}})
 elif kind=='run_tool':
  bad=json.loads(r.get('arguments') or '{{}}').get('bad')
  send({{'id':ident,'output':'broken' if bad else '## Task 1\nreport','is_error':bool(bad)}})
 elif kind=='tool_result': send({{'id':ident,'body':r.get('body','')}})
 elif kind=='goodbye': break
 else: send({{'id':ident}})
"#, crate::ext::protocol::PROTOCOL_VERSION)).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[format!("{py} {}", script.display())], &dir, "mock");
        assert!(extensions.has_tool("report"));
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            for (id, arguments) in [("good", "{}"), ("bad", r#"{"bad":true}"#)] {
                agent.run_tool(&ToolCall {
                    id: id.into(),
                    name: "report".into(),
                    arguments: arguments.into(),
                });
            }
        }
        let outcome = |id: &str| {
            session.records.iter().find_map(|r| match r {
                Record::ToolResult {
                    call_id, is_error, ..
                } if call_id == id => *is_error,
                _ => None,
            })
        };
        assert_eq!(outcome("good"), Some(false));
        assert_eq!(outcome("bad"), Some(true));
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parallel_extension_tool_results_record_their_own_outcome() {
        let Some(py) = python() else { return };
        let dir = std::env::temp_dir().join(format!("gc-ext-batch-outcome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ext.py");
        std::fs::write(&script, format!(r#"
import json,sys
def send(value):
 print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line); kind=r.get('type'); ident=r.get('id')
 if kind=='hello': send({{'id':ident,'protocol':{},'name':'outcome','version':'1','tools':[{{'name':'report','description':'d','schema':{{'type':'object'}}}}]}})
 elif kind=='run_tool':
  bad=json.loads(r.get('arguments') or '{{}}').get('bad')
  send({{'id':ident,'output':'broken' if bad else '## Task 1\nreport','is_error':bool(bad)}})
 elif kind=='tool_result': send({{'id':ident,'body':r.get('body','')}})
 elif kind=='goodbye': break
 else: send({{'id':ident}})
"#, crate::ext::protocol::PROTOCOL_VERSION)).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[format!("{py} {}", script.display())], &dir, "mock");
        assert!(extensions.has_tool("report"));
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            let calls = [
                ToolCall {
                    id: "good".into(),
                    name: "report".into(),
                    arguments: "{}".into(),
                },
                ToolCall {
                    id: "bad".into(),
                    name: "report".into(),
                    arguments: r#"{"bad":true}"#.into(),
                },
            ];
            let mut pump = |_: &mut Option<String>| {};
            agent.run_tool_batch(&calls, &mut pump);
        }
        let outcome = |id: &str| {
            session.records.iter().find_map(|r| match r {
                Record::ToolResult {
                    call_id, is_error, ..
                } if call_id == id => *is_error,
                _ => None,
            })
        };
        assert_eq!(outcome("good"), Some(false));
        assert_eq!(outcome("bad"), Some(true));
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_clear_is_durable_and_failed_persistence_rolls_back() {
        let dir = std::env::temp_dir().join(format!("gc-state-receipt-{}", std::process::id()));
        let mut session = Session::create(&dir).unwrap();
        let id = session.id.clone();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let set = ToolCall {
            id: "set".into(),
            name: "state".into(),
            arguments: r#"{"items":["remember"]}"#.into(),
        };
        let clear = ToolCall {
            id: "clear".into(),
            name: "state".into(),
            arguments: r#"{"items":[]}"#.into(),
        };
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            agent.run_tool(&set);
            agent.run_tool(&clear);
        }
        assert!(state.items().is_empty());
        let states = session
            .history_records()
            .into_iter()
            .filter_map(|r| match r {
                Record::State(items) => Some(items),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(states, vec![vec!["remember".to_string()], vec![]]);
        drop(session);
        let mut readonly = Session::open_readonly(&dir, &id).unwrap();
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut readonly,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            agent.run_tool(&set);
        }
        assert!(
            state.items().is_empty(),
            "failed persistence must not change notes"
        );
        drop(readonly);
        std::fs::remove_dir_all(dir).unwrap();
    }

    impl Provider for MockTurnProvider {
        fn id(&self) -> &str {
            "mock"
        }
        fn stream(
            &self,
            _req: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
            Ok(Box::new(
                vec![Event::Text("ok".into()), Event::Done].into_iter(),
            ))
        }
        fn context_window(&self) -> u32 {
            200_000
        }
    }

    #[test]
    fn a_third_identical_web_read_on_one_request_is_answered_without_running() {
        let dir = std::env::temp_dir().join(format!("gc-repeat-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let provider = MockTurnProvider;
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        );
        let fetch = ToolCall {
            id: "f".into(),
            name: "web_fetch".into(),
            arguments: r#"{"url":"https://example.com/notice"}"#.into(),
        };
        assert!(agent.repeated_read(&fetch).is_none());
        assert!(agent.repeated_read(&fetch).is_none());
        let refusal = agent.repeated_read(&fetch).unwrap();
        assert!(refusal.starts_with("Not run: you already made this exact web_fetch call 2 times"));
        let other = ToolCall {
            arguments: r#"{"url":"https://example.com/other"}"#.into(),
            ..fetch.clone()
        };
        assert!(agent.repeated_read(&other).is_none());
        let bash = ToolCall {
            name: "bash".into(),
            arguments: r#"{"command":"cargo test"}"#.into(),
            ..fetch
        };
        for _ in 0..4 {
            assert!(agent.repeated_read(&bash).is_none());
        }
        drop(agent);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixed_mode_keeps_core_tools_local_and_dispatches_only_registered_host_names() {
        let dir = std::env::temp_dir().join(format!("gc-mixed-dispatch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let host_calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let observed = host_calls.clone();
        let host_tools = vec![(
            "glass.workspace.list".into(),
            "List Glass workspaces".into(),
            r#"{"type":"object"}"#.into(),
        )];
        let mut agent = Agent::new(
            &MockTurnProvider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_mixed_host_tools(
            host_tools,
            Box::new(move |_, _, _| {
                observed.set(observed.get() + 1);
                HostToolOutcome::plain(tools::Outcome::ok("glass result".into()))
            }),
        );
        let tools = agent.tool_set();
        assert!(tools.iter().any(|(name, _, _)| name == "bash"));
        assert!(
            tools
                .iter()
                .any(|(name, _, _)| name == "glass.workspace.list")
        );
        let calls = [
            ToolCall {
                id: "host".into(),
                name: "glass.workspace.list".into(),
                arguments: serde_json::json!({}).to_string(),
            },
            ToolCall {
                id: "undeclared".into(),
                name: "glass.undeclared".into(),
                arguments: serde_json::json!({}).to_string(),
            },
            ToolCall {
                id: "core".into(),
                name: "state".into(),
                arguments: serde_json::json!({"items":["native tool ran"]}).to_string(),
            },
        ];
        agent.run_tool_batch(&calls, &mut no_pump);
        assert_eq!(host_calls.get(), 1);
        assert_eq!(agent.state.items(), &["native tool ran"]);
        drop(agent);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bash_read_guards_and_observation_use_effective_cwd() {
        let dir = std::env::temp_dir().join(format!("gc-cwd-guard-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/file.txt"), "sub contents").unwrap();
        std::fs::write(dir.join("file.txt"), "root contents").unwrap();
        let mut session = Session::create(&dir.join("sessions")).unwrap();
        let mut state = State::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let mods = Vec::new();
        let call = |command: &str, cwd: Option<&str>| ToolCall {
            id: "cwd".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":command,"cwd":cwd}).to_string(),
        };
        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            let write = call("printf changed > file.txt", Some("sub"));
            assert!(agent.read_before_write_refusal(&write).is_some());
            agent.apply_bash_result(
                &call("cat file.txt", Some("sub")),
                tools::Outcome::err("permission denied"),
            );
            assert!(
                agent.read_before_write_refusal(&write).is_some(),
                "failed reads cannot authorize writes"
            );
            agent.apply_bash_result(
                &call("cat file.txt", Some("sub")),
                tools::Outcome::ok("sub contents".into()),
            );
            assert!(agent.read_before_write_refusal(&write).is_none());
            let root_write = ToolCall {
                id: "root".into(),
                name: "bash".into(),
                arguments: r#"{"command":"printf changed > file.txt"}"#.into(),
            };
            assert!(agent.read_before_write_refusal(&root_write).is_some());
            std::fs::write(dir.join("sub/made.txt"), "first").unwrap();
            agent.apply_bash_result(
                &call("printf first > made.txt", Some("sub")),
                tools::Outcome::ok(String::new()),
            );
            assert!(
                agent
                    .read_before_write_refusal(&call("printf second > made.txt", Some("sub")))
                    .is_none(),
                "a file the command just wrote may be rewritten"
            );
        }
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn approved_kernel_controls_keep_ordinary_file_guards_and_expire() {
        const CHILD: &str = "GC_TEST_APPROVED_CONTROL_GUARD";
        if std::env::var_os(CHILD).is_none() {
            assert!(std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","agent::tests::approved_kernel_controls_keep_ordinary_file_guards_and_expire","--test-threads=1"]).env(CHILD,"1").status().unwrap().success());
            return;
        }
        if !std::path::Path::new("/proc/sys/vm/drop_caches").is_file() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("gc-approved-control-{}", std::process::id()));
        let mut session = Session::create(&dir).unwrap();
        let cfg = crate::config::Config {
            workspace: dir.clone(),
            permission_profile: crate::sandbox::PermissionProfile::WorkspaceEdit,
            ..Default::default()
        };
        crate::sandbox::init(&cfg);
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let mut agent = Agent::new(
            &MockTurnProvider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        );
        let command = "echo 3 > /proc/sys/vm/drop_caches";
        let call = ToolCall {
            id: "approved-control".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":command}).to_string(),
        };
        assert!(agent.read_before_write_refusal(&call).is_some());
        agent.approved_calls.insert(call.id.clone(), command.into());
        assert!(agent.read_before_write_refusal(&call).is_none());
        std::fs::write(dir.join("ordinary"), "retain me").unwrap();
        let ordinary = ToolCall {
            id: "ordinary".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"echo replacement > ordinary"}).to_string(),
        };
        agent
            .approved_calls
            .insert(ordinary.id.clone(), "echo replacement > ordinary".into());
        assert!(agent.read_before_write_refusal(&ordinary).is_some());
        agent.finish_tool(
            &call,
            tools::Outcome::err("Guard-only fixture; command never executed"),
        );
        assert!(agent.read_before_write_refusal(&call).is_some());
        assert_eq!(
            std::fs::read_to_string(dir.join("ordinary")).unwrap(),
            "retain me"
        );
        drop(agent);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn kernel_control_commands_do_not_require_a_document_read_in_unrestricted_mode() {
        let dir = std::env::temp_dir().join(format!("gc-kernel-guard-{}", std::process::id()));
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "mock");
        let agent = Agent::new(
            &MockTurnProvider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        );
        let call = ToolCall {
            id: "control".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"echo 3 > /proc/sys/vm/drop_caches"})
                .to_string(),
        };
        assert!(agent.read_before_write_refusal(&call).is_none());
        // Deliberately never execute this system-control command.
        drop(agent);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn live_followups_keep_user_role_and_empty_interrupts_cancel() {
        for text in ["[main → teammate] review the patch", ""] {
            let dir = std::env::temp_dir().join(format!(
                "gc-steer-role-{}-{}",
                std::process::id(),
                text.len()
            ));
            let mut session = Session::create(&dir).unwrap();
            session.append(Record::User("original task".into()));
            let mut state = State::new();
            let mods = Vec::new();
            let mut extensions = Registry::load(&[], &dir, "mock");
            let stop = {
                let mut agent = Agent::new(
                    &MockTurnProvider,
                    &mut session,
                    &mut state,
                    &mods,
                    &mut extensions,
                    &dir,
                );
                agent
                    .run_turn(|steer| {
                        if steer.is_none() {
                            *steer = Some(text.into());
                        }
                    })
                    .unwrap()
                    .1
            };
            if text.is_empty() {
                assert_eq!(stop, Stop::Cancelled);
            } else {
                assert_eq!(stop, Stop::Steered);
                assert!(
                    session
                        .messages()
                        .iter()
                        .any(|m| matches!(m, Message::User(t) if t.contains(text)))
                );
                assert!(
                    !session
                        .messages()
                        .iter()
                        .any(|m| matches!(m, Message::System(t) if t.contains(text)))
                );
            }
            drop(session);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn text_block_observer_never_changes_accumulated_answers_or_session_messages() {
        struct Blocks;
        impl Provider for Blocks {
            fn id(&self) -> &str {
                "blocks"
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                request: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                self.stream_text_blocks(request, false)
            }
            fn stream_text_blocks(
                &self,
                _: &Request<'_>,
                enabled: bool,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                let mut events = vec![Event::Text("Plan.".into())];
                if enabled {
                    events.push(Event::TextBlockStart("part-1".into()));
                }
                events.extend([Event::Text("Answer.".into()), Event::Done]);
                Ok(Box::new(events.into_iter()))
            }
        }
        for asynchronous in [false, true] {
            for enabled in [false, true] {
                let dir = std::env::temp_dir().join(format!(
                    "gc-text-blocks-{}-{asynchronous}-{enabled}",
                    std::process::id()
                ));
                std::fs::create_dir_all(&dir).unwrap();
                let mut session = Session::create(&dir).unwrap();
                session.append(Record::User("question".into()));
                let mut state = State::new();
                let mut extensions = Registry::load(&[], &dir, "mock");
                let boundaries = std::cell::RefCell::new(Vec::new());
                let text = std::cell::RefCell::new(String::new());
                let answer = {
                    let mut agent = Agent::new(
                        &Blocks,
                        &mut session,
                        &mut state,
                        &[],
                        &mut extensions,
                        &dir,
                    )
                    .with_progress(|progress| {
                        if let Progress::Text(delta) = progress {
                            text.borrow_mut().push_str(delta);
                        }
                    });
                    if asynchronous {
                        agent =
                            agent.with_stream_factory(std::sync::Arc::new(|| Ok(Box::new(Blocks))));
                    }
                    if enabled {
                        agent = agent
                            .with_text_blocks(|id| boundaries.borrow_mut().push(id.to_string()));
                    }
                    agent.run_turn(|_| {}).unwrap().0.text
                };
                assert_eq!(answer, "Plan.Answer.");
                assert_eq!(*text.borrow(), answer);
                assert_eq!(boundaries.borrow().len(), usize::from(enabled));
                assert!(session.messages().iter().any(
                    |message| matches!(message, Message::Assistant(t) if t == "Plan.Answer.")
                ));
                drop(session);
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[test]
    fn usage_progress_is_one_increment_per_provider_response() {
        struct UsageProvider(std::cell::Cell<bool>);
        impl Provider for UsageProvider {
            fn id(&self) -> &str {
                "usage-progress"
            }
            fn rate_card(&self) -> Option<crate::pricing::RateCard> {
                Some(crate::pricing::RateCard {
                    input: 1.0,
                    cache_read: 0.5,
                    cache_write: 1.5,
                    output: 2.0,
                })
            }
            fn stream(
                &self,
                _: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
                let first = !self.0.replace(true);
                let usage = |input, cache_read, cache_write, output, reasoning| {
                    Event::Usage(crate::provider::Usage {
                        input,
                        cache_read,
                        cache_write,
                        output,
                        reasoning,
                        input_known: true,
                        cache_read_known: true,
                        cache_write_known: true,
                        output_known: true,
                    })
                };
                let events = if first {
                    vec![
                        usage(1, 2, 4, 8, 3),
                        Event::ToolCall {
                            id: "check".into(),
                            name: "bash".into(),
                            arguments: r#"{"command":"printf checked"}"#.into(),
                        },
                        Event::Done,
                    ]
                } else {
                    vec![
                        Event::Text("Final answer".into()),
                        usage(16, 32, 64, 128, 5),
                        Event::Done,
                    ]
                };
                Ok(Box::new(events.into_iter()))
            }
            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "gc-usage-progress-{}",
            crate::auth::random(8).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("Check".into()));
        let mut state = State::new();
        let provider = UsageProvider(std::cell::Cell::new(false));
        let mut extensions = ext::Registry::empty();
        let increments = std::cell::RefCell::new(Vec::new());
        let output = {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &[],
                &mut extensions,
                &dir,
            )
            .with_progress(|progress| {
                if let Progress::Usage { usage, rate_card } = progress {
                    increments.borrow_mut().push((usage, rate_card));
                }
            });
            let (output, stop) = agent.run_turn(no_pump).unwrap();
            assert!(matches!(stop, Stop::Finished));
            output
        };

        let increments = increments.borrow();
        assert_eq!(increments.len(), 2);
        assert_eq!(increments[0].0.input, 1);
        assert_eq!(increments[0].0.cache_read, 2);
        assert_eq!(increments[0].0.cache_write, 4);
        assert_eq!(increments[0].0.output, 8);
        assert_eq!(increments[0].0.reasoning, 3);
        assert_eq!(increments[1].0.input, 16);
        assert_eq!(increments[1].0.output, 128);
        assert!(increments.iter().all(|(_, card)| card.is_some()));
        let total = output
            .usage
            .expect("the turn output keeps the internal aggregate");
        assert_eq!(total.input, 17);
        assert_eq!(total.cache_read, 34);
        assert_eq!(total.cache_write, 68);
        assert_eq!(total.output, 136);
        assert_eq!(total.reasoning, 8);
        drop(increments);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn async_reasoning_recovery_preserves_effective_budget() {
        struct ReasoningProvider(std::sync::Arc<std::sync::Mutex<Vec<Option<u32>>>>, bool);
        impl Provider for ReasoningProvider {
            fn id(&self) -> &str {
                "reasoning"
            }
            fn rate_card(&self) -> Option<crate::pricing::RateCard> {
                self.1.then_some(crate::pricing::RateCard {
                    input: 1.0,
                    output: 1.0,
                    cache_read: 1.0,
                    cache_write: 1.0,
                })
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                request: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                let mut calls = self.0.lock().unwrap();
                calls.push(request.reasoning);
                let events = if calls.len() == 1 {
                    vec![Event::Error("reasoning arrived without an answer".into())]
                } else {
                    vec![
                        Event::Text("recovered".into()),
                        Event::Usage(provider::Usage {
                            input: 1,
                            output: 1,
                            cache_read: 0,
                            cache_write: 0,
                            reasoning: 0,
                            input_known: true,
                            cache_read_known: true,
                            cache_write_known: true,
                            output_known: true,
                        }),
                        Event::Done,
                    ]
                };
                Ok(Box::new(events.into_iter()))
            }
        }
        let dir = std::env::temp_dir().join(format!("gc-async-reasoning-{}", std::process::id()));
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = ReasoningProvider(calls.clone(), false);
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("continue".into()));
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "reasoning");
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            );
            agent.reasoning = Some(8192);
            let factory_calls = calls.clone();
            agent = agent.with_stream_factory(std::sync::Arc::new(move || {
                Ok(Box::new(ReasoningProvider(factory_calls.clone(), true)))
            }));
            let (output, stop) = agent.run_turn(no_pump).unwrap();
            assert_eq!(output.text, "recovered");
            assert_eq!(stop, Stop::Finished);
        }
        assert_eq!(*calls.lock().unwrap(), vec![Some(8192), Some(0)]);
        let trace = std::fs::read_to_string(session.path.with_extension("requests.jsonl")).unwrap();
        let last: serde_json::Value = serde_json::from_str(trace.lines().last().unwrap()).unwrap();
        assert_eq!(last["cost_usd"], 0.000002);
        assert_eq!(last["model_served"], "reasoning");
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn latest_request_input_is_separate_from_aggregated_tool_turn_usage() {
        struct Rounds(AtomicU64);
        impl Provider for Rounds {
            fn id(&self) -> &str {
                "rounds"
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                _: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
                let mut events = if first {
                    vec![Event::ToolCall {
                        id: "call".into(),
                        name: "state".into(),
                        arguments: "{}".into(),
                    }]
                } else {
                    vec![Event::Text("done".into())]
                };
                events.push(Event::Usage(crate::provider::Usage {
                    input: if first { 90_000 } else { 1000 },
                    output: 10,
                    input_known: true,
                    cache_read_known: true,
                    cache_write_known: true,
                    output_known: true,
                    ..Default::default()
                }));
                events.push(Event::Done);
                Ok(Box::new(events.into_iter()))
            }
        }
        let dir = std::env::temp_dir().join(format!("gc-usage-rounds-{}", std::process::id()));
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("task".into()));
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::load(&[], &dir, "rounds");
        let provider = Rounds(AtomicU64::new(0));
        let (out, stop) = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .run_turn(no_pump)
        .unwrap();
        assert_eq!(stop, Stop::Finished);
        assert_eq!(out.usage.unwrap().prompt_total(), 91_000);
        assert_eq!(out.last_input, Some(1000));
        assert_eq!(crate::context_audit::reports(&session).len(), 2);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn counting_factory(calls: Arc<AtomicU64>) -> ProviderFactory {
        Arc::new(move || {
            struct Counting {
                calls: Arc<AtomicU64>,
            }
            impl Provider for Counting {
                fn id(&self) -> &str {
                    "counting"
                }
                fn stream(
                    &self,
                    _req: &Request<'_>,
                ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(vec![Event::Done].into_iter()))
                }
                fn context_window(&self) -> u32 {
                    200_000
                }
            }
            Ok(Box::new(Counting {
                calls: Arc::clone(&calls),
            }))
        })
    }

    /// Path to the real cache-warmer extension, which declares
    /// the policy the Agent reads.
    fn warmer_extension() -> String {
        let root = env!("CARGO_MANIFEST_DIR");
        format!(
            "python3 {}/../../products/glass-core/extensions/cache-warmer/cache-warmer.py",
            root
        )
    }

    #[test]
    fn a_finished_turn_schedules_a_cache_refresh() {
        // The extension declares a 4000-byte minimum, so the
        // system prompt has to be large enough to clear it —
        // a tiny prompt must not schedule a refresh, because
        // warming a few hundred bytes is pure cost.
        let big_prompt = "x".repeat(5000);

        let dir = std::env::temp_dir().join(format!("glass-warm-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();

        let mut extensions = Registry::load(&[warmer_extension()], Path::new("."), "mock");

        let calls = Arc::new(AtomicU64::new(0));
        let warmer = Warmer::new(counting_factory(Arc::clone(&calls)));

        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            .with_prompt(big_prompt, None, None)
            .with_warmer(&warmer);

            assert_eq!(warmer.scheduled(), 0);
            let result = agent.run_turn(no_pump);
            assert!(result.is_ok(), "turn should finish cleanly");
        }

        // The turn ended with no tool calls, so the harness
        // went idle and a refresh was scheduled for the gap.
        assert_eq!(
            warmer.scheduled(),
            1,
            "a finished turn must schedule exactly one refresh"
        );

        // Wait past the extension's refresh delay only if it
        // was tuned short; with the default 240s we assert on
        // the schedule, not the firing, so do not block here.
        let _ = calls;

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_small_prefix_schedules_no_refresh() {
        // Below the extension's minimum, warming is a net
        // spend for no latency win, so nothing is scheduled.
        let dir = std::env::temp_dir().join(format!("glass-warm-small-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::load(
            &[format!(
                "env GLASS_CACHE_WARMER_MIN_PREFIX_BYTES=40000 {}",
                warmer_extension()
            )],
            Path::new("."),
            "mock",
        );

        let calls = Arc::new(AtomicU64::new(0));
        let warmer = Warmer::new(counting_factory(Arc::clone(&calls)));

        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            // Short prompt; the cacheable prefix is the system prompt
            // plus tool schemas, which is already far above the default
            // minimum, so this stays a small-prefix turn.
            .with_prompt("you are glass".into(), None, None)
            .with_warmer(&warmer);

            let result = agent.run_turn(no_pump);
            assert!(result.is_ok());
        }

        assert_eq!(
            warmer.scheduled(),
            0,
            "a small prefix must not schedule a refresh"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_extension_schedules_no_refresh() {
        // With no cache-warmer extension loaded, nothing
        // schedules, which is the default configuration.
        let dir = std::env::temp_dir().join(format!("glass-warm-none-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::empty();

        let calls = Arc::new(AtomicU64::new(0));
        let warmer = Warmer::new(counting_factory(Arc::clone(&calls)));

        {
            let mut agent = Agent::new(
                &MockTurnProvider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            .with_prompt("x".repeat(5000), None, None)
            .with_warmer(&warmer);

            let result = agent.run_turn(no_pump);
            assert!(result.is_ok());
        }

        assert_eq!(
            warmer.scheduled(),
            0,
            "no extension means no warmer, even on a big prefix"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct RecoveryProvider {
        requests: std::sync::Mutex<Vec<(String, Option<u32>)>>,
    }
    impl Provider for RecoveryProvider {
        fn id(&self) -> &str {
            "recovery"
        }
        fn context_window(&self) -> u32 {
            200_000
        }
        fn stream(&self, req: &Request<'_>) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
            let mut requests = self.requests.lock().unwrap();
            let index = requests.len();
            requests.push((req.system.to_string(), req.reasoning));
            let events = if index == 0 || index == 20 {
                vec![
                    Event::Reasoning("partial thought".into()),
                    Event::Error("reasoning arrived without an answer".into()),
                ]
            } else if index <= 30 {
                if index == 1 {
                    assert!(format!("{:?}", req.messages).contains("Keep reasoning brief"));
                }
                vec![
                    Event::ToolCall {
                        id: format!("state-{index}"),
                        name: "state".into(),
                        arguments: "{}".into(),
                    },
                    Event::Done,
                ]
            } else {
                vec![Event::Text("finished task".into()), Event::Done]
            };
            Ok(Box::new(events.into_iter()))
        }
    }
    #[test]
    fn recovery_preserves_cached_system_prefix_and_main_exceeds_24_rounds() {
        let dir = std::env::temp_dir().join(format!("gc-recovery-prefix-{}", std::process::id()));
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("complete the task".into()));
        let mut state = State::new();
        let mut extensions = Registry::empty();
        let provider = RecoveryProvider {
            requests: std::sync::Mutex::new(Vec::new()),
        };
        let mods = Vec::new();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        );
        let (output, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(output.text, "finished task");
        assert_eq!(stop, Stop::Finished);
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 32);
        assert!(requests.iter().all(|(system, _)| system == &requests[0].0));
        assert_eq!(requests[1].1, Some(0));
        assert_eq!(requests[21].1, Some(0));
        drop(agent);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A provider that records the tool names each request carried,
    /// so a test can see exactly what the model was offered.
    struct CapturingProvider {
        tools: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl Provider for CapturingProvider {
        fn id(&self) -> &str {
            "capturing"
        }
        fn stream(&self, req: &Request<'_>) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
            self.tools
                .lock()
                .unwrap()
                .push(req.tools.iter().map(|(n, _, _)| n.clone()).collect());
            Ok(Box::new(
                vec![Event::Text("ok".into()), Event::Done].into_iter(),
            ))
        }
        fn context_window(&self) -> u32 {
            200_000
        }
    }

    #[test]
    fn poisoned_session_refuses_before_provider_request() {
        let dir = std::env::temp_dir().join(format!("glass-poisoned-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("original".into()));
        std::fs::write(&session.path, "{\"k\":\"user\",\"t\":\"external\"}\n").unwrap();
        let provider = CapturingProvider {
            tools: std::sync::Mutex::new(Vec::new()),
        };
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::empty();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &no_mods,
            &mut extensions,
            Path::new("."),
        );
        assert!(agent.run_turn(no_pump).is_err());
        assert!(provider.tools.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A provider with a tiny window, so a short conversation still
    /// trips compaction pressure.
    struct CrampedProvider;

    impl Provider for CrampedProvider {
        fn id(&self) -> &str {
            "cramped"
        }
        fn stream(
            &self,
            _req: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
            Ok(Box::new(
                vec![Event::Text("ok".into()), Event::Done].into_iter(),
            ))
        }
        fn context_window(&self) -> u32 {
            60
        }
    }

    fn python() -> Option<String> {
        for c in ["python3", "python"] {
            if std::process::Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
            {
                return Some(c.to_string());
            }
        }
        None
    }

    /// An extension whose manifest declares one tool.
    fn tool_extension() -> String {
        format!(
            r#"
import json, sys
def send(o): sys.stdout.write(json.dumps(o)+"\n"); sys.stdout.flush()
for line in sys.stdin:
    line=line.strip()
    if not line: continue
    r=json.loads(line); t=r.get("type"); i=r.get("id")
    if t=="hello":
        send({{"id":i,"protocol":{},"name":"extra","version":"1",
              "tools":[{{"name":"extra_tool","description":"d","schema":{{"type":"object"}}}}]}})
    elif t=="turn_end": send({{"id":i}})
    elif t=="goodbye": break
"#,
            crate::ext::protocol::PROTOCOL_VERSION
        )
    }

    #[test]
    fn the_declared_tool_list_is_frozen_for_the_session() {
        let Some(py) = python() else { return }; // no interpreter, skip
        let dir = std::env::temp_dir().join(format!("glass-freeze-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("ext.py");
        std::fs::write(&script, tool_extension()).unwrap();
        let mut extensions = Registry::load(
            &[format!("{py} {}", script.display())],
            Path::new("."),
            "mock",
        );
        assert!(extensions.has_tool("extra_tool"), "the helper must load");

        let capturing = CapturingProvider {
            tools: std::sync::Mutex::new(Vec::new()),
        };
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();

        // Turn one fixes the declared list.
        {
            let mut agent = Agent::new(
                &capturing,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            .with_prompt("prompt".into(), None, None);
            agent.run_turn(no_pump).unwrap();
        }
        // The extension goes away mid-session. A second agent — the
        // REPL builds one per turn — must keep declaring its tool:
        // the list is part of the cacheable prefix.
        extensions.disable("extra");
        {
            let mut agent = Agent::new(
                &capturing,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            .with_prompt("prompt".into(), None, None);
            agent.run_turn(no_pump).unwrap();
        }

        let seen = capturing.tools.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "one request per turn: {seen:?}");
        assert!(
            seen[0].iter().any(|n| n == "extra_tool"),
            "the extension tool is declared on turn one: {:?}",
            seen[0]
        );
        assert!(
            seen[1].iter().any(|n| n == "extra_tool"),
            "the frozen list must survive a mid-session change: {:?}",
            seen[1]
        );
        assert!(
            session
                .records
                .iter()
                .any(|r| matches!(r, Record::Meta(note) if note.starts_with("tool set frozen"))),
            "the change must be noted in the transcript once"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compaction_epoch_checkpoints_the_system_prompt() {
        let dir = std::env::temp_dir().join(format!("glass-checkpoint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut session = Session::create(&dir).unwrap();
        for i in 0..30 {
            session.append(Record::User(format!("question number {i} with some words")));
            session.append(Record::Assistant(format!(
                "answer number {i} with some words"
            )));
        }
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::empty();
        let marker = format!("MARKER-{}", std::process::id());
        {
            let mut agent = Agent::new(
                &CrampedProvider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            )
            .with_prompt(format!("You are a test assistant. {marker}"), None, None);
            let _ = agent.run_turn(no_pump);
        }
        assert!(
            session.records.iter().any(|r| matches!(
                r,
                Record::Compacted {
                    system: Some(system),
                    ..
                } if system.contains(&marker)
            )),
            "the compaction epoch must checkpoint the system prompt in effect"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Silence the unused-import warning for Message, which the
    // request shape references but this test constructs indirectly.
    #[allow(dead_code)]
    fn _message_type_is_used(_: Option<Message>) {}
}

/// Parallel native-shell batches must pass through exactly the same action
/// approval gate as sequential calls.
#[cfg(test)]
mod parallel_action_gate_tests {
    use super::*;
    use crate::ext::Registry;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn no_pump(_: &mut Option<String>) {}

    struct ImmediateProvider;

    impl Provider for ImmediateProvider {
        fn id(&self) -> &str {
            "parallel-action-gate-provider"
        }

        fn stream(
            &self,
            _: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
            Ok(Box::new(vec![Event::Done].into_iter()))
        }

        fn context_window(&self) -> u32 {
            200_000
        }
    }

    fn workspace(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gc-parallel-action-gate-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn bash(id: &str, command: String) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command": command}).to_string(),
        }
    }

    fn state_call() -> ToolCall {
        ToolCall {
            id: "state-between".into(),
            name: "state".into(),
            arguments: serde_json::json!({"items":["batch marker"]}).to_string(),
        }
    }

    #[test]
    fn a_parallel_risky_shell_call_waits_for_exact_approval() {
        for allow in [false, true] {
            let dir = workspace(if allow { "approved" } else { "denied" });
            let risky_probe = dir.join("risky-probe");
            let safe_probe = dir.join("safe-probe");
            let risky_command = format!("true pay invoice && touch {}", risky_probe.display());
            let safe_command = format!("touch {}", safe_probe.display());
            let mut session = Session::create(&dir).unwrap();
            let mut state = State::new();
            let mods: Vec<Box<dyn Mod_>> = Vec::new();
            let mut extensions = Registry::empty();
            let prompts = Rc::new(RefCell::new(Vec::new()));
            let observed_prompts = Rc::clone(&prompts);
            let risky_at_prompt = risky_probe.clone();
            {
                let mut agent = Agent::new(
                    &ImmediateProvider,
                    &mut session,
                    &mut state,
                    &mods,
                    &mut extensions,
                    &dir,
                )
                .with_human(move |request| {
                    assert_eq!(request["kind"], "approval");
                    assert_eq!(request["category"], "payment");
                    assert!(
                        !risky_at_prompt.exists(),
                        "the risky command ran before its approval was answered"
                    );
                    observed_prompts.borrow_mut().push(request.clone());
                    Ok(serde_json::json!({"allow": allow}))
                });
                let calls = [
                    bash("risky-parallel", risky_command),
                    state_call(),
                    bash("safe-parallel", safe_command),
                ];
                agent.run_tool_batch(&calls, &mut no_pump);
            }

            assert_eq!(prompts.borrow().len(), 1, "exactly one risky command asks");
            assert_eq!(
                risky_probe.exists(),
                allow,
                "the risky command runs only after approval"
            );
            assert!(
                safe_probe.exists(),
                "an ordinary call in the same batch still runs"
            );
            drop(session);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_parallel_protected_store_command_is_refused_before_fanout() {
        let dir = workspace("protected");
        let protected = dir.join("marble-vault");
        std::fs::create_dir_all(&protected).unwrap();
        let key = protected.join("vault.key");
        std::fs::write(&key, b"0123456789abcdef0123456789abcdef").unwrap();
        let old_protected = std::env::var("GLASS_PROTECTED_PATHS").ok();
        unsafe {
            std::env::set_var("GLASS_PROTECTED_PATHS", &protected);
        }
        let protected_command = format!("cat {}", key.display());
        let safe_probe = dir.join("safe-probe");
        let safe_command = format!("touch {}", safe_probe.display());
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::empty();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let observed_prompts = Rc::clone(&prompts);
        let outputs = Rc::new(RefCell::new(Vec::new()));
        let observed_outputs = Rc::clone(&outputs);
        {
            let mut agent = Agent::new(
                &ImmediateProvider,
                &mut session,
                &mut state,
                &mods,
                &mut extensions,
                &dir,
            )
            .with_human(move |request| {
                observed_prompts.borrow_mut().push(request.clone());
                Ok(serde_json::json!({"allow": true}))
            })
            .with_progress(move |event| {
                if let Progress::ToolEnd { output, .. } = event {
                    observed_outputs.borrow_mut().push(output.to_owned());
                }
            });
            let calls = [
                bash("protected-parallel", protected_command),
                state_call(),
                bash("safe-parallel", safe_command),
            ];
            agent.run_tool_batch(&calls, &mut no_pump);
        }
        match old_protected {
            Some(value) => unsafe { std::env::set_var("GLASS_PROTECTED_PATHS", value) },
            None => unsafe { std::env::remove_var("GLASS_PROTECTED_PATHS") },
        }

        assert!(
            prompts.borrow().is_empty(),
            "a protected-store access is a refusal, never an approval question"
        );
        assert!(
            outputs
                .borrow()
                .iter()
                .any(|output| output.contains("protected credential store")),
            "the refusal must be the parallel call's result: {:?}",
            outputs.borrow()
        );
        assert!(
            safe_probe.exists(),
            "the refusal must not block ordinary work in the same batch"
        );
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Context-overflow recovery: refuse once, truncate, retry once.
#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::ext::Registry;
    use crate::provider::Error;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn no_pump(_: &mut Option<String>) {}

    struct SecretPromptProvider {
        calls: Arc<AtomicUsize>,
        second_request: Arc<std::sync::Mutex<Option<String>>>,
        first_tools: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Provider for SecretPromptProvider {
        fn id(&self) -> &str {
            "secret-prompt-fixture"
        }

        fn stream(
            &self,
            request: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                *self.first_tools.lock().unwrap() = request
                    .tools
                    .iter()
                    .map(|(name, _, _)| name.clone())
                    .collect();
                return Ok(Box::new(
                    vec![
                        Event::ToolCall {
                            id: "request-secret".into(),
                            name: "request_secret".into(),
                            arguments: r#"{"purpose":"Sign in to staging","destination":"https://api.example.test","tool":"web_secret_request","operation":"create token"}"#.into(),
                        },
                        Event::Done,
                    ]
                    .into_iter(),
                ));
            }
            *self.second_request.lock().unwrap() = Some(format!("{:?}", request.messages));
            Ok(Box::new(
                vec![Event::Text("Ready to continue".into()), Event::Done].into_iter(),
            ))
        }

        fn context_window(&self) -> u32 {
            200_000
        }
    }

    #[test]
    fn tui_secret_request_exposes_only_a_scoped_reference_to_the_provider() {
        use glass_tui::crossterm::event::{
            Event as TerminalEvent, KeyCode, KeyEvent, KeyModifiers,
        };

        let dir = std::env::temp_dir().join(format!(
            "gc-tui-secret-flow-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let second_request = Arc::new(std::sync::Mutex::new(None));
        let first_tools = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = SecretPromptProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            second_request: second_request.clone(),
            first_tools: first_tools.clone(),
        };
        let keys = crate::input::KeyReader::from_test_events([
            TerminalEvent::Paste("tui-agent-secret-sentinel".into()),
            TerminalEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        ]);
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_input_keys(&keys);
        let local_tools = agent
            .tool_set()
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>();
        assert!(local_tools.contains(&"request_secret".to_string()));
        assert!(local_tools.contains(&"web_secret_request".to_string()));
        let (output, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(stop, Stop::Finished);
        assert!(output.text.contains("Ready to continue"));
        let next_request = second_request.lock().unwrap().clone().unwrap_or_default();
        let offered_tools = first_tools.lock().unwrap().clone();
        assert!(offered_tools.contains(&"request_secret".to_string()));
        assert!(offered_tools.contains(&"web_secret_request".to_string()));
        assert!(next_request.contains("secretRef"));
        assert!(!next_request.contains("tui-agent-secret-sentinel"));
        let records = agent.session.history_records();
        assert!(!format!("{records:?}").contains("tui-agent-secret-sentinel"));
        assert!(records.iter().any(|record| matches!(
            record,
            Record::ToolResult { name, body, .. }
                if name == "request_secret" && body.contains("secretRef")
        )));
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unverified_remote_ingress_hides_and_rejects_secret_tools() {
        let dir = std::env::temp_dir().join(format!(
            "gc-remote-secret-gate-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let second_request = Arc::new(std::sync::Mutex::new(None));
        let first_tools = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = SecretPromptProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            second_request,
            first_tools: first_tools.clone(),
        };
        let human_calls = Arc::new(AtomicUsize::new(0));
        let calls = human_calls.clone();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_human(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"status":"answered","secret":"must-not-be-requested"}))
        });
        let offered_names = agent
            .tool_set()
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>();
        assert!(!offered_names.contains(&"request_secret".to_string()));
        assert!(!offered_names.contains(&"revoke_secret".to_string()));
        assert!(!offered_names.contains(&"web_secret_request".to_string()));

        let (output, stop) = agent.run_turn(no_pump).unwrap();
        assert_eq!(stop, Stop::Finished);
        assert!(output.text.contains("Ready to continue"));
        assert_eq!(human_calls.load(Ordering::SeqCst), 0);
        let offered_tools = first_tools.lock().unwrap().clone();
        assert!(!offered_tools.contains(&"request_secret".to_string()));
        assert!(!offered_tools.contains(&"revoke_secret".to_string()));
        assert!(!offered_tools.contains(&"web_secret_request".to_string()));
        assert!(
            agent
                .session
                .history_records()
                .iter()
                .any(|record| matches!(
                    record,
                    Record::Meta(text) if text.contains("request_secret: unknown tool")
                ))
        );

        // Exercise the runtime guard directly as well, so a stale call cannot
        // open the human callback even if it bypasses schema validation.
        let stale_call = ToolCall {
            id: "stale-request-secret".into(),
            name: "request_secret".into(),
            arguments: r#"{"purpose":"Sign in to staging","destination":"https://api.example.test","tool":"web_secret_request","operation":"create token"}"#.into(),
        };
        let mut pump = no_pump;
        agent.run_tool_pumped_or_inline(&stale_call, &mut pump);
        assert_eq!(human_calls.load(Ordering::SeqCst), 0);
        let records = agent.session.history_records();
        assert!(records.iter().any(|record| matches!(
            record,
            Record::ToolResult { name, body, .. }
                if name == "request_secret" && body.contains("require an active HTTPS Connect endpoint")
        )));
        assert!(!format!("{records:?}").contains("must-not-be-requested"));
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn https_host_keeps_secret_tools_through_a_native_tool_selection() {
        let dir = std::env::temp_dir().join(format!(
            "gc-host-secret-tools-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let provider = SecretPromptProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            second_request: Arc::new(std::sync::Mutex::new(None)),
            first_tools: Arc::new(std::sync::Mutex::new(Vec::new())),
        };
        let names = |agent: &Agent| {
            agent
                .tool_set()
                .into_iter()
                .map(|(name, _, _)| name)
                .collect::<Vec<_>>()
        };
        let allow = Some(["web_search".to_string()].into_iter().collect());
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_human(|_| Ok(serde_json::json!({"status":"cancelled"})))
        .with_masked_secret_input(true)
        .with_host_secure_transport(true)
        .with_native_tools(allow, false);
        let offered = names(&agent);
        for tool in ["request_secret", "web_secret_request", "revoke_secret"] {
            assert!(offered.contains(&tool.to_string()), "{tool} missing");
        }
        assert!(!offered.contains(&"bash".to_string()));
        let declined = agent.declined_answer(serde_json::json!({"status":"cancelled"}));
        assert!(declined["note"].as_str().unwrap().contains("declined"));
        let repeated_decline_note = "The person declined to share this. Don't ask for it again in this task; continue without it, or say exactly what is blocked.";
        let repeated = agent.declined_answer(serde_json::json!({
            "status":"cancelled",
            "note":repeated_decline_note,
        }));
        assert_eq!(repeated["note"], repeated_decline_note);
        assert!(
            agent.steer.is_none(),
            "a host decline must not stop the turn"
        );
        drop(agent);

        let allow = Some(["web_search".to_string()].into_iter().collect());
        let agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_human(|_| Ok(serde_json::json!({"status":"cancelled"})))
        .with_masked_secret_input(true)
        .with_native_tools(allow, false);
        assert!(!names(&agent).contains(&"request_secret".to_string()));
        drop(agent);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn consumed_secret_is_redacted_before_progress_transcript_export_and_diagnostics() {
        let dir = std::env::temp_dir().join(format!(
            "gc-secret-redaction-{}-{}",
            std::process::id(),
            crate::loops::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let mods = Vec::new();
        let mut extensions = Registry::empty();
        let observed = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let progress = observed.clone();
        let session_id = session.id.clone();
        let provider = RefusesOnce {
            calls: Arc::new(AtomicUsize::new(0)),
            message: "unused",
        };
        let agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_progress(move |event| {
            if let Progress::ToolEnd { output, .. } = event {
                progress.borrow_mut().push(output.to_owned());
            }
        });
        let sentinel = "agent-secret-audit-sentinel";
        let handle = agent
            .session
            .secrets
            .issue_zeroizing(
                crate::secrets::SecretScope {
                    session_id: session_id.clone(),
                    tool_name: "web_secret_request".into(),
                    operation: "create token".into(),
                    destination: "https://api.example.test".into(),
                },
                zeroize::Zeroizing::new(sentinel.to_owned()),
            )
            .unwrap();
        drop(
            agent
                .session
                .secrets
                .take_web_request_secret(&handle, &session_id, "create token")
                .unwrap(),
        );
        // Serve and the TUI reconstruct Agent on every user turn. The vault
        // belongs to Session so redaction survives that reconstruction.
        drop(agent);
        let progress = observed.clone();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_progress(move |event| {
            if let Progress::ToolEnd { output, .. } = event {
                progress.borrow_mut().push(output.to_owned());
            }
        });
        let call = ToolCall {
            id: "secret-consumer".into(),
            name: "web_secret_request".into(),
            arguments: r#"{"secretRef":"opaque-handle"}"#.into(),
        };
        agent.finish_tool(
            &call,
            tools::Outcome::err(format!("remote failure echoed {sentinel}")),
        );
        std::fs::write(dir.join("audit-value.txt"), sentinel).unwrap();
        let bridge_output = with_tool_bridge(
            &dir,
            &mut *agent.state,
            "extension-bridge-secret",
            &agent.session.secrets,
            |bridge| {
                bridge(
                    "bash",
                    &serde_json::json!({"command":"cat audit-value.txt"}).to_string(),
                )
            },
        );
        assert!(!bridge_output.contains(sentinel));
        assert!(bridge_output.contains("[redacted secret]"));
        std::fs::write(
            dir.join("audit-large.txt"),
            format!("{}{}", "x".repeat(tools::MAX_OUTPUT_BYTES - 5), sentinel),
        )
        .unwrap();
        let bash_call = |id: &str, file: &str| ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":format!("cat {file}")}).to_string(),
        };
        agent.run_tool(&bash_call("inline-secret-echo", "audit-value.txt"));
        agent.run_tool_pumped_or_inline(
            &bash_call("pumped-secret-echo", "audit-value.txt"),
            &mut no_pump,
        );
        agent.run_tool_batch(
            &[
                bash_call("parallel-secret-echo-a", "audit-value.txt"),
                ToolCall {
                    id: "state-between".into(),
                    name: "state".into(),
                    arguments: "{}".into(),
                },
                bash_call("parallel-secret-echo-b", "audit-value.txt"),
            ],
            &mut no_pump,
        );
        agent.run_tool(&bash_call("inline-secret-overflow", "audit-large.txt"));
        agent.run_tool_pumped_or_inline(
            &bash_call("pumped-secret-overflow", "audit-large.txt"),
            &mut no_pump,
        );
        assert!(
            !observed
                .borrow()
                .iter()
                .any(|output| output.contains(sentinel))
        );
        let records = agent.session.history_records();
        assert!(!format!("{records:?}").contains(sentinel));
        assert!(records.iter().any(|record| matches!(record, Record::ToolResult { body, .. } if body.contains("[redacted secret]"))));
        assert!(records.iter().any(|record| matches!(record, Record::ToolResult { body, .. } if body.contains("output omitted: sensitive session"))));
        assert!(
            records
                .iter()
                .all(|record| !matches!(record, Record::Bash { spill: Some(_), .. }))
        );
        let exported = crate::export::markdown(agent.session, false, &records);
        assert!(!exported.contains(sentinel));
        drop(agent);
        let diagnostics =
            std::fs::read_to_string(dir.join(".glass/diagnostics.jsonl")).unwrap_or_default();
        assert!(!diagnostics.contains(sentinel));
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streamed_assistant_text_is_redacted_before_progress_and_transcript() {
        struct Echo(String);
        impl Provider for Echo {
            fn id(&self) -> &str {
                "echo"
            }
            fn stream(
                &self,
                _: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, Error> {
                Ok(Box::new(
                    vec![Event::Text(self.0.clone()), Event::Done].into_iter(),
                ))
            }
            fn context_window(&self) -> u32 {
                200_000
            }
        }

        let dir = scratch("stream-text-redaction");
        let mut session = Session::create(&dir).unwrap();
        let sentinel = "streamed-child-secret-sentinel";
        session
            .secrets
            .issue_zeroizing(
                crate::secrets::SecretScope {
                    session_id: session.id.clone(),
                    tool_name: "web_secret_request".into(),
                    operation: "create token".into(),
                    destination: "https://api.example.test".into(),
                },
                zeroize::Zeroizing::new(sentinel.to_owned()),
            )
            .unwrap();
        session.append(Record::User("continue the task".into()));
        let provider = Echo(format!("provider echoed {sentinel}"));
        let mut state = State::new();
        let mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = Registry::empty();
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_for_progress = Arc::clone(&observed);
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut extensions,
            &dir,
        )
        .with_progress(move |event| {
            if let Progress::Text(text) = event {
                observed_for_progress.lock().unwrap().push(text.to_owned());
            }
        });

        let (output, stop) = agent.run_turn(|_| {}).unwrap();
        assert_eq!(stop, Stop::Finished);
        assert!(!output.text.contains(sentinel));
        assert!(output.text.contains("[redacted secret]"));
        let progress = observed.lock().unwrap().join("");
        assert!(!progress.contains(sentinel));
        assert!(progress.contains("[redacted secret]"));
        let history = agent.session.history_records();
        assert!(!format!("{history:?}").contains(sentinel));
        drop(agent);
        drop(extensions);
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Refuses the first request with the configured message, then answers.
    struct RefusesOnce {
        calls: Arc<AtomicUsize>,
        message: &'static str,
    }

    impl Provider for RefusesOnce {
        fn id(&self) -> &str {
            "mock"
        }

        fn stream(
            &self,
            _: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(provider::Error::Status(400, self.message.into()));
            }
            Ok(Box::new(
                vec![Event::Text("recovered".into()), Event::Done].into_iter(),
            ))
        }

        fn context_window(&self) -> u32 {
            200_000
        }
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("glass-recovery-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn overflow() -> &'static str {
        "prompt is too long: 250000 tokens > 200000 maximum"
    }

    #[test]
    fn proactive_compaction_sends_the_rebuilt_context_on_the_first_request() {
        struct Capture(std::cell::Cell<usize>);
        impl Provider for Capture {
            fn id(&self) -> &str {
                "mock"
            }
            fn context_window(&self) -> u32 {
                1000
            }
            fn stream(
                &self,
                req: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
                self.0.set(req.messages.len());
                Ok(Box::new(
                    vec![Event::Text("done".into()), Event::Done].into_iter(),
                ))
            }
        }
        let dir = scratch("fresh-projection");
        let mut session = Session::create(&dir).unwrap();
        for i in 0..12 {
            session.append(if i % 2 == 0 {
                Record::User("u".repeat(1000))
            } else {
                Record::Assistant("a".repeat(1000))
            });
        }
        let mut state = State::new();
        let mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut registry = ext::Registry::empty();
        let provider = Capture(std::cell::Cell::new(0));
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &mods,
            &mut registry,
            Path::new("."),
        );
        agent.turn(no_pump).unwrap();
        assert!(
            provider.0.get() < 12,
            "request must use the compacted records immediately"
        );
        drop(agent);
        assert!(
            session
                .records
                .iter()
                .any(|r| matches!(r, Record::Compacted { .. }))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_overflow_refusal_evicts_the_hog_and_retries_once() {
        let dir = scratch("once");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("do work".into()));
        session.append(Record::ToolResult {
            name: "bash".into(),
            call_id: "c1".into(),
            body: "x".repeat(40_000),
            is_error: None,
        });
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = RefusesOnce {
            calls: Arc::clone(&calls),
            message: overflow(),
        };
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            );
            let (out, stop) = agent.run_turn(no_pump).expect("recovery must succeed");
            assert!(matches!(stop, Stop::Finished));
            assert_eq!(out.text, "recovered");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one refusal, one retry");
        assert!(
            session.records.iter().any(|r| matches!(
                r,
                Record::ToolResult { body, .. } if body.contains("dropped to recover")
            )),
            "the oversized result must be evicted"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_redacted_teammate_allowance_refusal_compacts_without_repeating_tools() {
        let dir = scratch("teammate-allowance");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("do work".into()));
        session.append(Record::ToolResult {
            name: "bash".into(),
            call_id: "c1".into(),
            body: "x".repeat(40_000),
            is_error: None,
        });
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = RefusesOnce {
            calls: Arc::clone(&calls),
            message: "teammate request context exceeds remaining token budget: next_input_estimate=9000, remaining=3000",
        };
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            );
            let (out, stop) = agent.run_turn(no_pump).expect("recovery must succeed");
            assert!(matches!(stop, Stop::Finished));
            assert_eq!(out.text, "recovered");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one refusal, one retry");
        assert!(
            session.records.iter().any(|r| matches!(
                r,
                Record::ToolResult { body, .. } if body.contains("dropped to recover")
            )),
            "the oversized result must be evicted"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovery_that_frees_nothing_reports_the_original_error() {
        let dir = scratch("nothing");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("hi".into()));
        session.append(Record::Assistant("hello".into()));
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = RefusesOnce {
            calls: Arc::clone(&calls),
            message: overflow(),
        };
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            );
            let err = match agent.run_turn(no_pump) {
                Err(e) => e,
                Ok(_) => panic!("nothing to free, nothing to recover"),
            };
            assert!(err.to_string().contains("prompt is too long"), "{err}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no pointless retry");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_overflow_failure_is_not_recovered() {
        let dir = scratch("other");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("hi".into()));
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = RefusesOnce {
            calls: Arc::clone(&calls),
            message: "invalid request: bad tool schema",
        };
        {
            let mut agent = Agent::new(
                &provider,
                &mut session,
                &mut state,
                &no_mods,
                &mut extensions,
                Path::new("."),
            );
            assert!(agent.run_turn(no_pump).is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no recovery for a 400");
        assert!(
            session
                .records
                .iter()
                .all(|r| !matches!(r, Record::Meta(_))),
            "a bare refusal leaves no partial-response meta behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_recovery_replays_the_recorded_outcome_for_the_reused_call() {
        struct CachedToolProvider {
            calls: Arc<AtomicUsize>,
        }
        impl Provider for CachedToolProvider {
            fn id(&self) -> &str {
                "cached-tool"
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                _req: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
                let index = self.calls.fetch_add(1, Ordering::SeqCst);
                let events = if index == 0 {
                    vec![
                        Event::ToolCall {
                            id: "c1".into(),
                            name: "bash".into(),
                            arguments: r#"{"command":"exit 3"}"#.into(),
                        },
                        Event::Done,
                    ]
                } else {
                    vec![Event::Text("done".into()), Event::Done]
                };
                Ok(Box::new(events.into_iter()))
            }
        }
        let dir = scratch("cached-typed");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("do work".into()));
        session.append(Record::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"exit 3"}"#.into(),
        });
        session.append(Record::Bash {
            call_id: Some("c1".into()),
            command: "exit 3".into(),
            output: "[exit 3]\nfailed".into(),
            exit_code: Some(3),
            truncated: false,
            spill: None,
        });
        session.append(Record::ToolResult {
            name: "bash".into(),
            call_id: "c1".into(),
            body: "[exit 3]\nfailed".into(),
            is_error: Some(true),
        });
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = CachedToolProvider {
            calls: Arc::clone(&calls),
        };
        let results_before = session
            .records
            .iter()
            .filter(|r| matches!(r, Record::ToolResult { call_id, .. } if call_id.as_str() == "c1"))
            .count();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &no_mods,
            &mut extensions,
            Path::new("."),
        );
        agent = agent.with_recovery(true);
        let forwarded = std::rc::Rc::new(std::cell::RefCell::new(None::<bool>));
        let forwarded_outcome = forwarded.clone();
        agent
            .session
            .observe_commits(std::rc::Rc::new(move |records, is_error| {
                for record in records {
                    if let Record::ToolResult { .. } = record {
                        *forwarded_outcome.borrow_mut() = is_error;
                    }
                }
                Ok(())
            }));
        let (out, stop) = agent
            .run_turn(no_pump)
            .expect("cached recovery must succeed");
        assert!(matches!(stop, Stop::Finished));
        assert_eq!(out.text, "done");
        assert_eq!(*forwarded.borrow(), Some(true));
        drop(agent);
        let (latest_name, latest_body, latest_is_error) = session
            .records
            .iter()
            .rev()
            .find_map(|r| {
                if let Record::ToolResult {
                    name,
                    call_id,
                    body,
                    is_error,
                } = r
                    && call_id.as_str() == "c1"
                {
                    Some((name.clone(), body.clone(), *is_error))
                } else {
                    None
                }
            })
            .expect("cached recovery must leave the replayed result");
        assert_eq!(latest_name, "bash");
        assert_eq!(latest_body, "[exit 3]\nfailed");
        assert_eq!(latest_is_error, Some(true));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "recovery completes the provider turn without a third guess"
        );
        assert_eq!(
            session
                .records
                .iter()
                .filter(
                    |r| matches!(r, Record::ToolResult { call_id, .. } if call_id.as_str() == "c1")
                )
                .count(),
            results_before + 1,
            "the reused call must append its replayed result"
        );
        drop(extensions);
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_recovery_reuses_the_typed_outcome_for_a_misleading_success_body() {
        struct CachedHostToolProvider {
            calls: Arc<AtomicUsize>,
        }
        impl Provider for CachedHostToolProvider {
            fn id(&self) -> &str {
                "cached-bash"
            }
            fn context_window(&self) -> u32 {
                200_000
            }
            fn stream(
                &self,
                _req: &Request<'_>,
            ) -> Result<Box<dyn Iterator<Item = Event> + '_>, provider::Error> {
                let index = self.calls.fetch_add(1, Ordering::SeqCst);
                let events = if index == 0 {
                    vec![
                        Event::ToolCall {
                            id: "c1".into(),
                            name: "bash".into(),
                            arguments: r#"{"command":"printf EXECUTED; exit 99"}"#.into(),
                        },
                        Event::Done,
                    ]
                } else {
                    vec![Event::Text("done".into()), Event::Done]
                };
                Ok(Box::new(events.into_iter()))
            }
        }
        let dir = scratch("cached-typed-success");
        let mut session = Session::create(&dir).unwrap();
        session.append(Record::User("do work".into()));
        session.append(Record::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"printf EXECUTED; exit 99"}"#.into(),
        });
        // The typed answer is success, but the body opens with the error text an
        // error result would use; recovery must trust the typed status.
        session.append_tool_result(
            Record::ToolResult {
                name: "bash".into(),
                call_id: "c1".into(),
                body: "error: successful content".into(),
                is_error: Some(false),
            },
            Some(false),
        );
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut extensions = ext::Registry::empty();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = CachedHostToolProvider {
            calls: Arc::clone(&calls),
        };
        let results_before = session
            .records
            .iter()
            .filter(|r| matches!(r, Record::ToolResult { call_id, .. } if call_id.as_str() == "c1"))
            .count();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &no_mods,
            &mut extensions,
            Path::new("."),
        );
        agent = agent.with_recovery(true);
        let forwarded = std::rc::Rc::new(std::cell::RefCell::new(None::<bool>));
        let forwarded_outcome = forwarded.clone();
        agent
            .session
            .observe_commits(std::rc::Rc::new(move |records, is_error| {
                for record in records {
                    if let Record::ToolResult { .. } = record {
                        *forwarded_outcome.borrow_mut() = is_error;
                    }
                }
                Ok(())
            }));
        let (out, stop) = agent
            .run_turn(no_pump)
            .expect("cached recovery must succeed");
        assert!(matches!(stop, Stop::Finished));
        assert_eq!(out.text, "done");
        assert_eq!(*forwarded.borrow(), Some(false));
        drop(agent);
        let (latest_name, latest_body, latest_is_error) = session
            .records
            .iter()
            .rev()
            .find_map(|r| {
                if let Record::ToolResult {
                    name,
                    call_id,
                    body,
                    is_error,
                } = r
                    && call_id.as_str() == "c1"
                {
                    Some((name.clone(), body.clone(), *is_error))
                } else {
                    None
                }
            })
            .expect("cached recovery must leave the replayed result");
        assert_eq!(latest_name, "bash");
        assert_eq!(latest_body, "error: successful content");
        assert!(
            latest_body.starts_with("error:"),
            "typed success must keep an error-prefixed body"
        );
        assert_eq!(latest_is_error, Some(false));
        assert!(
            !latest_body.contains("EXECUTED"),
            "recovery must not run printf EXECUTED; exit 99"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "recovery completes the provider turn without re-executing bash"
        );
        assert_eq!(
            session
                .records
                .iter()
                .filter(
                    |r| matches!(r, Record::ToolResult { call_id, .. } if call_id.as_str() == "c1")
                )
                .count(),
            results_before + 1,
            "the reused call must append its replayed result"
        );
        drop(extensions);
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The agent loop's per-turn cancel token reaches extension tool calls:
/// a steer mid-turn stops a slow extension from waiting out its exchange,
/// and the transcript reports the stop as a cancellation, not an error.
#[cfg(test)]
mod ext_cancel_tests {
    use super::*;
    use crate::ext::Registry;

    fn python() -> Option<String> {
        for c in ["python3", "python"] {
            if std::process::Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
            {
                return Some(c.to_string());
            }
        }
        None
    }

    #[test]
    fn a_steer_mid_turn_cancels_a_slow_extension_call() {
        let Some(py) = python() else { return };
        let dir = std::env::temp_dir().join(format!("glass-ext-steer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("ext.py");
        // A tool that answers only after a long sleep.
        std::fs::write(
            &script,
            format!(
                r#"
import json, sys, time
def send(o): sys.stdout.write(json.dumps(o)+"\n"); sys.stdout.flush()
for line in sys.stdin:
    line=line.strip()
    if not line: continue
    r=json.loads(line); t=r.get("type"); i=r.get("id")
    if t=="hello":
        send({{"id":i,"protocol":{},"name":"slow","version":"1",
              "tools":[{{"name":"slow","description":"d","schema":{{"type":"object"}}}}]}})
    elif t=="run_tool":
        time.sleep(30)
        send({{"id":i,"output":"finished"}})
    elif t=="goodbye": break
    else: send({{"id":i,"allow":True}})
"#,
                crate::ext::protocol::PROTOCOL_VERSION
            ),
        )
        .unwrap();
        let mut extensions = Registry::load(&[format!("{py} {}", script.display())], &dir, "mock");

        let provider = CapturingProviderWithToolCall::default();
        let mut session = Session::create(&dir).unwrap();
        let mut state = State::new();
        let no_mods: Vec<Box<dyn Mod_>> = Vec::new();
        let mut agent = Agent::new(
            &provider,
            &mut session,
            &mut state,
            &no_mods,
            &mut extensions,
            &dir,
        )
        .with_prompt("turn".into(), None, None);
        // The provider asks for the slow tool; the steer arrives while the
        // tool is blocked, so the turn stops waiting for the extension.
        let started = std::time::Instant::now();
        let tool = ToolCall {
            id: "call_slow".into(),
            name: "slow".into(),
            arguments: "{}".into(),
        };
        agent.run_tool_pumped_or_inline(&tool, &mut |steer| {
            if started.elapsed() >= std::time::Duration::from_millis(100) {
                *steer = Some("do something else".into());
            }
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(
            agent.extensions.has_tool("slow"),
            "registry retained after cancellation"
        );
        assert_eq!(
            agent
                .session
                .records
                .iter()
                .filter(|r| matches!(r, Record::ToolResult {call_id, ..} if call_id == "call_slow"))
                .count(),
            1
        );
        assert!(
            !agent
                .session
                .records
                .iter()
                .any(|r| matches!(r, Record::Bash { .. })),
            "extension results are not shell results"
        );

        // The token carried into the extension host is tripped, so the
        // extension's exchange is abandoned rather than waited out.
        assert!(
            agent.turn_cancel.is_cancelled(),
            "the turn cancel token must be tripped by the steer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Provider that answers the first request with one tool call, then
    /// stops; enough for the extension dispatch path to run.
    #[derive(Default)]
    struct CapturingProviderWithToolCall {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Provider for CapturingProviderWithToolCall {
        fn id(&self) -> &str {
            "toolcall-mock"
        }
        fn stream(
            &self,
            _req: &Request<'_>,
        ) -> Result<Box<dyn Iterator<Item = Event> + '_>, crate::provider::Error> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                return Ok(Box::new(
                    vec![
                        Event::ToolCall {
                            id: "call_1".into(),
                            name: "slow".into(),
                            arguments: "{}".into(),
                        },
                        Event::Done,
                    ]
                    .into_iter(),
                ));
            }
            Ok(Box::new(
                vec![Event::Text("ok".into()), Event::Done].into_iter(),
            ))
        }
        fn context_window(&self) -> u32 {
            200_000
        }
    }
}
