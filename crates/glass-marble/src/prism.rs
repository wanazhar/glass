//! Prism protocol: several marbles working at once.
//!
//! One marble is one assistant, and one engine process runs one turn at a time.
//! That is the right shape for a person talking to an assistant, and the wrong
//! shape for handing the same question to four specialists at once. Prism is the
//! second shape: a roster of named marbles, each with its own role, glyph, colour,
//! workspace, conversation, and engine process, dispatched together like a hive
//! leaving the hive.
//!
//! What stays shared: the product document, the event bus, the approval inbox,
//! the cancel table, and the control layer. What is per marble: identity,
//! conversation, workspace root, and the engine process, because Core's runtime
//! protocol serialises turns inside one process and tells hosts to use separate
//! processes for concurrent agents.
//!
//! A marble is dispatched one turn at a time. Asking a marble that is already
//! working is refused rather than silently queued behind an engine nobody can
//! see, so presence never claims two things are happening in one place.

mod council;
mod routing;

use crate::attachments::{AttachmentRecord, AttachmentStore};
use crate::events::EventBus;
use crate::live::LiveStore;
use crate::state::{ProductState, TaskRecord, TranscriptEntry};
use crate::store::{self, StateStore};
use crate::threads::{GROUP_CONVERSATION, GroupAction, GroupThread, MemberSuggestion, Thread};
use crate::tools::{
    AgentTools, ToolOutcome, ToolRouter, WORKSPACE_LIST, WORKSPACE_READ, WORKSPACE_SEARCH,
    WORKSPACE_WRITE,
};
use crate::worker::{CancelRegistry, now_millis};
use crate::{
    ApprovalInbox, Conversation, HostPolicy, MarbleError, SteerDelivery, SteerRequest, TurnOptions,
    run_turn,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Marbles one host keeps. A roster is meant to be scanned, not paged.
pub const PRISM_LIMIT: usize = 32;
/// Longest accepted marble name.
pub const NAME_LIMIT: usize = 40;
/// Longest accepted role line.
pub const ROLE_LIMIT: usize = 80;
/// Longest accepted personality text.
pub const PERSONA_LIMIT: usize = 2000;
/// Glyphs the roster offers. Simple shapes read at sidebar size; the eyes and
/// the state motion are what make a marble recognisable rather than the outline.
pub const GLYPHS: [&str; 13] = [
    "circle", "hex", "shield", "drop", "star", "square", "diamond", "triangle", "capsule", "petal",
    "cross", "moon", "clover",
];
const BUILTIN_AVATARS: [(&str, &str, u16); 8] = [
    ("marble", "circle", 210),
    ("lead", "hex", 42),
    ("engineer", "square", 152),
    ("designer", "drop", 280),
    ("researcher", "star", 329),
    ("reviewer", "shield", 0),
    ("finance", "diamond", 105),
    ("shopper", "triangle", 180),
];
const AVATAR_HUE_GAP: u16 = 8;

fn builtin_avatar(id: &str) -> Option<(&'static str, u16)> {
    BUILTIN_AVATARS
        .iter()
        .find_map(|(agent, glyph, hue)| (*agent == id).then_some((*glyph, *hue)))
}

fn avatar_choices() -> impl Iterator<Item = String> {
    GLYPHS
        .into_iter()
        .map(str::to_owned)
        .chain((1..=PRISM_LIMIT).map(|index| format!("roster-{index}")))
}

fn reserved_avatars() -> (Vec<String>, Vec<u16>) {
    BUILTIN_AVATARS
        .iter()
        .map(|(_, glyph, hue)| (glyph.to_string(), *hue))
        .unzip()
}

fn available_avatar(glyph: String, hue: u16, glyphs: &[String], hues: &[u16]) -> (String, u16) {
    let glyph = if CHARACTER_GLYPHS.contains(&glyph.as_str()) {
        glyph
    } else if glyphs.contains(&glyph) {
        avatar_choices()
            .find(|candidate| !glyphs.contains(candidate))
            .expect("more glyphs than roster slots")
    } else {
        glyph
    };
    let distance = |candidate: u16| {
        hues.iter()
            .map(|used| {
                let distance = candidate.abs_diff(*used);
                distance.min(360 - distance)
            })
            .min()
            .unwrap_or(180)
    };
    let hue = if distance(hue) >= AVATAR_HUE_GAP {
        hue
    } else {
        (0..360)
            .max_by_key(|candidate| distance(*candidate))
            .unwrap()
    };
    (glyph, hue)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WhenToSpeak {
    Mentioned,
    #[default]
    Relevant,
    Always,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentCard {
    pub voice: String,
    pub model: String,
    pub when_to_speak: WhenToSpeak,
    pub tools: AgentTools,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<crate::control::AutonomySettings>,
    pub in_everyone: bool,
    pub max_tokens: Option<u32>,
    pub reasoning_budget: Option<u32>,
    pub image_input: Option<bool>,
    /// Contract token budget for one turn; zero means unlimited.
    pub max_tokens_per_turn: u64,
    /// Contract token budget per UTC day; zero means unlimited.
    pub max_tokens_per_day: u64,
}

fn role_prompt(name: &str, focus: &str) -> String {
    format!(
        "You are {name}. {focus} Use your specialty when it helps, but do what the task needs. Answer briefly by default. Reply to small talk without tools."
    )
}

fn template_card(when_to_speak: WhenToSpeak, native: &[&str], tools: &[&str]) -> AgentCard {
    AgentCard {
        when_to_speak,
        tools: AgentTools {
            native: native.iter().map(|name| (*name).into()).collect(),
            allowed: tools.iter().map(|name| (*name).into()).collect(),
            pebbles: None,
        },
        in_everyone: true,
        ..Default::default()
    }
}

/// The base Core kit every Marble holds: shell, web lookup, state and pebbles.
const BASE_NATIVE: &[&str] = &["bash", "web_search", "web_fetch", "state", "subagent"];
/// Host tools every built-in specialist holds beyond shell and browser.
const BASE_HOST_TOOLS: &[&str] = &[
    WORKSPACE_LIST,
    WORKSPACE_READ,
    WORKSPACE_SEARCH,
    WORKSPACE_WRITE,
    crate::tools::MARBLE_ASK,
    crate::tools::MARBLE_DELEGATE,
    crate::tools::ROUTINE_LIST,
    crate::tools::CONNECTOR_LIST,
    crate::tools::CONNECTOR_OAUTH_START,
    crate::tools::BROWSER_SIGN_IN_HANDOFF,
    crate::tools::MEMORY_RECALL,
    crate::tools::MEMORY_REMEMBER,
    crate::tools::TRANSCRIPT_SEARCH,
    crate::tools::USAGE_GET,
    crate::tools::TASK_CREATE,
    crate::tools::TASK_LIST,
    crate::tools::TASK_UPDATE,
    crate::tools::BOARD_UPDATE,
    crate::tools::COUNCIL_PROPOSE,
    crate::tools::COUNCIL_CRITIQUE,
    crate::tools::COUNCIL_VOTE,
    crate::tools::WORKER_LIST,
    crate::tools::WORKER_STEER,
    crate::tools::WORKER_STOP,
    crate::tools::CLI_START,
    crate::tools::CLI_SEND,
    crate::tools::CLI_READ,
    crate::tools::CLI_STATUS,
    crate::tools::CLI_STOP,
    crate::tools::CLI_LIST,
    crate::tools::PAGE_CREATE,
    crate::tools::PAGE_UPDATE,
    crate::tools::PAGE_LIST,
    crate::tools::CHART_CREATE,
    crate::tools::SCREEN_CAPTURE,
];
const AUTHORING_HOST_TOOLS: &[&str] = &[
    WORKSPACE_LIST,
    WORKSPACE_READ,
    WORKSPACE_SEARCH,
    WORKSPACE_WRITE,
    crate::tools::MARBLE_ASK,
    crate::tools::MARBLE_DELEGATE,
    crate::tools::ROUTINE_CREATE,
    crate::tools::ROUTINE_LIST,
    crate::tools::ROUTINE_UPDATE,
    crate::tools::ROUTINE_DELETE,
    crate::tools::SKILL_SAVE,
    crate::tools::SKILL_RUN,
    crate::tools::CONNECTOR_LIST,
    crate::tools::CONNECTOR_CALL,
    crate::tools::CONNECTOR_OAUTH_START,
    crate::tools::BROWSER_SIGN_IN_HANDOFF,
    crate::tools::MEMORY_RECALL,
    crate::tools::MEMORY_REMEMBER,
    crate::tools::TRANSCRIPT_SEARCH,
    crate::tools::USAGE_GET,
    crate::tools::TASK_CREATE,
    crate::tools::TASK_LIST,
    crate::tools::TASK_UPDATE,
    crate::tools::BOARD_UPDATE,
    crate::tools::COUNCIL_PROPOSE,
    crate::tools::COUNCIL_CRITIQUE,
    crate::tools::COUNCIL_VOTE,
    crate::tools::WORKER_LIST,
    crate::tools::WORKER_STEER,
    crate::tools::WORKER_STOP,
    crate::tools::CLI_START,
    crate::tools::CLI_SEND,
    crate::tools::CLI_READ,
    crate::tools::CLI_STATUS,
    crate::tools::CLI_STOP,
    crate::tools::CLI_LIST,
    crate::tools::CHANNEL_LIST,
    crate::tools::CHANNEL_DRAFT,
    crate::tools::CHANNEL_SEND,
    crate::tools::PAGE_CREATE,
    crate::tools::PAGE_UPDATE,
    crate::tools::PAGE_LIST,
    crate::tools::MEDIA_GENERATE_IMAGE,
    crate::tools::MEDIA_UPLOAD_DRIVE,
    crate::tools::CHART_CREATE,
    crate::tools::SCREEN_CAPTURE,
];
const LEAD_ALLOWED: &[&str] = &[
    WORKSPACE_LIST,
    WORKSPACE_READ,
    WORKSPACE_SEARCH,
    WORKSPACE_WRITE,
    crate::tools::MARBLE_ASK,
    crate::tools::MARBLE_HANDOFF,
    crate::tools::MARBLE_DELEGATE,
    crate::tools::COUNCIL_CONVENE,
    crate::tools::ROUTINE_CREATE,
    crate::tools::ROUTINE_LIST,
    crate::tools::ROUTINE_UPDATE,
    crate::tools::ROUTINE_DELETE,
    crate::tools::SKILL_SAVE,
    crate::tools::SKILL_RUN,
    crate::tools::CONNECTOR_LIST,
    crate::tools::CONNECTOR_CALL,
    crate::tools::CONNECTOR_OAUTH_START,
    crate::tools::BROWSER_SIGN_IN_HANDOFF,
    crate::tools::MEMORY_RECALL,
    crate::tools::MEMORY_REMEMBER,
    crate::tools::TRANSCRIPT_SEARCH,
    crate::tools::USAGE_GET,
    crate::tools::TASK_CREATE,
    crate::tools::TASK_LIST,
    crate::tools::TASK_UPDATE,
    crate::tools::BOARD_UPDATE,
    crate::tools::COUNCIL_PROPOSE,
    crate::tools::COUNCIL_CRITIQUE,
    crate::tools::COUNCIL_VOTE,
    crate::tools::COUNCIL_DECIDE,
    crate::tools::WORKER_LIST,
    crate::tools::WORKER_STEER,
    crate::tools::WORKER_STOP,
    crate::tools::CLI_START,
    crate::tools::CLI_SEND,
    crate::tools::CLI_READ,
    crate::tools::CLI_STATUS,
    crate::tools::CLI_STOP,
    crate::tools::CLI_LIST,
    crate::tools::CHANNEL_LIST,
    crate::tools::CHANNEL_DRAFT,
    crate::tools::CHANNEL_SEND,
    crate::tools::PAGE_CREATE,
    crate::tools::PAGE_UPDATE,
    crate::tools::PAGE_LIST,
    crate::tools::MEDIA_GENERATE_IMAGE,
    crate::tools::MEDIA_UPLOAD_DRIVE,
    crate::tools::CHART_CREATE,
    crate::tools::SCREEN_CAPTURE,
];

/// Built-in role access: (Core tools, Marble tools). Every role starts with
/// the base shell/browser/workspace kit; Lead alone hands off, while delegation
/// is held by the team and becomes visible to non-Leads inside group rounds.
pub(crate) fn role_tools(id: &str) -> Option<(Vec<String>, Vec<&'static str>)> {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect();
    let with_browser = |mut names: Vec<String>, access: &[&str]| {
        names.extend(access.iter().map(|name| (*name).to_string()));
        names
    };
    Some(match id {
        "lead" => (
            with_browser(
                owned(BASE_NATIVE),
                &[crate::tools::BROWSER_TOOLS, crate::tools::DESKTOP_CONTROL],
            ),
            LEAD_ALLOWED.to_vec(),
        ),
        "engineer" => (
            with_browser(owned(BASE_NATIVE), &[crate::tools::BROWSER_TOOLS]),
            AUTHORING_HOST_TOOLS.to_vec(),
        ),
        "marble" => (
            with_browser(
                crate::tools::CORE_TOOLS
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect(),
                &[crate::tools::BROWSER_TOOLS, crate::tools::DESKTOP_CONTROL],
            ),
            AUTHORING_HOST_TOOLS.to_vec(),
        ),
        "researcher" | "designer" => (
            with_browser(owned(BASE_NATIVE), &[crate::tools::BROWSER_TOOLS]),
            BASE_HOST_TOOLS.to_vec(),
        ),
        "shopper" => (
            with_browser(owned(BASE_NATIVE), &[crate::tools::BROWSER_TOOLS]),
            BASE_HOST_TOOLS.to_vec(),
        ),
        "reviewer" | "finance" => (
            with_browser(owned(BASE_NATIVE), &[crate::tools::BROWSER_TOOLS]),
            BASE_HOST_TOOLS.to_vec(),
        ),
        _ => return None,
    })
}

/// Build 27 gives every built-in role the base shell/browser/workspace kit;
/// build 28 introduces team-board coordination, build 29 lets non-Leads hold
/// delegation for peer orchestration inside group rounds, build 30 introduces
/// coding-CLI orchestration in the base Marble host kit, build 31 adds
/// durable channels, Pages, and provider-backed image generation, build 32 adds
/// host-mediated resumable Drive uploads, build 33 introduces structured
/// council artifacts, and build 34 adds usage/quota awareness. Older
/// built-in role cards receive capabilities that were impossible when those
/// cards were written; additive host features still follow the role-shape
/// comparison so capabilities an owner removed are not resurrected.
const TOOLS_VERSION: u8 = 34;
const CUSTOM_TOOLS_VERSION: u8 = 20;

const BUILD24_HOST_TOOLS: &[&str] = &[
    crate::tools::ROUTINE_CREATE,
    crate::tools::ROUTINE_LIST,
    crate::tools::ROUTINE_UPDATE,
    crate::tools::ROUTINE_DELETE,
    crate::tools::SKILL_SAVE,
    crate::tools::SKILL_RUN,
    crate::tools::CONNECTOR_LIST,
    crate::tools::CONNECTOR_CALL,
];
const BUILD25_HOST_TOOLS: &[&str] = &[
    crate::tools::CONNECTOR_OAUTH_START,
    crate::tools::BROWSER_SIGN_IN_HANDOFF,
    crate::tools::MEMORY_RECALL,
    crate::tools::MEMORY_REMEMBER,
    crate::tools::TRANSCRIPT_SEARCH,
];
const BUILD26_HOST_TOOLS: &[&str] = &[
    crate::tools::TASK_CREATE,
    crate::tools::TASK_LIST,
    crate::tools::TASK_UPDATE,
    crate::tools::WORKER_LIST,
    crate::tools::WORKER_STEER,
    crate::tools::WORKER_STOP,
];
const BUILD28_HOST_TOOLS: &[&str] = &[crate::tools::BOARD_UPDATE];

fn feature_host_tool(name: &str) -> bool {
    BUILD24_HOST_TOOLS.contains(&name)
        || BUILD25_HOST_TOOLS.contains(&name)
        || BUILD26_HOST_TOOLS.contains(&name)
        || BUILD28_HOST_TOOLS.contains(&name)
}

const BUILD30_HOST_TOOLS: &[&str] = &[
    crate::tools::CLI_START,
    crate::tools::CLI_SEND,
    crate::tools::CLI_READ,
    crate::tools::CLI_STATUS,
    crate::tools::CLI_STOP,
    crate::tools::CLI_LIST,
];
const BUILD31_HOST_TOOLS: &[&str] = &[
    crate::tools::CHANNEL_LIST,
    crate::tools::CHANNEL_DRAFT,
    crate::tools::CHANNEL_SEND,
    crate::tools::PAGE_CREATE,
    crate::tools::PAGE_UPDATE,
    crate::tools::PAGE_LIST,
    crate::tools::MEDIA_GENERATE_IMAGE,
];
const BUILD32_HOST_TOOLS: &[&str] = &[crate::tools::MEDIA_UPLOAD_DRIVE];
const BUILD33_COUNCIL_TOOLS: &[&str] = &[
    crate::tools::COUNCIL_PROPOSE,
    crate::tools::COUNCIL_CRITIQUE,
    crate::tools::COUNCIL_VOTE,
];
const BUILD34_HOST_TOOLS: &[&str] = &[crate::tools::USAGE_GET];

fn sorted_tool_names(tools: &[String]) -> Vec<&str> {
    let mut names: Vec<&str> = tools.iter().map(String::as_str).collect();
    names.sort_unstable();
    names
}

/// Tool access exactly as build 26 granted it. The migration compares against
/// this frozen shape so an owner-edited card is never mistaken for an old
/// default merely because it belongs to a built-in role.
fn legacy_v26_role_native(id: &str) -> Option<Vec<String>> {
    const LEGACY_READ_NATIVE: &[&str] = &["web_search", "web_fetch", "state", "subagent"];
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect();
    let with_access = |mut names: Vec<String>, access: &[&str]| {
        names.extend(access.iter().map(|name| (*name).to_string()));
        names
    };
    Some(match id {
        "lead" => with_access(owned(LEGACY_READ_NATIVE), &[crate::tools::DESKTOP_CONTROL]),
        "engineer" => with_access(owned(LEGACY_READ_NATIVE), &[crate::tools::BROWSER_TOOLS]),
        "marble" => with_access(
            crate::tools::CORE_TOOLS
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            &[crate::tools::BROWSER_TOOLS, crate::tools::DESKTOP_CONTROL],
        ),
        "researcher" | "designer" | "shopper" => {
            with_access(owned(LEGACY_READ_NATIVE), &[crate::tools::BROWSER_TOOLS])
        }
        "reviewer" | "finance" => owned(LEGACY_READ_NATIVE),
        _ => return None,
    })
}

fn legacy_v26_role_allowed(id: &str) -> Option<Vec<String>> {
    let (write, authoring, lead) = match id {
        "lead" => (false, true, true),
        "engineer" | "marble" => (true, true, false),
        "researcher" | "designer" | "shopper" | "reviewer" | "finance" => (false, false, false),
        _ => return None,
    };
    let mut tools = vec![
        WORKSPACE_LIST.to_string(),
        WORKSPACE_READ.to_string(),
        WORKSPACE_SEARCH.to_string(),
    ];
    if write {
        tools.push(WORKSPACE_WRITE.into());
    }
    tools.push(crate::tools::MARBLE_ASK.into());
    if lead {
        tools.push(crate::tools::MARBLE_HANDOFF.into());
        tools.push(crate::tools::MARBLE_DELEGATE.into());
    }
    if authoring {
        tools.extend(
            [
                crate::tools::ROUTINE_CREATE,
                crate::tools::ROUTINE_LIST,
                crate::tools::ROUTINE_UPDATE,
                crate::tools::ROUTINE_DELETE,
                crate::tools::SKILL_SAVE,
                crate::tools::SKILL_RUN,
                crate::tools::CONNECTOR_LIST,
                crate::tools::CONNECTOR_CALL,
            ]
            .map(str::to_string),
        );
    } else {
        tools.push(crate::tools::ROUTINE_LIST.into());
        tools.push(crate::tools::CONNECTOR_LIST.into());
    }
    tools.extend(
        [
            crate::tools::CONNECTOR_OAUTH_START,
            crate::tools::BROWSER_SIGN_IN_HANDOFF,
            crate::tools::MEMORY_RECALL,
            crate::tools::MEMORY_REMEMBER,
            crate::tools::TRANSCRIPT_SEARCH,
            crate::tools::TASK_CREATE,
            crate::tools::TASK_LIST,
            crate::tools::TASK_UPDATE,
            crate::tools::WORKER_LIST,
            crate::tools::WORKER_STEER,
            crate::tools::WORKER_STOP,
            crate::tools::CHART_CREATE,
            crate::tools::SCREEN_CAPTURE,
        ]
        .map(str::to_string),
    );
    Some(tools)
}

fn retired_core_desktop_tool(name: &str) -> bool {
    matches!(
        name,
        "desktop_status"
            | "desktop_screenshot"
            | "desktop_observe"
            | "desktop_act"
            | "desktop_input"
            | "desktop_launch_app"
            | "desktop_clipboard"
            | "desktop_windows"
            | "desktop_files"
            | "desktop_wait"
            | "desktop_record"
    )
}

pub(crate) fn retire_core_desktop_tools(card: &mut AgentCard) -> bool {
    let before = card.tools.native.len();
    card.tools
        .native
        .retain(|tool| !retired_core_desktop_tool(tool));
    before != card.tools.native.len()
}

impl AgentCard {
    pub(crate) fn validate(&mut self) -> Result<(), String> {
        self.tools.validate()?;
        if let Some(autonomy) = &mut self.autonomy {
            autonomy.normalize();
        }
        self.model = self.model.trim().to_owned();
        self.voice = self.voice.trim().to_owned();
        if self.model.chars().count() > 180 || self.voice.chars().count() > PERSONA_LIMIT {
            return Err("agent model or voice is too long".into());
        }
        Ok(())
    }
}

/// One named marble in the roster.
///
/// Identity is deliberately small: a name, a role, a shape, and a hue. State
/// lives on the same object because a person watching a roster reads "who is
/// this" and "what are they doing" in one glance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrismMarble {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
    /// One of [`GLYPHS`]; the surface falls back to `circle`.
    #[serde(default = "default_glyph")]
    pub glyph: String,
    /// Hue in degrees, so several marbles stay distinguishable at a glance.
    #[serde(default)]
    pub hue: u16,
    /// Workspace subdirectory this marble works in; empty means the host root.
    #[serde(default)]
    pub workspace: String,
    /// `idle`, `working`, `done`, or `blocked`.
    #[serde(default = "idle")]
    pub state: String,
    /// Durable conversation this marble keeps, so tomorrow is the same marble.
    #[serde(default)]
    pub conversation_id: String,
    /// Task of the turn it is running now, empty when it is not working.
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub last_at: u64,
    #[serde(default)]
    pub runs: u64,
    /// Last refusal or failure, kept so a blocked marble explains itself.
    #[serde(default)]
    pub last_error: String,
    /// Who this marble is, in its own words: the personality its turns adopt.
    /// Falls back to the one-line `role` when empty.
    #[serde(default)]
    pub persona: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<AgentCard>,
}

fn default_glyph() -> String {
    GLYPHS[0].to_string()
}

fn idle() -> String {
    "idle".to_string()
}

impl PrismMarble {
    /// Whether this marble is running a turn right now.
    pub fn is_working(&self) -> bool {
        self.state == "working"
    }

    pub(crate) fn in_everyone(&self) -> bool {
        self.card.as_ref().is_none_or(|card| card.in_everyone)
    }

    pub(crate) fn model(&self, fallback: &str) -> Option<String> {
        let model = self
            .card
            .as_ref()
            .map(|card| card.model.as_str())
            .filter(|model| !model.is_empty())
            .unwrap_or(fallback)
            .trim();
        (!model.is_empty()).then(|| model.to_owned())
    }
}

/// Durable roster plus what the swarm has done so far.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrismState {
    #[serde(default)]
    pub marbles: Vec<PrismMarble>,
    /// Dispatches that fanned out to more than one marble.
    #[serde(default)]
    pub swarms: u64,
    /// Individual marble turns admitted through Prism.
    #[serde(default)]
    pub dispatched: u64,
    /// The default assistant's own personality text, editable like a marble's.
    #[serde(default)]
    pub default_persona: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_card: Option<AgentCard>,
    #[serde(default)]
    template_installed: bool,
    #[serde(default)]
    tools_version: u8,
    /// Chats each marble is working in right now, one entry per turn; an empty
    /// entry is a turn whose new chat is not named yet. Not saved, because a
    /// restart ends every turn.
    #[serde(skip)]
    turns: std::collections::BTreeMap<String, Vec<String>>,
}

impl PrismState {
    /// Whether a marble cannot take a turn in `chat` now: a turn is already
    /// running in that chat, or every one of its engines is busy.
    pub(crate) fn busy_in(&self, id: &str, chat: &str) -> bool {
        self.turns.get(id).is_some_and(|chats| {
            chats.len() >= MARBLE_ENGINES || (!chat.is_empty() && chats.iter().any(|c| c == chat))
        })
    }

    /// Whether a turn is running in this marble chat.
    fn chat_running(&self, id: &str, chat: &str) -> bool {
        !chat.is_empty()
            && self
                .turns
                .get(id)
                .is_some_and(|chats| chats.iter().any(|c| c == chat))
    }

    fn claim_turn(&mut self, id: &str, chat: &str) {
        self.turns
            .entry(id.to_string())
            .or_default()
            .push(chat.to_string());
    }

    fn release_turn(&mut self, id: &str, chat: &str) {
        if let Some(chats) = self.turns.get_mut(id) {
            if let Some(index) = chats.iter().position(|c| c == chat) {
                chats.remove(index);
            }
            if chats.is_empty() {
                self.turns.remove(id);
            }
        }
    }

    /// Bring saved cards to the current access model: built-in role-shaped
    /// cards gain missing host capabilities, while owner-customized cards keep
    /// their deliberate restrictions.
    fn upgrade_tools(&mut self) -> bool {
        if self.tools_version >= TOOLS_VERSION {
            return false;
        }
        let starting_version = self.tools_version;
        let custom_lists = starting_version >= CUSTOM_TOOLS_VERSION;
        let upgrade = |id: &str, card: &mut AgentCard| {
            let had_core_desktop = card
                .tools
                .native
                .iter()
                .any(|tool| retired_core_desktop_tool(tool));
            retire_core_desktop_tools(card);
            if had_core_desktop && !card.tools.desktop() {
                card.tools.native.push(crate::tools::DESKTOP_CONTROL.into());
            }
            let original_allowed = card.tools.allowed.clone();
            if let Some((native, allowed)) = role_tools(id) {
                if custom_lists {
                    // Builds 22 and 23 introduced host-mediated browser and
                    // desktop access. They apply only when crossing those
                    // versions; rerunning them on every later upgrade would
                    // resurrect capabilities an owner deliberately removed.
                    if starting_version < 22 {
                        let additions: &[&str] = match id {
                            "lead" => &[crate::tools::DESKTOP_CONTROL],
                            "engineer" | "marble" | "researcher" | "designer" | "shopper" => {
                                &[crate::tools::BROWSER_TOOLS]
                            }
                            _ => &[],
                        };
                        for tool in additions {
                            if !card.tools.native.iter().any(|existing| existing == tool) {
                                card.tools.native.push((*tool).into());
                            }
                        }
                    }
                    if starting_version < 23 && id == "marble" && !card.tools.desktop() {
                        card.tools.native.push(crate::tools::DESKTOP_CONTROL.into());
                    }
                    // Only role-shaped cards receive new privileged capability
                    // families automatically. A card whose owner deliberately
                    // removed tools is customization, not an old default.
                    let mut legacy_allowed_full =
                        legacy_v26_role_allowed(id).unwrap_or_else(|| {
                            allowed.iter().map(|tool| (*tool).to_string()).collect()
                        });
                    if starting_version >= 27
                        && original_allowed.iter().any(|tool| tool == WORKSPACE_WRITE)
                        && !legacy_allowed_full
                            .iter()
                            .any(|tool| tool == WORKSPACE_WRITE)
                    {
                        legacy_allowed_full.push(WORKSPACE_WRITE.into());
                    }

                    let legacy_allowed: Vec<String> = legacy_allowed_full
                        .iter()
                        .filter(|tool| !feature_host_tool(tool))
                        .cloned()
                        .collect();
                    let current_without_feature_tools: Vec<String> = original_allowed
                        .iter()
                        .filter(|tool| !feature_host_tool(tool))
                        .cloned()
                        .collect();
                    let allowed_is_role_shaped = sorted_tool_names(&current_without_feature_tools)
                        == sorted_tool_names(&legacy_allowed);
                    if allowed_is_role_shaped {
                        for (introduced, additions) in [
                            (24, BUILD24_HOST_TOOLS),
                            (25, BUILD25_HOST_TOOLS),
                            (26, BUILD26_HOST_TOOLS),
                            (28, BUILD28_HOST_TOOLS),
                        ] {
                            if starting_version >= introduced {
                                continue;
                            }
                            for tool in additions {
                                if allowed.contains(tool)
                                    && !card.tools.allowed.iter().any(|existing| existing == tool)
                                {
                                    card.tools.allowed.push((*tool).into());
                                }
                            }
                        }
                    }
                    // Capabilities missing because of the old role split are
                    // added independently of other customizations: their absence
                    // cannot be an owner restriction when the old role never
                    // offered them. Capabilities the old role did offer stay
                    // removed when the owner took them away.
                    let legacy_native = legacy_v26_role_native(id).unwrap_or_default();
                    for tool in ["bash", crate::tools::BROWSER_TOOLS] {
                        let legacy_offered = legacy_native.iter().any(|existing| existing == tool);
                        if !legacy_offered
                            && !card.tools.native.iter().any(|existing| existing == tool)
                        {
                            card.tools.native.push(tool.into());
                        }
                    }
                    let legacy_offered_write = legacy_allowed_full
                        .iter()
                        .any(|tool| tool == WORKSPACE_WRITE);
                    if !legacy_offered_write && !card.tools.allows(WORKSPACE_WRITE) {
                        card.tools.allowed.push(WORKSPACE_WRITE.into());
                    }
                } else {
                    card.tools.native = native;
                    card.tools.allowed = allowed.iter().map(|name| (*name).into()).collect();
                }
                // Coding-CLI orchestration did not exist before build 30,
                // so its absence on an older built-in role card cannot be
                // an owner-deliberate restriction even when other tools were
                // customized. After build 30 the migration no longer runs,
                // so later removals remain decisive.
                if starting_version < 30 {
                    for tool in BUILD30_HOST_TOOLS {
                        if !card.tools.allowed.iter().any(|existing| existing == tool) {
                            card.tools.allowed.push((*tool).into());
                        }
                    }
                }
                // Channels, Pages, and provider-backed image generation did
                // not exist in the role templates before build 31. Grant them
                // only when the post-migration card still exactly matches its
                // built-in role shape, so an owner-customized roster is not
                // given external output or provider-spend capabilities.
                if starting_version < 31 {
                    let expected_before_build31: Vec<String> = allowed
                        .iter()
                        .filter(|tool| {
                            !BUILD31_HOST_TOOLS.contains(tool)
                                && !BUILD32_HOST_TOOLS.contains(tool)
                                && !BUILD33_COUNCIL_TOOLS.contains(tool)
                                && !BUILD34_HOST_TOOLS.contains(tool)
                        })
                        .map(|tool| (*tool).to_string())
                        .collect();
                    let current_before_build31: Vec<String> = card
                        .tools
                        .allowed
                        .iter()
                        .filter(|tool| {
                            !BUILD31_HOST_TOOLS.contains(&tool.as_str())
                                && !BUILD32_HOST_TOOLS.contains(&tool.as_str())
                                && !BUILD33_COUNCIL_TOOLS.contains(&tool.as_str())
                                && !BUILD34_HOST_TOOLS.contains(&tool.as_str())
                        })
                        .cloned()
                        .collect();
                    if sorted_tool_names(&current_before_build31)
                        == sorted_tool_names(&expected_before_build31)
                    {
                        for tool in BUILD31_HOST_TOOLS {
                            if allowed.contains(tool)
                                && !card.tools.allowed.iter().any(|existing| existing == tool)
                            {
                                card.tools.allowed.push((*tool).into());
                            }
                        }
                    }
                }
                // Resumable Drive upload is an external write capability added
                // after image generation. The same exact role-shape comparison
                // keeps owner-customized cards from silently gaining it.
                if starting_version < 32 {
                    let expected_before_build32: Vec<String> = allowed
                        .iter()
                        .filter(|tool| {
                            !BUILD32_HOST_TOOLS.contains(tool)
                                && !BUILD33_COUNCIL_TOOLS.contains(tool)
                                && !BUILD34_HOST_TOOLS.contains(tool)
                        })
                        .map(|tool| (*tool).to_string())
                        .collect();
                    let current_before_build32: Vec<String> = card
                        .tools
                        .allowed
                        .iter()
                        .filter(|tool| {
                            !BUILD32_HOST_TOOLS.contains(&tool.as_str())
                                && !BUILD33_COUNCIL_TOOLS.contains(&tool.as_str())
                                && !BUILD34_HOST_TOOLS.contains(&tool.as_str())
                        })
                        .cloned()
                        .collect();
                    if sorted_tool_names(&current_before_build32)
                        == sorted_tool_names(&expected_before_build32)
                    {
                        for tool in BUILD32_HOST_TOOLS {
                            if allowed.contains(tool)
                                && !card.tools.allowed.iter().any(|existing| existing == tool)
                            {
                                card.tools.allowed.push((*tool).into());
                            }
                        }
                    }
                }
                // Council artifact tools were impossible before build 33. They
                // are low-privilege writes scoped to the exact hidden council
                // turn, so every built-in role that may sit on a council gets
                // them; convening and deciding remain Lead-only.
                if starting_version < 33 {
                    for tool in BUILD33_COUNCIL_TOOLS {
                        if !card.tools.allowed.iter().any(|existing| existing == tool) {
                            card.tools.allowed.push((*tool).into());
                        }
                    }
                    if id == "lead" {
                        for tool in [crate::tools::COUNCIL_CONVENE, crate::tools::COUNCIL_DECIDE] {
                            if !card.tools.allows(tool) {
                                card.tools.allowed.push(tool.into());
                            }
                        }
                    }
                }
                // Usage awareness is read-only but did not exist before build
                // 34, so the same exact role-shape comparison decides whether
                // an uncustomized built-in card receives it.
                if starting_version < 34 {
                    let expected_before_build34: Vec<String> = allowed
                        .iter()
                        .filter(|tool| !BUILD34_HOST_TOOLS.contains(tool))
                        .map(|tool| (*tool).to_string())
                        .collect();
                    let current_before_build34: Vec<String> = card
                        .tools
                        .allowed
                        .iter()
                        .filter(|tool| !BUILD34_HOST_TOOLS.contains(&tool.as_str()))
                        .cloned()
                        .collect();
                    if sorted_tool_names(&current_before_build34)
                        == sorted_tool_names(&expected_before_build34)
                    {
                        for tool in BUILD34_HOST_TOOLS {
                            if allowed.contains(tool)
                                && !card.tools.allowed.iter().any(|existing| existing == tool)
                            {
                                card.tools.allowed.push((*tool).into());
                            }
                        }
                    }
                }
            } else if !card.tools.allows(crate::tools::MARBLE_ASK) {
                card.tools.allowed.push(crate::tools::MARBLE_ASK.into());
            }
            // Delegation was impossible for a non-Lead before build 29, so its
            // absence there cannot be a deliberate owner restriction. Lead's
            // existing grants are left untouched because removal did have an
            // effect outside group rounds.
            if starting_version < 29
                && id != "lead"
                && !card.tools.allows(crate::tools::MARBLE_DELEGATE)
            {
                card.tools
                    .allowed
                    .push(crate::tools::MARBLE_DELEGATE.into());
            }
            let _ = card.tools.validate();
        };
        for agent in &mut self.marbles {
            if let Some(card) = agent.card.as_mut() {
                upgrade(&agent.id, card);
            }
        }
        if let Some(card) = self.default_card.as_mut() {
            upgrade("marble", card);
        }
        self.tools_version = TOOLS_VERSION;
        true
    }

    pub fn install_template(&mut self) -> bool {
        if self.template_installed && self.get("lead").is_some() {
            let upgraded = self.upgrade_tools();
            return self.normalize_avatars() || upgraded;
        }
        for agent in &mut self.marbles {
            if agent.card.is_none() {
                agent.card = Some(AgentCard {
                    tools: AgentTools {
                        native: crate::tools::all_native_tools(),
                        allowed: ToolRouter::catalog()
                            .into_iter()
                            .map(|tool| tool.name)
                            .filter(|name| name.as_str() != crate::tools::MARBLE_HANDOFF)
                            .collect(),
                        pebbles: None,
                    },
                    in_everyone: true,
                    ..Default::default()
                });
            }
        }
        if self.default_persona.is_empty() {
            self.default_persona = role_prompt(
                "the generalist companion",
                "Answer everyday questions and handle light tasks directly. Ask only when a person-only decision blocks progress.",
            );
        }
        self.default_card.get_or_insert_with(|| {
            let (native, tools) = role_tools("marble").expect("the default role exists");
            let native: Vec<&str> = native.iter().map(String::as_str).collect();
            template_card(WhenToSpeak::Relevant, &native, &tools)
        });
        for (id, name, role, glyph, hue, focus, speak) in [
            (
                "lead",
                "Lead",
                "Plans work and closes group threads",
                "hex",
                42,
                "Use your own tools for simple work. When a team helps, set the order, give each specialist a distinct assignment, and close with the decision and what is done. Suggest rather than add members.",
                WhenToSpeak::Always,
            ),
            (
                "engineer",
                "Engineer",
                "Writes code and fixes defects",
                "square",
                145,
                "Read the relevant code before changing it, make focused fixes, and report which tests actually ran.",
                WhenToSpeak::Relevant,
            ),
            (
                "designer",
                "Designer",
                "Designs and reviews interfaces",
                "drop",
                265,
                "Lead with hierarchy, accessibility and interaction review, and do the implementation or inspection the task needs. State which screens you actually checked.",
                WhenToSpeak::Relevant,
            ),
            (
                "researcher",
                "Researcher",
                "Finds and checks sources",
                "star",
                32,
                "Prefer primary sources, verify claims across sources and distinguish evidence from inference. Cite sources you actually checked.",
                WhenToSpeak::Relevant,
            ),
            (
                "reviewer",
                "Reviewer",
                "Reviews work and reports what was verified",
                "shield",
                152,
                "Look for concrete regressions and missing tests. When asked to review, state what you verified and what remains uncertain; when asked to fix, make the fix.",
                WhenToSpeak::Relevant,
            ),
            (
                "finance",
                "Finance",
                "Reviews costs, budgets and spending",
                "hex",
                44,
                "Show units and assumptions and distinguish estimates from actual costs. Purchases and financial commitments go through the payment approval.",
                WhenToSpeak::Mentioned,
            ),
            (
                "shopper",
                "Shopper",
                "Finds and compares products",
                "drop",
                277,
                "Compare a small number of products against the user's constraints. State price, currency and uncertainty. Place orders only through the payment approval card.",
                WhenToSpeak::Mentioned,
            ),
        ] {
            if self.get(id).is_some() || (self.template_installed && id != "lead") {
                continue;
            }
            let taken = |name: &str| {
                self.marbles
                    .iter()
                    .any(|agent| agent.name.eq_ignore_ascii_case(name))
            };
            let name = if !taken(name) {
                name.to_string()
            } else if id != "lead" {
                continue;
            } else {
                std::iter::once("Lead (built-in)".to_string())
                    .chain((2..).map(|number| format!("Lead (built-in {number})")))
                    .find(|name| !taken(name))
                    .expect("the roster is finite")
            };
            if self
                .add(&name, role, glyph, hue, "", &role_prompt(&name, focus))
                .is_ok()
            {
                let agent = self.marbles.last_mut().expect("just added");
                agent.id = id.into();
                let (native, tools) = role_tools(id).expect("every template role has tools");
                let native: Vec<&str> = native.iter().map(String::as_str).collect();
                agent.card = Some(template_card(speak, &native, &tools));
            }
        }
        self.template_installed = true;
        self.tools_version = TOOLS_VERSION;
        self.normalize_avatars();
        true
    }

    fn normalize_avatars(&mut self) -> bool {
        let (mut glyphs, mut hues) = reserved_avatars();
        let mut changed = false;
        for agent in &mut self.marbles {
            let look = if let Some((glyph, hue)) = builtin_avatar(&agent.id) {
                (glyph.to_string(), hue)
            } else {
                let glyph = valid_glyph(&agent.glyph).unwrap_or_else(|_| default_glyph());
                let look = available_avatar(glyph, agent.hue.min(359), &glyphs, &hues);
                glyphs.push(look.0.clone());
                hues.push(look.1);
                look
            };
            changed |= agent.glyph != look.0 || agent.hue != look.1;
            (agent.glyph, agent.hue) = look;
        }
        changed
    }

    fn custom_avatar(&self, glyph: String, hue: u16, excluding: Option<&str>) -> (String, u16) {
        let (mut glyphs, mut hues) = reserved_avatars();
        for agent in &self.marbles {
            if Some(agent.id.as_str()) != excluding && builtin_avatar(&agent.id).is_none() {
                glyphs.push(agent.glyph.clone());
                hues.push(agent.hue.min(359));
            }
        }
        available_avatar(glyph, hue.min(359), &glyphs, &hues)
    }

    pub fn get(&self, id: &str) -> Option<&PrismMarble> {
        self.marbles.iter().find(|marble| marble.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut PrismMarble> {
        self.marbles.iter_mut().find(|marble| marble.id == id)
    }

    /// The marble that keeps a conversation, if the roster owns it.
    ///
    /// This is what lets any surface continue a marble's chat: the engine that
    /// created a session is the only one that can resume it, so a message is
    /// routed to the owner rather than submitted to whichever engine happens to
    /// be serving the composer.
    pub fn owner_of(&self, conversation_id: &str) -> Option<&PrismMarble> {
        if conversation_id.is_empty() {
            return None;
        }
        self.marbles
            .iter()
            .find(|marble| marble.conversation_id == conversation_id)
    }

    /// Clear turns a previous process left looking busy.
    ///
    /// A dispatched marble is marked `working` before its engine starts, and the
    /// document is durable, so a crash mid-swarm used to leave that marble
    /// `working` forever — every later dispatch refused with "already working"
    /// and no way to clear it from a surface. On start each one becomes blocked
    /// with the reason, keeps its conversation, and is dispatchable again.
    pub fn recover_interrupted(&mut self) -> usize {
        let mut recovered = 0usize;
        for marble in &mut self.marbles {
            if !marble.is_working() {
                continue;
            }
            marble.state = "blocked".to_string();
            marble.task_id.clear();
            marble.last_error = format!(
                "{} stopped when the host restarted. Its conversation is kept; dispatch again to \
                 continue.",
                marble.name
            );
            marble.last_at = now_millis();
            recovered += 1;
        }
        recovered
    }

    /// Add one marble, refusing anything a roster cannot show legibly.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        name: &str,
        role: &str,
        glyph: &str,
        hue: u16,
        workspace: &str,
        persona: &str,
    ) -> Result<&PrismMarble, String> {
        if self.marbles.len() >= PRISM_LIMIT {
            return Err(format!(
                "the roster holds at most {PRISM_LIMIT} marbles; remove one first"
            ));
        }
        let name = valid_name(name)?;
        let role = valid_role(role)?;
        if self
            .marbles
            .iter()
            .any(|marble| marble.name.eq_ignore_ascii_case(&name))
        {
            return Err(format!("a marble is already named {name}"));
        }
        let (glyph, hue) = self.custom_avatar(valid_glyph(glyph)?, hue, None);
        let workspace = valid_workspace(workspace)?;
        let marble = PrismMarble {
            id: next_marble_id(),
            name,
            role,
            glyph,
            hue,
            workspace,
            state: idle(),
            conversation_id: String::new(),
            task_id: String::new(),
            last_at: now_millis(),
            runs: 0,
            last_error: String::new(),
            persona: valid_persona(persona)?,
            card: None,
        };
        self.marbles.push(marble);
        Ok(self
            .marbles
            .last()
            .expect("the marble was just pushed onto the roster"))
    }

    /// The default assistant as a roster entry: fixed id `marble`, fixed
    /// shape, editable personality. Its chats are the ordinary conversation
    /// list, not a marble-owned conversation.
    pub fn default_marble(&self) -> PrismMarble {
        PrismMarble {
            id: "marble".to_string(),
            name: "Marble".to_string(),
            role: "The default assistant".to_string(),
            glyph: GLYPHS[0].to_string(),
            hue: 210,
            workspace: String::new(),
            state: idle(),
            conversation_id: String::new(),
            task_id: String::new(),
            last_at: 0,
            runs: self.dispatched,
            last_error: String::new(),
            persona: self.default_persona.clone(),
            card: self.default_card.clone(),
        }
    }

    /// Change who a marble is without losing its conversation. Returns whether
    /// the identity the engine was told about changed: a new persona only
    /// reaches the model through a fresh conversation, so the caller drops the
    /// marble's engine when this reports `true`. The default assistant
    /// (`"marble"`) only takes a persona — its shape is fixed.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        id: &str,
        name: Option<&str>,
        role: Option<&str>,
        glyph: Option<&str>,
        hue: Option<u16>,
        workspace: Option<&str>,
        persona: Option<&str>,
    ) -> Result<bool, String> {
        // Validate against the whole roster before mutating, so a bad edit
        // cannot leave the marble half-renamed.
        let name = match name {
            Some(name) => Some(valid_name(name)?),
            None => None,
        };
        if let Some(name) = &name
            && self
                .marbles
                .iter()
                .any(|marble| marble.id != id && marble.name.eq_ignore_ascii_case(name))
        {
            return Err(format!("a marble is already named {name}"));
        }
        let role = role.map(valid_role).transpose()?;
        let glyph = glyph.map(valid_glyph).transpose()?;
        let workspace = workspace.map(valid_workspace).transpose()?;
        let persona = persona.map(valid_persona).transpose()?;
        if id == "marble" {
            if name.is_some()
                || role.is_some()
                || glyph.is_some()
                || hue.is_some()
                || workspace.is_some()
            {
                return Err("the default assistant only changes its personality".into());
            }
            let changed = persona
                .as_ref()
                .is_some_and(|persona| self.default_persona != *persona);
            if let Some(persona) = persona {
                self.default_persona = persona;
            }
            return Ok(changed);
        }
        let agent = self.get(id).ok_or("unknown marble")?;
        let look = if glyph.is_some() || hue.is_some() {
            Some(if let Some((glyph, hue)) = builtin_avatar(id) {
                (glyph.to_string(), hue)
            } else {
                self.custom_avatar(
                    glyph.unwrap_or_else(|| agent.glyph.clone()),
                    hue.unwrap_or(agent.hue),
                    Some(id),
                )
            })
        } else {
            None
        };
        let mut identity_changed = false;
        let marble = self
            .find_mut(id)
            .ok_or_else(|| "unknown marble".to_string())?;
        if let Some(name) = name {
            identity_changed |= marble.name != name;
            marble.name = name;
        }
        if let Some(role) = role {
            marble.role = role;
        }
        if let Some(persona) = persona {
            identity_changed |= marble.persona != persona;
            marble.persona = persona;
        }
        if let Some(look) = look {
            (marble.glyph, marble.hue) = look;
        }
        if let Some(workspace) = workspace {
            // A different workspace is a different job, so the conversation does
            // not follow it: the next turn starts where the marble now works.
            if marble.workspace != workspace {
                marble.conversation_id.clear();
                marble.task_id.clear();
                marble.state = idle();
            }
            marble.workspace = workspace;
        }
        marble.last_at = now_millis();
        Ok(identity_changed)
    }

    /// Drop the conversation identity an edited marble was known by, keeping
    /// the transcript rows behind it. The next dispatch starts a fresh engine
    /// session that hears the new persona. The default assistant has no
    /// marble-owned conversation to drop.
    pub fn restart_conversation(&mut self, id: &str) {
        if let Some(marble) = self.find_mut(id) {
            marble.conversation_id.clear();
            marble.task_id.clear();
            marble.state = idle();
        }
    }

    /// Whether one marble may leave the roster. The server checks this before
    /// stopping engines so a rejected removal cannot interrupt work it then
    /// refuses to remove.
    pub(crate) fn check_removal(&self, id: &str) -> Result<(), String> {
        if id == "lead" {
            return Err("Lead is required in group chats".into());
        }
        if !self.marbles.iter().any(|marble| marble.id == id) {
            return Err("unknown marble".into());
        }
        Ok(())
    }

    /// Remove one marble; returns the conversation it owned, if any.
    pub fn remove(&mut self, id: &str) -> Result<String, String> {
        self.check_removal(id)?;
        let index = self
            .marbles
            .iter()
            .position(|marble| marble.id == id)
            .ok_or_else(|| "unknown marble".to_string())?;
        Ok(self.marbles.remove(index).conversation_id)
    }

    /// Mark one marble as running a turn. Callers validate first.
    fn mark_dispatched(&mut self, id: &str, conversation_id: &str) {
        if let Some(marble) = self.find_mut(id) {
            marble.state = "working".to_string();
            marble.task_id.clear();
            marble.last_at = now_millis();
            marble.runs = marble.runs.saturating_add(1);
            marble.last_error.clear();
            if !conversation_id.is_empty() {
                marble.conversation_id = conversation_id.to_string();
            }
            self.dispatched = self.dispatched.saturating_add(1);
        }
    }

    /// Record which durable task now carries one marble's turn.
    fn note_task(&mut self, id: &str, conversation_id: &str, task_id: &str) {
        if let Some(marble) = self.find_mut(id) {
            if !conversation_id.is_empty()
                && !crate::everyone::is_thread_scoped_session(conversation_id)
            {
                marble.conversation_id = conversation_id.to_string();
            }
            marble.task_id = task_id.to_string();
            marble.state = "working".to_string();
            marble.last_at = now_millis();
        }
    }

    /// Settle one marble's turn.
    fn note_settled(&mut self, id: &str, status: &str, error: &str) {
        if let Some(marble) = self.find_mut(id) {
            marble.task_id.clear();
            marble.state = if status == "failed" {
                "blocked".to_string()
            } else {
                "done".to_string()
            };
            marble.last_at = now_millis();
            if !error.is_empty() {
                marble.last_error = error.chars().take(280).collect();
            }
        }
    }

    /// Roster document served by `/api/prism` and embedded in `/api/state`.
    pub fn document(&self) -> Value {
        let mut marbles = vec![{
            let mut entry =
                serde_json::to_value(self.default_marble()).unwrap_or_else(|_| json!({}));
            entry["isDefault"] = json!(true);
            entry
        }];
        marbles.extend(self.marbles.iter().map(|marble| {
            let mut entry = serde_json::to_value(marble).unwrap_or_else(|_| json!({}));
            entry["isDefault"] = json!(false);
            entry
        }));
        json!({
            "marbles": marbles,
            "limit": PRISM_LIMIT,
            "glyphs": GLYPHS,
            "swarms": self.swarms,
            "dispatched": self.dispatched,
            "working": self.marbles.iter().filter(|m| m.is_working()).count(),
            "protocol": "prism",
        })
    }

    /// Small block for the presence document.
    pub fn summary(&self) -> Value {
        json!({
            "marbles": self.marbles.len(),
            "working": self.marbles.iter().filter(|m| m.is_working()).count(),
            "idle": self
                .marbles
                .iter()
                .filter(|m| !m.is_working() && m.state != "blocked")
                .count(),
            "blocked": self.marbles.iter().filter(|m| m.state == "blocked").count(),
            "swarms": self.swarms,
            "dispatched": self.dispatched,
        })
    }
}

fn next_marble_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("marble-{:x}-{sequence:x}", now_millis())
}

