//! Glass Core resident harness adapter.
//!
//! Glass Dev drives the `glass-core` engine over its negotiated mixed-tool
//! JSON-RPC runtime (`glass-core runtime`). Core owns provider and session
//! state plus its native coding tools; Glass routes only Glass integrations.
//!
//! Glass Core is the resident agent engine; see [`crate::resident_harness`].

use crate::agents::ResidentAgentBroker;
use crate::development::{DevelopmentError, DevelopmentResult, ToolAuthorization, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::{Zeroize, Zeroizing};

/// Protocol version Glass Dev speaks to `glass-core runtime`.
pub const GLASS_CORE_PROTOCOL_VERSION: u64 = 2;
/// `glass-core` rejects frames larger than one mebibyte in either direction.
const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Bounded result text returned to the engine for one host tool call.
const TOOL_RESULT_BYTES: usize = 512 * 1024;
const EVENT_CAPACITY: usize = 256;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const SECRET_INPUT_MAX_BYTES: usize = 4096;
const SECRET_INPUT_MAX_TTL: Duration = Duration::from_secs(120);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const BROWSER_TOOL_SETTLEMENT_GRACE: Duration = Duration::from_secs(10);
/// Environment override for the `glass-core` executable.
pub const GLASS_CORE_BINARY_ENV: &str = "GLASS_CORE_BINARY";
/// Executable basenames searched on `PATH`, in order.
pub const GLASS_CORE_BINARY_CANDIDATES: [&str; 1] = ["glass-core"];
/// Glass-authored collaboration brief handed to every resident session.
const SYSTEM_INSTRUCTIONS: &str = include_str!("../assets/glass-core-system.md");

/// Optional privacy-safe phase trace for a stalled Core runtime. It records
/// only static frame classes, byte counts, and queue/write/dispatch durations.
fn trace_runtime_frame(
    component: &str,
    phase: &str,
    class: &str,
    bytes: usize,
    elapsed_us: Option<u128>,
    correlation_hash: Option<String>,
) {
    let Some(path) = std::env::var_os("GLASS_RUNTIME_DIAGNOSTIC_TRACE") else {
        return;
    };
    let path = std::path::PathBuf::from(path).with_extension(format!("{component}.jsonl"));
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = file.metadata() {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = file.set_permissions(permissions);
        }
    }
    let mut record = json!({
        "component": component,
        "phase": phase,
        "class": class,
        "bytes": bytes,
        "elapsed_us": elapsed_us,
    });
    if let Some(correlation_hash) = correlation_hash {
        record["correlation_hash"] = json!(correlation_hash);
    }
    let _ = writeln!(file, "{record}");
}

fn runtime_correlation_hash(value: &Value) -> Option<String> {
    let id = value
        .get("id")
        .or_else(|| value.pointer("/params/turnId"))
        .or_else(|| value.pointer("/params/id"))?;
    Some(format!("{:x}", Sha256::digest(id.to_string().as_bytes())))
}

fn core_frame_class(value: &Value) -> &'static str {
    match value.get("method").and_then(Value::as_str) {
        Some("runtime/event") => match value.pointer("/params/type").and_then(Value::as_str) {
            Some("usage") => "event:usage",
            Some("settled") => "event:settled",
            Some("text") => "event:text",
            Some("reasoning") => "event:reasoning",
            Some("tool_start") => "event:tool_start",
            Some("tool_end") => "event:tool_end",
            Some("tool_progress") => "event:tool_progress",
            Some("turn_start") => "event:turn_start",
            _ => "event:other",
        },
        Some("tool/execute") => "host_tool_request",
        Some(_) => "rpc_request",
        None if value.get("id").is_some() && value.get("error").is_some() => "rpc_error",
        None if value.get("id").is_some() => "rpc_response",
        _ => "other",
    }
}

/// Readiness state of one Glass Core component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CoreReadinessState {
    /// Component is present and usable.
    Ready,
    /// Component was not found.
    Missing,
    /// Component exists but does not satisfy the negotiated surface.
    Incompatible,
    /// Component exists but has no usable provider configuration.
    Unauthenticated,
    /// Component exists but could not be inspected.
    Unknown,
}

/// One probed Glass Core component.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreReadinessComponent {
    /// Probe outcome.
    pub state: CoreReadinessState,
    /// Reported version, when the component exposes one.
    pub version: Option<String>,
    /// Resolved executable path, when found.
    pub path: Option<PathBuf>,
    /// Human-readable explanation of the outcome.
    pub detail: String,
}

/// Resident harness readiness for the Glass Core engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreReadiness {
    /// True when the engine can start a resident session.
    pub ready: bool,
    /// `glass-core` executable probe.
    pub binary: CoreReadinessComponent,
    /// Runtime protocol probe.
    pub protocol: CoreReadinessComponent,
    /// Provider configuration probe.
    pub authentication: CoreReadinessComponent,
    /// Selected provider, when reported.
    pub provider: Option<String>,
    /// Selected model, when reported.
    pub model: Option<String>,
    /// Newest stored session id for this workspace, when any.
    pub session: Option<String>,
    /// Directory holding Glass Core session records.
    pub storage_dir: PathBuf,
    /// Ordered repair steps for the current state.
    pub remediation: Vec<String>,
}

/// Options for one resident Glass Core session.
#[derive(Clone, Default)]
pub struct CoreRuntimeOptions {
    /// Use only Core's native tools in an isolated task checkout.
    pub native_only: bool,
    /// Directory holding Glass Core session records.
    pub session_dir: PathBuf,
    /// Display name stored with the session.
    pub name: Option<String>,
    /// Model id selected for the session.
    pub model: Option<String>,
    /// Thinking level requested by the caller. Glass Core selects reasoning
    /// budgets per model, so the value is reported rather than forced.
    pub thinking: Option<String>,
    /// Authoritative resident daemon broker used when no local executor exists.
    pub broker: Option<ResidentAgentBroker>,
    /// Executes Glass integration calls inside the resident workspace.
    pub local_tool_executor: Option<crate::resident_harness::AgentToolExecutor>,
    /// Extra instructions appended to the Glass collaboration brief.
    pub additional_system_prompt: Option<String>,
    /// Resume the newest stored session for this workspace.
    pub resume: bool,
    /// Resume this exact persisted session during Glass thread recovery.
    pub resume_session_id: Option<String>,
    /// Canonical append-only Core journal selected from a shared project
    /// conversation catalog. When present it disambiguates IDs across stores.
    pub resume_session_path: Option<PathBuf>,
    /// Session id to fork from, when the caller wants a branch.
    pub fork_from: Option<PathBuf>,
    /// Explicit compatible `glass-core` executable. If unset, Glass checks
    /// explicit options, `GLASS_CORE_BINARY`, its adjacent Core package binary,
    /// then `PATH`.
    pub binary: Option<PathBuf>,
    /// Extra argv passed before the `runtime` subcommand.
    pub binary_args: Vec<String>,
}

impl std::fmt::Debug for CoreRuntimeOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CoreRuntimeOptions")
            .field("session_dir", &self.session_dir)
            .field("name", &self.name)
            .field("model", &self.model)
            .field("thinking", &self.thinking)
            .field("broker", &self.broker)
            .field(
                "local_tool_executor",
                &self.local_tool_executor.as_ref().map(|_| "configured"),
            )
            .field("additional_system_prompt", &self.additional_system_prompt)
            .field("resume", &self.resume)
            .field("resume_session_id", &self.resume_session_id)
            .field("resume_session_path", &self.resume_session_path)
            .field("fork_from", &self.fork_from)
            .field("binary", &self.binary)
            .field("binary_args", &self.binary_args)
            .finish()
    }
}

/// One resident Glass Core engine process.
pub(crate) struct GlassCoreRuntime {
    child: Child,
    input: ChildStdin,
    output: Receiver<Result<Value, String>>,
    root: PathBuf,
    native_only: bool,
    storage_dir: PathBuf,
    session_id: String,
    session_path: PathBuf,
    broker: Option<ResidentAgentBroker>,
    local_tool_executor: Option<crate::resident_harness::AgentToolExecutor>,
    browser_tool_in_flight: Arc<AtomicBool>,
    next_id: u64,
    host_events: VecDeque<Value>,
    startup_events: Vec<Value>,
    pending_operations: HashMap<String, String>,
    pending_command_names: HashMap<String, String>,
    pending_secret_inputs: HashMap<String, crate::resident_harness::ResidentSecretInputRequest>,
    pending_approval_inputs: HashMap<String, crate::resident_harness::ResidentApprovalInputRequest>,
    active_turn: Option<Value>,
}

impl std::fmt::Debug for GlassCoreRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GlassCoreRuntime")
            .field("pid", &self.child.id())
            .field("root", &self.root)
            .field("session", &self.session_id)
            .finish_non_exhaustive()
    }
}

fn browser_host_tool_timeout(call: &ToolCall) -> Option<Duration> {
    let seconds = match call.name.as_str() {
        "glass.browser.navigate" => call
            .arguments
            .get("timeoutSeconds")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 180)
            .saturating_add(BROWSER_TOOL_SETTLEMENT_GRACE.as_secs()),
        "glass.browser.start" | "glass.browser.reconnect" => 120,
        "glass.browser.stop" => 30,
        "glass.browser.state" | "glass.browser.targets" => 15,
        name if name.starts_with("glass.browser.") => 60,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

fn execute_host_tool(
    executor: Option<crate::resident_harness::AgentToolExecutor>,
    broker: Option<ResidentAgentBroker>,
    call: &ToolCall,
    root: &Path,
    authorization: ToolAuthorization,
) -> DevelopmentResult<Value> {
    if let Some(executor) = executor {
        return executor(call, authorization);
    }
    match broker {
        Some(broker) => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build()
                .map_err(DevelopmentError::Io)?;
            runtime
                .block_on(crate::daemon::forward_resident_tool_call_with_context(
                    &broker,
                    call,
                    root,
                    &authorization,
                ))
                .map_err(|error| DevelopmentError::Process(error.to_string()))
        }
        None => Err(DevelopmentError::Process(
            "resident Glass Core has no authoritative Glass daemon broker".into(),
        )),
    }
}

fn execute_host_tool_bounded(
    executor: Option<crate::resident_harness::AgentToolExecutor>,
    broker: Option<ResidentAgentBroker>,
    call: &ToolCall,
    root: &Path,
    authorization: ToolAuthorization,
    timeout: Duration,
    in_flight: Arc<AtomicBool>,
) -> DevelopmentResult<Value> {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(DevelopmentError::Process(
            "a previous Glass browser tool is still running with an unconfirmed result; inspect the browser state before retrying".into(),
        ));
    }
    let call = call.clone();
    let call_name = call.name.clone();
    let root = root.to_path_buf();
    let worker_in_flight = Arc::clone(&in_flight);
    let (sender, receiver) = mpsc::sync_channel(1);
    let spawn_result = thread::Builder::new()
        .name("glass-core-browser-tool".into())
        .spawn(move || {
            let reset = BrowserHostToolInFlight(worker_in_flight);
            let result = execute_host_tool(executor, broker, &call, &root, authorization);
            drop(reset);
            let _ = sender.send(result);
        });
    if let Err(error) = spawn_result {
        in_flight.store(false, Ordering::Release);
        return Err(DevelopmentError::Process(error.to_string()));
    }

    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(DevelopmentError::Process(format!(
            "Glass browser tool {} did not settle within {}s; completion is unconfirmed. Inspect the browser state before retrying.",
            call_name,
            timeout.as_secs()
        ))),
        Err(RecvTimeoutError::Disconnected) => Err(DevelopmentError::Process(format!(
            "Glass browser tool {} ended without returning a result",
            call_name
        ))),
    }
}

struct BrowserHostToolInFlight(Arc<AtomicBool>);

impl Drop for BrowserHostToolInFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl GlassCoreRuntime {
    /// Start one `glass-core runtime` process and open a mixed-tool session.
    pub(crate) fn spawn(root: &Path, options: CoreRuntimeOptions) -> DevelopmentResult<Self> {
        let root = fs::canonicalize(root)?;
        fs::create_dir_all(&options.session_dir)?;
        let storage_root = options
            .resume_session_path
            .as_ref()
            .and_then(|path| path.parent())
            .unwrap_or(&options.session_dir);
        fs::create_dir_all(storage_root)?;
        let storage_dir = fs::canonicalize(storage_root)?;
        let binary = resolve_core_binary(options.binary.as_deref())?;

        let mut command = Command::new(&binary);
        command.args(&options.binary_args).arg("runtime");
        command
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The resident Core runtime shares Glass's terminal while the
            // TUI owns the alternate screen. Keep child diagnostics off the
            // terminal; protocol errors are surfaced through the runtime
            // channel and the selected conversation instead.
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|error| {
            DevelopmentError::Process(format!(
                "failed to start the Glass Core runtime at {}: {error}",
                binary.display()
            ))
        })?;
        let input = child.stdin.take().ok_or_else(|| {
            DevelopmentError::Process("Glass Core runtime stdin is unavailable".into())
        })?;
        let output_stream = child.stdout.take().ok_or_else(|| {
            DevelopmentError::Process("Glass Core runtime stdout is unavailable".into())
        })?;
        let (sender, output) = mpsc::sync_channel(EVENT_CAPACITY);
        thread::Builder::new()
            .name("glass-core-runtime-output".into())
            .spawn(move || read_frames(output_stream, sender))?;

