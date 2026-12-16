//! Governed host tools the marble process owns and executes itself.
//!
//! Core executes its native coding tools in a mixed session; only these
//! `glass.*` integrations come back over `tool/execute`. Every path is resolved
//! against one workspace root, so an approved tool cannot reach outside it.

use crate::MarbleError;
use crate::browser::BrowserPool;
use crate::crates::{CRATES_TOOL, CrateMap};
use glass_runtime_client::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORKSPACE_LIST: &str = "glass.workspace.list";
pub const WORKSPACE_READ: &str = "glass.workspace.read";
pub const WORKSPACE_WRITE: &str = "glass.workspace.write";
pub const WORKSPACE_SEARCH: &str = "glass.workspace.search";
/// Ask another marble a question in its area and get a follow-up turn with
/// its answer.
pub const MARBLE_ASK: &str = "glass.marble.ask";
/// The roster: who else exists, what each is for, and whether it is free.
pub const MARBLE_LIST: &str = "glass.marble.list";
/// Lead only: pass the whole request to another Marble, which replies to the
/// person directly.
pub const MARBLE_HANDOFF: &str = "glass.marble.handoff";
/// Send parts of a request to several Marbles and resume with their replies.
/// Outside group rounds only Lead orchestrates this way.
pub const MARBLE_DELEGATE: &str = "glass.marble.delegate";
/// This Marble's real tools, with when and how to use each.
pub const TOOLS_LIST: &str = "glass.tools.list";
/// One tool's manual entry: purpose, input example and output delivery.
pub const TOOLS_DESCRIBE: &str = "glass.tools.describe";
/// Save a short lesson about using a tool for later sessions.
pub const TOOLS_TIP: &str = "glass.tools.tip";
/// Attach a workspace image or file to the reply as a native chat card.
pub const REPLY_ATTACH: &str = "glass.reply.attach";
/// Draw a chart that renders natively in the reply.
pub const CHART_CREATE: &str = "glass.chart.create";
/// Capture the host's screen as an image attached to the reply.
pub const SCREEN_CAPTURE: &str = "glass.screen.capture";
/// Create one agent-owned routine.
pub const ROUTINE_CREATE: &str = "glass.routine.create";
/// List this Marble's routines.
pub const ROUTINE_LIST: &str = "glass.routine.list";
/// Update one agent-owned routine.
pub const ROUTINE_UPDATE: &str = "glass.routine.update";
/// Delete one agent-owned routine.
pub const ROUTINE_DELETE: &str = "glass.routine.delete";
/// Save a reusable skill and its bounded files.
pub const SKILL_SAVE: &str = "glass.skill.save";
/// Run a saved skill's executable entrypoint in the sandboxed workspace.
pub const SKILL_RUN: &str = "glass.skill.run";
/// List this Marble's configured connectors and their cached tool inventory.
pub const CONNECTOR_LIST: &str = "glass.connector.list";
/// Call one tool on a connector this Marble is explicitly granted to use.
pub const CONNECTOR_CALL: &str = "glass.connector.call";
/// List this Marble's durable communication channels.
pub const CHANNEL_LIST: &str = "glass.channel.list";
/// Create an exact outbound channel draft without sending it.
pub const CHANNEL_DRAFT: &str = "glass.channel.draft";
/// Ask the owner to approve one exact channel draft for sending.
pub const CHANNEL_SEND: &str = "glass.channel.send";
/// Create one durable report/dashboard Page.
pub const PAGE_CREATE: &str = "glass.page.create";
/// Update one owned Page with a revision check.
pub const PAGE_UPDATE: &str = "glass.page.update";
/// List this Marble's Pages.
pub const PAGE_LIST: &str = "glass.page.list";
/// Generate one provider-backed image and attach it to the reply.
pub const MEDIA_GENERATE_IMAGE: &str = "glass.media.generate_image";
/// Upload one workspace file or attachment to Google Drive with resumable upload.
pub const MEDIA_UPLOAD_DRIVE: &str = "glass.media.upload_drive";
/// Recall durable memories relevant to one query.
pub const MEMORY_RECALL: &str = "glass.memory.recall";
/// Save one durable memory explicitly.
pub const MEMORY_REMEMBER: &str = "glass.memory.remember";
/// Search the local transcript history.
pub const TRANSCRIPT_SEARCH: &str = "glass.transcript.search";
/// Read this Marble's token usage, provider-quota status, and usage budgets.
pub const USAGE_GET: &str = "glass.usage.get";
/// Start host-run OAuth for one connector and surface the inline handoff.
pub const CONNECTOR_OAUTH_START: &str = "glass.connector.oauth.start";
/// Ask the owner to complete browser sign-in inside the live desktop frame.
pub const BROWSER_SIGN_IN_HANDOFF: &str = "glass.browser.sign_in_handoff";
/// Create one durable board task and optionally run it on a worker.
pub const TASK_CREATE: &str = "glass.task.create";
/// List durable board tasks visible to this Marble.
pub const TASK_LIST: &str = "glass.task.list";
/// Update owner-controlled board task progress or settlement.
pub const TASK_UPDATE: &str = "glass.task.update";
/// List active and durable workers.
pub const WORKER_LIST: &str = "glass.worker.list";
/// Correct one running worker without stopping it.
pub const WORKER_STEER: &str = "glass.worker.steer";
/// Stop one running worker cooperatively.
pub const WORKER_STOP: &str = "glass.worker.stop";
/// Add or update one owned item on a durable task's team board.
pub const BOARD_UPDATE: &str = "glass.board.update";
/// Convene one bounded council for a judgment call.
pub const COUNCIL_CONVENE: &str = "glass.council.convene";
/// Add or revise this member's structured council proposal.
pub const COUNCIL_PROPOSE: &str = "glass.council.propose";
/// Record a structured critique of one proposal.
pub const COUNCIL_CRITIQUE: &str = "glass.council.critique";
/// Record this member's structured council vote.
pub const COUNCIL_VOTE: &str = "glass.council.vote";
/// Chair-only council synthesis and decision.
pub const COUNCIL_DECIDE: &str = "glass.council.decide";
/// Start one coding CLI in a real Herdr terminal.
pub const CLI_START: &str = "glass.cli.start";
/// Send follow-up input to one running coding CLI.
pub const CLI_SEND: &str = "glass.cli.send";
/// Read a bounded redacted semantic output window from one coding CLI.
pub const CLI_READ: &str = "glass.cli.read";
/// Read one coding CLI session or every session.
pub const CLI_STATUS: &str = "glass.cli.status";
/// Stop one coding CLI session.
pub const CLI_STOP: &str = "glass.cli.stop";
/// List coding CLI sessions and provider quota.
pub const CLI_LIST: &str = "glass.cli.list";

/// Tools the Marble host answers itself. Most only shape Marble-owned state or
/// reply artifacts; coding CLI control is deliberately here because the CLI
/// contract starts and steers host sessions without an owner approval card.
/// Entries that write or spend external resources are posture-visible through
/// [`is_write_tool`].
pub const MARBLE_TOOLS: &[&str] = &[
    TOOLS_LIST,
    TOOLS_DESCRIBE,
    TOOLS_TIP,
    MARBLE_LIST,
    MARBLE_ASK,
    MARBLE_HANDOFF,
    MARBLE_DELEGATE,
    REPLY_ATTACH,
    CHART_CREATE,
    SCREEN_CAPTURE,
    ROUTINE_CREATE,
    ROUTINE_LIST,
    ROUTINE_UPDATE,
    ROUTINE_DELETE,
    SKILL_SAVE,
    SKILL_RUN,
    CONNECTOR_LIST,
    CONNECTOR_CALL,
    CHANNEL_LIST,
    CHANNEL_DRAFT,
    CHANNEL_SEND,
    PAGE_CREATE,
    PAGE_UPDATE,
    PAGE_LIST,
    MEDIA_GENERATE_IMAGE,
    MEDIA_UPLOAD_DRIVE,
    CONNECTOR_OAUTH_START,
    BROWSER_SIGN_IN_HANDOFF,
    MEMORY_RECALL,
    MEMORY_REMEMBER,
    TRANSCRIPT_SEARCH,
    USAGE_GET,
    TASK_CREATE,
    TASK_LIST,
    TASK_UPDATE,
    WORKER_LIST,
    WORKER_STEER,
    WORKER_STOP,
    BOARD_UPDATE,
    COUNCIL_CONVENE,
    COUNCIL_PROPOSE,
    COUNCIL_CRITIQUE,
    COUNCIL_VOTE,
    COUNCIL_DECIDE,
    CLI_START,
    CLI_SEND,
    CLI_READ,
    CLI_STATUS,
    CLI_STOP,
    CLI_LIST,
    crate::desktop::DESKTOP_STATUS,
    crate::desktop::DESKTOP_SCREENSHOT,
    crate::desktop::DESKTOP_OBSERVE,
    crate::desktop::DESKTOP_ACT,
    crate::desktop::DESKTOP_INPUT,
    crate::desktop::DESKTOP_LAUNCH_APP,
    crate::desktop::DESKTOP_WINDOWS,
    crate::desktop::DESKTOP_WAIT,
];

/// Tools hidden from non-Leads outside group rounds. Inside a group round,
/// delegation is a peer tool while handoff remains Lead-only.
pub const LEAD_TOOLS: &[&str] = &[MARBLE_HANDOFF, MARBLE_DELEGATE];

/// Core's own tools a Marble can be given, one by one.
pub const CORE_TOOLS: &[&str] = &[
    "bash",
    "state",
    "web_search",
    "web_fetch",
    "checkpoint",
    "rewind",
    "wait",
    "subagent",
];

/// Core tools that can change the workspace, the machine or the desktop.
pub const CORE_WRITE_TOOLS: &[&str] = &["bash", "checkpoint", "rewind"];

/// The `browser_*` tools come from the installed glass-browser; access to
/// them is one switch because their catalog is versioned with that binary.
pub const BROWSER_TOOLS: &str = "browser";
pub const BROWSER_READ: &str = "browser_read";
pub const BROWSER_ACT: &str = "browser_act";
pub const DESKTOP_CONTROL: &str = "desktop_control";

/// Which tools one Marble holds: each Core tool by name, and each host tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTools {
    /// Core tools by name plus browser read/act access.
    /// Older cards stored `true`/`false` for all-or-nothing access.
    #[serde(default, deserialize_with = "native_tools")]
    pub native: Vec<String>,
    #[serde(default)]
    pub allowed: Vec<String>,
    /// Pebbles (Core subagents) this Marble may run at once; 0 disables them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pebbles: Option<u8>,
}

/// Default number of Pebbles a Marble may run at once.
pub const DEFAULT_PEBBLES: u8 = 3;
/// Core runs at most this many subagents concurrently.
pub const MAX_PEBBLES: u8 = 4;

fn native_tools<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Native {
        All(bool),
        Some(Vec<String>),
    }
    Ok(match Native::deserialize(deserializer)? {
        Native::All(true) => all_native_tools(),
        Native::All(false) => Vec::new(),
        Native::Some(names) => names,
    })
}

/// Every Core tool plus host-owned browser access.
pub fn all_native_tools() -> Vec<String> {
    CORE_TOOLS
        .iter()
        .copied()
        .chain([BROWSER_TOOLS, DESKTOP_CONTROL])
        .map(str::to_owned)
        .collect()
}

impl AgentTools {
    pub(crate) fn validate(&mut self) -> Result<(), String> {
        let catalog = ToolRouter::catalog();
        if self
            .allowed
            .iter()
            .any(|name| !catalog.iter().any(|tool| tool.name == *name))
        {
            return Err("unknown Marble tool".into());
        }
        if self.native.iter().any(|name| {
            !matches!(
                name.as_str(),
                BROWSER_TOOLS | BROWSER_READ | BROWSER_ACT | DESKTOP_CONTROL
            ) && !CORE_TOOLS.contains(&name.as_str())
        }) {
            return Err("unknown Core tool".into());
        }
        if self.pebbles.is_some_and(|limit| limit > MAX_PEBBLES) {
            return Err(format!(
                "a Marble can run at most {MAX_PEBBLES} pebbles at once"
            ));
        }
        self.allowed.sort_unstable();
        self.allowed.dedup();
        self.native.sort_unstable();
        self.native.dedup();
        Ok(())
    }