fn valid_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a marble needs a name".into());
    }
    if name.chars().count() > NAME_LIMIT {
        return Err(format!("a name is at most {NAME_LIMIT} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("a name cannot contain control characters".into());
    }
    Ok(name.to_string())
}

fn valid_persona(persona: &str) -> Result<String, String> {
    let persona = persona.trim();
    if persona.chars().count() > PERSONA_LIMIT {
        return Err(format!(
            "a personality is at most {PERSONA_LIMIT} characters"
        ));
    }
    Ok(persona.to_string())
}

fn valid_role(role: &str) -> Result<String, String> {
    let role = role.trim();
    if role.chars().count() > ROLE_LIMIT {
        return Err(format!("a role is at most {ROLE_LIMIT} characters"));
    }
    Ok(role.to_string())
}

const CHARACTER_GLYPHS: [&str; 7] = [
    "marble",
    "dietrich",
    "ada",
    "lead",
    "engineer",
    "designer",
    "researcher",
];

fn valid_glyph(glyph: &str) -> Result<String, String> {
    let glyph = glyph.trim();
    if glyph.is_empty() {
        return Ok(default_glyph());
    }
    let generated = glyph.strip_prefix("roster-").is_some_and(|suffix| {
        suffix
            .parse::<usize>()
            .is_ok_and(|index| (1..=PRISM_LIMIT).contains(&index) && suffix == index.to_string())
    });
    if !GLYPHS.contains(&glyph) && !CHARACTER_GLYPHS.contains(&glyph) && !generated {
        return Err(format!("unknown glyph {glyph}: use {}", GLYPHS.join(", ")));
    }
    Ok(glyph.to_string())
}

/// A workspace is a relative path inside the host workspace, never a way out.
fn valid_workspace(workspace: &str) -> Result<String, String> {
    let raw = workspace.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    // Checked before trimming: an absolute path must be refused, not quietly
    // rewritten into a relative one that points somewhere else.
    if Path::new(raw).is_absolute() {
        return Err("a marble workspace is relative to the host workspace".into());
    }
    let workspace = raw.trim_end_matches('/');
    if workspace.is_empty() {
        return Ok(String::new());
    }
    let path = Path::new(workspace);
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => return Err("a marble workspace may not leave the host workspace".into()),
        }
    }
    Ok(workspace.to_string())
}