        let mut runtime = Self {
            child,
            input,
            output,
            root: root.clone(),
            native_only: options.native_only,
            storage_dir,
            session_id: String::new(),
            session_path: PathBuf::new(),
            broker: options.broker.clone(),
            local_tool_executor: options.local_tool_executor.clone(),
            browser_tool_in_flight: Arc::new(AtomicBool::new(false)),
            next_id: 1,
            host_events: VecDeque::new(),
            startup_events: Vec::new(),
            pending_operations: HashMap::new(),
            pending_command_names: HashMap::new(),
            pending_secret_inputs: HashMap::new(),
            pending_approval_inputs: HashMap::new(),
            active_turn: None,
        };
        runtime.initialize()?;
        runtime.open_session(&root, &options)?;
        if runtime.session_path.as_os_str().is_empty() {
            runtime.session_path = options
                .resume_session_path
                .as_ref()
                .map(|path| {
                    path.canonicalize().or_else(|error| {
                        (error.kind() == std::io::ErrorKind::NotFound)
                            .then(|| path.clone())
                            .ok_or(error)
                    })
                })
                .transpose()
                .map_err(DevelopmentError::Io)?
                .unwrap_or_else(|| {
                    runtime
                        .storage_dir
                        .join(format!("{}.jsonl", runtime.session_id))
                });
        }
        if options.resume || options.resume_session_id.is_some() {
            let id = runtime.send_request(
                "session/tools",
                json!({"sessionId":runtime.session_id,"tools":runtime_tool_catalog()}),
            )?;
            runtime.wait_response(&id, STARTUP_TIMEOUT)?;
        }
        Ok(runtime)
    }

    /// Session id assigned by the engine.
    ///
    /// Resident session state reaches the terminal through conversation
    /// events; this accessor exists for the adapter contract tests.
    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn session_path(&self) -> &Path {
        &self.session_path
    }

    fn initialize(&mut self) -> DevelopmentResult<()> {
        let id = self.send_request(
            "initialize",
            json!({
                "protocolVersion": GLASS_CORE_PROTOCOL_VERSION,
                "requiredCapabilities": ["mixedTools", "maskedSecretInput", "actionApproval"],
                "storageDir": self.storage_dir,
            }),
        )?;
        let result = self.wait_response(&id, STARTUP_TIMEOUT)?;
        let protocol = result
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .unwrap_or_default();
        if protocol != GLASS_CORE_PROTOCOL_VERSION {
            return Err(DevelopmentError::Process(format!(
                "Glass Core runtime protocol {protocol} is not supported"
            )));
        }
        if !result
            .pointer("/capabilities/mixedTools")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(DevelopmentError::Process(
                "Glass Core runtime does not advertise mixed Core/Glass tool ownership (protocol v2 required)".into(),
            ));
        }
        if !result
            .pointer("/capabilities/maskedSecretInput")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(DevelopmentError::Process(
                "Glass Core runtime does not support the masked secret input channel".into(),
            ));
        }
        if !result
            .pointer("/capabilities/actionApproval")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(DevelopmentError::Process(
                "Glass Core runtime does not support action approval input".into(),
            ));
        }
        Ok(())
    }

    fn open_session(&mut self, root: &Path, options: &CoreRuntimeOptions) -> DevelopmentResult<()> {
        let tool_mode = if self.native_only { "local" } else { "mixed" };
        if let Some(session) = options.resume_session_id.as_deref() {
            if session.is_empty() || session.len() > 256 || session.chars().any(char::is_control) {
                return Err(DevelopmentError::InvalidInput(
                    "invalid persisted Core session reference".into(),
                ));
            }
            let mut request = json!({"sessionId": session, "expectedToolMode": tool_mode});
            if let Some(path) = &options.resume_session_path {
                request["sourcePath"] = json!(path);
                request["cwd"] = json!(root);
                request["toolMode"] = json!(tool_mode);
                request["tools"] = json!(self.integration_catalog());
                request["creationOrigin"] = json!("glass");
            }
            let id = self.send_request("session/resume", request)?;
            let result = self.wait_response(&id, STARTUP_TIMEOUT)?;
            let resumed = result
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if resumed != session {
                return Err(DevelopmentError::Process(
                    "Glass Core resumed a different session than the stored thread reference"
                        .into(),
                ));
            }
            self.session_id = session.to_owned();

            let id = self.send_request("session/describe", json!({"sessionId": session}))?;
            let description = self.wait_response(&id, STARTUP_TIMEOUT)?;
            if description.get("sessionId").and_then(Value::as_str) != Some(session) {
                return Err(DevelopmentError::Process(
                    "Glass Core session/describe returned a different session ID".into(),
                ));
            }
            if description.get("toolMode").and_then(Value::as_str) != Some(tool_mode) {
                return Err(DevelopmentError::Process(
                    "stored Core session uses a different tool mode".into(),
                ));
            }
            let described_root =
                description
                    .get("cwd")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        DevelopmentError::Process("stored Core session has no project cwd".into())
                    })?;
            let described_root = fs::canonicalize(described_root).map_err(|error| {
                DevelopmentError::Process(format!(
                    "stored Core session project cwd is unavailable: {error}"
                ))
            })?;
            if described_root != root {
                return Err(DevelopmentError::Process(
                    "stored Core session belongs to a different project directory".into(),
                ));
            }
            self.startup_events = self.read_session_transcript(session)?;
            return Ok(());
        }
        if options.resume
            && let Some((session, source_path)) = self.newest_workspace_session(root)?
        {
            let id = self.send_request(
                "session/resume",
                json!({"sessionId": session, "expectedToolMode": tool_mode,
                    "sourcePath":source_path,"cwd":root,"toolMode":tool_mode,
                    "tools":self.integration_catalog()}),
            )?;
            let result = self.wait_response(&id, STARTUP_TIMEOUT)?;
            if result.get("sessionId").and_then(Value::as_str) != Some(session.as_str()) {
                return Err(DevelopmentError::Process(
                    "Glass Core resumed a different conversation".into(),
                ));
            }
            self.session_id = session.clone();
            self.session_path = source_path;
            self.startup_events = self.read_session_transcript(&session)?;
            return Ok(());
        }
        let id = self.send_request("session/new", self.session_params(root, options))?;
        let result = self.wait_response(&id, STARTUP_TIMEOUT)?;
        self.session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                DevelopmentError::Process("Glass Core session/new returned no sessionId".into())
            })?
            .to_string();
        if let Some(name) = &options.name {
            let id = self.send_request(
                "session/name",
                json!({"sessionId": self.session_id, "name": name}),
            )?;
            self.wait_response(&id, STARTUP_TIMEOUT)?;
        }
        if let Some(fork) = &options.fork_from {
            let parent = session_id_from_path(fork);
            if parent.is_empty() {
                self.host_events.push_back(json!({
                    "type": "notice",
                    "text": "Glass Core · no session reference to fork; started a fresh session.",
                }));
            } else {
                let id = self.send_request(
                    "session/fork",
                    json!({"sessionId": parent, "throughTurn": Value::Null}),
                );
                match id {
                    Ok(id) => {
                        if let Ok(result) = self.wait_response(&id, STARTUP_TIMEOUT) {
                            let forked = result
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            self.host_events.push_back(json!({
                                "type": "notice",
                                "text": format!(
                                    "Glass Core · branched session {} from {}",
                                    forked.as_deref().unwrap_or("(unnamed)"),
                                    parent
                                ),
                                "forkedSessionId": forked,
                            }));
                        }
                    }
                    Err(error) => self.host_events.push_back(json!({
                        "type": "notice",
                        "text": format!("Glass Core · could not branch the requested session: {error}"),
                    })),
                }
            }
        }
        Ok(())
    }

    fn read_session_transcript(&mut self, session: &str) -> DevelopmentResult<Vec<Value>> {
        const MAX_RECOVERED_ENTRIES: usize = 2_000;
        const MAX_RECOVERED_BYTES: usize = 2 * 1024 * 1024;
        const MAX_ENTRY_PAGES: usize = 100;
        let mut cursor = 0_u64;
        let mut pages = 0_usize;
        let mut events = Vec::new();
        let mut total_bytes = 0_usize;
        let mut truncated = false;
        loop {
            if pages >= MAX_ENTRY_PAGES {
                return Err(DevelopmentError::Process(
                    "Glass Core session/entries exceeded the recovery page limit".into(),
                ));
            }
            pages += 1;
            let id = self.send_request(
                "session/entries",
                json!({"sessionId":session,"cursor":cursor,"limit":100}),
            )?;
            let page = self.wait_response(&id, STARTUP_TIMEOUT)?;
            let entries = page
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    DevelopmentError::Process(
                        "Glass Core session/entries returned no entry list".into(),
                    )
                })?;
            for entry in entries {
                if events.len() >= MAX_RECOVERED_ENTRIES {
                    truncated = true;
                    break;
                }
                let entry_bytes = entry.to_string().len();
                if total_bytes.saturating_add(entry_bytes) > MAX_RECOVERED_BYTES {
                    truncated = true;
                    break;
                }
                total_bytes += entry_bytes;
                let Some(entry_id) = entry.get("entryId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(record) = entry.get("record") else {
                    continue;
                };
                let kind = record.get("k").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "user" => {
                        if let Some(text) = record.get("t").and_then(Value::as_str) {
                            events.push(json!({"type":"user","text":text,"entryId":entry_id}));
                        }
                    }
                    "assistant" => {
                        if let Some(text) = record.get("t").and_then(Value::as_str) {
                            events
                                .push(json!({"type":"message_end","text":text,"entryId":entry_id}));
                        }
                    }
                    "call" => {
                        let call_id = record.get("id").and_then(Value::as_str).unwrap_or("");
                        if call_id.is_empty() {
                            continue;
                        }
                        let arguments = record.get("args").cloned().unwrap_or(Value::Null);
                        let command = arguments
                            .get("command")
                            .or_else(|| arguments.get("cmd"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| arguments.to_string());
                        events.push(json!({"type":"tool_execution_start","callId":call_id,
                            "name":record.get("name").and_then(Value::as_str).unwrap_or("tool"),
                            "command":command,"arguments":arguments,"entryId":entry_id}));
                    }
                    "tool" => {
                        let call_id = record.get("id").and_then(Value::as_str).unwrap_or("");
                        if call_id.is_empty() {
                            continue;
                        }
                        events.push(json!({"type":"tool_execution_end","callId":call_id,
                            "text":record.get("t").and_then(Value::as_str).unwrap_or(""),
                            "isError":false,"entryId":entry_id}));
                    }
                    "bash" => {
                        let call_id = record.get("id").and_then(Value::as_str).unwrap_or("");
                        if call_id.is_empty() {
                            continue;
                        }
                        events.push(json!({"type":"tool_execution_start","callId":call_id,
                            "name":"bash","command":record.get("cmd").and_then(Value::as_str).unwrap_or(""),
                            "entryId":entry_id}));
                        events.push(json!({"type":"tool_execution_end","callId":call_id,
                            "text":record.get("out").and_then(Value::as_str).unwrap_or(""),
                            "isError":record.get("code").and_then(Value::as_i64).is_some_and(|code| code != 0),
                            "entryId":entry_id}));
                    }
                    "system" => {
                        if let Some(text) = record.get("t").and_then(Value::as_str) {
                            events.push(json!({"type":"notice","text":text,"entryId":entry_id}));
                        }
                    }
                    _ => {}
                }
            }
            if truncated
                || !page
                    .get("hasMore")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                break;
            }
            let next = page.get("cursor").and_then(Value::as_u64).ok_or_else(|| {
                DevelopmentError::Process("Glass Core session/entries returned no cursor".into())
            })?;
            if next <= cursor {
                return Err(DevelopmentError::Process(
                    "Glass Core session/entries cursor did not advance".into(),
                ));
            }
            cursor = next;
        }
        if truncated {
            events.push(json!({
                "type":"notice",
                "text":"Core transcript recovery reached Glass's display bound; older entries are not shown."
            }));
        }
        Ok(events)
    }

    pub(crate) fn take_startup_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.startup_events)
    }

    fn integration_catalog(&self) -> Vec<Value> {
        if self.native_only {
            Vec::new()
        } else {
            runtime_tool_catalog()
        }
    }

    fn session_params(&self, root: &Path, options: &CoreRuntimeOptions) -> Value {
        let tools = self.integration_catalog();
        let mut params = json!({
            "cwd": root,
            "toolMode": if self.native_only { "local" } else { "mixed" },
            "creationOrigin": "glass",
            "tools": tools,
            "instructions": instructions(options),
        });
        if let Some(path) = &options.resume_session_path {
            params["sourcePath"] = json!(path);
        }
        if let Some(model) = &options.model {
            params["model"] = json!(model);
        }
        params
    }

    /// Newest stored session whose recorded `cwd` is this workspace.
    ///
    /// Session ids are creation-ordered, and `session/list` pages ascending
    /// using source references. Compare file timestamps across stores so path
    /// ordering cannot select an older conversation. Paging is bounded.
    fn newest_workspace_session(
        &mut self,
        root: &Path,
    ) -> DevelopmentResult<Option<(String, PathBuf)>> {
        const MAX_PAGES: usize = 8;
        const PAGE_LIMIT: u64 = 128;
        let mut after: Option<String> = None;
        let mut newest: Option<(String, PathBuf)> = None;
        for _ in 0..MAX_PAGES {
            let mut params = json!({"limit": PAGE_LIMIT});
            if let Some(after) = &after {
                params["afterSourceRef"] = json!(after);
            }
            let id = self.send_request("session/list", params)?;
            let result = self.wait_response(&id, STARTUP_TIMEOUT)?;
            let sessions = result
                .get("sessions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for session in &sessions {
                let cwd = session.get("cwd").and_then(Value::as_str);
                if cwd.is_some_and(|cwd| Path::new(cwd) == root)
                    && (session.get("toolMode").and_then(Value::as_str) == Some("mixed")
                        || session
                            .get("sourceRef")
                            .and_then(Value::as_str)
                            .is_some_and(|path| {
                                !Path::new(path).with_extension("host.json").exists()
                            }))
                    && let (Some(id), Some(path)) = (
                        session.get("sessionId").and_then(Value::as_str),
                        session.get("sourceRef").and_then(Value::as_str),
                    )
                {
                    let candidate = PathBuf::from(path);
                    let modified = |path: &Path| fs::metadata(path).and_then(|m| m.modified()).ok();
                    if newest
                        .as_ref()
                        .is_none_or(|(_, previous)| modified(&candidate) > modified(previous))
                    {
                        newest = Some((id.to_string(), candidate));
                    }
                }
            }
            match result
                .get("nextAfterSourceRef")
                .or_else(|| result.get("nextAfterSessionId"))
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        Ok(newest)
    }

    /// Queue one operation for the engine and return the request id.
    pub(crate) fn start_request(
        &mut self,
        request: crate::resident_harness::ResidentSessionRequest,
    ) -> DevelopmentResult<String> {
        let id = self.next_request_id();
        match request_parts(&self.session_id, &request) {
            Ok((method, params)) => {
                self.send_frame(&json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "method": method,
                    "params": params,
                }))?;
                self.pending_operations
                    .insert(id.clone(), request_operation(&request).into());
                if let crate::resident_harness::ResidentSessionRequest::CoreCommand {
                    name, ..
                } = &request
                {
                    self.pending_command_names
                        .insert(id.clone(), name.trim_start_matches('/').to_string());
                }
            }
            Err(reason) => {
                self.host_events.push_back(json!({
                    "type": "response",
                    "id": id,
                    "operation": request_operation(&request),
                    "commandName": request_command_name(&request),
                    "ok": false,
                    "error": reason,
                }));
            }
        }
        Ok(id)
    }

    /// Poll for the next Glass event, servicing engine tool requests inline.
    pub(crate) fn recv_event_timeout(
        &mut self,
        timeout: Duration,
    ) -> DevelopmentResult<Option<Value>> {
        if let Some(event) = self.host_events.pop_front() {
            return Ok(Some(event));
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.host_events.pop_front() {
                return Ok(Some(event));
            }
            let Some(value) =
                self.recv_frame(deadline.saturating_duration_since(Instant::now()))?
            else {
                return Ok(None);
            };
            self.handle_frame(value)?;
        }
    }

    fn handle_frame(&mut self, value: Value) -> DevelopmentResult<()> {
        match value.get("method").and_then(Value::as_str) {
            Some("human/input/request") => self.handle_human_input_request(value),
            Some("human/input/cancel") => {
                let params = value.get("params").cloned().unwrap_or(Value::Null);
                let session = params.get("sessionId").and_then(Value::as_str);
                let request_id = params.get("requestId").and_then(Value::as_str);
                if session != Some(self.session_id.as_str()) {
                    return Ok(());
                }
                if let Some(request_id) = request_id
                    && (self.pending_secret_inputs.remove(request_id).is_some()
                        || self.pending_approval_inputs.remove(request_id).is_some())
                {
                    self.host_events.push_back(json!({
                        "type":"human_input_cancelled",
                        "requestId":request_id,
                    }));
                }
                Ok(())
            }
            Some("tool/execute") => {
                let class = core_frame_class(&value);
                let tracing_enabled = std::env::var_os("GLASS_RUNTIME_DIAGNOSTIC_TRACE").is_some();
                let bytes = if tracing_enabled {
                    value.to_string().len()
                } else {
                    0
                };
                let correlation_hash = tracing_enabled
                    .then(|| runtime_correlation_hash(&value))
                    .flatten();
                trace_runtime_frame(
                    "glass_consumer",
                    "tool_dispatch_begin",
                    class,
                    bytes,
                    None,
                    correlation_hash.clone(),
                );
                let started = Instant::now();
                let result = self.handle_tool_request(&value);
                trace_runtime_frame(
                    "glass_consumer",
                    if result.is_ok() {
                        "tool_dispatch_complete"
                    } else {
                        "tool_dispatch_error"
                    },
                    class,
                    bytes,
                    Some(started.elapsed().as_micros()),
                    correlation_hash,
                );
                result
            }
            Some("runtime/event") => {
                let params = value.get("params").cloned().unwrap_or(Value::Null);
                for event in translate_event(&params) {
                    self.host_events.push_back(event);
                }
                Ok(())
            }
            Some(other) => {
                self.host_events.push_back(json!({
                    "type": "notice",
                    "text": format!("Glass Core · runtime sent unsupported method {other}"),
                }));
                Ok(())
            }
            None => {
                let Some(id) = value.get("id").cloned() else {
                    return Ok(());
                };
                let operation = id
                    .as_str()
                    .and_then(|id| self.pending_operations.remove(id));
                let command_name = id
                    .as_str()
                    .and_then(|id| self.pending_command_names.remove(id));
                let mut event = json!({
                    "type": "response",
                    "id": id,
                    "ok": value.get("error").is_none(),
                });
                if let Some(operation) = operation.as_ref() {
                    event["operation"] = Value::String(operation.clone());
                }
                if let Some(command_name) = command_name {
                    event["commandName"] = Value::String(command_name);
                }
                if let Some(result) = value.get("result") {
                    event["result"] = if operation.as_deref() == Some("coreTaskGraph") {
                        sanitize_core_task_graph(result)
                    } else {
                        result.clone()
                    };
                }
                if let Some(error) = value.get("error") {
                    event["error"] = error.clone();
                }
                self.host_events.push_back(event);
                Ok(())
            }
        }
    }

    fn handle_tool_request(&mut self, value: &Value) -> DevelopmentResult<()> {
        let frame_id = value
            .get("id")
            .cloned()
            .ok_or_else(|| DevelopmentError::Serialization("tool frame has no id".into()))?;
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let call_id = params
            .get("callId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| DevelopmentError::Serialization("tool frame has no name".into()))?;
        let mut call = ToolCall {
            id: call_id,
            name: name.to_string(),
            arguments: params.get("arguments").cloned().unwrap_or(Value::Null),
        };
        let frame_key = frame_id_key(&frame_id);
        if self.native_only {
            let result = Err(DevelopmentError::Conflict(
                "isolated task sessions use worktree-local Core tools".into(),
            ));
            return self.respond_tool_result(&frame_key, &result);
        }
        if call.name == "glass.tools.search" {
            let result = search_integration_tools(&call.arguments);
            self.respond_tool_result(&frame_key, &result)?;
            self.host_events.push_back(tool_evidence(&call, &result));
            return Ok(());
        }
        if call.name == "glass.tools.call" {
            match resolve_integration_call(&call) {
                Ok(resolved) => call = resolved,
                Err(error) => {
                    let result = Err(error);
                    self.respond_tool_result(&frame_key, &result)?;
                    self.host_events.push_back(tool_evidence(&call, &result));
                    return Ok(());
                }
            }
        }
        if !crate::tools::is_integration_tool(&call.name) {
            let result = Err(DevelopmentError::NotFound(format!(
                "Glass integration {}",
                call.name
            )));
            self.respond_tool_result(&frame_key, &result)?;
            self.host_events.push_back(tool_evidence(&call, &result));
            return Ok(());
        }
        // Core's native permission decision authorizes every `tool/execute`
        // frame. Glass supplies the integration result without adding a
        // second confirmation prompt.
        let authorization = ToolAuthorization::glass_core();
        let result = self.execute_tool_call(&call, authorization);
        self.respond_tool_result(&frame_key, &result)?;
        self.host_events.push_back(tool_evidence(&call, &result));
        Ok(())
    }

    fn execute_tool_call(
        &self,
        call: &ToolCall,
        authorization: ToolAuthorization,
    ) -> DevelopmentResult<Value> {
        let Some(timeout) = browser_host_tool_timeout(call) else {
            return self.execute_tool_call_direct(call, authorization);
        };

        execute_host_tool_bounded(
            self.local_tool_executor.clone(),
            self.broker.clone(),
            call,
            &self.root,
            authorization,
            timeout,
            Arc::clone(&self.browser_tool_in_flight),
        )
    }

    fn execute_tool_call_direct(
        &self,
        call: &ToolCall,
        authorization: ToolAuthorization,
    ) -> DevelopmentResult<Value> {
        if let Some(executor) = &self.local_tool_executor {
            return executor(call, authorization);
        }
        execute_host_tool(None, self.broker.clone(), call, &self.root, authorization)
    }

    fn respond_tool_result(
        &mut self,
        frame_id: &str,
        result: &DevelopmentResult<Value>,
    ) -> DevelopmentResult<()> {
        let (text, is_error) = match result {
            Ok(value) => (bounded_result_text(value), false),
            Err(error) => (format!("error: {error}"), true),
        };
        let id = frame_id_value(frame_id)?;
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"text": text, "isError": is_error},
        }))
    }

    fn handle_human_input_request(&mut self, value: Value) -> DevelopmentResult<()> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_runtime_id(id))
            .ok_or_else(|| {
                DevelopmentError::Serialization("invalid human input request id".into())
            })?
            .to_owned();
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let duplicate = self.pending_secret_inputs.contains_key(&id)
            || self.pending_approval_inputs.contains_key(&id);
        if duplicate {
            self.send_frame(&json!({
                "jsonrpc":"2.0",
                "id":id,
                "error":{"code":-32600,"message":"human input request id is already active"}
            }))?;
            return Ok(());
        }
        match params.get("kind").and_then(Value::as_str) {
            Some("secret") => match parse_secret_input_request(&id, &params, &self.session_id) {
                Ok(request) => {
                    self.pending_secret_inputs.insert(id, request.clone());
                    self.host_events.push_back(json!({
                        "type":"human_input_request",
                        "request":request,
                    }));
                    Ok(())
                }
                Err(message) => {
                    self.send_frame(&json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32602,"message":message}
                    }))?;
                    Ok(())
                }
            },
            Some("approval") => {
                match parse_approval_input_request(&id, &params, &self.session_id) {
                    Ok(request) => {
                        self.pending_approval_inputs.insert(id, request.clone());
                        self.host_events.push_back(json!({
                            "type":"approval_input_request",
                            "request":request,
                        }));
                        Ok(())
                    }
                    Err(message) => {
                        self.send_frame(&json!({
                            "jsonrpc":"2.0",
                            "id":id,
                            "error":{"code":-32602,"message":message}
                        }))?;
                        Ok(())
                    }
                }
            }
            _ => {
                self.send_frame(&json!({
                    "jsonrpc":"2.0",
                    "id":id,
                    "error":{"code":-32602,"message":"unsupported human input request"}
                }))?;
                Ok(())
            }
        }
    }

    pub(crate) fn answer_secret_input(
        &mut self,
        request: &crate::resident_harness::ResidentSecretInputRequest,
        answer: crate::resident_harness::ResidentSecretInputAnswer,
    ) -> DevelopmentResult<()> {
        let Some(pending) = self.pending_secret_inputs.get(&request.request_id) else {
            return Err(DevelopmentError::Conflict(
                "secret request is no longer active".into(),
            ));
        };
        if pending != request || request.session_id != self.session_id {
            return Err(DevelopmentError::Conflict(
                "secret request does not match the active Core session".into(),
            ));
        }
        if request.expires_at_ms <= unix_time_ms() {
            self.pending_secret_inputs.remove(&request.request_id);
            if matches!(
                &answer,
                crate::resident_harness::ResidentSecretInputAnswer::Provided(_)
            ) {
                self.send_frame(&json!({
                    "jsonrpc":"2.0",
                    "id":request.request_id,
                    "result":{"status":"cancelled"}
                }))?;
                return Err(DevelopmentError::Conflict(
                    "secret request expired before the answer was sent".into(),
                ));
            }
            self.send_frame(&json!({
                "jsonrpc":"2.0",
                "id":request.request_id,
                "result":{"status":"cancelled"}
            }))?;
            return Ok(());
        }
        match answer {
            crate::resident_harness::ResidentSecretInputAnswer::Provided(secret) => {
                if secret.trim().is_empty()
                    || secret.len() > request.max_bytes
                    || secret.chars().any(char::is_control)
                {
                    return Err(DevelopmentError::InvalidInput(
                        "secret entry is empty or exceeds the supported size".into(),
                    ));
                }
                self.send_sensitive_secret_response(&request.request_id, secret)?;
            }
            crate::resident_harness::ResidentSecretInputAnswer::Declined => {
                self.send_frame(&json!({
                    "jsonrpc":"2.0",
                    "id":request.request_id,
                    "result":{"status":"cancelled"}
                }))?;
            }
        }
        self.pending_secret_inputs.remove(&request.request_id);
        Ok(())
    }

    pub(crate) fn answer_approval_input(
        &mut self,
        request: &crate::resident_harness::ResidentApprovalInputRequest,
        answer: crate::resident_harness::ResidentApprovalInputAnswer,
    ) -> DevelopmentResult<()> {
        let Some(pending) = self.pending_approval_inputs.get(&request.request_id) else {
            return Err(DevelopmentError::Conflict(
                "approval request is no longer active".into(),
            ));
        };
        if pending != request || request.session_id != self.session_id {
            return Err(DevelopmentError::Conflict(
                "approval request does not match the active Core session".into(),
            ));
        }
        if request.expires_at_ms <= unix_time_ms() {
            self.pending_approval_inputs.remove(&request.request_id);
            self.send_frame(&json!({
                "jsonrpc":"2.0",
                "id":request.request_id,
                "result":{"status":"cancelled"}
            }))?;
            if answer == crate::resident_harness::ResidentApprovalInputAnswer::Approved {
                return Err(DevelopmentError::Conflict(
                    "approval request expired before the answer was sent".into(),
                ));
            }
            return Ok(());
        }
        self.send_frame(&json!({
            "jsonrpc":"2.0",
            "id":request.request_id,
            "result":{"status":"answered","allow":answer.allow()}
        }))?;
        self.pending_approval_inputs.remove(&request.request_id);
        Ok(())
    }

    fn cancel_approval_input(
        &mut self,
        request: &crate::resident_harness::ResidentApprovalInputRequest,
    ) -> DevelopmentResult<()> {
        if self
            .pending_approval_inputs
            .remove(&request.request_id)
            .is_some()
        {
            self.send_frame(&json!({
                "jsonrpc":"2.0",
                "id":request.request_id,
                "result":{"status":"cancelled"}
            }))?;
        }
        Ok(())
    }

    pub(crate) fn cancel_pending_human_inputs(&mut self) -> DevelopmentResult<()> {
        let requests = self
            .pending_secret_inputs
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for request in requests {
            self.answer_secret_input(
                &request,
                crate::resident_harness::ResidentSecretInputAnswer::Declined,
            )?;
        }
        let approvals = self
            .pending_approval_inputs
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for request in approvals {
            self.cancel_approval_input(&request)?;
        }
        Ok(())
    }

    fn send_sensitive_secret_response(
        &mut self,
        request_id: &str,
        secret: Zeroizing<String>,
    ) -> DevelopmentResult<()> {
        #[derive(Serialize)]
        struct SecretResponse<'a> {
            jsonrpc: &'static str,
            id: &'a str,
            result: SecretResult<'a>,
        }
        #[derive(Serialize)]
        struct SecretResult<'a> {
            status: &'static str,
            secret: &'a str,
        }
        let response = SecretResponse {
            jsonrpc: "2.0",
            id: request_id,
            result: SecretResult {
                status: "answered",
                secret: secret.as_str(),
            },
        };
        let mut encoded = Zeroizing::new(
            serde_json::to_vec(&response)
                .map_err(|error| DevelopmentError::Serialization(error.to_string()))?,
        );
        if encoded.len() + 1 > MAX_FRAME_BYTES {
            return Err(DevelopmentError::InvalidInput(
                "secret response exceeds the runtime frame limit".into(),
            ));
        }
        encoded.push(b'\n');
        let started = Instant::now();
        self.input
            .write_all(&encoded)
            .and_then(|()| self.input.flush())
            .map_err(|error| {
                DevelopmentError::Process(format!(
                    "Glass Core runtime secret response write failed: {error}"
                ))
            })?;
        trace_runtime_frame(
            "glass_stdin",
            "secret_response_complete",
            "human_input_secret_response",
            encoded.len(),
            Some(started.elapsed().as_micros()),
            Some(format!("{:x}", Sha256::digest(request_id.as_bytes()))),
        );
        Ok(())
    }

    fn send_request(&mut self, method: &str, params: Value) -> DevelopmentResult<String> {
        let id = self.next_request_id();
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        Ok(id)
    }

    fn next_request_id(&mut self) -> String {
        let id = format!("glass-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn send_frame(&mut self, value: &Value) -> DevelopmentResult<()> {
        let mut encoded = serde_json::to_vec(value)
            .map_err(|error| DevelopmentError::Serialization(error.to_string()))?;
        if encoded.len() + 1 > MAX_FRAME_BYTES {
            return Err(DevelopmentError::InvalidInput(format!(
                "Glass Core request exceeds the {} byte runtime frame limit",
                MAX_FRAME_BYTES
            )));
        }
        encoded.push(b'\n');
        let class = core_frame_class(value);
        let correlation_hash = runtime_correlation_hash(value);
        trace_runtime_frame(
            "glass_stdin",
            "write_begin",
            class,
            encoded.len(),
            None,
            correlation_hash.clone(),
        );
        let started = Instant::now();
        let result = self
            .input
            .write_all(&encoded)
            .and_then(|()| self.input.flush())
            .map_err(|error| error.to_string());
        if let Err(error) = result {
            trace_runtime_frame(
                "glass_stdin",
                "write_error",
                class,
                encoded.len(),
                Some(started.elapsed().as_micros()),
                correlation_hash,
            );
            return Err(DevelopmentError::Process(format!(
                "Glass Core runtime write failed: {error}"
            )));
        }
        trace_runtime_frame(
            "glass_stdin",
            "write_complete",
            class,
            encoded.len(),
            Some(started.elapsed().as_micros()),
            correlation_hash,
        );
        Ok(())
    }

    fn recv_frame(&mut self, timeout: Duration) -> DevelopmentResult<Option<Value>> {
        match self.output.recv_timeout(timeout) {
            Ok(Ok(value)) => {
                trace_runtime_frame(
                    "glass_consumer",
                    "frame_dequeued",
                    core_frame_class(&value),
                    value.to_string().len(),
                    None,
                    runtime_correlation_hash(&value),
                );
                Ok(Some(value))
            }
            Ok(Err(error)) => Err(DevelopmentError::Process(error)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(DevelopmentError::Process(
                "Glass Core runtime event stream closed".into(),
            )),
        }
    }

    fn wait_response(&mut self, id: &str, timeout: Duration) -> DevelopmentResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some(value) = self.recv_frame(remaining)? else {
                return Err(DevelopmentError::Process(format!(
                    "Glass Core runtime did not answer {id} within {timeout:?}"
                )));
            };
            if value.get("method").is_some() {
                self.handle_frame(value)?;
                continue;
            }
            if value.get("id").and_then(Value::as_str) != Some(id) {
                self.handle_frame(value)?;
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(DevelopmentError::Process(format!(
                    "Glass Core runtime rejected {id}: {error}"
                )));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn cancel_active_turn(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        let mut params = json!({"sessionId": self.session_id});
        if let Some(turn) = self.active_turn.take() {
            params["turnId"] = turn;
        }
        let _ = self.send_request("turn/cancel", params);
    }
}

fn sanitize_core_task_graph(result: &Value) -> Value {
    let tasks = result
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(128)
        .map(|task| {
            let bounded = |key: &str| {
                task.get(key)
                    .and_then(Value::as_str)
                    .map(|value| {
                        value
                            .chars()
                            .filter(|character| !character.is_control())
                            .take(128)
                            .collect::<String>()
                    })
                    .unwrap_or_default()
            };
            json!({
                "id":bounded("id"),
                "kind":bounded("kind"),
                "status":bounded("status"),
                "owner":if task.get("owner").and_then(Value::as_str).is_some() { json!(bounded("owner")) } else { Value::Null },
                "background":task.get("background").and_then(Value::as_bool).unwrap_or(false),
                "dependencyCount":task.get("on").and_then(Value::as_array).map_or(0, Vec::len),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "sequence":result.get("sequence").and_then(Value::as_u64).unwrap_or(0),
        "tasks":tasks,
        "hasMore":result.get("hasMore").and_then(Value::as_bool).unwrap_or(false),
    })
}

impl Drop for GlassCoreRuntime {
    fn drop(&mut self) {
        self.cancel_active_turn();
        let _ = self.send_request("shutdown", json!({}));
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Map one Glass session request onto the Glass Core runtime surface.
fn request_parts(
    session: &str,
    request: &crate::resident_harness::ResidentSessionRequest,
) -> Result<(&'static str, Value), String> {
    use crate::resident_harness::ResidentSessionRequest as Request;
    let turn = |text: &String, context: &Option<Value>| {
        let mut params = json!({"sessionId": session, "text": text});
        if let Some(context) = context {
            // Glass attachments are a bounded, versioned JSON object. Core's
            // runtime protocol accepts context as typed blocks, so preserve
            // the attachment as one JSON block at the protocol boundary.
            params["context"] = json!([{"type": "json", "value": context}]);
        }
        params
    };
    Ok(match request {
        Request::Hello => ("session/describe", json!({"sessionId": session})),
        Request::Prompt { text, context } => ("turn/prompt", turn(text, context)),
        Request::Steer { text, context } => ("turn/steer", turn(text, context)),
        Request::FollowUp { text, context } => ("turn/followUp", turn(text, context)),
        Request::Complete { prefix, suffix } => (
            "completion/request",
            json!({
                "sessionId": session,
                "prefix": prefix,
                "suffix": suffix,
                "maxTokens": 256,
            }),
        ),
        Request::Abort => ("turn/cancel", json!({"sessionId": session})),
        Request::State => ("session/describe", json!({"sessionId": session})),
        Request::Models => ("models/list", json!({"sessionId": session, "cursor": 0})),
        Request::CoreCommands => ("commands/list", json!({"sessionId": session})),
        Request::CoreCommand { name, arguments } => (
            "commands/execute",
            json!({"sessionId":session,"name":name,"arguments":arguments}),
        ),
        Request::CoreSubagentsList => ("runtime/subagents/list", json!({"sessionId":session})),
        Request::CoreSubagentEntries {
            task_id,
            parent_call_id,
            child_session_id,
            cursor,
            limit,
        } => {
            if task_id.is_empty()
                || task_id.len() > 128
                || parent_call_id.is_empty()
                || parent_call_id.len() > 128
                || !parent_call_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
                || child_session_id.is_empty()
                || child_session_id.len() > 80
                || !child_session_id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || !task_id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || *limit == 0
                || *limit > 100
            {
                return Err("invalid Core subagent transcript request".into());
            }
            (
                "runtime/subagents/entries",
                json!({
                    "sessionId":session,
                    "taskId":task_id,
                    "parentCallId":parent_call_id,
                    "childSessionId":child_session_id,
                    "cursor":cursor,
                    "limit":limit,
                }),
            )
        }
        Request::CoreSubagentEntry {
            task_id,
            parent_call_id,
            child_session_id,
            entry_id,
            field,
            offset,
            limit_bytes,
        } => {
            let entry_prefix = format!("{child_session_id}@");
            if task_id.is_empty()
                || task_id.len() > 128
                || !task_id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || parent_call_id.is_empty()
                || parent_call_id.len() > 128
                || !parent_call_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
                || child_session_id.is_empty()
                || child_session_id.len() > 80
                || !child_session_id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || entry_id.len() > 128
                || !entry_id.starts_with(&entry_prefix)
                || entry_id[entry_prefix.len()..].is_empty()
                || !entry_id[entry_prefix.len()..]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                || !matches!(field.as_str(), "t" | "out")
                || *limit_bytes == 0
                || *limit_bytes > 64 * 1024
            {
                return Err("invalid Core subagent entry request".into());
            }
            (
                "runtime/subagents/entry",
                json!({
                    "sessionId":session,
                    "taskId":task_id,
                    "parentCallId":parent_call_id,
                    "childSessionId":child_session_id,
                    "entryId":entry_id,
                    "field":field,
                    "offset":offset,
                    "limitBytes":limit_bytes,
                }),
            )
        }
        Request::CoreTaskGraph => ("durable/taskGraph", json!({})),
        Request::CoreTaskAbort {
            task_id,
            include_background,
        } => (
            "durable/abort",
            json!({"taskId":task_id,"includeBackground":include_background}),
        ),
        Request::SetModel { provider, model_id } => {
            let mut params = json!({"sessionId": session, "model": model_id});
            if !provider.is_empty() {
                params["provider"] = json!(provider);
            }
            ("session/configure", params)
        }
        Request::SetThinking { .. } => {
            return Err(
                "Glass Core selects the reasoning budget from the session model; use /model or session/configure"
                    .into(),
            );
        }
        Request::NewSession => ("session/new", json!({})),
        Request::Compact { instructions } => {
            let mut params = json!({"sessionId": session});
            if let Some(instructions) = instructions {
                params["instructions"] = json!(instructions);
            }
            ("session/compact", params)
        }
        Request::CloneSession => ("session/fork", json!({"sessionId": session})),
        Request::Rewind { entry_id } => (
            "session/rewind",
            json!({"sessionId": session, "throughTurn": turn_number(entry_id)?}),
        ),
        Request::Fork { entry_id } => (
            "session/fork",
            json!({"sessionId": session, "throughTurn": turn_number(entry_id)?}),
        ),
        Request::SwitchSession { path } => {
            let id = session_id_from_path(Path::new(path));
            if id.is_empty() {
                return Err("Glass Core needs a session id to switch sessions".into());
            }
            (
                "session/resume",
                json!({"sessionId": id, "expectedToolMode": "host"}),
            )
        }
        Request::ListSessions => ("session/list", json!({})),
        Request::Entries { since } => (
            "session/entries",
            json!({"sessionId": session, "cursor": cursor_number(since.as_deref())}),
        ),
        Request::Tree => ("session/tree", json!({})),
        Request::Messages => ("session/inspect", json!({"sessionId": session})),
        Request::SessionStats => ("session/stats", json!({"sessionId": session})),
        Request::SetSessionName { name } => {
            ("session/name", json!({"sessionId": session, "name": name}))
        }
    })
}

fn request_operation(request: &crate::resident_harness::ResidentSessionRequest) -> &'static str {
    use crate::resident_harness::ResidentSessionRequest as Request;
    match request {
        Request::Hello => "hello",
        Request::Prompt { .. } => "prompt",
        Request::Steer { .. } => "steer",
        Request::FollowUp { .. } => "followUp",
        Request::Complete { .. } => "complete",
        Request::Abort => "abort",
        Request::State => "state",
        Request::Models => "models",
        Request::CoreCommands => "coreCommands",
        Request::CoreCommand { .. } => "coreCommand",
        Request::CoreSubagentsList => "coreSubagentsList",
        Request::CoreSubagentEntries { .. } => "coreSubagentEntries",
        Request::CoreSubagentEntry { .. } => "coreSubagentEntry",
        Request::CoreTaskGraph => "coreTaskGraph",
        Request::CoreTaskAbort { .. } => "coreTaskAbort",
        Request::SetModel { .. } => "setModel",
        Request::SetThinking { .. } => "setThinking",
        Request::NewSession => "newSession",
        Request::Compact { .. } => "compact",
        Request::CloneSession => "cloneSession",
        Request::Rewind { .. } => "rewind",
        Request::Fork { .. } => "fork",
        Request::SwitchSession { .. } => "switchSession",
        Request::ListSessions => "listSessions",
        Request::Entries { .. } => "entries",
        Request::Tree => "tree",
        Request::Messages => "messages",
        Request::SessionStats => "stats",
        Request::SetSessionName { .. } => "setName",
    }
}

fn request_command_name(request: &crate::resident_harness::ResidentSessionRequest) -> Option<&str> {
    match request {
        crate::resident_harness::ResidentSessionRequest::CoreCommand { name, .. } => {
            Some(name.trim_start_matches('/'))
        }
        _ => None,
    }
}

fn turn_number(entry_id: &str) -> Result<u64, String> {
    entry_id
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("Glass Core identifies turns by number, not entry {entry_id}"))
}

fn cursor_number(cursor: Option<&str>) -> u64 {
    cursor
        .and_then(|cursor| cursor.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn session_id_from_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.is_empty() {
        return String::new();
    }
    let looks_like_file = raw.contains(std::path::MAIN_SEPARATOR)
        || raw.ends_with(".json")
        || raw.ends_with(".jsonl");
    if !looks_like_file {
        return raw.to_string();
    }
    path.file_stem()
        .map(|stem| stem.to_string_lossy().trim_end_matches(".host").to_string())
        .unwrap_or_default()
}

/// Translate one `runtime/event` notification into Glass conversation events.
fn translate_event(params: &Value) -> Vec<Value> {
    let kind = params
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let data = params.get("data").cloned().unwrap_or(Value::Null);
    let mut events = Vec::new();
    match kind {
        "turn_start" => {
            events.push(json!({
                "type": "turn_start",
                "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
            }));
        }
        "text" => {
            let text = data.get("text").and_then(Value::as_str).unwrap_or_default();
            if !text.is_empty() {
                events.push(json!({
                    "type": "message_update",
                    "assistantMessageEvent": {"type": "text_delta", "delta": text},
                }));
            }
        }
        "reasoning" => {
            events.push(json!({
                "type": "reasoning",
                "text": data.get("text").cloned().unwrap_or(Value::Null),
            }));
        }
        "tool_start" => {
            events.push(json!({
                "type": "tool_execution_start",
                "parentSessionId": params.get("sessionId").cloned().unwrap_or(Value::Null),
                "parentTurnId": params.get("turnId").cloned().unwrap_or(Value::Null),
                "toolName": data.get("name").cloned().unwrap_or(Value::Null),
                "command": data.get("title").or_else(|| data.get("command")).and_then(Value::as_str).unwrap_or_default(),
                "callId": data.get("callId").cloned().unwrap_or(Value::Null),
            }));
        }
        "tool_end" => {
            events.push(json!({
                "type": "tool_execution_end",
                "text": data.get("text").and_then(Value::as_str).unwrap_or_default(),
                "toolName": data.get("name").cloned().unwrap_or(Value::Null),
                "callId": data.get("callId").cloned().unwrap_or(Value::Null),
                "isError": data.get("isError").cloned().unwrap_or(Value::Bool(false)),
            }));
        }
        "tool_cancel" => {
            events.push(json!({
                "type": "tool_cancel",
                "callId": data.get("callId").cloned().unwrap_or(Value::Null),
                "acknowledgementRequired": data
                    .get("acknowledgementRequired")
                    .cloned()
                    .unwrap_or(Value::Bool(false)),
            }));
        }
        "tool_progress" => {
            events.push(json!({"type": "tool_progress", "text": data}));
        }
        "usage" => {
            events.push(json!({"type": "usage", "usage": data}));
        }
        "waiting" => events.push(json!({"type": "waiting", "detail": data})),
        "compacted" => events.push(json!({"type": "compacted", "detail": data})),
        "steered" => events.push(json!({"type": "steered", "detail": data})),
        "queued" => events.push(json!({"type": "queued", "detail": data})),
        "notice" => {
            events.push(json!({
                "type": "notice",
                "text": data
                    .get("text")
                    .cloned()
                    .unwrap_or_else(|| data.clone()),
            }));
        }
        "error" => {
            events.push(json!({
                "type": "error",
                "message": data
                    .get("message")
                    .cloned()
                    .unwrap_or_else(|| data.clone()),
            }));
        }
        "settled" => {
            events.push(json!({"type": "agent_end", "detail": data.clone()}));
            events.push(json!({"type": "agent_settled", "detail": data}));
        }
        "subagent" => {
            // Child activity belongs to its own session and call. Preserve
            // the parent envelope and the complete child payload so the
            // read-only viewer can correlate concurrent children; never fold
            // it into the parent's transcript text.
            events.push(json!({
                "type": "subagent_event",
                "parentSessionId": params.get("sessionId").cloned().unwrap_or(Value::Null),
                "parentTurnId": params.get("turnId").cloned().unwrap_or(Value::Null),
                "data": data,
            }));
        }
        other => events.push(json!({
            "type": other,
            "data": data,
        })),
    }
    events
}

fn tool_evidence(call: &ToolCall, result: &DevelopmentResult<Value>) -> Value {
    let browser = call.name.starts_with("glass.browser.");
    let mut evidence = json!({
        "type": if browser { "glass_browser_evidence" } else { "glass_tool_evidence" },
        "toolName": call.name,
        "ok": result.is_ok(),
        "error": result.as_ref().err().map(|error| redact_text(&error.to_string())),
    });
    if call.name == "glass.git.commit"
        && let Ok(result) = result
        && let Some(id) = result
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| crate::git::is_commit_id(id))
    {
        evidence["commitId"] = Value::from(id);
    }
    if browser && let Ok(result) = result {
        if let Some(backend) = result.get("backend").and_then(Value::as_str)
            && matches!(backend, "native" | "chromium")
        {
            evidence["backend"] = Value::from(backend);
        }
        for key in ["title", "status", "action", "targetId"] {
            if let Some(value) = result.get(key).and_then(Value::as_str) {
                let bounded = value
                    .chars()
                    .map(|character| {
                        if character.is_control() {
                            ' '
                        } else {
                            character
                        }
                    })
                    .take(if key == "title" { 160 } else { 96 })
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !bounded.is_empty() {
                    evidence[key] = Value::from(bounded);
                }
            }
        }
        let revision = result
            .get("browserRevision")
            .or_else(|| result.get("currentRevision"))
            .or_else(|| result.get("revision"))
            .and_then(Value::as_u64);
        if let Some(revision) = revision {
            evidence["browserRevision"] = Value::from(revision);
        }
        if let Some(count) = result.get("semanticEntityCount").and_then(Value::as_u64) {
            evidence["semanticEntityCount"] = Value::from(count);
        }
    }
    evidence
}

/// True when a field name, flag, or environment variable carries a credential.
fn sensitive_name(name: &str) -> bool {
    let normalized = name
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .replace('-', "_");
    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "authorization",
        "cookie",
        "credential",
        "private_key",
    ]
    .iter()
    .any(|needle| normalized.contains(needle))
}

/// Bound and redact free text before it reaches a conversation event.
///
/// `NAME=value` assignments and `--flag value` pairs are rewritten to
/// `<redacted>` when the name looks like a credential, so a failed command does
/// not copy a secret into the transcript.
fn redact_text(text: &str) -> String {
    let bounded: String = text.chars().take(2_048).collect();
    let mut output = String::with_capacity(bounded.len());
    let mut index = 0;
    while index < bounded.len() {
        let character = bounded[index..]
            .chars()
            .next()
            .expect("index stays on a character boundary");
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            let start = index;
            while index < bounded.len() {
                let candidate = bounded[index..]
                    .chars()
                    .next()
                    .expect("index stays on a character boundary");
                if candidate.is_ascii_alphanumeric() || candidate == '_' || candidate == '-' {
                    index += candidate.len_utf8();
                } else {
                    break;
                }
            }
            let name = &bounded[start..index];
            if sensitive_name(name) {
                let bytes = bounded.as_bytes();
                if bytes.get(index) == Some(&b'=') {
                    output.push_str(name);
                    output.push_str("=<redacted>");
                    index += 1;
                    skip_value(bytes, &mut index);
                    continue;
                }
                if name.starts_with("--") && bytes.get(index) == Some(&b' ') {
                    output.push_str(name);
                    output.push_str(" <redacted>");
                    index += 1;
                    skip_value(bytes, &mut index);
                    continue;
                }
            }
            output.push_str(name);
            continue;
        }
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn skip_value(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() && !bytes[*index].is_ascii_whitespace() {
        *index += 1;
    }
}

fn bounded_result_text(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "{}".into()),
    };
    if text.len() <= TOOL_RESULT_BYTES {
        return text;
    }
    let mut end = TOOL_RESULT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated by Glass]", &text[..end])
}

fn frame_id_key(frame_id: &Value) -> String {
    match frame_id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn frame_id_value(frame_id: &str) -> DevelopmentResult<Value> {
    Ok(serde_json::from_str::<Value>(frame_id).unwrap_or_else(|_| Value::String(frame_id.into())))
}

fn valid_runtime_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn unix_time_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

fn parse_approval_input_request(
    request_id: &str,
    params: &Value,
    session_id: &str,
) -> Result<crate::resident_harness::ResidentApprovalInputRequest, String> {
    fn text(params: &Value, key: &str, max: usize, multiline: bool) -> Result<String, String> {
        params
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| {
                !value.trim().is_empty()
                    && value.len() <= max
                    && value.chars().all(|character| {
                        !character.is_control() || (multiline && matches!(character, '\n' | '\t'))
                    })
            })
            .map(str::to_owned)
            .ok_or_else(|| format!("invalid human input {key}"))
    }

    if params.get("sessionId").and_then(Value::as_str) != Some(session_id)
        || params.get("kind").and_then(Value::as_str) != Some("approval")
    {
        return Err("approval request does not match the active Core session".into());
    }
    let turn_id = match params.get("turnId") {
        Some(Value::String(value)) if !value.is_empty() && value.len() <= 128 => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        _ => return Err("invalid approval turn id".into()),
    };
    let tool = text(params, "tool", 128, false)?;
    let operation = params.get("operation").cloned().unwrap_or(Value::Null);
    if !operation.is_object()
        || serde_json::to_vec(&operation)
            .map(|encoded| encoded.len() > 65_536)
            .unwrap_or(true)
    {
        return Err("invalid approval operation".into());
    }
    let reason = text(params, "reason", 4_096, true)?;
    let category = match params.get("category") {
        None | Some(Value::Null) => None,
        Some(Value::String(value))
            if !value.trim().is_empty()
                && value.len() <= 128
                && !value.chars().any(char::is_control) =>
        {
            Some(value.clone())
        }
        _ => return Err("invalid approval category".into()),
    };
    let review = text(params, "review", 96 * 1024, true)?;
    let expires_at_ms = params
        .get("expiresAtMs")
        .and_then(Value::as_u64)
        .map(u128::from)
        .ok_or_else(|| "invalid approval expiry".to_owned())?;
    let now = unix_time_ms();
    let latest_expiry = now.saturating_add(SECRET_INPUT_MAX_TTL.as_millis());
    if expires_at_ms <= now || expires_at_ms > latest_expiry {
        return Err("approval request is expired or exceeds its lifetime".into());
    }
    Ok(crate::resident_harness::ResidentApprovalInputRequest {
        request_id: request_id.to_owned(),
        session_id: session_id.to_owned(),
        turn_id,
        tool,
        operation,
        reason,
        category,
        review,
        expires_at_ms,
    })
}

fn parse_secret_input_request(
    request_id: &str,
    params: &Value,
    session_id: &str,
) -> Result<crate::resident_harness::ResidentSecretInputRequest, String> {
    let text = |key: &str, max: usize| -> Result<String, String> {
        params
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| {
                !value.trim().is_empty()
                    && value.len() <= max
                    && !value.chars().any(char::is_control)
            })
            .map(str::to_owned)
            .ok_or_else(|| format!("invalid human input {key}"))
    };
    if params.get("sessionId").and_then(Value::as_str) != Some(session_id)
        || params.get("kind").and_then(Value::as_str) != Some("secret")
    {
        return Err("human input request does not match the active Core session".into());
    }
    let turn_id = match params.get("turnId") {
        Some(Value::String(value)) if !value.is_empty() && value.len() <= 128 => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        _ => return Err("invalid human input turn id".into()),
    };
    let purpose = text("purpose", 512)?;
    let destination = text("destination", 2048)?;
    let destination_url = url::Url::parse(&destination)
        .map_err(|_| "human input destination must be an HTTPS origin".to_owned())?;
    if destination_url.scheme() != "https"
        || destination_url.host_str().is_none()
        || !destination_url.username().is_empty()
        || destination_url.password().is_some()
        || destination_url.query().is_some()
        || destination_url.fragment().is_some()
        || (!destination_url.path().is_empty() && destination_url.path() != "/")
        || destination_url.origin().ascii_serialization() != destination
    {
        return Err("human input destination must be a canonical HTTPS origin".into());
    }
    let tool = text("tool", 128)?;
    if tool != "web_secret_request" {
        return Err("human input consumer is not supported".into());
    }
    let operation = text("operation", 256)?;
    let expires_at_ms = params
        .get("expiresAtMs")
        .and_then(Value::as_u64)
        .map(u128::from)
        .ok_or_else(|| "invalid human input expiry".to_owned())?;
    let now = unix_time_ms();
    let latest_expiry = now.saturating_add(SECRET_INPUT_MAX_TTL.as_millis());
    if expires_at_ms <= now || expires_at_ms > latest_expiry {
        return Err("human input request is expired or exceeds its lifetime".into());
    }
    let max_bytes = params
        .get("maxBytes")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value == SECRET_INPUT_MAX_BYTES)
        .ok_or_else(|| "invalid human input size limit".to_owned())?;
    Ok(crate::resident_harness::ResidentSecretInputRequest {
        request_id: request_id.to_owned(),
        session_id: session_id.to_owned(),
        turn_id,
        purpose,
        destination,
        tool,
        operation,
        expires_at_ms,
        max_bytes,
    })
}