    pub(crate) fn allows(&self, name: &str) -> bool {
        self.allowed.iter().any(|tool| tool == name)
    }

    pub(crate) fn allows_host_tool(&self, name: &str) -> bool {
        self.allows(name)
            || (name.starts_with("glass.browser.")
                && name != BROWSER_SIGN_IN_HANDOFF
                && if crate::browser::is_act_tool(name) {
                    self.browser_act()
                } else {
                    self.browser_read()
                })
            || (name.starts_with("glass.desktop.") && self.desktop())
    }

    /// Whether this card holds the named Core tool.
    pub fn has_native(&self, name: &str) -> bool {
        self.native.iter().any(|tool| tool == name)
    }

    pub fn browser(&self) -> bool {
        self.browser_read() || self.browser_act()
    }

    pub fn browser_read(&self) -> bool {
        self.has_native(BROWSER_TOOLS) || self.has_native(BROWSER_READ)
    }

    pub fn browser_act(&self) -> bool {
        self.has_native(BROWSER_TOOLS) || self.has_native(BROWSER_ACT)
    }

    pub fn desktop(&self) -> bool {
        self.has_native(DESKTOP_CONTROL)
    }

    /// How many Pebbles this Marble may run at once.
    pub fn pebble_limit(&self) -> u8 {
        if !self.has_native("subagent") {
            return 0;
        }
        self.pebbles.unwrap_or(DEFAULT_PEBBLES).min(MAX_PEBBLES)
    }
}

/// Whether an error came from calling a tool wrongly rather than from the
/// world, so the model is told how to call it.
pub fn is_misuse(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        " is required",
        "required",
        "missing",
        "invalid",
        "must be",
        "expected",
        "unknown field",
        "not a string",
        "needs ",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

/// Whether one governed tool changes the workspace.
pub fn is_write_tool(name: &str) -> bool {
    name == WORKSPACE_WRITE
        || crate::browser::is_act_tool(name)
        || matches!(
            name,
            crate::desktop::DESKTOP_ACT
                | crate::desktop::DESKTOP_INPUT
                | crate::desktop::DESKTOP_LAUNCH_APP
                | ROUTINE_CREATE
                | ROUTINE_UPDATE
                | ROUTINE_DELETE
                | SKILL_SAVE
                | SKILL_RUN
                | CONNECTOR_CALL
                | CONNECTOR_OAUTH_START
                | CHANNEL_DRAFT
                | CHANNEL_SEND
                | PAGE_CREATE
                | PAGE_UPDATE
                | MEDIA_GENERATE_IMAGE
                | MEDIA_UPLOAD_DRIVE
                | MEMORY_REMEMBER
                | TASK_CREATE
                | TASK_UPDATE
                | BOARD_UPDATE
                | COUNCIL_CONVENE
                | COUNCIL_PROPOSE
                | COUNCIL_CRITIQUE
                | COUNCIL_VOTE
                | COUNCIL_DECIDE
                | CLI_START
                | CLI_SEND
                | CLI_STOP
                | WORKER_STEER
                | WORKER_STOP
        )
}

/// Who is asking for one governed call: the chat and the turn it belongs to.
///
/// Coordination is per conversation, because that is the unit that read a file
/// and later wants to write it. An empty scope is a one-shot call outside a
/// chat, and it takes no part in coordination.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolScope {
    pub conversation_id: String,
    pub task_id: String,
    pub(crate) device_time_zone: Option<String>,
}

impl ToolScope {
    pub fn new(conversation_id: impl Into<String>, task_id: impl Into<String>) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            task_id: task_id.into(),
            device_time_zone: None,
        }
    }

    pub fn is_bound(&self) -> bool {
        !self.conversation_id.is_empty()
    }
}

/// Another chat's work that a write is about to replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTension {
    /// The chat whose version would be lost, when the host knows it.
    pub conversation_id: String,
    /// True when this chat read an older version of the same file.
    pub stale: bool,
}

/// Another chat's work that an approval card or a refused write must mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathConflict {
    /// Workspace-relative path both chats are working in.
    pub path: String,
    /// What the person should know before approving.
    pub note: String,
    /// True when the write itself is refused so the other change is not lost.
    pub stale: bool,
}

/// A write that could not run because another chat's version is in the way.
#[derive(Debug)]
pub enum PathWriteError {
    Tension(PathTension),
    Io(std::io::Error),
}

/// How long one chat's write keeps a path flagged for the other chats.
const PATH_CONFLICT_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Bounds the remembered paths a long-running host keeps.
const PATH_LEASE_LIMIT: usize = 4_096;

static PATH_LEASES: OnceLock<PathLeases> = OnceLock::new();

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn disk_fingerprint(path: &Path) -> Option<u64> {
    fs::read(path).ok().map(|bytes| fingerprint(&bytes))
}

#[derive(Debug, Clone, Copy)]
struct SeenPath {
    digest: u64,
    at: u64,
}

#[derive(Debug, Clone)]
struct LastWrite {
    conversation_id: String,
    at: u64,
}

#[derive(Debug, Default)]
struct PathRegistry {
    /// What each chat last read at a path, so a stale base is recognisable.
    seen: HashMap<(PathBuf, String), SeenPath>,
    /// The chat that last wrote a path through this host.
    last_write: HashMap<PathBuf, LastWrite>,
    /// One lock per path, so two lanes cannot write one file at the same time.
    gates: HashMap<PathBuf, Arc<Mutex<()>>>,
}

impl PathRegistry {
    /// Keep the table bounded on a host that runs for months.
    fn prune(&mut self) {
        let total = self.seen.len() + self.last_write.len() + self.gates.len();
        if total <= PATH_LEASE_LIMIT {
            return;
        }
        let ceiling = PATH_LEASE_LIMIT / 2;
        let mut seen: Vec<((PathBuf, String), u64)> = self
            .seen
            .iter()
            .map(|(key, seen)| (key.clone(), seen.at))
            .collect();
        seen.sort_by_key(|(_, at)| *at);
        for (key, _) in seen
            .into_iter()
            .take(self.seen.len().saturating_sub(ceiling))
        {
            self.seen.remove(&key);
        }
        let mut writes: Vec<(PathBuf, u64)> = self
            .last_write
            .iter()
            .map(|(path, last)| (path.clone(), last.at))
            .collect();
        writes.sort_by_key(|(_, at)| *at);
        for (path, _) in writes
            .into_iter()
            .take(self.last_write.len().saturating_sub(ceiling))
        {
            self.last_write.remove(&path);
        }
        let mut gates: Vec<PathBuf> = self.gates.keys().cloned().collect();
        gates.sort();
        for path in gates
            .into_iter()
            .take(self.gates.len().saturating_sub(ceiling))
        {
            self.gates.remove(&path);
        }
    }
}

/// One process-wide table of which chat is working in which workspace path.
///
/// Each lane builds its own [`ToolRouter`], so this cannot live on a router:
/// two chats only see each other because every router shares this table.
#[derive(Debug, Clone, Default)]
pub struct PathLeases {
    inner: Arc<Mutex<PathRegistry>>,
}

impl PathLeases {
    /// The table every router in this process shares.
    pub fn shared() -> Self {
        PATH_LEASES.get_or_init(Self::default).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PathRegistry> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn gate(&self, path: &Path) -> Arc<Mutex<()>> {
        self.lock()
            .gates
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Remember what one chat last saw at a path.
    pub fn note_read(&self, path: &Path, conversation_id: &str, bytes: &[u8]) {
        let mut registry = self.lock();
        registry.seen.insert(
            (path.to_path_buf(), conversation_id.to_string()),
            SeenPath {
                digest: fingerprint(bytes),
                at: unix_millis(),
            },
        );
        registry.prune();
    }

    /// Another chat whose work this write would replace, if any.
    pub fn tension(&self, path: &Path, conversation_id: &str) -> Option<PathTension> {
        let registry = self.lock();
        tension(&registry, path, conversation_id, disk_fingerprint(path))
    }

    /// Write one path for one chat, refusing to replace a version that chat has
    /// not seen. The check, the write, and the record all hold the path's lock,
    /// so two lanes cannot interleave inside one file.
    pub fn write(
        &self,
        path: &Path,
        conversation_id: &str,
        content: &[u8],
    ) -> Result<(), PathWriteError> {
        let gate = self.gate(path);
        let _held = gate.lock().unwrap_or_else(|error| error.into_inner());
        {
            let registry = self.lock();
            if let Some(tension) = tension(&registry, path, conversation_id, disk_fingerprint(path))
            {
                return Err(PathWriteError::Tension(tension));
            }
        }
        fs::write(path, content).map_err(PathWriteError::Io)?;
        let mut registry = self.lock();
        let at = unix_millis();
        registry.seen.insert(
            (path.to_path_buf(), conversation_id.to_string()),
            SeenPath {
                digest: fingerprint(content),
                at,
            },
        );
        registry.last_write.insert(
            path.to_path_buf(),
            LastWrite {
                conversation_id: conversation_id.to_string(),
                at,
            },
        );
        registry.prune();
        Ok(())
    }
}

/// Whether writing `path` now would drop work another chat did.
///
/// Two cases matter. A chat that read an older version has a stale base and must
/// re-read. A chat that never read the file may still be about to replace a
/// write another chat just made, so it has to read first as well.
fn tension(
    registry: &PathRegistry,
    path: &Path,
    conversation_id: &str,
    current: Option<u64>,
) -> Option<PathTension> {
    let seen = registry
        .seen
        .get(&(path.to_path_buf(), conversation_id.to_string()))
        .map(|seen| seen.digest);
    if seen == current {
        return None;
    }
    let other = registry
        .last_write
        .get(path)
        .filter(|last| last.conversation_id != conversation_id);
    if seen.is_some() {
        return Some(PathTension {
            conversation_id: other
                .map(|last| last.conversation_id.clone())
                .unwrap_or_default(),
            stale: true,
        });
    }
    let last = other?;
    if unix_millis().saturating_sub(last.at) > PATH_CONFLICT_WINDOW_MS {
        return None;
    }
    Some(PathTension {
        conversation_id: last.conversation_id.clone(),
        stale: false,
    })
}

/// The governed catalog as a surface document.
///
/// Core owns its native coding tools; these are the integrations Marble executes
/// itself, so they are the ones a person approves. Each entry says what it
/// touches, because "list" and "write" deserve different scrutiny.
pub fn document() -> Value {
    Value::Array(
        ToolRouter::catalog()
            .into_iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "owner": "marble",
                    "effect": if is_write_tool(&tool.name) { "write" } else { "read" },
                    "schema": tool.input_schema,
                })
            })
            .collect(),
    )
}

/// Largest file the read tool returns in one call.
pub const MAX_READ_BYTES: usize = 256 * 1024;
/// Largest payload the write tool accepts in one call.
pub const MAX_WRITE_BYTES: usize = 256 * 1024;
/// Bounded directory listing.
pub const MAX_LIST_ENTRIES: usize = 500;
/// Bounded search: matches returned, files opened, and bytes read.
pub const MAX_SEARCH_MATCHES: usize = 100;
const MAX_SEARCH_FILES: usize = 2_000;
const MAX_SEARCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEARCH_LINE: usize = 200;

/// Directories and files a search never reads: build output, dependencies, and
/// revision or secret metadata that the control layer also refuses.
fn search_skips(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".ssh"
            | "node_modules"
            | "target"
            | ".next"
            | "dist"
            | "build"
            | ".venv"
            | "venv"
            | "__pycache__"
    ) || name == ".env"
        || name.starts_with(".env.")
}