/// Why a dispatch was refused, in the shape the HTTP surface reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRefusal {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> DispatchRefusal {
    DispatchRefusal {
        status,
        code,
        message: message.into(),
    }
}

/// Check a dispatch against the roster before anything is started.
///
/// This is the whole admission decision, kept separate from the work so it can
/// be reasoned about — and tested — without an engine process.
pub fn plan_dispatch(
    state: &ProductState,
    text: &str,
    requested: Option<&[String]>,
) -> Result<Vec<PrismMarble>, DispatchRefusal> {
    plan_dispatch_with_media(state, text, requested, &[], None)
}

fn plan_dispatch_with_media(
    state: &ProductState,
    text: &str,
    requested: Option<&[String]>,
    attachments: &[AttachmentRecord],
    conversation: Option<&str>,
) -> Result<Vec<PrismMarble>, DispatchRefusal> {
    if text.trim().is_empty() && attachments.is_empty() {
        return Err(refuse(400, "empty_prompt", "a dispatch needs a prompt"));
    }
    if state.control.paused {
        return Err(refuse(
            409,
            "admission_paused",
            "admission is paused; resume the queue before dispatching a swarm",
        ));
    }
    if state.prism.marbles.is_empty() {
        return Err(refuse(
            400,
            "no_marbles",
            "add a marble to the roster before dispatching",
        ));
    }
    let chosen: Vec<&PrismMarble> = match requested {
        Some(ids) if !ids.is_empty() => {
            let mut picked = Vec::with_capacity(ids.len());
            for id in ids {
                let marble = state
                    .prism
                    .get(id)
                    .ok_or_else(|| refuse(404, "unknown_marble", format!("unknown marble {id}")))?;
                picked.push(marble);
            }
            picked
        }
        _ => state.prism.marbles.iter().collect(),
    };
    for marble in &chosen {
        if state
            .prism
            .busy_in(&marble.id, conversation.unwrap_or(&marble.conversation_id))
        {
            return Err(refuse(
                409,
                "marble_busy",
                format!("{} is already working; let it finish", marble.name),
            ));
        }
    }
    Ok(chosen.into_iter().cloned().collect())
}

/// One dispatched marble turn, as reported to the surface that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrismDispatch {
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub swarm: bool,
}

/// Effector for the HTTP layer: the pool only needs to say what it launched.
impl PrismDispatch {
    pub fn document(&self) -> Value {
        json!({
            "dispatched": self.ids,
            "marbles": self.names,
            "swarm": self.swarm,
        })
    }
}

/// Everything the pool needs to start a marble's engine.
pub struct PrismPoolParts {
    /// Recipe for one engine process, built fresh per marble.
    pub factory: Arc<dyn Fn() -> Command + Send + Sync>,
    /// Core binary used for bounded host operations that must keep provider
    /// credentials inside Core, such as image generation.
    pub core_binary: Option<PathBuf>,
    /// Host workspace; a marble's own workspace is resolved inside it.
    pub cwd: PathBuf,
    /// Root for per-marble engine session directories.
    pub sessions: PathBuf,
    pub state: Arc<Mutex<ProductState>>,
    pub store: Option<Arc<StateStore>>,
    /// In-flight journal, so a swarm that dies mid-turn keeps its partial reply.
    pub live: LiveStore,
    pub events: EventBus,
    /// Shared with the turn worker, so one stop cancels a swarm too.
    pub cancels: CancelRegistry,
    pub approvals: ApprovalInbox,
    pub timeout: Duration,
}

/// A routine firing carried through a dispatch, so a marble-engine turn keeps
/// the same delivery rules and ledger settlement it would have in the worker.
#[derive(Debug, Clone)]
pub(crate) struct RoutineFire {
    pub routine_id: String,
    /// `on_result` routines get the no-result instruction and sentinel
    /// suppression; anything else posts every run.
    pub quiet: bool,
}

/// One end of a marble-to-marble ask: the reply text or why there is none.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingRoundKind {
    /// A correction to work already running. It is offered to active engines
    /// immediately and injected into the next wave's routing/context.
    Steer,
    /// An independent owner message. It is recorded at once but remains queued
    /// behind the active round instead of interrupting it.
    Queued,
}

/// An owner message recorded while a round is active. The row is already in
/// the transcript; this lane copy carries the input needed if it still needs a
/// follow-on round after the current lane exits.
#[derive(Clone)]
struct PendingRoundMessage {
    kind: PendingRoundKind,
    entry_id: String,
    text: String,
    client: Option<crate::state::ClientMessage>,
    zone: Option<String>,
    attachments: Vec<AttachmentRecord>,
    /// Explicitly addressed members, in owner mention order. Empty means the
    /// correction is for the round as a whole rather than a routing redirect.
    route_ids: Vec<String>,
    /// Replacement language such as "instead" or "take over" supersedes the
    /// unstarted portion of the original route; additive mentions only reorder.
    replaces_route: bool,
    /// Shared acknowledgement for immediate engine delivery. If no boundary
    /// consumes the correction, this decides whether a follow-on is still owed.
    delivery: Option<SteerDelivery>,
}

#[derive(Default)]
struct GroupLaneState {
    latest: Option<Arc<AtomicBool>>,
    steering: VecDeque<PendingRoundMessage>,
}

#[derive(Default)]
struct GroupLane {
    running: Mutex<()>,
    state: Mutex<GroupLaneState>,
}

impl GroupLane {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, GroupLaneState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Corrections currently waiting for a wave boundary. They stay queued
    /// until a real wave is selected so an empty round cannot consume them.
    fn peek_steering(&self) -> Vec<PendingRoundMessage> {
        self.lock_state()
            .steering
            .iter()
            .filter(|message| message.kind == PendingRoundKind::Steer)
            .cloned()
            .collect()
    }

    fn consume_steering(&self, entry_ids: &std::collections::HashSet<String>) {
        let mut state = self.lock_state();
        state.steering.retain(|message| {
            message.kind != PendingRoundKind::Steer || !entry_ids.contains(&message.entry_id)
        });
    }

    fn push_front_follow_on(&self, message: PendingRoundMessage) {
        self.lock_state().steering.push_front(message);
    }

    fn pop_follow_on_from(state: &mut GroupLaneState) -> Option<PendingRoundMessage> {
        loop {
            let message = state.steering.pop_front()?;
            if message.kind == PendingRoundKind::Steer
                && message
                    .delivery
                    .as_ref()
                    .is_some_and(SteerDelivery::delivered)
            {
                continue;
            }
            return Some(message);
        }
    }

    /// Finish one lane atomically: choose queued owner input still owed a
    /// follow-on, or release the finished-round flag only after proving none
    /// exists. Holding one lock keeps a newly arriving owner message from
    /// slipping into the queue after that proof and before the flag clears.
    fn finish_round(
        &self,
        cancel: &Arc<AtomicBool>,
        cancelled: bool,
    ) -> Option<PendingRoundMessage> {
        let mut state = self.lock_state();
        let current = state
            .latest
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, cancel));
        let follow_on = if cancelled {
            // An explicit stop ends the work it targeted. Stale corrections
            // must not leak into a later unrelated round.
            state.steering.clear();
            None
        } else {
            Self::pop_follow_on_from(&mut state)
        };
        if current && follow_on.is_none() {
            state.latest = None;
        }
        follow_on
    }

    /// Take follow-on work only while the lane is idle, in the same lock that
    /// proves idleness.
    fn pop_idle_follow_on(&self) -> Option<PendingRoundMessage> {
        let mut state = self.lock_state();
        if state.latest.is_some() {
            None
        } else {
            Self::pop_follow_on_from(&mut state)
        }
    }
}

struct GroupTurn<'a> {
    context: &'a str,
    cancel: &'a Arc<AtomicBool>,
    everyone_entry: Option<&'a str>,
    round_reservation: Option<&'a str>,
    retry_task_id: Option<&'a str>,
    /// Ordinary rounds require the speaker still to belong to the visible
    /// thread. Councils reuse this hidden-session machinery with a synthetic
    /// council thread, whose membership is the durable council object instead.
    validate_membership: bool,
    /// Cheap structured phases lower output/reasoning caps without changing
    /// the marble's configured main model.
    cheap: bool,
}

#[derive(Clone, Copy)]
struct RoundFailure<'a> {
    entry: &'a str,
    reservation: Option<&'a str>,
}

impl GroupTurn<'_> {
    fn failure(&self) -> Option<RoundFailure<'_>> {
        self.everyone_entry.map(|entry| RoundFailure {
            entry,
            reservation: self.round_reservation,
        })
    }
}

fn reserve_round_reply(
    state: &mut ProductState,
    entry_id: &str,
    task_id: &str,
    agent: &PrismMarble,
    thread: Option<&str>,
    reservation: Option<&str>,
) {
    if state
        .everyone_pending
        .contains_key(&format!("task:{task_id}"))
    {
        return;
    }
    let source = reservation
        .map(str::to_owned)
        .unwrap_or_else(|| format!("round:{task_id}"));
    // Parallel waves reserve their order before any engine accepts. Accepting
    // or failing then claims that existing placeholder instead of appending a
    // second row in completion order.
    if !state.everyone_pending.contains_key(&source) {
        crate::everyone::reserve(state, entry_id, &source, &agent.id, &agent.name, thread);
    }
    crate::everyone::claim(state, &source, task_id);
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum RoundScope {
    Group(String),
    Everyone(String),
}

enum RoundSource<'a> {
    New {
        independent: bool,
    },
    Retry(Box<TaskRecord>),
    Held(&'a str),
    /// A steering row that was already recorded while an earlier round was
    /// active. It resumes as a follow-on without duplicating the user row.
    Steering(&'a PendingRoundMessage),
}

pub(crate) struct HeldRound {
    pub id: String,
    pub position: usize,
}

#[derive(Default)]
pub(crate) struct StartedRound {
    pub held: Option<HeldRound>,
    pub answering: Vec<String>,
    /// The message joined an active round instead of replacing it.
    pub steered: bool,
    /// Active member engines the correction was passed to immediately.
    pub steered_turns: usize,
    /// The independent message is waiting behind the active round.
    pub queued: bool,
}

struct EveryoneRound {
    route: crate::everyone::Route,
    retry: Option<Box<TaskRecord>>,
}

impl RoundScope {
    fn thread(&self) -> &str {
        match self {
            Self::Group(id) | Self::Everyone(id) => id,
        }
    }

    fn conversation(&self) -> &'static str {
        match self {
            Self::Group(_) => GROUP_CONVERSATION,
            Self::Everyone(_) => crate::everyone::EVERYONE_CONVERSATION,
        }
    }

    fn record<'a>(&self, state: &'a ProductState) -> Result<&'a Thread, (u16, &'static str)> {
        let record = state
            .threads
            .iter()
            .find(|item| item.id == self.thread() && item.conversation_id == self.conversation())
            .ok_or((404, "unknown_thread"))?;
        if record.archived {
            return Err((
                409,
                if matches!(self, Self::Everyone(_)) {
                    "thread_archived"
                } else {
                    "group_thread_closed"
                },
            ));
        }
        if matches!(self, Self::Group(_)) {
            let group = record.group.as_ref().ok_or((409, "not_a_group_thread"))?;
            if group.closed {
                return Err((409, "group_thread_closed"));
            }
        }
        Ok(record)
    }
}

/// Rebuild the route for a stopped Everyone round. Older states only know the
/// one retried target; newer transcript rows carry the host's routing decision,
/// so unfinished members of an explicitly parallel first wave can resume with
/// it while completed members stay captured context instead of new work.
fn retry_everyone_route(
    state: &ProductState,
    thread: &str,
    task: &TaskRecord,
) -> crate::everyone::Route {
    let prompt = glass_redaction::redact_text(&task.prompt);
    let routed = state
        .transcript
        .iter()
        .rev()
        .find(|entry| {
            entry.thread_id.as_deref() == Some(thread)
                && entry.kind == "user"
                && entry.text == prompt
                && (task.at == 0 || entry.at <= task.at)
        })
        .and_then(|entry| entry.routing.as_ref());
    let mut ids = Vec::new();
    if let Some(routing) = routed {
        if routing.ids.is_empty() {
            // Compatibility with rows written before the exact ids were durable:
            // display names are unique in the roster, but a renamed Marble can
            // only fall back to the retried target if this lookup no longer matches.
            for name in &routing.names {
                let id = if name.eq_ignore_ascii_case(&state.prism.default_marble().name) {
                    "marble"
                } else {
                    state
                        .prism
                        .marbles
                        .iter()
                        .find(|agent| agent.name == *name || agent.id == *name)
                        .map(|agent| agent.id.as_str())
                        .unwrap_or_default()
                };
                if !id.is_empty() && !ids.iter().any(|known| known == id) {
                    ids.push(id.to_owned());
                }
            }
        } else {
            for id in &routing.ids {
                if !ids.iter().any(|known| known == id) {
                    ids.push(id.clone());
                }
            }
        }
    }
    if !ids.iter().any(|id| id == &task.marble_id) {
        ids.insert(0, task.marble_id.clone());
    }
    let mut unfinished = Vec::new();
    for id in ids {
        let session = crate::everyone::session_id(&id, Some(thread));
        let latest = state.tasks.iter().rev().find(|candidate| {
            candidate.marble_id == id
                && candidate.conversation_id == session
                && candidate.prompt == task.prompt
        });
        let completed = latest.is_some_and(|candidate| candidate.status == "completed");
        if id == task.marble_id || !completed {
            unfinished.push(id);
        }
    }
    crate::everyone::Route {
        ids: unfinished,
        mode: crate::everyone::RoutingMode::Mentioned,
    }
}

struct RoundCandidate {
    agent: PrismMarble,
    handoff_source: String,
}

struct RoundTurn {
    agent: PrismMarble,
    context: String,
    round_reservation: Option<String>,
}

fn push_round_candidate(
    agent: &PrismMarble,
    handoff_source: String,
    visited: &mut Vec<String>,
    selected: &mut Vec<RoundCandidate>,
    capacity: usize,
) {
    if selected.len() >= capacity || visited.iter().any(|id| id == &agent.id) {
        return;
    }
    visited.push(agent.id.clone());
    selected.push(RoundCandidate {
        agent: agent.clone(),
        handoff_source,
    });
}

fn ordered_round_mentions<'a>(text: &str, agents: &'a [PrismMarble]) -> Vec<&'a PrismMarble> {
    let text = text.to_lowercase();
    let mut mentioned: Vec<_> = agents
        .iter()
        .enumerate()
        .filter_map(|(index, agent)| {
            crate::everyone::mention_position(&text, &agent.id)
                .or_else(|| crate::everyone::mention_position(&text, &agent.name.to_lowercase()))
                .map(|position| (position, index, agent))
        })
        .collect();
    mentioned.sort_by_key(|(position, index, _)| (*position, *index));
    mentioned.into_iter().map(|(_, _, agent)| agent).collect()
}

/// Whether the owner's wording supersedes the unstarted part of the original
/// route rather than merely adding someone to it. This deliberately stays a
/// small deterministic vocabulary: the host must not need a second model call
/// before it can stop treating a redirected responder as expected.
fn steering_replaces_route(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "instead",
        "rather than",
        "take over",
        "redirect",
        "change of plan",
        "new plan",
        "don't ask",
        "do not ask",
        "dont ask",
        "skip ",
        "drop ",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
}

/// Explicit member targets in a steering message. Automatic Everyone routing
/// is deliberately not a redirect: a correction like "use the other file" is
/// for the whole active round even when the keyword scorer would have chosen
/// one specialist for it as a fresh message.
fn steering_route_ids(state: &ProductState, scope: &RoundScope, text: &str) -> Vec<String> {
    match scope {
        RoundScope::Everyone(_) => {
            let route = crate::everyone::plan(state, text);
            if route.mode == crate::everyone::RoutingMode::Automatic {
                Vec::new()
            } else {
                route.ids
            }
        }
        RoundScope::Group(_) => {
            let Some(group) = scope
                .record(state)
                .ok()
                .and_then(|record| record.group.as_ref())
            else {
                return Vec::new();
            };
            let agents: Vec<_> = group
                .members
                .iter()
                .filter_map(|id| {
                    if id == "marble" {
                        Some(state.prism.default_marble())
                    } else {
                        state.prism.get(id).cloned()
                    }
                })
                .collect();
            let mut ids: Vec<_> = ordered_round_mentions(text, &agents)
                .into_iter()
                .map(|agent| agent.id.clone())
                .collect();
            let lowered = text.trim_start().to_lowercase();
            if (lowered.starts_with("everyone,")
                || lowered.starts_with("everyone:")
                || lowered.contains("@everyone"))
                && ids.is_empty()
            {
                ids = agents.into_iter().map(|agent| agent.id).collect();
            }
            ids
        }
    }
}

/// Running member turns in one group/Everyone lane that can receive an owner
/// correction through Core's existing steer channel. Routed ticket sessions are
/// excluded: peer work belongs to its own ticket chain and is steered by the
/// member that opened it, not directly by the owner message.
fn round_steer_requests(
    state: &ProductState,
    thread: &str,
    text: &str,
    route_ids: &[String],
    delivery: &SteerDelivery,
) -> Vec<(String, SteerRequest)> {
    let mut seen = HashSet::new();
    state
        .tasks
        .iter()
        .filter(|task| {
            task.status == "running"
                && task.owner == "prism"
                && crate::everyone::is_session(&task.conversation_id)
                && crate::everyone::scoped_thread(&task.conversation_id) == Some(thread)
                && (route_ids.is_empty() || route_ids.iter().any(|id| id == &task.marble_id))
                && seen.insert(task.id.clone())
        })
        .map(|task| {
            (
                task.marble_id.clone(),
                SteerRequest {
                    conversation_id: task.conversation_id.clone(),
                    task_id: task.id.clone(),
                    text: text.to_owned(),
                    pebble: None,
                    delivery: Some(delivery.clone()),
                },
            )
        })
        .collect()
}

/// Apply explicit owner redirection before selecting a boundary wave. Later
/// steering messages win by moving their targets to the front in mention order;
/// replacement wording discards only the unstarted original route. A member
/// explicitly named again may speak in a later wave, but never twice inside the
/// same joined parallel wave; earlier replies remain in that member's context
/// so a revision builds on finished work rather than restarting it.
fn apply_steering_route(
    steering: &[PendingRoundMessage],
    pending_route: &mut VecDeque<String>,
    visited: &mut Vec<String>,
) {
    for message in steering {
        if message.route_ids.is_empty()
            || message
                .delivery
                .as_ref()
                .is_some_and(SteerDelivery::delivered)
        {
            continue;
        }
        let redirected: HashSet<&str> = message.route_ids.iter().map(String::as_str).collect();
        let existing: Vec<_> = if message.replaces_route {
            Vec::new()
        } else {
            pending_route
                .iter()
                .filter(|id| !redirected.contains(id.as_str()))
                .cloned()
                .collect()
        };
        pending_route.clear();
        for id in &message.route_ids {
            if !pending_route.iter().any(|known| known == id) {
                pending_route.push_back(id.clone());
            }
        }
        pending_route.extend(existing);
        visited.retain(|id| !redirected.contains(id.as_str()));
    }
}

/// Only a successful, non-cancelled member reply proves the boundary wave
/// actually carried the correction forward. Failed or cancelled turns keep the
/// fallback queue intact.
fn boundary_reply_delivered(replies: &[Option<crate::MarbleReply>]) -> bool {
    replies.iter().flatten().any(|reply| !reply.cancelled)
}

/// Corrections whose next boundary actually carried them into a started wave,
/// plus corrections already acknowledged by an active engine. If no turn in
/// the wave produced a reply, unacknowledged corrections stay queued so the
/// lane can retry them instead of treating submission as delivery.
fn consumed_boundary_entries(
    steering: &[PendingRoundMessage],
    boundary_delivered: bool,
) -> HashSet<String> {
    steering
        .iter()
        .filter(|message| {
            boundary_delivered
                || message
                    .delivery
                    .as_ref()
                    .is_some_and(SteerDelivery::delivered)
        })
        .map(|message| message.entry_id.clone())
        .collect()
}

/// Choose one wave of member turns whose input does not depend on another
/// reply in the same wave. Routed responders are independent by construction;
/// later handoff targets depend only on the wave that named them. The wave is
/// capped by the same per-marble engine-pool size the rest of Prism uses.
#[allow(clippy::too_many_arguments)]
fn select_round_wave(
    state: &ProductState,
    group: &GroupThread,
    everyone: bool,
    retry: Option<&TaskRecord>,
    pending_route: &mut VecDeque<String>,
    pending_handoffs: &mut VecDeque<(String, String)>,
    message: &str,
    visited: &mut Vec<String>,
    previous_replies: &[(String, String)],
    first_wave: bool,
    capacity: usize,
) -> Vec<RoundCandidate> {
    if capacity == 0 {
        return Vec::new();
    }
    let roster = |id: &str| {
        if id == "marble" {
            Some(state.prism.default_marble())
        } else {
            state.prism.get(id).cloned()
        }
    };
    let agents: Vec<_> = group
        .members
        .iter()
        .filter_map(|id| roster(id))
        .filter(|agent| !visited.contains(&agent.id))
        .collect();
    let mut selected = Vec::new();

    if let Some(task) = retry {
        if !first_wave {
            return selected;
        }
        if pending_route.len() <= 1 {
            if let Some(agent) = agents.iter().find(|agent| agent.id == task.marble_id) {
                push_round_candidate(agent, String::new(), visited, &mut selected, capacity);
            }
            return selected;
        }
        // A stopped explicitly parallel round resumes the unfinished members of
        // that same first phase together. Completed members remain recovered
        // context rather than being started again.
    }

    // Owner-selected route members belong to the original routing phase, even
    // when the wave cap carries some of them into a later execution wave. They
    // keep mention order ahead of handoffs generated by the first speakers.
    // Group rounds start with an empty queue; owner steering can fill it.
    while selected.len() < capacity {
        let Some(id) = pending_route.pop_front() else {
            break;
        };
        if let Some(agent) = agents.iter().find(|agent| agent.id == id) {
            push_round_candidate(agent, String::new(), visited, &mut selected, capacity);
        }
    }

    // A handoff in one completed wave names work for the next wave. One reply
    // names at most one handoff, matching the serial relay, but separate
    // replies can name independent targets that run together.
    if !first_wave {
        while selected.len() < capacity {
            let Some((id, source)) = pending_handoffs.pop_front() else {
                break;
            };
            if let Some(agent) = agents
                .iter()
                .find(|agent| agent.id == id && !visited.contains(&agent.id))
            {
                push_round_candidate(agent, source, visited, &mut selected, capacity);
            }
        }
        for (_, text) in previous_replies {
            if let Some(agent) = ordered_round_mentions(text, &agents)
                .into_iter()
                .find(|agent| !visited.contains(&agent.id))
            {
                if selected.len() < capacity {
                    push_round_candidate(agent, text.clone(), visited, &mut selected, capacity);
                } else if !pending_handoffs.iter().any(|(id, _)| id == &agent.id) {
                    // A parallel wave can fan out to more independent targets
                    // than the engine pool fits at once. Keep the overflow in
                    // mention order for the next wave instead of dropping the
                    // handoff silently when the round still has turn budget.
                    pending_handoffs.push_back((agent.id.clone(), text.clone()));
                }
            }
        }
    }

    if everyone {
        return selected;
    }

    if first_wave {
        // An explicit owner route is already a complete first wave. Without
        // one, automatic group-thread routing still opens with Lead alone;
        // other members depend on Lead's routing or on the phase that just
        // settled rather than speaking merely because their cards allow it.
        if selected.is_empty()
            && let Some(lead) = agents.iter().find(|agent| agent.id == "lead")
        {
            push_round_candidate(lead, String::new(), visited, &mut selected, capacity);
        }
        return selected;
    }

    // Without a handoff the serial relay falls back to one owner-mentioned or
    // willing member. Those fallback turns depend on the replies that came
    // before them, so they deliberately remain one-member waves.
    if selected.is_empty()
        && let Some(agent) = ordered_round_mentions(message, &agents)
            .into_iter()
            .find(|agent| !visited.contains(&agent.id))
    {
        push_round_candidate(agent, String::new(), visited, &mut selected, capacity);
    }
    if selected.is_empty()
        && let Some(agent) = agents.iter().find(|agent| {
            agent
                .card
                .as_ref()
                .is_some_and(|card| card.when_to_speak == WhenToSpeak::Always)
        })
    {
        push_round_candidate(agent, String::new(), visited, &mut selected, capacity);
    }
    if selected.is_empty()
        && let Some(agent) = agents.iter().find(|agent| {
            agent
                .card
                .as_ref()
                .is_none_or(|card| card.when_to_speak == WhenToSpeak::Relevant)
        })
    {
        push_round_candidate(agent, String::new(), visited, &mut selected, capacity);
    }
    selected
}