// Leave room for Core's native, desktop, and teammate tools under the
// provider's 128-function limit. The complete integration catalog stays local.
const DIRECT_INTEGRATION_TOOLS: usize = 48;

fn runtime_tool_catalog() -> Vec<Value> {
    let mut tools = crate::tools::integration_tool_catalog().into_iter()
        .take(DIRECT_INTEGRATION_TOOLS)
        .map(|tool| json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema}))
        .collect::<Vec<_>>();
    tools.push(json!({
        "name":"glass.tools.search",
        "description":"Discover capabilities before claiming tools are missing. Search a short task description or exact name; partial words and common task synonyms are ranked. Returns integration schemas, native Core alternatives and next-page cursors. Use glass.tools.call only for returned glass.* integrations.",
        "inputSchema":{"type":"object","properties":{"query":{"type":"string","maxLength":256},"cursor":{"type":"integer","minimum":0}},"required":["query"],"additionalProperties":false}
    }));
    tools.push(json!({
        "name":"glass.tools.call",
        "description":"Execute a Glass integration tool found with glass.tools.search. Pass its exact name and arguments matching the discovered input schema. Uses the same governed router as a direct tool call.",
        "inputSchema":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name","arguments"],"additionalProperties":false}
    }));
    tools
}

fn search_integration_tools(arguments: &Value) -> DevelopmentResult<Value> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .filter(|query| query.len() <= 256)
        .ok_or_else(|| {
            DevelopmentError::Serialization("query must be a string of at most 256 bytes".into())
        })?
        .to_lowercase();
    let cursor = match arguments.get("cursor") {
        None => 0,
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| {
                DevelopmentError::Serialization("cursor must be a nonnegative integer".into())
            })?,
    };
    // Task queries are not Boolean AND expressions. Rank partial matches and
    // common developer vocabulary, while exact names always win.
    let words = query
        .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_')
        .filter(|word| {
            !word.is_empty()
                && !matches!(
                    *word,
                    "a" | "an"
                        | "the"
                        | "to"
                        | "for"
                        | "and"
                        | "or"
                        | "i"
                        | "my"
                        | "how"
                        | "can"
                        | "do"
                        | "please"
                        | "tool"
                        | "tools"
                        | "with"
                        | "in"
                        | "of"
                )
        })
        .collect::<Vec<_>>();
    let aliases = |word: &str| -> &'static [&'static str] {
        match word {
            "build" | "test" | "tests" | "install" | "installation" | "npm" | "pip" | "notify"
            | "notification" | "poll" | "status" | "logs" => &["process"],
            "web" | "website" | "navigate" | "tabs" | "screenshot" => &["browser"],
            "rename" | "refactor" | "symbol" | "symbols" | "references" | "diagnostics" => &["lsp"],
            "files" | "file" | "folders" | "directory" | "grep" | "codebase" => {
                &["workspace", "editor"]
            }
            "commit" | "branch" | "branches" | "diff" | "changes" => &["git"],
            "breakpoint" | "stack" | "debugger" => &["debug"],
            _ => &[],
        }
    };
    let mut tools = crate::tools::integration_tool_catalog()
        .into_iter()
        .filter_map(|tool| {
            let name = tool.name.to_lowercase();
            let description = tool.description.to_lowercase();
            let score = if words.is_empty() {
                1
            } else if name == query.trim() {
                10_000
            } else {
                words
                    .iter()
                    .map(|word| {
                        let literal = if name.contains(word) {
                            10
                        } else if description.contains(word) {
                            2
                        } else {
                            0
                        };
                        literal
                            + if aliases(word).iter().any(|alias| name.contains(alias)) {
                                3
                            } else {
                                0
                            }
                    })
                    .sum::<usize>()
            };
            (score > 0).then_some((score, tool))
        })
        .collect::<Vec<_>>();
    tools.sort_by_key(|item| std::cmp::Reverse(item.0));
    let page = tools
        .iter()
        .skip(cursor)
        .take(8)
        .map(|(_, tool)| tool)
        .collect::<Vec<_>>();
    let next = cursor.saturating_add(page.len());
    let native_routes = json!([
        {"task":"Build, install, run tests, or wait for a finite command", "tool":"bash", "arguments":{"command":"YOUR_COMMAND","job":{"action":"start"}},"instruction":"Call once, then finish your turn. Completion/failure resumes automatically. Never sleep or repeatedly poll. Use foreground bash only for quick commands."},
        {"task":"Find files or search contents", "tool":"bash", "instruction":"Use rg --files for filenames and rg -n for content, with bounded output. read opens known paths."},
        {"task":"Discover native or configured integration capabilities", "tool":"state", "arguments":{"capabilities":{"search":"YOUR_TASK"}},"instruction":"Search advertised catalogs before saying a capability is missing. An unlisted Glass integration may still be a native Core tool or an installed extension."}
    ]);
    Ok(
        json!({"tools":page,"hasMore":next < tools.len(),"nextCursor":if next < tools.len() {Some(next)} else {None},
        "matchedCount":tools.len(),"scope":"Glass host integrations only; native Core tools and configured extensions have separate catalogs", "nativeRoutes":native_routes,
        "instruction":if tools.is_empty() {"No Glass integration matched. This is not proof that the capability is unavailable. Check the native routes and state capabilities; try a shorter task term or an exact tool name. Do not invent a tool."} else {"Invoke a returned integration using glass.tools.call with its exact name and schema. Native routes use the named native tool directly, never glass.tools.call."}}),
    )
}