/// Result of executing one governed host tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub text: String,
    pub is_error: bool,
    /// A Marble guard turned the call down (a looping or self ask); nothing
    /// broke, so the chat says it was not asked rather than that it failed.
    pub refused: bool,
    /// Images the model sees with the result, as (media type, base64).
    pub images: Vec<(String, String)>,
    /// Workspace files the host must attach to the visible reply after the
    /// tool succeeds. Browser downloads use this so the transcript never has
    /// to rely on a bare path as the deliverable.
    pub files_to_attach: Vec<PathBuf>,
    /// Structured browser-generated owner-only challenge evidence carried
    /// internally before the result is wrapped as untrusted model text.
    pub(crate) browser_security_challenge:
        Option<Box<crate::browser_challenge::BrowserSecurityChallenge>>,
}

impl ToolOutcome {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
            refused: false,
            images: Vec::new(),
            files_to_attach: Vec::new(),
            browser_security_challenge: None,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            refused: false,
            images: Vec::new(),
            files_to_attach: Vec::new(),
            browser_security_challenge: None,
        }
    }

    pub fn refused(text: impl Into<String>) -> Self {
        Self {
            refused: true,
            ..Self::error(text)
        }
    }

    pub(crate) fn attach_file(mut self, path: PathBuf) -> Self {
        self.files_to_attach.push(path);
        self
    }

    /// Show the model an image with this result. Core takes inline images up
    /// to 512 KiB encoded; a larger one stays in the reply only.
    pub fn with_image(mut self, media: &str, bytes: &[u8]) -> Self {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        if data.len() <= 512 * 1024 {
            self.images.push((media.to_owned(), data));
        }
        self
    }
}

/// Answers the Marble-owned tools ([`MARBLE_TOOLS`]) for the host that wires a
/// roster behind the router.
pub type MarbleHandler =
    std::sync::Arc<dyn Fn(&ToolScope, &str, &Value) -> ToolOutcome + Send + Sync>;

pub(crate) type BrowserProfileSource = std::sync::Arc<dyn Fn() -> String + Send + Sync>;

pub(crate) type BrowserSecurityHandoffHandler = std::sync::Arc<
    dyn Fn(&ToolScope, &crate::browser_challenge::BrowserSecurityChallenge) -> ToolOutcome
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserSecurityHandoffPoint {
    BeforeCall,
    AfterCall,
}

fn browser_security_requirement(
    kind: crate::browser_challenge::BrowserSecurityChallengeKind,
) -> &'static str {
    match kind {
        crate::browser_challenge::BrowserSecurityChallengeKind::Captcha => {
            "an owner-only security check"
        }
        crate::browser_challenge::BrowserSecurityChallengeKind::TwoFactor => {
            "a one-time verification code"
        }
        crate::browser_challenge::BrowserSecurityChallengeKind::Passkey => {
            "passkey or security-key verification"
        }
    }
}

fn browser_security_handoff_completion_outcome(
    point: BrowserSecurityHandoffPoint,
    name: &str,
    kind: crate::browser_challenge::BrowserSecurityChallengeKind,
) -> ToolOutcome {
    let requirement = browser_security_requirement(kind);
    let action = crate::browser::is_act_tool(name);
    match (point, action) {
        (BrowserSecurityHandoffPoint::BeforeCall, true) => ToolOutcome::error(format!(
            "the browser action was not run because the page required {requirement}; the person completed the handoff, so re-read fresh page state before acting"
        )),
        (BrowserSecurityHandoffPoint::BeforeCall, false) => ToolOutcome::ok(
            "the person completed the browser security handoff; re-read fresh page state before acting"
                .to_string(),
        ),
        (BrowserSecurityHandoffPoint::AfterCall, true) => ToolOutcome::error(format!(
            "the browser action already ran, and the resulting page required {requirement}; the person completed the handoff, so re-read fresh page state before any further action"
        )),
        (BrowserSecurityHandoffPoint::AfterCall, false) => ToolOutcome::ok(format!(
            "the browser tool call already completed, and the resulting page required {requirement}; the person completed the handoff, so re-read fresh page state before any further action"
        )),
    }
}

fn browser_security_handoff_error_outcome(
    mut outcome: ToolOutcome,
    point: BrowserSecurityHandoffPoint,
    name: &str,
) -> ToolOutcome {
    let operation = if crate::browser::is_act_tool(name) {
        "the browser action"
    } else {
        "the browser tool call"
    };
    match point {
        BrowserSecurityHandoffPoint::BeforeCall => {
            outcome.text.push_str(&format!("; {operation} was not run"));
        }
        BrowserSecurityHandoffPoint::AfterCall => {
            outcome.text.push_str(&format!(
                "; {operation} had already run, so re-read fresh page state before any further action"
            ));
        }
    }
    outcome
}

fn marble_schema(roster: &[String], description: &str) -> Value {
    if roster.is_empty() {
        json!({"type": "string", "description": description})
    } else {
        json!({"type": "string", "enum": roster, "description": description})
    }
}