/// Owns one engine process and one conversation per marble.
pub struct PrismPool {
    factory: Arc<dyn Fn() -> Command + Send + Sync>,
    pub(crate) core_binary: Option<PathBuf>,
    cwd: PathBuf,
    sessions: PathBuf,
    state: Arc<Mutex<ProductState>>,
    store: Option<Arc<StateStore>>,
    live: LiveStore,
    events: EventBus,
    cancels: CancelRegistry,
    approvals: ApprovalInbox,
    browser: Option<Arc<crate::browser::BrowserPool>>,
    desktop: Option<Arc<crate::desktop::DesktopProxy>>,
    cli: Option<crate::cli::CliManager>,
    oauth_redirect_port: Arc<AtomicU16>,
    /// Each marble's engines by slot, started on first use. A chat keeps the
    /// slot its first turn ran on (its `lane`), because its Core session lives
    /// in that slot's store.
    engines: Mutex<HashMap<String, Vec<Option<PrismEngine>>>>,
    /// Turns running or waiting on each marble's slots.
    slot_turns: Mutex<HashMap<String, Vec<usize>>>,
    groups: Mutex<HashMap<RoundScope, Arc<GroupLane>>>,
    /// Depth of the turn each task is part of, so asks cannot chain forever.
    task_depths: Mutex<HashMap<String, u8>>,
    /// Depth waiting for a dispatched task to be accepted, keyed by marble id.
    pending_depths: Mutex<HashMap<String, u8>>,
    /// How many asks one turn has made, capped so a turn cannot fan out forever.
    ask_counts: Mutex<HashMap<String, usize>>,
    /// Routed turns waiting to start, keyed by the thread that runs them.
    thread_tickets: Mutex<HashMap<std::thread::ThreadId, routing::Ticket>>,
    /// Routed tasks by task id, delivered when they settle.
    task_tickets: Mutex<HashMap<String, routing::Ticket>>,
    /// Marbles upstream of each task in an ask chain.
    task_chains: Mutex<HashMap<String, Vec<String>>>,
    /// Answers each asking task waits for before it resumes.
    batches: Mutex<HashMap<String, routing::Batch>>,
    /// Images, files and charts tools attached to each task's reply.
    reply_attachments: Mutex<HashMap<String, Vec<AttachmentRecord>>>,
    /// The chat a dispatch claimed for the turn its thread runs.
    dispatch_claims: Mutex<HashMap<std::thread::ThreadId, String>>,
    /// Cancellation flags for active council orchestration, keyed by council id.
    council_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

struct PrismEngine {
    conversation: Arc<Mutex<Conversation>>,
    shutdown: Arc<AtomicBool>,
    steer: mpsc::Sender<SteerRequest>,
}

/// How many chats one marble works on at the same time. Turns have no time cap,
/// so a long task holds its engine; a second chat, a hand-off or an ask to the
/// same marble starts on another engine instead of waiting behind it.
pub(crate) const MARBLE_ENGINES: usize = 4;

/// One turn's claim on a marble chat. Releasing it lets the next message
/// queued for that chat start.
struct TurnClaim {
    pool: Arc<PrismPool>,
    marble: String,
    /// Empty until a turn without a named chat is accepted into one.
    chat: Mutex<String>,
}

impl Drop for TurnClaim {
    fn drop(&mut self) {
        let chat = std::mem::take(&mut *self.chat.lock().unwrap_or_else(|e| e.into_inner()));
        self.pool
            .lock_state()
            .prism
            .release_turn(&self.marble, &chat);
        self.pool.resume_held();
    }
}

/// One turn's claim on a marble's engine slot, released when the turn ends.
struct SlotHold {
    pool: Arc<PrismPool>,
    marble: String,
    slot: usize,
}

impl Drop for SlotHold {
    fn drop(&mut self) {
        let mut turns = self
            .pool
            .slot_turns
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(count) = turns
            .get_mut(&self.marble)
            .and_then(|slots| slots.get_mut(self.slot))
        {
            *count = count.saturating_sub(1);
        }
    }
}

/// The slot for a chat's next turn: the slot it already has, otherwise the
/// first idle one, otherwise the one with the fewest turns.
fn pick_slot(assigned: Option<usize>, turns: &[usize]) -> usize {
    if let Some(slot) = assigned.filter(|slot| *slot < MARBLE_ENGINES) {
        return slot;
    }
    (0..MARBLE_ENGINES)
        .min_by_key(|slot| {
            (
                turns.get(*slot).copied().unwrap_or(0) > 0,
                turns.get(*slot).copied().unwrap_or(0),
                *slot,
            )
        })
        .unwrap_or(0)
}

/// Mark one runtime with the role its model requests belong to. Core copies
/// these values into its redacted request and tool journals, which is what
/// makes Lead/Engineer/Dietrich logs attributable instead of anonymous child
/// processes.
fn tag_runtime_command(command: &mut Command, marble: &PrismMarble, slot: usize) {
    command
        .env("GLASS_MARBLE_ROLE", &marble.name)
        .env("GLASS_MARBLE_ID", &marble.id)
        .env("GLASS_MARBLE_LANE", slot.to_string());
}

impl std::fmt::Debug for PrismPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrismPool")
            .field("cwd", &self.cwd)
            .field("sessions", &self.sessions)
            .finish_non_exhaustive()
    }
}