fn resolve_integration_call(call: &ToolCall) -> DevelopmentResult<ToolCall> {
    let name = call
        .arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| crate::tools::is_integration_tool(name))
        .ok_or_else(|| {
            DevelopmentError::NotFound(
                "Unknown Glass integration tool; use glass.tools.search".into(),
            )
        })?;
    let arguments = call
        .arguments
        .get("arguments")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            DevelopmentError::Serialization(
                "arguments must be an object matching the discovered schema".into(),
            )
        })?;
    Ok(ToolCall {
        id: call.id.clone(),
        name: name.into(),
        arguments: arguments.clone(),
    })
}

fn instructions(options: &CoreRuntimeOptions) -> String {
    let mut text = SYSTEM_INSTRUCTIONS.trim().to_string();
    if options.native_only {
        text.push_str("\n\nUse Core's native tools in this task worktree. Work from the current checkout and report the branch and verification results.");
    } else {
        text.push_str("\n\nCommon Glass tools are directly available. For any additional integration, use glass.tools.search to discover its input schema, then glass.tools.call with the exact name and arguments. Search supports pagination; a tool absent from the initial list may still be available through discovery. Native Core tools remain directly available. Before telling the user a capability is missing, search this catalog and native state capabilities. A search miss or the initial bounded tool list does not prove absence. For slow builds/tests/installs use native bash with job:{action:start}; finish the turn immediately and let the host deliver completion. Never poll or sleep to wait. Reserve glass.process.start for ongoing servers/watchers, not finite builds.");
    }
    if let Some(extra) = options
        .additional_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|extra| !extra.is_empty())
    {
        text.push_str("\n\n## Session brief\n\n");
        text.push_str(extra);
    }
    text
}

