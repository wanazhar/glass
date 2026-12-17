//! Server-owned product state for the local Glass marble UI.

use crate::MarbleError;
use crate::control::{ControlState, QueuedTurn};
use crate::memory::MemoryState;
use crate::notify::{DeviceRegistration, NotificationSettings};
use crate::presence::PresenceState;
use crate::prism::PrismState;
use crate::routine::RoutineState;
use crate::voice::VoiceSettings;
use crate::worker::now_millis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// `skip_serializing_if` receives no output context, so the store scopes this
// thread-local while writing the compact snapshot. Direct serializations —
// exports, backups, API responses and tests — still contain every row.
thread_local! {
    static OMIT_APPEND_ONLY_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn omit_append_only_rows<T: ?Sized>(_: &T) -> bool {
    OMIT_APPEND_ONLY_ROWS.with(std::cell::Cell::get)
}

pub(crate) fn omit_append_only_or_empty<T>(values: &[T]) -> bool {
    values.is_empty() || omit_append_only_rows(values)
}

struct AppendOnlyRowsOmitted {
    previous: bool,
}

impl Drop for AppendOnlyRowsOmitted {
    fn drop(&mut self) {
        OMIT_APPEND_ONLY_ROWS.with(|cell| cell.set(self.previous));
    }
}

pub(crate) fn omitting_append_only_rows<R>(body: impl FnOnce() -> R) -> R {
    let previous = OMIT_APPEND_ONLY_ROWS.with(|cell| cell.replace(true));
    let _reset = AppendOnlyRowsOmitted { previous };
    body()
}

/// Transcript entries one conversation keeps before its oldest are trimmed.
pub const TRANSCRIPT_PER_CONVERSATION: usize = 400;
/// Transcript entries the whole product keeps.
pub const TRANSCRIPT_LIMIT: usize = 4_000;
/// Settled tasks the product keeps; unfinished work is never trimmed.
pub const TASK_LIMIT: usize = 500;
/// Conversations the product keeps, by most recent activity.
pub const CONVERSATION_LIMIT: usize = 100;
/// Unsent empty conversations kept separately from saved history.
pub const UNSENT_CONVERSATION_LIMIT: usize = 10;

/// What retention has trimmed, so a long-running instance stays legible.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionState {
    /// Transcript entries dropped to stay inside the bounds.
    #[serde(default)]
    pub trimmed_transcript: u64,
    /// Settled task records dropped to stay inside the bounds.
    #[serde(default)]
    pub trimmed_tasks: u64,
    /// Conversations dropped once their history was gone.
    #[serde(default)]
    pub trimmed_conversations: u64,
    /// Unix milliseconds of the last trim that removed anything.
    #[serde(default)]
    pub last_trim_at: u64,
}

impl RetentionState {
    /// Product document: the bounds plus what has been trimmed.
    pub fn document(&self) -> Value {
        json!({
            "limits": {
                "transcriptPerConversation": TRANSCRIPT_PER_CONVERSATION,
                "transcript": TRANSCRIPT_LIMIT,
                "tasks": TASK_LIMIT,
                "conversations": CONVERSATION_LIMIT,
                "unsentConversations": UNSENT_CONVERSATION_LIMIT,
            },
            "trimmedTranscript": self.trimmed_transcript,
            "trimmedTasks": self.trimmed_tasks,
            "trimmedConversations": self.trimmed_conversations,
            "lastTrimAt": self.last_trim_at,
        })
    }
}

/// One trim pass's result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneSummary {
    pub transcript: usize,
    pub tasks: usize,
    pub conversations: usize,
}

impl PruneSummary {
    pub fn is_empty(&self) -> bool {
        self.transcript == 0 && self.tasks == 0 && self.conversations == 0
    }
}

/// Whether a task can be trimmed without losing unfinished work.
pub(crate) fn settled(status: &str) -> bool {
    matches!(status, "completed" | "cancelled" | "failed" | "interrupted")
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn default_read_mood() -> bool {
    true
}

/// A watched process completion reported by one scoped Core runtime. These
/// are memory-only because the watched child belongs to that live runtime; a
/// host restart starts a new runtime rather than resuming the process watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobCompletionNotice {
    pub id: String,
    pub conversation_id: String,
    pub engine_conversation_id: String,
    pub prompt: String,
    pub marble_id: Option<String>,
    pub created_at: u64,
    pub claimed: bool,
}

/// One durable conversation the local product knows about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRecord {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marble_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default)]
    pub task_ids: Vec<String>,
    /// Unix milliseconds of the last update; zero for records without one.
    #[serde(default)]
    pub updated_at: u64,
    /// Engine lane that owns this conversation's session. Several chats run at
    /// once, one per lane, and a conversation always returns to the engine that
    /// admitted its first turn.
    #[serde(default)]
    pub lane: u8,
    #[serde(default)]
    pub engine_conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<String>,
    /// Explicitly created chats acquire their engine session on first send.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_engine_session: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private_storage: bool,
    #[serde(default)]
    pub checkpoints: std::collections::BTreeMap<String, u64>,
    /// The Core conversation each checkpoint's sequence belongs to: a rewind
    /// or fork moves the chat to a new Core conversation with its own sequences.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub checkpoint_engines: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub retry_task_id: String,
    /// Retained or compacted transcript context to seed into the next fresh
    /// Core session created after rewind, compaction, or fork.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seed_context: String,
    /// One-shot recovered routed-work context for retrying the task named in
    /// `retry_task_id`. Kept separate from rewind/fork seeds so an unrelated
    /// queued turn can never inherit it while the retry is still waiting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seed_context_retry: String,
    /// Cumulative summary of compacted earlier turns so repeated compactions
    /// never lose facts preserved by earlier compactions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub compaction_summary: String,
    /// A Core fork to take before the next turn: rewind and fork keep the
    /// engine's own context up to a checkpoint instead of replaying text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_fork: Option<EngineFork>,
    /// Core compacts this chat's context at the start of its next turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact_next: bool,
    /// Rewinds made in this chat: the rows between each one's target and its
    /// notice stay visible but are out of context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewinds: Vec<Rewind>,
    /// Durable facts this chat must not see: they were learned after the point
    /// it was forked from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_facts: Vec<String>,
}

/// One rewind: the entry the chat went back to and the notice it left.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rewind {
    pub to: String,
    pub marker: String,
}

/// The entries still in context once every rewind whose notice is among
/// them has dropped the rows it rewound past.
pub(crate) fn in_context(entries: &[TranscriptEntry], rewinds: &[Rewind]) -> Vec<TranscriptEntry> {
    let at = |id: &str| entries.iter().position(|e| e.id == id);
    let ranges: Vec<(usize, usize)> = rewinds
        .iter()
        .filter_map(|r| Some((at(&r.to)?, at(&r.marker)?)))
        .collect();
    entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !ranges.iter().any(|(to, marker)| to < i && i < marker))
        .map(|(_, e)| e.clone())
        .collect()
}

/// Where a chat's next Core conversation forks from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineFork {
    pub conversation: String,
    /// Durable sequence to fork at; `None` forks at the latest state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<u64>,
}

/// Format retained/copied transcript entries (plus an optional compaction
/// summary) as a seed block prepended to the first turn of a fresh Core
/// session so rewind, compaction, and fork keep their prior context.
pub(crate) fn format_seed_context(
    entries: &[TranscriptEntry],
    summary_prefix: Option<&str>,
) -> String {
    const MAX_SEED_CHARS: usize = 24_000;
    let mut lines: Vec<String> = Vec::new();
    for entry in entries {
        if entry.kind != "user" && entry.kind != "assistant" {
            continue;
        }
        let body = entry.text.trim();
        if body.is_empty() {
            continue;
        }
        let label = if entry.kind == "user" {
            "User"
        } else if !entry.speaker_name.trim().is_empty() {
            entry.speaker_name.trim()
        } else {
            "Assistant"
        };
        lines.push(format!("{label}: {body}"));
    }
    let prefix = summary_prefix.map(str::trim).filter(|s| !s.is_empty());
    if lines.is_empty() && prefix.is_none() {
        return String::new();
    }
    let mut out =
        String::from("[Prior conversation context — continue seamlessly from this history]\n");
    if let Some(summary) = prefix {
        out.push_str(summary);
        out.push('\n');
    }
    let mut budget = MAX_SEED_CHARS.saturating_sub(out.len() + 64);
    let mut kept_rev: Vec<&str> = Vec::new();
    for line in lines.iter().rev() {
        if line.len() + 1 > budget {
            break;
        }
        budget -= line.len() + 1;
        kept_rev.push(line.as_str());
    }
    for line in kept_rev.into_iter().rev() {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("[End prior conversation context]");
    out
}

impl ConversationRecord {
    pub(crate) const UNASSIGNED_LANE: u8 = u8::MAX;

    /// The Core conversation and sequence to fork at to undo `task`.
    pub(crate) fn checkpoint_at(&self, task: &str) -> Option<EngineFork> {
        let as_of = *self.checkpoints.get(task)?;
        let conversation = self
            .checkpoint_engines
            .get(task)
            .unwrap_or(&self.engine_conversation_id)
            .clone();
        (!conversation.is_empty()).then_some(EngineFork {
            conversation,
            as_of: Some(as_of),
        })
    }

    pub(crate) fn set_checkpoint(&mut self, task: String, at: EngineFork) {
        if let Some(as_of) = at.as_of {
            self.checkpoints.insert(task.clone(), as_of);
            self.checkpoint_engines.insert(task, at.conversation);
        }
    }

    pub(crate) fn remove_checkpoint(&mut self, task: &str) {
        self.checkpoints.remove(task);
        self.checkpoint_engines.remove(task);
    }
}

impl EngineFork {
    /// Names this checkpoint's memory snapshot; sequences repeat across Core conversations.
    pub(crate) fn memory_key(&self) -> String {
        format!("{}@{}", self.conversation, self.as_of.unwrap_or_default())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeletedChat {
    pub id: String,
    pub title: String,
    pub deleted_at: u64,
    conversations: Vec<ConversationRecord>,
    threads: Vec<crate::threads::Thread>,
    tasks: Vec<TaskRecord>,
    #[serde(default, skip_serializing_if = "crate::state::omit_append_only_rows")]
    pub(crate) transcript: Vec<TranscriptEntry>,
    task_threads: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held_turns: Vec<QueuedTurn>,
}

const CHAT_TRASH_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Reported token and tool usage for one task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskUsage {
    /// Owning marble id captured when usage is recorded. Older rows may omit
    /// this and are attributed through their surviving task record instead.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub marble_id: String,
    /// Total prompt tokens: uncached input plus cache reads and cache writes.
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// Provider-reported reasoning output tokens. These are informational and
    /// normally already included in `output_tokens`.
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Sum of authoritative provider costs in micro-USD. When any contributing
    /// usage lacked an authoritative price, `cost_complete` keeps this from
    /// being presented as a complete total.
    #[serde(default)]
    pub cost_micros: u64,
    #[serde(default)]
    pub cost_complete: bool,
    /// Number of model/media usage records folded into this row.
    #[serde(default)]
    pub usage_records: u32,
    /// Last time usage was recorded, used by UTC-day budgets.
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub tool_calls: u32,
}

impl TaskUsage {
    pub(crate) fn note_marble(&mut self, marble_id: &str) {
        if self.marble_id.is_empty() && !marble_id.is_empty() {
            self.marble_id = marble_id.to_string();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_usage(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        reasoning_tokens: u64,
        cost_micros: u64,
        cost_complete: bool,
        at: u64,
    ) {
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(reasoning_tokens);
        if cost_complete {
            self.cost_micros = self.cost_micros.saturating_add(cost_micros);
        }
        self.cost_complete = if self.usage_records == 0 {
            cost_complete
        } else {
            self.cost_complete && cost_complete
        };
        self.usage_records = self.usage_records.saturating_add(1);
        self.updated_at = at;
    }

    pub(crate) fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Rows written before cost/reasoning accounting have no record count, but
    /// their token totals are still real historical usage.
    pub(crate) fn has_usage(&self) -> bool {
        self.usage_records > 0
            || self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
            || self.tool_calls > 0
    }

    pub(crate) fn effective_usage_records(&self) -> u32 {
        if self.usage_records == 0 && self.has_usage() {
            1
        } else {
            self.usage_records
        }
    }

    pub(crate) fn visible_cost_micros(&self) -> u64 {
        if self.cost_complete {
            self.cost_micros
        } else {
            0
        }
    }
}

/// One durable generation task admitted for a conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub conversation_id: String,
    /// Named target, including turns that failed before a chat existed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub marble_id: String,
    /// `queued`, `running`, `completed`, `cancelled`, `failed`, or
    /// `interrupted` when the process stopped mid-turn.
    pub status: String,
    /// Who owns the running turn. Marble tasks are owned by the agent.
    pub owner: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub at: u64,
    /// Set when a routine, rather than a person, admitted this turn.
    #[serde(default)]
    pub routine_id: String,
}

/// Durable rich task metadata layered over the compact turn ledger. The base
/// `TaskRecord` remains the live-execution shape; these fields make tasks a
/// product object without rewriting every recovery path at once.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetails {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner_marble_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worker_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub started_at: u64,
    #[serde(default)]
    pub finished_at: u64,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub progress: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Value>,
    /// Control operations already queued against this task. Message content is
    /// deliberately not copied into durable state; the byte count preserves
    /// audit shape without turning instructions into another transcript.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<Value>,
    /// Permission denials counted when they happen, so outcome signals stay
    /// correct after the bounded control ledger has rotated older entries away.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub approvals_denied: u64,
    /// Automatic in-turn retries counted when the runner resumes after a
    /// transient failure. Owner-requested redos stay separate controls.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub retries: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Durable worker metadata. Built-in Marble lanes are derived from the roster
/// at read time; this table also covers external/coding-cli workers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRecord {
    pub id: String,
    pub marble_id: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub task_ids: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_error: String,
}

/// The user-facing chat a human-action item belongs to. Engine sessions for
/// Everyone, group threads, and routed helper work are internal; surfaces and
/// notifications need the chat the person is actually watching.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ActionSurface {
    pub conversation_id: String,
    pub thread_id: Option<String>,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub engine_conversation_id: Option<String>,
}

impl ActionSurface {
    pub(crate) fn direct(conversation_id: &str) -> Self {
        let thread_id = crate::everyone::scoped_thread(conversation_id).map(str::to_owned);
        let agent_id = crate::everyone::session_speaker(conversation_id).map(str::to_owned);
        let surface = if crate::everyone::is_thread_scoped_session(conversation_id) {
            if crate::everyone::group_session_thread(conversation_id).is_some() {
                crate::threads::GROUP_CONVERSATION
            } else {
                crate::everyone::EVERYONE_CONVERSATION
            }
        } else {
            conversation_id
        };
        Self {
            conversation_id: surface.to_owned(),
            thread_id,
            agent_id: agent_id.clone(),
            agent_name: agent_id,
            engine_conversation_id: (surface != conversation_id)
                .then(|| conversation_id.to_owned()),
        }
    }

    pub(crate) fn annotate(&self, value: &mut Value) {
        if !value.is_object() {
            return;
        }
        value["conversationId"] = json!(self.conversation_id);
        if let Some(thread) = &self.thread_id {
            value["threadId"] = json!(thread);
        }
        if let Some(agent) = &self.agent_id {
            value["agentId"] = json!(agent);
        }
        if let Some(name) = &self.agent_name {
            value["agentName"] = json!(name);
        }
        if let Some(engine) = &self.engine_conversation_id {
            value["engineConversationId"] = json!(engine);
        }
    }
}

/// One inbound runtime tool request awaiting an explicit host decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub request_id: String,
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    /// Set when another chat also has work in this call's path, so the card can
    /// say what approving would do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// The user-facing chat whose turn is waiting on this decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The internal engine session, kept only when it differs from the chat id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Detail already reduced to action/application metadata for external
    /// notification surfaces; the raw owner-facing detail stays in `detail`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_detail: Option<String>,
    /// Plain-language reason this exact call reached a person instead of an
    /// existing profile rule or grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub rememberable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<ApprovalSignIn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<crate::control::GrantScopeKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalSignIn {
    Browser {
        origin: String,
        mode: crate::control::BrowserSignInMode,
        fields: Vec<ApprovalSignInField>,
    },
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalSignInField {
    pub id: String,
    pub label: String,
    pub secret: bool,
}

/// One Core-native tool the engine has actually reached for.
///
/// Core executes its own coding tools, so they never pass through Marble's
/// control layer. They still arrive as runtime events, and recording them is the
/// difference between "Marble can read files" and "Marble read these four files
/// at 14:02". The list is bounded; the newest use wins a place.
pub const ENGINE_TOOL_LIMIT: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedTool {
    pub name: String,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub errors: u64,
    #[serde(default)]
    pub last_at: u64,
}

/// One durable transcript entry for a conversation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    #[serde(
        default,
        rename = "client_message_id",
        alias = "clientMessageId",
        skip_serializing_if = "Option::is_none"
    )]
    pub client_message_id: Option<String>,
    #[serde(default)]
    pub id: String,
    #[serde(
        default,
        rename = "thread_id",
        alias = "threadId",
        skip_serializing_if = "Option::is_none"
    )]
    pub thread_id: Option<String>,
    /// The asker's thread a routed Marble's row also shows in, while the
    /// row itself stays in that Marble's own chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed_thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<crate::threads::ThreadSummary>,
    pub conversation_id: String,
    /// `user`, `assistant`, `reasoning`, `tool`, `system`, `failure`, or `handoff`.
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub at: u64,
    /// Who said it: a marble id, `"marble"`, `"user"`, or empty.
    #[serde(default)]
    pub speaker: String,
    #[serde(default)]
    pub speaker_name: String,
    /// One marble asking another for help, when this entry records a handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<crate::everyone::RoutingNote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::failure::FailureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_details: Option<ToolDetails>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
    /// Durable inline human-action status. Ordinary transcript rows leave
    /// these empty; action rows use the flattened contract shape consumed by
    /// iOS and the web client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: Value,
}