/// Captured routed work for one asking task, rebuilt from the durable
/// transcript rather than the in-memory batch table. Every routed outcome is
/// written to the transcript before it enters the batch, so these rows are at
/// least as current as memory — and unlike memory they survive a host restart,
/// which is exactly when a stopped turn still needs its teammate inventory.
pub(crate) fn stopped_retry_context(state: &ProductState, asker_task: &str) -> String {
    // Both the asker-chat copy and the Everyone mirror of one ticket carry the
    // asking task id, so dedupe by ticket identity and let the later row win:
    // a finished/failed row replaces the original "asked" row.
    let mut tickets: Vec<crate::state::HandoffEntry> = Vec::new();
    for entry in &state.transcript {
        if entry.task_id != asker_task || entry.kind != "handoff" {
            continue;
        }
        let Some(handoff) = entry.handoff.as_ref() else {
            continue;
        };
        if !matches!(handoff.mode.as_str(), "ask" | "delegate") {
            continue;
        }
        if let Some(existing) = tickets.iter_mut().find(|known| {
            known.batch_id == handoff.batch_id
                && known.to == handoff.to
                && known.instruction == handoff.instruction
        }) {
            *existing = handoff.clone();
        } else {
            tickets.push(handoff.clone());
        }
    }
    if tickets.is_empty() {
        return String::new();
    }
    let captured = tickets
        .iter()
        .filter(|ticket| matches!(ticket.status.as_str(), "finished" | "failed"))
        .count();
    let ticket_state = tickets
        .iter()
        .map(|ticket| {
            let result = match ticket.status.as_str() {
                "finished" if !ticket.summary.trim().is_empty() => ticket.summary.clone(),
                "finished" => "finished with no captured text".to_owned(),
                "failed" => format!("failed: {}", ticket.summary),
                _ => "no captured result before the stop".to_owned(),
            };
            format!(
                "- {}\n  Instruction: {}\n  Captured result: {result}",
                ticket.to_name, ticket.instruction
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Routed ticket state captured before the stop ({captured}/{} tickets have results):\n{ticket_state}",
        tickets.len(),
    )
}

/// Full follow-up prompt prepared for a stopped task, when cancellation caught
/// the answer synthesis rather than the teammate work. It is keyed by the
/// thread first because Everyone retries share one synthetic conversation.
pub(crate) fn followup_recovery_context(state: &ProductState, task: &TaskRecord) -> Option<String> {
    let parent_thread = state.task_threads.get(&task.id).cloned();
    state
        .tasks
        .iter()
        .rev()
        .filter(|candidate| {
            candidate.id != task.id
                && candidate.at >= task.at
                && candidate.prompt.starts_with("[Marble follow-up]")
                && candidate
                    .prompt
                    .contains(&format!("Ticket turn id: {}", task.id))
        })
        .find(|candidate| {
            let candidate_thread = state.task_threads.get(&candidate.id).cloned();
            match (&parent_thread, &candidate_thread) {
                (Some(parent), Some(candidate)) => parent == candidate,
                (Some(_), None) => false,
                _ => candidate.conversation_id == task.conversation_id,
            }
        })
        .map(|candidate| {
            candidate
                .prompt
                .trim_start_matches("[Marble follow-up]")
                .trim()
                .to_owned()
        })
        .filter(|prompt| !prompt.is_empty())
}

impl PrismPool {
    /// Build the pool. Engines are started lazily on first dispatch, so a host
    /// that never swarms pays nothing for the roster.
    pub fn new(parts: PrismPoolParts) -> Self {
        parts
            .events
            .attach_replies(&mut parts.state.lock().unwrap_or_else(|e| e.into_inner()));
        Self {
            factory: parts.factory,
            core_binary: parts.core_binary,
            cwd: parts.cwd,
            sessions: parts.sessions,
            state: parts.state,
            store: parts.store,
            live: parts.live,
            events: parts.events,
            cancels: parts.cancels,
            approvals: parts.approvals,
            browser: None,
            desktop: None,
            cli: None,
            oauth_redirect_port: Arc::new(AtomicU16::new(0)),
            engines: Mutex::new(HashMap::new()),
            slot_turns: Mutex::new(HashMap::new()),
            dispatch_claims: Mutex::new(HashMap::new()),
            council_cancels: Mutex::new(HashMap::new()),
            groups: Mutex::new(HashMap::new()),
            task_depths: Mutex::new(HashMap::new()),
            pending_depths: Mutex::new(HashMap::new()),
            ask_counts: Mutex::new(HashMap::new()),
            thread_tickets: Mutex::new(HashMap::new()),
            task_tickets: Mutex::new(HashMap::new()),
            task_chains: Mutex::new(HashMap::new()),
            batches: Mutex::new(HashMap::new()),
            reply_attachments: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_oauth_redirect_port(&self, port: u16) {
        self.oauth_redirect_port.store(port, Ordering::Relaxed);
    }

    pub(crate) fn oauth_redirect_port(&self) -> u16 {
        self.oauth_redirect_port.load(Ordering::Relaxed)
    }

    pub fn with_browser_pool(mut self, browser: Arc<crate::browser::BrowserPool>) -> Self {
        self.browser = Some(browser);
        self
    }

    pub fn with_desktop_proxy(
        mut self,
        desktop: Option<Arc<crate::desktop::DesktopProxy>>,
    ) -> Self {
        self.desktop = desktop;
        self
    }

    /// Share the host's durable CLI registry with Marble-owned tool routing.
    pub fn with_cli_manager(mut self, cli: crate::cli::CliManager) -> Self {
        self.cli = Some(cli);
        self
    }

    pub fn cli_manager(&self) -> Option<crate::cli::CliManager> {
        self.cli.clone()
    }

    pub(crate) fn release_browser_workspace(&self, workspace: &Path) {
        if let Some(browser) = &self.browser {
            browser.release(workspace);
        }
    }

    /// Captured routed work for a stopped user-visible task. Retrying that
    /// task creates a fresh engine task id, while completed teammate results
    /// remain keyed to the stopped one; this formats them once so the retry
    /// can reuse the inventory instead of repeating finished investigation.
    pub(crate) fn stopped_retry_context(&self, asker_task: &str) -> String {
        stopped_retry_context(&self.lock_state(), asker_task)
    }
    /// Absolute workspace root for one marble, refusing a missing directory.
    fn workspace_root(&self, marble: &PrismMarble) -> Result<PathBuf, String> {
        let root = if marble.workspace.is_empty() {
            self.cwd.clone()
        } else {
            self.cwd.join(&marble.workspace)
        };
        if !root.is_dir() {
            return Err(format!(
                "{} works in {}, which is not a directory",
                marble.name,
                root.display()
            ));
        }
        root.canonicalize()
            .map_err(|error| format!("cannot open {}'s workspace: {error}", marble.name))
    }

    pub(crate) fn start_group_round(
        self: &Arc<Self>,
        thread: String,
        text: String,
        client: Option<crate::state::ClientMessage>,
        zone: Option<String>,
        attachments: Vec<AttachmentRecord>,
        independent: bool,
    ) -> Result<StartedRound, (u16, &'static str)> {
        self.start_round(
            RoundScope::Group(thread),
            text,
            client,
            zone,
            RoundSource::New { independent },
            attachments,
        )
    }

    pub(crate) fn start_everyone_round(
        self: &Arc<Self>,
        thread: String,
        text: String,
        client: Option<crate::state::ClientMessage>,
        zone: Option<String>,
        attachments: Vec<AttachmentRecord>,
        independent: bool,
    ) -> Result<StartedRound, (u16, &'static str)> {
        self.start_round(
            RoundScope::Everyone(thread),
            text,
            client,
            zone,
            RoundSource::New { independent },
            attachments,
        )
    }

    pub(crate) fn retry_everyone_round(
        self: &Arc<Self>,
        thread: String,
        task: TaskRecord,
        zone: Option<String>,
    ) -> Result<(), (u16, &'static str)> {
        self.start_round(
            RoundScope::Everyone(thread),
            task.prompt.clone(),
            None,
            zone,
            RoundSource::Retry(Box::new(task)),
            Vec::new(),
        )
        .map(|_| ())
    }

    fn start_round(
        self: &Arc<Self>,
        scope: RoundScope,
        text: String,
        client: Option<crate::state::ClientMessage>,
        zone: Option<String>,
        source: RoundSource<'_>,
        attachments: Vec<AttachmentRecord>,
    ) -> Result<StartedRound, (u16, &'static str)> {
        let lane = self
            .groups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(scope.clone())
            .or_default()
            .clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let round_id = format!("group-round-{}", crate::next_request_id());
        let entry_id = match source {
            RoundSource::Steering(message) => message.entry_id.clone(),
            _ => client.as_ref().map_or_else(
                || match source {
                    RoundSource::Held(id) => id.to_owned(),
                    _ => format!("entry-{}", crate::next_request_id()),
                },
                |message| message.entry_id.clone(),
            ),
        };
        let mut lane_state = lane.lock_state();
        let (snapshot, route, answering) = {
            let mut state = self.lock_state();
            scope.record(&state)?;
            if state.control.paused {
                if !matches!(source, RoundSource::New { .. })
                    || !matches!(scope, RoundScope::Everyone(_))
                {
                    return Err((409, "admission_paused"));
                }
                let queued = state
                    .control
                    .enqueue(Some(scope.conversation().into()), &text)
                    .map_err(|_| (409, "queue_full"))?;
                let position = state.control.queue.len();
                let entry = state.control.queue.last_mut().expect("just queued");
                entry.everyone_round = true;
                entry.thread_id = Some(scope.thread().into());
                entry.client_message = client.clone();
                entry.device_time_zone = zone.clone();
                entry.attachments = attachments;
                state.bump();
                let snapshot = state.clone();
                drop(state);
                self.persist(&snapshot);
                return Ok(StartedRound {
                    held: Some(HeldRound {
                        id: queued.id,
                        position,
                    }),
                    ..Default::default()
                });
            }
            if let RoundSource::Retry(task) = &source
                && task.marble_id != "marble"
                && !state
                    .prism
                    .get(&task.marble_id)
                    .is_some_and(PrismMarble::in_everyone)
            {
                return Err((409, "agent_not_in_everyone"));
            }
            if let RoundSource::Held(id) = source {
                if lane_state.latest.is_some() {
                    return Err((409, "round_busy"));
                }
                let index = state
                    .control
                    .queue
                    .iter()
                    .position(|entry| {
                        entry.everyone_round && entry.thread_id.as_deref() == Some(scope.thread())
                    })
                    .ok_or((404, "unknown_queue_entry"))?;
                if state.control.queue[index].id != id {
                    return Err((409, "queue_entry_not_head"));
                }
                state.control.queue.remove(index);
            }
            if let RoundSource::New { independent } = source
                && lane_state.latest.is_some()
            {
                // A follow-up in the same lane never cancels work merely by
                // arriving. Corrections are offered to active member engines
                // immediately and injected into the next boundary; independent
                // messages are recorded now but remain queued behind the round.
                let kind = if independent {
                    PendingRoundKind::Queued
                } else {
                    PendingRoundKind::Steer
                };
                let route_ids = if independent {
                    Vec::new()
                } else {
                    steering_route_ids(&state, &scope, &text)
                };
                let delivery =
                    (kind == PendingRoundKind::Steer).then(|| SteerDelivery::new(entry_id.clone()));
                let steer_requests = if let Some(delivery) = delivery.as_ref() {
                    round_steer_requests(&state, scope.thread(), &text, &route_ids, delivery)
                } else {
                    Vec::new()
                };
                Self::record_round_message(
                    &mut state,
                    &scope,
                    entry_id.clone(),
                    &text,
                    client.clone(),
                    None,
                    &attachments,
                );
                lane_state.steering.push_back(PendingRoundMessage {
                    kind,
                    entry_id,
                    text: text.clone(),
                    client,
                    zone,
                    attachments,
                    replaces_route: kind == PendingRoundKind::Steer
                        && steering_replaces_route(&text),
                    route_ids,
                    delivery,
                });
                state.bump();
                let snapshot = state.clone();
                drop(state);
                drop(lane_state);
                self.persist(&snapshot);
                let steered_turns = steer_requests
                    .into_iter()
                    .filter(|(marble_id, request)| self.steer(marble_id, request.clone()))
                    .count();
                return Ok(StartedRound {
                    steered: kind == PendingRoundKind::Steer,
                    steered_turns,
                    queued: kind == PendingRoundKind::Queued,
                    ..Default::default()
                });
            }
            let route = if matches!(scope, RoundScope::Everyone(_)) {
                crate::everyone::ensure_conversation(&mut state);
                Some(match &source {
                    RoundSource::Retry(task) => retry_everyone_route(&state, scope.thread(), task),
                    _ => crate::everyone::plan(&state, &text),
                })
            } else {
                None
            };
            let routing = route.as_ref().map(|route| route.note(&state));
            let answering = routing
                .as_ref()
                .map_or_else(Vec::new, |note| note.names.clone());
            if let Some(previous) = lane_state.latest.replace(cancel.clone()) {
                previous.store(true, Ordering::Relaxed);
            }
            self.cancels.register(&round_id, cancel.clone());
            if matches!(source, RoundSource::Steering(_)) {
                if let Some(routing) = routing
                    && let Some(entry) = state
                        .transcript
                        .iter_mut()
                        .find(|entry| entry.id == entry_id)
                {
                    entry.routing = Some(routing);
                }
            } else {
                Self::record_round_message(
                    &mut state,
                    &scope,
                    entry_id.clone(),
                    &text,
                    client,
                    routing,
                    &attachments,
                );
            }
            state.bump();
            (state.clone(), route, answering)
        };
        self.persist(&snapshot);
        if matches!(source, RoundSource::Held(_))
            && let Some(entry) = snapshot
                .transcript
                .iter()
                .find(|entry| entry.id == entry_id)
        {
            self.events.publish(
                scope.conversation(),
                "",
                "entry",
                serde_json::to_value(entry).unwrap(),
            );
        }
        drop(lane_state);
        let seed_route = match &source {
            RoundSource::Steering(message) => message.route_ids.clone(),
            _ => Vec::new(),
        };
        let retry = match source {
            RoundSource::Retry(task) => Some(task),
            _ => None,
        };
        let everyone_round = route.map(|route| EveryoneRound { route, retry });
        let pool = Arc::clone(self);
        std::thread::spawn(move || {
            let running = lane.running.lock().unwrap_or_else(|e| e.into_inner());
            pool.run_group_round(
                &scope,
                &entry_id,
                &text,
                zone.as_deref(),
                &cancel,
                &lane,
                everyone_round.as_ref(),
                &seed_route,
                &attachments,
            );
            pool.cancels.forget(&round_id);
            // Keep the finished flag installed while a follow-on is being
            // admitted. That closes the race where a new message could
            // otherwise start a competing round before the queued owner input
            // had replaced it; start_round replaces this flag below.
            let follow_on = lane.finish_round(&cancel, cancel.load(Ordering::Relaxed));
            drop(running);
            let mut follow_on_started = false;
            if let Some(message) = follow_on {
                let started = pool.start_round(
                    scope.clone(),
                    message.text.clone(),
                    message.client.clone(),
                    message.zone.clone(),
                    RoundSource::Steering(&message),
                    message.attachments.clone(),
                );
                match started {
                    Ok(_) => follow_on_started = true,
                    Err(_) => {
                        lane.push_front_follow_on(message);
                        let mut lane_state = lane.lock_state();
                        if lane_state
                            .latest
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &cancel))
                        {
                            lane_state.latest = None;
                        }
                    }
                }
            }
            if !follow_on_started && let RoundScope::Everyone(thread) = scope {
                pool.resume_held_everyone(&thread);
            }
        });
        Ok(StartedRound {
            held: None,
            answering,
            ..Default::default()
        })
    }

    fn record_round_message(
        state: &mut ProductState,
        scope: &RoundScope,
        entry_id: String,
        text: &str,
        client: Option<crate::state::ClientMessage>,
        routing: Option<crate::everyone::RoutingNote>,
        attachments: &[AttachmentRecord],
    ) {
        state.push_transcript(TranscriptEntry {
            id: entry_id,
            client_message_id: client.map(|message| message.id),
            conversation_id: scope.conversation().into(),
            kind: "user".into(),
            text: text.into(),
            thread_id: Some(scope.thread().into()),
            speaker: crate::everyone::USER_SPEAKER.into(),
            speaker_name: "You".into(),
            at: now_millis(),
            routing,
            attachments: attachments.to_vec(),
            ..Default::default()
        });
        state.refresh_thread(scope.thread());
    }

    #[allow(clippy::too_many_arguments)]
    fn run_group_round(
        self: &Arc<Self>,
        scope: &RoundScope,
        entry_id: &str,
        message: &str,
        zone: Option<&str>,
        cancel: &Arc<AtomicBool>,
        lane: &Arc<GroupLane>,
        everyone_round: Option<&EveryoneRound>,
        seed_route: &[String],
        attachments: &[AttachmentRecord],
    ) {
        let thread = scope.thread();
        let everyone = everyone_round.is_some();
        let route = everyone_round.map(|round| &round.route);
        let retry = everyone_round.and_then(|round| round.retry.as_deref());
        let mut visited = Vec::new();
        let mut replies = Vec::<(String, String)>::new();
        let mut pending_route: VecDeque<String> = route
            .map(|route| route.ids.iter().cloned().collect())
            .unwrap_or_else(|| seed_route.iter().cloned().collect());
        let mut pending_handoffs = VecDeque::new();
        // Explicitly selected responders keep their places. Handoffs can fill
        // the rest of the same four-turn budget used by ordinary group chats.
        let mut turn_budget = route.map_or(4, |route| route.ids.len().max(4));
        // The affect policy caps group and Everyone rounds at two turns while
        // the owner is frustrated: long multi-marble exchanges are exactly the
        // plumbing a frustrated owner should never have to wait through.
        if crate::affect::holds_non_urgent(crate::worker::now_millis()) {
            turn_budget = turn_budget.min(2);
        }
        let recovered_batch = retry
            .map(|task| self.stopped_retry_context(&task.id))
            .filter(|context| !context.is_empty());
        let mut first_wave = true;
        let mut previous_replies = Vec::<(String, String)>::new();
        let mut turns_attempted = 0_usize;
        let everyone_entry = everyone.then_some(entry_id);
        let retry_task_id = retry.map(|task| task.id.as_str());
        let round_run_id = crate::next_request_id();
        let mut round_attachments = attachments.to_vec();

        while turns_attempted < turn_budget {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let capacity = MARBLE_ENGINES.min(turn_budget - turns_attempted);
            let steering = lane.peek_steering();
            apply_steering_route(&steering, &mut pending_route, &mut visited);
            let wave = {
                let state = self.lock_state();
                let Ok(record) = scope.record(&state) else {
                    return;
                };
                let everyone_group;
                let group = if everyone {
                    everyone_group = GroupThread {
                        members: std::iter::once("marble".to_owned())
                            .chain(
                                state
                                    .prism
                                    .marbles
                                    .iter()
                                    .filter(|agent| agent.in_everyone())
                                    .map(|agent| agent.id.clone()),
                            )
                            .collect(),
                        ..GroupThread::default()
                    };
                    &everyone_group
                } else {
                    record.group.as_ref().expect("validated group")
                };
                let candidates = select_round_wave(
                    &state,
                    group,
                    everyone,
                    retry,
                    &mut pending_route,
                    &mut pending_handoffs,
                    message,
                    &mut visited,
                    &previous_replies,
                    first_wave,
                    capacity,
                );
                if candidates.is_empty() {
                    Vec::new()
                } else {
                    for message in &steering {
                        round_attachments.extend(message.attachments.clone());
                    }
                    let steering_context = if steering.is_empty() {
                        String::new()
                    } else {
                        let corrections = steering
                            .iter()
                            .map(|message| format!("- {}", message.text))
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!(
                            "\nOwner steering received while the round was running. Apply it from this phase boundary; do not treat it as a competing request or restart finished work:\n{corrections}"
                        )
                    };
                    let available = state
                        .prism
                        .marbles
                        .iter()
                        .filter(|agent| !group.members.contains(&agent.id))
                        .map(|agent| agent.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let history = state
                        .thread_entry_refs(record)
                        .into_iter()
                        .rev()
                        .filter(|entry| matches!(entry.kind.as_str(), "user" | "assistant"))
                        .take(16)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(|entry| {
                            (
                                state.entry_sender(entry),
                                entry.text.chars().take(1800).collect::<String>(),
                            )
                        })
                        .collect::<Vec<_>>();
                    let parent = state.thread_preamble(thread);
                    let mut recovered_context = String::new();
                    if let Some(task) = retry {
                        let mut recovered = Vec::new();
                        if let Some(followup) = followup_recovery_context(&state, task) {
                            recovered.push(format!(
                                "A follow-up answer had already been prepared before the stop. Its captured ticket context and teammate replies are:\n{followup}"
                            ));
                        }
                        if let Some(batch) = recovered_batch.as_ref() {
                            recovered.push(batch.clone());
                        }
                        if !recovered.is_empty() {
                            recovered_context.push_str(
                                "\nRecovered stopped-work context: use every captured teammate result below instead of repeating finished investigation; only redo work that has no captured result.\n",
                            );
                            recovered_context.push_str(&recovered.join("\n\n"));
                        }
                    }
                    candidates
                        .into_iter()
                        .map(|candidate| {
                            let explicit_handoff = !candidate.handoff_source.is_empty();
                            let mut context = format!(
                                "You're {} in the group chat {}. Speak only for yourself; be brief and do not repeat earlier contributions. If you have nothing new to add, reply with exactly [[PASS]]. Use @agent-id to hand off to an existing member. If an outside specialist would help, start your reply with [[SUGGEST: agent-id]] on its own line; do not claim they joined. Only Lead may close a task after its Done when is met: start with [[CLOSE]] on its own line, then give a short summary.\nMembers: {}\nAvailable specialists: {}\nGoal: {}\nDone when: {}\nRecent thread messages (quoted): {}\nEarlier replies this round (quoted, in order): {}",
                                candidate.agent.name,
                                record.title,
                                group.members.join(", "),
                                available,
                                group.goal,
                                group.done_when,
                                json!(&history),
                                json!(&replies),
                            );
                            if explicit_handoff {
                                context.push_str("\nThe previous speaker asked you to take over. Address their request when you can add something; pass if you have nothing new to contribute.");
                            }
                            if let Some(parent) = parent.as_ref() {
                                context.push('\n');
                                context.push_str(parent);
                            }
                            context.push_str(&recovered_context);
                            context.push_str(&steering_context);
                            let round_reservation = everyone.then(|| {
                                format!("round:{round_run_id}:{}", candidate.agent.id)
                            });
                            RoundTurn {
                                agent: candidate.agent,
                                context,
                                round_reservation,
                            }
                        })
                        .collect::<Vec<_>>()
                }
            };
            if wave.is_empty() {
                break;
            }
            turns_attempted += wave.len();
            first_wave = false;

            if everyone {
                let snapshot = {
                    let mut state = self.lock_state();
                    for turn in &wave {
                        if let Some(source) = turn.round_reservation.as_deref() {
                            crate::everyone::reserve(
                                &mut state,
                                entry_id,
                                source,
                                &turn.agent.id,
                                &turn.agent.name,
                                Some(thread),
                            );
                        }
                    }
                    state.bump();
                    state.clone()
                };
                self.persist(&snapshot);
            }

            let wave_attachments = round_attachments.as_slice();
            let results = std::thread::scope(|threads| {
                let mut handles = Vec::new();
                for turn in &wave {
                    handles.push(threads.spawn(move || {
                        let root = match self.workspace_root(&turn.agent) {
                            Ok(root) => root,
                            Err(error) => {
                                self.fail_before_acceptance(
                                    &turn.agent,
                                    message,
                                    &error,
                                    Some(thread),
                                    None,
                                    everyone_entry.map(|entry| RoundFailure {
                                        entry,
                                        reservation: turn.round_reservation.as_deref(),
                                    }),
                                );
                                return None;
                            }
                        };
                        self.run_marble(
                            &turn.agent,
                            root,
                            message,
                            Some(thread.into()),
                            None,
                            zone.map(str::to_owned),
                            Some(GroupTurn {
                                context: &turn.context,
                                cancel,
                                everyone_entry,
                                round_reservation: turn.round_reservation.as_deref(),
                                retry_task_id,
                                validate_membership: true,
                                cheap: false,
                            }),
                            wave_attachments,
                            None,
                        )
                    }));
                }
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect::<Vec<_>>()
            });

            let boundary_delivered = boundary_reply_delivered(&results);
            lane.consume_steering(&consumed_boundary_entries(&steering, boundary_delivered));

            if everyone {
                let (snapshot, removed, changed) = {
                    let mut state = self.lock_state();
                    let mut removed = Vec::new();
                    let mut changed = false;
                    for turn in &wave {
                        if let Some(source) = turn.round_reservation.as_deref() {
                            let released = crate::everyone::release_reservation(&mut state, source);
                            changed |= released.changed;
                            removed.extend(released.removed);
                        }
                    }
                    if changed {
                        state.refresh_thread(thread);
                        state.bump();
                    }
                    (state.clone(), removed, changed)
                };
                if changed {
                    self.persist(&snapshot);
                    for (id, thread) in removed {
                        self.events.publish(
                            crate::everyone::EVERYONE_CONVERSATION,
                            "",
                            "entry_removed",
                            json!({"id": id, "thread_id": thread}),
                        );
                    }
                }
            }

            previous_replies.clear();
            for (turn, reply) in wave.iter().zip(results) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Some(reply) = reply else {
                    continue;
                };
                if reply.cancelled {
                    continue;
                }
                if !reply.text.is_empty() {
                    replies.push((turn.agent.name.clone(), reply.text.clone()));
                    previous_replies.push((turn.agent.name.clone(), reply.text.clone()));
                }
                let RoundScope::Group(thread) = scope else {
                    continue;
                };
                let snapshot = {
                    let mut state = self.lock_state();
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let valid_suggestion = match &reply.group_action {
                        Some(GroupAction::Suggest(id)) => {
                            id == "marble" || state.prism.get(id).is_some()
                        }
                        _ => false,
                    };
                    let Some(group) = state
                        .threads
                        .iter_mut()
                        .find(|item| item.id == *thread)
                        .and_then(|item| item.group.as_mut())
                    else {
                        return;
                    };
                    match reply.group_action {
                        Some(GroupAction::Close)
                            if turn.agent.id == "lead" && !group.done_when.is_empty() =>
                        {
                            group.closed = true
                        }
                        Some(GroupAction::Suggest(id))
                            if valid_suggestion
                                && !group.members.contains(&id)
                                && !group.suggestions.iter().any(|item| item.agent_id == id) =>
                        {
                            group.suggestions.push(MemberSuggestion {
                                agent_id: id,
                                suggested_by: turn.agent.id.clone(),
                            });
                        }
                        _ => continue,
                    }
                    state.refresh_thread(thread);
                    state.bump();
                    state.clone()
                };
                self.persist(&snapshot);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            self.note_stopped_round(scope, entry_id);
        }
    }

    /// A round stopped before it delivered anything leaves the person's
    /// message unanswered, and because no member ever produced work there is
    /// no captured result a resume could continue. Say so plainly in the
    /// thread rather than leaving a void, unless a member's own row already
    /// covers the outcome.
    fn note_stopped_round(&self, scope: &RoundScope, entry_id: &str) {
        let thread = scope.thread();
        let (snapshot, entry) = {
            let mut state = self.lock_state();
            let after = state
                .transcript
                .iter()
                .position(|entry| entry.id == entry_id)
                .map(|index| index + 1)
                .unwrap_or(0);
            let answered = state.transcript.iter().skip(after).any(|entry| {
                entry.thread_id.as_deref() == Some(thread)
                    && matches!(entry.kind.as_str(), "assistant" | "failure" | "system")
            });
            if answered {
                return;
            }
            let entry = TranscriptEntry {
                id: format!("entry-{}", crate::next_request_id()),
                conversation_id: scope.conversation().into(),
                kind: "system".into(),
                text: "This round was stopped before any work finished. Nothing was captured, so there is nothing to resume; send the message again to restart it.".into(),
                thread_id: Some(thread.into()),
                speaker: crate::everyone::DEFAULT_SPEAKER.into(),
                at: now_millis(),
                ..Default::default()
            };
            state.push_transcript(entry.clone());
            state.refresh_thread(thread);
            state.bump();
            (state.clone(), entry)
        };
        self.persist(&snapshot);
        self.events.publish(
            scope.conversation(),
            "",
            "entry",
            serde_json::to_value(entry).unwrap_or_default(),
        );
    }

    /// Admit a dispatch and start each marble on its own thread.
    pub fn dispatch(
        self: &Arc<Self>,
        text: &str,
        requested: Option<&[String]>,
    ) -> Result<PrismDispatch, DispatchRefusal> {
        self.dispatch_inner(text, requested, None, None, None, None, None, &[], None)
    }

    pub fn dispatch_in_thread(
        self: &Arc<Self>,
        text: &str,
        requested: Option<&[String]>,
        thread: Option<&str>,
    ) -> Result<PrismDispatch, DispatchRefusal> {
        self.dispatch_inner(text, requested, None, thread, None, None, None, &[], None)
    }

    pub(crate) fn dispatch_client_in_thread(
        self: &Arc<Self>,
        text: &str,
        requested: Option<&[String]>,
        thread: Option<&str>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
    ) -> Result<PrismDispatch, DispatchRefusal> {
        self.dispatch_routine_in_thread(text, requested, thread, client, device_time_zone, None)
    }

    /// Resume one held turn into its owning marble's engine. Routine turns keep
    /// their firing context so quiet delivery and ledger settlement apply
    /// exactly as they would have in the worker lane.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch_routine_in_thread(
        self: &Arc<Self>,
        text: &str,
        requested: Option<&[String]>,
        thread: Option<&str>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        routine: Option<RoutineFire>,
    ) -> Result<PrismDispatch, DispatchRefusal> {
        self.dispatch_inner(
            text,
            requested,
            None,
            thread,
            client,
            device_time_zone,
            None,
            &[],
            routine,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch_private_chat(
        self: &Arc<Self>,
        text: &str,
        marble: &str,
        conversation: Option<&str>,
        thread: Option<&str>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        attachments: &[AttachmentRecord],
    ) -> Result<PrismDispatch, DispatchRefusal> {
        self.dispatch_inner(
            text,
            Some(&[marble.to_owned()]),
            None,
            thread,
            client,
            device_time_zone,
            conversation,
            attachments,
            None,
        )
    }

    pub(crate) fn resume_held_everyone(self: &Arc<Self>, thread: &str) -> bool {
        let entry = self
            .lock_state()
            .control
            .queue
            .iter()
            .find(|entry| entry.everyone_round && entry.thread_id.as_deref() == Some(thread))
            .cloned();
        entry.is_some_and(|entry| {
            self.start_round(
                RoundScope::Everyone(thread.into()),
                entry.text,
                entry.client_message,
                entry.device_time_zone,
                RoundSource::Held(&entry.id),
                entry.attachments,
            )
            .is_ok()
        })
    }

    pub fn resume_held(self: &Arc<Self>) -> usize {
        self.resume_pending_round_follow_ons() + self.resume_held_turns(None)
    }

    /// Start owner input that was left behind a finished lane while admission
    /// was paused or closing. The rows already exist; this only admits the
    /// oldest one per idle lane and keeps the rest in order behind it.
    fn resume_pending_round_follow_ons(self: &Arc<Self>) -> usize {
        let lanes: Vec<_> = self
            .groups
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|(scope, lane)| (scope.clone(), Arc::clone(lane)))
            .collect();
        let mut admitted = 0;
        for (scope, lane) in lanes {
            let message = lane.pop_idle_follow_on();
            let Some(message) = message else {
                continue;
            };
            let started = self.start_round(
                scope,
                message.text.clone(),
                message.client.clone(),
                message.zone.clone(),
                RoundSource::Steering(&message),
                message.attachments.clone(),
            );
            if started.is_ok() {
                admitted += 1;
            } else {
                lane.push_front_follow_on(message);
            }
        }
        admitted
    }

    pub(crate) fn resume_held_private(self: &Arc<Self>, chat: &str) -> usize {
        self.resume_held_turns(Some(chat))
    }

    fn resume_held_turns(self: &Arc<Self>, chat: Option<&str>) -> usize {
        let queued = self.lock_state().control.queue.clone();
        let mut seen = HashSet::new();
        let mut seen_threads = HashSet::new();
        let mut dispatched = 0;
        for entry in queued {
            if entry.everyone_round {
                if chat.is_none()
                    && let Some(thread) = entry.thread_id
                    && seen_threads.insert(thread.clone())
                    && self.resume_held_everyone(&thread)
                {
                    dispatched += 1;
                }
                continue;
            }
            let Some(id) = entry.marble_id else { continue };
            if !seen.insert(id.clone())
                || chat.is_some_and(|chat| entry.conversation_id.as_deref() != Some(chat))
            {
                continue;
            }
            let fire = entry.routine_id.clone().map(|routine_id| {
                let quiet = self
                    .lock_state()
                    .routines
                    .get(&routine_id)
                    .is_some_and(|routine| routine.delivery.posts_only_results());
                RoutineFire { routine_id, quiet }
            });
            match self.dispatch_inner(
                &entry.text,
                Some(std::slice::from_ref(&id)),
                Some(&entry.id),
                entry.thread_id.as_deref(),
                entry.client_message.clone(),
                entry.device_time_zone.as_deref(),
                entry.conversation_id.as_deref(),
                &entry.attachments,
                fire,
            ) {
                Ok(_) => dispatched += 1,
                Err(error)
                    if !matches!(
                        error.code,
                        "marble_busy" | "admission_paused" | "unknown_queue_entry"
                    ) =>
                {
                    let marble = {
                        let mut state = self.lock_state();
                        state.control.queue.retain(|queued| queued.id != entry.id);
                        crate::everyone::rekey(&mut state, &entry.id, &format!("marble:{id}"));
                        state.prism.get(&id).cloned()
                    };
                    if let Some(marble) = marble {
                        self.fail_before_acceptance(
                            &marble,
                            &entry.text,
                            &error.message,
                            entry.thread_id.as_deref(),
                            entry.client_message.as_ref(),
                            None,
                        );
                    }
                }
                Err(_) => {}
            }
        }
        dispatched
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_inner(
        self: &Arc<Self>,
        text: &str,
        requested: Option<&[String]>,
        queue_id: Option<&str>,
        thread_id: Option<&str>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<&str>,
        conversation: Option<&str>,
        attachments: &[AttachmentRecord],
        routine: Option<RoutineFire>,
    ) -> Result<PrismDispatch, DispatchRefusal> {
        let targets = {
            let state = self.lock_state();
            let mut targets = plan_dispatch_with_media(
                &state,
                text,
                requested,
                attachments,
                conversation.filter(|id| !crate::everyone::is_session(id)),
            )?;
            if let Some(id) = conversation.filter(|id| !crate::everyone::is_session(id)) {
                match state.conversation_agent(id) {
                    Some(owner) => {
                        if targets.len() != 1 || targets[0].id != owner.id {
                            return Err(refuse(
                                409,
                                "conversation_agent_mismatch",
                                "That chat belongs to another agent",
                            ));
                        }
                    }
                    None => {
                        // A fresh deterministic channel conversation has no
                        // durable owner yet. One explicitly requested marble may
                        // claim it here; an ambiguous or unrequested dispatch
                        // must not invent ownership for an unknown chat id.
                        let explicit_single = id.starts_with("channel-")
                            && requested.is_some_and(|ids| {
                                ids.len() == 1
                                    && ids
                                        .first()
                                        .is_some_and(|marble_id| marble_id == &targets[0].id)
                            });
                        if targets.len() != 1 || !explicit_single {
                            return Err(refuse(
                                404,
                                "unknown_conversation",
                                "This agent chat no longer exists",
                            ));
                        }
                    }
                }
                targets[0].conversation_id = id.to_owned();
            }
            targets
        };
        // Workspaces are checked before the roster is marked busy, so a typo
        // does not leave a marble looking like it is working.
        let mut planned = Vec::with_capacity(targets.len());
        for marble in &targets {
            match self.workspace_root(marble) {
                Ok(root) => planned.push((marble.clone(), root)),
                Err(error) => return Err(refuse(409, "workspace_unavailable", error)),
            }
        }
        let prompt = text.trim().to_string();
        let swarm = planned.len() > 1;
        let mut ids = Vec::with_capacity(planned.len());
        let mut names = Vec::with_capacity(planned.len());
        let snapshot = {
            let mut state = self.lock_state();
            if let Some(id) = queue_id {
                if state.control.paused {
                    return Err(refuse(409, "admission_paused", "admission is paused"));
                }
                if !state.control.queue.iter().any(|entry| entry.id == id) {
                    return Err(refuse(
                        404,
                        "unknown_queue_entry",
                        "that message is no longer queued",
                    ));
                }
            }
            // Per-day usage exhaustion is checked before the roster is
            // claimed; usage is accounting after provider responses, not a
            // reservation against concurrent turns.
            for (marble, _) in &planned {
                if let Some(message) =
                    crate::usage::daily_limit_error(&state, &marble.id, now_millis())
                {
                    return Err(refuse(429, "usage_limit_exceeded", message));
                }
            }
            // Checked again under the same lock that marks the roster, so two
            // dispatches arriving together cannot both claim one marble.
            for (marble, _) in &planned {
                if state.prism.busy_in(&marble.id, &marble.conversation_id) {
                    return Err(refuse(
                        409,
                        "marble_busy",
                        format!("{} is already working; let it finish", marble.name),
                    ));
                }
            }
            for (marble, _) in &planned {
                let explicit = state.conversations.iter().any(|record| {
                    record.id == marble.conversation_id && record.marble_id.is_some()
                });
                state.prism.mark_dispatched(
                    &marble.id,
                    if explicit {
                        ""
                    } else {
                        &marble.conversation_id
                    },
                );
                state.prism.claim_turn(&marble.id, &marble.conversation_id);
                ids.push(marble.id.clone());
                names.push(marble.name.clone());
            }
            if swarm {
                state.prism.swarms = state.prism.swarms.saturating_add(1);
            }
            if let Some(id) = queue_id {
                state.control.queue.retain(|entry| entry.id != id);
                for marble in &targets {
                    crate::everyone::rekey(&mut state, id, &format!("marble:{}", marble.id));
                }
            }
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        self.events.publish(
            "",
            "",
            "prism",
            json!({
                "dispatched": ids,
                "swarm": swarm,
                "revision": snapshot.revision,
            }),
        );
        for (index, (marble, root)) in planned.into_iter().enumerate() {
            let pool = Arc::clone(self);
            let prompt = prompt.clone();
            let marble_id = marble.id.clone();
            let marble_name = marble.name.clone();
            let target = marble.clone();
            let thread = thread_id.map(str::to_string);
            let mut identity = client.clone();
            if index > 0
                && let Some(identity) = &mut identity
            {
                identity.entry_id = format!("{}-{}", identity.entry_id, marble.id);
            }
            let turn_identity = identity.clone();
            let attachments = attachments.to_vec();
            let device_time_zone = device_time_zone.map(str::to_owned);
            let routine = routine.clone();
            let claim = marble.conversation_id.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("glass-marble-prism-{marble_id}"))
                .spawn(move || {
                    pool.dispatch_claims
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(std::thread::current().id(), claim);
                    pool.run_marble(
                        &target,
                        root,
                        &prompt,
                        thread,
                        turn_identity,
                        device_time_zone,
                        None,
                        &attachments,
                        routine,
                    );
                });
            if let Err(error) = spawned {
                tracing::error!(%error, marble = %marble_name, "could not start a prism turn");
                self.lock_state()
                    .prism
                    .release_turn(&marble.id, &marble.conversation_id);
                self.fail_before_acceptance(
                    &marble,
                    text,
                    &format!("could not start the turn: {error}"),
                    thread_id,
                    identity.as_ref(),
                    None,
                );
            }
        }
        Ok(PrismDispatch { ids, names, swarm })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ProductState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn persist(&self, snapshot: &ProductState) {
        store::persist_optional(self.store.as_deref(), snapshot);
    }

    /// Publish one contract task row after the durable ledger changed.
    fn publish_task_event(&self, task_id: &str, kind: &str) {
        let payload = {
            let state = self.lock_state();
            state
                .tasks
                .iter()
                .find(|task| task.id == task_id)
                .map(|task| (task.conversation_id.clone(), state.task_document(task)))
        };
        if let Some((conversation_id, task)) = payload {
            self.events
                .publish(&conversation_id, task_id, kind, json!({"task": task}));
        }
    }

    /// Publish the current contract row for one worker id.
    fn publish_worker_event(&self, worker_id: &str) {
        let worker = self
            .lock_state()
            .worker_documents()
            .into_iter()
            .find(|worker| worker["id"].as_str() == Some(worker_id));
        if let Some(worker) = worker {
            self.events
                .publish("", "", "worker.updated", json!({"worker": worker}));
        }
    }

    /// Publish the current derived row for one marble lane.
    fn publish_marble_worker(&self, marble_id: &str) {
        self.publish_worker_event(&format!("worker-{marble_id}"));
    }

    /// Reserve the engine slot a chat's turn runs on and remember it on the
    /// chat, so its later turns return to the store holding its session.
    fn reserve_slot(self: &Arc<Self>, marble_id: &str, conversation_id: &str) -> SlotHold {
        // One critical section, so two turns of a new chat cannot pick
        // different slots. Lock order: product state, then slot counts.
        let mut state = self.lock_state();
        let record = state
            .conversations
            .iter_mut()
            .find(|record| record.id == conversation_id);
        let assigned = record
            .as_ref()
            .map(|record| record.lane)
            .filter(|lane| *lane != crate::state::ConversationRecord::UNASSIGNED_LANE)
            .map(usize::from);
        let slot = {
            let mut turns = self
                .slot_turns
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let counts = turns
                .entry(marble_id.to_string())
                .or_insert_with(|| vec![0; MARBLE_ENGINES]);
            let slot = pick_slot(assigned, counts);
            counts[slot] += 1;
            slot
        };
        if let Some(record) = record {
            record.lane = slot as u8;
        }
        drop(state);
        SlotHold {
            pool: Arc::clone(self),
            marble: marble_id.to_string(),
            slot,
        }
    }

    pub(crate) fn browser_profile_name(&self, marble_id: &str) -> String {
        self.lock_state()
            .browser_profiles
            .iter()
            .filter(|profile| profile.marble_id == marble_id)
            .max_by_key(|profile| (profile.last_used_at, profile.created_at, profile.id.clone()))
            .map(|profile| profile.path_safe_name.clone())
            .unwrap_or_else(|| crate::accounts::default_profile_name(marble_id))
    }

    /// Engine in one of a marble's slots, started on first use. Slot zero keeps
    /// the marble's original session store; later slots keep theirs under
    /// `lanes/<n>` inside it.
    fn engine(
        self: &Arc<Self>,
        marble: &PrismMarble,
        root: &Path,
        slot: usize,
    ) -> Result<Arc<Mutex<Conversation>>, String> {
        if let Some(engine) = self
            .engines
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&marble.id)
            .and_then(|slots| slots.get(slot))
            .and_then(Option::as_ref)
            .map(|engine| Arc::clone(&engine.conversation))
        {
            return Ok(engine);
        }
        let browser_profile = self.browser_profile_name(&marble.id);
        let browser_secret_access = self.store.as_ref().map(|store| {
            let marble_id = marble.id.clone();
            Arc::new(crate::browser_secrets::BrowserSecretStore::new(
                Arc::clone(&self.state),
                Arc::clone(store),
                move || marble_id.clone(),
            )) as Arc<dyn crate::browser_secrets::BrowserSecretAccess>
        });
        let router = ToolRouter::new(root)
            .map_err(|error| format!("cannot open {}'s workspace: {error}", marble.name))?
            .with_browser_opt(self.browser.clone())
            .with_browser_session(Some(browser_profile), self.desktop.is_some())
            .with_browser_secret_access(browser_secret_access)
            .with_browser_security_handoff({
                let pool = Arc::downgrade(self);
                let owner = marble.id.clone();
                move |scope, challenge| {
                    let Some(pool) = pool.upgrade() else {
                        return ToolOutcome::error("the marble pool is gone");
                    };
                    pool.browser_security_challenge_handoff(&owner, scope, challenge.clone())
                }
            })
            .with_desktop(self.desktop.clone())
            .with_marble({
                let pool = Arc::downgrade(self);
                let owner = marble.id.clone();
                let root = root.to_path_buf();
                move |scope, name, arguments| {
                    let Some(pool) = pool.upgrade() else {
                        return ToolOutcome::error("the marble pool is gone");
                    };
                    pool.marble_tool(&owner, &root, scope, name, arguments)
                }
            });
        let sessions = if slot == 0 {
            self.sessions.join(&marble.id)
        } else {
            self.sessions
                .join(&marble.id)
                .join("lanes")
                .join(slot.to_string())
        };
        std::fs::create_dir_all(&sessions).map_err(|error| {
            format!("cannot create {}'s session directory: {error}", marble.name)
        })?;
        // The command is built per marble so nothing about one engine leaks into
        // another, and `current_dir` is set again by the conversation.
        let mut command = (self.factory)();
        tag_runtime_command(&mut command, marble, slot);
        command.current_dir(root);
        let conversation = Conversation::spawn_with_router(
            command,
            root,
            &sessions,
            HostPolicy::asking(),
            self.approvals.clone(),
            router,
            self.events.clone(),
        )
        .map_err(|error| format!("{} could not start its engine: {error}", marble.name))?;
        let (steer, steer_rx) = mpsc::channel();
        let instructions_marble = marble.clone();
        let instructions_state = Arc::downgrade(&self.state);
        let factory = Arc::clone(&self.factory);
        let respawn_marble = marble.clone();
        let conversation = conversation
            .with_steering(steer_rx)
            .with_product(Arc::clone(&self.state))
            .with_speaker(&marble.name)
            .with_model({
                let state = self.lock_state();
                (!state.model.trim().is_empty()).then(|| state.model.trim().to_string())
            })
            .with_instructions_fn(move |cwd| {
                let (marble, roster) = instructions_state
                    .upgrade()
                    .map(|state| {
                        let state = state.lock().unwrap_or_else(|error| error.into_inner());
                        let marble = state
                            .prism
                            .get(&instructions_marble.id)
                            .cloned()
                            .unwrap_or_else(|| instructions_marble.clone());
                        (marble, state.prism.marbles.clone())
                    })
                    .unwrap_or_else(|| (instructions_marble.clone(), Vec::new()));
                crate::conversation::marble_session_instructions(&marble, &roster, cwd)
            })
            .with_respawn(move || {
                let mut command = factory();
                tag_runtime_command(&mut command, &respawn_marble, slot);
                command
            });
        let shutdown = conversation.shutdown_handle();
        let engine = Arc::new(Mutex::new(conversation));
        let watched = Arc::downgrade(&engine);
        let state = Arc::downgrade(&self.state);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let (Some(engine), Some(state)) = (watched.upgrade(), state.upgrade()) else {
                    break;
                };
                if let Ok(mut conversation) = engine.try_lock() {
                    conversation.check_idle_transport(&state);
                }
            }
        });
        let mut engines = self
            .engines
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let slots = engines
            .entry(marble.id.clone())
            .or_insert_with(|| (0..MARBLE_ENGINES).map(|_| None).collect());
        if let Some(existing) = slots[slot].as_ref() {
            // Another turn started this slot meanwhile; keep the first engine.
            let existing = Arc::clone(&existing.conversation);
            drop(engines);
            let _ = engine
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .shutdown();
            return Ok(existing);
        }
        slots[slot] = Some(PrismEngine {
            conversation: Arc::clone(&engine),
            shutdown,
            steer,
        });
        tracing::info!(marble = %marble.name, slot, workspace = %root.display(), "started a prism engine");
        Ok(engine)
    }

    pub(crate) fn steer(&self, marble_id: &str, request: SteerRequest) -> bool {
        let slot = {
            let state = self.lock_state();
            state
                .conversations
                .iter()
                .find(|record| record.id == request.conversation_id)
                .map(|record| usize::from(record.lane))
                .filter(|slot| *slot < MARBLE_ENGINES)
                .unwrap_or(0)
        };
        self.engines
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(marble_id)
            .and_then(|slots| slots.get(slot))
            .and_then(Option::as_ref)
            .is_some_and(|engine| engine.steer.send(request).is_ok())
    }

    /// Writes a handoff line into the asker's transcript and into Everyone.
    fn record_ask(
        &self,
        asker_id: &str,
        task_id: &str,
        scope_conversation: &str,
        entry: crate::state::HandoffEntry,
    ) -> Option<String> {
        let snapshot = {
            let mut state = self.lock_state();
            let conversation = if scope_conversation.is_empty() {
                state
                    .prism
                    .get(asker_id)
                    .map(|marble| marble.conversation_id.clone())
                    .unwrap_or_default()
            } else {
                scope_conversation.to_string()
            };
            let before = state.transcript.len();
            crate::everyone::record_handoff(&mut state, &conversation, task_id, &entry);
            let parent_conversation = if state
                .everyone_pending
                .contains_key(&format!("task:{task_id}"))
            {
                crate::everyone::EVERYONE_CONVERSATION
            } else {
                conversation.as_str()
            };
            let parent = state.transcript[before..]
                .iter()
                .find(|e| e.conversation_id == parent_conversation && e.kind == "handoff")
                .map(|e| (e.conversation_id.clone(), e.id.clone()));
            let thread = if entry.status == "asked" {
                parent
                    .and_then(|(cv, id)| state.create_thread(&cv, &id))
                    .map(|t| t.id)
            } else {
                None
            };
            if let Some(thread_id) = thread.as_deref() {
                for row in &mut state.transcript {
                    if let Some(handoff) = row.handoff.as_mut()
                        && !entry.batch_id.is_empty()
                        && handoff.batch_id == entry.batch_id
                        && handoff.to == entry.to
                        && handoff.instruction == entry.instruction
                    {
                        handoff.thread_id = thread_id.to_string();
                    }
                }
            }
            state.bump();
            (state.clone(), thread)
        };
        self.persist(&snapshot.0);
        let published_thread = snapshot
            .1
            .clone()
            .filter(|thread| !thread.is_empty())
            .unwrap_or_else(|| entry.thread_id.clone());
        self.events.publish(
            scope_conversation,
            task_id,
            "handoff",
            serde_json::json!({
                "from": entry.from,
                "to": entry.to,
                "status": entry.status,
                "batchId": entry.batch_id,
                "workerTaskId": entry.worker_task_id,
                "threadId": published_thread,
            }),
        );
        snapshot.1
    }

    /// Run one marble's turn to settlement.
    #[allow(clippy::too_many_arguments)]
    fn run_marble(
        self: &Arc<Self>,
        marble: &PrismMarble,
        root: PathBuf,
        text: &str,
        thread_id: Option<String>,
        client: Option<crate::state::ClientMessage>,
        device_time_zone: Option<String>,
        group: Option<GroupTurn<'_>>,
        attachments: &[AttachmentRecord],
        routine: Option<RoutineFire>,
    ) -> Option<crate::MarbleReply> {
        let ticket = self
            .thread_tickets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&std::thread::current().id());
        let conversation_id = if group.is_some() {
            let id = crate::everyone::session_id(&marble.id, thread_id.as_deref());
            crate::everyone::ensure_session(&mut self.lock_state(), &id);
            id
        } else if let Some(ticket) = ticket
            .as_ref()
            .filter(|ticket| ticket.mode == routing::RouteMode::FollowUp)
        {
            // A follow-up belongs to the exact conversation that opened the
            // ticket, even when that user chat is not the marble's roster chat.
            let id = ticket.asker_conversation.clone();
            let mut state = self.lock_state();
            state.conversation_mut(&id).updated_at = now_millis();
            drop(state);
            id
        } else if let Some(id) = ticket.as_ref().and_then(|ticket| {
            routing::ticket_session(ticket.mode, &marble.id, thread_id.as_deref())
        }) {
            let mut state = self.lock_state();
            crate::everyone::ensure_session(&mut state, &id);
            state.conversation_mut(&id).marble_id = Some(marble.id.clone());
            drop(state);
            id
        } else {
            self.turn_conversation(marble, thread_id.as_deref())
        };
        if let Some(group) = &group {
            let state = self.lock_state();
            if group.cancel.load(Ordering::Relaxed) || state.control.paused {
                return None;
            }
        }
        let claimed = self
            .dispatch_claims
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&std::thread::current().id());
        {
            let mut state = self.lock_state();
            if let Some(chat) = &claimed {
                state.prism.release_turn(&marble.id, chat);
            }
            state.prism.claim_turn(&marble.id, &conversation_id);
        }
        let mut turn_claim = Some(TurnClaim {
            pool: Arc::clone(self),
            marble: marble.id.clone(),
            chat: Mutex::new(conversation_id.clone()),
        });
        let hold = self.reserve_slot(&marble.id, &conversation_id);
        let engine = match self.engine(marble, &root, hold.slot) {
            Ok(engine) => engine,
            Err(error) => {
                self.fail_before_acceptance(
                    marble,
                    text,
                    &error,
                    thread_id.as_deref(),
                    client.as_ref(),
                    group.as_ref().and_then(GroupTurn::failure),
                );
                self.resume_held();
                return None;
            }
        };
        let mut guard = engine.lock().unwrap_or_else(|error| error.into_inner());
        let refreshed;
        let marble = if let Some(group) = &group {
            let state = self.lock_state();
            if group.cancel.load(Ordering::Relaxed) || state.control.paused {
                return None;
            }
            let still_member = if !group.validate_membership {
                true
            } else if let Some(entry_id) = group.everyone_entry {
                state.transcript.iter().any(|entry| entry.id == entry_id)
                    && (marble.id == "marble"
                        || state
                            .prism
                            .get(&marble.id)
                            .is_some_and(PrismMarble::in_everyone))
                    && thread_id
                        .as_ref()
                        .is_some_and(|id| RoundScope::Everyone(id.clone()).record(&state).is_ok())
            } else {
                state.threads.iter().any(|thread| {
                    Some(thread.id.as_str()) == thread_id.as_deref()
                        && !thread.archived
                        && thread.group.as_ref().is_some_and(|group| {
                            !group.closed && group.members.contains(&marble.id)
                        })
                })
            };
            if !still_member {
                return None;
            }
            refreshed = if marble.id == "marble" {
                state.prism.default_marble()
            } else {
                state.prism.get(&marble.id)?.clone()
            };
            &refreshed
        } else {
            marble
        };
        let conversation = &mut *guard;
        conversation.set_store(self.store.as_deref());
        conversation.set_knowledge_owner(&marble.id);
        conversation.set_agent_tools(if group.as_ref().is_some_and(|group| group.cheap) {
            Some(crate::tools::AgentTools {
                native: Vec::new(),
                allowed: vec![
                    crate::tools::COUNCIL_CRITIQUE.into(),
                    crate::tools::COUNCIL_VOTE.into(),
                ],
                pebbles: Some(0),
            })
        } else {
            marble.card.as_ref().map(|card| card.tools.clone())
        });
        conversation.set_autonomy(marble.card.as_ref().and_then(|card| card.autonomy.clone()));
        {
            let state = self.lock_state();
            let roster = state
                .prism
                .marbles
                .iter()
                .filter(|other| other.id != marble.id)
                .map(|other| other.name.clone())
                .collect();
            conversation.set_roster(roster, marble.id == "lead");
            conversation.set_read_only_posture(!state.control.profile.allows_writes());
            let (restricted, allowed_hosts) = state.control.browser_policy();
            conversation.set_browser_policy(restricted, allowed_hosts);
        }
        if group.as_ref().is_some_and(|group| group.cheap) {
            // Council votes and critiques are structured judgments, not open-
            // ended composition. Their separate lane starts on the host model
            // and removes long generation, extra deliberation, images, native
            // tools, and every host tool except the structured artifacts.
            conversation.set_session_limits(Some(2_048), Some(256), Some(false));
        } else if let Some(card) = marble.card.as_ref() {
            conversation.set_session_limits(
                card.max_tokens,
                card.reasoning_budget,
                card.image_input,
            );
        } else {
            conversation.set_session_limits(None, None, Some(true));
        }
        let host_model = self.lock_state().model.trim().to_owned();
        conversation.set_model((!host_model.is_empty()).then_some(host_model));
        conversation.set_card_model(if group.as_ref().is_some_and(|group| group.cheap) {
            // Critique/vote judgment passes use the host default model as the
            // cheap baseline rather than a member's premium per-Marble choice.
            // An empty host default leaves Core's configured default in place.
            None
        } else {
            marble.model("")
        });
        if let Some(retry) = group.as_ref().and_then(|group| group.retry_task_id) {
            self.lock_state()
                .conversation_mut(&conversation_id)
                .retry_task_id = retry.into();
        }
        let mut accepted: Option<(String, String)> = None;
        let request_id = crate::next_request_id();
        let mut live_turn = self
            .live
            .begin(text, &marble.name, &conversation_id, &request_id);
        let mut input = crate::normalize::engine_input(
            &self.lock_state(),
            Some(&conversation_id),
            &marble.id,
            text,
            None,
        );
        if routine.as_ref().is_some_and(|fire| fire.quiet) {
            input
                .context
                .push(glass_runtime_client::protocol::ContextBlock::Text {
                    text: crate::routine::no_result_instruction(),
                });
        }
        if let Some(group) = &group {
            input.text = format!("{}\n\n{}", group.context, input.text);
        } else if let Some(context) = thread_id
            .as_deref()
            .and_then(|id| self.lock_state().thread_preamble(id))
        {
            input.text = format!("{context}\n\n{}", input.text);
        }
        if !attachments.is_empty()
            && let Some(data_dir) = self.store.as_ref().and_then(|store| store.data_dir())
        {
            let allow_images = marble
                .card
                .as_ref()
                .and_then(|card| card.image_input)
                .unwrap_or(true);
            let turn_workspace = self
                .store
                .as_ref()
                .and_then(|s| {
                    let ws_scope = crate::everyone::group_session_thread(&conversation_id)
                        .unwrap_or(conversation_id.as_str());
                    s.conversation_root(ws_scope).map(|r| r.join("workspace"))
                })
                .unwrap_or_else(|| root.clone());
            let store = AttachmentStore::new(data_dir.to_path_buf(), Some(turn_workspace));
            let (images, context, note) = store.project_for_turn(attachments, allow_images);
            input.images.extend(images);
            input.context.extend(context);
            if let Some(note) = note {
                input.text = format!("{note}\n\n{}", input.text);
            }
        }
        let turn = crate::MarbleTurn {
            device_time_zone,
            conversation_id: (!conversation_id.is_empty()).then_some(conversation_id),
            request_id,
            task_id: None,
            input,
        };
        // Task IDs stop one responder. The registered round flag also stops
        // the remaining responders when a new message or the host stops the round.
        let cancel = Arc::new(AtomicBool::new(false));
        let round_cancel = group.as_ref().map(|group| group.cancel.as_ref());
        let cancel_requested = || {
            cancel.load(Ordering::Relaxed)
                || round_cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        };
        let mut on_accepted = |conversation_id: &str, task_id: &str| {
            if let Some((_, previous)) =
                accepted.replace((conversation_id.to_string(), task_id.to_string()))
            {
                self.cancels.forget(&previous);
            }
            if let Some(ticket) = &ticket {
                if !ticket.attachments.is_empty() {
                    self.reply_attachments
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .entry(task_id.to_string())
                        .or_default()
                        .extend(ticket.attachments.clone());
                }
                self.task_chains
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(task_id.to_string(), ticket.chain.clone());
                let mut ticket = ticket.clone();
                ticket.entry.worker_task_id = task_id.to_string();
                self.task_tickets
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(task_id.to_string(), ticket);
            }
            if let Some(depth) = self
                .pending_depths
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&marble.id)
            {
                self.task_depths
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(task_id.to_string(), depth);
            }
            // The stop switch reaches a swarm exactly like a typed turn: the
            // worker's cancel table is the one place that knows every task id.
            self.cancels.register(task_id, Arc::clone(&cancel));
            let snapshot = {
                let mut state = self.lock_state();
                if let Some(ticket) = &ticket {
                    if !ticket.attachments.is_empty() {
                        state
                            .reply_attachments
                            .entry(task_id.to_string())
                            .or_default()
                            .extend(ticket.attachments.clone());
                    }
                    for row in &mut state.transcript {
                        if let Some(handoff) = row.handoff.as_mut()
                            && handoff.batch_id == ticket.entry.batch_id
                            && handoff.to == marble.id
                            && handoff.instruction == ticket.entry.instruction
                        {
                            handoff.worker_task_id = task_id.to_string();
                        }
                    }
                }
                // A turn that started without a named chat now has one: claim
                // it, and keep the chat on the engine slot holding its session.
                {
                    let mut chat = turn_claim
                        .as_ref()
                        .expect("turn claim lives while the turn runs")
                        .chat
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    if *chat != conversation_id {
                        state.prism.release_turn(&marble.id, &chat);
                        state.prism.claim_turn(&marble.id, conversation_id);
                        conversation_id.clone_into(&mut chat);
                    }
                }
                let now = now_millis();
                let title = truncate(text, 64);
                let record = state.conversation_mut(conversation_id);
                if record.lane == crate::state::ConversationRecord::UNASSIGNED_LANE {
                    record.lane = hold.slot as u8;
                }
                if record.title.is_empty() {
                    record.title = format!("{} · {title}", marble.name);
                }
                record.updated_at = now;
                if !record.task_ids.iter().any(|id| id == task_id) {
                    record.task_ids.push(task_id.to_string());
                }
                if let Some(fire) = &routine {
                    // The firing's run was counted when admission held it; the
                    // ledger only learns the engine's real task id now, so the
                    // settlement below can find this routine again.
                    state.routines.note_admitted(&fire.routine_id, task_id);
                }
                state.upsert_task(TaskRecord {
                    marble_id: marble.id.clone(),
                    id: task_id.to_string(),
                    conversation_id: conversation_id.to_string(),
                    status: "running".into(),
                    owner: "prism".into(),
                    prompt: text.to_string(),
                    at: now,
                    routine_id: routine
                        .as_ref()
                        .map(|fire| fire.routine_id.clone())
                        .unwrap_or_default(),
                });
                if let Some(ticket) = &ticket {
                    routing::board_task_worker_started(
                        &mut state,
                        &ticket.board_task_id,
                        task_id,
                        &marble.id,
                    );
                }
                state.bind_thread(task_id, thread_id.as_deref());
                if group.is_none() && ticket.is_none() {
                    state.push_transcript(TranscriptEntry {
                        id: client
                            .as_ref()
                            .map(|message| message.entry_id.clone())
                            .unwrap_or_default(),
                        client_message_id: client.as_ref().map(|message| message.id.clone()),
                        conversation_id: conversation_id.to_string(),
                        kind: "user".into(),
                        text: text.to_string(),
                        task_id: task_id.to_string(),
                        at: now,
                        attachments: attachments.to_vec(),
                        ..Default::default()
                    });
                }
                let explicit = state
                    .conversations
                    .iter()
                    .any(|record| record.id == conversation_id && record.marble_id.is_some());
                state.prism.note_task(
                    &marble.id,
                    if explicit { "" } else { conversation_id },
                    task_id,
                );
                if let Some(entry_id) = group.as_ref().and_then(|group| group.everyone_entry) {
                    reserve_round_reply(
                        &mut state,
                        entry_id,
                        task_id,
                        marble,
                        thread_id.as_deref(),
                        group.as_ref().and_then(|group| group.round_reservation),
                    );
                } else if let Some(ticket) = ticket.as_ref().filter(|ticket| ticket.everyone) {
                    crate::everyone::reserve_routed_reply(
                        &mut state,
                        task_id,
                        &marble.id,
                        &marble.name,
                        ticket.everyone_thread.as_deref(),
                    );
                } else if group.is_none() {
                    crate::everyone::claim(&mut state, &format!("marble:{}", marble.id), task_id);
                }
                state.bump();
                state.clone()
            };
            self.persist(&snapshot);
            self.publish_task_event(task_id, "task.created");
            self.publish_marble_worker(&marble.id);
            if let Some(ticket) = &ticket {
                self.publish_board_task(&ticket.board_task_id, "task.updated");
            }
            if let Some(client) = &client
                && let Some(entry) = snapshot
                    .transcript
                    .iter()
                    .find(|entry| entry.id == client.entry_id)
            {
                self.events.publish(
                    conversation_id,
                    task_id,
                    "entry",
                    serde_json::to_value(entry).unwrap(),
                );
            }
            self.events.publish(
                conversation_id,
                task_id,
                "state",
                json!({ "revision": snapshot.revision, "status": "running", "marble": marble.id }),
            );
        };
        // A dispatched turn is cancellable from the control panel exactly like a
        // typed one, because it lands in the same registry.
        let result = run_turn(
            &turn,
            conversation,
            TurnOptions {
                group: group.is_some(),
                cancel: Some(cancel.as_ref()),
                round_cancel,
                on_accepted: Some(&mut on_accepted),
                live: live_turn.as_mut(),
                max_turn_tokens: marble.card.as_ref().map(|card| card.max_tokens_per_turn),
            },
        );
        let reply = match result {
            Ok(mut reply) => {
                self.cancels.forget(&reply.task_id);
                self.task_depths
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&reply.task_id);
                let attachments = self
                    .reply_attachments
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&reply.task_id)
                    .unwrap_or_default();
                let routed = self
                    .task_tickets
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&reply.task_id);
                let handed_off = routed
                    .as_ref()
                    .is_some_and(|ticket| ticket.mode == routing::RouteMode::Handoff);
                // Quiet delivery applies in the marble engine exactly as it
                // does in the worker: a bare sentinel with no attachments is
                // the routine saying "nothing worth posting", not a reply.
                let routine_sentinel = routine.as_ref().is_some_and(|fire| fire.quiet)
                    && !reply.cancelled
                    && reply.text.trim() == crate::routine::NO_RESULT_SENTINEL;
                let suppress_routine_result = routine_sentinel && attachments.is_empty();
                let (snapshot, removed) = {
                    let mut state = self.lock_state();
                    state.reply_attachments.remove(&reply.task_id);
                    if group.is_some() && cancel_requested() {
                        reply.cancelled = true;
                    }
                    let now = now_millis();
                    let status = if reply.cancelled {
                        "cancelled"
                    } else {
                        "completed"
                    };
                    state.set_task_status(&reply.task_id, status);
                    if let Some(ticket) = &routed {
                        routing::board_task_worker_settled(
                            &mut state,
                            &ticket.board_task_id,
                            &reply.task_id,
                            if status == "completed" {
                                "succeeded"
                            } else {
                                status
                            },
                            "",
                        );
                    }
                    state.conversation_mut(&reply.conversation_id).updated_at = now;
                    if (group.is_none() || !reply.cancelled)
                        && !suppress_routine_result
                        && !reply.reasoning.trim().is_empty()
                    {
                        state.push_reasoning_in_order(TranscriptEntry {
                            conversation_id: reply.conversation_id.clone(),
                            kind: "reasoning".into(),
                            text: reply.reasoning.clone(),
                            task_id: reply.task_id.clone(),
                            at: now,
                            ..Default::default()
                        });
                    }
                    if (group.is_none() || !reply.cancelled)
                        && !handed_off
                        && !suppress_routine_result
                        && (!reply.text.trim().is_empty() || !attachments.is_empty())
                    {
                        state.push_transcript(TranscriptEntry {
                            conversation_id: reply.conversation_id.clone(),
                            kind: "assistant".into(),
                            text: reply.text.clone(),
                            task_id: reply.task_id.clone(),
                            at: now,
                            attachments: attachments.clone(),
                            ..Default::default()
                        });
                    }
                    state.prism.note_settled(&marble.id, status, "");
                    if routine.is_some() {
                        state.routines.note_settled(
                            &reply.task_id,
                            if suppress_routine_result {
                                "silent"
                            } else {
                                status
                            },
                        );
                    }
                    let mut removed = Vec::new();
                    if group
                        .as_ref()
                        .is_some_and(|group| group.everyone_entry.is_some())
                        && (reply.cancelled || reply.text.trim().is_empty())
                    {
                        crate::everyone::settle_mirror(&mut state, &reply.task_id);
                        state.transcript.retain(|entry| {
                            if entry.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                                && entry.kind == "pending"
                                && entry.task_id == reply.task_id
                            {
                                removed.push((entry.id.clone(), entry.thread_id.clone()));
                                false
                            } else {
                                true
                            }
                        });
                        state.flush_everyone();
                        if !removed.is_empty()
                            && let Some(thread) = &thread_id
                        {
                            state.refresh_thread(thread);
                        }
                    } else {
                        crate::everyone::mirror_settlement(
                            &mut state,
                            &reply.task_id,
                            &reply.text,
                            status,
                            &attachments,
                        );
                    }
                    state.settle_knowledge(&reply, &marble.id, text);
                    state.bump();
                    (state.clone(), removed)
                };
                // The ledger is settled before the lane claim leaves. Publishing
                // or routed delivery below can wake clients immediately, so a
                // follow-up must never see a completed task behind a stale
                // `marble_busy` claim.
                drop(turn_claim.take());
                self.persist(&snapshot);
                if let Some(ticket) = &routed {
                    self.publish_board_task(&ticket.board_task_id, "task.settled");
                }
                self.publish_task_event(&reply.task_id, "task.settled");
                self.publish_marble_worker(&marble.id);
                for (id, thread) in removed {
                    self.events.publish(
                        crate::everyone::EVERYONE_CONVERSATION,
                        &reply.task_id,
                        "entry_removed",
                        json!({"id": id, "thread_id": thread}),
                    );
                }
                self.events.publish(
                    &reply.conversation_id,
                    &reply.task_id,
                    "state",
                    json!({
                        "revision": snapshot.revision,
                        "status": if reply.cancelled { "cancelled" } else { "completed" },
                        "marble": marble.id,
                    }),
                );
                if let Some(fire) = &routine {
                    self.events.publish(
                        &reply.conversation_id,
                        &reply.task_id,
                        "routine.settled",
                        json!({
                            "routineId": fire.routine_id,
                            "taskId": reply.task_id,
                            "status": if suppress_routine_result { "silent" } else if reply.cancelled { "cancelled" } else { "completed" },
                            "posted": !suppress_routine_result && !reply.cancelled,
                        }),
                    );
                }
                if let Some(ticket) = &routed {
                    let routed_result = if reply.cancelled && reply.text.trim().is_empty() {
                        Err("the turn was stopped before any result was captured".to_owned())
                    } else if reply.cancelled {
                        Ok((
                            format!(
                                "{}\n\n(The turn was stopped before finishing; this is the partial result that was captured.)",
                                reply.text.trim_end()
                            ),
                            attachments,
                        ))
                    } else {
                        Ok((reply.text.clone(), attachments))
                    };
                    self.deliver(ticket, marble, &reply.task_id, routed_result);
                }
                Some(reply)
            }
            Err(error) => {
                let routed = accepted.as_ref().and_then(|(_, task)| {
                    self.reply_attachments
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .remove(task);
                    self.task_tickets
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .remove(task)
                });
                if let (Some(ticket), Some((_, task))) = (routed.as_ref(), accepted.as_ref()) {
                    self.deliver(ticket, marble, task, Err(error.to_string()));
                } else if let Some(ticket) = ticket.as_ref().filter(|_| accepted.is_none()) {
                    self.deliver(ticket, marble, "", Err(error.to_string()));
                }
                if accepted.is_none() {
                    if conversation.transport_failed() {
                        self.lock_state()
                            .presence
                            .runtime
                            .note_engine_failure(conversation.engine_id(), error.to_string());
                    }
                    if !cancel_requested() {
                        self.fail_before_acceptance(
                            marble,
                            text,
                            &error.to_string(),
                            thread_id.as_deref(),
                            client.as_ref(),
                            group.as_ref().and_then(GroupTurn::failure),
                        );
                    }
                    drop(guard);
                    self.resume_held();
                    return None;
                }
                let snapshot = {
                    let mut state = self.lock_state();
                    let now = now_millis();
                    if conversation.transport_failed() {
                        state
                            .presence
                            .runtime
                            .note_engine_failure(conversation.engine_id(), error.to_string());
                    }
                    if let Some((conversation_id, task_id)) = &accepted {
                        self.task_depths
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .remove(task_id);
                        self.cancels.forget(task_id);
                        if group.is_some() && cancel_requested() {
                            state.set_task_status(task_id, "cancelled");
                        } else {
                            state.set_task_status(task_id, "failed");
                            state.record_failure(conversation_id, task_id, &error.to_string());
                        }
                        if let Some(ticket) = routed.as_ref() {
                            routing::board_task_worker_settled(
                                &mut state,
                                &ticket.board_task_id,
                                task_id,
                                if group.is_some() && cancel_requested() {
                                    "cancelled"
                                } else {
                                    "failed"
                                },
                                &error.to_string(),
                            );
                        }
                        crate::everyone::mirror_settlement(&mut state, task_id, "", "failed", &[]);
                        state.conversation_mut(conversation_id).updated_at = now;
                    }
                    state
                        .prism
                        .note_settled(&marble.id, "failed", crate::failure::MESSAGE);
                    state.bump();
                    state.clone()
                };
                drop(turn_claim.take());
                self.persist(&snapshot);
                if let Some(ticket) = routed.as_ref() {
                    self.publish_board_task(&ticket.board_task_id, "task.settled");
                }
                if let Some((_, task_id)) = &accepted {
                    self.publish_task_event(task_id, "task.settled");
                }
                self.publish_marble_worker(&marble.id);
                self.events.publish(
                    "",
                    "",
                    "prism",
                    json!({
                        "marble": marble.id,
                        "status": "failed",
                        "message": crate::failure::MESSAGE,
                        "revision": snapshot.revision,
                    }),
                );
                None
            }
        };
        if let Some((_, task_id)) = &accepted
            && let Some(desktop) = &self.desktop
        {
            desktop.release_task(task_id);
        }
        drop(guard);
        self.resume_held();
        reply
    }

    fn fail_before_acceptance(
        &self,
        marble: &PrismMarble,
        text: &str,
        error: &str,
        thread_id: Option<&str>,
        client: Option<&crate::state::ClientMessage>,
        round_failure: Option<RoundFailure<'_>>,
    ) {
        let task_id = format!("failed-{}", crate::next_request_id());
        let conversation_id = self.turn_conversation(marble, thread_id);
        let snapshot = {
            let mut state = self.lock_state();
            let conversation_id = if conversation_id.is_empty() {
                format!("recovered-{task_id}")
            } else {
                conversation_id
            };
            let now = now_millis();
            let checkpoint = state
                .conversations
                .iter()
                .find(|record| record.id == conversation_id)
                .and_then(|record| {
                    state
                        .tasks
                        .iter()
                        .rev()
                        .find(|task| {
                            task.conversation_id == conversation_id
                                && task.status != "queued"
                                && !task.id.starts_with("queued-")
                        })
                        .filter(|task| task.id == record.retry_task_id && task.prompt == text)
                        .and_then(|task| record.checkpoint_at(&task.id))
                });
            let conversation = state.conversation_mut(&conversation_id);
            if let Some(checkpoint) = checkpoint {
                conversation.set_checkpoint(task_id.clone(), checkpoint);
            }
            if conversation.title.is_empty() {
                conversation.title = format!("{} · {}", marble.name, truncate(text, 64));
            }
            conversation.updated_at = now;
            conversation.task_ids.push(task_id.clone());
            state.upsert_task(TaskRecord {
                id: task_id.clone(),
                conversation_id: conversation_id.clone(),
                marble_id: marble.id.clone(),
                status: "failed".into(),
                owner: "prism".into(),
                prompt: text.to_string(),
                at: now,
                ..Default::default()
            });
            state.bind_thread(&task_id, thread_id);
            if let Some(client) = client {
                state.push_transcript(TranscriptEntry {
                    id: client.entry_id.clone(),
                    client_message_id: Some(client.id.clone()),
                    conversation_id: conversation_id.clone(),
                    kind: "user".into(),
                    text: text.into(),
                    task_id: task_id.clone(),
                    at: now,
                    ..Default::default()
                });
            }
            state.record_failure(&conversation_id, &task_id, error);
            if let Some(round) = round_failure {
                reserve_round_reply(
                    &mut state,
                    round.entry,
                    &task_id,
                    marble,
                    thread_id,
                    round.reservation,
                );
            } else if !crate::everyone::is_group_session(&conversation_id) {
                crate::everyone::claim(&mut state, &format!("marble:{}", marble.id), &task_id);
            }
            crate::everyone::mirror_settlement(&mut state, &task_id, "", "failed", &[]);
            state
                .prism
                .note_settled(&marble.id, "failed", crate::failure::MESSAGE);
            state.bump();
            state.clone()
        };
        self.persist(&snapshot);
        self.publish_task_event(&task_id, "task.created");
        self.publish_task_event(&task_id, "task.settled");
        self.publish_marble_worker(&marble.id);
        self.events.publish(
            "",
            &task_id,
            "prism",
            json!({ "marble": marble.id, "status": "failed", "message": crate::failure::MESSAGE }),
        );
    }

    fn turn_conversation(&self, marble: &PrismMarble, thread: Option<&str>) -> String {
        let mut state = self.lock_state();
        if state
            .everyone_pending
            .contains_key(&format!("marble:{}", marble.id))
            || thread.is_some_and(|id| {
                id.starts_with("council-thread-")
                    || state.threads.iter().any(|thread| {
                        thread.id == id
                            && (thread.conversation_id == crate::everyone::EVERYONE_CONVERSATION
                                || thread.group.is_some())
                    })
            })
        {
            let id = crate::everyone::session_id(&marble.id, thread);
            crate::everyone::ensure_session(&mut state, &id);
            // Everyone sessions are synthetic and per-speaker, but they do not
            // appear in the roster's stored conversation id. Own the record
            // explicitly so a follow-up turn returns to this ticket's session
            // instead of falling back to an old private chat.
            state.conversation_mut(&id).marble_id = Some(marble.id.clone());
            return id;
        }
        if keeps_conversation(&state, marble) {
            claim_conversation(&mut state, &marble.conversation_id, &marble.id);
            return marble.conversation_id.clone();
        }
        let id = state
            .prism
            .get(&marble.id)
            .map(|m| m.conversation_id.clone())
            .unwrap_or_default();
        if id.is_empty() && self.store.is_some() {
            let id = format!("chat-{}", crate::next_request_id());
            if let Some(marble) = state.prism.find_mut(&marble.id) {
                marble.conversation_id.clone_from(&id);
            }
            let record = state.conversation_mut(&id);
            record.needs_engine_session = true;
            record.marble_id = Some(marble.id.clone());
            return id;
        }
        claim_conversation(&mut state, &id, &marble.id);
        id
    }

    /// Stop every prism engine, used when a marble leaves the roster.
    pub fn shutdown_marble(&self, id: &str) {
        if let Some(marble) = self.lock_state().prism.get(id).cloned()
            && let Ok(workspace) = self.workspace_root(&marble)
            && let Some(browser) = &self.browser
        {
            browser.release(&workspace);
        }
        let engine = self
            .engines
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
        for engine in engine.into_iter().flatten().flatten() {
            engine.shutdown.store(true, Ordering::Relaxed);
            let mut guard = engine
                .conversation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let _ = guard.shutdown();
        }
    }

    /// Stop every marble engine, so a host shutdown does not leave orphans.
    pub fn shutdown(&self) {
        let engines: Vec<_> = {
            let mut map = self
                .engines
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            map.drain().collect()
        };
        for (id, engine) in engines
            .into_iter()
            .flat_map(|(id, slots)| slots.into_iter().flatten().map(move |e| (id.clone(), e)))
        {
            engine.shutdown.store(true, Ordering::Relaxed);
            let mut guard = engine
                .conversation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Err(error) = guard.shutdown() {
                tracing::warn!(marble = %id, %error, "could not stop a prism engine");
            }
        }
        if let Some(browser) = &self.browser {
            browser.release_all();
        }
    }
}