/// Schemas for the tools the Marble host answers itself.
fn marble_definitions(roster: &[String]) -> Vec<ToolDefinition> {
    let to = marble_schema(
        roster,
        "Exactly one Marble from the roster, never yourself.",
    );
    vec![
        ToolDefinition {
            name: TOOLS_LIST.into(),
            description: "List every tool you hold right now: what it does, when to use it, an \
                 input example and how its output reaches the person. Check this before saying \
                 you cannot do something."
                .into(),
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolDefinition {
            name: TOOLS_DESCRIBE.into(),
            description: "Show the full manual entry for one of your tools, including a worked \
                 example and how to put its result in your reply."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string", "description": "Tool name from glass.tools.list."}},
                "required": ["name"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: TOOLS_TIP.into(),
            description: "Save one short lesson about using a tool well, so your later sessions \
                 start with it. Use it after you recover from a tool mistake."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tool": {"type": "string", "description": "The tool the lesson is about."},
                    "tip": {"type": "string", "description": "The lesson in one sentence, at most 200 characters."}
                },
                "required": ["tool", "tip"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: MEMORY_RECALL.into(),
            description: "Search durable memory for facts, behavior rules, workstreams, or people relevant to the current work. Use this before saying you do not remember something."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string","maxLength":500},
                    "kinds":{"type":"array","maxItems":6,"items":{"type":"string","enum":["fact","preference","role","behaviorRule","workstream","person"]}},
                    "limit":{"type":"integer","minimum":1,"maximum":50}
                },
                "required":["query"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: MEMORY_REMEMBER.into(),
            description: "Save one durable memory explicitly: a fact, preference, role, behaviorRule, workstream, or person. Never save passwords, tokens, keys, or other credentials."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "text":{"type":"string","maxLength":2000},
                    "kind":{"type":"string","enum":["fact","preference","role","behaviorRule","workstream","person"]},
                    "metadata":{"type":"object","description":"Safe structured provenance such as confidence, repositories, state, names, or roles; never credentials."}
                },
                "required":["text"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: TASK_CREATE.into(),
            description: "Create one durable board task. worker=current tracks work on your own lane; worker=new starts an isolated worker when dependencies allow."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "title":{"type":"string","maxLength":120},
                    "prompt":{"type":"string","maxLength":16000},
                    "worker":{"type":"string","enum":["new","current"]},
                    "dependsOn":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":160}}
                },
                "required":["title","prompt"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: TASK_LIST.into(),
            description: "List durable board tasks visible to this Marble, newest first."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "status":{"type":"string","enum":["queued","running","waiting","blocked","succeeded","failed","cancelled","completed"]},
                    "includeItems":{"type":"boolean"}
                },
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: TASK_UPDATE.into(),
            description: "Update progress, status, or a short operator-visible message for a task this Marble owns."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "id":{"type":"string","maxLength":160},
                    "status":{"type":"string","enum":["queued","running","waiting","blocked","succeeded","failed","cancelled"]},
                    "progress":{"type":"object"},
                    "message":{"type":"string","maxLength":500}
                },
                "required":["id"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: WORKER_LIST.into(),
            description: "List Marble lanes and durable pebble workers with their task ids and status."
                .into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        },
        ToolDefinition {
            name: WORKER_STEER.into(),
            description: "Send a new instruction to one running worker or pebble without stopping its parent turn."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "worker":{"type":"string","maxLength":160},
                    "message":{"type":"string","maxLength":16000}
                },
                "required":["worker","message"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: WORKER_STOP.into(),
            description: "Stop one running worker or pebble cooperatively."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "worker":{"type":"string","maxLength":160},
                    "reason":{"type":"string","maxLength":500}
                },
                "required":["worker"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: BOARD_UPDATE.into(),
            description: "Add one item to a durable task's team board, or update your owned item with status, blockedOn and a structured handoff note."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "task":{"type":"string","maxLength":160},
                    "item":{"type":"string","maxLength":180},
                    "owner":{"type":"string","maxLength":80},
                    "title":{"type":"string","maxLength":160},
                    "status":{"type":"string","enum":["queued","running","blocked","succeeded","failed","cancelled"]},
                    "blockedOn":{"type":"string","maxLength":400},
                    "handoffNote":{
                        "type":"object",
                        "properties":{
                            "done":{"type":"string","maxLength":2000},
                            "next":{"type":"string","maxLength":2000},
                            "files":{"type":"array","maxItems":16,"items":{"type":"string","maxLength":512}}
                        },
                        "additionalProperties":false
                    }
                },
                "required":["task"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: COUNCIL_CONVENE.into(),
            description: "Convene a bounded council for a judgment call. Members propose in parallel, a critic reviews, members vote, and the chair synthesizes a decision."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "question":{"type":"string","maxLength":2000},
                    "members":{"type":"array","maxItems":8,"items":marble_schema(roster, "Council member from the roster.")},
                    "budget":{
                        "type":"object",
                        "properties":{
                            "maxTurns":{"type":"integer","minimum":1,"maximum":32},
                            "maxTokens":{"type":"integer","minimum":1000,"maximum":2000000},
                            "deadlineMs":{"type":"integer","minimum":10000,"maximum":3600000}
                        },
                        "additionalProperties":false
                    }
                },
                "required":["question"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: COUNCIL_PROPOSE.into(),
            description: "Record your structured proposal for the council's current propose or revise phase."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "council":{"type":"string","maxLength":180},
                    "text":{"type":"string","maxLength":8000},
                    "evidenceRefs":{"type":"array","maxItems":16,"items":{"type":"string","maxLength":240}}
                },
                "required":["council","text"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: COUNCIL_CRITIQUE.into(),
            description: "Record a structured critique of one council proposal."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "council":{"type":"string","maxLength":180},
                    "targetProposal":{"type":"integer","minimum":0},
                    "text":{"type":"string","maxLength":8000},
                    "severity":{"type":"string","enum":["low","medium","high"]}
                },
                "required":["council","targetProposal","text","severity"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: COUNCIL_VOTE.into(),
            description: "Record your one structured vote for a council proposal."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "council":{"type":"string","maxLength":180},
                    "option":{"type":"integer","minimum":0},
                    "confidence":{"type":"number","minimum":0,"maximum":1},
                    "rationale":{"type":"string","maxLength":2000}
                },
                "required":["council","option","confidence","rationale"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: COUNCIL_DECIDE.into(),
            description: "Chair-only: synthesize the council decision and record dissent."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "council":{"type":"string","maxLength":180},
                    "decision":{"type":"string","maxLength":8000},
                    "dissent":{"type":"array","maxItems":8,"items":{"type":"object","properties":{"marble":{"type":"string"},"text":{"type":"string","maxLength":2000}},"required":["marble","text"],"additionalProperties":false}}
                },
                "required":["council","decision"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_START.into(),
            description: "Start one coding CLI in a real Herdr terminal on this host. Use devin, codex or claude for interactive agent work; use gh, git or shell for one command. Check glass.cli.list before dispatch, prefer a free or cheaper suitable CLI when one can do the task, and never treat unknown quota as available. Returns immediately with a session id."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "cli":{"type":"string","enum":["devin","codex","claude","gh","git","shell"]},
                    "workspace":{"type":"string","maxLength":4096,"description":"Existing host workspace directory for the CLI."},
                    "prompt":{"type":"string","maxLength":65536,"description":"Initial prompt for an agent CLI, or command arguments/input for shell tools."},
                    "model":{"type":"string","maxLength":160},
                    "profile":{"type":"string","maxLength":160,"description":"Optional saved sw codex or claude profile; the CLI runs with that profile as its isolated config home."}
                },
                "required":["cli","workspace","prompt"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_SEND.into(),
            description: "Send follow-up input to one active coding CLI session. The text is transmitted to the terminal but never logged."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "session":{"type":"string","maxLength":160},
                    "text":{"type":"string","maxLength":65536}
                },
                "required":["session","text"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_READ.into(),
            description: "Read a bounded redacted semantic output window from one coding CLI. Pass the previous cursor to receive only changes; output is never raw terminal scrollback."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "session":{"type":"string","maxLength":160},
                    "cursor":{"type":"integer","minimum":0},
                    "limit":{"type":"integer","minimum":1,"maximum":500}
                },
                "required":["session"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_STATUS.into(),
            description: "Read one coding CLI session when session is supplied, otherwise every known session."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "session":{"type":"string","maxLength":160}
                },
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_STOP.into(),
            description: "Stop one coding CLI session gracefully, escalating only to its freshly reread foreground process group when needed."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "session":{"type":"string","maxLength":160},
                    "reason":{"type":"string","maxLength":500}
                },
                "required":["session"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CLI_LIST.into(),
            description: "List coding CLI sessions together with honest CLI availability and quota status. Check quota before dispatch, prefer a free or cheaper suitable CLI when one can do the task, and never treat unknown quota as available."
                .into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        },
        ToolDefinition {
            name: TRANSCRIPT_SEARCH.into(),
            description: "Search prior chat transcripts for one exact or approximate text query. Use it to recover decisions and context that predate the current turn."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string","maxLength":500},
                    "conversationId":{"type":"string"},
                    "before":{"type":"integer"},
                    "limit":{"type":"integer","minimum":1,"maximum":30}
                },
                "required":["query"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: USAGE_GET.into(),
            description: "Read your Marble's accumulated token usage, honest provider-quota status, and configured maxTokensPerTurn/maxTokensPerDay budgets. Check this before expensive work; zero limits mean unlimited and unknown quota is never inferred from local usage."
                .into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        },
        ToolDefinition {
            name: MARBLE_LIST.into(),
            description: "List the other Marbles: name, role, whether each is free, what tools \
                 each has, and your routed tickets with their finished results."
                .into(),
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        ToolDefinition {
            name: MARBLE_ASK.into(),
            description: "Ask another Marble one question in its area. Returns at once with a \
                 ticket; end your turn, and you continue in a new step with its answer. Use it \
                 only when that Marble's expertise or tools are needed."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": to,
                    "question": {"type": "string", "description": "The question, with the context it needs."}
                },
                "required": ["to", "question"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: MARBLE_HANDOFF.into(),
            description: "Lead only. Hand the whole request to one Marble, which replies to the \
                 person directly. Your turn ends right after; do not answer it yourself."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "to": marble_schema(roster, "The Marble that will answer the person."),
                    "brief": {"type": "string", "description": "What to do, with the context it needs."}
                },
                "required": ["to", "brief"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: MARBLE_DELEGATE.into(),
            description: "Send parts of a request to several Marbles at once, then end your \
                 turn. You continue in a new step with all their replies to combine. Outside \
                 group rounds only Lead orchestrates this way."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 4,
                        "items": {
                            "type": "object",
                            "properties": {
                                "to": marble_schema(roster, "The Marble doing this part."),
                                "brief": {"type": "string", "description": "This part of the work."}
                            },
                            "required": ["to", "brief"],
                            "additionalProperties": false
                        }
                    },
                    "plan": {"type": "string", "description": "One line on how you will combine the replies."}
                },
                "required": ["tasks"],
                "additionalProperties": false
            }),
        },

        ToolDefinition {
            name: ROUTINE_CREATE.into(),
            description: "Create an agent-owned routine in this Marble's lane. Use interval, five-field cron, or a bounded one-off schedule; omit schedule only when durable event triggers will start the routine. Delivery mode on_result stays silent unless the run has something substantive to report."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "maxLength": 80},
                    "prompt": {"type": "string", "maxLength": 4000},
                    "schedule": {
                        "oneOf": [
                            {"type": "string", "description": "Legacy every:<n>m|h|d, daily:HH:MM, or cron:<five fields>."},
                            {"type": "object", "description": "Tagged schedule: interval, cron, or once."}
                        ]
                    },
                    "delivery": {
                        "type": "object",
                        "properties": {
                            "mode": {"type": "string", "enum": ["always", "on_result"]},
                            "messageWhenNoResult": {"type": "boolean"}
                        },
                        "additionalProperties": false
                    },
                    "conversationId": {"type": "string"},
                    "catchUp": {"type": "boolean"}
                },
                "required": ["title", "prompt"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: ROUTINE_LIST.into(),
            description: "List routines owned by this Marble, including schedule, next run,                  delivery mode, and last status."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"includeDisabled": {"type": "boolean"}},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: ROUTINE_UPDATE.into(),
            description: "Update one routine owned by this Marble. Supply only the fields to change; changing a schedule recomputes its next run, and a null schedule makes it trigger-only."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "title": {"type": "string", "maxLength": 80},
                    "prompt": {"type": "string", "maxLength": 4000},
                    "schedule": {
                        "type": ["string", "object", "null"],
                        "description": "Tagged or legacy schedule; null removes the clock schedule so only event triggers can start the routine."
                    },
                    "delivery": {
                        "type": "object",
                        "properties": {
                            "mode": {"type": "string", "enum": ["always", "on_result"]},
                            "messageWhenNoResult": {"type": "boolean"}
                        },
                        "additionalProperties": false
                    },
                    "conversationId": {"type": ["string", "null"]},
                    "enabled": {"type": "boolean"},
                    "catchUp": {"type": "boolean"}
                },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: ROUTINE_DELETE.into(),
            description: "Delete one routine owned by this Marble. Queued or running work already admitted is cancelled or settles as failed."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: SKILL_SAVE.into(),
            description: "Save a reusable skill with optional scripts or files. Files are stored                  as bounded workspace data, never credentials. Use exactly one executable entrypoint                  when the skill is meant to be run."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "maxLength": 80},
                    "whenToUse": {"type": "string", "maxLength": 500},
                    "steps": {"type": "array", "minItems": 1, "maxItems": 12, "items": {"type": "string", "maxLength": 500}},
                    "files": {
                        "type": "array",
                        "maxItems": 16,
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "Relative path such as run.sh."},
                                "contentBase64": {"type": "string"},
                                "executable": {"type": "boolean"}
                            },
                            "required": ["path", "contentBase64"],
                            "additionalProperties": false
                        }
                    },
                    "cli": {
                        "type": "array",
                        "maxItems": 8,
                        "items": {"type": "string", "maxLength": 64},
                        "description": "Operator CLIs this skill's runs may use, such as gh. The operator allowance is still the ceiling; declaring a CLI the owner never allowed grants nothing."
                    }
                },
                "required": ["name", "whenToUse", "steps"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: SKILL_RUN.into(),
            description: "Run one saved skill's executable entrypoint and return its bounded output.                  Input is passed as the first argument and MARBLE_SKILL_INPUT. Saved skills                  always run in a fresh strict sandbox; only operator-allowed CLIs they                  declare keep their own credential files and variables."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Skill id, or its exact name when unique."},
                    "input": {"type": "string", "maxLength": 16000}
                },
                "required": ["id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: CONNECTOR_LIST.into(),
            description: "List this Marble's configured connectors, connection state, granted scopes, and cached tool inventory. Connector metadata never includes credential values."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: CONNECTOR_CALL.into(),
            description: "Call one tool on a configured MCP connector. Use glass.connector.list first to inspect exact tool names and input schemas. Unknown or ungranted connectors fail closed."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "connector": {"type": "string", "maxLength": 200, "description": "Connector id or exact name."},
                    "tool": {"type": "string", "maxLength": 200, "description": "The connector's tool name, without the mcp__ prefix."},
                    "arguments": {"type": "object", "description": "JSON arguments matching that tool's input schema."}
                },
                "required": ["connector", "tool"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: CHANNEL_LIST.into(),
            description: "List this Marble's durable Slack/email channels, their enabled state, connector, inbound and outbound routing metadata. Channel metadata never includes credentials."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{},
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CHANNEL_DRAFT.into(),
            description: "Create one exact outbound channel draft. This never sends anything. Use glass.channel.send with the returned draft id when the message is ready for owner confirmation."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "channel":{"type":"string","maxLength":200,"description":"Channel id or exact name."},
                    "target":{"type":"string","maxLength":2048,"description":"Recipient or channel target; omitted uses the channel default."},
                    "subject":{"type":"string","maxLength":4096,"description":"Optional email subject."},
                    "body":{"type":"string","maxLength":131072,"description":"Exact message body to send after approval."}
                },
                "required":["channel","body"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CHANNEL_SEND.into(),
            description: "Create a durable sendConfirmation for one exact channel draft, or first create that draft when channel/target/body are supplied. This tool still sends nothing itself; the owner must approve the inline confirmation before the host sends. Unattended mode cannot approve it."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "draftId":{"type":"string","maxLength":200,"description":"Existing draft id to confirm."},
                    "channel":{"type":"string","maxLength":200,"description":"Channel id or exact name when creating a draft first."},
                    "target":{"type":"string","maxLength":2048},
                    "subject":{"type":"string","maxLength":4096},
                    "body":{"type":"string","maxLength":131072}
                },
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: PAGE_CREATE.into(),
            description: "Create one durable shareable report or dashboard Page. Blocks are typed markdown/chart/metric/table/image objects; private Pages stay visible only to the owner, shared Pages receive an opaque public link token."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "title":{"type":"string","maxLength":200},
                    "kind":{"type":"string","enum":["report","dashboard"]},
                    "blocks":{"type":"array","maxItems":64,"items":{"type":"object"}},
                    "visibility":{"type":"string","enum":["private","shared"]}
                },
                "required":["title","kind","blocks"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: PAGE_UPDATE.into(),
            description: "Update one Page owned by this Marble. The current revision is required so a stale edit cannot overwrite a newer page; changing visibility back to shared rotates the public link token."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "id":{"type":"string","maxLength":200},
                    "revision":{"type":"integer","minimum":1},
                    "title":{"type":"string","maxLength":200},
                    "blocks":{"type":"array","maxItems":64,"items":{"type":"object"}},
                    "visibility":{"type":"string","enum":["private","shared"]}
                },
                "required":["id","revision"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: PAGE_LIST.into(),
            description: "List summaries of this Marble's durable Pages, newest metadata first. Open a page by id before updating it so the revision is current."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{},
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: MEDIA_GENERATE_IMAGE.into(),
            description: "Generate one real PNG, JPEG, or WebP image through Core's configured image-capable provider, store it as a reply attachment, and return its durable attachment URL plus honest provider usage metadata. Generation can spend provider quota or money; preflight with glass.usage.get once usage tools are available and use this only when image generation is actually needed. The provider key never enters Marble or the model context."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "prompt":{"type":"string","maxLength":4000,"description":"Exact image prompt."},
                    "size":{"type":"string","maxLength":32,"description":"auto or WIDTHxHEIGHT, for example 1024x1024."},
                    "purpose":{"type":"string","maxLength":500,"description":"Short host-use purpose such as page illustration."}
                },
                "required":["prompt"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: MEDIA_UPLOAD_DRIVE.into(),
            description: "Upload one attachment or workspace file to Google Drive through the host-managed Drive OAuth connector using a resumable chunked upload. The OAuth token never enters the model context. Use this for durable large-file handoff such as build artifacts; progress is emitted as media.upload events."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "attachmentId":{"type":"string","maxLength":200,"description":"Existing attachment id visible in this conversation."},
                    "path":{"type":"string","maxLength":4096,"description":"Workspace-relative file path when no attachmentId is used."},
                    "name":{"type":"string","maxLength":256,"description":"Optional Drive file name."},
                    "folder":{"type":"string","maxLength":256,"description":"Optional Google Drive folder id."},
                    "connector":{"type":"string","maxLength":200,"description":"Google Drive connector id."}
                },
                "required":["connector"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: CONNECTOR_OAUTH_START.into(),
            description: "Start host-run OAuth for one configured connector. This creates an inline sign-in action for the person and returns the authorization display metadata; tokens are never exposed to the model."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "connector":{"type":"string","maxLength":200,"description":"Connector id or exact name."}
                },
                "required":["connector"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: BROWSER_SIGN_IN_HANDOFF.into(),
            description: "Pause this lane and ask the person to complete a browser sign-in in the live desktop frame. Use for interactive login or 2FA; never type passwords or one-time codes yourself."
                .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "origin":{"type":"string","maxLength":2048,"description":"HTTPS origin that needs sign-in."},
                    "prompt":{"type":"string","maxLength":1000,"description":"Short safe instruction shown to the person."}
                },
                "required":["origin"],
                "additionalProperties":false
            }),
        },
        ToolDefinition {
            name: REPLY_ATTACH.into(),
            description: "Attach a workspace image or file (PNG, JPEG, PDF, CSV, ...) to your \
                 reply. It shows in the chat as an inline image or a file card."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File relative to the workspace root."},
                    "caption": {"type": "string", "description": "Optional short caption."}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: CHART_CREATE.into(),
            description: "Draw a bar, line or pie chart from numbers. The chart renders natively \
                 in your reply."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["bar", "line", "pie"]},
                    "title": {"type": "string"},
                    "xLabel": {"type": "string"},
                    "yLabel": {"type": "string"},
                    "series": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 6,
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "points": {
                                    "type": "array",
                                    "minItems": 1,
                                    "maxItems": 200,
                                    "items": {
                                        "type": "object",
                                        "properties": {"x": {"type": "string"}, "y": {"type": "number"}},
                                        "required": ["x", "y"],
                                        "additionalProperties": false
                                    }
                                }
                            },
                            "required": ["name", "points"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["kind", "title", "series"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: SCREEN_CAPTURE.into(),
            description: "Take a screenshot of the computer Marble runs on and attach it to your \
                 reply as an inline image. You also see the image."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"caption": {"type": "string", "description": "Optional short caption."}},
                "additionalProperties": false
            }),
        },
    ]
}