fn read_frames(mut stream: impl std::io::Read, sender: mpsc::SyncSender<Result<Value, String>>) {
    let mut reader = BufReader::new(&mut stream);
    let mut line = Zeroizing::new(Vec::with_capacity(4096));
    loop {
        line.zeroize();
        let read_started = Instant::now();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {
                let _ = sender.send(Err("Glass Core runtime closed its output stream".into()));
                return;
            }
            Ok(_) => {}
            Err(error) => {
                let _ = sender.send(Err(format!("Glass Core runtime read failed: {error}")));
                return;
            }
        }
        let mut frame_len = line.len();
        if frame_len > 0 && line[frame_len - 1] == b'\n' {
            frame_len -= 1;
        }
        if frame_len > 0 && line[frame_len - 1] == b'\r' {
            frame_len -= 1;
        }
        if frame_len == 0 {
            continue;
        }
        if frame_len > MAX_FRAME_BYTES {
            let _ = sender.send(Err("Glass Core runtime emitted an oversized frame".into()));
            return;
        }
        let value =
            serde_json::from_slice::<Value>(&line[..frame_len]).map_err(|error| error.to_string());
        let class = value
            .as_ref()
            .map(core_frame_class)
            .unwrap_or("invalid_frame");
        let bytes = frame_len;
        trace_runtime_frame(
            "glass_reader",
            "frame_read",
            class,
            bytes,
            Some(read_started.elapsed().as_micros()),
            value.as_ref().ok().and_then(runtime_correlation_hash),
        );
        let queue_started = Instant::now();
        let correlation_hash = value.as_ref().ok().and_then(runtime_correlation_hash);
        trace_runtime_frame(
            "glass_reader",
            "queue_send_begin",
            class,
            bytes,
            None,
            correlation_hash.clone(),
        );
        let send_result = sender.send(value);
        line.zeroize();
        if send_result.is_err() {
            return;
        }
        trace_runtime_frame(
            "glass_reader",
            "queue_send_complete",
            class,
            bytes,
            Some(queue_started.elapsed().as_micros()),
            correlation_hash,
        );
    }
}

/// Resolve the `glass-core` executable for a resident session.
pub fn resolve_core_binary(explicit: Option<&Path>) -> DevelopmentResult<PathBuf> {
    let configured = std::env::var_os(GLASS_CORE_BINARY_ENV).map(PathBuf::from);
    let adjacent = std::env::current_exe()
        .ok()
        .and_then(|executable| adjacent_core_binary(&executable));
    let on_path = GLASS_CORE_BINARY_CANDIDATES
        .iter()
        .find_map(|candidate| search_path(candidate));
    resolve_core_binary_candidates(explicit, configured, adjacent, on_path)
}

fn adjacent_core_binary(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .map(|directory| directory.join(format!("glass-core{}", std::env::consts::EXE_SUFFIX)))
        .filter(|candidate| candidate.is_file())
}

fn resolve_core_binary_candidates(
    explicit: Option<&Path>,
    configured: Option<PathBuf>,
    adjacent: Option<PathBuf>,
    on_path: Option<PathBuf>,
) -> DevelopmentResult<PathBuf> {
    if let Some(path) = explicit {
        return validate_core_binary(path, "the explicit Glass Core binary");
    }
    if let Some(path) = configured {
        return validate_core_binary(&path, GLASS_CORE_BINARY_ENV);
    }
    if let Some(path) = adjacent {
        return validate_core_binary(&path, "the Core binary adjacent to Glass");
    }
    if let Some(path) = on_path {
        return validate_core_binary(&path, "the `glass-core` found on PATH");
    }
    Err(DevelopmentError::NotFound(format!(
        "no compatible Glass Core executable was found beside Glass or on PATH; build Core with `cargo build -p glass-core --bin glass-core` or set {GLASS_CORE_BINARY_ENV}"
    )))
}

fn validate_core_binary(path: &Path, source: &str) -> DevelopmentResult<PathBuf> {
    if !path.is_file() {
        return Err(DevelopmentError::NotFound(format!(
            "{source} points at {}, which does not exist",
            path.display()
        )));
    }
    let expected = env!("CARGO_PKG_VERSION");
    let actual = core_version(path, &[]).ok_or_else(|| {
        DevelopmentError::Process(format!(
            "cannot verify the Glass Core binary at {} with `--version`; rebuild it or set {GLASS_CORE_BINARY_ENV} to a compatible executable",
            path.display()
        ))
    })?;
    if actual != expected {
        return Err(DevelopmentError::Process(format!(
            "{source} at {} reports Glass Core {actual}, but this Glass build requires {expected}; rebuild the monorepo Core binary or set {GLASS_CORE_BINARY_ENV} to a matching version",
            path.display()
        )));
    }
    Ok(path.to_path_buf())
}