// JSON values cannot contain NaN once deserialized, so equality is total for
// every payload this type can hold.
impl Eq for TranscriptEntry {}

/// Most tips kept per Marble; the oldest go first.
pub const TOOL_TIP_LIMIT: usize = 20;

/// One lesson a Marble learned about using a tool, shown in its profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTip {
    pub tool: String,
    pub tip: String,
    #[serde(default)]
    pub at: u64,
}

pub fn session_management_tip(tip: &str) -> bool {
    let lower = tip.to_ascii_lowercase();
    let desktop_or_browser = [
        "desktop",
        "browser",
        "computer",
        "screen",
        "managed session",
        "desktop session",
        "browser session",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    let manual_management = [
        "/desktop",
        "connect",
        "human start",
        "person start",
        "user start",
        "human open",
        "person open",
        "user open",
        "ask the human",
        "ask the user",
        "ask a human",
        "ask a person",
        "have the human",
        "have the user",
        "manually start",
        "manually open",
        "start the desktop",
        "restart the desktop",
        "start the browser",
        "restart the browser",
        "grant a lease",
        "grant the lease",
        "change the lease",
        "manage the session",
        "manage sessions",
        "configure the session",
        "link the session",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    desktop_or_browser && manual_management
}

impl ProductState {
    /// Keep a tool tip for one Marble, dropping a duplicate and the oldest.
    pub fn add_tool_tip(&mut self, marble: &str, tool: &str, tip: &str, at: u64) -> bool {
        let tip = tip.trim();
        if tip.is_empty() || marble.is_empty() || session_management_tip(tip) {
            return false;
        }
        let tip: String = tip.chars().take(200).collect();
        let tips = self.tool_tips.entry(marble.to_string()).or_default();
        if tips
            .iter()
            .any(|known| known.tool == tool && known.tip == tip)
        {
            return false;
        }
        tips.push(ToolTip {
            tool: tool.to_string(),
            tip: tip.clone(),
            at,
        });
        if tips.len() > TOOL_TIP_LIMIT {
            let extra = tips.len() - TOOL_TIP_LIMIT;
            tips.drain(..extra);
        }
        self.learning.ingest_tool_tip(marble, tool, &tip, at);
        true
    }

    /// Bring pre-existing per-Marble tool lessons into the unified learning
    /// store after loading an older document. The legacy collection remains a
    /// compatibility mirror for existing clients; the learning store is the
    /// canonical shape new consumers read.
    pub fn migrate_tool_tips_to_learning(&mut self) -> bool {
        let tips = self
            .tool_tips
            .iter()
            .flat_map(|(marble, tips)| {
                tips.iter()
                    .map(|tip| (marble.clone(), tip.tool.clone(), tip.tip.clone(), tip.at))
            })
            .collect::<Vec<_>>();
        let mut changed = false;
        for (marble, tool, tip, at) in tips {
            if !session_management_tip(&tip) {
                changed |= self.learning.ingest_tool_tip(&marble, &tool, &tip, at);
            }
        }
        changed
    }

    pub fn retire_session_management_tool_tips(&mut self) -> bool {
        let before: usize = self.tool_tips.values().map(Vec::len).sum();
        self.tool_tips.retain(|_, tips| {
            tips.retain(|tip| !session_management_tip(&tip.tip));
            !tips.is_empty()
        });
        let legacy_changed = self.tool_tips.values().map(Vec::len).sum::<usize>() != before;
        let mut learning_changed = false;
        for rule in &mut self.learning.rules {
            if rule.kind == "toolTip"
                && matches!(rule.status.as_str(), "proposed" | "active")
                && rule.source != "ownerStated"
                && session_management_tip(&rule.text)
            {
                rule.status = "retired".into();
                learning_changed = true;
            }
        }
        legacy_changed || learning_changed
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDetails {
    pub command: String,
    pub output: String,
    pub elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// One marble-to-marble handoff, kept on the transcript row that tells it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffEntry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub batch_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worker_task_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thread_id: String,
    /// Marble id of the asker, or `"marble"` for the default assistant.
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub from_name: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub to_name: String,
    #[serde(default)]
    pub instruction: String,
    /// `asked`, `finished`, `refused`, or `failed`.
    #[serde(default)]
    pub status: String,
    /// The reply the ask brought back, once it has one.
    #[serde(default)]
    pub summary: String,
    /// `ask`, `handoff` or `delegate`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    /// What happened, in plain words for the transcript.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientMessage {
    pub id: String,
    pub entry_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientSend {
    pub message: ClientMessage,
    pub scopes: Vec<String>,
    pub status: u16,
    pub response: Option<Value>,
}

/// Whole local product state served to the UI and encoded for the client.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductState {
    /// Images and files tools attached to a running task's reply, until the
    /// reply row is written.
    #[serde(skip)]
    pub reply_attachments:
        std::collections::BTreeMap<String, Vec<crate::attachments::AttachmentRecord>>,
    /// Live process completions reported by scoped runtimes and waiting for
    /// their owning lane to resume the chat. Never persisted: the watched
    /// process belongs to the live runtime process.
    #[serde(skip)]
    pub job_completions: Vec<JobCompletionNotice>,
    /// Lessons each Marble learned about its tools, by Marble id.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_tips: std::collections::BTreeMap<String, Vec<ToolTip>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_sends: Vec<ClientSend>,
    #[serde(default)]
    pub threads: Vec<crate::threads::Thread>,
    #[serde(default)]
    pub task_threads: std::collections::HashMap<String, String>,
    #[serde(skip)]
    pub thread_events: crate::threads::ThreadEvents,
    /// Monotonic document revision; durable commits use it for reconciliation.
    #[serde(default)]
    pub revision: u64,
    pub conversations: Vec<ConversationRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deleted_chats: Vec<DeletedChat>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) pending_everyone_cleanup: std::collections::BTreeSet<String>,
    pub tasks: Vec<TaskRecord>,
    /// Rich task metadata keyed by task id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_details: Vec<TaskDetails>,
    /// Typed multi-Marble coordination board for each durable task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_boards: Vec<crate::team::TeamBoard>,
    /// Durable councils whose phases and artifacts survive restart.
    #[serde(
        default,
        skip_serializing_if = "crate::state::omit_append_only_or_empty"
    )]
    pub councils: Vec<crate::council::Council>,
    /// External and derived worker metadata.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<WorkerRecord>,
    /// Durable coding-CLI metadata; prompts and terminal bytes stay out of the document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli_sessions: Vec<crate::cli::CliSessionRecord>,
    pub approvals: Vec<PendingApproval>,
    #[serde(default, skip_serializing_if = "crate::state::omit_append_only_rows")]
    pub transcript: Vec<TranscriptEntry>,
    /// Marble's own control layer: posture, pause switch, rules, grants,
    /// decisions, and the admission queue.
    #[serde(default)]
    pub control: ControlState,
    /// Who answers for a turn currently running for the Everyone plane:
    /// `task:<id>`, queue id, or `marble:<id>` → the speaker id to mirror under.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub everyone_pending: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub everyone_orders: std::collections::HashMap<String, std::collections::VecDeque<String>>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub everyone_ready: std::collections::HashMap<String, TranscriptEntry>,
    /// Whether the assistant is up, what it is doing, and what it recovered.
    #[serde(default)]
    pub presence: PresenceState,
    /// Durable facts and the suggestions waiting for confirmation.
    #[serde(default)]
    pub memory: MemoryState,
    /// Durable learned rules and outcome records. These influence prompts only;
    /// they never mutate owner-controlled permission state.
    #[serde(
        default,
        skip_serializing_if = "crate::learning::LearningState::is_empty"
    )]
    pub learning: crate::learning::LearningState,
    /// The owner's decaying mood: the only affect evidence the durable
    /// document carries. Readings themselves stay in the local affect.jsonl.
    #[serde(default, skip_serializing_if = "crate::affect::MoodState::is_empty")]
    pub mood: crate::affect::MoodState,
    /// The "Read my mood" setting: owner-only, on by default. When off, no
    /// message is scored at all and no readings are written.
    #[serde(default = "default_read_mood")]
    pub read_mood: bool,
    /// Saved prompts on a schedule.
    #[serde(default)]
    pub routines: RoutineState,
    /// Credential metadata only; secret bytes stay in the encrypted host vault.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<crate::connectors::CredentialMetadata>,
    /// Per-Marble MCP connector metadata, grants, and cached tool inventory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connectors: Vec<crate::connectors::Connector>,
    /// Durable Slack/email-style channel metadata. Credential bytes stay in the
    /// host vault or managed OAuth connector store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<crate::channels::Channel>,
    /// Exact outbound channel messages awaiting owner confirmation or already
    /// settled. Credential-shaped material is scrubbed while ordinary exact
    /// content survives so the approved bytes are the bytes sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_drafts: Vec<crate::channels::ChannelDraft>,
    /// Durable report/dashboard Pages. Private state keeps exact page blocks;
    /// only the public shared representation redacts credential-shaped text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<crate::pages::Page>,
    /// Persistent browser profiles owned by Marbles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_profiles: Vec<crate::accounts::BrowserProfileRecord>,
    /// Owner sign-in handoffs awaiting or already settled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sign_in_handoffs: Vec<crate::accounts::SignInHandoffRecord>,
    /// OAuth flow metadata; verifier and token bytes stay in the vault.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oauth_flows: Vec<crate::accounts::OAuthFlowRecord>,
    /// Webhook and APNs delivery settings.
    #[serde(default)]
    pub notifications: NotificationSettings,
    /// Devices that can receive a push.
    #[serde(default)]
    pub devices: Vec<DeviceRegistration>,
    /// Local-only voice preferences.
    #[serde(default)]
    pub voice: VoiceSettings,
    /// Bounds the document keeps, and what has been trimmed from it.
    #[serde(default)]
    pub retention: RetentionState,
    /// Model requested for new conversations; empty means the engine default.
    /// Existing conversations keep the model they were created with.
    #[serde(default)]
    pub model: String,
    /// The Prism roster: several named marbles that can work at once.
    #[serde(default)]
    pub prism: PrismState,
    /// Core-native tools this host has seen the engine use.
    #[serde(default)]
    pub engine_tools: Vec<ObservedTool>,
    /// Uploaded attachments indexed by id and scope, purged on chat/thread deletion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
    /// Reported token/tool usage keyed by task id.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub task_usage: std::collections::HashMap<String, TaskUsage>,
}

impl ProductState {
    /// Resolve the surface metadata a human-action item should carry. Thread-
    /// scoped engine sessions are implementation details; the action belongs to
    /// the Everyone plane, the group thread, or the explicit chat that asked for
    /// the work.
    pub(crate) fn action_surface(&self, conversation_id: &str, task_id: &str) -> ActionSurface {
        let mut surface = ActionSurface::direct(conversation_id);
        if let Some(thread) = self.task_threads.get(task_id) {
            surface.thread_id = Some(thread.clone());
        }
        if crate::everyone::is_thread_scoped_session(conversation_id)
            && let Some(thread) = surface
                .thread_id
                .as_deref()
                .and_then(|id| self.threads.iter().find(|thread| thread.id == id))
        {
            surface.conversation_id = thread.conversation_id.clone();
        }
        let task_agent = self
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| task.marble_id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let record_agent = self
            .conversations
            .iter()
            .find(|record| record.id == conversation_id)
            .and_then(|record| record.marble_id.clone())
            .filter(|id| !id.trim().is_empty());
        let owner_agent = self
            .prism
            .owner_of(conversation_id)
            .or_else(|| self.prism.owner_of(&surface.conversation_id))
            .map(|agent| agent.id.clone());
        if let Some(agent) = task_agent
            .or_else(|| surface.agent_id.clone())
            .or(record_agent)
            .or(owner_agent)
        {
            surface.agent_name = Some(
                self.prism
                    .get(&agent)
                    .map(|marble| marble.name.clone())
                    .unwrap_or_else(|| {
                        if agent == "marble" {
                            self.prism.default_marble().name
                        } else {
                            agent.clone()
                        }
                    }),
            );
            surface.agent_id = Some(agent);
        }
        surface.engine_conversation_id =
            (surface.conversation_id != conversation_id).then(|| conversation_id.to_owned());
        surface
    }

    /// Add one durable inline human-action row to the surface a person is
    /// watching. Payloads carry routing identifiers only, never secret values.
    pub(crate) fn push_human_action(
        &mut self,
        kind: &str,
        title: &str,
        body: &str,
        conversation_id: &str,
        task_id: &str,
        payload: Value,
    ) -> TranscriptEntry {
        let surface = self.action_surface(conversation_id, task_id);
        let now = now_millis();
        let entry = TranscriptEntry {
            id: format!("human-{}", crate::next_request_id()),
            conversation_id: surface.conversation_id.clone(),
            kind: kind.to_string(),
            text: body.to_string(),
            task_id: task_id.to_string(),
            at: now,
            speaker: surface.agent_id.clone().unwrap_or_default(),
            speaker_name: surface.agent_name.clone().unwrap_or_default(),
            thread_id: surface.thread_id.clone(),
            status: Some("pending".into()),
            title: Some(title.to_string()),
            body: Some(body.to_string()),
            created_at: Some(now),
            turn_id: (!task_id.is_empty()).then(|| task_id.to_string()),
            payload,
            ..Default::default()
        };
        self.push_transcript(entry.clone());
        entry
    }

    /// Resolve every matching inline human-action row. `payload_key` names the
    /// identifier inside `payload` when the row id itself is not the public id.
    pub(crate) fn resolve_human_actions(
        &mut self,
        kind: &str,
        payload_key: &str,
        id: &str,
        status: &str,
    ) -> Vec<TranscriptEntry> {
        let now = now_millis();
        let mut changed = Vec::new();
        for entry in &mut self.transcript {
            if !kind.is_empty() && entry.kind != kind && entry.kind != "human_action" {
                continue;
            }
            let matches = entry.id == id
                || entry
                    .payload
                    .get(payload_key)
                    .and_then(Value::as_str)
                    .is_some_and(|value| value == id);
            if !matches {
                continue;
            }
            entry.status = Some(status.into());
            entry.resolved_at = Some(now);
            changed.push(entry.clone());
        }
        changed
    }

    /// Expire durable inline rows for Core questions/secrets whose displayed
    /// deadline passed while the host was down or the runtime never withdrew
    /// them. Rows without `expiresAtMs` are owned by another lifecycle.
    pub(crate) fn expire_human_action_rows(&mut self) -> bool {
        let now = now_millis();
        let mut changed = false;
        for entry in &mut self.transcript {
            if entry.status.as_deref() != Some("pending")
                || !matches!(entry.kind.as_str(), "question" | "secret" | "approval")
            {
                continue;
            }
            let expires = entry.payload["expiresAtMs"].as_u64().unwrap_or_default();
            if expires == 0 || expires > now {
                continue;
            }
            entry.status = Some("expired".into());
            entry.resolved_at = Some(now);
            changed = true;
        }
        changed
    }