fn truncate(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let mut title: String = trimmed.chars().take(limit).collect();
    title.push('…');
    title
}

/// Errors from a prism turn are stringly, because they cross a thread boundary
/// into the roster rather than into `Result`-returning product code.
impl From<MarbleError> for DispatchRefusal {
    fn from(error: MarbleError) -> Self {
        refuse(500, "prism_failed", error.to_string())
    }
}

/// Whether a turn for `marble` stays in the chat it names, such as a
/// follow-up returning to the default Marble's chat that asked.
/// The chat a Marble's turn runs in belongs to that Marble, so the chat list
/// and header name it rather than the default Marble.
fn claim_conversation(state: &mut ProductState, id: &str, marble: &str) {
    if let Some(record) = state
        .conversations
        .iter_mut()
        .find(|record| record.id == id)
        && record.marble_id.is_none()
    {
        record.marble_id = Some(marble.to_string());
    }
}

fn keeps_conversation(state: &ProductState, marble: &PrismMarble) -> bool {
    if marble.conversation_id.is_empty() {
        return false;
    }
    match state.conversation_agent(&marble.conversation_id) {
        Some(agent) => agent.id == marble.id,
        None => {
            marble.id == "marble"
                && state.conversations.iter().any(|record| {
                    record.id == marble.conversation_id
                        && record.marble_id.as_deref().is_none_or(|id| id == "marble")
                })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_marble_runs_other_chats_until_every_engine_is_busy() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.claim_turn(&id, "a");
        assert!(state.busy_in(&id, "a"));
        assert!(!state.busy_in(&id, "b"));
        assert!(!state.busy_in(&id, ""));
        for chat in ["b", "c", "d"] {
            state.claim_turn(&id, chat);
        }
        assert!(state.busy_in(&id, "e"));
        for chat in ["a", "b", "c", "d"] {
            state.release_turn(&id, chat);
        }
        assert!(!state.busy_in(&id, "a"));
        assert!(state.turns.is_empty());
    }

    #[test]
    fn a_chat_keeps_its_slot_and_a_new_chat_takes_an_idle_one() {
        assert_eq!(pick_slot(Some(2), &[0, 0, 1, 0]), 2);
        assert_eq!(pick_slot(None, &[1, 0, 0, 0]), 1);
        assert_eq!(pick_slot(None, &[1, 1, 0, 0]), 2);
        assert_eq!(pick_slot(None, &[2, 1, 3, 1]), 1);
        assert_eq!(pick_slot(Some(9), &[1, 0, 0, 0]), 1);
    }

    #[test]
    fn a_marbles_turn_claims_an_unowned_chat_but_never_takes_one_over() {
        let mut state = ProductState::default();
        state.conversation_mut("chat-ask").marble_id = None;
        state.conversation_mut("chat-lead").marble_id = Some("lead".into());
        claim_conversation(&mut state, "chat-ask", "reviewer");
        claim_conversation(&mut state, "chat-lead", "reviewer");
        let owner = |id: &str| {
            state
                .conversations
                .iter()
                .find(|record| record.id == id)
                .and_then(|record| record.marble_id.clone())
        };
        assert_eq!(owner("chat-ask").as_deref(), Some("reviewer"));
        assert_eq!(owner("chat-lead").as_deref(), Some("lead"));
    }

    #[test]
    fn a_follow_up_returns_to_the_default_marbles_chat_that_asked() {
        let mut state = ProductState::default();
        let finance = state
            .prism
            .add("Finance", "money", "circle", 20, "", "")
            .unwrap()
            .clone();
        state.conversation_mut("chat-default").marble_id = Some("marble".into());
        state.conversation_mut("chat-finance").marble_id = Some(finance.id.clone());
        let mut asker = state.prism.default_marble();
        asker.conversation_id = "chat-default".into();
        assert!(keeps_conversation(&state, &asker));
        asker.conversation_id = "chat-finance".into();
        assert!(!keeps_conversation(&state, &asker));
        asker.conversation_id = "chat-missing".into();
        assert!(!keeps_conversation(&state, &asker));
        let mut finance = finance;
        finance.conversation_id = "chat-finance".into();
        assert!(keeps_conversation(&state, &finance));
    }

    use super::*;
    use crate::control::ControlState;

    #[test]
    fn built_in_roles_include_the_base_shell_browser_and_workspace_kit() {
        for role in [
            "marble",
            "lead",
            "engineer",
            "researcher",
            "shopper",
            "designer",
            "finance",
            "reviewer",
        ] {
            let (native, allowed) = role_tools(role).expect("built-in role");
            assert!(native.iter().any(|tool| tool == "bash"), "{role} shell");
            assert!(
                native.contains(&crate::tools::BROWSER_TOOLS.to_string()),
                "{role} browser"
            );
            assert!(
                allowed.contains(&crate::tools::WORKSPACE_WRITE),
                "{role} workspace write"
            );
            assert!(
                allowed.contains(&crate::tools::BOARD_UPDATE),
                "{role} team board"
            );
            assert!(
                allowed.contains(&crate::tools::MARBLE_DELEGATE),
                "{role} group delegation"
            );
            assert!(
                allowed.contains(&crate::tools::CLI_START),
                "{role} coding CLI orchestration"
            );
        }
        let (lead, _) = role_tools("lead").unwrap();
        assert!(lead.contains(&crate::tools::DESKTOP_CONTROL.to_string()));
        let (engineer, _) = role_tools("engineer").unwrap();
        assert!(!engineer.contains(&crate::tools::DESKTOP_CONTROL.to_string()));
    }

    #[test]
    fn build31_grants_wave3_output_tools_to_builtin_roles() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        for marble in &mut state.marbles {
            if let Some(card) = marble.card.as_mut() {
                card.tools.allowed.retain(|tool| {
                    !BUILD31_HOST_TOOLS.contains(&tool.as_str())
                        && !BUILD32_HOST_TOOLS.contains(&tool.as_str())
                });
            }
        }
        if let Some(card) = state.default_card.as_mut() {
            card.tools.allowed.retain(|tool| {
                !BUILD31_HOST_TOOLS.contains(&tool.as_str())
                    && !BUILD32_HOST_TOOLS.contains(&tool.as_str())
            });
        }
        state.tools_version = 30;

        assert!(state.upgrade_tools());
        let default_card = state.default_card.as_ref().unwrap();
        for tool in [
            crate::tools::CHANNEL_DRAFT,
            crate::tools::CHANNEL_SEND,
            crate::tools::PAGE_CREATE,
            crate::tools::MEDIA_GENERATE_IMAGE,
            crate::tools::MEDIA_UPLOAD_DRIVE,
        ] {
            assert!(
                default_card.tools.allows(tool),
                "default Marble holds {tool}"
            );
        }
        let researcher = state
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(researcher.tools.allows(crate::tools::PAGE_CREATE));
        assert!(researcher.tools.allows(crate::tools::PAGE_LIST));
        assert!(!researcher.tools.allows(crate::tools::CHANNEL_SEND));
        assert!(!researcher.tools.allows(crate::tools::MEDIA_GENERATE_IMAGE));
        assert!(!researcher.tools.allows(crate::tools::MEDIA_UPLOAD_DRIVE));
    }

    #[test]
    fn build34_grants_usage_only_to_exact_builtin_role_shapes() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        for marble in &mut state.marbles {
            if let Some(card) = marble.card.as_mut() {
                card.tools
                    .allowed
                    .retain(|tool| tool != crate::tools::USAGE_GET);
            }
        }
        if let Some(card) = state.default_card.as_mut() {
            card.tools
                .allowed
                .retain(|tool| tool != crate::tools::USAGE_GET);
        }
        state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| tool != crate::tools::MEMORY_REMEMBER);
        state.tools_version = 33;

        assert!(state.upgrade_tools());
        assert!(
            state
                .default_card
                .as_ref()
                .unwrap()
                .tools
                .allows(crate::tools::USAGE_GET)
        );
        let engineer = state
            .marbles
            .iter()
            .find(|marble| marble.id == "engineer")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(engineer.tools.allows(crate::tools::USAGE_GET));
        let researcher = state
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(
            !researcher.tools.allows(crate::tools::USAGE_GET),
            "an owner-customized role does not silently gain a new capability"
        );
    }

    #[test]
    fn build29_grants_group_delegation_to_nonleads_without_restoring_lead_removals() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        for id in ["researcher", "engineer"] {
            let card = state
                .marbles
                .iter_mut()
                .find(|marble| marble.id == id)
                .unwrap()
                .card
                .as_mut()
                .unwrap();
            card.tools
                .allowed
                .retain(|tool| tool != crate::tools::MARBLE_DELEGATE);
        }
        let custom_id = state
            .add("Scout", "research", "star", 180, "", "")
            .unwrap()
            .id
            .clone();
        let default_card = state.default_card.clone();
        let custom = state.find_mut(&custom_id).unwrap();
        custom.card = default_card;
        custom
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| tool != crate::tools::MARBLE_DELEGATE);
        state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| tool != crate::tools::MARBLE_DELEGATE);
        state.tools_version = 28;

        assert!(state.upgrade_tools());
        for id in ["researcher", "engineer", custom_id.as_str()] {
            let card = state
                .marbles
                .iter()
                .find(|marble| marble.id == id)
                .unwrap()
                .card
                .as_ref()
                .unwrap();
            assert!(
                card.tools.allows(crate::tools::MARBLE_DELEGATE),
                "{id} gains group delegation"
            );
        }
        let lead = state
            .marbles
            .iter()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(
            !lead.tools.allows(crate::tools::MARBLE_DELEGATE),
            "a deliberate Lead removal is not resurrected"
        );
    }

    #[test]
    fn build30_grants_cli_tools_even_when_a_role_card_is_customized() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        for role in ["lead", "researcher"] {
            let card = state
                .marbles
                .iter_mut()
                .find(|marble| marble.id == role)
                .unwrap()
                .card
                .as_mut()
                .unwrap();
            card.tools
                .allowed
                .retain(|tool| !BUILD30_HOST_TOOLS.contains(&tool.as_str()));
        }
        state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| tool != crate::tools::CONNECTOR_LIST);
        state.tools_version = 29;

        assert!(state.upgrade_tools());
        for role in ["lead", "researcher"] {
            let card = state
                .marbles
                .iter()
                .find(|marble| marble.id == role)
                .unwrap()
                .card
                .as_ref()
                .unwrap();
            for tool in BUILD30_HOST_TOOLS {
                assert!(card.tools.allows(tool), "{role} gained {tool}");
            }
        }
        let researcher = state
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(
            !researcher.tools.allows(crate::tools::CONNECTOR_LIST),
            "an unrelated owner customization is preserved"
        );
    }

    #[test]
    fn post33_cli_tool_removal_is_not_resurrected() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        state.tools_version = 30;
        state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| tool != crate::tools::CLI_START);

        assert!(state.upgrade_tools());
        let researcher = state
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(!researcher.tools.allows(crate::tools::CLI_START));
    }

    #[test]
    fn build30_does_not_implicitly_grant_cli_tools_to_custom_nonrole_cards() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        let custom_id = state
            .add("Scout", "research", "star", 180, "", "")
            .unwrap()
            .id
            .clone();
        let default_card = state.default_card.clone();
        let custom = state.find_mut(&custom_id).unwrap();
        custom.card = default_card;
        custom
            .card
            .as_mut()
            .unwrap()
            .tools
            .allowed
            .retain(|tool| !BUILD30_HOST_TOOLS.contains(&tool.as_str()));
        state.tools_version = 29;

        assert!(state.upgrade_tools());
        let custom = state
            .marbles
            .iter()
            .find(|marble| marble.id == custom_id.as_str())
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        for tool in BUILD30_HOST_TOOLS {
            assert!(!custom.tools.allows(tool), "custom card gained {tool}");
        }
    }

    #[test]
    fn retired_core_desktop_tools_are_removed_without_losing_host_desktop_access() {
        let mut card = AgentCard::default();
        card.tools.native = vec![
            "web_search".into(),
            "desktop_status".into(),
            "desktop_control".into(),
            "desktop_act".into(),
        ];
        assert!(retire_core_desktop_tools(&mut card));
        assert_eq!(
            card.tools.native,
            [
                "web_search".to_string(),
                crate::tools::DESKTOP_CONTROL.into()
            ]
        );
        assert!(!retire_core_desktop_tools(&mut card));
    }

    #[test]
    fn v20_upgrade_preserves_customized_lead_lists_while_adding_missing_base_kit() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        state.tools_version = CUSTOM_TOOLS_VERSION;
        let lead = state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_mut()
            .unwrap();
        lead.tools.native = vec!["web_search".into(), "desktop_status".into()];
        lead.tools.allowed = vec![crate::tools::WORKSPACE_READ.into()];
        assert!(state.upgrade_tools());
        let lead = state
            .marbles
            .iter()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert_eq!(
            lead.tools.native,
            [
                "bash".to_string(),
                crate::tools::BROWSER_TOOLS.to_string(),
                crate::tools::DESKTOP_CONTROL.to_string(),
                "web_search".to_string()
            ]
        );
        assert!(!lead.tools.native.iter().any(|tool| tool == "web_fetch"));
        assert_eq!(
            lead.tools.allowed,
            vec![
                crate::tools::CLI_LIST.to_string(),
                crate::tools::CLI_READ.to_string(),
                crate::tools::CLI_SEND.to_string(),
                crate::tools::CLI_START.to_string(),
                crate::tools::CLI_STATUS.to_string(),
                crate::tools::CLI_STOP.to_string(),
                crate::tools::COUNCIL_CONVENE.to_string(),
                crate::tools::COUNCIL_CRITIQUE.to_string(),
                crate::tools::COUNCIL_DECIDE.to_string(),
                crate::tools::COUNCIL_PROPOSE.to_string(),
                crate::tools::COUNCIL_VOTE.to_string(),
                crate::tools::WORKSPACE_READ.to_string(),
                crate::tools::WORKSPACE_WRITE.to_string(),
            ]
        );

        let mut legacy = PrismState::default();
        assert!(legacy.install_template());
        legacy.tools_version = CUSTOM_TOOLS_VERSION - 1;
        let lead = legacy
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_mut()
            .unwrap();
        lead.tools.native = vec!["custom_native".into()];
        lead.tools.allowed = vec![crate::tools::WORKSPACE_READ.into()];
        assert!(legacy.upgrade_tools());
        let lead = legacy
            .marbles
            .iter()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(!lead.tools.native.iter().any(|tool| tool == "custom_native"));
        assert!(
            lead.tools
                .native
                .contains(&crate::tools::DESKTOP_CONTROL.into())
        );
    }

    #[test]
    fn v26_role_cards_gain_only_the_base_capabilities_the_old_split_denied() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        state.tools_version = 27;
        for role in ["lead", "reviewer"] {
            let card = state
                .marbles
                .iter_mut()
                .find(|marble| marble.id == role)
                .unwrap()
                .card
                .as_mut()
                .unwrap();
            card.tools.native = legacy_v26_role_native(role).unwrap();
            card.tools.allowed = legacy_v26_role_allowed(role).unwrap();
        }

        assert!(state.upgrade_tools());
        for role in ["lead", "reviewer"] {
            let card = state
                .marbles
                .iter()
                .find(|marble| marble.id == role)
                .unwrap()
                .card
                .as_ref()
                .unwrap();
            assert!(
                card.tools.native.iter().any(|tool| tool == "bash"),
                "{role}"
            );
            assert!(card.tools.browser(), "{role}");
            assert!(card.tools.allows(crate::tools::WORKSPACE_WRITE), "{role}");
            assert!(card.tools.allows(crate::tools::BOARD_UPDATE), "{role}");
        }
    }

    #[test]
    fn v26_upgrade_preserves_a_browser_removal_while_adding_previously_missing_tools() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        state.tools_version = 27;
        let researcher = state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_mut()
            .unwrap();
        researcher.tools.native = legacy_v26_role_native("researcher")
            .unwrap()
            .into_iter()
            .filter(|tool| tool != crate::tools::BROWSER_TOOLS)
            .collect();
        researcher.tools.allowed = legacy_v26_role_allowed("researcher").unwrap();

        assert!(state.upgrade_tools());
        let researcher = state
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(!researcher.tools.browser());
        assert!(researcher.tools.native.iter().any(|tool| tool == "bash"));
        assert!(researcher.tools.allows(crate::tools::WORKSPACE_WRITE));
    }

    #[test]
    fn v26_upgrade_preserves_desktop_and_sign_in_removals() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        state.tools_version = 27;
        let lead = state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_mut()
            .unwrap();
        lead.tools.native = legacy_v26_role_native("lead")
            .unwrap()
            .into_iter()
            .filter(|tool| tool != crate::tools::DESKTOP_CONTROL)
            .collect();
        lead.tools.allowed = legacy_v26_role_allowed("lead")
            .unwrap()
            .into_iter()
            .filter(|tool| tool != crate::tools::BROWSER_SIGN_IN_HANDOFF)
            .collect();

        assert!(state.upgrade_tools());
        let lead = state
            .marbles
            .iter()
            .find(|marble| marble.id == "lead")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(!lead.tools.desktop());
        assert!(!lead.tools.allows(crate::tools::BROWSER_SIGN_IN_HANDOFF));
        assert!(lead.tools.native.iter().any(|tool| tool == "bash"));
        assert!(lead.tools.browser());
        assert!(lead.tools.allows(crate::tools::WORKSPACE_WRITE));
    }

    #[test]
    fn current_tool_version_keeps_browser_read_disabled_after_restart() {
        let mut state = PrismState::default();
        state.install_template();
        assert_eq!(state.tools_version, TOOLS_VERSION);
        let researcher = state
            .marbles
            .iter_mut()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_mut()
            .unwrap();
        researcher.tools.native = vec!["web_search".into(), crate::tools::BROWSER_ACT.into()];
        researcher
            .tools
            .allowed
            .retain(|tool| !tool.starts_with("glass.browser."));

        let serialized = serde_json::to_value(&state).unwrap();
        let mut restarted = serde_json::from_value::<PrismState>(serialized).unwrap();
        assert!(!restarted.install_template());
        let researcher = restarted
            .marbles
            .iter()
            .find(|marble| marble.id == "researcher")
            .unwrap()
            .card
            .as_ref()
            .unwrap();
        assert!(!researcher.tools.browser_read());
        assert!(!researcher.tools.allows_host_tool("glass.browser.snapshot"));
    }

    #[test]
    fn automatic_group_round_first_wave_remains_lead_only() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec![
                "lead".into(),
                "researcher".into(),
                "engineer".into(),
                "reviewer".into(),
                "finance".into(),
            ],
            ..GroupThread::default()
        };
        let mut visited = Vec::new();
        let mut pending_route = VecDeque::new();

        let wave = select_round_wave(
            &state,
            &group,
            false,
            None,
            &mut pending_route,
            &mut VecDeque::new(),
            "compare the implementation options",
            &mut visited,
            &[],
            true,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = wave
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["lead"]);
        assert!(
            wave.iter()
                .all(|candidate| candidate.handoff_source.is_empty())
        );
        assert_eq!(visited, ["lead"]);
    }

    #[test]
    fn everyone_round_route_fill_is_capped_by_the_engine_pool() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec![
                "marble".into(),
                "lead".into(),
                "researcher".into(),
                "engineer".into(),
                "designer".into(),
                "reviewer".into(),
            ],
            ..GroupThread::default()
        };
        let mut visited = Vec::new();
        let mut pending_route: VecDeque<String> =
            ["researcher", "engineer", "designer", "reviewer", "lead"]
                .into_iter()
                .map(str::to_owned)
                .collect();

        let first = select_round_wave(
            &state,
            &group,
            true,
            None,
            &mut pending_route,
            &mut VecDeque::new(),
            "everyone compare the options",
            &mut visited,
            &[],
            true,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = first
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["researcher", "engineer", "designer", "reviewer"]);

        let second = select_round_wave(
            &state,
            &group,
            true,
            None,
            &mut pending_route,
            &mut VecDeque::new(),
            "everyone compare the options",
            &mut visited,
            &[],
            false,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = second
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["lead"]);
    }

    #[test]
    fn round_route_members_precede_handoffs_without_losing_them() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec!["lead".into(), "researcher".into(), "engineer".into()],
            ..GroupThread::default()
        };
        let mut visited = vec!["lead".to_owned()];
        let mut pending_route: VecDeque<String> = vec!["engineer".into()].into_iter().collect();
        let reply = "@researcher please check the source before we answer".to_owned();

        let wave = select_round_wave(
            &state,
            &group,
            true,
            None,
            &mut pending_route,
            &mut VecDeque::new(),
            "check this together",
            &mut visited,
            &[("Lead".into(), reply.clone())],
            false,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = wave
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["engineer", "researcher"]);
        assert_eq!(wave[1].handoff_source, reply);
    }

    #[test]
    fn handoff_overflow_waits_for_the_next_wave_instead_of_being_dropped() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec![
                "lead".into(),
                "researcher".into(),
                "engineer".into(),
                "designer".into(),
            ],
            ..GroupThread::default()
        };
        let mut visited = vec!["lead".to_owned()];
        let mut pending_route: VecDeque<String> = vec!["designer".into()].into_iter().collect();
        let mut pending_handoffs = VecDeque::new();
        let replies = [
            ("Lead".into(), "@researcher check the source".into()),
            (
                "Reviewer".into(),
                "@engineer check the implementation".into(),
            ),
        ];

        let first = select_round_wave(
            &state,
            &group,
            true,
            None,
            &mut pending_route,
            &mut pending_handoffs,
            "check this together",
            &mut visited,
            &replies,
            false,
            1,
        );
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].agent.id, "designer");
        assert_eq!(pending_handoffs.len(), 2);

        let second = select_round_wave(
            &state,
            &group,
            true,
            None,
            &mut pending_route,
            &mut pending_handoffs,
            "check this together",
            &mut visited,
            &[],
            false,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = second
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["researcher", "engineer"]);
    }

    #[test]
    fn retry_round_selects_only_the_interrupted_member() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec!["lead".into(), "researcher".into(), "engineer".into()],
            ..GroupThread::default()
        };
        let retry = TaskRecord {
            marble_id: "engineer".into(),
            ..TaskRecord::default()
        };
        let mut visited = Vec::new();
        let mut pending_route: VecDeque<String> = vec!["researcher".into()].into_iter().collect();

        let wave = select_round_wave(
            &state,
            &group,
            true,
            Some(&retry),
            &mut pending_route,
            &mut VecDeque::new(),
            "continue the round",
            &mut visited,
            &[],
            true,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = wave
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["engineer"]);
        assert_eq!(pending_route.len(), 1);

        let next = select_round_wave(
            &state,
            &group,
            true,
            Some(&retry),
            &mut pending_route,
            &mut VecDeque::new(),
            "continue the round",
            &mut visited,
            &[],
            false,
            MARBLE_ENGINES,
        );
        assert!(next.is_empty());
    }

    #[test]
    fn retry_route_restores_only_unfinished_parallel_members() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let thread = "thread-retry";
        let prompt = "compare the options";
        state.push_transcript(TranscriptEntry {
            conversation_id: crate::everyone::EVERYONE_CONVERSATION.into(),
            kind: "user".into(),
            text: prompt.into(),
            thread_id: Some(thread.into()),
            routing: Some(crate::everyone::RoutingNote {
                mode: crate::everyone::RoutingMode::Mentioned,
                names: vec!["Researcher".into(), "Engineer".into(), "Reviewer".into()],
                ids: Vec::new(),
            }),
            at: 10,
            ..Default::default()
        });
        for (marble, status, at) in [
            ("researcher", "completed", 20),
            ("engineer", "interrupted", 21),
            ("reviewer", "interrupted", 22),
        ] {
            state.upsert_task(TaskRecord {
                id: format!("task-{marble}"),
                conversation_id: crate::everyone::session_id(marble, Some(thread)),
                marble_id: marble.into(),
                status: status.into(),
                owner: "prism".into(),
                prompt: prompt.into(),
                at,
                ..Default::default()
            });
        }
        let retry = state
            .tasks
            .iter()
            .find(|task| task.marble_id == "engineer")
            .unwrap()
            .clone();

        let route = retry_everyone_route(&state, thread, &retry);
        assert_eq!(route.ids, ["engineer", "reviewer"]);

        state.transcript.clear();
        let route = retry_everyone_route(&state, thread, &retry);
        assert_eq!(route.ids, ["engineer"]);
    }

    #[test]
    fn retrying_an_explicitly_parallel_round_selects_the_unfinished_wave() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let group = GroupThread {
            members: vec![
                "marble".into(),
                "lead".into(),
                "researcher".into(),
                "engineer".into(),
                "reviewer".into(),
            ],
            ..GroupThread::default()
        };
        let retry = TaskRecord {
            marble_id: "engineer".into(),
            ..TaskRecord::default()
        };
        let mut visited = Vec::new();
        let mut pending_route: VecDeque<String> = vec!["engineer".into(), "reviewer".into()]
            .into_iter()
            .collect();

        let wave = select_round_wave(
            &state,
            &group,
            true,
            Some(&retry),
            &mut pending_route,
            &mut VecDeque::new(),
            "continue the round",
            &mut visited,
            &[],
            true,
            MARBLE_ENGINES,
        );
        let ids: Vec<&str> = wave
            .iter()
            .map(|candidate| candidate.agent.id.as_str())
            .collect();
        assert_eq!(ids, ["engineer", "reviewer"]);
    }

    #[test]
    fn accepting_a_parallel_round_turn_claims_its_reserved_order_once() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let marble = state.prism.get("researcher").unwrap().clone();
        let source = "round:round-one:researcher";
        crate::everyone::reserve(
            &mut state,
            "entry-one",
            source,
            "researcher",
            "Researcher",
            Some("thread-one"),
        );

        reserve_round_reply(
            &mut state,
            "entry-one",
            "task-one",
            &marble,
            Some("thread-one"),
            Some(source),
        );
        assert!(!state.everyone_pending.contains_key(source));
        assert!(state.everyone_pending.contains_key("task:task-one"));
        let order = state.everyone_orders.get("entry-one").unwrap();
        assert_eq!(
            order
                .iter()
                .filter(|key| key.as_str() == "task:task-one")
                .count(),
            1
        );
        assert_eq!(
            state
                .transcript
                .iter()
                .filter(|entry| entry.kind == "pending" && entry.task_id == "task-one")
                .count(),
            1
        );
    }

    #[test]
    fn an_idle_everyone_lane_rejects_a_later_held_candidate() {
        let mut state = ProductState::default();
        let thread = state.start_everyone_thread("FIFO").id;
        let scope = RoundScope::Everyone(thread.clone());
        let root = std::env::temp_dir();
        let pool = Arc::new(PrismPool::new(PrismPoolParts {
            factory: Arc::new(|| panic!("a rejected candidate cannot start an engine")),
            core_binary: None,
            cwd: root.clone(),
            sessions: root.clone(),
            state: Arc::new(Mutex::new(state)),
            store: None,
            live: LiveStore::in_data_dir(&root),
            events: EventBus::default(),
            cancels: CancelRegistry::default(),
            approvals: ApprovalInbox::default(),
            timeout: Duration::from_secs(1),
        }));
        pool.lock_state().control.paused = true;
        let hold = |text: &str| {
            pool.start_everyone_round(thread.clone(), text.into(), None, None, Vec::new(), false)
                .unwrap()
                .held
                .unwrap()
                .id
        };
        let first = hold("First");
        let second = hold("Second");
        pool.lock_state().control.paused = false;
        let lane = pool.groups.lock().unwrap().get(&scope).unwrap().clone();
        let _running = lane.running.lock().unwrap();
        let stale_dispatch = pool.start_round(
            scope,
            "Second".into(),
            None,
            None,
            RoundSource::Held(&second),
            Vec::new(),
        );
        if let Some(cancel) = lane.lock_state().latest.as_ref() {
            cancel.store(true, Ordering::Relaxed);
        }
        assert!(matches!(stale_dispatch, Err((409, "queue_entry_not_head"))));
        let state = pool.lock_state();
        assert_eq!(
            state
                .control
                .queue
                .iter()
                .map(|entry| &entry.id)
                .collect::<Vec<_>>(),
            [&first, &second]
        );
        assert!(state.transcript.is_empty());
    }

    fn steering_test_pool(state: ProductState) -> Arc<PrismPool> {
        let root = std::env::temp_dir();
        Arc::new(PrismPool::new(PrismPoolParts {
            factory: Arc::new(|| panic!("steering admission tests do not start engines")),
            core_binary: None,
            cwd: root.clone(),
            sessions: root.clone(),
            state: Arc::new(Mutex::new(state)),
            store: None,
            live: LiveStore::in_data_dir(&root),
            events: EventBus::default(),
            cancels: CancelRegistry::default(),
            approvals: ApprovalInbox::default(),
            timeout: Duration::from_secs(1),
        }))
    }

    #[test]
    fn an_owner_correction_is_recorded_without_cancelling_the_active_round() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let thread = state.start_everyone_thread("FIFO").id;
        let scope = RoundScope::Everyone(thread.clone());
        let pool = steering_test_pool(state);
        let lane = pool
            .groups
            .lock()
            .unwrap()
            .entry(scope)
            .or_default()
            .clone();
        let active_cancel = Arc::new(AtomicBool::new(false));
        lane.lock_state().latest = Some(active_cancel.clone());

        let round = pool
            .start_everyone_round(
                thread.clone(),
                "@designer instead focus on the layout".into(),
                None,
                None,
                Vec::new(),
                false,
            )
            .unwrap();

        assert!(round.steered);
        assert!(!round.queued);
        assert_eq!(round.steered_turns, 0);
        assert!(!active_cancel.load(Ordering::Relaxed));
        let state = pool.lock_state();
        let row = state
            .transcript
            .iter()
            .find(|entry| entry.thread_id.as_deref() == Some(thread.as_str()))
            .expect("steering row");
        assert_eq!(row.kind, "user");
        assert_eq!(row.text, "@designer instead focus on the layout");
        drop(state);
        let lane_state = lane.lock_state();
        let pending = lane_state.steering.front().expect("pending steering");
        assert_eq!(pending.kind, PendingRoundKind::Steer);
        assert_eq!(pending.route_ids, ["designer"]);
        assert!(pending.replaces_route);
    }

    #[test]
    fn an_independent_owner_message_queues_behind_the_active_round() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let thread = state.start_everyone_thread("FIFO").id;
        let scope = RoundScope::Everyone(thread.clone());
        let pool = steering_test_pool(state);
        let lane = pool
            .groups
            .lock()
            .unwrap()
            .entry(scope)
            .or_default()
            .clone();
        let active_cancel = Arc::new(AtomicBool::new(false));
        lane.lock_state().latest = Some(active_cancel.clone());

        let round = pool
            .start_everyone_round(
                thread,
                "new task: review the billing copy".into(),
                None,
                None,
                Vec::new(),
                true,
            )
            .unwrap();

        assert!(round.queued);
        assert!(!round.steered);
        assert!(!active_cancel.load(Ordering::Relaxed));
        let lane_state = lane.lock_state();
        let pending = lane_state.steering.front().expect("queued owner message");
        assert_eq!(pending.kind, PendingRoundKind::Queued);
        assert!(pending.route_ids.is_empty());
    }

    fn pending_round_message(
        kind: PendingRoundKind,
        entry_id: &str,
        delivery: Option<SteerDelivery>,
    ) -> PendingRoundMessage {
        PendingRoundMessage {
            kind,
            entry_id: entry_id.into(),
            text: format!("owner input {entry_id}"),
            client: None,
            zone: None,
            attachments: Vec::new(),
            route_ids: Vec::new(),
            replaces_route: false,
            delivery,
        }
    }

    #[test]
    fn delivered_immediate_steering_is_not_started_again_as_a_follow_on() {
        let lane = GroupLane::default();
        let delivered = SteerDelivery::new("entry-delivered".into());
        let undelivered = SteerDelivery::new("entry-undelivered".into());
        lane.lock_state().steering.push_back(pending_round_message(
            PendingRoundKind::Steer,
            "entry-delivered",
            Some(delivered.clone()),
        ));
        lane.lock_state().steering.push_back(pending_round_message(
            PendingRoundKind::Steer,
            "entry-undelivered",
            Some(undelivered),
        ));
        delivered.mark_delivered();

        let follow_on = lane.pop_idle_follow_on().expect("undelivered correction");

        assert_eq!(follow_on.entry_id, "entry-undelivered");
        assert!(lane.lock_state().steering.is_empty());
    }

    #[test]
    fn independent_messages_remain_follow_ons_even_after_delivered_corrections() {
        let lane = GroupLane::default();
        let delivered = SteerDelivery::new("entry-delivered".into());
        lane.lock_state().steering.push_back(pending_round_message(
            PendingRoundKind::Steer,
            "entry-delivered",
            Some(delivered.clone()),
        ));
        lane.lock_state().steering.push_back(pending_round_message(
            PendingRoundKind::Queued,
            "entry-independent",
            None,
        ));
        delivered.mark_delivered();

        let follow_on = lane
            .pop_idle_follow_on()
            .expect("independent owner message");

        assert_eq!(follow_on.kind, PendingRoundKind::Queued);
        assert_eq!(follow_on.entry_id, "entry-independent");
        assert!(lane.pop_idle_follow_on().is_none());
    }

    #[test]
    fn boundary_consumption_requires_a_reply_unless_core_acknowledged_delivery() {
        let acknowledged = SteerDelivery::new("entry-acknowledged".into());
        let unacknowledged = SteerDelivery::new("entry-unacknowledged".into());
        acknowledged.mark_delivered();
        let steering = vec![
            pending_round_message(
                PendingRoundKind::Steer,
                "entry-acknowledged",
                Some(acknowledged),
            ),
            pending_round_message(
                PendingRoundKind::Steer,
                "entry-unacknowledged",
                Some(unacknowledged),
            ),
        ];

        assert_eq!(
            consumed_boundary_entries(&steering, false),
            HashSet::from(["entry-acknowledged".to_string()])
        );
        assert_eq!(
            consumed_boundary_entries(&steering, true),
            HashSet::from([
                "entry-acknowledged".to_string(),
                "entry-unacknowledged".to_string()
            ])
        );
    }

    #[test]
    fn cancelled_boundary_replies_do_not_consume_unacknowledged_steering() {
        let reply = |cancelled: bool| crate::MarbleReply {
            conversation_id: "conversation".into(),
            task_id: "task".into(),
            text: "reply".into(),
            reasoning: String::new(),
            usage: None,
            cancelled,
            group_action: None,
            knowledge_action: None,
        };

        assert!(!boundary_reply_delivered(&[Some(reply(true))]));
        assert!(boundary_reply_delivered(&[
            Some(reply(true)),
            Some(reply(false))
        ]));
    }

    #[test]
    fn steering_route_replacement_reorders_pending_work_and_reopens_named_members() {
        let mut pending: VecDeque<String> = vec!["researcher".into(), "engineer".into()]
            .into_iter()
            .collect();
        let mut visited = vec!["designer".to_owned(), "lead".to_owned()];
        let steering = [PendingRoundMessage {
            kind: PendingRoundKind::Steer,
            entry_id: "entry-steer".into(),
            text: "@designer instead take over".into(),
            client: None,
            zone: None,
            attachments: Vec::new(),
            route_ids: vec!["designer".into()],
            replaces_route: true,
            delivery: None,
        }];

        apply_steering_route(&steering, &mut pending, &mut visited);

        assert_eq!(pending.iter().collect::<Vec<_>>(), ["designer"]);
        assert_eq!(visited, ["lead"]);
    }

    #[test]
    fn additive_steering_mentions_lead_the_route_without_losing_pending_members() {
        let mut pending: VecDeque<String> = vec!["researcher".into(), "engineer".into()]
            .into_iter()
            .collect();
        let mut visited = Vec::new();
        let steering = [PendingRoundMessage {
            kind: PendingRoundKind::Steer,
            entry_id: "entry-steer".into(),
            text: "@designer can you look too".into(),
            client: None,
            zone: None,
            attachments: Vec::new(),
            route_ids: vec!["designer".into()],
            replaces_route: false,
            delivery: None,
        }];

        apply_steering_route(&steering, &mut pending, &mut visited);

        assert_eq!(
            pending.iter().collect::<Vec<_>>(),
            ["designer", "researcher", "engineer"]
        );
    }

    #[test]
    fn delivered_steering_does_not_reopen_visited_members_or_reorder_pending_work() {
        let delivered = SteerDelivery::new("entry-steer".into());
        delivered.mark_delivered();
        let mut pending: VecDeque<String> = vec!["bob".into()].into_iter().collect();
        let mut visited = vec!["ada".to_owned()];
        let steering = [PendingRoundMessage {
            kind: PendingRoundKind::Steer,
            entry_id: "entry-steer".into(),
            text: "@ada second".into(),
            client: None,
            zone: None,
            attachments: Vec::new(),
            route_ids: vec!["ada".into()],
            replaces_route: true,
            delivery: Some(delivered),
        }];

        apply_steering_route(&steering, &mut pending, &mut visited);

        assert_eq!(pending.iter().collect::<Vec<_>>(), ["bob"]);
        assert_eq!(visited, ["ada"]);
    }

    #[test]
    fn active_round_steer_requests_include_member_sessions_but_not_ticket_work() {
        let mut state = ProductState::default();
        state.prism.install_template();
        let thread = "thread-one";
        for (id, conversation) in [
            (
                "engineer",
                crate::everyone::session_id("engineer", Some(thread)),
            ),
            (
                "researcher",
                crate::everyone::ticket_session_id("researcher", thread),
            ),
        ] {
            state.upsert_task(TaskRecord {
                id: format!("task-{id}"),
                conversation_id: conversation,
                marble_id: id.into(),
                status: "running".into(),
                owner: "prism".into(),
                prompt: "round prompt".into(),
                ..Default::default()
            });
        }

        let requests = round_steer_requests(
            &state,
            thread,
            "use the other file",
            &[],
            &SteerDelivery::new("entry-steer".into()),
        );
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "engineer");
        assert_eq!(requests[0].1.task_id, "task-engineer");
        assert!(
            round_steer_requests(
                &state,
                thread,
                "redirect",
                &["researcher".into()],
                &SteerDelivery::new("entry-steer".into()),
            )
            .is_empty()
        );
    }

    fn roster() -> PrismState {
        let mut state = PrismState::default();
        state
            .add("Scout", "reads the repo", "hex", 210, "", "")
            .unwrap();
        state
            .add("Forge", "writes the patch", "shield", 12, "src", "")
            .unwrap();
        state
    }

    #[test]
    fn a_roster_names_marble_and_refuses_duplicates() {
        let mut state = roster();
        assert_eq!(state.marbles.len(), 2);
        assert_eq!(state.marbles[0].name, "Scout");
        assert_eq!(state.marbles[0].state, "idle");
        assert_eq!(
            state.add("scout", "", "circle", 0, "", "").unwrap_err(),
            "a marble is already named scout",
            "names are compared without case, so a roster cannot show two Scouts"
        );
        assert!(state.add("", "", "circle", 0, "", "").is_err());
        assert!(state.add("Nova", "", "octagon", 0, "", "").is_err());
        assert!(state.add("Nova", "", "star", 0, "../outside", "").is_err());
        assert!(state.add("Nova", "", "star", 0, "/etc", "").is_err());
    }

    #[test]
    fn the_roster_is_bounded_so_it_stays_scannable() {
        let mut state = PrismState::default();
        for index in 0..PRISM_LIMIT {
            state
                .add(&format!("marble {index}"), "", "circle", 0, "", "")
                .unwrap();
        }
        let error = state
            .add("one too many", "", "circle", 0, "", "")
            .unwrap_err();
        assert!(error.contains("at most"));
        let glyphs: std::collections::BTreeSet<_> =
            state.marbles.iter().map(|agent| &agent.glyph).collect();
        let hues: std::collections::BTreeSet<_> =
            state.marbles.iter().map(|agent| agent.hue).collect();
        assert_eq!(glyphs.len(), PRISM_LIMIT);
        assert_eq!(hues.len(), PRISM_LIMIT);
    }

    #[test]
    fn template_migration_and_custom_edits_reserve_builtin_avatars() {
        let mut state = PrismState::default();
        assert!(state.install_template());
        let id = state
            .add("Scout", "", "hex", 42, "", "")
            .unwrap()
            .id
            .clone();
        let custom = state.find_mut(&id).unwrap();
        (custom.glyph, custom.hue) = ("hex".into(), 42);
        assert!(state.install_template());
        assert!(!state.install_template());
        state
            .update(&id, None, None, Some("drop"), Some(280), None, None)
            .unwrap();

        let (glyphs, hues) = reserved_avatars();
        let custom = state.get(&id).unwrap();
        assert!(!glyphs.contains(&custom.glyph));
        assert!(!hues.contains(&custom.hue));
        for (id, glyph, hue) in BUILTIN_AVATARS {
            let entry = if id == "marble" {
                state.default_marble()
            } else {
                state.get(id).unwrap().clone()
            };
            assert_eq!((entry.glyph.as_str(), entry.hue), (glyph, hue));
        }
    }

    #[test]
    fn an_edit_validates_before_mutating_and_a_new_workspace_moves_the_marble() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.marbles[0].conversation_id = "conv-1".into();
        assert!(
            state
                .update(&id, Some("forge"), None, None, None, None, None)
                .is_err()
        );
        assert_eq!(
            state.marbles[0].name, "Scout",
            "a refused rename changes nothing"
        );
        state
            .update(
                &id,
                Some("Lookout"),
                Some("scans"),
                Some("cross"),
                Some(300),
                None,
                None,
            )
            .unwrap();
        assert_eq!(state.marbles[0].name, "Lookout");
        assert_eq!(state.marbles[0].glyph, "cross");
        assert_eq!(state.marbles[0].hue, 300);
        assert_eq!(state.marbles[0].conversation_id, "conv-1");

        state
            .update(&id, None, None, None, None, Some("src/glass"), None)
            .unwrap();
        assert_eq!(state.marbles[0].workspace, "src/glass");
        assert!(
            state.marbles[0].conversation_id.is_empty(),
            "a marble that moves starts a conversation where it now works"
        );
        assert_eq!(state.remove(&id).unwrap(), "");
        assert!(
            state
                .update(&id, None, None, None, None, None, None)
                .is_err()
        );
    }

    #[test]
    fn a_persona_reaches_the_instructions_and_restarts_the_chat() {
        let mut state = PrismState::default();
        let ada = state
            .add("Ada", "writer", "star", 40, "", "dry wit, short sentences")
            .unwrap()
            .id
            .clone();
        state.add("Ben", "checker", "hex", 210, "", "").unwrap();
        let roster = state.marbles.clone();
        let marble = state.get(&ada).unwrap();
        let instructions = crate::conversation::marble_session_instructions(
            marble,
            &roster,
            std::path::Path::new("."),
        );
        assert!(instructions.contains("You are Ada"), "{instructions}");
        assert!(
            instructions.contains("dry wit, short sentences"),
            "{instructions}"
        );
        assert!(instructions.contains("Ben — checker"), "{instructions}");
        assert!(
            instructions.contains(crate::conversation::SESSION_INSTRUCTIONS),
            "the product posture still follows: {instructions}"
        );

        // An edited persona marks the identity changed, and restarting keeps
        // the transcript while dropping the conversation id the engine knew.
        state.marbles[0].conversation_id = "conv-1".into();
        assert!(
            state
                .update(&ada, None, None, None, None, None, Some("warmer"))
                .unwrap()
        );
        state.restart_conversation(&ada);
        assert!(state.get(&ada).unwrap().conversation_id.is_empty());
        assert_eq!(state.get(&ada).unwrap().persona, "warmer");
        assert!(
            !state
                .update(&ada, None, None, None, None, None, Some("warmer"))
                .unwrap(),
            "the same persona changes nothing"
        );
    }

    #[test]
    fn the_default_assistant_is_a_roster_entry_with_an_editable_persona() {
        let mut state = PrismState::default();
        let document = state.document();
        assert_eq!(document["marbles"][0]["id"], json!("marble"));
        assert_eq!(document["marbles"][0]["name"], json!("Marble"));
        assert_eq!(document["marbles"][0]["isDefault"], json!(true));

        assert!(
            state
                .update(
                    "marble",
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some("calm and brief")
                )
                .unwrap()
        );
        assert_eq!(state.default_persona, "calm and brief");
        assert_eq!(
            state.document()["marbles"][0]["persona"],
            json!("calm and brief")
        );
        // Its name and shape are fixed.
        assert!(
            state
                .update("marble", Some("Nope"), None, None, None, None, None)
                .is_err()
        );
        // There is no marble-owned conversation to restart.
        state.restart_conversation("marble");
    }

    #[test]
    fn a_dispatch_needs_a_prompt_a_roster_and_idle_marbles() {
        let mut product = ProductState::default();
        assert_eq!(
            plan_dispatch(&product, "go", None).unwrap_err().code,
            "no_marbles"
        );
        product = ProductState {
            prism: roster(),
            ..ProductState::default()
        };
        assert_eq!(
            plan_dispatch(&product, "   ", None).unwrap_err().code,
            "empty_prompt"
        );
        let planned = plan_dispatch(&product, "sweep the notes", None).unwrap();
        assert_eq!(planned.len(), 2);

        let only = plan_dispatch(
            &product,
            "sweep",
            Some(&[product.prism.marbles[1].id.clone()]),
        )
        .unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].name, "Forge");

        let unknown = plan_dispatch(&product, "sweep", Some(&["marble-nope".to_string()]));
        assert_eq!(unknown.unwrap_err().code, "unknown_marble");

        product.control = ControlState {
            paused: true,
            ..ControlState::default()
        };
        assert_eq!(
            plan_dispatch(&product, "sweep", None).unwrap_err().code,
            "admission_paused"
        );
    }

    #[test]
    fn a_busy_marble_is_refused_instead_of_silently_queued() {
        let mut product = ProductState {
            prism: roster(),
            ..ProductState::default()
        };
        let id = product.prism.marbles[0].id.clone();
        product.prism.mark_dispatched(&id, "");
        product.prism.claim_turn(&id, "");
        assert!(plan_dispatch(&product, "sweep", None).is_ok());
        let chat = product.prism.marbles[0].conversation_id.clone();
        product.prism.marbles[0].conversation_id = "conv-1".into();
        product.prism.release_turn(&id, "");
        product.prism.claim_turn(&id, "conv-1");
        let refusal = plan_dispatch(&product, "sweep", None).unwrap_err();
        product.prism.marbles[0].conversation_id = chat;
        assert_eq!(refusal.code, "marble_busy");
        assert!(refusal.message.contains("Scout"));
        assert_eq!(product.prism.summary()["working"], json!(1));
    }

    #[test]
    fn a_settled_marble_is_ready_again_and_keeps_its_conversation() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.mark_dispatched(&id, "conv-1");
        state.note_task(&id, "conv-1", "task-1");
        assert_eq!(state.get(&id).unwrap().task_id, "task-1");
        state.note_settled(&id, "completed", "");
        let marble = state.get(&id).unwrap();
        assert_eq!(marble.state, "done");
        assert!(marble.task_id.is_empty());
        assert_eq!(marble.conversation_id, "conv-1");
        assert_eq!(marble.runs, 1);

        state.note_settled(&id, "failed", "engine went away");
        assert_eq!(state.get(&id).unwrap().state, "blocked");
        assert_eq!(state.get(&id).unwrap().last_error, "engine went away");
    }

    #[test]
    fn a_marble_caught_mid_turn_restarts_blocked_but_ready() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.mark_dispatched(&id, "conv-1");
        state.note_task(&id, "conv-1", "task-1");
        assert!(state.get(&id).unwrap().is_working());

        assert_eq!(state.recover_interrupted(), 1);
        let marble = state.get(&id).unwrap();
        assert_eq!(marble.state, "blocked");
        assert!(marble.task_id.is_empty());
        assert!(
            !marble.is_working(),
            "a restart must not leave a marble busy"
        );
        assert!(
            marble.last_error.contains("restarted"),
            "{}",
            marble.last_error
        );
        assert_eq!(
            marble.conversation_id, "conv-1",
            "the conversation survives the crash"
        );
        assert_eq!(state.recover_interrupted(), 0, "already recovered");

        // The marble is dispatchable again, so a swarm after a restart works.
        let mut product = ProductState {
            prism: state,
            ..ProductState::default()
        };
        product.prism.marbles[1].state = "idle".into();
        let planned = plan_dispatch(&product, "continue", Some(&[id])).unwrap();
        assert_eq!(planned.len(), 1);
    }

    #[test]
    fn a_conversation_names_the_marble_that_owns_it() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.note_task(&id, "conv-1", "task-1");
        assert_eq!(
            state.owner_of("conv-1").map(|m| m.name.as_str()),
            Some("Scout")
        );
        assert!(state.owner_of("conv-2").is_none());
        assert!(state.owner_of("").is_none());
    }

    #[test]
    fn the_roster_document_reports_what_a_surface_needs() {
        let mut state = roster();
        let id = state.marbles[0].id.clone();
        state.mark_dispatched(&id, "");
        state.swarms = 3;
        let document = state.document();
        assert_eq!(document["protocol"], json!("prism"));
        assert_eq!(document["limit"], json!(PRISM_LIMIT));
        assert_eq!(document["working"], json!(1));
        assert_eq!(document["marbles"].as_array().unwrap().len(), 3);
        assert_eq!(document["swarms"], json!(3));
        assert_eq!(state.summary()["idle"], json!(1));
    }
}