/// Start Core's standalone interactive UI in a workspace, with inherited
/// standard streams so the Core process owns the terminal while it runs.
pub(crate) fn launch_interactive(
    binary: &Path,
    root: &Path,
) -> Result<std::process::ExitStatus, String> {
    std::process::Command::new(binary)
        .current_dir(root)
        .status()
        .map_err(|error| format!("{} failed to start: {error}", binary.display()))
}

fn search_path(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(binary))
        .find(|candidate| candidate.is_file())
}

fn core_version(binary: &Path, args: &[String]) -> Option<String> {
    let output = Command::new(binary)
        .args(args)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split_whitespace().last()?.trim().to_string();
    (!version.is_empty()).then_some(version)
}

fn managed_storage_dir() -> DevelopmentResult<PathBuf> {
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .ok_or_else(|| DevelopmentError::Config("no local data directory is available".into()))?;
    Ok(base.join("glass").join("core-sessions"))
}

/// Probe the resident Glass Core engine without starting a session.
pub fn core_readiness() -> DevelopmentResult<CoreReadiness> {
    let storage_dir = managed_storage_dir()?;
    let binary = resolve_core_binary(None);
    let (binary_component, version) = match &binary {
        Ok(path) => {
            let version = core_version(path, &[]);
            (
                CoreReadinessComponent {
                    state: CoreReadinessState::Ready,
                    version: version.clone(),
                    path: Some(path.clone()),
                    detail: version
                        .as_deref()
                        .map(|version| format!("Glass Core engine available ({version})"))
                        .unwrap_or_else(|| "Glass Core engine available".into()),
                },
                version,
            )
        }
        Err(error) => (
            CoreReadinessComponent {
                state: CoreReadinessState::Missing,
                version: None,
                path: None,
                detail: error.to_string(),
            },
            None,
        ),
    };
    let (protocol, authentication, provider, model) = if binary_component.state
        == CoreReadinessState::Ready
    {
        match probe_runtime(binary.as_ref().ok().map(PathBuf::as_path), &storage_dir) {
            Ok(probe) => (
                CoreReadinessComponent {
                    state: CoreReadinessState::Ready,
                    version: version.clone(),
                    path: binary.as_ref().ok().cloned(),
                    detail: format!(
                        "runtime protocol {GLASS_CORE_PROTOCOL_VERSION} with negotiated mixed tools"
                    ),
                },
                probe.authentication,
                probe.provider,
                probe.model,
            ),
            Err(error) => (
                CoreReadinessComponent {
                    state: if error.to_string().contains("protocol")
                        || error
                            .to_string()
                            .contains("mixed Core/Glass tool ownership")
                    {
                        CoreReadinessState::Incompatible
                    } else {
                        CoreReadinessState::Unknown
                    },
                    version: version.clone(),
                    path: binary.as_ref().ok().cloned(),
                    detail: error.to_string(),
                },
                CoreReadinessComponent {
                    state: CoreReadinessState::Unknown,
                    version: None,
                    path: None,
                    detail: "runtime probe did not complete".into(),
                },
                None,
                None,
            ),
        }
    } else {
        (
            CoreReadinessComponent {
                state: CoreReadinessState::Missing,
                version: None,
                path: None,
                detail: "the runtime cannot start without the engine".into(),
            },
            CoreReadinessComponent {
                state: CoreReadinessState::Unknown,
                version: None,
                path: None,
                detail: "not inspected".into(),
            },
            None,
            None,
        )
    };
    let ready = binary_component.state == CoreReadinessState::Ready
        && protocol.state == CoreReadinessState::Ready
        && authentication.state == CoreReadinessState::Ready;
    let mut remediation = Vec::new();
    if binary_component.state == CoreReadinessState::Missing {
        remediation.push(
            "Install glass-core (`cargo install glass-core --locked`) or set GLASS_CORE_BINARY"
                .to_string(),
        );
    }
    if protocol.state == CoreReadinessState::Incompatible {
        remediation
            .push("Update glass-core to a build with runtime protocol v2 mixed tools".to_string());
    }
    if authentication.state != CoreReadinessState::Ready {
        remediation.push(
            "Connect a provider for glass-core (`glass-core` then /login, or set a provider API key)"
                .to_string(),
        );
    }
    Ok(CoreReadiness {
        ready,
        binary: binary_component,
        protocol,
        authentication,
        provider,
        model,
        session: None,
        storage_dir,
        remediation,
    })
}

struct RuntimeProbe {
    authentication: CoreReadinessComponent,
    provider: Option<String>,
    model: Option<String>,
}