/// Workspace-scoped tool executor owned by the marble host.
#[derive(Clone)]
pub struct ToolRouter {
    root: PathBuf,
    /// Paths other chats are working in, shared by every lane in this process.
    leases: PathLeases,
    /// Runs the Marble-owned tools when the host wires a roster behind it.
    ask: Option<MarbleHandler>,
    browser: Option<Arc<BrowserPool>>,
    browser_profile: Option<String>,
    browser_profile_source: Option<BrowserProfileSource>,
    browser_headed: bool,
    browser_context: Option<String>,
    browser_restricted: bool,
    browser_hosts: Vec<String>,
    browser_secrets: Option<Arc<dyn crate::browser_secrets::BrowserSecretAccess>>,
    browser_security_handoff: Option<BrowserSecurityHandoffHandler>,
    desktop: Option<Arc<crate::desktop::DesktopProxy>>,
}

impl std::fmt::Debug for ToolRouter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolRouter")
            .field("root", &self.root)
            .field("ask", &self.ask.is_some())
            .finish()
    }
}

impl ToolRouter {
    /// Canonicalize the workspace root once so later path checks compare like
    /// with like.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, MarbleError> {
        let root = root.as_ref().canonicalize().map_err(MarbleError::Io)?;
        Ok(Self {
            root,
            leases: PathLeases::shared(),
            ask: None,
            browser: None,
            browser_profile: None,
            browser_profile_source: None,
            browser_headed: false,
            browser_context: None,
            browser_restricted: false,
            browser_hosts: Vec::new(),
            browser_secrets: None,
            browser_security_handoff: None,
            desktop: None,
        })
    }

    pub fn with_browser(mut self, browser: Arc<BrowserPool>) -> Self {
        self.browser = Some(browser);
        self
    }

    pub(crate) fn with_browser_opt(mut self, browser: Option<Arc<BrowserPool>>) -> Self {
        self.browser = browser;
        self
    }

    pub(crate) fn with_browser_session(mut self, profile: Option<String>, headed: bool) -> Self {
        self.browser_profile = profile;
        self.browser_headed = headed;
        self
    }

    pub(crate) fn with_browser_profile_source(
        mut self,
        headed: bool,
        source: BrowserProfileSource,
    ) -> Self {
        self.browser_profile_source = Some(source);
        self.browser_headed = headed;
        self
    }

    pub(crate) fn with_browser_context(mut self, context: impl Into<String>) -> Self {
        self.browser_context = Some(context.into());
        self
    }

    pub(crate) fn current_browser_profile(&self) -> Option<String> {
        self.browser_profile_source
            .as_ref()
            .map(|source| source())
            .or_else(|| self.browser_profile.clone())
    }

    pub(crate) fn browser_options(&self) -> crate::browser::BrowserSessionOptions {
        let profile = self.current_browser_profile();
        let mut options = crate::browser::BrowserSessionOptions {
            profile,
            headed: self.browser_headed,
            context: self.browser_context.clone(),
            ..Default::default()
        };
        if options.headed
            && let Some(desktop) = &self.desktop
        {
            let status = desktop.api_status();
            options.display = status
                .get("displayId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| std::env::var("DISPLAY").ok());
            options.xauthority = status
                .get("xauthorityPath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("XAUTHORITY").map(PathBuf::from));
            if options.display.is_none() {
                options.headed = false;
            }
        }
        options
    }

    pub(crate) fn browser_tools(&self) -> Vec<crate::browser::BrowserTool> {
        self.browser
            .as_ref()
            .map(|browser| browser.tools().to_vec())
            .unwrap_or_default()
    }

    pub(crate) fn desktop_available(&self) -> bool {
        cfg!(target_os = "linux") && self.desktop.is_some()
    }

    pub(crate) fn cached_desktop_session_id(&self) -> Option<String> {
        self.desktop
            .as_ref()
            .and_then(|desktop| desktop.cached_current_session_id())
    }

    pub(crate) fn with_browser_policy(
        mut self,
        restricted: bool,
        allowed_hosts: Vec<String>,
    ) -> Self {
        self.browser_restricted = restricted;
        self.browser_hosts = allowed_hosts;
        self
    }

    #[doc(hidden)]
    pub fn with_browser_secret_access(
        mut self,
        access: Option<Arc<dyn crate::browser_secrets::BrowserSecretAccess>>,
    ) -> Self {
        self.browser_secrets = access;
        self
    }

    pub(crate) fn with_browser_security_handoff(
        mut self,
        handler: impl Fn(&ToolScope, &crate::browser_challenge::BrowserSecurityChallenge) -> ToolOutcome
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.browser_security_handoff = Some(std::sync::Arc::new(handler));
        self
    }

    pub fn with_desktop(mut self, desktop: Option<Arc<crate::desktop::DesktopProxy>>) -> Self {
        self.desktop = desktop;
        self
    }

    /// Wire the marble-ask handler for this session.
    pub fn with_marble(
        mut self,
        handler: impl Fn(&ToolScope, &str, &Value) -> ToolOutcome + Send + Sync + 'static,
    ) -> Self {
        self.ask = Some(std::sync::Arc::new(handler));
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn last_browser_snapshot(&self) -> Option<String> {
        let options = self.browser_options();
        self.browser.as_ref().and_then(|browser| {
            browser.last_snapshot_for(&self.root, &self.browser_hosts, &options)
        })
    }

    pub(crate) fn browser_snapshot_for_control(
        &self,
        tool: &str,
        arguments: &Value,
    ) -> Result<String, String> {
        let options = self.browser_options();
        self.browser
            .as_ref()
            .ok_or("browser session is unavailable")?
            .snapshot_for_control(&self.root, tool, arguments, &self.browser_hosts, &options)
            .ok_or_else(|| "browser page could not be inspected".into())
    }

    pub(crate) fn last_browser_origin(&self) -> Option<String> {
        let options = self.browser_options();
        self.browser
            .as_ref()
            .and_then(|browser| browser.last_origin_for(&self.root, &self.browser_hosts, &options))
    }

    pub(crate) fn browser_workflow_risk(
        &self,
        arguments: &Value,
        snapshot: Option<&str>,
    ) -> Option<crate::control::BrowserActionRisk> {
        self.browser
            .as_ref()?
            .workflow_risk(&self.root, arguments, snapshot)
    }

    pub(crate) fn browser_available(&self) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|browser| !browser.tools().is_empty())
    }

    pub(crate) fn desktop_status(&self) -> Value {
        self.desktop
            .as_ref()
            .map(|desktop| desktop.api_status())
            .unwrap_or(Value::Null)
    }

    pub(crate) fn current_desktop_session_id(&self) -> Option<String> {
        self.desktop
            .as_ref()
            .and_then(|desktop| desktop.current_session_id().ok())
    }

    pub(crate) fn desktop_is_managed_virtual_agent_session(&self) -> bool {
        self.desktop
            .as_ref()
            .is_some_and(|desktop| desktop.managed_virtual_agent_desktop())
    }

    pub(crate) fn focused_desktop_app(&self) -> Option<String> {
        self.desktop.as_ref()?.focused_app()
    }

    pub(crate) fn validate_desktop_launch(&self, entry_id: &str) -> Result<(), String> {
        self.desktop
            .as_ref()
            .ok_or_else(|| "desktop tools are unavailable on this host".to_owned())?
            .validate_launch_entry(entry_id)
    }

    pub(crate) fn desktop_launched_in_task(&self, task_id: &str, app: &str) -> bool {
        self.desktop
            .as_ref()
            .is_some_and(|desktop| desktop.launched_in_task(task_id, app))
    }

    pub(crate) fn desktop_target_label(
        &self,
        session_id: &str,
        revision: u64,
        target_id: &str,
    ) -> Option<String> {
        self.desktop
            .as_ref()?
            .target_label(session_id, revision, target_id)
    }

    pub(crate) fn browser_origin_has_vault_credential(&self, origin: &str) -> bool {
        self.browser_secrets
            .as_ref()
            .is_some_and(|access| access.has_origin_credential(origin))
    }

    pub(crate) fn fill_browser_credentials(
        &self,
        origin: &str,
        credentials: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        let options = self.browser_options();
        self.browser
            .as_ref()
            .ok_or("browser session is unavailable")?
            .fill_approved_credentials(
                &self.root,
                origin,
                credentials,
                &self.browser_hosts,
                &options,
            )
    }

    fn browser_security_challenge_before_call(
        &self,
        name: &str,
        arguments: &Value,
    ) -> Option<crate::browser_challenge::BrowserSecurityChallenge> {
        if !crate::browser::is_act_tool(name) {
            return None;
        }
        let snapshot = if crate::control::browser_action_needs_control_snapshot(name, arguments) {
            self.browser_snapshot_for_control(name, arguments).ok()
        } else {
            self.last_browser_snapshot()
        }?;
        crate::browser_challenge::parse_browser_security_challenge(&snapshot)
    }

    fn complete_browser_security_handoff(
        &self,
        browser: &BrowserPool,
        scope: &ToolScope,
        name: &str,
        challenge: crate::browser_challenge::BrowserSecurityChallenge,
        point: BrowserSecurityHandoffPoint,
    ) -> ToolOutcome {
        let mut challenge = challenge;
        challenge.profile = self.current_browser_profile();
        let Some(handler) = self.browser_security_handoff.as_ref() else {
            return browser_security_handoff_error_outcome(
                ToolOutcome::error(
                    "the browser page requires an owner-only security interaction, but this host cannot create the browser handoff",
                ),
                point,
                name,
            );
        };
        let outcome = handler(scope, &challenge);
        if outcome.is_error {
            return browser_security_handoff_error_outcome(outcome, point, name);
        }
        // The owner's input deliberately bypasses model tool execution, so the
        // cached page evidence that triggered the handoff is stale. Refresh it
        // once before the lane continues; if the challenge is still present,
        // the next read/action will conservatively hand off again.
        let _ = browser.refresh_snapshot(&self.root, &self.browser_hosts, &self.browser_options());
        browser_security_handoff_completion_outcome(point, name, challenge.kind)
    }

    fn attach_browser_files(&self, scope: &ToolScope, mut outcome: ToolOutcome) -> ToolOutcome {
        if outcome.files_to_attach.is_empty() {
            return outcome;
        }
        let files = std::mem::take(&mut outcome.files_to_attach);
        let Some(handler) = self.ask.as_ref() else {
            outcome.text.push_str(
                "\nThe downloaded file remains in the workspace downloads folder because this host cannot attach reply files.",
            );
            return outcome;
        };
        let mut attached = 0_usize;
        let mut failures = Vec::new();
        for file in files {
            let name = file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download".into());
            let attached_file = handler(
                scope,
                REPLY_ATTACH,
                &json!({"path": file.to_string_lossy().to_string()}),
            );
            if attached_file.is_error {
                failures.push(format!("{name}: {}", attached_file.text));
            } else {
                attached += 1;
            }
        }
        if attached == 1 {
            outcome
                .text
                .push_str("\n1 downloaded file is attached to this reply.");
        } else if attached > 1 {
            outcome.text.push_str(&format!(
                "\n{attached} downloaded files are attached to this reply."
            ));
        }
        if !failures.is_empty() {
            outcome.text.push_str(&format!(
                "\nDownload attachment failed for {}.",
                failures.join("; ")
            ));
        }
        outcome
    }

    fn browser_arguments_with_vault_secrets(
        &self,
        name: &str,
        arguments: &Value,
    ) -> Result<Value, String> {
        if arguments.get("_glassSecrets").is_some() {
            return Err("the browser secret envelope is host-internal".into());
        }
        let names = crate::secret_placeholder::names_in_browser_arguments(arguments);
        if names.is_empty() {
            return Ok(arguments.clone());
        }
        if !crate::secret_placeholder::browser_placeholders_are_whole(arguments) {
            return Err(
                "a vault placeholder must be the complete field value; never mix it with typed text"
                    .into(),
            );
        }
        let snapshot = self.browser_snapshot_for_control(name, arguments)?;
        if !crate::control::browser_vault_fill_targets_valid(
            name,
            arguments,
            Some(snapshot.as_str()),
        ) {
            return Err(
                "vault placeholders may fill only login or checkout secret fields visible in the current page"
                    .into(),
            );
        }
        if crate::control::browser_secret_entry(name, arguments, Some(snapshot.as_str())) {
            return Err(
                "model-authored passwords, passcodes and verification codes cannot be typed".into(),
            );
        }
        let access = self
            .browser_secrets
            .as_ref()
            .ok_or_else(|| "vault secret fill is unavailable in this browser session".to_owned())?;
        let origin = self
            .last_browser_origin()
            .ok_or_else(|| "the browser page origin is unavailable".to_owned())?;
        access.validate(&origin, &names)?;
        let resolved = access.resolve(&origin, &names)?;
        let mut arguments = arguments.clone();
        let object = arguments
            .as_object_mut()
            .ok_or_else(|| "browser tool arguments must be an object".to_owned())?;
        object.insert(
            "_glassSecrets".to_owned(),
            Value::Object(
                resolved
                    .into_iter()
                    .map(|(name, value)| (name, Value::String(value)))
                    .collect(),
            ),
        );
        Ok(arguments)
    }

    pub(crate) fn in_workspace(&self, root: &Path) -> Result<Self, MarbleError> {
        let mut router = Self::new(root)?;
        router.ask = self.ask.clone();
        router.browser = self.browser.clone();
        router.browser_profile = self.browser_profile.clone();
        router.browser_profile_source = self.browser_profile_source.clone();
        router.browser_headed = self.browser_headed;
        router.browser_context = self.browser_context.clone();
        router.browser_restricted = self.browser_restricted;
        router.browser_hosts = self.browser_hosts.clone();
        router.browser_secrets = self.browser_secrets.clone();
        router.desktop = self.desktop.clone();
        Ok(router)
    }

    /// Tool schemas registered with the runtime for a mixed session.
    pub fn catalog() -> Vec<ToolDefinition> {
        Self::catalog_for(&[])
    }

    /// The catalog with the Marble names other Marbles can be asked, so the
    /// model picks a real one instead of guessing.
    pub fn catalog_for(roster: &[String]) -> Vec<ToolDefinition> {
        Self::catalog_for_browser(roster, None)
    }

    pub fn catalog_for_browser(
        roster: &[String],
        browser: Option<&BrowserPool>,
    ) -> Vec<ToolDefinition> {
        let mut tools = Self::workspace_catalog();
        tools.extend(marble_definitions(roster));
        if let Some(browser) = browser {
            tools.extend(browser.definitions());
        }
        if cfg!(target_os = "linux") {
            tools.extend(crate::desktop::DesktopProxy::definitions());
        }
        tools
    }

    pub fn session_catalog(
        &self,
        roster: &[String],
        allow_browser: bool,
        allow_desktop: bool,
    ) -> Vec<ToolDefinition> {
        let mut tools = Self::catalog_for_browser(
            roster,
            allow_browser.then_some(self.browser.as_deref()).flatten(),
        );
        if !allow_desktop || !cfg!(target_os = "linux") || self.desktop.is_none() {
            tools.retain(|tool| !crate::desktop::DESKTOP_TOOLS.contains(&tool.name.as_str()));
        }
        let mut seen = std::collections::HashSet::new();
        tools.retain(|tool| seen.insert(tool.name.clone()));
        tools
    }

    fn workspace_catalog() -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: WORKSPACE_LIST.into(),
                description: "List one workspace directory. Paths are relative to the \
                     workspace root and may not leave it."
                    .into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Directory relative to the workspace root."}
                    },
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: WORKSPACE_READ.into(),
                description: "Read a UTF-8 workspace file. Large files are truncated.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "File relative to the workspace root."}
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: WORKSPACE_SEARCH.into(),
                description: "Search workspace files for a case-insensitive text match and \
                     return file, line number, and the matching line. Skips `.git`, `.ssh`, \
                     `.env*`, dependencies, and build output."
                    .into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "Text to find, case-insensitive."},
                        "path": {"type": "string", "description": "File or directory relative to the workspace root; defaults to the root."},
                        "maxResults": {"type": "integer", "description": "Matches to return, 1 to 100."}
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: WORKSPACE_WRITE.into(),
                description: "Write a UTF-8 workspace file, creating parent directories. \
                     Replaces the whole file."
                    .into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "File relative to the workspace root."},
                        "content": {"type": "string", "description": "Complete new file content."}
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: CRATES_TOOL.into(),
                description: "List the Rust crates in this workspace with their packages, the \
                     binaries they ship, the siblings they depend on, and how this host can reach \
                     them. Pass `name` for one crate and what depends on it."
                    .into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Crate or binary name; omit for the whole workspace."}
                    },
                    "additionalProperties": false
                }),
            },
        ]
    }

    /// Execute one tool call outside a chat. Unknown tools fail instead of
    /// silently succeeding.
    pub fn execute(&self, name: &str, arguments: &Value) -> ToolOutcome {
        self.execute_scoped(&ToolScope::default(), name, arguments)
    }

    /// Execute one tool call for a chat, so a write knows whose version of a
    /// path it is based on.
    pub fn execute_scoped(&self, scope: &ToolScope, name: &str, arguments: &Value) -> ToolOutcome {
        match name {
            WORKSPACE_LIST => self.list(arguments),
            WORKSPACE_READ => self.read(scope, arguments),
            WORKSPACE_SEARCH => self.search(arguments),
            WORKSPACE_WRITE => self.write(scope, arguments),
            CRATES_TOOL => self.crates(arguments),
            name if name.starts_with("glass.browser.") => self
                .browser
                .as_ref()
                .map(|browser| {
                    let outcome = if let Some(challenge) =
                        self.browser_security_challenge_before_call(name, arguments)
                    {
                        self.complete_browser_security_handoff(
                            browser,
                            scope,
                            name,
                            challenge,
                            BrowserSecurityHandoffPoint::BeforeCall,
                        )
                    } else {
                        match self.browser_arguments_with_vault_secrets(name, arguments) {
                            Ok(arguments) => {
                                let outcome = browser.execute_configured_with_options(
                                    &self.root,
                                    name,
                                    arguments,
                                    self.browser_restricted,
                                    &self.browser_hosts,
                                    &self.browser_options(),
                                );
                                if !outcome.is_error
                                    && let Some(challenge) =
                                        outcome.browser_security_challenge.clone()
                                {
                                    self.complete_browser_security_handoff(
                                        browser,
                                        scope,
                                        name,
                                        *challenge,
                                        BrowserSecurityHandoffPoint::AfterCall,
                                    )
                                } else {
                                    outcome
                                }
                            }
                            Err(error) => ToolOutcome::error(error),
                        }
                    };
                    self.attach_browser_files(scope, outcome)
                })
                .unwrap_or_else(|| {
                    ToolOutcome::error("browser tools are unavailable on this host")
                }),
            name if crate::desktop::DESKTOP_TOOLS.contains(&name) => self
                .ask
                .as_ref()
                .map(|handler| handler(scope, name, arguments))
                .unwrap_or_else(|| {
                    ToolOutcome::error("desktop tools are unavailable on this host")
                }),
            name if MARBLE_TOOLS.contains(&name) => self
                .ask
                .as_ref()
                .map(|handler| handler(scope, name, arguments))
                .unwrap_or_else(|| {
                    ToolOutcome::error(format!(
                        "{name} needs a Marble roster, and this host has none; answer directly"
                    ))
                }),
            other => ToolOutcome::error(format!("host has no tool named {other}")),
        }
    }

    /// Another chat's work in the path this call names, for an approval card.
    ///
    /// Reads name what this chat has seen; only a write can disturb another
    /// chat, so every other tool reports no conflict.
    pub fn conflict(
        &self,
        scope: &ToolScope,
        name: &str,
        arguments: &Value,
    ) -> Option<PathConflict> {
        if !scope.is_bound() || !is_write_tool(name) {
            return None;
        }
        let path = self.resolve(arguments).ok()?;
        let tension = self.leases.tension(&path, &scope.conversation_id)?;
        let display = self.display(&path);
        let note = if tension.stale {
            format!(
                "Another chat or an editor changed {display} after this conversation read it. \
                 Approving will not overwrite it: Marble is asked to re-read and redo the change."
            )
        } else {
            format!(
                "Another chat wrote {display} recently. Marble must re-read it before replacing it."
            )
        };
        Some(PathConflict {
            path: display,
            note,
            stale: tension.stale,
        })
    }

    /// What the model is told when its write would drop another chat's change.
    fn tension_note(&self, path: &Path, tension: &PathTension) -> String {
        let display = self.display(path);
        if tension.stale {
            format!(
                "{display} changed since this conversation last read it (another chat or an \
                 editor); re-read the file and redo the change"
            )
        } else {
            format!("another chat wrote {display} recently; re-read the file before replacing it")
        }
    }

    /// Report the workspace's crates and how this host can reach each one.
    ///
    /// The manifests are read on every call so a crate added in the middle of a
    /// conversation shows up without a restart; the map is small and read-only.
    fn crates(&self, arguments: &Value) -> ToolOutcome {
        let map = CrateMap::load(&self.root);
        if map.is_empty() {
            return ToolOutcome::ok(format!(
                "{} has no Cargo.toml workspace, so there are no crates to report",
                self.display(&self.root)
            ));
        }
        match arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            None => ToolOutcome::ok(map.document().to_string()),
            Some(name) => match map.find(name) {
                Some(entry) => ToolOutcome::ok(map.crate_document(entry).to_string()),
                None => {
                    ToolOutcome::error(format!("no crate or binary named {name} in this workspace"))
                }
            },
        }
    }

    /// Resolve a tool argument inside the workspace root, rejecting absolute
    /// paths, parent traversal, and symlinks that escape the root.
    fn resolve(&self, arguments: &Value) -> Result<PathBuf, ToolOutcome> {
        let raw = match arguments.get("path") {
            None | Some(Value::Null) => ".".to_string(),
            Some(Value::String(path)) if !path.trim().is_empty() => path.clone(),
            _ => return Err(ToolOutcome::error("path must be a nonempty string")),
        };
        let relative = Path::new(&raw);
        if relative.is_absolute() {
            return Err(ToolOutcome::error(format!(
                "path {raw} must be relative to the workspace"
            )));
        }
        for component in relative.components() {
            match component {
                Component::Normal(_) | Component::CurDir => {}
                _ => {
                    return Err(ToolOutcome::error(format!(
                        "path {raw} must not leave the workspace"
                    )));
                }
            }
        }
        let joined = self.root.join(relative);
        // A write target may not exist yet: validate the nearest existing
        // ancestor instead, so symlinked directories cannot escape the root.
        let mut existing = joined.as_path();
        while !existing.exists() {
            existing = existing.parent().ok_or_else(|| {
                ToolOutcome::error(format!("cannot resolve {raw} inside the workspace"))
            })?;
        }
        let canonical = existing
            .canonicalize()
            .map_err(|error| ToolOutcome::error(format!("cannot resolve {raw}: {error}")))?;
        if !canonical.starts_with(&self.root) {
            return Err(ToolOutcome::error(format!(
                "path {raw} resolves outside the workspace"
            )));
        }
        Ok(joined)
    }

    fn display(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .display()
            .to_string()
    }

    fn list(&self, arguments: &Value) -> ToolOutcome {
        let path = match self.resolve(arguments) {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) => {
                return ToolOutcome::error(format!("cannot list {}: {error}", self.display(&path)));
            }
        };
        let base = self.display(&path);
        let mut lines = Vec::new();
        let mut truncated = false;
        let mut names: Vec<(String, bool)> = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().to_string();
            names.push((name, is_dir));
        }
        names.sort();
        for (name, is_dir) in names {
            if lines.len() >= MAX_LIST_ENTRIES {
                truncated = true;
                break;
            }
            lines.push(if is_dir { format!("{name}/") } else { name });
        }
        let mut text = if lines.is_empty() {
            format!("{base} is empty")
        } else {
            format!("{base}:\n{}", lines.join("\n"))
        };
        if truncated {
            text.push_str(&format!(
                "\n(listing stopped at {MAX_LIST_ENTRIES} entries)"
            ));
        }
        ToolOutcome::ok(text)
    }

    fn read(&self, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let path = match self.resolve(arguments) {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                return ToolOutcome::error(format!("cannot read {}: {error}", self.display(&path)));
            }
        };
        if metadata.is_dir() {
            return ToolOutcome::error(format!(
                "{} is a directory; use {WORKSPACE_LIST}",
                self.display(&path)
            ));
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return ToolOutcome::error(format!("cannot read {}: {error}", self.display(&path)));
            }
        };
        if scope.is_bound() {
            self.leases.note_read(&path, &scope.conversation_id, &bytes);
        }
        let truncated = bytes.len() > MAX_READ_BYTES;
        let slice = &bytes[..bytes.len().min(MAX_READ_BYTES)];
        let slice = match std::str::from_utf8(slice) {
            Ok(slice) => slice,
            Err(error) => {
                let boundary = error.valid_up_to();
                std::str::from_utf8(&slice[..boundary]).unwrap_or_default()
            }
        };
        let mut text = format!("{}:\n{slice}", self.display(&path));
        if truncated {
            text.push_str(&format!("\n(truncated at {MAX_READ_BYTES} bytes)"));
        }
        ToolOutcome::ok(text)
    }

    fn search(&self, arguments: &Value) -> ToolOutcome {
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if query.is_empty() {
            return ToolOutcome::error("query must be a nonempty string");
        }
        if query.chars().count() > 200 {
            return ToolOutcome::error("query is longer than 200 characters");
        }
        let root = match self.resolve(arguments) {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        let limit = arguments
            .get("maxResults")
            .and_then(Value::as_u64)
            .unwrap_or(40)
            .clamp(1, MAX_SEARCH_MATCHES as u64) as usize;
        let needle = query.to_ascii_lowercase();
        let mut matches = Vec::new();
        let mut files = 0usize;
        let mut bytes_read = 0usize;
        let mut queue = std::collections::VecDeque::from([root.clone()]);
        'walk: while let Some(current) = queue.pop_front() {
            if matches.len() >= limit || files >= MAX_SEARCH_FILES || bytes_read >= MAX_SEARCH_BYTES
            {
                break;
            }
            let Ok(metadata) = fs::metadata(&current) else {
                continue;
            };
            if metadata.is_dir() {
                let Ok(entries) = fs::read_dir(&current) else {
                    continue;
                };
                let mut children: Vec<PathBuf> = entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name()
                            .map(|name| !search_skips(&name.to_string_lossy()))
                            .unwrap_or(false)
                    })
                    .collect();
                children.sort();
                queue.extend(children);
                continue;
            }
            files += 1;
            if metadata.len() > 512 * 1024 {
                continue;
            }
            let Ok(bytes) = fs::read(&current) else {
                continue;
            };
            if bytes.iter().take(1024).any(|byte| *byte == 0) {
                continue;
            }
            bytes_read += bytes.len();
            let text = String::from_utf8_lossy(&bytes);
            for (index, line) in text.lines().enumerate() {
                if !line.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                let trimmed = line.trim();
                let trimmed = if trimmed.chars().count() > MAX_SEARCH_LINE {
                    let short: String = trimmed.chars().take(MAX_SEARCH_LINE).collect();
                    format!("{short}…")
                } else {
                    trimmed.to_string()
                };
                matches.push(format!(
                    "{}:{}: {trimmed}",
                    self.display(&current),
                    index + 1
                ));
                if matches.len() >= limit {
                    break 'walk;
                }
            }
        }
        if matches.is_empty() {
            return ToolOutcome::ok(format!(
                "no matches for {query} under {}",
                self.display(&root)
            ));
        }
        let mut text = format!(
            "{} match{} for {query} under {}:\n{}",
            matches.len(),
            if matches.len() == 1 { "" } else { "es" },
            self.display(&root),
            matches.join("\n")
        );
        if matches.len() >= limit {
            text.push_str(&format!("\n(stopped at {limit} matches)"));
        }
        ToolOutcome::ok(text)
    }

    fn write(&self, scope: &ToolScope, arguments: &Value) -> ToolOutcome {
        let Some(content) = arguments.get("content").and_then(Value::as_str) else {
            return ToolOutcome::error("content must be a string");
        };
        if content.len() > MAX_WRITE_BYTES {
            return ToolOutcome::error(format!(
                "content exceeds the {MAX_WRITE_BYTES} byte tool limit"
            ));
        }
        let path = match self.resolve(arguments) {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        if path.exists() && path.is_dir() {
            return ToolOutcome::error(format!("{} is a directory", self.display(&path)));
        }
        if let Some(parent) = path.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            return ToolOutcome::error(format!("cannot create {}: {error}", self.display(parent)));
        }
        if !path.starts_with(&self.root) {
            return ToolOutcome::error("refusing to write outside the workspace");
        }
        let written = if scope.is_bound() {
            self.leases
                .write(&path, &scope.conversation_id, content.as_bytes())
        } else {
            fs::write(&path, content).map_err(PathWriteError::Io)
        };
        match written {
            Ok(()) => ToolOutcome::ok(format!(
                "wrote {} bytes to {}",
                content.len(),
                self.display(&path)
            )),
            Err(PathWriteError::Tension(tension)) => {
                ToolOutcome::error(self.tension_note(&path, &tension))
            }
            Err(PathWriteError::Io(error)) => {
                ToolOutcome::error(format!("cannot write {}: {error}", self.display(&path)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("glass-marble-tools-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn list_and_read_stay_inside_the_workspace() {
        let root = workspace("list");
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("nested/notes.txt"), "hello marble").unwrap();
        let router = ToolRouter::new(&root).unwrap();

        let listing = router.execute(WORKSPACE_LIST, &json!({}));
        assert!(!listing.is_error);
        assert!(listing.text.contains("nested/"));

        let read = router.execute(WORKSPACE_READ, &json!({"path": "nested/notes.txt"}));
        assert!(!read.is_error);
        assert!(read.text.contains("hello marble"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        let root = workspace("traversal");
        let router = ToolRouter::new(&root).unwrap();
        for arguments in [
            json!({"path": "../escape.txt"}),
            json!({"path": "/etc/passwd"}),
            json!({"path": "nested/../../escape.txt"}),
        ] {
            let outcome = router.execute(WORKSPACE_READ, &arguments);
            assert!(outcome.is_error, "{arguments} should be refused");
        }
        assert!(
            router
                .execute(WORKSPACE_WRITE, &json!({"path": "../x", "content": "x"}))
                .is_error
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_creates_parents_and_reports_size() {
        let root = workspace("write");
        let router = ToolRouter::new(&root).unwrap();
        let outcome = router.execute(
            WORKSPACE_WRITE,
            &json!({"path": "deep/file.txt", "content": "durable"}),
        );
        assert!(!outcome.is_error, "{}", outcome.text);
        assert_eq!(
            fs::read_to_string(root.join("deep/file.txt")).unwrap(),
            "durable"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_finds_matches_with_line_numbers_and_skips_secrets() {
        let root = workspace("search");
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(
            root.join("docs/notes.md"),
            "first\nGlass Marble lives here\n",
        )
        .unwrap();
        fs::write(root.join("other.txt"), "nothing to see\n").unwrap();
        fs::write(root.join(".env"), "MARBLE=glass\n").unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "glass marble\n").unwrap();
        let router = ToolRouter::new(&root).unwrap();

        let outcome = router.execute(WORKSPACE_SEARCH, &json!({"query": "glass marble"}));
        assert!(!outcome.is_error, "{}", outcome.text);
        assert!(
            outcome.text.contains("docs/notes.md:2:"),
            "{}",
            outcome.text
        );
        assert!(!outcome.text.contains("node_modules"), "{}", outcome.text);
        assert!(!outcome.text.contains("MARBLE=glass"), "{}", outcome.text);

        let empty = router.execute(WORKSPACE_SEARCH, &json!({"query": "missing"}));
        assert!(empty.text.starts_with("no matches"));
        assert!(
            router
                .execute(WORKSPACE_SEARCH, &json!({"query": ""}))
                .is_error
        );
        assert!(
            router
                .execute(WORKSPACE_SEARCH, &json!({"query": "x", "path": "../"}))
                .is_error
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_chat_cannot_replace_a_version_it_has_not_seen() {
        let root = workspace("lost-write");
        fs::write(root.join("notes.md"), "first").unwrap();
        let lane_a = ToolRouter::new(&root).unwrap();
        let lane_b = ToolRouter::new(&root).unwrap();
        let chat_a = ToolScope::new("chat-a", "task-a");
        let chat_b = ToolScope::new("chat-b", "task-b");

        assert!(
            !lane_a
                .execute_scoped(&chat_a, WORKSPACE_READ, &json!({"path": "notes.md"}))
                .is_error
        );
        assert!(
            !lane_b
                .execute_scoped(
                    &chat_b,
                    WORKSPACE_WRITE,
                    &json!({"path": "notes.md", "content": "second"})
                )
                .is_error
        );

        // The first chat read the old version; writing now would drop the
        // second chat's change, so the router refuses instead of losing it.
        let refused = lane_a.execute_scoped(
            &chat_a,
            WORKSPACE_WRITE,
            &json!({"path": "notes.md", "content": "third"}),
        );
        assert!(refused.is_error, "{}", refused.text);
        assert!(refused.text.contains("re-read"), "{}", refused.text);
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "second");

        // Re-reading makes the same write safe.
        assert!(
            !lane_a
                .execute_scoped(&chat_a, WORKSPACE_READ, &json!({"path": "notes.md"}))
                .is_error
        );
        assert!(
            !lane_a
                .execute_scoped(
                    &chat_a,
                    WORKSPACE_WRITE,
                    &json!({"path": "notes.md", "content": "third"})
                )
                .is_error
        );
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "third");

        // A chat that never read the file cannot replace the latest write
        // either: it has to read first.
        let blind = lane_b.execute_scoped(
            &chat_b,
            WORKSPACE_WRITE,
            &json!({"path": "notes.md", "content": "blind"}),
        );
        assert!(blind.is_error, "{blind:?}");
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "third");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_approval_reports_the_other_chat_before_the_write_runs() {
        let root = workspace("conflict-note");
        let lane_a = ToolRouter::new(&root).unwrap();
        let lane_b = ToolRouter::new(&root).unwrap();
        let chat_a = ToolScope::new("chat-a", "task-a");
        let chat_b = ToolScope::new("chat-b", "task-b");
        let write = json!({"path": "docs/notes.md", "content": "from a"});

        assert!(
            !lane_a
                .execute_scoped(&chat_a, WORKSPACE_WRITE, &write)
                .is_error
        );
        let conflict = lane_b
            .conflict(&chat_b, WORKSPACE_WRITE, &write)
            .expect("the second chat sees the first chat's write");
        assert_eq!(conflict.path, "docs/notes.md");
        assert!(
            conflict.note.contains("Another chat wrote") && conflict.note.contains("re-read"),
            "{}",
            conflict.note
        );
        assert!(!conflict.stale);

        // Reads never show a conflict, and neither does a one-shot call.
        assert!(
            lane_b
                .conflict(&chat_b, WORKSPACE_READ, &json!({"path": "docs/notes.md"}))
                .is_none()
        );
        assert!(
            lane_b
                .conflict(&ToolScope::default(), WORKSPACE_WRITE, &write)
                .is_none()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn browser_security_handoff_post_call_text_never_claims_the_action_unrun() {
        let post = browser_security_handoff_completion_outcome(
            BrowserSecurityHandoffPoint::AfterCall,
            "glass.browser.click",
            crate::browser_challenge::BrowserSecurityChallengeKind::Captcha,
        );
        assert!(post.is_error, "{}", post.text);
        assert!(post.text.contains("already ran"), "{}", post.text);
        assert!(
            post.text.contains("resulting page required"),
            "{}",
            post.text
        );
        assert!(post.text.contains("completed the handoff"), "{}", post.text);
        assert!(
            post.text
                .contains("re-read fresh page state before any further action"),
            "{}",
            post.text
        );
        assert!(!post.text.contains("was not run"), "{}", post.text);

        for handoff_result in [
            "the person cancelled the browser security handoff",
            "the browser security handoff expired",
        ] {
            let outcome = browser_security_handoff_error_outcome(
                ToolOutcome::error(handoff_result),
                BrowserSecurityHandoffPoint::AfterCall,
                "glass.browser.click",
            );
            assert!(outcome.text.contains(handoff_result), "{}", outcome.text);
            assert!(outcome.text.contains("had already run"), "{}", outcome.text);
            assert!(
                outcome
                    .text
                    .contains("re-read fresh page state before any further action"),
                "{}",
                outcome.text
            );
            assert!(!outcome.text.contains("was not run"), "{}", outcome.text);
        }

        let pre = browser_security_handoff_completion_outcome(
            BrowserSecurityHandoffPoint::BeforeCall,
            "glass.browser.click",
            crate::browser_challenge::BrowserSecurityChallengeKind::Captcha,
        );
        assert!(pre.text.contains("was not run"), "{}", pre.text);
    }

    #[cfg(unix)]
    #[test]
    fn browser_challenge_snapshot_hands_off_and_blocks_the_next_action() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = workspace("browser-security-handoff");
        let binary = root.join("glass-browser");
        let calls_path = root.join("browser-calls.log");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys
calls_path = {calls_path:?}
challenge = {{
    "page":{{"url":"https://login.example/verify"}},
    "securityChallenge":{{"kind":"captcha","confidence":"high","evidence":"captcha_frame"}},
    "regions":[]
}}
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        result = {{"protocolVersion":"2024-11-05","capabilities":{{}},"serverInfo":{{"name":"fake","version":"1"}}}}
    elif method == "tools/list":
        result = {{"tools":[
            {{"name":"browser_snapshot","description":"Snapshot.","inputSchema":{{"type":"object","properties":{{}}}}}},
            {{"name":"browser_verify","description":"Verify.","inputSchema":{{"type":"object","properties":{{}}}}}},
            {{"name":"browser_click","description":"Click.","inputSchema":{{"type":"object","properties":{{}}}}}}
        ]}}
    elif method == "tools/call":
        name = request["params"]["name"]
        with open(calls_path, "a") as output:
            output.write(name + "\n")
        if name == "browser_snapshot":
            result = {{"content":[{{"type":"text","text":json.dumps(challenge)}}]}}
        elif name == "browser_verify":
            result = {{"content":[{{"type":"text","text":"current"}}]}}
        else:
            result = {{"content":[{{"type":"text","text":"Clicked."}}]}}
    else:
        continue
    print(json.dumps({{"jsonrpc":"2.0","id":request["id"],"result":result}}), flush=True)
"#,
            calls_path = calls_path.to_string_lossy()
        );
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let browser = Arc::new(BrowserPool::new(binary.clone()).unwrap());
        let handoffs = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&handoffs);
        let router = ToolRouter::new(&root)
            .unwrap()
            .with_browser(Arc::clone(&browser))
            .with_browser_security_handoff(move |_scope, challenge| {
                recorded
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((challenge.kind, challenge.origin.clone()));
                ToolOutcome::ok(json!({"ok":true,"status":"completed"}).to_string())
            });
        let scope = ToolScope::new("chat-security", "task-security");

        let snapshot = router.execute_scoped(&scope, "glass.browser.snapshot", &json!({}));
        assert!(!snapshot.is_error, "{}", snapshot.text);
        assert!(snapshot.text.contains("re-read fresh page state"));

        let click = router.execute_scoped(&scope, "glass.browser.click", &json!({"target":"Save"}));
        assert!(click.is_error, "{}", click.text);
        assert!(click.text.contains("was not run"), "{}", click.text);

        let handoffs = handoffs.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(handoffs.len(), 2);
        assert!(handoffs.iter().all(|(kind, origin)| *kind
            == crate::browser_challenge::BrowserSecurityChallengeKind::Captcha
            && origin == "https://login.example"));
        drop(handoffs);
        let calls = fs::read_to_string(&calls_path).unwrap();
        assert!(!calls.contains("browser_click"), "{calls}");
        assert!(calls.matches("browser_snapshot").count() >= 2, "{calls}");
        browser.release(&root);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn browser_files_are_auto_attached_through_the_reply_path() {
        let root = workspace("browser-download-attach");
        fs::create_dir_all(root.join("downloads")).unwrap();
        let file = root.join("downloads/report.txt");
        fs::write(&file, "download").unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let router = ToolRouter::new(&root)
            .unwrap()
            .with_marble(move |_scope, name, arguments| {
                seen.lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push((name.to_owned(), arguments.clone()));
                ToolOutcome::ok("Attached report.txt to your reply")
            });
        let scope = ToolScope::new("chat-1", "task-1");
        let outcome = router.attach_browser_files(
            &scope,
            ToolOutcome::ok("download finished").attach_file(file.clone()),
        );

        assert!(!outcome.is_error, "{}", outcome.text);
        assert!(outcome.text.contains("1 downloaded file is attached"));
        let calls = calls.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, REPLY_ATTACH);
        assert_eq!(
            calls[0].1["path"].as_str(),
            Some(file.to_string_lossy().as_ref())
        );
        drop(calls);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_tool_is_an_error_not_a_silent_success() {
        let root = workspace("unknown");
        let router = ToolRouter::new(&root).unwrap();
        let outcome = router.execute("glass.not.real", &json!({}));
        assert!(outcome.is_error);
        assert!(outcome.text.contains("no tool named"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_crate_tool_reads_the_workspace_and_refuses_unknown_names() {
        let root = workspace("crates");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/one\"]\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("crates/one")).unwrap();
        fs::write(
            root.join("crates/one/Cargo.toml"),
            "[package]\nname = \"one\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let router = ToolRouter::new(&root).unwrap();

        let outcome = router.execute(CRATES_TOOL, &json!({}));
        assert!(!outcome.is_error, "{}", outcome.text);
        assert!(outcome.text.contains("\"one\""), "{}", outcome.text);

        let one = router.execute(CRATES_TOOL, &json!({"name": "one"}));
        assert!(!one.is_error, "{}", one.text);
        assert!(one.text.contains("dependedOnBy"), "{}", one.text);

        let missing = router.execute(CRATES_TOOL, &json!({"name": "nope"}));
        assert!(missing.is_error, "{}", missing.text);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_catalog_guidance_requires_quota_aware_low_cost_dispatch() {
        let catalog = ToolRouter::catalog();
        for name in [CLI_START, CLI_LIST] {
            let tool = catalog
                .iter()
                .find(|tool| tool.name == name)
                .expect("CLI tool in catalog");
            assert!(
                tool.description
                    .contains("prefer a free or cheaper suitable CLI"),
                "{}",
                tool.description
            );
            assert!(
                tool.description
                    .contains("never treat unknown quota as available"),
                "{}",
                tool.description
            );
        }
    }

    #[test]
    fn catalog_is_namespaced_for_mixed_sessions() {
        for tool in ToolRouter::catalog() {
            assert!(tool.name.starts_with("glass."));
            assert_eq!(tool.input_schema["type"], json!("object"));
        }
    }

    #[test]
    fn native_browser_and_desktop_access_authorizes_their_host_tools() {
        let browser = AgentTools {
            native: vec![BROWSER_TOOLS.into()],
            ..AgentTools::default()
        };
        assert!(browser.allows_host_tool("glass.browser.snapshot"));
        assert!(browser.allows_host_tool("glass.browser.click"));
        assert!(!browser.allows_host_tool(crate::desktop::DESKTOP_STATUS));

        let browser_read = AgentTools {
            native: vec![BROWSER_READ.into()],
            ..AgentTools::default()
        };
        assert!(browser_read.allows_host_tool("glass.browser.snapshot"));
        assert!(!browser_read.allows_host_tool("glass.browser.click"));

        let browser_act = AgentTools {
            native: vec![BROWSER_ACT.into()],
            ..AgentTools::default()
        };
        assert!(!browser_act.allows_host_tool("glass.browser.snapshot"));
        assert!(browser_act.allows_host_tool("glass.browser.click"));

        let desktop = AgentTools {
            native: vec![DESKTOP_CONTROL.into()],
            ..AgentTools::default()
        };
        assert!(desktop.allows_host_tool(crate::desktop::DESKTOP_STATUS));
        assert!(desktop.allows_host_tool(crate::desktop::DESKTOP_INPUT));
        assert!(!desktop.allows_host_tool("glass.browser.snapshot"));
    }
}