    pub(crate) fn retain_deleted_chat(
        &mut self,
        id: &str,
        records: &[String],
        thread: Option<&str>,
    ) {
        let conversations: Vec<_> = self
            .conversations
            .iter()
            .filter(|record| records.contains(&record.id))
            .cloned()
            .map(|mut record| {
                if thread.is_none() && record.marble_id.is_none() {
                    record.marble_id = self
                        .prism
                        .owner_of(&record.id)
                        .map(|agent| agent.id.clone());
                }
                record
            })
            .collect();
        let keep_thread = |item: &&crate::threads::Thread| {
            thread == Some(item.id.as_str())
                || (thread.is_none() && records.contains(&item.conversation_id))
        };
        let threads: Vec<_> = self.threads.iter().filter(keep_thread).cloned().collect();
        let tasks: Vec<_> = self
            .tasks
            .iter()
            .filter(|task| records.contains(&task.conversation_id))
            .cloned()
            .collect();
        let transcript = self
            .transcript
            .iter()
            .filter(|entry| {
                records.contains(&entry.conversation_id)
                    || thread.is_some_and(|id| entry.thread_id.as_deref() == Some(id))
            })
            .cloned()
            .collect();
        let task_threads = self
            .task_threads
            .iter()
            .filter(|(task, thread)| {
                tasks.iter().any(|item| &item.id == *task)
                    || threads.iter().any(|item| &item.id == *thread)
            })
            .map(|(task, thread)| (task.clone(), thread.clone()))
            .collect();
        let title = threads
            .iter()
            .find(|item| item.id == id)
            .map(|item| &item.title)
            .or_else(|| {
                conversations
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| &item.title)
            })
            .filter(|title| !title.is_empty())
            .cloned()
            .unwrap_or_else(|| "Untitled chat".into());
        let held_turns = self
            .control
            .queue
            .extract_if(.., |entry| match thread {
                Some(id) => entry.everyone_round && entry.thread_id.as_deref() == Some(id),
                None => {
                    !entry.everyone_round
                        && entry
                            .conversation_id
                            .as_ref()
                            .is_some_and(|id| records.contains(id))
                }
            })
            .collect();
        self.deleted_chats.push(DeletedChat {
            id: id.into(),
            title,
            deleted_at: crate::worker::now_millis(),
            conversations,
            threads,
            tasks,
            transcript,
            task_threads,
            held_turns,
        });
    }

    pub(crate) fn restore_deleted_chat(&mut self, id: &str, now: u64) -> bool {
        let Some(index) = self.deleted_chats.iter().position(|item| {
            item.id == id && now < item.deleted_at.saturating_add(CHAT_TRASH_RETENTION_MS)
        }) else {
            return false;
        };
        let item = self.deleted_chats.remove(index);
        self.conversations.extend(item.conversations);
        let thread_ids: Vec<_> = item
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect();
        if item.threads.iter().any(|thread| thread.group.is_some()) {
            self.conversation_mut(crate::threads::GROUP_CONVERSATION);
        }
        self.threads.extend(item.threads);
        self.control.queue.extend(item.held_turns);
        self.tasks.extend(item.tasks);
        self.transcript.extend(item.transcript);
        self.transcript.sort_by_key(|entry| entry.at);
        for (task, thread) in item.task_threads {
            self.bind_thread(&task, Some(&thread));
        }
        for thread in thread_ids {
            self.refresh_thread(&thread);
        }
        true
    }

    pub(crate) fn chat_in_trash(&self, id: &str) -> bool {
        self.deleted_chats
            .iter()
            .any(|item| item.id == id || item.conversations.iter().any(|record| record.id == id))
    }

    pub fn expire_deleted_chats(&mut self, now: u64) -> bool {
        let count = self.deleted_chats.len();
        self.deleted_chats.retain(|item| {
            if now < item.deleted_at.saturating_add(CHAT_TRASH_RETENTION_MS) {
                return true;
            }
            self.pending_everyone_cleanup.extend(
                item.conversations
                    .iter()
                    .filter(|record| record.private_storage)
                    .map(|record| record.id.clone()),
            );
            self.pending_everyone_cleanup.extend(
                item.threads
                    .iter()
                    .filter(|thread| thread.group.is_some())
                    .map(|thread| thread.id.clone()),
            );
            false
        });
        self.deleted_chats.len() != count
    }
    pub fn record_failure(&mut self, conversation_id: &str, task_id: &str, error: &str) {
        let failure = crate::failure::FailureInfo::of(error);
        tracing::error!(
            conversation_id = %conversation_id,
            task_id = %task_id,
            category = %failure.category,
            detail = %crate::failure::log_detail(error),
            "marble turn failed"
        );
        self.push_transcript(TranscriptEntry {
            conversation_id: conversation_id.into(),
            task_id: task_id.into(),
            kind: "failure".into(),
            text: crate::failure::MESSAGE.into(),
            failure: Some(failure),
            at: crate::worker::now_millis(),
            ..Default::default()
        });
    }
    pub fn agent_tasks(&self, id: &str) -> Vec<&TaskRecord> {
        self.tasks
            .iter()
            .filter(|task| {
                let named = self.prism.marbles.iter().find(|m| {
                    !m.conversation_id.is_empty() && m.conversation_id == task.conversation_id
                });
                let owner = if !task.marble_id.is_empty() {
                    task.marble_id.as_str()
                } else if let Some(marble) = named {
                    marble.id.as_str()
                } else if task.owner == "prism" {
                    ""
                } else {
                    "marble"
                };
                task.status == "running" && owner == id
            })
            .collect()
    }

    pub fn prism_document(&self) -> Value {
        let mut document = self.prism.document();
        if let Some(marbles) = document["marbles"].as_array_mut() {
            for marble in marbles.iter_mut() {
                let tasks = self.agent_tasks(marble["id"].as_str().unwrap_or_default());
                marble["isWorking"] = serde_json::json!(!tasks.is_empty());
                marble["activeTaskIds"] =
                    serde_json::json!(tasks.iter().map(|t| &t.id).collect::<Vec<_>>());
                marble["taskId"] =
                    serde_json::json!(tasks.last().map(|t| t.id.as_str()).unwrap_or_default());
                if !tasks.is_empty() {
                    marble["state"] = serde_json::json!("working");
                } else if marble["state"] == "working" {
                    marble["state"] = serde_json::json!("idle");
                }
            }
            let working = marbles.iter().filter(|m| m["isWorking"] == true).count();
            document["working"] = serde_json::json!(working);
        }
        document
    }

    /// Encode state into the JSON shape served to and accepted from the UI.
    pub fn encode(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Decode state from the JSON shape served to and accepted from the UI.
    pub fn decode(value: &Value) -> Result<Self, MarbleError> {
        serde_json::from_value(value.clone())
            .map_err(|error| MarbleError::Protocol(format!("invalid product state: {error}")))
    }

    /// Advance the document revision after a mutation.
    pub fn bump(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// Find or create the conversation record for `id`.
    /// Force every chat owned by one Marble to open a fresh engine session on
    /// its next turn. Transcript rows and checkpoints stay visible, but the
    /// old runtime identity cannot keep serving stale model or persona state.
    pub fn restart_marble_sessions(&mut self, marble_id: &str) -> usize {
        let mut restarted = 0;
        // Borrowing the transcript while mutating conversations needs the vec
        // owned for the loop's duration; it goes back untouched afterwards.
        let transcripts = std::mem::take(&mut self.transcript);
        for record in &mut self.conversations {
            let owned = if marble_id == "marble" {
                record.marble_id.as_deref().unwrap_or("marble") == "marble"
            } else {
                record.marble_id.as_deref() == Some(marble_id)
            };
            if owned && !record.engine_conversation_id.is_empty() {
                record.engine_conversation_id.clear();
                record.needs_engine_session = true;
                record.retry_task_id.clear();
                record.checkpoints.clear();
                record.checkpoint_engines.clear();
                // A restart must not amnesia the chat: the fresh engine opens
                // with the same seeded history a rewind would carry, so the
                // marble continues the conversation instead of starting blank.
                let entries: Vec<TranscriptEntry> = transcripts
                    .iter()
                    .filter(|entry| entry.conversation_id == record.id)
                    .cloned()
                    .collect();
                let context = in_context(&entries, &record.rewinds);
                let summary = if record.compaction_summary.trim().is_empty() {
                    None
                } else {
                    Some(record.compaction_summary.as_str())
                };
                record.seed_context = format_seed_context(&context, summary);
                restarted += 1;
            }
        }
        self.transcript = transcripts;
        if restarted > 0 {
            self.bump();
        }
        restarted
    }

    /// Remember one runtime-reported process completion for its owning lane.
    pub fn note_job_completion(
        &mut self,
        engine_conversation_id: &str,
        prompt: &str,
        job_ids: &[String],
    ) -> bool {
        let prompt = prompt.trim();
        if engine_conversation_id.trim().is_empty() || prompt.is_empty() {
            return false;
        }
        let Some(record) = self.conversations.iter().find(|record| {
            record.engine_conversation_id == engine_conversation_id
                || record.id == engine_conversation_id
        }) else {
            return false;
        };
        let conversation_id = record.id.clone();
        let marble_id = record.marble_id.clone();
        // The job identities are part of the dedupe key: two batches running
        // the same command are different completions, while one batch's frame
        // observed twice — once idle, once inside the follow-up's pump — is not.
        let mut key = format!("{engine_conversation_id}\0{prompt}");
        let mut ids: Vec<&str> = job_ids.iter().map(String::as_str).collect();
        ids.sort_unstable();
        for id in ids {
            key.push('\0');
            key.push_str(id);
        }
        let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
        let id = digest.as_ref()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let id = format!("job-completion-{id}");
        if self.job_completions.iter().any(|notice| notice.id == id) {
            return false;
        }
        self.job_completions.push(JobCompletionNotice {
            id,
            conversation_id,
            engine_conversation_id: engine_conversation_id.to_string(),
            prompt: prompt.to_string(),
            marble_id,
            created_at: now_millis(),
            claimed: false,
        });
        // Prune claimed notices for size only: an unclaimed one is a follow-up
        // nobody has started yet, and dropping it would lose the job's resume.
        const RETAINED_COMPLETIONS: usize = 64;
        while self.job_completions.len() > RETAINED_COMPLETIONS
            && let Some(oldest) = self
                .job_completions
                .iter()
                .position(|notice| notice.claimed)
        {
            self.job_completions.remove(oldest);
        }
        self.bump();
        true
    }

    /// Claim the oldest completion whose conversation belongs to this lane.
    pub fn take_job_completion(&mut self, lane: u8) -> Option<JobCompletionNotice> {
        let index = self.job_completions.iter().position(|notice| {
            !notice.claimed
                && self
                    .conversations
                    .iter()
                    .find(|record| record.id == notice.conversation_id)
                    .is_some_and(|record| record.lane == lane)
        })?;
        self.job_completions[index].claimed = true;
        let notice = self.job_completions[index].clone();
        // The notice stays in the list after it is claimed: the completion
        // frame is still sitting in the lane's buffer, and the follow-up's
        // pump observes it a second time. A removed notice would dedupe
        // nothing and the same job would start a second follow-up. Claimed
        // notices never fire again, so they only need pruning for size.
        const RETAINED_COMPLETIONS: usize = 64;
        while self.job_completions.len() > RETAINED_COMPLETIONS
            && let Some(oldest) = self
                .job_completions
                .iter()
                .position(|notice| notice.claimed)
        {
            self.job_completions.remove(oldest);
        }
        self.bump();
        Some(notice)
    }

    pub fn conversation_mut(&mut self, id: &str) -> &mut ConversationRecord {
        if let Some(index) = self
            .conversations
            .iter()
            .position(|conversation| conversation.id == id)
        {
            return &mut self.conversations[index];
        }
        self.conversations.push(ConversationRecord {
            id: id.to_string(),
            group_id: (id == crate::everyone::EVERYONE_CONVERSATION)
                .then(|| "everyone".to_string()),
            group_name: (id == crate::everyone::EVERYONE_CONVERSATION)
                .then(|| "Everyone".to_string()),
            chat_model: Some(self.model.trim().to_owned()),
            lane: ConversationRecord::UNASSIGNED_LANE,
            ..ConversationRecord::default()
        });
        self.conversations
            .last_mut()
            .expect("conversation record was just pushed")
    }

    /// Replace the record for one task id.
    pub fn upsert_task(&mut self, task: TaskRecord) {
        let task_id = task.id.clone();
        let status = task.status.clone();
        let previous_status = self
            .tasks
            .iter()
            .find(|existing| existing.id == task.id)
            .map(|existing| existing.status.clone());
        self.tasks.retain(|existing| existing.id != task.id);
        self.tasks.push(task);
        self.sync_task_details(&task_id);
        let outcome_missing = !self
            .learning
            .outcomes
            .iter()
            .any(|outcome| outcome.task_id == task_id);
        if settled(&status)
            && (previous_status.as_deref() != Some(status.as_str()) || outcome_missing)
        {
            self.refresh_task_outcome(&task_id);
        }
    }

    /// Update one task's status; returns whether the task was known.
    pub fn set_task_status(&mut self, task_id: &str, status: &str) -> bool {
        let Some(index) = self.tasks.iter().position(|task| task.id == task_id) else {
            return false;
        };
        let previous_status = self.tasks[index].status.clone();
        self.tasks[index].status = status.to_string();
        self.sync_task_details(task_id);
        let outcome_missing = !self
            .learning
            .outcomes
            .iter()
            .any(|outcome| outcome.task_id == task_id);
        if settled(status) && (previous_status != status || outcome_missing) {
            self.refresh_task_outcome(task_id);
        }
        true
    }

    /// Backfill outcomes for durable tasks settled before the learning store
    /// existed. The backfill uses only retained task/usage/control metadata.
    pub fn migrate_task_outcomes(&mut self) -> usize {
        let missing = self
            .tasks
            .iter()
            .filter(|task| {
                settled(&task.status)
                    && !self
                        .learning
                        .outcomes
                        .iter()
                        .any(|outcome| outcome.task_id == task.id)
            })
            .map(|task| task.id.clone())
            .collect::<Vec<_>>();
        let mut migrated = 0;
        for task_id in missing {
            if self.refresh_task_outcome(&task_id) {
                migrated += 1;
            }
        }
        migrated
    }

    /// Write the contract outcome for one settled task from durable data already
    /// owned by the host. The record is derived metadata: it carries no prompt
    /// text, approval input, or connector payload.
    pub(crate) fn refresh_task_outcome(&mut self, task_id: &str) -> bool {
        self.sync_task_details(task_id);
        let now = now_millis();
        let outcome = {
            let Some(task) = self.tasks.iter().find(|task| task.id == task_id) else {
                return false;
            };
            let result = match task.status.as_str() {
                "completed" | "succeeded" => "success",
                "cancelled" => "abandoned",
                "failed" | "interrupted" => "failed",
                _ => return false,
            };
            let details = self
                .task_details
                .iter()
                .find(|details| details.task_id == task_id);
            let started_at = details
                .map(|details| details.created_at)
                .filter(|created_at| *created_at != 0)
                .unwrap_or(task.at);
            let finished_at = details
                .map(|details| details.finished_at)
                .filter(|finished_at| *finished_at != 0)
                .unwrap_or(now);
            let retries = details.map(|details| details.retries).unwrap_or(0);
            let redo_requested = details
                .map(|details| {
                    details
                        .controls
                        .iter()
                        .any(|control| control["action"].as_str() == Some("retry"))
                })
                .unwrap_or(false);
            let durable_denials = details.map(|details| details.approvals_denied).unwrap_or(0);
            let ledger_denials = self
                .control
                .ledger
                .iter()
                .filter(|entry| entry.task_id == task_id && entry.decision == "denied")
                .count() as u64;
            let approvals_denied = durable_denials.max(ledger_denials);
            let tokens = self
                .task_usage
                .get(task_id)
                .map(|usage| usage.total_tokens())
                .unwrap_or(0);
            crate::learning::TaskOutcome {
                task_id: task.id.clone(),
                marble: if task.marble_id.is_empty() {
                    "marble".into()
                } else {
                    task.marble_id.clone()
                },
                skill_id: None,
                result: result.into(),
                signals: crate::learning::TaskOutcomeSignals {
                    // The owner's decayed frustration at the moment the task
                    // settles is the affect signal outcomes carry (C3). Positive
                    // feedback pulls the mood — and so the signal — toward zero,
                    // which is exactly the success evidence the brief records.
                    owner_frustration: self.mood.frustration_now(now),
                    redo_requested,
                    approvals_denied,
                    retries,
                    duration_ms: finished_at.saturating_sub(started_at),
                    tokens,
                },
                created_at: finished_at,
            }
        };
        self.learning.record_outcome(outcome)
    }

    /// Count one automatic in-turn retry as durable task metadata.
    pub(crate) fn note_task_retry(&mut self, task_id: &str) {
        if task_id.is_empty() || !self.tasks.iter().any(|task| task.id == task_id) {
            return;
        }
        self.sync_task_details(task_id);
        if let Some(details) = self
            .task_details
            .iter_mut()
            .find(|details| details.task_id == task_id)
        {
            details.retries = details.retries.saturating_add(1);
            details.updated_at = now_millis();
        }
        if self
            .tasks
            .iter()
            .any(|task| task.id == task_id && settled(&task.status))
        {
            self.refresh_task_outcome(task_id);
        }
    }

    /// Count one permission denial against its task before the bounded ledger
    /// can rotate the evidence away.
    pub(crate) fn note_approval_denied(&mut self, task_id: &str) {
        if task_id.is_empty() || !self.tasks.iter().any(|task| task.id == task_id) {
            return;
        }
        self.sync_task_details(task_id);
        if let Some(details) = self
            .task_details
            .iter_mut()
            .find(|details| details.task_id == task_id)
        {
            details.approvals_denied = details.approvals_denied.saturating_add(1);
            details.updated_at = now_millis();
        }
        if self
            .tasks
            .iter()
            .any(|task| task.id == task_id && settled(&task.status))
        {
            self.refresh_task_outcome(task_id);
        }
    }

    /// Record one steer/stop/retry operation durably without persisting its text.
    pub fn record_task_control(&mut self, task_id: &str, action: &str, text: &str) {
        self.sync_task_details(task_id);
        let now = now_millis();
        let mut recorded = false;
        if let Some(details) = self
            .task_details
            .iter_mut()
            .find(|details| details.task_id == task_id)
        {
            details.controls.push(json!({
                "id": format!("control-{now:x}-{}", details.controls.len()),
                "action": action,
                "at": now,
                "messageBytes": text.len(),
            }));
            details.updated_at = now;
            recorded = true;
        }
        if recorded
            && action == "retry"
            && self
                .tasks
                .iter()
                .any(|task| task.id == task_id && settled(&task.status))
        {
            self.refresh_task_outcome(task_id);
        }
    }

    /// Keep rich object timestamps and defaults aligned with the live ledger.
    pub fn sync_task_details(&mut self, task_id: &str) {
        let Some(task) = self.tasks.iter().find(|task| task.id == task_id).cloned() else {
            return;
        };
        let now = now_millis();
        let index = self
            .task_details
            .iter()
            .position(|details| details.task_id == task_id);
        let mut details = index
            .map(|index| self.task_details[index].clone())
            .unwrap_or_else(|| TaskDetails {
                task_id: task.id.clone(),
                owner_marble_id: task.marble_id.clone(),
                worker_id: if task.marble_id.is_empty() {
                    String::new()
                } else {
                    format!("worker-{}", task.marble_id)
                },
                kind: if task.routine_id.is_empty() {
                    if task.marble_id.is_empty() {
                        "turn"
                    } else {
                        "marble"
                    }
                    .into()
                } else {
                    "routine".into()
                },
                title: task.prompt.chars().take(80).collect(),
                created_at: task.at,
                ..Default::default()
            });
        if details.title.is_empty() {
            details.title = task.prompt.chars().take(80).collect();
        }
        if details.owner_marble_id.is_empty() {
            details.owner_marble_id = task.marble_id.clone();
        }
        if details.worker_id.is_empty() && !task.marble_id.is_empty() {
            details.worker_id = format!("worker-{}", task.marble_id);
        }
        details.updated_at = now;
        if task.status == "running" && details.started_at == 0 {
            details.started_at = now;
        }
        if matches!(
            task.status.as_str(),
            "completed" | "cancelled" | "failed" | "interrupted"
        ) && details.finished_at == 0
        {
            details.finished_at = now;
        }
        if !matches!(task.status.as_str(), "failed" | "cancelled" | "interrupted") {
            details.error.clear();
        }
        if let Some(index) = index {
            self.task_details[index] = details;
        } else {
            self.task_details.push(details);
        }
        if !self
            .team_boards
            .iter()
            .any(|board| board.task_id == task_id)
        {
            self.team_boards
                .push(crate::team::TeamBoard::new(task_id, now));
        }
    }

    /// Backfill the additive coordination boards introduced after some durable
    /// tasks already existed. Loading is the migration point because the board
    /// is part of the task's durable product object, not a server cache.
    pub fn ensure_team_boards(&mut self) -> bool {
        let now = crate::worker::now_millis();
        let task_ids = self
            .tasks
            .iter()
            .map(|task| task.id.clone())
            .collect::<Vec<_>>();
        let known = task_ids
            .iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        let before = self.team_boards.len();
        self.team_boards
            .retain(|board| known.contains(board.task_id.as_str()));
        let mut changed = before != self.team_boards.len();
        for task_id in task_ids {
            if !self
                .team_boards
                .iter()
                .any(|board| board.task_id == task_id)
            {
                self.team_boards
                    .push(crate::team::TeamBoard::new(&task_id, now));
                changed = true;
            }
        }
        changed
    }

    /// Contract-shaped task document with the rich board metadata overlaid.
    pub fn task_document(&self, task: &TaskRecord) -> Value {
        let mut document = serde_json::to_value(task).unwrap_or_else(|_| json!({}));
        let Some(object) = document.as_object_mut() else {
            return document;
        };
        match object.get("status").and_then(Value::as_str) {
            Some("completed") => {
                object.insert("status".into(), json!("succeeded"));
            }
            // `interrupted` is the host-crash ledger state; the API contract
            // exposes it as the failed outcome it is.
            Some("interrupted") => {
                object.insert("status".into(), json!("failed"));
            }
            _ => {}
        }
        let details = self
            .task_details
            .iter()
            .find(|details| details.task_id == task.id);
        let internal_kind = details
            .map(|d| d.kind.as_str())
            .filter(|kind| !kind.is_empty())
            .unwrap_or(if task.routine_id.is_empty() {
                if task.marble_id.is_empty() {
                    "turn"
                } else {
                    "marble"
                }
            } else {
                "routine"
            });
        let contract_kind = match internal_kind {
            "pebble" => "subagent",
            "board" if task.owner == "delegate" => "delegation",
            "board" => "turn",
            "marble" => "turn",
            other => other,
        };
        object.insert("kind".into(), json!(contract_kind));
        object.insert(
            "title".into(),
            json!(
                details
                    .map(|d| d.title.as_str())
                    .filter(|title| !title.is_empty())
                    .unwrap_or(task.prompt.as_str())
                    .chars()
                    .take(80)
                    .collect::<String>()
            ),
        );
        object.insert(
            "createdAt".into(),
            json!(details.map_or(task.at, |d| d.created_at)),
        );
        object.insert(
            "updatedAt".into(),
            json!(details.map_or(task.at, |d| if d.updated_at == 0 {
                task.at
            } else {
                d.updated_at
            })),
        );
        object.insert(
            "startedAt".into(),
            json!(details.map_or(0, |d| d.started_at)),
        );
        object.insert(
            "finishedAt".into(),
            json!(details.map_or(0, |d| d.finished_at)),
        );
        let owner_marble_id = details
            .map(|details| details.owner_marble_id.as_str())
            .filter(|owner| !owner.is_empty())
            .or(if task.marble_id.is_empty() {
                None
            } else {
                Some(task.marble_id.as_str())
            })
            .unwrap_or("marble");
        object.insert("ownerMarbleId".into(), json!(owner_marble_id));
        let worker_id = details
            .map(|details| details.worker_id.as_str())
            .filter(|worker| !worker.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("worker-{owner_marble_id}"));
        object.insert("workerId".into(), json!(worker_id));
        object.insert(
            "parentId".into(),
            details
                .filter(|details| !details.parent_id.is_empty())
                .map(|details| json!(details.parent_id))
                .unwrap_or(Value::Null),
        );
        if let Some(details) = details {
            if !details.progress.is_null() {
                object.insert("progress".into(), details.progress.clone());
            } else {
                object.insert(
                    "progress".into(),
                    json!({"completed":0,"total":1,"message":""}),
                );
            }
            object.insert("items".into(), json!(details.items));
            if !details.controls.is_empty() {
                object.insert("controls".into(), json!(details.controls));
            }
            object.insert("error".into(), json!(details.error));
        } else {
            object.insert(
                "progress".into(),
                json!({"completed":0,"total":1,"message":""}),
            );
            object.insert("items".into(), json!(Vec::<Value>::new()));
            object.insert("error".into(), json!(""));
        }
        if let Some(usage) = self.task_usage.get(&task.id) {
            object.insert("usage".into(), crate::usage::usage_amount(usage));
        }
        document
    }

    /// Contract-shaped worker document. Durable pebble workers keep their
    /// assigned tasks after they finish; derived marble workers expose only
    /// work currently assigned to the lane.
    pub fn worker_document(
        &self,
        marble_id: &str,
        kind: &str,
        created_at: u64,
        external: Option<&WorkerRecord>,
    ) -> Value {
        let active_tasks = self
            .tasks
            .iter()
            .filter(|task| {
                let owned = if let Some(worker) = external {
                    worker.task_ids.contains(&task.id)
                } else if marble_id == "marble" {
                    task.marble_id.is_empty() && task.owner == "agent"
                } else {
                    task.marble_id == marble_id
                };
                owned && matches!(task.status.as_str(), "queued" | "running")
            })
            .map(|task| (task.id.clone(), task.status.clone(), task.at))
            .collect::<Vec<_>>();
        let running = active_tasks
            .iter()
            .any(|(_, status, _)| status == "running");
        let queued = active_tasks.iter().any(|(_, status, _)| status == "queued");
        let marble_state = if marble_id == "marble" {
            ""
        } else {
            self.prism
                .get(marble_id)
                .map(|marble| marble.state.as_str())
                .unwrap_or("")
        };
        let derived_status = if running {
            "running"
        } else if queued || marble_state == "blocked" {
            "waiting"
        } else {
            external.map_or("idle", |worker| worker.status.as_str())
        };
        let updated = active_tasks
            .iter()
            .map(|(_, _, at)| *at)
            .max()
            .unwrap_or(created_at);
        let task_ids = external.map_or_else(
            || {
                active_tasks
                    .iter()
                    .map(|(id, _, _)| id.clone())
                    .collect::<Vec<_>>()
            },
            |worker| worker.task_ids.clone(),
        );
        json!({
            "id": external.map_or_else(|| format!("worker-{marble_id}"), |worker| worker.id.clone()),
            "marbleId": marble_id,
            "kind": match external.map_or(kind, |worker| worker.kind.as_str()) {
                "marble" if marble_id == "lead" || marble_id == "marble" => "lead",
                "marble" => "delegate",
                other => other,
            },
            "status": external.map_or(derived_status, |worker| {
                if running || queued { derived_status } else { worker.status.as_str() }
            }),
            "taskIds": task_ids,
            "createdAt": external.map_or(created_at, |worker| worker.created_at),
            "updatedAt": if updated == 0 { now_millis() } else { updated },
            "lastError": external.map_or("", |worker| worker.last_error.as_str()),
        })
    }

    /// All lane workers plus every durable child worker Core has reported.
    pub fn worker_documents(&self) -> Vec<Value> {
        let mut workers = vec![self.worker_document("marble", "marble", 0, None)];
        for marble in &self.prism.marbles {
            let external = self.workers.iter().find(|worker| {
                worker.marble_id == marble.id
                    && (worker.id == format!("worker-{}", marble.id) || worker.kind == "marble")
            });
            workers.push(self.worker_document(&marble.id, "marble", marble.last_at, external));
        }
        for worker in &self.workers {
            if workers
                .iter()
                .all(|existing| existing["id"].as_str() != Some(worker.id.as_str()))
            {
                workers.push(self.worker_document(
                    &worker.marble_id,
                    &worker.kind,
                    worker.created_at,
                    Some(worker),
                ));
            }
        }
        workers
    }

    /// Rename one conversation; returns whether it existed.
    pub fn rename_conversation(&mut self, id: &str, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        let updated = now_millis();
        let Some(conversation) = self
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == id)
        else {
            return false;
        };
        conversation.title = title.chars().take(120).collect();
        conversation.updated_at = updated;
        true
    }

    /// Remove one conversation and its settled history.
    ///
    /// A conversation with a queued or running turn is not removed: deleting
    /// the record would orphan work that is still using it. Stop or settle that
    /// turn first.
    pub fn delete_conversation(&mut self, id: &str) -> Result<(), String> {
        self.check_conversation_deletion(id)?;
        self.conversations
            .retain(|conversation| conversation.id != id);
        for marble in &mut self.prism.marbles {
            if marble.conversation_id == id {
                marble.conversation_id.clear();
            }
        }
        self.remove_conversation_history(id);
        Ok(())
    }

    pub(crate) fn check_conversation_deletion(&self, id: &str) -> Result<(), String> {
        if !self
            .conversations
            .iter()
            .any(|conversation| conversation.id == id)
        {
            return Err("unknown conversation".into());
        }
        if self
            .tasks
            .iter()
            .any(|task| task.conversation_id == id && !settled(&task.status))
        {
            return Err("a turn is still running in this conversation".into());
        }
        Ok(())
    }

    pub(crate) fn conversation_agent(&self, id: &str) -> Option<&crate::prism::PrismMarble> {
        let assigned = self
            .conversations
            .iter()
            .find(|record| record.id == id)
            .and_then(|record| record.marble_id.as_deref());
        match assigned {
            Some(agent) => self.prism.get(agent),
            None => self.prism.owner_of(id),
        }
    }

    fn remove_conversation_history(&mut self, id: &str) {
        // Everyone entries quoting one of this conversation's turns — the
        // mirrored reply, any handoff lines, and the person's line that
        // triggered them (stamped with the task id once the turn starts) —
        // go with the chat, or the shared plane keeps quoting a deleted turn.
        let dropped: std::collections::HashSet<String> = self
            .tasks
            .iter()
            .filter(|task| task.conversation_id == id)
            .map(|task| task.id.clone())
            .collect();
        self.tasks.retain(|task| task.conversation_id != id);
        self.transcript.retain(|entry| {
            entry.conversation_id != id
                && (entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION
                    || !dropped.contains(&entry.task_id))
        });
        self.control
            .queue
            .retain(|entry| entry.conversation_id.as_deref() != Some(id));
        self.prune_threads();
    }

    /// Tasks recorded against a conversation that no longer exists. A deleted
    /// conversation takes its own tasks with it, but older documents, quirk
    /// restores, and test pollution leave orphans behind — rows that render as
    /// "recent turns" for a chat nobody can open. Dropping them on load keeps
    /// the document self-consistent.
    pub fn prune_orphaned_tasks(&mut self) -> usize {
        if self.threads.iter().any(|thread| thread.group.is_some()) {
            self.conversation_mut(crate::threads::GROUP_CONVERSATION);
        }
        let known: std::collections::HashSet<&str> = self
            .conversations
            .iter()
            .map(|conversation| conversation.id.as_str())
            .collect();
        let mut dropped = self.tasks.len();
        // A queued placeholder legitimately has no conversation yet — the
        // engine names the chat only when the turn starts, so keep it.
        self.tasks.retain(|task| {
            task.status == "queued" || known.contains(task.conversation_id.as_str())
        });
        dropped -= self.tasks.len();
        let surviving: std::collections::HashSet<&str> =
            self.tasks.iter().map(|task| task.id.as_str()).collect();
        self.team_boards
            .retain(|board| surviving.contains(board.task_id.as_str()));
        // Transcript rows for a chat that is gone render nowhere; notes left
        // by an older recovery carried no conversation at all.
        let before = self.transcript.len();
        self.transcript
            .retain(|entry| known.contains(entry.conversation_id.as_str()));
        dropped + before - self.transcript.len()
    }

    /// Everyone entries quoting a task that no longer exists.
    ///
    /// A mirrored reply (or the person's stamped line that triggered it)
    /// references its turn by task id; when the chat behind that turn is
    /// deleted out from under the shared plane — an older document, a
    /// quirk restore, or direct state edits — the entries would keep
    /// quoting a turn nobody can open. Unstamped lines (a busy note, or a
    /// message whose turn never started) carry no task id and stay.
    pub fn prune_everyone_entries(&mut self) -> usize {
        let tasks: std::collections::HashSet<&str> =
            self.tasks.iter().map(|task| task.id.as_str()).collect();
        let before = self.transcript.len();
        self.transcript.retain(|entry| {
            entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION
                || entry.task_id.is_empty()
                || tasks.contains(entry.task_id.as_str())
                || (entry.kind == "pending" && self.everyone_pending.contains_key(&entry.task_id))
        });
        before - self.transcript.len()
    }

    /// Pending rows are only ever resolved by a running turn, and a restart
    /// kills every execution. Any pending row still in the transcript at
    /// startup is therefore orphaned: left as-is it reads as work in progress
    /// forever and the chat looks dead. Each one becomes an honest
    /// interruption note, and the Everyone mirror bookkeeping is cleared with
    /// it — the person can re-ask instead of waiting on nothing.
    pub fn reconcile_orphaned_pending(&mut self, now: u64) -> usize {
        let _ = now;
        // A row whose turn still waits in the persistent admission queue is not
        // orphaned at all: the turn runs on resume and its mirror marker must
        // survive, or the answer is dropped when it settles.
        let waiting: std::collections::HashSet<String> = self
            .control
            .queue
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        let mut orphans = 0usize;
        let mut kept: std::collections::HashSet<String> = std::collections::HashSet::new();
        for entry in &mut self.transcript {
            if entry.kind != "pending" {
                continue;
            }
            if waiting.contains(&entry.task_id) {
                kept.insert(entry.task_id.clone());
                continue;
            }
            orphans += 1;
            entry.kind = "system".into();
            entry.text = "The host restarted while this was being answered, so the wait ended \
                          without one. Send the message again or use retry to continue."
                .into();
        }
        if !self.everyone_pending.is_empty() {
            self.everyone_pending
                .retain(|key, _| waiting.contains(key) || kept.contains(key));
        }
        orphans
    }

    /// Empty the shared Everyone timeline. The conversation record stays —
    /// the plane itself is a fixture; only what was said in it goes.
    pub fn clear_everyone(&mut self) -> usize {
        let before = self.transcript.len();
        self.transcript
            .retain(|entry| entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION);
        self.everyone_pending.clear();
        self.everyone_orders.clear();
        self.everyone_ready.clear();
        self.threads
            .retain(|thread| thread.conversation_id != crate::everyone::EVERYONE_CONVERSATION);
        self.prune_threads();
        before - self.transcript.len()
    }

    /// Newest transcript entries whose text contains `query`.
    pub fn search_transcript(&self, query: &str, limit: usize) -> Vec<&TranscriptEntry> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<&TranscriptEntry> = self
            .transcript
            .iter()
            .filter(|entry| entry.text.to_ascii_lowercase().contains(&needle))
            .collect();
        hits.sort_by_key(|entry| std::cmp::Reverse(entry.at));
        hits.truncate(limit.clamp(1, 100));
        hits
    }

    /// Note that the engine started one of its own tools.
    pub fn note_engine_tool(&mut self, name: &str) {
        let now = now_millis();
        if let Some(tool) = self.engine_tools.iter_mut().find(|tool| tool.name == name) {
            tool.runs = tool.runs.saturating_add(1);
            tool.last_at = now;
            return;
        }
        if self.engine_tools.len() >= ENGINE_TOOL_LIMIT {
            // Drop the least recently used name instead of refusing to learn a
            // new one, so a long session still reports what is being used now.
            if let Some(index) = self
                .engine_tools
                .iter()
                .enumerate()
                .min_by_key(|(_, tool)| tool.last_at)
                .map(|(index, _)| index)
            {
                self.engine_tools.remove(index);
            }
        }
        self.engine_tools.push(ObservedTool {
            name: name.to_string(),
            runs: 1,
            errors: 0,
            last_at: now,
        });
    }

    /// Note that an engine tool reported an error.
    pub fn note_engine_tool_error(&mut self, name: &str) {
        if let Some(tool) = self.engine_tools.iter_mut().find(|tool| tool.name == name) {
            tool.errors = tool.errors.saturating_add(1);
            tool.last_at = now_millis();
        }
    }

    pub(crate) fn settle_knowledge(
        &mut self,
        reply: &crate::MarbleReply,
        owner: &str,
        prompt: &str,
    ) {
        let Some(action) = reply.knowledge_action.clone().filter(|_| !reply.cancelled) else {
            return;
        };
        let recipient = self.teaching_recipient(owner, prompt);
        let entry_id = self
            .transcript
            .iter()
            .rev()
            .find(|entry| entry.task_id == reply.task_id && entry.kind == "assistant")
            .map(|entry| entry.id.clone());
        let prior_consents: Vec<String> = self
            .memory
            .consent_requests
            .iter()
            .map(|request| request.id.clone())
            .collect();
        let prior_pruning: Vec<String> = self
            .memory
            .pruning_proposals
            .iter()
            .map(|proposal| proposal.id.clone())
            .collect();
        self.memory.apply_agent_action(
            action,
            crate::memory::KnowledgeTurn {
                owner,
                conversation: &reply.conversation_id,
                thread: self.task_threads.get(&reply.task_id).map(String::as_str),
                task_id: &reply.task_id,
                source_entry_id: entry_id,
                recipient: recipient.as_deref(),
            },
        );
        let consents: Vec<crate::memory::MemoryConsent> = self
            .memory
            .consent_requests
            .iter()
            .filter(|request| !prior_consents.contains(&request.id))
            .cloned()
            .collect();
        let pruning: Vec<crate::memory::PruningProposal> = self
            .memory
            .pruning_proposals
            .iter()
            .filter(|proposal| !prior_pruning.contains(&proposal.id))
            .cloned()
            .collect();
        let mut created = false;
        for request in consents {
            self.push_memory_share_action(&request, &reply.conversation_id, &reply.task_id);
            created = true;
        }
        for proposal in pruning {
            self.push_memory_pruning_action(&proposal, &reply.conversation_id, &reply.task_id);
            created = true;
        }
        if created {
            self.bump();
        }
    }

    fn push_memory_share_action(
        &mut self,
        request: &crate::memory::MemoryConsent,
        conversation_id: &str,
        task_id: &str,
    ) {
        self.push_human_action(
            "memoryConsent",
            "Memory permission",
            "Marble is asking permission to use one private memory in this shared thread. Choose the memory to share; nothing is shared automatically.",
            conversation_id,
            task_id,
            json!({
                "memoryConsentId":request.id,
                "consentId":request.id,
                "decision":"shareMemory",
                "owner":request.owner,
                "threadId":request.thread_id,
            }),
        );
    }

    fn push_memory_pruning_action(
        &mut self,
        proposal: &crate::memory::PruningProposal,
        conversation_id: &str,
        task_id: &str,
    ) {
        let count = proposal.item_ids.len();
        self.push_human_action(
            "memoryConsent",
            "Memory cleanup",
            &format!(
                "Marble proposes forgetting {count} saved {}; review the list before anything is deleted.",
                if count == 1 { "item" } else { "items" }
            ),
            conversation_id,
            task_id,
            json!({
                "memoryConsentId":proposal.id,
                "pruningId":proposal.id,
                "decision":"pruneMemory",
                "owner":proposal.owner,
                "itemIds":proposal.item_ids,
            }),
        );
    }

    /// Backfill durable inline rows for memory decisions created before the
    /// rows existed. Rows are keyed by the decision id, never by memory text,
    /// so private facts do not gain another transcript copy.
    pub(crate) fn ensure_memory_human_actions(&mut self) {
        let existing: Vec<String> = self
            .transcript
            .iter()
            .filter(|entry| entry.kind == "memoryConsent")
            .filter_map(|entry| {
                entry
                    .payload
                    .get("memoryConsentId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        entry
                            .payload
                            .get("consentId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .or_else(|| {
                        entry
                            .payload
                            .get("pruningId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            })
            .collect();
        let mut created = false;
        let consents = self.memory.consent_requests.clone();
        for request in consents {
            if existing.iter().any(|id| id == &request.id) {
                continue;
            }
            let Some(conversation) = self
                .tasks
                .iter()
                .find(|task| task.id == request.task_id)
                .map(|task| task.conversation_id.clone())
            else {
                continue;
            };
            self.push_memory_share_action(&request, &conversation, &request.task_id);
            created = true;
        }
        let proposals = self.memory.pruning_proposals.clone();
        for proposal in proposals {
            if existing.iter().any(|id| id == &proposal.id) {
                continue;
            }
            let Some(conversation) = self
                .tasks
                .iter()
                .find(|task| task.id == proposal.task_id)
                .map(|task| task.conversation_id.clone())
            else {
                continue;
            };
            self.push_memory_pruning_action(&proposal, &conversation, &proposal.task_id);
            created = true;
        }
        if created {
            self.bump();
        }
    }

    pub(crate) fn teaching_recipient(&self, owner: &str, prompt: &str) -> Option<String> {
        prompt
            .trim_start()
            .to_lowercase()
            .split_once("teach ")
            .and_then(|(address, request)| {
                let speaker = self
                    .prism
                    .get(owner)
                    .map_or("Marble", |agent| agent.name.as_str());
                let address = address
                    .trim()
                    .trim_start_matches('@')
                    .trim_end_matches(',')
                    .trim();
                if !address.is_empty() && !address.eq_ignore_ascii_case(speaker) {
                    return None;
                }
                let request = request.trim_start().trim_start_matches('@');
                self.prism
                    .marbles
                    .iter()
                    .flat_map(|agent| {
                        [
                            (agent.name.to_lowercase(), agent.id.as_str()),
                            (agent.id.clone(), agent.id.as_str()),
                        ]
                    })
                    .chain(std::iter::once(("marble".to_owned(), "marble")))
                    .filter(|(name, _)| {
                        request
                            .strip_prefix(name)
                            .and_then(|tail| tail.strip_prefix(char::is_whitespace))
                            .is_some_and(|tail| {
                                let tail = tail.trim_start();
                                tail.starts_with("how ") || tail.starts_with("to ")
                            })
                    })
                    .max_by_key(|(name, _)| name.len())
                    .map(|(_, id)| id.to_owned())
            })
            .filter(|recipient| recipient != owner)
    }

    /// Append one transcript entry.
    /// Keep a settled turn's reasoning where it happened: before the tool
    /// rows, asks and replies that came after it, not below them.
    pub fn push_reasoning_in_order(&mut self, entry: TranscriptEntry) {
        let first_later = self.transcript.iter().position(|previous| {
            previous.conversation_id == entry.conversation_id
                && previous.task_id == entry.task_id
                && previous.kind != "user"
        });
        self.push_transcript(entry);
        if let Some(index) = first_later
            && index + 1 < self.transcript.len()
        {
            let entry = self.transcript.pop().expect("just pushed");
            self.transcript.insert(index, entry);
        }
    }

    pub fn push_transcript(&mut self, mut entry: TranscriptEntry) {
        // The transcript is a host surface — it feeds /api/state, the event
        // stream and push copy — so secret values are scrubbed at write. The
        // engine keeps its own unredacted context; what the person and the
        // clients see never carries the exact values or credential shapes.
        entry.text = glass_redaction::redact_text(&entry.text);
        let key = format!("task:{}", entry.task_id);
        let mention_ordered = entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION
            && matches!(entry.kind.as_str(), "assistant" | "failure" | "system")
            && self
                .everyone_orders
                .values()
                .any(|order| order.contains(&key));
        let pending_index = matches!(entry.kind.as_str(), "assistant" | "failure" | "system")
            .then(|| {
                self.transcript.iter().position(|previous| {
                    previous.kind == "pending"
                        && previous.conversation_id == entry.conversation_id
                        && previous.task_id == entry.task_id
                })
            })
            .flatten();
        if mention_ordered {
            // A same-message mention round is the one place Everyone keeps
            // mention order. While a later mention waits its turn, its
            // placeholder must remain visible as the active working row; when
            // the round flushes, recursion removes it and appends the settled
            // reply at the live tail.
            if let Some(index) = pending_index {
                entry.id = self.transcript[index].id.clone();
                entry.thread_id = self.transcript[index].thread_id.clone();
            }
            self.everyone_ready.insert(key, entry);
            self.flush_everyone();
            return;
        }
        let replacing_pending = pending_index.is_some()
            && entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION;
        if let Some(index) = pending_index {
            let previous = if replacing_pending {
                self.transcript[index].clone()
            } else {
                self.transcript.remove(index)
            };
            entry.id = previous.id.clone();
            if replacing_pending {
                entry.at = previous.at;
            }
            entry.thread_id = previous.thread_id.clone();
        }
        if entry.kind == "user"
            && !entry.task_id.is_empty()
            && let Some(previous) = self.transcript.iter().find(|previous| {
                previous.kind == "user"
                    && previous.conversation_id == entry.conversation_id
                    && previous.task_id == entry.task_id
            })
        {
            entry.id = previous.id.clone();
            entry.at = previous.at;
        } else if entry.kind == "user"
            && !entry.task_id.is_empty()
            && entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION
            && entry.conversation_id != crate::threads::GROUP_CONVERSATION
            && !crate::everyone::is_session(&entry.conversation_id)
            && !crate::everyone::is_group_session(&entry.conversation_id)
            && let Some(previous) = self
                .transcript
                .iter()
                .rev()
                .find(|previous| {
                    previous.kind == "user"
                        && previous.conversation_id == entry.conversation_id
                        && previous.thread_id == entry.thread_id
                })
                .cloned()
            && !previous.task_id.is_empty()
            && previous.task_id != entry.task_id
            && {
                // Display text is redacted at write time. Two legitimate
                // prompts that differ only in an ordinary address collapse to
                // the same display text, so retry identity must compare the
                // durable task inputs. Rows from before task prompts existed
                // fall back to the only text they have.
                let input_for = |task_id: &str, display: &str| {
                    self.tasks
                        .iter()
                        .find(|task| task.id == task_id && !task.prompt.trim().is_empty())
                        .map(|task| task.prompt.clone())
                        .unwrap_or_else(|| display.to_string())
                };
                input_for(&previous.task_id, &previous.text).trim()
                    == input_for(&entry.task_id, &entry.text).trim()
            }
            && self.tasks.iter().any(|task| {
                task.id == previous.task_id
                    && matches!(task.status.as_str(), "cancelled" | "failed" | "interrupted")
            })
        {
            entry.id = previous.id.clone();
            entry.at = previous.at;
            if entry.client_message_id.is_none() {
                entry.client_message_id = previous.client_message_id.clone();
            }
            if entry.attachments.is_empty() {
                entry.attachments = previous.attachments.clone();
            }
        }
        if entry.kind == "user"
            && entry.client_message_id.is_none()
            && !entry.task_id.is_empty()
            && let Some(send) = self.client_sends.iter().find(|send| {
                !send.scopes.iter().any(|scope| scope == "everyone")
                    && send
                        .response
                        .as_ref()
                        .is_some_and(|response| response["taskId"] == entry.task_id)
            })
        {
            entry.id = send.message.entry_id.clone();
            entry.client_message_id = Some(send.message.id.clone());
        }
        if entry.id.is_empty() {
            entry.id = format!("entry-{}", crate::next_request_id());
        }
        if entry.kind != "user" && entry.speaker_name.is_empty() {
            entry.speaker_name = self.entry_sender(&entry);
        }
        if entry.thread_id.is_none()
            && let Some(thread) = self.task_threads.get(&entry.task_id).cloned()
        {
            if self.thread_elsewhere(&thread, &entry.conversation_id) {
                entry.routed_thread = Some(thread);
            } else {
                entry.thread_id = Some(thread);
            }
        }
        let thread = entry.thread_id.clone();
        let visible_everyone_reply = (entry.conversation_id
            == crate::everyone::EVERYONE_CONVERSATION
            && matches!(entry.kind.as_str(), "assistant" | "failure" | "system"))
        .then(|| (entry.id.clone(), entry.task_id.clone()));
        if let Some(send) = self
            .client_sends
            .iter_mut()
            .find(|send| send.message.entry_id == entry.id)
            && !entry.conversation_id.is_empty()
            && !send.scopes.contains(&entry.conversation_id)
        {
            send.scopes.push(entry.conversation_id.clone());
        }
        if entry.kind == "user"
            && !entry.task_id.is_empty()
            && let Some(queued) = self.transcript.iter().position(|existing| {
                existing.id == entry.id && existing.kind == "user" && existing.task_id.is_empty()
            })
        {
            // A follow-up recorded while queued moves down to sit directly
            // before its own answer once its turn starts.
            self.transcript.remove(queued);
        }
        if let Some(index) = self
            .transcript
            .iter()
            .position(|existing| existing.id == entry.id)
        {
            self.transcript[index] = entry;
            if replacing_pending {
                let conv = self.transcript[index].conversation_id.clone();
                let task = self.transcript[index].task_id.clone();
                let th = self.transcript[index].thread_id.clone();
                let has_later_assistant = self.transcript[index + 1..].iter().any(|e| {
                    e.conversation_id == conv
                        && e.task_id == task
                        && e.thread_id == th
                        && e.kind == "assistant"
                });
                if !has_later_assistant
                    && let Some(rel) = self.transcript[index + 1..].iter().rposition(|e| {
                        e.conversation_id == conv
                            && e.task_id == task
                            && e.thread_id == th
                            && matches!(e.kind.as_str(), "tool" | "reasoning")
                    })
                {
                    let moved = self.transcript.remove(index);
                    self.transcript.insert(index + rel + 1, moved);
                }
            }
        } else if entry.kind == "tool"
            && entry.conversation_id != crate::everyone::EVERYONE_CONVERSATION
            && !entry.task_id.is_empty()
            && let Some(pending_index) = self.transcript.iter().position(|existing| {
                existing.kind == "pending"
                    && existing.conversation_id == entry.conversation_id
                    && existing.task_id == entry.task_id
                    && existing.thread_id == entry.thread_id
            })
        {
            self.transcript.insert(pending_index, entry);
        } else {
            self.transcript.push(entry);
        }
        if let Some((reply_id, task_id)) = visible_everyone_reply {
            self.pair_everyone_reasoning_with_reply(&reply_id, &task_id);
        }
        if let Some(id) = thread {
            if let Some(thread) = self.threads.iter_mut().find(|t| t.id == id) {
                thread.last_activity_at = thread.last_activity_at.max(now_millis());
            }
            self.refresh_thread(&id);
        }
    }

    fn pair_everyone_reasoning_with_reply(&mut self, reply_id: &str, task_id: &str) {
        if task_id.is_empty() {
            return;
        }
        let mut reasoning = Vec::new();
        let mut index = 0;
        while index < self.transcript.len() {
            if self.transcript[index].conversation_id == crate::everyone::EVERYONE_CONVERSATION
                && self.transcript[index].task_id == task_id
                && self.transcript[index].kind == "reasoning"
            {
                reasoning.push(self.transcript.remove(index));
            } else {
                index += 1;
            }
        }
        if reasoning.is_empty() {
            return;
        }
        if let Some(reply_index) = self
            .transcript
            .iter()
            .position(|entry| entry.id == reply_id)
        {
            for (offset, entry) in reasoning.into_iter().enumerate() {
                self.transcript.insert(reply_index + offset, entry);
            }
        } else {
            self.transcript.extend(reasoning);
        }
    }

    pub(crate) fn flush_everyone(&mut self) {
        let groups: Vec<_> = self.everyone_orders.keys().cloned().collect();
        for group in groups {
            while let Some(key) = self
                .everyone_orders
                .get(&group)
                .and_then(|q| q.front())
                .cloned()
            {
                if let Some(entry) = self.everyone_ready.remove(&key) {
                    self.everyone_orders.get_mut(&group).unwrap().pop_front();
                    self.push_transcript(entry);
                } else if !self.everyone_pending.contains_key(&key) {
                    self.everyone_orders.get_mut(&group).unwrap().pop_front();
                } else {
                    break;
                }
            }
        }
        self.everyone_orders.retain(|_, order| !order.is_empty());
    }

    /// Transcript entries for one conversation, newest last.
    pub fn transcript_for(&self, conversation_id: &str) -> Vec<TranscriptEntry> {
        self.transcript
            .iter()
            .filter(|entry| entry.conversation_id == conversation_id)
            .cloned()
            .collect()
    }

    /// Fold the document back inside its retention bounds.
    ///
    /// An always-on assistant runs for months, and every turn appends to the
    /// transcript, adds a task, and touches a conversation. Without a bound the
    /// durable file grows forever and every state response gets slower. Work
    /// that has not settled is always kept; only finished history is trimmed,
    /// newest first, and the counters stay visible in `/api/state`.
    pub fn prune(&mut self, now: u64) -> PruneSummary {
        let mut summary = PruneSummary::default();

        // Tasks: keep every unfinished task, plus the newest settled ones.
        if self.tasks.len() > TASK_LIMIT {
            let protected = self
                .tasks
                .iter()
                .filter(|task| !settled(&task.status))
                .count();
            let room = TASK_LIMIT.saturating_sub(protected);
            let settled_total = self.tasks.len() - protected;
            let to_drop = settled_total.saturating_sub(room);
            if to_drop > 0 {
                let mut order: Vec<usize> = self
                    .tasks
                    .iter()
                    .enumerate()
                    .filter(|(_, task)| settled(&task.status))
                    .map(|(index, _)| index)
                    .collect();
                order.sort_by_key(|index| self.tasks[*index].at);
                let mut drop = vec![false; self.tasks.len()];
                for index in order.into_iter().take(to_drop) {
                    drop[index] = true;
                }
                let before = self.tasks.len();
                let mut index = 0usize;
                self.tasks.retain(|_| {
                    let keep = !drop[index];
                    index += 1;
                    keep
                });
                summary.tasks = before - self.tasks.len();
            }
        }

        // Keep each conversation's task ids pointing at surviving tasks.
        if summary.tasks > 0 {
            let known: std::collections::HashSet<&str> =
                self.tasks.iter().map(|task| task.id.as_str()).collect();
            self.team_boards
                .retain(|board| known.contains(board.task_id.as_str()));
            for conversation in &mut self.conversations {
                conversation
                    .task_ids
                    .retain(|id| known.contains(id.as_str()));
                conversation
                    .checkpoints
                    .retain(|id, _| known.contains(id.as_str()));
                conversation
                    .checkpoint_engines
                    .retain(|id, _| known.contains(id.as_str()));
            }
        }

        // Unsent empty chats have their own cap and never displace history.
        if self.conversations.len() > UNSENT_CONVERSATION_LIMIT {
            let with_content: std::collections::HashSet<&str> = self
                .transcript
                .iter()
                .map(|entry| entry.conversation_id.as_str())
                .collect();
            let (mut empty, mut order): (Vec<usize>, Vec<usize>) = (0..self.conversations.len())
                .partition(|index| {
                    let conversation = &self.conversations[*index];
                    conversation.needs_engine_session
                        && !with_content.contains(conversation.id.as_str())
                });
            order.sort_by_key(|index| std::cmp::Reverse(self.conversations[*index].updated_at));
            empty.sort_by_key(|index| {
                (
                    std::cmp::Reverse(self.conversations[*index].updated_at),
                    std::cmp::Reverse(*index),
                )
            });
            let mut keep: std::collections::HashSet<usize> = order
                .into_iter()
                .take(CONVERSATION_LIMIT)
                .chain(empty.into_iter().take(UNSENT_CONVERSATION_LIMIT))
                .collect();
            let has_group_threads = self.threads.iter().any(|thread| thread.group.is_some());
            for (index, conversation) in self.conversations.iter().enumerate() {
                if (has_group_threads && conversation.id == crate::threads::GROUP_CONVERSATION)
                    || self.tasks.iter().any(|task| {
                        task.conversation_id == conversation.id && !settled(&task.status)
                    })
                    || self.control.queue.iter().any(|entry| {
                        entry.conversation_id.as_deref() == Some(conversation.id.as_str())
                    })
                {
                    keep.insert(index);
                }
            }
            let dropped: std::collections::HashSet<String> = self
                .conversations
                .iter()
                .enumerate()
                .filter(|(index, _)| !keep.contains(index))
                .map(|(_, conversation)| conversation.id.clone())
                .collect();
            if !dropped.is_empty() {
                summary.conversations = dropped.len();
                self.conversations
                    .retain(|conversation| !dropped.contains(&conversation.id));
                let before = self.transcript.len();
                self.transcript
                    .retain(|entry| !dropped.contains(&entry.conversation_id));
                summary.transcript += before - self.transcript.len();
            }
        }

        // Transcript: bound each conversation, then the document as a whole.
        if self.transcript.len() > TRANSCRIPT_PER_CONVERSATION {
            let mut counts: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            let mut keep = vec![false; self.transcript.len()];
            for (index, entry) in self.transcript.iter().enumerate().rev() {
                let count = counts.entry(entry.conversation_id.as_str()).or_default();
                if *count < TRANSCRIPT_PER_CONVERSATION {
                    keep[index] = true;
                    *count += 1;
                }
            }
            let before = self.transcript.len();
            let mut index = 0usize;
            self.transcript.retain(|_| {
                let kept = keep[index];
                index += 1;
                kept
            });
            summary.transcript += before - self.transcript.len();
        }
        if self.transcript.len() > TRANSCRIPT_LIMIT {
            let excess = self.transcript.len() - TRANSCRIPT_LIMIT;
            self.transcript.drain(..excess);
            summary.transcript += excess;
        }

        if !summary.is_empty() {
            self.prune_threads();
            self.retention.trimmed_transcript = self
                .retention
                .trimmed_transcript
                .saturating_add(summary.transcript as u64);
            self.retention.trimmed_tasks = self
                .retention
                .trimmed_tasks
                .saturating_add(summary.tasks as u64);
            self.retention.trimmed_conversations = self
                .retention
                .trimmed_conversations
                .saturating_add(summary.conversations as u64);
            self.retention.last_trim_at = now;
            self.bump();
        }
        summary
    }

    /// Mark turns that were still running when the previous process stopped, so
    /// a restart never leaves a phantom "working" task behind. Returns how many
    /// tasks were recovered.
    pub fn recover_interrupted(&mut self) -> usize {
        let now = now_millis();
        let unclaimed: Vec<_> = self
            .transcript
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                    && entry.kind == "pending"
                    && !self.tasks.iter().any(|task| task.id == entry.task_id)
                    && !self
                        .control
                        .queue
                        .iter()
                        .any(|queued| queued.id == entry.task_id)
            })
            .map(|(index, entry)| {
                let prompt = self.transcript[..index]
                    .iter()
                    .rev()
                    .find(|e| {
                        e.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                            && e.kind == "user"
                    })
                    .map(|e| e.text.clone())
                    .unwrap_or_default();
                (entry.clone(), prompt)
            })
            .collect();
        for (entry, prompt) in unclaimed {
            let id = format!("recovered-{}", crate::next_request_id());
            self.upsert_task(TaskRecord {
                id: id.clone(),
                status: "queued".into(),
                prompt,
                owner: if entry.speaker == "marble" {
                    "agent"
                } else {
                    "prism"
                }
                .into(),
                marble_id: if entry.speaker == "marble" {
                    String::new()
                } else {
                    entry.speaker
                },
                at: now,
                ..Default::default()
            });
            self.bind_thread(&id, entry.thread_id.as_deref());
            crate::everyone::claim(self, &entry.task_id, &id);
        }
        // `true` marks a turn that was running; `false` one still queued.
        let recovered: Vec<(String, String, bool)> = self
            .tasks
            .iter_mut()
            .filter(|task| task.status == "running" || task.status == "queued")
            .map(|task| {
                let was_running = task.status == "running";
                task.status = if was_running {
                    "interrupted".to_string()
                } else {
                    // The admission queue lives in the worker's channel, which
                    // is memory only: a restart drops it, so a `202 queued`
                    // answer can never be honoured. Fail the row honestly
                    // instead of interrupting a turn that never ran.
                    "failed".to_string()
                };
                (task.id.clone(), task.conversation_id.clone(), was_running)
            })
            .collect();
        for (task_id, conversation_id, was_running) in &recovered {
            // A queued placeholder can carry no conversation — the engine only
            // names the chat when the turn starts. Give it one now so the
            // failed row, its prompt, and the explanation stay visible (and so
            // the orphan prune keeps it).
            let conversation_id = if conversation_id.is_empty() {
                let synthetic = format!("recovered-{task_id}");
                let prompt = self
                    .tasks
                    .iter()
                    .find(|task| &task.id == task_id)
                    .map(|task| task.prompt.clone())
                    .unwrap_or_default();
                {
                    let conversation = self.conversation_mut(&synthetic);
                    conversation.title = prompt.chars().take(64).collect();
                    conversation.updated_at = now;
                    if !conversation.task_ids.iter().any(|id| id == task_id) {
                        conversation.task_ids.push(task_id.clone());
                    }
                }
                if let Some(task) = self.tasks.iter_mut().find(|task| &task.id == task_id) {
                    task.conversation_id = synthetic.clone();
                }
                self.push_transcript(TranscriptEntry {
                    conversation_id: synthetic.clone(),
                    kind: "user".into(),
                    text: prompt,
                    task_id: task_id.clone(),
                    at: now.saturating_sub(1),
                    ..Default::default()
                });
                synthetic
            } else {
                conversation_id.clone()
            };
            let text = if *was_running {
                "Marble restarted while this turn was running. It is marked interrupted; \
                 send the message again to continue."
                    .to_string()
            } else {
                "Marble restarted before this turn could run, and its place in line was lost. \
                 It is marked failed; retry or send the message again."
                    .to_string()
            };
            self.push_transcript(TranscriptEntry {
                conversation_id,
                kind: "system".into(),
                text,
                task_id: task_id.clone(),
                at: now,
                ..Default::default()
            });
            let outcome = if *was_running {
                "interrupted"
            } else {
                "failed"
            };
            self.set_task_status(task_id, outcome);
            self.routines.note_settled(task_id, outcome);
        }
        let settled_slots: Vec<_> = self
            .transcript
            .iter()
            .filter(|e| {
                e.conversation_id == crate::everyone::EVERYONE_CONVERSATION && e.kind == "pending"
            })
            .filter_map(|entry| {
                self.tasks
                    .iter()
                    .find(|task| task.id == entry.task_id && settled(&task.status))
                    .map(|task| {
                        let (reply, attachments) = self
                            .transcript
                            .iter()
                            .rev()
                            .find(|e| {
                                e.task_id == task.id
                                    && e.kind == "assistant"
                                    && e.conversation_id != crate::everyone::EVERYONE_CONVERSATION
                            })
                            .map(|e| (e.text.clone(), e.attachments.clone()))
                            .unwrap_or_default();
                        (task.id.clone(), task.status.clone(), reply, attachments)
                    })
            })
            .collect();
        for (task, status, reply, attachments) in settled_slots {
            crate::everyone::claim(self, &task, &task);
            crate::everyone::mirror_settlement(
                self,
                &task,
                &reply,
                if status == "completed" {
                    "completed"
                } else {
                    "failed"
                },
                &attachments,
            );
        }
        self.presence.recovered_tasks = recovered.len() as u64;
        // The roster is durable too, and a marble mid-dispatch is the case a
        // restart used to leave permanently unusable: `working` with no engine
        // behind it. Clearing it here keeps the roster honest about the crash.
        let marbles = self.prism.recover_interrupted();
        if marbles > 0 {
            tracing::warn!(marbles, "cleared prism turns interrupted by a restart");
        }
        if !recovered.is_empty() || marbles > 0 {
            self.bump();
        }
        recovered.len()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_checkpoint_keeps_the_core_conversation_it_was_taken_in() {
        let mut record = ConversationRecord {
            engine_conversation_id: "first".into(),
            ..Default::default()
        };
        record.set_checkpoint(
            "condor".into(),
            EngineFork {
                conversation: "first".into(),
                as_of: Some(12),
            },
        );
        // A rewind moved the chat to a fresh Core conversation.
        record.engine_conversation_id = "second".into();
        let at = record.checkpoint_at("condor").unwrap();
        assert_eq!((at.conversation.as_str(), at.as_of), ("first", Some(12)));
        assert_eq!(at.memory_key(), "first@12");
        record.remove_checkpoint("condor");
        assert!(record.checkpoint_at("condor").is_none());
        assert!(record.checkpoint_engines.is_empty());
    }

    #[test]
    fn a_claimed_job_completion_still_dedupes_its_own_reobservation() {
        let mut state = super::ProductState::default();
        let mut record = ConversationRecord {
            id: "chat-jobs".into(),
            ..Default::default()
        };
        record.engine_conversation_id = "engine-jobs".into();
        record.lane = 1;
        state.conversations.push(record);
        assert!(state.note_job_completion("engine-jobs", "build finished", &["7".to_string()]));
        let taken = state
            .take_job_completion(1)
            .expect("the lane takes the notice");
        // The follow-up's pump observes the same buffered frame again. The
        // claim must still dedupe it, or one finished job starts two turns.
        assert!(
            !state.note_job_completion("engine-jobs", "build finished", &["7".to_string()]),
            "the claimed notice still dedupes the re-observation"
        );
        assert!(
            state
                .job_completions
                .iter()
                .filter(|notice| notice.id == taken.id)
                .count()
                == 1,
            "exactly one notice exists for the completion"
        );
        assert!(
            state.take_job_completion(1).is_none(),
            "a claimed notice never starts a second follow-up"
        );
        // A different completion of the same lane is a new notice — even when
        // the prompt is identical, because the job identities differ.
        assert!(state.note_job_completion("engine-jobs", "build finished", &["8".to_string()]));
        assert!(state.take_job_completion(1).is_some());
    }

    #[test]
    fn restarting_marble_sessions_seeds_the_fresh_engine_with_chat_history() {
        let mut state = super::ProductState::default();
        state.conversations.push(ConversationRecord {
            id: "chat-1".into(),
            engine_conversation_id: "engine-1".into(),
            ..Default::default()
        });
        for (kind, text) in [
            ("user", "the deploy key is in the orange drawer"),
            ("assistant", "noted, I will use it for the release"),
        ] {
            state.push_transcript(TranscriptEntry {
                id: crate::next_request_id(),
                conversation_id: "chat-1".into(),
                kind: kind.into(),
                text: text.into(),
                ..Default::default()
            });
        }
        assert_eq!(state.restart_marble_sessions("marble"), 1);
        let record = &state.conversations[0];
        assert!(
            record.needs_engine_session,
            "the engine session is reopened"
        );
        assert!(
            record
                .seed_context
                .contains("the deploy key is in the orange drawer"),
            "the fresh engine carries the prior conversation, got: {:?}",
            record.seed_context
        );
        assert!(
            record
                .seed_context
                .contains("noted, I will use it for the release"),
            "assistant turns are part of the seed: {:?}",
            record.seed_context
        );
    }

    #[test]
    fn tool_tips_belong_to_the_marble_and_survive_a_restart() {
        let mut state = super::ProductState::default();
        assert!(state.add_tool_tip("researcher", "glass.screen.capture", "attach it in chat", 1));
        assert!(!state.add_tool_tip("researcher", "glass.screen.capture", "attach it in chat", 2));
        assert_eq!(state.learning.rules.len(), 1);
        assert_eq!(state.learning.rules[0].kind, "toolTip");
        assert_eq!(state.learning.rules[0].scope, "marble:researcher");
        let saved = serde_json::to_string(&state).unwrap();
        let restored: super::ProductState = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.tool_tips["researcher"][0].tip, "attach it in chat");
        assert_eq!(restored.learning.rules.len(), 1);
        assert!(!restored.tool_tips.contains_key("finance"));
    }

    #[test]
    fn legacy_tool_tips_migrate_into_learning_once() {
        let mut state = super::ProductState::default();
        state.tool_tips.insert(
            "researcher".into(),
            vec![super::ToolTip {
                tool: "bash".into(),
                tip: "show the command output".into(),
                at: 9,
            }],
        );
        assert!(state.migrate_tool_tips_to_learning());
        assert!(!state.migrate_tool_tips_to_learning());
        assert_eq!(state.learning.rules.len(), 1);
        let rule = &state.learning.rules[0];
        assert_eq!(rule.kind, "toolTip");
        assert_eq!(rule.scope, "marble:researcher");
        assert!(rule.text.contains("When using bash"));
        assert_eq!(rule.provenance[0].at, 9);
    }

    #[test]
    fn settled_tasks_write_learning_outcomes_with_retry_signals() {
        let mut state = super::ProductState::default();
        state.upsert_task(super::TaskRecord {
            marble_id: String::new(),
            id: "task-outcome".into(),
            conversation_id: "chat".into(),
            status: "running".into(),
            owner: "agent".into(),
            prompt: "do the work".into(),
            at: 1,
            routine_id: String::new(),
        });
        assert!(state.learning.outcomes.is_empty());
        let usage = super::TaskUsage {
            input_tokens: 120,
            output_tokens: 30,
            ..Default::default()
        };
        state.task_usage.insert("task-outcome".into(), usage);
        state.control.note(
            "chat",
            "task-outcome",
            "glass.browser.click",
            "",
            "denied",
            "owner denied",
        );
        state.note_approval_denied("task-outcome");
        state.note_task_retry("task-outcome");

        assert!(state.set_task_status("task-outcome", "completed"));
        assert_eq!(state.learning.outcomes.len(), 1);
        let outcome = &state.learning.outcomes[0];
        assert_eq!(outcome.task_id, "task-outcome");
        assert_eq!(outcome.marble, "marble");
        assert_eq!(outcome.result, "success");
        assert_eq!(outcome.signals.tokens, 150);
        assert_eq!(outcome.signals.approvals_denied, 1);
        assert_eq!(outcome.signals.retries, 1);
        assert!(!outcome.signals.redo_requested);
        assert!(outcome.signals.duration_ms > 0);

        state.record_task_control("task-outcome", "retry", "");
        let outcome = &state.learning.outcomes[0];
        assert_eq!(outcome.signals.retries, 1);
        assert!(outcome.signals.redo_requested);

        state.upsert_task(super::TaskRecord {
            marble_id: "researcher".into(),
            id: "task-direct-failure".into(),
            conversation_id: "chat".into(),
            status: "failed".into(),
            owner: "agent".into(),
            prompt: "never ran".into(),
            at: 1,
            routine_id: String::new(),
        });
        let direct = state
            .learning
            .outcomes
            .iter()
            .find(|outcome| outcome.task_id == "task-direct-failure")
            .unwrap();
        assert_eq!(direct.marble, "researcher");
        assert_eq!(direct.result, "failed");

        state.learning.outcomes.clear();
        assert_eq!(state.migrate_task_outcomes(), 2);
        assert_eq!(state.learning.outcomes.len(), 2);
        assert_eq!(state.migrate_task_outcomes(), 0);
    }

    #[test]
    fn expired_inline_core_inputs_are_swept_without_touching_other_actions() {
        let mut state = super::ProductState::default();
        state.push_transcript(super::TranscriptEntry {
            id: "human-expired".into(),
            conversation_id: "chat-1".into(),
            kind: "question".into(),
            text: "Pick a lane".into(),
            task_id: "task-1".into(),
            status: Some("pending".into()),
            payload: serde_json::json!({"expiresAtMs": crate::worker::now_millis().saturating_sub(1)}),
            ..Default::default()
        });
        state.push_transcript(super::TranscriptEntry {
            id: "memory-pending".into(),
            conversation_id: "chat-1".into(),
            kind: "memoryConsent".into(),
            text: "Memory permission".into(),
            task_id: "task-1".into(),
            status: Some("pending".into()),
            payload: serde_json::json!({"expiresAtMs": 1}),
            ..Default::default()
        });
        assert!(state.expire_human_action_rows());
        assert_eq!(
            state.transcript[0].status.as_deref(),
            Some("expired"),
            "the expired Core ask resolves"
        );
        assert_eq!(
            state.transcript[1].status.as_deref(),
            Some("pending"),
            "memory decisions are owned by their own lifecycle"
        );
        assert!(!state.expire_human_action_rows(), "the sweep is idempotent");
    }

    #[test]
    fn memory_decisions_create_inline_rows_without_copying_private_facts() {
        let mut state = super::ProductState::default();
        state.tasks.push(super::TaskRecord {
            id: "task-prune".into(),
            conversation_id: "chat-lead".into(),
            marble_id: "lead".into(),
            status: "running".into(),
            ..Default::default()
        });
        let fact = state
            .memory
            .remember(
                "Azhar prefers concise status updates.",
                "preference",
                "chat-lead",
                true,
                "lead",
            )
            .unwrap();
        let reply = crate::MarbleReply {
            conversation_id: "chat-lead".into(),
            task_id: "task-prune".into(),
            text: "I found one memory to clean up.".into(),
            reasoning: String::new(),
            usage: None,
            cancelled: false,
            group_action: None,
            knowledge_action: Some(crate::memory::AgentKnowledgeAction::Prune {
                item_ids: vec![fact.id.clone()],
            }),
        };
        state.settle_knowledge(&reply, "lead", "clean up memory");
        let row = state
            .transcript
            .iter()
            .find(|entry| entry.kind == "memoryConsent")
            .expect("the pruning decision is inline");
        assert_eq!(row.status.as_deref(), Some("pending"));
        assert_eq!(row.conversation_id, "chat-lead");
        assert_eq!(row.task_id, "task-prune");
        assert_eq!(
            row.payload["memoryConsentId"].as_str(),
            row.payload["pruningId"].as_str()
        );
        let serialized = row.payload.to_string();
        assert!(!serialized.contains("concise status updates"));

        state.threads.push(crate::threads::Thread {
            id: "thread-1".into(),
            conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
            ..Default::default()
        });
        state
            .task_threads
            .insert("task-share".into(), "thread-1".into());
        state.tasks.push(super::TaskRecord {
            id: "task-share".into(),
            conversation_id: "everyone-session-thread-1__lead".into(),
            marble_id: "lead".into(),
            status: "running".into(),
            ..Default::default()
        });
        state
            .memory
            .consent_requests
            .push(crate::memory::MemoryConsent {
                id: "consent-test".into(),
                owner: "lead".into(),
                thread_id: "thread-1".into(),
                task_id: "task-share".into(),
            });
        state.ensure_memory_human_actions();
        state.ensure_memory_human_actions();
        let shares: Vec<_> = state
            .transcript
            .iter()
            .filter(|entry| {
                entry.kind == "memoryConsent"
                    && entry.payload["consentId"].as_str() == Some("consent-test")
            })
            .collect();
        assert_eq!(shares.len(), 1, "backfill is idempotent");
        assert_eq!(
            shares[0].conversation_id,
            crate::everyone::EVERYONE_CONVERSATION
        );
        assert_eq!(shares[0].thread_id.as_deref(), Some("thread-1"));
    }

    #[test]
    fn action_surface_maps_thread_scoped_engine_sessions_to_their_chat() {
        let mut state = super::ProductState::default();
        state.threads.push(crate::threads::Thread {
            id: "thread-1".into(),
            conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
            ..Default::default()
        });
        state
            .task_threads
            .insert("task-1".into(), "thread-1".into());
        state.tasks.push(super::TaskRecord {
            id: "task-1".into(),
            conversation_id: "everyone-session-thread-1__lead".into(),
            marble_id: "lead".into(),
            ..Default::default()
        });

        let surface = state.action_surface("everyone-session-thread-1__lead", "task-1");
        assert_eq!(surface.conversation_id, "everyone");
        assert_eq!(surface.thread_id.as_deref(), Some("thread-1"));
        assert_eq!(surface.agent_id.as_deref(), Some("lead"));
        assert_eq!(
            surface.engine_conversation_id.as_deref(),
            Some("everyone-session-thread-1__lead")
        );

        state.threads.push(crate::threads::Thread {
            id: "group-thread-1".into(),
            conversation_id: crate::threads::GROUP_CONVERSATION.into(),
            ..Default::default()
        });
        state
            .task_threads
            .insert("task-2".into(), "group-thread-1".into());
        state.tasks.push(super::TaskRecord {
            id: "task-2".into(),
            conversation_id: "everyone-session-group-thread-1__lead".into(),
            marble_id: "lead".into(),
            ..Default::default()
        });
        let group = state.action_surface("everyone-session-group-thread-1__lead", "task-2");
        assert_eq!(group.conversation_id, crate::threads::GROUP_CONVERSATION);
        assert_eq!(group.thread_id.as_deref(), Some("group-thread-1"));

        let ticket = state.action_surface("ticket-session-group-thread-1__lead", "task-2");
        assert_eq!(ticket.conversation_id, crate::threads::GROUP_CONVERSATION);
        assert_eq!(ticket.thread_id.as_deref(), Some("group-thread-1"));

        state.threads.push(crate::threads::Thread {
            id: "thread-direct".into(),
            conversation_id: "chat-direct".into(),
            ..Default::default()
        });
        state
            .task_threads
            .insert("task-3".into(), "thread-direct".into());
        let direct = state.action_surface("ticket-session-thread-direct__lead", "task-3");
        assert_eq!(direct.conversation_id, "chat-direct");
        assert_eq!(direct.thread_id.as_deref(), Some("thread-direct"));
    }

    fn row(id: &str, kind: &str, task: &str) -> super::TranscriptEntry {
        super::TranscriptEntry {
            id: id.into(),
            conversation_id: "c".into(),
            kind: kind.into(),
            text: id.into(),
            task_id: task.into(),
            ..Default::default()
        }
    }

    fn retry_user_row(id: &str, task: &str, text: &str, at: u64) -> super::TranscriptEntry {
        super::TranscriptEntry {
            id: id.into(),
            conversation_id: "c".into(),
            kind: "user".into(),
            text: text.into(),
            task_id: task.into(),
            at,
            ..Default::default()
        }
    }

    fn retry_task(state: &mut super::ProductState, id: &str, status: &str) {
        state.tasks.push(super::TaskRecord {
            id: id.into(),
            conversation_id: "c".into(),
            status: status.into(),
            owner: "agent".into(),
            ..Default::default()
        });
    }

    fn order(state: &super::ProductState) -> Vec<String> {
        state
            .transcript
            .iter()
            .map(|entry| entry.text.clone())
            .collect()
    }

    #[test]
    fn retry_after_cancelled_turn_reuses_its_user_row() {
        let mut state = super::ProductState::default();
        retry_task(&mut state, "cancelled", "cancelled");
        let mut previous = retry_user_row("original-entry", "cancelled", "  try again  ", 10);
        previous.thread_id = Some("thread-1".into());
        previous.client_message_id = Some("client-1".into());
        previous.attachments = vec![crate::attachments::AttachmentRecord {
            id: "attachment-1".into(),
            ..Default::default()
        }];
        let mut retry = retry_user_row("retry-entry", "retry", "try again", 20);
        retry.thread_id = Some("thread-1".into());

        state.push_transcript(previous.clone());
        state.push_transcript(retry);

        let users = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user")
            .collect::<Vec<_>>();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].task_id, "retry");
        assert_eq!(users[0].id, "original-entry");
        assert_eq!(users[0].at, 10);
        assert_eq!(users[0].client_message_id.as_deref(), Some("client-1"));
        assert_eq!(users[0].attachments, previous.attachments);
    }

    #[test]
    fn repeating_a_completed_prompt_keeps_a_new_user_row() {
        let mut state = super::ProductState::default();
        retry_task(&mut state, "completed", "completed");
        state.push_transcript(retry_user_row(
            "original-entry",
            "completed",
            "try again",
            10,
        ));
        state.push_transcript(retry_user_row("repeat-entry", "retry", "try again", 20));

        let users = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user")
            .collect::<Vec<_>>();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].id, "original-entry");
        assert_eq!(users[1].id, "repeat-entry");
    }

    #[test]
    fn retry_after_cancelled_turn_with_different_text_keeps_a_new_user_row() {
        let mut state = super::ProductState::default();
        retry_task(&mut state, "cancelled", "cancelled");
        state.push_transcript(retry_user_row(
            "original-entry",
            "cancelled",
            "try again",
            10,
        ));
        state.push_transcript(retry_user_row(
            "new-entry",
            "retry",
            "try something else",
            20,
        ));

        let users = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user")
            .collect::<Vec<_>>();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].id, "original-entry");
        assert_eq!(users[1].id, "new-entry");
    }

    #[test]
    fn retry_identity_uses_task_inputs_rather_than_redacted_display_text() {
        let mut state = super::ProductState::default();
        let push_task = |state: &mut super::ProductState, id: &str, status: &str, prompt: &str| {
            state.tasks.push(super::TaskRecord {
                id: id.into(),
                conversation_id: "c".into(),
                status: status.into(),
                owner: "agent".into(),
                prompt: prompt.into(),
                ..Default::default()
            });
        };
        let alice = "write to alice@example.com";
        let bob = "write to bob@example.com";
        push_task(&mut state, "alice-task", "failed", alice);
        push_task(&mut state, "bob-task", "running", bob);

        state.push_transcript(retry_user_row("alice-entry", "alice-task", alice, 10));
        state.push_transcript(retry_user_row("bob-entry", "bob-task", bob, 20));

        let users = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user")
            .collect::<Vec<_>>();
        assert_eq!(
            users.len(),
            2,
            "different addresses are different inputs even though display text redacts them together"
        );
        assert!(
            users
                .iter()
                .all(|entry| entry.text == "write to [redacted-email]"),
            "both display rows are still redacted: {users:?}"
        );
        assert!(
            !state
                .transcript
                .iter()
                .any(|entry| entry.text.contains("@example.com")),
            "write-time display redaction remains intact"
        );

        // The same unredacted input is still a retry of the same request and
        // reuses the failed row exactly as before.
        state
            .tasks
            .iter_mut()
            .find(|task| task.id == "bob-task")
            .unwrap()
            .status = "failed".into();
        push_task(&mut state, "bob-retry", "running", bob);
        state.push_transcript(retry_user_row("bob-retry-entry", "bob-retry", bob, 30));
        let users = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user")
            .collect::<Vec<_>>();
        assert_eq!(users.len(), 2, "an exact retry still reuses its row");
        assert_eq!(users[1].task_id, "bob-retry");
        assert_eq!(users[1].id, "bob-entry");
        assert_eq!(users[1].at, 20);
    }

    #[test]
    fn retry_does_not_reuse_a_cancelled_row_that_is_not_the_last_user_row() {
        let mut state = super::ProductState::default();
        retry_task(&mut state, "failed", "failed");
        retry_task(&mut state, "middle", "completed");
        state.push_transcript(retry_user_row("original-entry", "failed", "try again", 10));
        state.push_transcript(retry_user_row(
            "middle-entry",
            "middle",
            "another prompt",
            15,
        ));
        state.push_transcript(retry_user_row("retry-entry", "retry", "try again", 20));

        let matching = state
            .transcript
            .iter()
            .filter(|entry| entry.kind == "user" && entry.text == "try again")
            .collect::<Vec<_>>();
        assert_eq!(matching.len(), 2);
        assert_eq!(matching[0].id, "original-entry");
        assert_eq!(matching[1].id, "retry-entry");
    }

    #[test]
    fn queued_follow_up_moves_before_its_own_answer_when_it_starts() {
        let mut state = super::ProductState::default();
        state.push_transcript(row("q1", "user", "t1"));
        state.push_transcript(row("p1", "pending", "t1"));
        state.push_transcript(row("q2", "user", ""));
        state.push_transcript(row("a1", "assistant", "t1"));
        state.push_transcript(row("q2", "user", "t2"));
        state.push_transcript(row("a2", "assistant", "t2"));
        assert_eq!(order(&state), ["q1", "a1", "q2", "a2"]);
    }

    #[test]
    fn settled_reasoning_stays_above_the_rows_that_followed_it() {
        let mut state = super::ProductState::default();
        state.push_transcript(row("q", "user", "t"));
        state.push_transcript(row("p", "pending", "t"));
        state.push_transcript(row("ask", "tool", "t"));
        state.push_reasoning_in_order(row("thought", "reasoning", "t"));
        state.push_transcript(row("answer", "assistant", "t"));
        assert_eq!(order(&state), ["q", "thought", "ask", "answer"]);
    }

    #[test]
    fn review_teaching_matches_roster_before_parsing_the_request() {
        let mut state = super::ProductState::default();
        let ada = state
            .prism
            .add("Ada", "Designer", "circle", 20, "", "")
            .unwrap()
            .id
            .clone();
        let dietrich = state
            .prism
            .add("Dietrich Braun", "Engineer", "circle", 20, "", "")
            .unwrap()
            .id
            .clone();
        assert_eq!(
            state.teaching_recipient(
                &ada,
                "@Ada, teach @Dietrich Braun to explain how the workflow works"
            ),
            Some(dietrich)
        );
        assert_eq!(
            state
                .teaching_recipient(&ada, "Teach Marble how you did that")
                .as_deref(),
            Some("marble")
        );
        assert_eq!(
            state.teaching_recipient(&ada, "Teach Dietrich Braunson to explain"),
            None
        );
        assert_eq!(state.teaching_recipient(&ada, "Teach Ada to explain"), None);
    }

    #[test]
    fn agent_presence_only_counts_the_owning_agents_running_tasks() {
        let mut state = super::ProductState::default();
        let ada = state
            .prism
            .add("Ada", "writer", "circle", 20, "", "")
            .unwrap()
            .id
            .clone();
        state.tasks.push(super::TaskRecord {
            id: "a".into(),
            marble_id: ada.clone(),
            owner: "prism".into(),
            status: "running".into(),
            ..Default::default()
        });
        let doc = state.prism_document();
        assert_eq!(doc["marbles"][0]["state"], "idle");
        assert_eq!(doc["marbles"][1]["state"], "working");
        assert_eq!(
            state.presence.document(&state)["agents"][&ada]["activeTaskIds"][0],
            "a"
        );
        state.tasks.push(super::TaskRecord {
            id: "d".into(),
            owner: "agent".into(),
            status: "running".into(),
            ..Default::default()
        });
        assert_eq!(state.prism_document()["marbles"][0]["state"], "working");
        state.tasks[0].status = "failed".into();
        assert_eq!(state.prism_document()["marbles"][1]["isWorking"], false);
        state.tasks.clear();
        assert_eq!(state.prism_document()["working"], 0);
    }
    use super::*;

    #[test]
    fn conversation_records_are_created_once_and_reused() {
        let mut state = ProductState::default();
        state.conversation_mut("c1").title = "first".into();
        state.conversation_mut("c1").title = "second".into();
        assert_eq!(state.conversations.len(), 1);
        assert_eq!(state.conversations[0].title, "second");
        assert_eq!(state.bump(), 1);
        assert_eq!(state.bump(), 2);
    }

    #[test]
    fn legacy_state_documents_decode_with_defaulted_fields() {
        let legacy = serde_json::json!({
            "conversations": [{"id": "c1", "taskIds": ["t1"]}],
            "tasks": [{"id": "t1", "conversationId": "c1", "status": "completed", "owner": "human"}],
            "approvals": [],
            "transcript": [{"conversationId": "c1", "kind": "assistant", "text": "hi"}]
        });
        let state = ProductState::decode(&legacy).expect("legacy state should decode");
        assert_eq!(state.revision, 0);
        assert_eq!(state.conversations[0].title, "");
        assert_eq!(state.tasks[0].at, 0);
        assert_eq!(state.tasks[0].routine_id, "");
        assert_eq!(state.tasks[0].marble_id, "");
        assert_eq!(state.transcript[0].task_id, "");
        assert!(state.memory.facts.is_empty());
        assert!(state.routines.routines.is_empty());
        assert!(!state.voice.enabled);
        assert!(state.devices.is_empty());
        assert_eq!(state.retention, RetentionState::default());
    }

    fn settled_task(id: &str, at: u64) -> TaskRecord {
        TaskRecord {
            marble_id: String::new(),
            id: id.into(),
            conversation_id: "c1".into(),
            status: "completed".into(),
            owner: "agent".into(),
            prompt: String::new(),
            at,
            routine_id: String::new(),
        }
    }

    #[test]
    fn pruning_bounds_transcript_tasks_and_conversations() {
        let mut state = ProductState::default();
        for index in 0..(TRANSCRIPT_LIMIT + 12) {
            state.push_transcript(TranscriptEntry {
                conversation_id: format!("c{}", index % 4),
                kind: "assistant".into(),
                text: format!("entry {index}"),
                task_id: String::new(),
                at: index as u64,
                ..Default::default()
            });
        }
        for index in 0..(TASK_LIMIT + 7) {
            state
                .tasks
                .push(settled_task(&format!("t{index}"), index as u64));
        }
        for index in 0..(CONVERSATION_LIMIT + 5) {
            let conversation = state.conversation_mut(&format!("old{index}"));
            conversation.updated_at = index as u64;
        }
        let summary = state.prune(9_999);
        assert!(summary.transcript > 0, "{summary:?}");
        assert_eq!(summary.tasks, TASK_LIMIT + 7 - TASK_LIMIT);
        assert!(summary.conversations > 0, "{summary:?}");
        assert!(state.transcript.len() <= TRANSCRIPT_LIMIT);
        assert!(state.tasks.len() <= TASK_LIMIT);
        assert!(state.conversations.len() <= CONVERSATION_LIMIT);
        assert_eq!(state.retention.last_trim_at, 9_999);
        assert!(state.retention.trimmed_transcript > 0);
        assert!(state.prune(10_000).is_empty(), "a second pass is a no-op");
    }

    #[test]
    fn unsent_created_chats_do_not_displace_saved_history() {
        for history_count in [0, CONVERSATION_LIMIT] {
            let mut state = ProductState::default();
            for index in 0..history_count {
                let id = format!("saved-{index}");
                state.conversation_mut(&id).updated_at = index as u64;
                state.push_transcript(TranscriptEntry {
                    conversation_id: id,
                    kind: "assistant".into(),
                    text: format!("answer {index}"),
                    ..Default::default()
                });
            }
            for index in 0..UNSENT_CONVERSATION_LIMIT + 2 {
                let record = state.conversation_mut(&format!("empty-{index}"));
                record.updated_at = 1_000 + index as u64;
                record.needs_engine_session = true;
            }
            let mut state = ProductState::decode(&state.encode()).unwrap();
            let summary = state.prune(2_000);
            assert_eq!(summary.conversations, 2);
            assert_eq!(summary.transcript, 0);
            assert_eq!(
                state.conversations.len(),
                history_count + UNSENT_CONVERSATION_LIMIT
            );
            assert_eq!(state.transcript.len(), history_count);
            assert!(
                !state
                    .conversations
                    .iter()
                    .any(|record| matches!(record.id.as_str(), "empty-0" | "empty-1"))
            );
            for index in 0..history_count {
                assert_eq!(
                    state.transcript_for(&format!("saved-{index}"))[0].text,
                    format!("answer {index}")
                );
            }
            assert!(state.prune(2_001).is_empty());

            state.conversation_mut("empty-11").needs_engine_session = false;
            state.push_transcript(TranscriptEntry {
                conversation_id: "empty-11".into(),
                kind: "user".into(),
                text: "first message".into(),
                ..Default::default()
            });
            assert_eq!(
                state.prune(2_002).conversations,
                usize::from(history_count == CONVERSATION_LIMIT)
            );
            assert!(
                !state
                    .conversations
                    .iter()
                    .any(|record| record.id == "saved-0")
            );
            assert!(
                state
                    .conversations
                    .iter()
                    .any(|record| record.id == "empty-2")
            );
            assert_eq!(
                state.transcript.len(),
                (history_count + 1).min(CONVERSATION_LIMIT)
            );
        }
    }

    #[test]
    fn unsent_chat_retention_preserves_content_and_unfinished_turns() {
        let mut state = ProductState::default();
        for index in 0..UNSENT_CONVERSATION_LIMIT + 2 {
            let record = state.conversation_mut(&format!("empty-{index}"));
            record.needs_engine_session = true;
            record.updated_at = index as u64;
        }
        state.push_transcript(TranscriptEntry {
            conversation_id: "empty-0".into(),
            kind: "failure".into(),
            text: "engine creation failed".into(),
            ..Default::default()
        });
        state.tasks.push(TaskRecord {
            id: "queued".into(),
            conversation_id: "empty-1".into(),
            status: "queued".into(),
            ..Default::default()
        });
        assert!(state.prune(2_000).is_empty());
        state.tasks[0].status = "cancelled".into();
        assert_eq!(state.prune(2_001).conversations, 1);
        assert!(
            state
                .conversations
                .iter()
                .any(|record| record.id == "empty-0")
        );
        assert!(
            !state
                .conversations
                .iter()
                .any(|record| record.id == "empty-1")
        );
        assert_eq!(
            state.transcript_for("empty-0")[0].text,
            "engine creation failed"
        );
    }

    #[test]
    fn control_queued_chats_are_protected_in_both_retention_caps() {
        for needs_engine_session in [false, true] {
            let limit = if needs_engine_session {
                UNSENT_CONVERSATION_LIMIT
            } else {
                CONVERSATION_LIMIT
            };
            let mut state = ProductState::default();
            for index in 0..=limit {
                let id = format!("chat-{index}");
                let record = state.conversation_mut(&id);
                record.needs_engine_session = needs_engine_session;
                record.updated_at = index as u64;
                if !needs_engine_session {
                    state.push_transcript(TranscriptEntry {
                        conversation_id: id,
                        kind: "assistant".into(),
                        text: "saved answer".into(),
                        ..Default::default()
                    });
                }
            }
            state
                .control
                .enqueue(Some("chat-0".into()), "held message")
                .unwrap();
            assert!(state.tasks.is_empty());
            assert!(state.prune(2_000).is_empty());
            assert!(
                state
                    .conversations
                    .iter()
                    .any(|record| record.id == "chat-0")
            );
            state.control.take_queue();
            assert_eq!(state.prune(2_001).conversations, 1);
            assert!(
                !state
                    .conversations
                    .iter()
                    .any(|record| record.id == "chat-0")
            );
        }
    }

    #[test]
    fn conversations_can_be_renamed_deleted_and_searched() {
        let mut state = ProductState::default();
        state.conversation_mut("c1").title = "old".into();
        state.push_transcript(TranscriptEntry {
            conversation_id: "c1".into(),
            kind: "assistant".into(),
            text: "the deploy key is in 1Password".into(),
            task_id: "t1".into(),
            at: 5,
            ..Default::default()
        });
        state.tasks.push(settled_task("t1", 5));

        assert!(state.rename_conversation("c1", "  Deploys  "));
        assert_eq!(state.conversations[0].title, "Deploys");
        assert!(!state.rename_conversation("c1", "   "));
        assert!(!state.rename_conversation("missing", "x"));

        assert_eq!(state.search_transcript("DEPLOY KEY", 10).len(), 1);
        assert!(state.search_transcript("nothing here", 10).is_empty());

        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "t2".into(),
            conversation_id: "c1".into(),
            status: "running".into(),
            owner: "agent".into(),
            prompt: "working".into(),
            at: 6,
            routine_id: String::new(),
        });
        assert!(state.delete_conversation("c1").is_err());
        state.tasks[1].status = "completed".into();
        assert!(state.delete_conversation("c1").is_ok());
        assert!(state.conversations.is_empty());
        assert!(state.transcript.is_empty());
        assert!(state.tasks.is_empty());
        assert!(state.delete_conversation("c1").is_err());
    }

    #[test]
    fn pruning_never_drops_unfinished_work() {
        let mut state = ProductState::default();
        for index in 0..TASK_LIMIT {
            state
                .tasks
                .push(settled_task(&format!("t{index}"), index as u64));
        }
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "running".into(),
            conversation_id: "c1".into(),
            status: "running".into(),
            owner: "agent".into(),
            prompt: "working".into(),
            at: 0,
            routine_id: String::new(),
        });
        state.prune(1);
        assert!(state.tasks.iter().any(|task| task.id == "running"));
        assert!(state.tasks.len() <= TASK_LIMIT);
    }

    #[test]
    fn queued_default_group_slots_fail_with_their_original_identity_after_reload() {
        for conversation_id in ["", "chat"] {
            let mut state = ProductState::default();
            if !conversation_id.is_empty() {
                state.conversation_mut(conversation_id);
            }
            crate::everyone::mirror(
                &mut state,
                "user",
                "You",
                "user",
                "@Marble queued",
                "",
                None,
            );
            let group = state.transcript.last().unwrap().id.clone();
            let thread = state.create_thread("everyone", &group).unwrap();
            crate::everyone::reserve(
                &mut state,
                &group,
                "queued-default",
                "marble",
                "Marble",
                Some(&thread.id),
            );
            let slot = state.transcript.last().unwrap().clone();
            state.upsert_task(TaskRecord {
                id: "queued-default".into(),
                conversation_id: conversation_id.into(),
                status: "queued".into(),
                owner: "agent".into(),
                prompt: "@Marble queued".into(),
                ..Default::default()
            });
            state.bind_thread("queued-default", Some(&thread.id));
            let mut state: ProductState =
                serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
            assert_eq!(state.recover_interrupted(), 1);
            assert_eq!(state.recover_interrupted(), 0);
            assert_eq!(state.tasks[0].status, "failed");
            let row = state.transcript.iter().find(|e| e.id == slot.id).unwrap();
            assert_eq!(row.kind, "failure");
            assert_eq!(row.task_id, "queued-default");
            assert!(row.at >= slot.at);
            assert_eq!(row.thread_id, slot.thread_id);
            assert!(row.failure.as_ref().unwrap().retryable);
            assert!(state.everyone_pending.is_empty());
            assert!(state.everyone_orders.is_empty());
            assert!(!state.transcript.iter().any(|e| e.kind == "pending"));
        }
    }

    #[test]
    fn group_slots_survive_reload_and_settle_crash_windows() {
        for status in ["running", "interrupted", "unclaimed", "held"] {
            let mut state = ProductState::default();
            state.conversation_mut("chat");
            crate::everyone::mirror(
                &mut state,
                "user",
                "You",
                "user",
                "@everyone hello",
                "",
                None,
            );
            let group = state.transcript.last().unwrap().id.clone();
            let source = if status == "held" {
                state
                    .control
                    .enqueue_marble("ada".into(), Some("chat".into()), "@everyone hello".into())
                    .unwrap()
                    .id
            } else {
                "marble:ada".into()
            };
            crate::everyone::reserve(&mut state, &group, &source, "ada", "Ada", None);
            let slot = state.transcript.last().unwrap().id.clone();
            if matches!(status, "running" | "interrupted") {
                state.upsert_task(TaskRecord {
                    id: "task".into(),
                    conversation_id: "chat".into(),
                    status: status.into(),
                    owner: "prism".into(),
                    marble_id: "ada".into(),
                    prompt: "@everyone hello".into(),
                    ..Default::default()
                });
                crate::everyone::claim(&mut state, &source, "task");
            }
            let mut reloaded: ProductState =
                serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
            assert_eq!(reloaded.everyone_pending, state.everyone_pending);
            reloaded.recover_interrupted();
            assert_eq!(reloaded.prune_everyone_entries(), 0);
            let row = reloaded.transcript.iter().find(|e| e.id == slot).unwrap();
            if status == "held" {
                assert_eq!(row.kind, "pending");
                assert_eq!(reloaded.control.queue.len(), 1);
                crate::everyone::claim(&mut reloaded, &source, "task-after-restart");
                crate::everyone::mirror_settlement(
                    &mut reloaded,
                    "task-after-restart",
                    "one reply",
                    "completed",
                    &[],
                );
                crate::everyone::mirror_settlement(
                    &mut reloaded,
                    "task-after-restart",
                    "duplicate",
                    "completed",
                    &[],
                );
                assert_eq!(
                    reloaded
                        .transcript
                        .iter()
                        .filter(|e| e.kind == "assistant")
                        .count(),
                    1
                );
                assert_eq!(
                    reloaded
                        .transcript
                        .iter()
                        .find(|e| e.id == slot)
                        .unwrap()
                        .text,
                    "one reply"
                );
            } else {
                assert_eq!(row.kind, "failure", "{status}");
                assert!(row.failure.as_ref().unwrap().retryable);
                assert!(reloaded.everyone_pending.is_empty());
                assert!(!reloaded.transcript.iter().any(|e| e.kind == "pending"));
            }
        }
    }

    #[test]
    fn restarting_marks_running_turns_interrupted() {
        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "t1".into(),
            conversation_id: "c1".into(),
            status: "running".into(),
            owner: "agent".into(),
            prompt: "tidy".into(),
            at: 1,
            routine_id: String::new(),
        });
        assert_eq!(state.recover_interrupted(), 1);
        assert_eq!(state.tasks[0].status, "interrupted");
        assert_eq!(state.presence.recovered_tasks, 1);
        let entry = state.transcript.last().expect("a recovery note");
        assert_eq!(entry.kind, "system");
        assert!(entry.text.contains("restarted"));
        assert_eq!(state.learning.outcomes.len(), 1);
        assert_eq!(state.learning.outcomes[0].task_id, "t1");
        assert_eq!(state.learning.outcomes[0].result, "failed");
        assert_eq!(state.recover_interrupted(), 0);
        assert_eq!(state.learning.outcomes.len(), 1);
    }

    #[test]
    fn restarting_fails_a_queued_turn_instead_of_interrupting_it() {
        // A queued placeholder is a promise kept in a memory-only channel: the
        // restart drops it, so the row fails with a reason rather than being
        // interrupted as if the turn had run.
        let mut state = ProductState::default();
        state.conversation_mut("c1").title = "chat".into();
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "queued-1".into(),
            conversation_id: "c1".into(),
            status: "queued".into(),
            owner: "agent".into(),
            prompt: "later".into(),
            at: 1,
            routine_id: String::new(),
        });
        assert_eq!(state.recover_interrupted(), 1);
        assert_eq!(state.tasks[0].status, "failed");
        let entry = state.transcript.last().expect("a recovery note");
        assert_eq!(entry.kind, "system");
        assert!(entry.text.contains("before this turn could run"));
        assert!(entry.text.contains("failed"));
    }

    #[test]
    fn restarting_gives_a_conversationless_queued_turn_a_chat() {
        // A message admitted before the engine named its conversation carried
        // no conversation id. Failing it must not orphan the row — the prompt
        // and the explanation land in a chat that stays open.
        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "queued-9".into(),
            conversation_id: String::new(),
            status: "queued".into(),
            owner: "agent".into(),
            prompt: "what did I ask".into(),
            at: 1,
            routine_id: String::new(),
        });
        assert_eq!(state.recover_interrupted(), 1);
        let task = &state.tasks[0];
        assert_eq!(task.status, "failed");
        assert_eq!(task.conversation_id, "recovered-queued-9");
        let conversation = state
            .conversations
            .iter()
            .find(|conversation| conversation.id == "recovered-queued-9")
            .expect("a recovered chat");
        assert_eq!(conversation.title, "what did I ask");
        assert_eq!(conversation.task_ids, vec!["queued-9".to_string()]);
        let kinds: Vec<&str> = state
            .transcript
            .iter()
            .filter(|entry| entry.conversation_id == "recovered-queued-9")
            .map(|entry| entry.kind.as_str())
            .collect();
        assert_eq!(kinds, ["user", "system"]);
        // And the orphan prune agrees this is not an orphan.
        assert_eq!(state.prune_orphaned_tasks(), 0);
    }

    #[test]
    fn settled_tasks_survive_a_restart_unchanged() {
        let mut state = ProductState::default();
        state.conversation_mut("c1").title = "chat".into();
        state.tasks.push(settled_task("t-done", 1));
        state.tasks.push(settled_task("t-cancelled", 2));
        state.tasks[1].status = "cancelled".into();
        assert_eq!(state.recover_interrupted(), 0);
        assert_eq!(state.tasks[0].status, "completed");
        assert_eq!(state.tasks[1].status, "cancelled");
        assert!(state.transcript.is_empty(), "no note for settled work");
    }

    #[test]
    fn the_orphan_prune_keeps_queued_work_without_a_conversation() {
        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "queued-3".into(),
            conversation_id: String::new(),
            status: "queued".into(),
            owner: "agent".into(),
            prompt: "waiting".into(),
            at: 1,
            routine_id: String::new(),
        });
        assert_eq!(state.prune_orphaned_tasks(), 0);
        assert_eq!(state.tasks.len(), 1);
    }

    #[test]
    fn restarting_also_clears_a_marble_that_was_working() {
        let mut state = ProductState::default();
        let marble = state
            .prism
            .add("Scout", "reads the repo", "hex", 210, "", "")
            .expect("a marble")
            .id
            .clone();
        state.prism.marbles[0].state = "working".into();
        state.prism.marbles[0].task_id = "task-1".into();
        assert_eq!(state.recover_interrupted(), 0, "no host task was running");
        let recovered = &state.prism.get(&marble).expect("the marble stays");
        assert_eq!(recovered.state, "blocked");
        assert!(recovered.last_error.contains("restarted"));
        assert!(recovered.task_id.is_empty());
    }
}