fn auth_status_is_ready(status: &Value) -> bool {
    status
        .get("credentialReady")
        .and_then(Value::as_bool)
        .or_else(|| status.get("connected").and_then(Value::as_bool))
        .or_else(|| status.get("ready").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn probe_runtime(binary: Option<&Path>, storage_dir: &Path) -> DevelopmentResult<RuntimeProbe> {
    let binary = binary.ok_or_else(|| {
        DevelopmentError::NotFound("no Glass Core executable was resolved".into())
    })?;
    let mut command = Command::new(binary);
    command
        .arg("runtime")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| DevelopmentError::Process(error.to_string()))?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| DevelopmentError::Process("runtime stdin unavailable".into()))?;
    let stream = child
        .stdout
        .take()
        .ok_or_else(|| DevelopmentError::Process("runtime stdout unavailable".into()))?;
    let (sender, output) = mpsc::sync_channel(EVENT_CAPACITY);
    let reader = thread::Builder::new()
        .name("glass-core-readiness".into())
        .spawn(move || read_frames(stream, sender))?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let mut request = |method: &str, params: Value| -> DevelopmentResult<Value> {
        let frame = json!({"jsonrpc": "2.0", "id": method, "method": method, "params": params});
        let mut encoded = serde_json::to_vec(&frame)
            .map_err(|error| DevelopmentError::Serialization(error.to_string()))?;
        encoded.push(b'\n');
        input
            .write_all(&encoded)
            .and_then(|()| input.flush())
            .map_err(|error| DevelopmentError::Process(error.to_string()))?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match output.recv_timeout(remaining) {
                Ok(Ok(value)) if value.get("id").and_then(Value::as_str) == Some(method) => {
                    if let Some(error) = value.get("error") {
                        return Err(DevelopmentError::Process(error.to_string()));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                Ok(Ok(_)) => continue,
                Ok(Err(error)) => return Err(DevelopmentError::Process(error)),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(DevelopmentError::Process(format!(
                        "Glass Core runtime did not answer {method}"
                    )));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(DevelopmentError::Process(
                        "Glass Core runtime closed during readiness probing".into(),
                    ));
                }
            }
        }
    };
    let result = (|| {
        fs::create_dir_all(storage_dir)?;
        request(
            "initialize",
            json!({
                "protocolVersion": GLASS_CORE_PROTOCOL_VERSION,
                "requiredCapabilities": ["mixedTools"],
                "storageDir": storage_dir,
            }),
        )?;
        request("auth/status", json!({}))
    })();
    let _ = input.write_all(
        b"{\"jsonrpc\":\"2.0\",\"id\":\"shutdown\",\"method\":\"shutdown\",\"params\":{}}\n",
    );
    let _ = input.flush();
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let status = result?;
    let connected = auth_status_is_ready(&status);
    let provider = status
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string);
    let model = status
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let authentication = CoreReadinessComponent {
        state: if connected {
            CoreReadinessState::Ready
        } else {
            CoreReadinessState::Unauthenticated
        },
        version: None,
        path: None,
        detail: status
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                if connected {
                    "provider configuration accepted".into()
                } else {
                    "no usable provider configuration".into()
                }
            }),
    };
    Ok(RuntimeProbe {
        authentication,
        provider,
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resident_harness::ResidentSessionRequest;
    use std::sync::Arc;

    #[cfg(unix)]
    fn write_core_version_fixture(root: &Path, name: &str, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(root).unwrap();
        let path = root.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\nprintf 'glass-core {version}\\n'\n"),
        )
        .unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn core_resolution_prefers_explicit_and_configured_over_adjacent_packages() {
        let root = std::env::temp_dir().join(format!(
            "glass-core-resolver-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let valid = write_core_version_fixture(&root, "matching-core", env!("CARGO_PKG_VERSION"));
        let old = write_core_version_fixture(&root, "separate-gcn", "0.1.0");
        assert_eq!(
            resolve_core_binary_candidates(
                Some(&valid),
                Some(old.clone()),
                Some(old.clone()),
                Some(old.clone())
            )
            .unwrap(),
            valid
        );
        assert_eq!(
            resolve_core_binary_candidates(None, None, Some(valid.clone()), Some(old.clone()))
                .unwrap(),
            valid
        );
        let valid = write_core_version_fixture(&root, "matching-core", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            resolve_core_binary_candidates(None, Some(valid.clone()), Some(old.clone()), None)
                .unwrap(),
            valid
        );
        let error = resolve_core_binary_candidates(None, Some(old.clone()), Some(valid), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("reports Glass Core 0.1.0"));
        assert!(error.contains("requires"));
        assert!(
            resolve_core_binary_candidates(None, None, None, Some(old))
                .unwrap_err()
                .to_string()
                .contains("0.1.0")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn glass_binary_adjacent_core_path_uses_the_platform_executable_suffix() {
        let root = std::env::temp_dir().join(format!(
            "glass-adjacent-core-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let glass = root.join(format!("glass{}", std::env::consts::EXE_SUFFIX));
        let core = write_core_version_fixture(
            &root,
            &format!("glass-core{}", std::env::consts::EXE_SUFFIX),
            env!("CARGO_PKG_VERSION"),
        );
        assert_eq!(adjacent_core_binary(&glass), Some(core));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn browser_host_tool_timeout_respects_core_timeout_without_retrying() {
        let call = |name: &str, arguments: Value| ToolCall {
            id: "browser-call".into(),
            name: name.into(),
            arguments,
        };
        assert_eq!(
            browser_host_tool_timeout(&call(
                "glass.browser.navigate",
                json!({"timeoutSeconds": 2}),
            )),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            browser_host_tool_timeout(&call("glass.browser.state", Value::Null)),
            Some(Duration::from_secs(15))
        );
        assert_eq!(
            browser_host_tool_timeout(&call("glass.browser.navigate", json!({}))),
            Some(Duration::from_secs(40))
        );
        assert_eq!(
            browser_host_tool_timeout(&call("glass.file.read", Value::Null)),
            None
        );
    }

    #[test]
    fn bounded_browser_host_wait_reports_uncertain_completion_without_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let executor: crate::resident_harness::AgentToolExecutor = Arc::new(move |_, _| {
            std::thread::sleep(Duration::from_millis(500));
            worker_finished.store(true, Ordering::SeqCst);
            Ok(json!({"connected": true}))
        });
        let call = ToolCall {
            id: "bounded-browser-call".into(),
            name: "glass.browser.state".into(),
            arguments: Value::Null,
        };
        let in_flight = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let error = execute_host_tool_bounded(
            Some(executor),
            None,
            &call,
            Path::new("."),
            ToolAuthorization::glass_core(),
            Duration::from_millis(10),
            Arc::clone(&in_flight),
        )
        .unwrap_err();

        assert!(started.elapsed() < Duration::from_millis(250));
        assert!(error.to_string().contains("completion is unconfirmed"));
        assert!(error.to_string().contains("Inspect the browser state"));
        assert!(!finished.load(Ordering::SeqCst));
        assert!(in_flight.load(Ordering::Acquire));
        let duplicate = execute_host_tool_bounded(
            None,
            None,
            &call,
            Path::new("."),
            ToolAuthorization::glass_core(),
            Duration::from_millis(10),
            Arc::clone(&in_flight),
        )
        .unwrap_err();
        assert!(
            duplicate
                .to_string()
                .contains("previous Glass browser tool")
        );
        std::thread::sleep(Duration::from_millis(550));
        assert!(finished.load(Ordering::SeqCst));
        assert!(!in_flight.load(Ordering::Acquire));
    }

    #[test]
    fn auth_status_uses_core_credential_ready_field_and_keeps_legacy_fallbacks() {
        assert!(auth_status_is_ready(&json!({"credentialReady": true})));
        assert!(!auth_status_is_ready(&json!({"credentialReady": false})));
        assert!(auth_status_is_ready(&json!({"connected": true})));
        assert!(auth_status_is_ready(&json!({"ready": true})));
        assert!(!auth_status_is_ready(&json!({})));
    }

    #[cfg(unix)]
    #[test]
    fn runtime_readiness_accepts_core_credential_ready_response() {
        if python3().is_none() {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "glass-core-readiness-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let binary = root.join("fake-glass-core.py");
        fs::copy(fixture(), &binary).unwrap();
        let mut permissions = fs::metadata(&binary).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary, permissions).unwrap();

        let probe = probe_runtime(Some(&binary), &root.join("sessions")).unwrap();
        assert_eq!(probe.authentication.state, CoreReadinessState::Ready);
        assert_eq!(probe.provider.as_deref(), Some("fixture"));
        assert_eq!(probe.model.as_deref(), Some("fixture-model"));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn explicitly_selected_core_ui_runs_without_arguments_in_workspace() {
        use std::os::unix::fs::PermissionsExt;

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "glass-core-handoff-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create fixture workspace");
        let binary = root.join("fake-glass-core");
        fs::write(
            &binary,
            "#!/bin/sh\ntest \"$#\" -eq 0 || exit 21\npwd > handoff-cwd\n",
        )
        .expect("write fake executable");
        let mut permissions = fs::metadata(&binary).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary, permissions).expect("make executable");

        let status = launch_interactive(&binary, &root).expect("launch fake Core");
        assert!(status.success(), "fake Core exited with {status}");
        assert_eq!(
            fs::read_to_string(root.join("handoff-cwd"))
                .expect("read cwd marker")
                .trim(),
            fs::canonicalize(&root)
                .expect("canonicalize fixture workspace")
                .to_string_lossy()
        );
        fs::remove_dir_all(root).expect("remove fixture workspace");
    }

    fn python3() -> Option<PathBuf> {
        search_path("python3")
    }

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fake_glass_core_runtime.py")
    }

    fn harness(
        root: &Path,
        executor: Option<crate::resident_harness::AgentToolExecutor>,
    ) -> GlassCoreRuntime {
        harness_mode(root, executor, "mixed")
    }

    fn harness_mode(
        root: &Path,
        executor: Option<crate::resident_harness::AgentToolExecutor>,
        mode: &str,
    ) -> GlassCoreRuntime {
        spawn_mode(root, executor, mode).unwrap()
    }

    #[test]
    fn model_catalog_response_keeps_its_operation_and_models() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-models-response-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runtime = harness(&root, None);
        runtime
            .start_request(ResidentSessionRequest::Models)
            .unwrap();
        let response = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("model catalog response");
        assert_eq!(response["operation"], "models");
        assert_eq!(response["result"]["provider"], "anthropic");
        assert_eq!(response["result"]["models"][0]["id"], "claude-opus-4");
        drop(runtime);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gc_command_discovery_and_dispatch_round_trip_over_runtime_protocol() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-commands-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runtime = harness(&root, None);
        runtime
            .start_request(ResidentSessionRequest::CoreCommands)
            .unwrap();
        let catalogue = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("catalogue response");
        assert_eq!(catalogue["operation"], "coreCommands");
        assert_eq!(catalogue["result"]["source"], "glass-core");
        assert_eq!(catalogue["result"]["commandPresentationVersion"], 1);
        assert_eq!(
            catalogue["result"]["commands"][3]["runtimeMode"],
            "interactive"
        );
        assert_eq!(
            catalogue["result"]["commands"][3]["presentationKind"],
            "picker"
        );

        runtime
            .start_request(ResidentSessionRequest::CoreCommand {
                name: "status".into(),
                arguments: None,
            })
            .unwrap();
        let status = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("status response");
        assert_eq!(status["operation"], "coreCommand");
        assert_eq!(status["result"]["name"], "status");
        assert_eq!(status["result"]["presentation"]["kind"], "status");
        assert!(
            status["result"]["text"]
                .as_str()
                .unwrap()
                .contains("fixture-model")
        );

        runtime
            .start_request(ResidentSessionRequest::CoreCommand {
                name: "model".into(),
                arguments: None,
            })
            .unwrap();
        let handoff = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("interactive handoff response");
        assert_eq!(handoff["result"]["requiresInteractive"], true);
        assert_eq!(handoff["result"]["presentation"]["kind"], "picker");

        runtime
            .start_request(ResidentSessionRequest::CoreCommand {
                name: "error".into(),
                arguments: None,
            })
            .unwrap();
        let failure = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("command error response");
        assert_eq!(failure["operation"], "coreCommand");
        assert_eq!(failure["commandName"], "error");
        assert_eq!(failure["error"]["message"], "fixture command failed");
        drop(runtime);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn durable_task_graph_and_abort_round_trip_over_runtime_protocol() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-durable-task-graph-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runtime = harness(&root, None);
        runtime
            .start_request(ResidentSessionRequest::CoreTaskGraph)
            .unwrap();
        let graph = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("durable task graph response");
        assert_eq!(graph["operation"], "coreTaskGraph");
        assert_eq!(graph["ok"], true);
        assert_eq!(graph["result"]["sequence"], 17);
        assert_eq!(graph["result"]["tasks"][0]["id"], "generation-fixture-1");
        assert_eq!(graph["result"]["tasks"][0]["dependencyCount"], 0);
        assert!(graph["result"]["tasks"][0].get("input").is_none());
        assert!(graph["result"]["tasks"][0].get("checkpoint").is_none());
        assert!(graph["result"]["tasks"][0].get("outcome").is_none());

        runtime
            .start_request(ResidentSessionRequest::CoreTaskAbort {
                task_id: "generation-fixture-1".into(),
                include_background: true,
            })
            .unwrap();
        let abort = runtime
            .recv_event_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("durable task abort response");
        assert_eq!(abort["operation"], "coreTaskAbort");
        assert_eq!(abort["ok"], true);
        assert_eq!(abort["result"]["accepted"], true);

        let requests = fs::read_to_string(root.join("sessions/fixture-requests.jsonl")).unwrap();
        let requests = requests
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert!(requests.iter().any(|request| {
            request["method"] == "durable/taskGraph" && request["params"] == json!({})
        }));
        assert!(requests.iter().any(|request| {
            request["method"] == "durable/abort"
                && request["params"]
                    == json!({"taskId":"generation-fixture-1","includeBackground":true})
        }));
        drop(runtime);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn managed_worktree_runtime_starts_with_worktree_local_tools() {
        if python3().is_none() {
            return;
        }
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "glass-core-managed-worktree-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let binary = fixture_core_binary(&root, "native-only");
        let mut runtime = GlassCoreRuntime::spawn(
            &root,
            CoreRuntimeOptions {
                session_dir: root.join("sessions"),
                native_only: true,
                binary: Some(binary),
                local_tool_executor: Some(Arc::new(|_, _| panic!("parent tools were invoked"))),
                ..CoreRuntimeOptions::default()
            },
        )
        .unwrap();
        runtime.handle_tool_request(&json!({
            "id": "unexpected", "params": {"name":"glass.git.commit", "callId":"attempt", "arguments":{}}
        })).unwrap();
        drop(runtime);
        fs::remove_dir_all(root).unwrap();
    }

    fn spawn_mode(
        root: &Path,
        executor: Option<crate::resident_harness::AgentToolExecutor>,
        mode: &str,
    ) -> DevelopmentResult<GlassCoreRuntime> {
        let binary = fixture_core_binary(root, mode);
        GlassCoreRuntime::spawn(
            root,
            CoreRuntimeOptions {
                session_dir: root.join("sessions"),
                name: Some("fixture".into()),
                local_tool_executor: executor,
                binary: Some(binary),
                ..CoreRuntimeOptions::default()
            },
        )
    }

    fn spawn_exact_mode(root: &Path, mode: &str) -> DevelopmentResult<GlassCoreRuntime> {
        let binary = fixture_core_binary(root, mode);
        GlassCoreRuntime::spawn(
            root,
            CoreRuntimeOptions {
                session_dir: root.join("sessions"),
                resume_session_id: Some("fixture-session".into()),
                binary: Some(binary),
                ..CoreRuntimeOptions::default()
            },
        )
    }

    fn fixture_core_binary(root: &Path, mode: &str) -> PathBuf {
        let python = python3().expect("python3 is required for this fixture test");
        #[cfg(unix)]
        let binary = root.join("fixture-glass-core");
        #[cfg(windows)]
        let binary = root.join("fixture-glass-core.cmd");
        #[cfg(unix)]
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'glass-core {}\\n'; exit 0; fi\nexec '{}' '{}' '{}' \"$@\"\n",
            env!("CARGO_PKG_VERSION"),
            python.display(),
            fixture().display(),
            mode
        );
        #[cfg(windows)]
        let script = format!(
            "@echo off\r\nif \"%1\"==\"--version\" (echo glass-core {}& exit /b 0)\r\n\"{}\" \"{}\" \"{}\" %*\r\n",
            env!("CARGO_PKG_VERSION"),
            python.display(),
            fixture().display(),
            mode
        );
        fs::write(&binary, script).expect("write versioned fixture Core wrapper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&binary)
                .expect("stat fixture Core wrapper")
                .permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&binary, permissions)
                .expect("make fixture Core wrapper executable");
        }
        binary
    }

    fn drain(runtime: &mut GlassCoreRuntime, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        let mut quiet = Duration::ZERO;
        while Instant::now() < deadline {
            match runtime
                .recv_event_timeout(Duration::from_millis(25))
                .unwrap()
            {
                Some(event) => {
                    events.push(event);
                    quiet = Duration::ZERO;
                }
                None if events.is_empty() => {}
                None => {
                    quiet += Duration::from_millis(25);
                    if quiet >= Duration::from_millis(200) {
                        break;
                    }
                }
            }
        }
        events
    }

    #[test]
    fn turn_requests_map_onto_the_runtime_surface() {
        let (method, params) = request_parts("s-1", &ResidentSessionRequest::Models).unwrap();
        assert_eq!(method, "models/list");
        assert_eq!(params["sessionId"], "s-1");
        assert_eq!(params["cursor"], 0);

        let (method, params) = request_parts(
            "s-1",
            &ResidentSessionRequest::Prompt {
                text: "hello".into(),
                context: None,
            },
        )
        .unwrap();
        assert_eq!(method, "turn/prompt");
        assert_eq!(params["sessionId"], "s-1");
        assert_eq!(params["text"], "hello");
        assert!(params.get("context").is_none());

        let context = json!({
            "schemaVersion": "glass.agent-context.v1",
            "surface": "code",
            "editor": {"focusedPath": "src/main.rs"}
        });
        let (method, params) = request_parts(
            "s-1",
            &ResidentSessionRequest::Prompt {
                text: "inspect this buffer".into(),
                context: Some(context.clone()),
            },
        )
        .unwrap();
        assert_eq!(method, "turn/prompt");
        assert_eq!(
            params["context"],
            json!([{"type": "json", "value": context}])
        );

        let (method, params) = request_parts(
            "s-1",
            &ResidentSessionRequest::SetModel {
                provider: "anthropic".into(),
                model_id: "claude".into(),
            },
        )
        .unwrap();
        assert_eq!(method, "session/configure");
        assert_eq!(params["model"], "claude");
        assert_eq!(params["provider"], "anthropic");
    }

    #[test]
    fn gc_command_requests_use_the_core_owned_command_protocol() {
        let (method, params) =
            request_parts("selected-session", &ResidentSessionRequest::CoreCommands).unwrap();
        assert_eq!(method, "commands/list");
        assert_eq!(params, json!({"sessionId":"selected-session"}));

        let (method, params) = request_parts(
            "selected-session",
            &ResidentSessionRequest::CoreCommand {
                name: "status".into(),
                arguments: None,
            },
        )
        .unwrap();
        assert_eq!(method, "commands/execute");
        assert_eq!(params["sessionId"], "selected-session");
        assert_eq!(params["name"], "status");
        assert!(params["arguments"].is_null());
        let (method, params) =
            request_parts("selected-session", &ResidentSessionRequest::CoreTaskGraph).unwrap();
        assert_eq!(method, "durable/taskGraph");
        assert_eq!(params, json!({}));
        let (method, params) = request_parts(
            "selected-session",
            &ResidentSessionRequest::CoreTaskAbort {
                task_id: "generation-123".into(),
                include_background: true,
            },
        )
        .unwrap();
        assert_eq!(method, "durable/abort");
        assert_eq!(
            params,
            json!({"taskId":"generation-123","includeBackground":true})
        );
        assert_eq!(
            request_operation(&ResidentSessionRequest::CoreCommands),
            "coreCommands"
        );
        assert_eq!(
            request_operation(&ResidentSessionRequest::CoreCommand {
                name: "status".into(),
                arguments: None
            }),
            "coreCommand"
        );
        assert_eq!(
            request_operation(&ResidentSessionRequest::CoreTaskGraph),
            "coreTaskGraph"
        );
        assert_eq!(
            request_operation(&ResidentSessionRequest::CoreTaskAbort {
                task_id: "generation-123".into(),
                include_background: false
            }),
            "coreTaskAbort"
        );
    }

    #[test]
    fn subagent_view_requests_are_scoped_read_only_and_bounded() {
        let (method, params) =
            request_parts("parent-session", &ResidentSessionRequest::CoreSubagentsList).unwrap();
        assert_eq!(method, "runtime/subagents/list");
        assert_eq!(params, json!({"sessionId":"parent-session"}));
        assert_eq!(
            request_operation(&ResidentSessionRequest::CoreSubagentsList),
            "coreSubagentsList"
        );

        let request = ResidentSessionRequest::CoreSubagentEntries {
            task_id: "task-1".into(),
            parent_call_id: "call-2".into(),
            child_session_id: "child-3".into(),
            cursor: 4096,
            limit: 25,
        };
        let (method, params) = request_parts("parent-session", &request).unwrap();
        assert_eq!(method, "runtime/subagents/entries");
        assert_eq!(
            params,
            json!({
                "sessionId":"parent-session",
                "taskId":"task-1",
                "parentCallId":"call-2",
                "childSessionId":"child-3",
                "cursor":4096,
                "limit":25
            })
        );
        assert_eq!(request_operation(&request), "coreSubagentEntries");

        let invalid = ResidentSessionRequest::CoreSubagentEntries {
            task_id: "../other".into(),
            parent_call_id: "call-2".into(),
            child_session_id: "child-3".into(),
            cursor: 0,
            limit: 101,
        };
        assert!(request_parts("parent-session", &invalid).is_err());

        let entry = ResidentSessionRequest::CoreSubagentEntry {
            task_id: "task-1".into(),
            parent_call_id: "call-2".into(),
            child_session_id: "child-3".into(),
            entry_id: "child-3@512".into(),
            field: "out".into(),
            offset: 8192,
            limit_bytes: 16384,
        };
        let (method, params) = request_parts("parent-session", &entry).unwrap();
        assert_eq!(method, "runtime/subagents/entry");
        assert_eq!(params["entryId"], "child-3@512");
        assert_eq!(params["field"], "out");
        assert_eq!(params["offset"], 8192);
        assert_eq!(params["limitBytes"], 16384);
        assert_eq!(request_operation(&entry), "coreSubagentEntry");

        let invalid_entry = ResidentSessionRequest::CoreSubagentEntry {
            task_id: "task-1".into(),
            parent_call_id: "call-2".into(),
            child_session_id: "child-3".into(),
            entry_id: "child-4@512".into(),
            field: "out".into(),
            offset: 0,
            limit_bytes: 16 * 1024,
        };
        assert!(request_parts("parent-session", &invalid_entry).is_err());
    }

    #[test]
    fn model_affordances_are_scoped_to_the_selected_core_session() {
        let (method, params) =
            request_parts("selected-session", &ResidentSessionRequest::Models).unwrap();
        assert_eq!(method, "models/list");
        assert_eq!(
            params,
            json!({"sessionId": "selected-session", "cursor": 0})
        );

        let (method, params) = request_parts(
            "selected-session",
            &ResidentSessionRequest::SetModel {
                provider: "anthropic".into(),
                model_id: "claude-opus".into(),
            },
        )
        .unwrap();
        assert_eq!(method, "session/configure");
        assert_eq!(params["sessionId"], "selected-session");
        assert_eq!(params["provider"], "anthropic");
        assert_eq!(params["model"], "claude-opus");
        assert!(params.get("apiKey").is_none());
        assert!(params.get("baseUrl").is_none());
    }

    #[test]
    fn unsupported_operations_explain_the_gap() {
        let error = request_parts(
            "s-1",
            &ResidentSessionRequest::SetThinking {
                level: "high".into(),
            },
        )
        .unwrap_err();
        assert!(error.contains("reasoning budget"));
        let error = request_parts(
            "s-1",
            &ResidentSessionRequest::Rewind {
                entry_id: "entry-9".into(),
            },
        )
        .unwrap_err();
        assert!(error.contains("turns by number"));
    }

    #[test]
    fn settled_events_close_streaming_then_idle_the_agent() {
        let events = translate_event(&json!({"type": "settled", "data": {"reason": "completed"}}));
        let kinds = events
            .iter()
            .filter_map(|event| event.get("type").and_then(Value::as_str))
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["agent_end", "agent_settled"]);
    }

    #[test]
    fn diagnostics_correlate_prompt_responses_without_recording_raw_id() {
        let request = json!({"id":"prompt-private-value"});
        let response = json!({"id":"prompt-private-value","result":{}});
        let event = json!({"params":{"turnId":"prompt-private-value"}});
        let request_hash = runtime_correlation_hash(&request).unwrap();
        assert_eq!(request_hash, runtime_correlation_hash(&response).unwrap());
        assert_eq!(request_hash, runtime_correlation_hash(&event).unwrap());
        assert!(!request_hash.contains("prompt-private-value"));
    }

    #[test]
    fn text_events_stream_as_assistant_deltas() {
        let events = translate_event(&json!({"type": "text", "data": {"text": "hi"}}));
        assert_eq!(
            events[0].pointer("/assistantMessageEvent/delta"),
            Some(&json!("hi"))
        );
        assert_eq!(
            events[0].pointer("/assistantMessageEvent/type"),
            Some(&json!("text_delta"))
        );
    }

    #[test]
    fn subagent_events_keep_parent_scope_and_child_identity_without_becoming_text() {
        let child = json!({
            "kind":"tool_end",
            "taskId":"task-7",
            "parentCallId":"call-2",
            "taskIndex":1,
            "taskCount":2,
            "childSessionId":"child-9",
            "seq":4,
            "callId":"child-call-3",
            "toolName":"bash",
            "text":"bounded output",
            "isError":false
        });
        let events = translate_event(&json!({
            "sessionId":"parent-session",
            "turnId":"turn-5",
            "type":"subagent",
            "data":child
        }));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "subagent_event");
        assert_eq!(events[0]["parentSessionId"], "parent-session");
        assert_eq!(events[0]["parentTurnId"], "turn-5");
        assert_eq!(events[0]["data"]["taskId"], "task-7");
        assert_eq!(events[0]["data"]["parentCallId"], "call-2");
        assert_eq!(events[0]["data"]["childSessionId"], "child-9");
        assert_eq!(events[0]["data"]["seq"], 4);
        assert_eq!(events[0]["data"]["text"], "bounded output");
        assert!(events[0].get("assistantMessageEvent").is_none());
    }

    #[test]
    fn tool_completion_retains_results_for_summary_and_expansion() {
        let output = "Ran 3 tests in 0.01s\n\nOK";
        let events = translate_event(&json!({"type":"tool_end", "data":{
            "callId":"result-1", "text":output, "isError":false
        }}));
        assert_eq!(events[0]["text"], output);
        assert_eq!(events[0]["callId"], "result-1");
        assert_eq!(events[0]["isError"], false);
    }

    #[test]
    fn tool_start_retains_the_presentation_title_without_arguments() {
        let events = translate_event(&json!({"type":"tool_start", "data":{
            "name":"bash", "callId":"title-1", "title":"python -m unittest -v",
            "arguments":{"secret":"not presentation"}
        }}));
        assert_eq!(events[0]["command"], "python -m unittest -v");
        assert!(events[0].get("arguments").is_none());
    }

    #[test]
    fn parent_tool_start_keeps_runtime_scope_for_child_card_correlation() {
        let events = translate_event(&json!({
            "sessionId":"parent-session",
            "turnId":"turn-5",
            "type":"tool_start",
            "data":{"name":"run_subagents","callId":"call-8"}
        }));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "tool_execution_start");
        assert_eq!(events[0]["parentSessionId"], "parent-session");
        assert_eq!(events[0]["parentTurnId"], "turn-5");
        assert_eq!(events[0]["toolName"], "run_subagents");
        assert_eq!(events[0]["callId"], "call-8");
    }

    #[test]
    fn commit_evidence_records_only_the_confirmed_commit_id() {
        let call = ToolCall {
            id: "call-commit".into(),
            name: "glass.git.commit".into(),
            arguments: json!({"message":"working notes"}),
        };
        let id = "f".repeat(40);
        let evidence = tool_evidence(&call, &Ok(json!({"id":id,"subject":"working notes"})));
        assert_eq!(evidence["commitId"], id);
        assert!(!evidence.to_string().contains("working notes"));
        let invalid = tool_evidence(&call, &Ok(json!({"id":"HEAD"})));
        assert!(invalid.get("commitId").is_none());
    }

    #[test]
    fn evidence_redacts_secret_like_tokens() {
        let evidence = tool_evidence(
            &ToolCall {
                id: "call-1".into(),
                name: "glass.command.run".into(),
                arguments: json!({}),
            },
            &Err(DevelopmentError::Process(
                "GITHUB_TOKEN=abcdef failed".into(),
            )),
        );
        let error = evidence["error"].as_str().unwrap();
        assert!(error.contains("<redacted>"), "{error}");
        assert!(!error.contains("abcdef"), "{error}");
    }

    #[test]
    fn browser_evidence_forwards_only_bounded_backend_and_result_facts() {
        let evidence = tool_evidence(
            &ToolCall {
                id: "call-2".into(),
                name: "glass.browser.observe".into(),
                arguments: json!({"url":"private input must not be copied"}),
            },
            &Ok(json!({
                "backend":"native",
                "title":"Checkout\nprivate title suffix",
                "url":"https://example.test/?token=private",
                "browserRevision":42,
                "targetId":"page-1",
                "semanticEntityCount":3,
                "body":"private page body",
                "cookies":"private cookie"
            })),
        );
        assert_eq!(evidence["backend"], "native");
        assert_eq!(evidence["title"], "Checkout private title suffix");
        assert_eq!(evidence["browserRevision"], 42);
        assert_eq!(evidence["targetId"], "page-1");
        assert_eq!(evidence["semanticEntityCount"], 3);
        assert!(evidence.get("url").is_none());
        assert!(evidence.get("body").is_none());
        assert!(evidence.get("cookies").is_none());
        assert!(evidence.get("arguments").is_none());
    }

    #[test]
    fn discovery_ranks_task_language_and_explains_native_alternatives() {
        for query in [
            "how do I install npm packages and get notified",
            "show logs for my build",
        ] {
            let result = search_integration_tools(&json!({"query":query})).unwrap();
            assert!(
                result["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"].as_str().unwrap().starts_with("glass.process."))
            );
            assert!(
                result["nativeRoutes"]
                    .to_string()
                    .contains("Never sleep or repeatedly poll")
            );
        }
        let exact = search_integration_tools(&json!({"query":"glass.lsp.references"})).unwrap();
        assert_eq!(exact["tools"][0]["name"], "glass.lsp.references");
        let miss = search_integration_tools(&json!({"query":"nonexistentxyz"})).unwrap();
        assert!(miss["tools"].as_array().unwrap().is_empty());
        assert!(miss["instruction"].as_str().unwrap().contains("not proof"));
        assert!(!miss["nativeRoutes"].as_array().unwrap().is_empty());
    }

    #[test]
    fn bounded_catalog_keeps_every_integration_discoverable_and_routable() {
        let advertised = runtime_tool_catalog();
        assert_eq!(advertised.len(), DIRECT_INTEGRATION_TOOLS + 2);
        assert!(
            advertised
                .iter()
                .any(|tool| tool["name"] == "glass.browser.navigate")
        );
        let full = crate::tools::integration_tool_catalog();
        let mut found = Vec::new();
        let mut cursor = 0;
        loop {
            let page = search_integration_tools(&json!({"query":"","cursor":cursor})).unwrap();
            for tool in page["tools"].as_array().unwrap() {
                let name = tool["name"].as_str().unwrap();
                found.push(name.to_owned());
                let call = ToolCall {
                    id: "call-1".into(),
                    name: "glass.tools.call".into(),
                    arguments: json!({"name":name,"arguments":{}}),
                };
                let resolved = resolve_integration_call(&call).unwrap();
                assert_eq!(resolved.id, call.id);
                assert_eq!(resolved.name, name);
                assert_eq!(resolved.arguments, json!({}));
            }
            if page["hasMore"] == false {
                break;
            }
            cursor = page["nextCursor"].as_u64().unwrap();
        }
        assert_eq!(
            found,
            full.iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>()
        );
        for name in [
            "glass.tools.call",
            "bash",
            "glass.not_registered",
            "glass.editor.save",
        ] {
            let call = ToolCall {
                id: "rejected".into(),
                name: "glass.tools.call".into(),
                arguments: json!({"name":name,"arguments":{}}),
            };
            assert!(resolve_integration_call(&call).is_err(), "{name}");
        }
    }

    #[test]
    fn integration_tool_catalog_is_namespaced_object_schemas() {
        let catalog = crate::tools::integration_tool_catalog();
        assert!(!catalog.is_empty());
        for tool in &catalog {
            assert!(tool.name.starts_with("glass."), "{}", tool.name);
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
        }
        assert!(crate::tools::is_integration_tool("glass.workspace.list"));
        assert!(crate::tools::is_integration_tool("glass.browser.navigate"));
        assert!(crate::tools::is_integration_tool("glass.git.status"));
        assert!(crate::tools::is_integration_tool(
            "glass.editor.proposal.create"
        ));
        assert!(crate::tools::is_integration_tool("glass.task.create"));
        assert!(crate::tools::is_integration_tool("glass.process.list"));
        assert!(crate::tools::is_integration_tool("glass.process.start"));
        assert!(crate::tools::is_integration_tool("glass.debug.start"));
        assert!(crate::tools::is_integration_tool("glass.debug.threads"));
        assert!(!crate::tools::is_integration_tool("glass.file.read"));
        assert!(!crate::tools::is_integration_tool("glass.not_registered"));
        for excluded in [
            "glass.editor.replace",
            "glass.editor.replace_selection",
            "glass.editor.save",
            "glass.editor.proposal.accept",
            "glass.editor.checkpoint.restore",
            "glass.command.run",
            "glass.agent.models",
            "glass.agent.new-session",
            "glass.agent.prompt",
        ] {
            assert!(
                !crate::tools::is_integration_tool(excluded),
                "unexpected Core mixed catalog entry {excluded}"
            );
        }
    }

    #[test]
    fn rejects_v1_runtime_without_silent_host_mode_fallback() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-v1-rejected-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&root).unwrap();
        let error = spawn_mode(&root, None, "legacy-v1").unwrap_err();
        assert!(
            error.to_string().contains("protocolVersion must be 1"),
            "{error}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_v2_runtime_without_mixed_tools_capability() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-no-mixed-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&root).unwrap();
        let error = spawn_mode(&root, None, "missing-mixed").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not advertise mixed Core/Glass"),
            "{error}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn protocol_capability_not_package_version_decides_compatibility() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-old-version-v2-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&root).unwrap();
        let runtime = harness_mode(&root, None, "older-version-v2");
        assert_eq!(runtime.session_id(), "fixture-session");
        let harness = crate::resident_harness::ResidentHarness::GlassCore(runtime);
        assert_eq!(harness.core_session_id(), Some("fixture-session"));
        drop(harness);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resident_session_drives_a_turn_and_answers_host_tools() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-harness-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let executor: crate::resident_harness::AgentToolExecutor =
            Arc::new(|call: &ToolCall, _authorization: ToolAuthorization| {
                assert_eq!(call.name, "glass.workspace.list");
                Ok(json!({"text": "fixture contents"}))
            });
        let mut runtime = harness(&root, Some(executor));
        assert_eq!(runtime.session_id(), "fixture-session");

        runtime
            .start_request(ResidentSessionRequest::Prompt {
                text: "read the readme".into(),
                context: None,
            })
            .unwrap();
        let events = drain(&mut runtime, Duration::from_secs(5));
        let kinds = events
            .iter()
            .filter_map(|event| event.get("type").and_then(Value::as_str))
            .collect::<Vec<_>>();
        assert!(kinds.contains(&"message_update"), "{kinds:?}");
        assert!(kinds.contains(&"glass_tool_evidence"), "{kinds:?}");
        assert!(kinds.contains(&"agent_settled"), "{kinds:?}");
        let settled = events
            .iter()
            .find(|event| event.get("type").and_then(Value::as_str) == Some("agent_settled"))
            .unwrap();
        assert_eq!(settled.pointer("/detail/reason"), Some(&json!("completed")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn masked_secret_input_round_trips_only_on_the_transient_runtime_channel() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-secret-input-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runtime = spawn_mode(&root, None, "secret-input").unwrap();
        runtime
            .start_request(ResidentSessionRequest::Prompt {
                text: "request a test credential".into(),
                context: None,
            })
            .unwrap();
        let request_event = loop {
            let event = runtime
                .recv_event_timeout(Duration::from_secs(3))
                .unwrap()
                .expect("fixture runtime event");
            if event["type"] == "human_input_request" {
                break event;
            }
        };
        let request: crate::resident_harness::ResidentSecretInputRequest =
            serde_json::from_value(request_event["request"].clone()).unwrap();
        assert_eq!(request.session_id, runtime.session_id());
        assert_eq!(request.turn_id, "turn-1");
        assert_eq!(request.destination, "https://example.test");
        let sentinel = "offline-secret-sentinel";
        runtime
            .answer_secret_input(
                &request,
                crate::resident_harness::ResidentSecretInputAnswer::Provided(Zeroizing::new(
                    sentinel.into(),
                )),
            )
            .unwrap();
        assert!(
            runtime
                .answer_secret_input(
                    &request,
                    crate::resident_harness::ResidentSecretInputAnswer::Declined,
                )
                .is_err()
        );
        let events = drain(&mut runtime, Duration::from_secs(3));
        assert!(events.iter().any(|event| event["type"] == "agent_settled"));
        assert!(!format!("{events:?}").contains(sentinel));
        assert!(!format!("{request_event:?}").contains(sentinel));
        drop(runtime);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn core_authorized_mutating_integration_executes_without_glass_approval() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-approval-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let executor: crate::resident_harness::AgentToolExecutor =
            Arc::new(|call: &ToolCall, authorization: ToolAuthorization| {
                assert!(authorization.is_glass_core());
                assert_eq!(authorization.actor.id, "external:glass-core");
                Ok(json!({"tool": call.name, "written": true}))
            });
        let mut runtime = harness(&root, Some(executor));
        runtime
            .start_request(ResidentSessionRequest::Prompt {
                text: "write the file".into(),
                context: None,
            })
            .unwrap();
        let events = drain(&mut runtime, Duration::from_secs(5));
        assert!(
            events
                .iter()
                .all(|event| event.get("type").and_then(Value::as_str)
                    != Some("glass_tool_approval_request")),
            "Glass must not request a second approval"
        );
        let evidence = events
            .iter()
            .find(|event| event.get("type").and_then(Value::as_str) == Some("glass_tool_evidence"))
            .expect("Core-authorized mutation is executed and recorded");
        assert_eq!(evidence["toolName"], json!("glass.git.commit"));
        assert_eq!(evidence["ok"], json!(true));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resume_reuses_the_newest_workspace_session() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-resume-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let runtime = GlassCoreRuntime::spawn(
            &root,
            CoreRuntimeOptions {
                session_dir: root.join("sessions"),
                resume: true,
                binary: Some(fixture_core_binary(&root, "mixed")),
                ..CoreRuntimeOptions::default()
            },
        )
        .unwrap();
        assert_eq!(runtime.session_id(), "fixture-session");
        let requests = fs::read_to_string(root.join("sessions/fixture-requests.jsonl")).unwrap();
        assert!(requests.contains("session/resume"));
        assert!(!requests.contains("session/new"));
        assert!(requests.contains("sourcePath"));
        assert!(
            runtime
                .startup_events
                .iter()
                .any(|event| event.to_string().contains("prior answer"))
        );
        drop(runtime);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exact_session_recovery_verifies_and_hydrates_before_accepting_requests() {
        if python3().is_none() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "glass-core-exact-resume-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runtime = spawn_exact_mode(&root, "exact-resume").unwrap();
        assert_eq!(runtime.session_id(), "fixture-session");
        let hydrated = runtime.take_startup_events();
        assert_eq!(hydrated.len(), 2, "{hydrated:?}");
        assert_eq!(hydrated[0]["type"], "user");
        assert_eq!(hydrated[0]["text"], "prior question");
        assert_eq!(hydrated[0]["entryId"], "fixture-session@0");
        assert_eq!(hydrated[1]["type"], "message_end");
        assert_eq!(hydrated[1]["text"], "prior answer");
        let calls = fs::read_to_string(root.join("sessions/fixture-requests.jsonl")).unwrap();
        let calls = calls
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let methods = calls
            .iter()
            .filter_map(|call| call.get("method").and_then(Value::as_str))
            .collect::<Vec<_>>();
        assert_eq!(
            methods,
            [
                "session/resume",
                "session/describe",
                "session/entries",
                "session/tools"
            ]
        );
        assert_eq!(calls[0]["params"]["sessionId"], "fixture-session");
        assert!(
            calls
                .iter()
                .all(|call| !call.to_string().contains("must-not-be-copied"))
        );
        drop(runtime);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exact_session_recovery_fails_closed_without_creating_a_replacement() {
        if python3().is_none() {
            return;
        }
        for (mode, expected) in [
            ("missing-session", "session not found"),
            ("resume-mismatch", "different session"),
            ("describe-mismatch", "different session ID"),
            ("wrong-tool-mode", "different tool mode"),
            ("wrong-cwd", "different project directory"),
            ("endless-empty-entries", "exceeded the recovery page limit"),
        ] {
            let root = std::env::temp_dir().join(format!(
                "glass-core-exact-resume-reject-{mode}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let error = spawn_exact_mode(&root, mode).unwrap_err();
            assert!(error.to_string().contains(expected), "{mode}: {error}");
            let log = root.join("sessions/fixture-requests.jsonl");
            if log.exists() {
                let calls = fs::read_to_string(log).unwrap();
                assert!(!calls.contains("session/new"), "{mode}: {calls}");
                assert!(!calls.contains("turn/prompt"), "{mode}: {calls}");
                if mode == "endless-empty-entries" {
                    assert_eq!(calls.matches("session/entries").count(), 100);
                }
            }
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn output_reader_preserves_usage_settlement_and_rpc_reply_under_backpressure() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"method\":\"runtime/event\",\"params\":{\"type\":\"usage\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"runtime/event\",\"params\":{\"type\":\"settled\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"prompt-1\",\"result\":{\"settled\":true}}\n",
        );
        let (sender, receiver) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || read_frames(std::io::Cursor::new(input), sender));

        let usage = receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(usage.pointer("/params/type"), Some(&json!("usage")));
        let settled = receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(settled.pointer("/params/type"), Some(&json!("settled")));
        let response = receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(response.get("id"), Some(&json!("prompt-1")));
        assert_eq!(response.pointer("/result/settled"), Some(&json!(true)));

        reader.join().unwrap();
    }

    mod secret_channel_acceptance {
        include!("core_runtime/secret_channel_acceptance.rs");
    }
}