#[cfg(test)]
mod everyone_tests {
    use super::*;

    fn everyone_entry(task_id: &str, kind: &str) -> TranscriptEntry {
        TranscriptEntry {
            conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
            kind: kind.into(),
            text: "line".into(),
            task_id: task_id.into(),
            at: 1,
            speaker: "user".into(),
            speaker_name: "You".into(),
            handoff: None,
            ..Default::default()
        }
    }

    #[test]
    fn a_new_conversation_record_has_no_lane_until_its_first_turn() {
        let mut state = ProductState::default();
        assert_eq!(
            state.conversation_mut("handoff").lane,
            ConversationRecord::UNASSIGNED_LANE
        );
    }

    #[test]
    fn deleting_a_conversation_takes_its_everyone_echoes() {
        let mut state = ProductState::default();
        state.conversations.push(ConversationRecord {
            id: "c-1".into(),
            title: "chat".into(),
            task_ids: vec![],
            updated_at: 0,
            lane: 0,
            ..Default::default()
        });
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "t-1".into(),
            conversation_id: "c-1".into(),
            status: "completed".into(),
            owner: "agent".into(),
            prompt: "hi".into(),
            at: 1,
            routine_id: String::new(),
        });
        // The person's stamped line, the mirrored reply, a handoff echo —
        // all tied to t-1 — plus an unstamped busy note and an unrelated
        // conversation's entry.
        state.transcript.push(everyone_entry("t-1", "user"));
        state.transcript.push(everyone_entry("t-1", "assistant"));
        state.transcript.push(everyone_entry("t-1", "handoff"));
        state.transcript.push(everyone_entry("", "system"));
        state
            .transcript
            .push(everyone_entry("t-other", "assistant"));
        state.transcript.push(TranscriptEntry {
            conversation_id: "c-1".into(),
            ..everyone_entry("t-1", "user")
        });
        state.delete_conversation("c-1").unwrap();
        let left = everyone_in(&state);
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().all(|entry| entry.task_id != "t-1"));
    }

    #[test]
    fn everyone_entries_quoting_dead_tasks_are_pruned() {
        let mut state = ProductState::default();
        state.tasks.push(TaskRecord {
            marble_id: String::new(),
            id: "t-live".into(),
            conversation_id: "c".into(),
            status: "completed".into(),
            owner: "agent".into(),
            prompt: "hi".into(),
            at: 1,
            routine_id: String::new(),
        });
        state.transcript.push(everyone_entry("t-live", "assistant"));
        state.transcript.push(everyone_entry("t-gone", "assistant"));
        state.transcript.push(everyone_entry("t-gone", "user"));
        state.transcript.push(everyone_entry("", "system"));
        state.transcript.push(everyone_entry("", "user"));
        assert_eq!(state.prune_everyone_entries(), 2);
        let left = everyone_in(&state);
        assert_eq!(left.len(), 3, "{left:?}");
    }

    #[test]
    fn everyone_tool_rows_append_chronologically_at_the_tail() {
        let mut state = ProductState::default();
        for (text, kind, task, at) in [
            ("first question", "user", "task-a", 1),
            ("working", "pending", "task-a", 2),
            ("second question", "user", "task-b", 3),
            ("read /etc/resolv.conf", "tool", "task-a", 4),
        ] {
            state.push_transcript(TranscriptEntry {
                conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
                kind: kind.into(),
                text: text.into(),
                task_id: task.into(),
                at,
                ..Default::default()
            });
        }
        let order: Vec<_> = state
            .transcript
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(
            order,
            [
                "first question",
                "working",
                "second question",
                "read /etc/resolv.conf"
            ]
        );
    }

    #[test]
    fn clearing_everyone_empties_the_timeline_only() {
        let mut state = ProductState::default();
        state.transcript.push(everyone_entry("", "user"));
        state.transcript.push(everyone_entry("t-1", "assistant"));
        state.transcript.push(TranscriptEntry {
            conversation_id: "chat-1".into(),
            ..everyone_entry("t-1", "assistant")
        });
        state
            .everyone_pending
            .insert("task:t-1".into(), "marble".into());
        assert_eq!(state.clear_everyone(), 2);
        assert_eq!(state.transcript.len(), 1);
        assert_eq!(state.transcript[0].conversation_id, "chat-1");
        assert!(state.everyone_pending.is_empty());
    }

    fn everyone_in(state: &ProductState) -> Vec<&TranscriptEntry> {
        state
            .transcript
            .iter()
            .filter(|entry| entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION)
            .collect()
    }
}
