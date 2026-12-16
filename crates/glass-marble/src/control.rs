//! Marble's own layer of control.
//!
//! Core owns the model loop and its native tools; this module owns the answer to
//! "may this governed integration run, and who decided?". Marble never inherits
//! a decision from the engine, so the same workspace can be handed to a model in
//! observe mode, in approving mode, or unattended, and every governed call is
//! classified here first.
//!
//! The layer is four small pieces that stay legible and reversible:
//!
//! - a profile (`observe`, `workspace`, `unattended`) describing standing posture,
//! - path rules that are refused regardless of posture or approval,
//! - revocable grants that answer a repeated question once,
//! - an audit ledger and a FIFO admission queue the human can pause and drain.

use crate::tools::{WORKSPACE_WRITE, is_write_tool};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Decisions retained for the audit ledger.
pub const LEDGER_LIMIT: usize = 200;
/// Messages a paused instance holds before it refuses new ones.
pub const QUEUE_LIMIT: usize = 100;
/// Standing grants one instance remembers at a time. Grants are broad
/// capabilities rather than one row per tool, so this bound exists to keep
/// durable state bounded without recreating per-tool approval fatigue.
pub const GRANT_LIMIT: usize = 256;

pub const GRANT_CAPABILITY_BROWSE: &str = "browse";
pub const GRANT_CAPABILITY_TYPE: &str = "type";
pub const GRANT_CAPABILITY_DOWNLOAD: &str = "download";
pub const GRANT_CAPABILITY_UPLOAD: &str = "upload";
pub const GRANT_CAPABILITY_DESKTOP: &str = "desktop";
pub const GRANT_CAPABILITY_SIGN_IN: &str = "sign_in";

/// Paths refused by default: revision metadata, keys, and dependencies that are
/// generated or secret rather than authored.
pub const DEFAULT_DENIED_PATHS: [&str; 4] = [".git", ".ssh", ".env", "node_modules"];

/// Paths are matched as whole components so `.env` also covers `.env.local`
/// without refusing an authored file such as `.gitignore`.
fn denied_rule_for(rule: &str, path: &str) -> bool {
    let rule = rule.trim().trim_matches('/');
    if rule.is_empty() {
        return false;
    }
    path.split('/')
        .any(|component| component == rule || component.starts_with(&format!("{rule}.")))
}

fn normalize_origin(value: &str) -> Result<String, String> {
    let value = value.trim();
    let Some((scheme, rest)) = value.split_once("://") else {
        return Err("an origin grant must be an http(s) origin".into());
    };
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err("an origin grant must be an http(s) origin".into());
    }
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains(['?', '#', '\\']) {
        return Err("an origin grant must not include credentials or a path".into());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => {
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| "an origin grant has an invalid port".to_string())?;
            (host, Some(port))
        }
        _ => (authority, None),
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        || host
            .split('.')
            .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
    {
        return Err("an origin grant has an invalid host".into());
    }
    let port =
        port.filter(|port| !matches!((scheme.as_str(), *port), ("http", 80) | ("https", 443)));
    Ok(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

fn origin_host(origin: &str) -> Option<String> {
    let origin = normalize_origin(origin).ok()?;
    let authority = origin.split_once("://")?.1;
    Some(authority.split(':').next()?.to_owned())
}

/// Desktop entry ids, launcher aliases and window classes name the same app in
/// different shapes (`ghostty_ghostty` versus `ghostty.com.mitchellh.ghostty`).
/// Approval scopes compare the stable application token rather than whichever
/// exact string happened to be observed first.
pub(crate) fn same_desktop_app(left: &str, right: &str) -> bool {
    fn meaningful_tokens(value: &str) -> std::collections::BTreeSet<String> {
        value
            .trim()
            .trim_end_matches(".desktop")
            .split(|character: char| !character.is_ascii_alphanumeric())
            .filter_map(|part| {
                let part = part.to_ascii_lowercase();
                (!part.is_empty()
                    && !matches!(
                        part.as_str(),
                        "com"
                            | "org"
                            | "net"
                            | "io"
                            | "dev"
                            | "app"
                            | "apps"
                            | "desktop"
                            | "server"
                            | "service"
                            | "daemon"
                            | "bin"
                    ))
                .then_some(part)
            })
            .collect()
    }
    fn compact(value: &str) -> String {
        value
            .trim()
            .trim_end_matches(".desktop")
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }
    if left.trim().eq_ignore_ascii_case(right.trim()) || compact(left) == compact(right) {
        return !compact(left).is_empty();
    }
    let left = meaningful_tokens(left);
    let right = meaningful_tokens(right);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    // Snap ids collapse to the application token (`ghostty_ghostty` →
    // {ghostty}) while window classes add vendor parts
    // (`ghostty.com.mitchellh.ghostty` → {ghostty, mitchellh}). Requiring a
    // subset relation maps those spellings without making unrelated vendors'
    // generic "terminal" or "files" applications interchangeable.
    let (smaller, larger) = if left.len() <= right.len() {
        (&left, &right)
    } else {
        (&right, &left)
    };
    if smaller.len() == 1
        && larger.len() > 1
        && smaller.iter().any(|token| {
            matches!(
                token.as_str(),
                "terminal"
                    | "files"
                    | "filemanager"
                    | "browser"
                    | "editor"
                    | "texteditor"
                    | "calculator"
                    | "settings"
                    | "mail"
                    | "calendar"
                    | "photos"
                    | "music"
                    | "video"
                    | "viewer"
            )
        })
    {
        return false;
    }
    smaller.is_subset(larger)
}

/// Whether one grant scope contains `path`. An empty scope is the whole
/// workspace.
fn scope_contains(scope: &str, path: &str) -> bool {
    let scope = scope.trim().trim_matches('/');
    if scope.is_empty() {
        return true;
    }
    path == scope || path.starts_with(&format!("{scope}/"))
}

/// Grant scope for one approval: the directory the human just approved in.
pub fn directory_scope(path: &str) -> String {
    let normalized = path.trim().trim_start_matches("./").trim_end_matches('/');
    match normalized.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent.to_string(),
        _ => String::new(),
    }
}

fn browser_grant_capability(tool: &str) -> Option<&'static str> {
    let suffix = tool.strip_prefix("glass.browser.")?;
    Some(match suffix {
        "type" | "fill_form" | "press_key" | "select_option" | "check" => GRANT_CAPABILITY_TYPE,
        "download" => GRANT_CAPABILITY_DOWNLOAD,
        "upload_file" => GRANT_CAPABILITY_UPLOAD,
        _ => GRANT_CAPABILITY_BROWSE,
    })
}

/// Capability represented by one grant row. Legacy exact `glass.*` rows are
/// still honored, but new browser and desktop approvals use these broad
/// capabilities instead of one grant per tool name.
pub fn grant_capability(tool: &str) -> Option<&'static str> {
    if crate::desktop::DESKTOP_TOOLS.contains(&tool) {
        return Some(GRANT_CAPABILITY_DESKTOP);
    }
    browser_grant_capability(tool)
}

fn is_capability_tool(tool: &str) -> bool {
    matches!(
        tool,
        GRANT_CAPABILITY_BROWSE
            | GRANT_CAPABILITY_TYPE
            | GRANT_CAPABILITY_DOWNLOAD
            | GRANT_CAPABILITY_UPLOAD
            | GRANT_CAPABILITY_DESKTOP
            | GRANT_CAPABILITY_SIGN_IN
    )
}

fn grant_tool_matches(grant_tool: &str, call_tool: &str) -> bool {
    grant_tool == call_tool || grant_capability(call_tool) == Some(grant_tool)
}

/// Tool name recorded for a newly remembered approval. Sign-in is its own
/// origin-bound capability because it must be tied to a vault record; other
/// browser and desktop approvals use their broad capability.
pub fn approval_grant_tool(tool: &str, category: Option<&str>) -> String {
    if tool.starts_with("glass.browser.") && category == Some("sign_in") {
        return GRANT_CAPABILITY_SIGN_IN.to_owned();
    }
    grant_capability(tool)
        .map(str::to_owned)
        .unwrap_or_else(|| tool.to_owned())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn next_id(prefix: &str) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:x}-{sequence:x}", now_millis())
}

/// Standing autonomy posture for the whole instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ControlProfile {
    /// Read the workspace, never change it, never prompt.
    Observe,
    /// Ask before each governed call unless a grant already answers it.
    #[default]
    Workspace,
    /// Approve governed calls without prompting. Path rules still apply.
    Unattended,
}

impl ControlProfile {
    pub const ALL: [Self; 3] = [Self::Observe, Self::Workspace, Self::Unattended];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "observe" => Some(Self::Observe),
            "workspace" => Some(Self::Workspace),
            "unattended" => Some(Self::Unattended),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::Workspace => "workspace",
            Self::Unattended => "unattended",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Observe => "Observe",
            Self::Workspace => "Workspace",
            Self::Unattended => "Unattended",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Observe => "Read the workspace without changing it. Nothing to approve.",
            Self::Workspace => "Ask before each governed tool call, remembering grants you allow.",
            Self::Unattended => "Run governed tools without prompting. Denied paths still apply.",
        }
    }

    /// Only writable postures may change the workspace.
    pub fn allows_writes(self) -> bool {
        !matches!(self, Self::Observe)
    }

    /// Whether the posture answers the approval question itself.
    pub fn stands_alone(self) -> bool {
        matches!(self, Self::Unattended)
    }

    /// Selectable postures for product surfaces.
    pub fn catalog() -> Value {
        Value::Array(
            Self::ALL
                .iter()
                .map(|profile| {
                    json!({
                        "id": profile.as_str(),
                        "label": profile.label(),
                        "description": profile.describe(),
                        "allowsWrites": profile.allows_writes(),
                        "prompts": !profile.stands_alone() && profile.allows_writes(),
                    })
                })
                .collect(),
        )
    }
}

/// Standing answer for one tool and one path scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrantScopeKind {
    #[default]
    Path,
    Origin,
    App,
    Routine,
    Connector,
    Skill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlGrant {
    pub id: String,
    /// Governed tool name this grant answers for.
    pub tool: String,
    /// Workspace-relative directory the grant covers; empty means everything.
    #[serde(default)]
    pub path_prefix: String,
    #[serde(default)]
    pub scope_kind: GrantScopeKind,
    #[serde(default)]
    pub scope_value: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub uses: u64,
    /// Unix milliseconds after which a session grant stops answering. Standing
    /// grants leave this empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Risk category this grant answers. Empty grants cover only ordinary
    /// low-risk uses; a remembered sign-in or irreversible action never widens
    /// into consent for payment, deletion or sending as the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
}

impl ControlGrant {
    pub fn expired(&self) -> bool {
        self.expires_at
            .is_some_and(|expires| expires <= now_millis())
    }

    fn scope_covers(&self, path: &str) -> bool {
        match self.scope_kind {
            GrantScopeKind::Path => scope_contains(
                if self.scope_value.is_empty() {
                    &self.path_prefix
                } else {
                    &self.scope_value
                },
                path,
            ),
            GrantScopeKind::Origin => {
                normalize_origin(path).is_ok_and(|origin| origin == self.scope_value)
            }
            GrantScopeKind::App => same_desktop_app(path, &self.scope_value),
            GrantScopeKind::Routine | GrantScopeKind::Connector | GrantScopeKind::Skill => {
                path == self.scope_value
            }
        }
    }

    fn covers_with_risk(&self, tool: &str, path: &str, risk: Option<&str>) -> bool {
        !self.expired()
            && self.risk.as_deref() == risk
            && grant_tool_matches(&self.tool, tool)
            && self.scope_covers(path)
    }

    fn covers(&self, tool: &str, path: &str) -> bool {
        self.covers_with_risk(tool, path, None)
    }

    fn covers_sign_in(&self, path: &str) -> bool {
        !self.expired()
            && self.tool == GRANT_CAPABILITY_SIGN_IN
            && self.risk.as_deref() == Some("sign_in")
            && self.scope_kind == GrantScopeKind::Origin
            && self.scope_covers(path)
    }

    /// Human-readable scope, used by the surfaces.
    pub fn scope_label(&self) -> String {
        match self.scope_kind {
            GrantScopeKind::Path => {
                let prefix = if self.scope_value.is_empty() {
                    &self.path_prefix
                } else {
                    &self.scope_value
                };
                if prefix.is_empty() {
                    "whole workspace".to_string()
                } else {
                    prefix.to_string()
                }
            }
            GrantScopeKind::Origin
            | GrantScopeKind::App
            | GrantScopeKind::Routine
            | GrantScopeKind::Connector
            | GrantScopeKind::Skill => self.scope_value.clone(),
        }
    }
}

/// Marble's classification of one governed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Marble allows the call without asking the human.
    Allow { reason: String },
    /// The human has to decide.
    Ask,
    /// Marble refuses the call and tells Core why.
    Deny { reason: String },
}

/// Owner-tunable autonomy settings. Sign-in, payment and send-as-owner review
/// are mandatory product invariants rather than booleans that can be flipped
/// off in memory or durable state; they are serialized for client
/// compatibility, but this type cannot represent an unsafe false value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomySettings {
    pub delete: bool,
    pub irreversible: bool,
    pub ask_before_everything: bool,
}

impl Serialize for AutonomySettings {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut value = serializer.serialize_struct("AutonomySettings", 6)?;
        value.serialize_field("signIn", &true)?;
        value.serialize_field("payment", &true)?;
        value.serialize_field("sendAsUser", &true)?;
        value.serialize_field("delete", &self.delete)?;
        value.serialize_field("irreversible", &self.irreversible)?;
        value.serialize_field("askBeforeEverything", &self.ask_before_everything)?;
        value.end()
    }
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AutonomySettingsInput {
    #[serde(alias = "sign_in")]
    sign_in: bool,
    payment: bool,
    #[serde(alias = "send_as_user")]
    send_as_user: bool,
    delete: bool,
    irreversible: bool,
    #[serde(alias = "ask_before_everything")]
    ask_before_everything: bool,
}

impl Default for AutonomySettingsInput {
    fn default() -> Self {
        Self {
            sign_in: true,
            payment: true,
            send_as_user: true,
            delete: true,
            irreversible: true,
            ask_before_everything: false,
        }
    }
}

impl<'de> Deserialize<'de> for AutonomySettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let input = AutonomySettingsInput::deserialize(deserializer)?;
        // Older documents may carry false for the mandatory categories. Those
        // bits were never permission to bypass review, so they are explicitly
        // dropped instead of round-tripping a lie back to clients.
        let _ = (input.sign_in, input.payment, input.send_as_user);
        Ok(Self {
            delete: input.delete,
            irreversible: input.irreversible,
            ask_before_everything: input.ask_before_everything,
        })
    }
}

impl Default for AutonomySettings {
    fn default() -> Self {
        Self {
            delete: true,
            irreversible: true,
            ask_before_everything: false,
        }
    }
}

impl AutonomySettings {
    /// Mandatory categories are encoded in the type, so normalization has no
    /// unsafe bits left to repair. The method remains for existing document
    /// upgrade paths.
    pub fn normalize(&mut self) {}

    pub fn mandatory_review(category: &str) -> bool {
        matches!(category, "sign_in" | "payment" | "send_as_user")
    }

    pub fn asks_for(&self, category: &str) -> bool {
        match category {
            category if Self::mandatory_review(category) => true,
            "delete" => self.delete,
            "irreversible" => self.irreversible,
            // Ordinary control of the managed desktop is a known low-risk
            // category with its own profile and grant rules.
            "desktop_control" => false,
            // A missing or unrecognized category is malformed input, not proof
            // of owner consent. It must reach the card rather than settle.
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserActionRisk {
    pub category: String,
    pub detail: String,
    pub sign_in_mode: Option<BrowserSignInMode>,
}

/// Mandatory risk carried by Marble-hosted media actions. Most Marble tools
/// only reshape product state, but image generation reaches a paid provider;
/// that fact must reach the approval layer even though the tool is not a
/// browser or desktop action.
pub(crate) fn media_host_action_risk(tool: &str) -> Option<BrowserActionRisk> {
    if tool == crate::tools::MEDIA_GENERATE_IMAGE {
        return Some(BrowserActionRisk {
            category: "payment".into(),
            detail: "Image generation can spend provider quota or money.".into(),
            sign_in_mode: None,
        });
    }
    (tool == crate::tools::MEDIA_UPLOAD_DRIVE).then(|| BrowserActionRisk {
        category: "send_as_user".into(),
        detail: "Drive upload sends local file content to an external service as the owner.".into(),
        sign_in_mode: None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSignInMode {
    Credentials,
    Approve,
}

/// The accessible label of the exact element the action targets, resolved
/// against the latest snapshot: destructive-intent evidence must come from
/// what is being clicked, never from other elements on the page — a store
/// page merely containing a link named "Remove item" must not turn every
/// click on that page into a delete approval.
fn browser_target_label_text(tool: &str, arguments: &Value, snapshot: &str) -> String {
    if !matches!(
        tool,
        "glass.browser.click" | "glass.browser.click_at" | "glass.browser.press_key"
    ) {
        return String::new();
    }
    let Some(target) = form_target(arguments) else {
        return String::new();
    };
    fn collect(value: &Value, target: &str, labels: &mut Vec<String>) {
        match value {
            Value::Object(object) => {
                let commit_role = object
                    .get("role")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .is_some_and(|role| {
                        ["button", "link", "menuitem", "option", "tab", "switch"]
                            .iter()
                            .any(|kind| role.contains(kind))
                    });
                if commit_role && form_target_matches(value, target) {
                    for key in ["name", "label", "title", "ariaLabel", "aria_label", "text"] {
                        if let Some(text) = value.get(key).and_then(Value::as_str) {
                            labels.push(text.to_owned());
                        }
                    }
                }
                for child in object.values() {
                    collect(child, target, labels);
                }
            }
            Value::Array(values) => {
                for child in values {
                    collect(child, target, labels);
                }
            }
            _ => {}
        }
    }
    let mut labels = Vec::new();
    if let Ok(parsed) = serde_json::from_str::<Value>(snapshot) {
        collect(&parsed, &target, &mut labels);
    }
    if labels.is_empty() && tool == "glass.browser.click" {
        let pairs = locator_selector_pairs(&target);
        for (key, value) in &pairs {
            if matches!(key.as_str(), "name" | "text") && !value.trim().is_empty() {
                labels.push(value.trim().to_owned());
            }
        }
    }
    labels.join(" ")
}

fn action_label_tokens(label: &str) -> Vec<String> {
    label
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn tokens_have_phrase(tokens: &[String], phrase: &[&str]) -> bool {
    !phrase.is_empty()
        && tokens
            .windows(phrase.len())
            .any(|window| window.iter().map(String::as_str).eq(phrase.iter().copied()))
}

fn tokens_have_any_phrase(tokens: &[String], phrases: &[&[&str]]) -> bool {
    phrases
        .iter()
        .any(|phrase| tokens_have_phrase(tokens, phrase))
}

fn destructive_action_label(label: &str) -> bool {
    let tokens = action_label_tokens(label);
    let Some(first) = tokens.first().map(String::as_str) else {
        return false;
    };
    let exact = matches!(
        tokens.as_slice(),
        [token]
            if matches!(
                token.as_str(),
                "delete" | "remove" | "trash" | "discard" | "erase" | "destroy" | "wipe"
            )
    );
    let phrase = tokens_have_any_phrase(
        &tokens,
        &[
            &["empty", "trash"],
            &["move", "to", "trash"],
            &["permanently", "remove"],
            &["format", "disk"],
        ],
    );
    let object_is_user_data = tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "account"
                | "file"
                | "files"
                | "folder"
                | "document"
                | "item"
                | "items"
                | "data"
                | "photo"
                | "photos"
                | "video"
                | "videos"
                | "message"
                | "messages"
                | "email"
                | "emails"
                | "conversation"
                | "record"
                | "records"
                | "database"
                | "disk"
                | "volume"
                | "backup"
                | "change"
                | "changes"
        )
    });
    exact
        || phrase
        || (matches!(
            first,
            "delete" | "remove" | "trash" | "discard" | "erase" | "destroy" | "wipe"
        ) && object_is_user_data)
}

fn send_action_label(label: &str) -> bool {
    let tokens = action_label_tokens(label);
    let Some(first) = tokens.first().map(String::as_str) else {
        return false;
    };
    let exact = matches!(
        tokens.as_slice(),
        [token]
            if matches!(
                token.as_str(),
                "send" | "post" | "publish" | "share" | "tweet" | "reply"
            )
    );
    let phrase = tokens_have_any_phrase(
        &tokens,
        &[
            &["send", "now"],
            &["send", "message"],
            &["send", "email"],
            &["post", "comment"],
            &["push", "changes"],
        ],
    );
    let recipient_object = tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "message" | "email" | "comment" | "reply" | "recipient" | "post" | "tweet"
        )
    });
    exact
        || phrase
        || (matches!(
            first,
            "send" | "post" | "publish" | "share" | "tweet" | "reply"
        ) && recipient_object)
}

fn irreversible_action_label(label: &str) -> bool {
    let tokens = action_label_tokens(label);
    tokens_have_any_phrase(
        &tokens,
        &[
            &["close", "account"],
            &["delete", "forever"],
            &["permanently", "delete"],
            &["permanently", "remove"],
            &["cancel", "account"],
            &["unsubscribe"],
            &["irreversible"],
            &["cannot", "be", "undone"],
        ],
    )
}

fn command_uploads_or_publishes(command_line: &str, lower: &str, tokens: &[&str]) -> bool {
    let has_token = |wanted: &str| tokens.contains(&wanted);
    if lower.contains("git push")
        || lower.contains("npm publish")
        || lower.contains("docker push")
        || lower.contains("gh pr create")
        || has_token("ssh")
        || has_token("scp")
        || has_token("sftp")
        || has_token("rsync")
        || has_token("nc")
        || has_token("netcat")
    {
        return true;
    }
    if has_token("curl") {
        let words = command_line.split_whitespace().collect::<Vec<_>>();
        let upload_flag = words.iter().any(|word| {
            matches!(
                word.trim_matches(['\'', '"']),
                "-T" | "--upload-file"
                    | "-F"
                    | "--form"
                    | "-d"
                    | "--data"
                    | "--data-binary"
                    | "--data-raw"
                    | "--data-urlencode"
            ) || word.starts_with("--data=")
                || word.starts_with("--data-binary=")
                || word.starts_with("--data-raw=")
                || word.starts_with("--data-urlencode=")
                || word.starts_with("--upload-file=")
                || word.starts_with("--form=")
        });
        let mut method = None;
        for (index, word) in words.iter().enumerate() {
            let word = word.trim_matches(['\'', '"']);
            if matches!(word, "-X" | "--request") {
                method = words
                    .get(index + 1)
                    .map(|value| value.trim_matches(['\'', '"']).to_ascii_lowercase());
            } else if let Some(value) = word
                .strip_prefix("--request=")
                .or_else(|| word.strip_prefix("-X"))
                .filter(|value| !value.is_empty())
            {
                method = Some(value.trim_matches(['\'', '"']).to_ascii_lowercase());
            }
        }
        return upload_flag
            || method.is_some_and(|method| {
                matches!(method.as_str(), "post" | "put" | "patch" | "delete")
            });
    }
    if has_token("wget") {
        return [
            "--post-data",
            "--post-file",
            "--body-data",
            "--body-file",
            "--method=post",
            "--method=put",
            "--method=patch",
            "--method=delete",
        ]
        .iter()
        .any(|flag| lower.contains(flag));
    }
    false
}

#[derive(Debug, Default)]
struct CliCommandEvidence {
    destructive: bool,
    irreversible: bool,
    payment: bool,
    sign_in: bool,
    external: bool,
}

/// Tokenize one direct command without evaluating shell syntax. Control
/// operators, substitutions and wrappers make the executable position uncertain,
/// so those inputs are outside this high-confidence scan.
fn direct_cli_command_words(command_line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = command_line.chars().peekable();
    while let Some(character) = chars.next() {
        if let Some(active) = quote {
            if character == active {
                quote = None;
            } else {
                word.push(character);
                started = true;
            }
            continue;
        }
        match character {
            '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '`' | '$' | '#' => return None,
            '\'' | '"' => {
                quote = Some(character);
                started = true;
            }
            '\\' => {
                word.push(chars.next()?);
                started = true;
            }
            character if character.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ => {
                word.push(character);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    (!words.is_empty()).then_some(words)
}

fn cli_command_program(program: &str) -> String {
    std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase()
}

fn git_push_evidence(args: &[&str], evidence: &mut CliCommandEvidence) {
    let mut positional = Vec::new();
    let mut dry_run = false;
    let mut forced = false;
    let mut delete = false;
    let mut index = 0_usize;
    while index < args.len() {
        let text = args[index];
        if matches!(
            text,
            "--receive-pack" | "--exec" | "--repo" | "-o" | "--push-option"
        ) {
            index += 2;
            continue;
        }
        if text.starts_with('-') {
            dry_run |= matches!(text, "-n" | "--dry-run");
            forced |= matches!(text, "-f" | "--force") || text.starts_with("--force-with-lease");
            delete |= text == "--delete";
        } else {
            positional.push(text);
        }
        index += 1;
    }
    if dry_run {
        return;
    }
    evidence.external = true;
    let refspecs = positional.iter().skip(1).copied().collect::<Vec<_>>();
    forced |= refspecs.iter().any(|refspec| refspec.starts_with('+'));
    delete |= refspecs.iter().any(|refspec| refspec.starts_with(':'));
    let targets_main = refspecs.iter().any(|refspec| {
        let refspec = refspec.trim_start_matches('+');
        let destination = refspec
            .rsplit_once(':')
            .map(|(_, rhs)| rhs)
            .unwrap_or(refspec);
        matches!(
            destination,
            "main" | "master" | "refs/heads/main" | "refs/heads/master"
        )
    });
    evidence.irreversible |= forced || targets_main;
    evidence.destructive |= delete;
}

fn cli_command_evidence(command_line: &str) -> CliCommandEvidence {
    let mut evidence = CliCommandEvidence::default();
    let Some(words) = direct_cli_command_words(command_line) else {
        return evidence;
    };
    let program = cli_command_program(&words[0]);
    let args = words[1..].iter().map(String::as_str).collect::<Vec<_>>();
    if args
        .iter()
        .any(|arg| matches!(*arg, "--help" | "--version"))
    {
        return evidence;
    }
    let first = args.first().copied().unwrap_or_default();
    let second = args.get(1).copied().unwrap_or_default();

    if matches!(
        program.as_str(),
        "rm" | "rmdir" | "unlink" | "shred" | "wipefs" | "mkfs" | "mke2fs" | "fdisk"
    ) || program.starts_with("mkfs.")
    {
        evidence.destructive |= args.iter().any(|arg| !arg.starts_with('-'));
    }
    evidence.destructive |= (program == "dd" && args.iter().any(|arg| arg.starts_with("of=")))
        || (program == "kubectl" && first == "delete")
        || (matches!(program.as_str(), "docker" | "podman")
            && first == "system"
            && second == "prune");

    match program.as_str() {
        "git" => match first {
            "push" => git_push_evidence(&args[1..], &mut evidence),
            "merge" => evidence.irreversible = true,
            "reset" if args.contains(&"--hard") => evidence.destructive = true,
            "clean" => evidence.destructive = true,
            _ => {}
        },
        "gh" => {
            if first == "auth" && second == "login" {
                evidence.sign_in = true;
            } else if first == "pr" && second == "merge" {
                evidence.external = true;
                evidence.irreversible = true;
            } else if first == "repo" && second == "delete" {
                evidence.destructive = true;
            } else if first == "api" {
                let mut index = 2_usize;
                while index < args.len() {
                    let method = if matches!(args[index], "-X" | "--method") {
                        index += 1;
                        args.get(index).copied()
                    } else {
                        args[index]
                            .strip_prefix("--method=")
                            .or_else(|| args[index].strip_prefix("-X").filter(|v| !v.is_empty()))
                    };
                    if let Some(method) = method {
                        let method = method.to_ascii_lowercase();
                        evidence.destructive |= method == "delete";
                        evidence.external |= matches!(method.as_str(), "post" | "put" | "patch");
                    }
                    index += 1;
                }
            } else if matches!(
                (first, second),
                ("pr", "create") | ("release", "create") | ("release", "upload")
            ) {
                evidence.external = true;
            }
        }
        "ssh" | "scp" | "sftp" | "rsync" | "nc" | "netcat" => evidence.external = true,
        "curl" => {
            let mut write = false;
            let mut index = 0_usize;
            while index < args.len() {
                let text = args[index];
                write |= matches!(
                    text,
                    "-T" | "--upload-file"
                        | "-F"
                        | "--form"
                        | "-d"
                        | "--data"
                        | "--data-binary"
                        | "--data-raw"
                        | "--data-urlencode"
                        | "--json"
                ) || text.starts_with("--data=")
                    || text.starts_with("--data-binary=")
                    || text.starts_with("--data-raw=")
                    || text.starts_with("--data-urlencode=")
                    || text.starts_with("--upload-file=")
                    || text.starts_with("--form=")
                    || text.starts_with("--json=");
                if matches!(text, "-X" | "--request") {
                    write |= args.get(index + 1).is_some_and(|method| {
                        matches!(
                            method.to_ascii_lowercase().as_str(),
                            "post" | "put" | "patch" | "delete"
                        )
                    });
                    index += 1;
                }
                index += 1;
            }
            evidence.external |= write;
        }
        "wget" => {
            evidence.external |= args.iter().any(|arg| {
                matches!(
                    *arg,
                    "--post-data" | "--post-file" | "--body-data" | "--body-file"
                ) || arg.starts_with("--post-data=")
                    || arg.starts_with("--post-file=")
                    || arg.starts_with("--body-data=")
                    || arg.starts_with("--body-file=")
                    || matches!(
                        *arg,
                        "--method=post" | "--method=put" | "--method=patch" | "--method=delete"
                    )
            });
        }
        _ => {}
    }

    let publish_dry_run = args.iter().any(|arg| matches!(*arg, "-n" | "--dry-run"));
    evidence.external |= !publish_dry_run
        && matches!(
            (program.as_str(), first),
            ("npm", "publish") | ("docker", "push") | ("podman", "push")
        );
    evidence.payment |=
        matches!(
            program.as_str(),
            "pay" | "payment" | "purchase" | "buy" | "checkout" | "spend"
        ) || (program == "stripe" && first == "payment_intents" && second == "create");
    evidence.sign_in |= matches!(program.as_str(), "login" | "signin")
        || (program == "aws" && first == "sso" && second == "login")
        || (program == "gcloud" && first == "auth" && second == "login");
    evidence
}

/// Classify direct executable input to a shell-backed coding CLI. Inputs whose
/// shell meaning is uncertain return no risk rather than a guessed classification.
pub(crate) fn cli_command_risk(command_line: &str) -> Option<BrowserActionRisk> {
    if command_line.trim().is_empty() {
        return None;
    }
    let evidence = cli_command_evidence(command_line);
    let (category, detail) = if evidence.destructive {
        (
            "delete",
            "run a destructive command through a coding CLI".to_owned(),
        )
    } else if evidence.external {
        (
            "send_as_user",
            "run a command through a coding CLI that reaches outside this computer".to_owned(),
        )
    } else if evidence.irreversible {
        (
            "irreversible",
            "run an irreversible command through a coding CLI".to_owned(),
        )
    } else if evidence.payment {
        (
            "payment",
            "run a payment or purchase command through a coding CLI".to_owned(),
        )
    } else if evidence.sign_in {
        (
            "sign_in",
            "run a sign-in command through a coding CLI".to_owned(),
        )
    } else {
        return None;
    };
    Some(BrowserActionRisk {
        category: category.to_owned(),
        detail,
        sign_in_mode: None,
    })
}

pub fn desktop_command_program(command_line: &str) -> String {
    let mut words = command_line.split_whitespace();
    let mut program = words.next().unwrap_or_default();
    if program == "env" {
        for word in words.by_ref() {
            if word.contains('=') && !word.starts_with('/') {
                continue;
            }
            program = word;
            break;
        }
    }
    std::path::Path::new(program.trim_matches(['\'', '"']))
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        .take(80)
        .collect()
}

/// Classify a desktop write in enough detail for an approval card. Ordinary
/// local control is `desktop_control` (not itself a mandatory-approval
/// autonomy category); command text that is destructive or reaches outside the
/// machine is promoted to the real risk category so it still asks even when
/// the target app was launched by this same task.
pub fn classify_desktop_action(tool: &str, arguments: &Value) -> Option<BrowserActionRisk> {
    classify_desktop_action_with_target(tool, arguments, None)
}

/// Classify desktop input with the fresh accessibility label of the control
/// being acted on when the host has one. Typed shell text is only half of the
/// desktop risk surface: a click on "Empty Trash" or "Send" has the same real
/// effect even though its target id itself is opaque.
pub fn classify_desktop_action_with_target(
    tool: &str,
    arguments: &Value,
    target_label: Option<&str>,
) -> Option<BrowserActionRisk> {
    if !matches!(
        tool,
        crate::desktop::DESKTOP_ACT
            | crate::desktop::DESKTOP_INPUT
            | crate::desktop::DESKTOP_LAUNCH_APP
    ) {
        return None;
    }
    if tool == crate::desktop::DESKTOP_LAUNCH_APP
        && arguments.get("action").and_then(Value::as_str) == Some("list")
    {
        return None;
    }
    let command_line = arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let steps = arguments
        .get("steps")
        .or_else(|| arguments.get("actions"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let step_value = |key: &str| {
        steps
            .iter()
            .filter_map(|step| step.get(key).and_then(Value::as_str))
            .collect::<Vec<_>>()
    };
    let app = arguments
        .get("app")
        .and_then(Value::as_str)
        .or_else(|| step_value("app").first().copied())
        .or_else(|| arguments.get("desktopEntryId").and_then(Value::as_str))
        .filter(|app| !app.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (!command_line.trim().is_empty()).then(|| desktop_command_program(command_line))
        })
        .filter(|app| !app.trim().is_empty())
        .unwrap_or_else(|| "the desktop".into());
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .or_else(|| step_value("action").first().copied())
        .unwrap_or_default();
    let top_text = arguments
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let batched_text = step_value("text").join("\n");
    let text = if top_text.is_empty() {
        batched_text.as_str()
    } else {
        top_text
    };
    let keys = arguments
        .get("keys")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("+")
        })
        .or_else(|| {
            arguments
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            steps
                .iter()
                .map(|step| {
                    step.get("keys")
                        .and_then(Value::as_array)
                        .map(|keys| {
                            keys.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("+")
                        })
                        .or_else(|| step.get("key").and_then(Value::as_str).map(str::to_owned))
                        .unwrap_or_default()
                })
                .filter(|keys| !keys.is_empty())
                .collect::<Vec<_>>()
                .join("+")
        });
    let interface_label = target_label.unwrap_or_default().trim();
    let target = if tool == crate::desktop::DESKTOP_LAUNCH_APP && !command_line.is_empty() {
        command_line
    } else if !keys.is_empty() {
        &keys
    } else if !interface_label.is_empty() {
        interface_label
    } else {
        action
    };
    let redacted_target = glass_redaction::redact_text(target).replace('\n', "\\n");
    let mut shown = redacted_target.chars().take(96).collect::<String>();
    if redacted_target.chars().count() > 96 {
        shown.push('…');
    }
    // Typed text is content, not a committed action. Shell commands are only
    // command evidence when Marble itself launches them; typing the same text
    // into an existing terminal remains ordinary desktop control until the
    // owner-visible control or command execution commits it.
    let lower = if tool == crate::desktop::DESKTOP_LAUNCH_APP {
        command_line.to_ascii_lowercase()
    } else {
        String::new()
    };
    let tokens: Vec<&str> = lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let has_token = |wanted: &str| tokens.contains(&wanted);
    let destructive = has_token("rm")
        || has_token("rmdir")
        || has_token("shred")
        || has_token("mkfs")
        || has_token("wipefs")
        || lower.contains("git reset --hard")
        || lower.contains("git clean")
        || lower.contains("dd if=")
        || lower.contains("kubectl delete")
        || lower.contains("docker system prune");
    let external = command_uploads_or_publishes(command_line, &lower, &tokens);
    let interface_lower = interface_label.to_ascii_lowercase();
    let interface_tokens = action_label_tokens(interface_label);
    let interface_first = interface_tokens.first().map(String::as_str);
    // These labels come from the fresh accessibility node, not from the opaque
    // target id or typed content. Verb/object or exact-button matching keeps
    // benign labels such as "Remove filter" and "Messages" ordinary.
    let destructive_control = destructive_action_label(interface_label);
    let payment_control = matches!(
        interface_tokens.as_slice(),
        [token]
            if matches!(
                token.as_str(),
                "buy" | "pay" | "checkout" | "purchase" | "subscribe"
            )
    ) || tokens_have_any_phrase(
        &interface_tokens,
        &[
            &["place", "order"],
            &["complete", "payment"],
            &["pay", "now"],
            &["buy", "now"],
            &["pay", "invoice"],
        ],
    ) || (matches!(interface_first, Some("pay" | "buy" | "purchase"))
        && interface_tokens.iter().any(|token| {
            matches!(
                token.as_str(),
                "order" | "invoice" | "payment" | "cart" | "subscription"
            )
        }));
    let sign_in_control = interface_lower.contains("log in")
        || interface_lower.contains("sign in")
        || interface_lower.contains("signin")
        || matches!(interface_tokens.as_slice(), [token] if token == "login");
    let external_control = send_action_label(interface_label);
    let irreversible_control = irreversible_action_label(interface_label);
    let command_sign_in = lower.contains("log in")
        || lower.contains("sign in")
        || lower.contains("signin")
        || lower.contains("gh auth")
        || lower.contains("aws sso login")
        || lower.contains("gcloud auth login");
    let command_payment = has_token("pay") || has_token("payment") || has_token("purchase");
    let (category, detail) =
        if tool == crate::desktop::DESKTOP_LAUNCH_APP && !command_line.is_empty() {
            if destructive {
                (
                    "delete",
                    format!("run a destructive command in {app}: {shown}"),
                )
            } else if command_payment {
                (
                    "payment",
                    format!("run a payment or purchase command in {app}: {shown}"),
                )
            } else if command_sign_in {
                (
                    "sign_in",
                    format!("run a sign-in command in {app}: {shown}"),
                )
            } else if external {
                (
                    "send_as_user",
                    format!("run a command in {app} that reaches outside this computer: {shown}"),
                )
            } else {
                ("desktop_control", format!("run {shown} on the computer"))
            }
        } else if tool == crate::desktop::DESKTOP_LAUNCH_APP {
            ("desktop_control", format!("open {app} on the computer"))
        } else if destructive_control {
            (
                "delete",
                format!("use a destructive control in {app}: {shown}"),
            )
        } else if irreversible_control {
            (
                "irreversible",
                format!("use an irreversible control in {app}: {shown}"),
            )
        } else if payment_control {
            (
                "payment",
                format!("use a payment or purchase control in {app}: {shown}"),
            )
        } else if sign_in_control {
            (
                "sign_in",
                format!("use a sign-in control in {app}: {shown}"),
            )
        } else if external || external_control {
            (
                "send_as_user",
                if external {
                    format!("run a command in {app} that reaches outside this computer: {shown}")
                } else {
                    format!("use a control in {app} that can act outside this computer: {shown}")
                },
            )
        } else {
            let verb = match (tool, action) {
                (crate::desktop::DESKTOP_INPUT, "text") => "type text".to_owned(),
                (crate::desktop::DESKTOP_INPUT, _) if !text.is_empty() => "type text".to_owned(),
                (crate::desktop::DESKTOP_INPUT, "paste") => "paste text".to_owned(),
                (crate::desktop::DESKTOP_INPUT, "key-tap" | "key-chord" | "key") => {
                    format!("press {shown}")
                }
                (crate::desktop::DESKTOP_INPUT, _) => format!("send {action} input"),
                (crate::desktop::DESKTOP_ACT, "set_text") => "set text".to_owned(),
                (crate::desktop::DESKTOP_ACT, "focus") => "focus a control".to_owned(),
                (crate::desktop::DESKTOP_ACT, _) => format!("{action} a control"),
                _ => "control the desktop".to_owned(),
            };
            ("desktop_control", format!("{verb} in {app}"))
        };
    Some(BrowserActionRisk {
        category: category.to_owned(),
        detail,
        sign_in_mode: None,
    })
}

pub fn classify_browser_action(
    tool: &str,
    arguments: &Value,
    last_snapshot: Option<&str>,
) -> Option<BrowserActionRisk> {
    let login_restore = tool == "glass.browser.logins"
        && matches!(
            arguments["action"].as_str(),
            Some("load" | "fill" | "restore")
        );
    if !crate::browser::is_act_tool(tool) {
        return None;
    }
    if tool == "glass.browser.batch" {
        return classify_browser_batch(arguments, last_snapshot);
    }
    let target_label = last_snapshot
        .map(|snapshot| browser_target_label_text(tool, arguments, snapshot))
        .unwrap_or_default();
    let page_payment_evidence = last_snapshot.is_some_and(browser_payment_evidence);
    let target_payment_evidence =
        browser_target_name_payment_evidence(tool, arguments, page_payment_evidence)
            || last_snapshot.is_some_and(|snapshot| {
                browser_target_has_payment_evidence(tool, arguments, snapshot)
            });
    let sign_in_fields = last_snapshot
        .map(browser_credential_fields)
        .unwrap_or_default();
    let payment_fields = last_snapshot
        .map(browser_payment_fields)
        .unwrap_or_default();
    let submit_like = browser_submit_like_action(tool, arguments, last_snapshot);
    let payment_entry = browser_target_fields(tool, arguments, &payment_fields);
    let payment =
        !login_restore && (target_payment_evidence || (page_payment_evidence && payment_entry));
    let sensitive_entry =
        last_snapshot.is_some_and(|snapshot| browser_secret_entry(tool, arguments, Some(snapshot)));
    let vault_credential_entry = browser_vault_credential_entry(tool, arguments, last_snapshot);
    let login_submit = last_snapshot.is_some()
        && !sign_in_fields.is_empty()
        && matches!(
            tool,
            "glass.browser.press_key" | "glass.browser.click_at" | "glass.browser.click"
        )
        && submit_like;
    let sign_in = login_restore || sensitive_entry || vault_credential_entry || login_submit;
    let sign_in_mode = if sign_in && !payment {
        Some(if login_restore {
            BrowserSignInMode::Approve
        } else if sensitive_entry
            || (!vault_credential_entry && sign_in_fields.iter().any(|field| field.empty))
        {
            BrowserSignInMode::Credentials
        } else {
            BrowserSignInMode::Approve
        })
    } else {
        None
    };
    let category = if payment {
        "payment"
    } else if sign_in {
        "sign_in"
    } else if destructive_action_label(&target_label) {
        "delete"
    } else if irreversible_action_label(&target_label) {
        "irreversible"
    } else if send_action_label(&target_label) {
        "send_as_user"
    } else {
        return None;
    };
    Some(BrowserActionRisk {
        category: category.into(),
        detail: browser_action_detail(category, arguments, last_snapshot),
        sign_in_mode,
    })
}

/// Approval urgency of a risk category; lower numbers win when one composite
/// action carries several risks.
pub(crate) fn browser_risk_priority(category: &str) -> u8 {
    match category {
        "payment" => 0,
        "sign_in" => 1,
        "send_as_user" => 2,
        "delete" => 3,
        _ => 4,
    }
}

/// Keep the higher-priority of two composite-action risks, preferring the
/// credentials sign-in mode when both carry the same category.
pub(crate) fn higher_priority_browser_risk(
    current: Option<BrowserActionRisk>,
    candidate: BrowserActionRisk,
) -> Option<BrowserActionRisk> {
    let replace = current.as_ref().is_none_or(|current| {
        browser_risk_priority(&candidate.category) < browser_risk_priority(&current.category)
            || (candidate.category == current.category
                && candidate.sign_in_mode == Some(BrowserSignInMode::Credentials)
                && current.sign_in_mode != Some(BrowserSignInMode::Credentials))
    });
    if replace { Some(candidate) } else { current }
}

/// Classify a batch by its riskiest step before any step executes. Every step
/// must strictly match the agent batch contract; a malformed or unknown step
/// fails closed as irreversible, because an uninspectable composite action
/// must never run unattended.
fn classify_browser_batch(arguments: &Value, snapshot: Option<&str>) -> Option<BrowserActionRisk> {
    let fail_closed = |reason: &str| {
        Some(BrowserActionRisk {
            category: "irreversible".into(),
            detail: format!(
                "Browser batch could not be inspected ({reason}); approve before running."
            ),
            sign_in_mode: None,
        })
    };
    let Some(steps) = arguments["steps"]
        .as_array()
        .filter(|steps| !steps.is_empty())
    else {
        return fail_closed("steps are missing");
    };
    let mut highest: Option<BrowserActionRisk> = None;
    for step in steps {
        let Some(object) = step.as_object() else {
            return fail_closed("a step is not an object");
        };
        let Some(action) = object.get("action").and_then(Value::as_str) else {
            return fail_closed("a step has no action");
        };
        // Map each mutating step onto the single-action tool whose
        // classification it would carry on its own. Read-only and inert steps
        // (navigate, scroll, wait, dialog handling) add no risk of their own.
        let mapped: Option<(String, Value)> = match action {
            "click" => object.get("target").and_then(Value::as_str).map(|target| {
                (
                    "glass.browser.click".to_owned(),
                    serde_json::json!({"target": target}),
                )
            }),
            "clickObserved" => {
                let role = object.get("role").and_then(Value::as_str);
                let name = object
                    .get("nameEquals")
                    .and_then(Value::as_str)
                    .or_else(|| object.get("nameContains").and_then(Value::as_str));
                match (role, name) {
                    (Some(role), Some(name)) => Some((
                        "glass.browser.click".to_owned(),
                        serde_json::json!({"target": format!("role={role};name={name}")}),
                    )),
                    _ => None,
                }
            }
            "type" => match object.get("text").and_then(Value::as_str) {
                Some(text) => {
                    let mut mapped = serde_json::json!({"text": text});
                    if let Some(target) = object.get("target").and_then(Value::as_str) {
                        mapped["target"] = Value::String(target.to_owned());
                    }
                    Some(("glass.browser.type".to_owned(), mapped))
                }
                None => None,
            },
            "select" => object.get("target").and_then(Value::as_str).map(|target| {
                (
                    "glass.browser.select_option".to_owned(),
                    serde_json::json!({"target": target}),
                )
            }),
            "check" | "uncheck" | "clear" => {
                object.get("target").and_then(Value::as_str).map(|target| {
                    (
                        "glass.browser.check".to_owned(),
                        serde_json::json!({"target": target}),
                    )
                })
            }
            // Dialog handling is inert, but only the validated agent-facing
            // shape: `accept` must be a boolean exactly as the schema and the
            // glass-browser translation require. A malformed dialog step fails
            // closed like any other malformed step.
            "dialog" => {
                if object.get("accept").and_then(Value::as_bool).is_none() {
                    return fail_closed("a dialog step is malformed");
                }
                None
            }
            "navigate" | "scroll" | "wait" | "acceptDialog" | "dismissDialog" => None,
            _ => return fail_closed("a step uses an unknown action"),
        };
        // Target-bearing mutating steps without a resolvable target string
        // cannot be classified and must not slip through as inert.
        if matches!(
            action,
            "click" | "clickObserved" | "type" | "select" | "check" | "uncheck" | "clear"
        ) && mapped.is_none()
        {
            return fail_closed("a mutating step is malformed");
        }
        let Some((tool, arguments)) = mapped else {
            continue;
        };
        if let Some(risk) = classify_browser_action(&tool, &arguments, snapshot) {
            highest = higher_priority_browser_risk(highest, risk);
        }
    }
    highest
}

/// Whether this browser action's mandatory-risk classification depends on
/// page control evidence. Inert navigation aids such as scrolling and hovering
/// do not need a control snapshot merely to be approved.
pub(crate) fn browser_action_needs_control_snapshot(tool: &str, arguments: &Value) -> bool {
    match tool {
        "glass.browser.click"
        | "glass.browser.click_at"
        | "glass.browser.type"
        | "glass.browser.fill_form"
        | "glass.browser.select_option"
        | "glass.browser.check"
        | "glass.browser.drag" => true,
        "glass.browser.batch" => arguments["steps"]
            .as_array()
            .map(|steps| {
                steps.iter().any(|step| {
                    matches!(
                        step["action"].as_str(),
                        Some(
                            "click"
                                | "clickObserved"
                                | "type"
                                | "select"
                                | "check"
                                | "uncheck"
                                | "clear"
                        )
                    )
                })
            })
            // A batch whose steps cannot even be listed is treated as
            // target-dependent: it must never slide through as inert.
            .unwrap_or(true),
        "glass.browser.press_key" => browser_submit_like_action(tool, arguments, None),
        "glass.browser.workflow" => arguments["action"].as_str() == Some("run"),
        _ => false,
    }
}

/// Whether the cached snapshot contains the revisioned control this action
/// names. Non-reference locators already carry their role/name/text evidence
/// in the action arguments, but an opaque `r<revision>:...` reference is only
/// classifiable when the accessibility node that issued it is still cached.
pub(crate) fn browser_snapshot_covers_action(
    tool: &str,
    arguments: &Value,
    snapshot: &str,
) -> bool {
    if !browser_action_needs_control_snapshot(tool, arguments) {
        return true;
    }
    let mut targets = Vec::new();
    match tool {
        "glass.browser.drag" => {
            for key in ["source", "destination"] {
                if let Some(target) = arguments[key].as_str() {
                    targets.push(target.to_ascii_lowercase());
                }
            }
        }
        "glass.browser.fill_form" => {
            if let Some(fields) = arguments["fields"].as_array() {
                targets.extend(fields.iter().filter_map(form_target));
            }
        }
        "glass.browser.batch" => {
            // Every opaque reference used by any mutating step must be
            // covered, not just the first: a stale ref deep in the batch is
            // exactly the fork the chain cannot detect before it runs.
            if let Some(steps) = arguments["steps"].as_array() {
                for step in steps {
                    if matches!(
                        step["action"].as_str(),
                        Some("click" | "type" | "select" | "check" | "uncheck" | "clear")
                    ) && let Some(target) = form_target(step)
                    {
                        targets.push(target);
                    }
                }
            }
        }
        _ => {
            if let Some(target) = form_target(arguments) {
                targets.push(target);
            }
        }
    }
    targets
        .into_iter()
        .all(|target| browser_target_reference_is_covered(snapshot, &target))
}

fn browser_target_reference_is_covered(snapshot: &str, target: &str) -> bool {
    let segments = target.split(" | ").collect::<Vec<_>>();
    let references = segments
        .iter()
        .filter(|segment| is_single_browser_reference(segment))
        .collect::<Vec<_>>();
    if references.is_empty() {
        return true;
    }
    references
        .into_iter()
        .all(|reference| browser_snapshot_has_target(snapshot, reference))
}

fn is_single_browser_reference(target: &str) -> bool {
    let target = target.trim();
    if target.contains(" | ") {
        return false;
    }
    let target = target
        .strip_prefix("ref=")
        .unwrap_or(target)
        .trim_start_matches('#');
    is_browser_reference(target)
}

fn browser_snapshot_has_target(snapshot: &str, target: &str) -> bool {
    fn collect(value: &Value, target: &str, found: &mut bool) {
        if *found {
            return;
        }
        match value {
            Value::Object(object) => {
                if object.get("role").is_some_and(Value::is_string)
                    && form_target_matches(value, target)
                {
                    *found = true;
                    return;
                }
                for child in object.values() {
                    collect(child, target, found);
                }
            }
            Value::Array(values) => {
                for child in values {
                    collect(child, target, found);
                }
            }
            _ => {}
        }
    }
    let Ok(value) = serde_json::from_str::<Value>(snapshot) else {
        return false;
    };
    let mut found = false;
    collect(&value, target, &mut found);
    found
}

/// Explicit charge phrases ("place order", "pay now") classify on the label
/// alone. Bare single verbs ("purchase", "checkout", "order", "buy") classify
/// only when the page itself shows payment evidence, because the same verbs
/// label mere navigation links on carts and review pages.
fn browser_target_name_payment_evidence(
    tool: &str,
    arguments: &Value,
    page_payment_evidence: bool,
) -> bool {
    if tool != "glass.browser.click" {
        return false;
    }
    let Some(target) = arguments["target"]
        .as_str()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    let target_name = target
        .strip_prefix("name=")
        .or_else(|| target.strip_prefix("text="))
        .or_else(|| {
            target
                .split([';', ','])
                .find_map(|selector| selector.trim().strip_prefix("name="))
        })
        .or_else(|| (!target.contains('=') && !target.contains(" | ")).then_some(target.as_str()));
    target_name.is_some_and(|name| {
        browser_payment_action_label(name)
            || (page_payment_evidence && browser_bare_payment_verb(name))
    })
}

fn browser_bare_payment_verb(label: &str) -> bool {
    let normalized = label
        .to_ascii_lowercase()
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    matches!(
        normalized.as_str(),
        "purchase" | "checkout" | "order" | "buy"
    )
}

fn browser_payment_action_label(label: &str) -> bool {
    let normalized = label
        .to_ascii_lowercase()
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    normalized == "pay"
        || normalized.starts_with("pay ")
        || [
            "place order",
            "submit order",
            "confirm order",
            "submit payment",
            "confirm payment",
            "make payment",
            "complete purchase",
            "purchase now",
            "buy now",
        ]
        .iter()
        .any(|word| normalized.contains(word))
}

fn browser_target_has_payment_evidence(tool: &str, arguments: &Value, snapshot: &str) -> bool {
    browser_target_payment_evidence(
        tool,
        arguments,
        snapshot,
        browser_payment_evidence(snapshot),
    )
}

fn browser_target_payment_evidence(
    tool: &str,
    arguments: &Value,
    snapshot: &str,
    page_payment_evidence: bool,
) -> bool {
    if tool != "glass.browser.click" {
        return false;
    }
    let Some(target) = form_target(arguments) else {
        return false;
    };
    fn collect(value: &Value, target: &str, found: &mut bool, page_payment_evidence: bool) {
        match value {
            Value::Object(object) => {
                if object.get("role").is_some_and(Value::is_string)
                    && form_target_matches(value, target)
                {
                    let label = ["name", "label", "title", "ariaLabel", "aria_label", "text"]
                        .iter()
                        .filter_map(|key| value.get(*key).and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(" ");
                    *found |= browser_payment_action_label(&label)
                        || (page_payment_evidence && browser_bare_payment_verb(&label));
                }
                for child in object.values() {
                    collect(child, target, found, page_payment_evidence);
                }
            }
            Value::Array(values) => {
                for child in values {
                    collect(child, target, found, page_payment_evidence);
                }
            }
            _ => {}
        }
    }
    let Ok(value) = serde_json::from_str::<Value>(snapshot) else {
        return false;
    };
    let mut found = false;
    collect(&value, &target, &mut found, page_payment_evidence);
    found
}

fn browser_submit_like_action(tool: &str, arguments: &Value, snapshot: Option<&str>) -> bool {
    match tool {
        "glass.browser.press_key" => arguments["key"].as_str().is_some_and(|key| {
            key.split('+').any(|part| {
                matches!(
                    part.trim().to_ascii_lowercase().as_str(),
                    "enter" | "return"
                )
            })
        }),
        "glass.browser.click_at" => true,
        "glass.browser.click" => {
            let Some(snapshot) = snapshot else {
                return true;
            };
            !browser_target_is_unique_non_submit_control(
                snapshot,
                &form_target(arguments).unwrap_or_default(),
            )
        }
        _ => false,
    }
}

fn browser_target_is_unique_non_submit_control(snapshot: &str, target: &str) -> bool {
    fn collect(value: &Value, matches: &mut Vec<bool>, target: &str) {
        match value {
            Value::Object(object) => {
                let role = object
                    .get("role")
                    .or_else(|| object.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if browser_role_is_interactive(role) && form_target_matches(value, target) {
                    matches.push(browser_control_is_non_submit(value, role));
                }
                for child in object.values() {
                    collect(child, matches, target);
                }
            }
            Value::Array(values) => {
                for child in values {
                    collect(child, matches, target);
                }
            }
            _ => {}
        }
    }
    let Ok(value) = serde_json::from_str::<Value>(snapshot) else {
        return false;
    };
    let mut matches = Vec::new();
    collect(&value, &mut matches, target);
    matches.len() == 1 && matches[0]
}

fn browser_role_is_interactive(role: &str) -> bool {
    let role = role.to_ascii_lowercase();
    [
        "button",
        "link",
        "textbox",
        "checkbox",
        "radio",
        "combobox",
        "listbox",
        "option",
        "menuitem",
        "switch",
        "tab",
        "slider",
        "input",
        "textarea",
        "select",
        "spinbutton",
        "password",
        "passcode",
    ]
    .iter()
    .any(|kind| role.contains(kind))
}

fn browser_control_is_non_submit(value: &Value, role: &str) -> bool {
    let kinds = ["type", "inputType", "input_type"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    if kinds
        .iter()
        .any(|kind| matches!(kind.as_str(), "submit" | "image"))
    {
        return false;
    }

    let role = role.to_ascii_lowercase();
    if [
        "link",
        "tab",
        "checkbox",
        "radio",
        "switch",
        "textbox",
        "searchbox",
        "combobox",
        "listbox",
        "option",
        "menuitem",
        "slider",
        "spinbutton",
        "input",
        "textarea",
        "select",
        "password",
        "passcode",
    ]
    .iter()
    .any(|kind| role.contains(kind))
    {
        return true;
    }
    role.contains("button")
        && (kinds
            .iter()
            .any(|kind| matches!(kind.as_str(), "button" | "reset"))
            || browser_non_submit_button_name(value))
}

fn browser_non_submit_button_name(value: &Value) -> bool {
    let name = ["name", "label", "title", "ariaLabel", "aria_label", "text"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    name.contains("password")
        && (name.contains("show") || name.contains("hide") || name.contains("forgot"))
        || name.contains("remember me")
}

fn browser_target_fields(tool: &str, arguments: &Value, fields: &[Value]) -> bool {
    let targets = if tool.ends_with(".fill_form") {
        arguments["fields"]
            .as_array()
            .map(|fields| fields.iter().map(form_target).collect::<Vec<_>>())
            .unwrap_or_default()
    } else {
        vec![form_target(arguments)]
    };
    targets.into_iter().any(|target| match target {
        Some(target) => fields
            .iter()
            .any(|field| form_target_matches(field, &target)),
        None => !fields.is_empty(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserCredentialField {
    pub id: String,
    pub label: String,
    pub secret: bool,
    pub empty: bool,
}

pub(crate) fn browser_credential_fields(snapshot: &str) -> Vec<BrowserCredentialField> {
    browser_credential_form_fields(snapshot)
        .into_iter()
        .map(|field| {
            let password = is_password_field(&field);
            let otp = is_otp_field(&field);
            let label = field_label(&field).unwrap_or_else(|| {
                if password {
                    "Password".into()
                } else if otp {
                    "Verification code".into()
                } else {
                    "Email or username".into()
                }
            });
            let id = ["reference", "ref", "id", "selector"]
                .iter()
                .find_map(|key| field.get(*key).and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned();
            let has_value = ["value", "currentValue", "current_value", "inputValue"]
                .iter()
                .find_map(|key| field.get(*key).and_then(Value::as_str))
                .is_some_and(|value| !value.trim().is_empty());
            BrowserCredentialField {
                id,
                label,
                secret: password || otp,
                empty: !has_value,
            }
        })
        .collect()
}

fn browser_credential_form_fields(snapshot: &str) -> Vec<Value> {
    let payment_page = browser_payment_evidence(snapshot);
    let fields = browser_form_fields(snapshot);
    let fields = fields
        .into_iter()
        .filter(|field| !(payment_page && is_payment_field(field)))
        .collect::<Vec<_>>();
    let has_password = fields.iter().any(is_password_field);
    fields
        .into_iter()
        .filter(|field| {
            let password = is_password_field(field);
            let otp = is_otp_field(field);
            let username = has_password && is_username_field(field);
            password || otp || username
        })
        .collect()
}

fn browser_payment_fields(snapshot: &str) -> Vec<Value> {
    if !browser_payment_evidence(snapshot) {
        return Vec::new();
    }
    browser_form_fields(snapshot)
        .into_iter()
        .filter(is_payment_field)
        .collect()
}

fn browser_payment_evidence(snapshot: &str) -> bool {
    let metadata = browser_action_metadata(snapshot).to_ascii_lowercase();
    [
        "payment",
        "payment method",
        "payment details",
        "credit card",
        "checkout",
        "billing",
        "purchase",
        "pay now",
        "place order",
    ]
    .iter()
    .any(|word| metadata.contains(word))
        || browser_form_fields(snapshot).iter().any(|field| {
            let autocomplete = field
                .get("autocomplete")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let text = field_text(field);
            autocomplete
                .split_whitespace()
                .any(|token| token.starts_with("cc-"))
                || ["card number", "cvv", "cvc", "expiry", "expiration"]
                    .iter()
                    .any(|marker| text.contains(marker))
        })
}

fn field_label(field: &Value) -> Option<String> {
    [
        "name",
        "label",
        "placeholder",
        "ariaLabel",
        "aria_label",
        "title",
    ]
    .iter()
    .find_map(|key| {
        field
            .get(*key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    })
    .map(str::to_owned)
}

fn field_text(field: &Value) -> String {
    [
        "name",
        "label",
        "placeholder",
        "ariaLabel",
        "aria_label",
        "title",
        "autocomplete",
        "inputType",
        "input_type",
        "type",
    ]
    .iter()
    .filter_map(|key| field.get(*key).and_then(Value::as_str))
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_lowercase()
}

fn is_payment_field(field: &Value) -> bool {
    let text = field_text(field);
    field
        .get("autocomplete")
        .and_then(Value::as_str)
        .is_some_and(|autocomplete| {
            autocomplete
                .to_ascii_lowercase()
                .split_whitespace()
                .any(|token| token.starts_with("cc-"))
        })
        || [
            "card number",
            "cvv",
            "cvc",
            "security code",
            "expiry",
            "expiration",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

fn is_password_field(field: &Value) -> bool {
    let text = field_text(field);
    text.contains("input type password")
        || field.get("inputType").and_then(Value::as_str) == Some("password")
        || field.get("input_type").and_then(Value::as_str) == Some("password")
        || field
            .get("autocomplete")
            .and_then(Value::as_str)
            .is_some_and(|value| {
                value
                    .split_whitespace()
                    .any(|token| matches!(token, "current-password" | "new-password"))
            })
        || text.contains("password")
        || text.contains("passwd")
}

fn is_otp_field(field: &Value) -> bool {
    let text = field_text(field);
    [
        "one-time-code",
        "one-time code",
        "verification code",
        "passcode",
        "auth code",
        "otp",
        "security code",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

fn is_username_field(field: &Value) -> bool {
    let text = field_text(field);
    field.get("inputType").and_then(Value::as_str) == Some("email")
        || field.get("input_type").and_then(Value::as_str) == Some("email")
        || field
            .get("autocomplete")
            .and_then(Value::as_str)
            .is_some_and(|value| value.split_whitespace().any(|token| token == "username"))
        || ["username", "user name", "email", "login"]
            .iter()
            .any(|marker| text.contains(marker))
}
fn browser_entry_values(tool: &str, arguments: &Value) -> Vec<(Option<String>, String)> {
    if tool.ends_with(".batch") {
        return arguments["steps"]
            .as_array()
            .map(|steps| {
                steps
                    .iter()
                    .filter(|step| step["action"].as_str() == Some("type"))
                    .map(|step| {
                        (
                            form_target(step),
                            step["text"].as_str().unwrap_or_default().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    if tool.ends_with(".fill_form") {
        return arguments["fields"]
            .as_array()
            .map(|fields| {
                fields
                    .iter()
                    .map(|field| {
                        (
                            form_target(field),
                            field
                                .get("value")
                                .or_else(|| field.get("text"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    vec![(
        form_target(arguments),
        arguments["text"].as_str().unwrap_or_default().to_owned(),
    )]
}

/// Whether every whole-value vault placeholder targets a login or checkout
/// secret field in the current snapshot. Vault fill is not a general-purpose
/// way to put secret material into arbitrary page text.
pub(crate) fn browser_vault_fill_targets_valid(
    tool: &str,
    arguments: &Value,
    snapshot: Option<&str>,
) -> bool {
    if !matches!(
        tool.strip_prefix("glass.browser."),
        Some("type" | "fill_form" | "batch")
    ) {
        return false;
    }
    let entries = browser_entry_values(tool, arguments);
    let vault_entries = entries
        .iter()
        .filter(|(_, value)| crate::secret_placeholder::only_placeholders(value))
        .collect::<Vec<_>>();
    if vault_entries.is_empty() {
        return true;
    }
    let Some(snapshot) = snapshot else {
        return false;
    };
    let sensitive_fields = browser_credential_form_fields(snapshot)
        .into_iter()
        .filter(|field| is_password_field(field) || is_otp_field(field))
        .chain(browser_payment_fields(snapshot))
        .collect::<Vec<_>>();
    vault_entries.iter().all(|(target, _)| {
        target.as_ref().is_some_and(|target| {
            sensitive_fields
                .iter()
                .any(|field| form_target_matches(field, target))
        })
    })
}

fn browser_vault_credential_entry(tool: &str, arguments: &Value, snapshot: Option<&str>) -> bool {
    if !matches!(
        tool.strip_prefix("glass.browser."),
        Some("type" | "fill_form" | "batch")
    ) {
        return false;
    }
    let entries = browser_entry_values(tool, arguments);
    let vault_entries = entries
        .iter()
        .filter(|(_, value)| crate::secret_placeholder::only_placeholders(value))
        .collect::<Vec<_>>();
    if vault_entries.is_empty() {
        return false;
    }
    let Some(snapshot) = snapshot else {
        // The executor fail-closes if a fresh snapshot cannot be produced;
        // classification remains conservative so the fill cannot slip through
        // as ordinary typing merely because page state is unavailable.
        return true;
    };
    let credential_fields = browser_credential_form_fields(snapshot)
        .into_iter()
        .filter(|field| is_password_field(field) || is_otp_field(field))
        .collect::<Vec<_>>();
    vault_entries.iter().any(|(target, _)| match target {
        Some(target) => credential_fields
            .iter()
            .any(|field| form_target_matches(field, target)),
        None => !credential_fields.is_empty(),
    })
}

/// Whether a browser typing call contains model-authored sensitive text.
/// Whole-value vault placeholders are not sensitive to the model and are
/// resolved host-side after origin validation. Literal usernames and email
/// addresses are ordinary text when the target is a normal field; password,
/// passcode and OTP fields still cannot receive model-authored literals.
pub fn browser_secret_entry(tool: &str, arguments: &Value, snapshot: Option<&str>) -> bool {
    if !matches!(
        tool.strip_prefix("glass.browser."),
        Some("type" | "fill_form" | "batch")
    ) {
        return false;
    }
    let entries = browser_entry_values(tool, arguments);
    if entries.is_empty() {
        // A batch without type steps enters nothing; it must not fail closed
        // as secret entry merely because no snapshot is available.
        return false;
    }
    let Some(snapshot) = snapshot else {
        return true;
    };
    let credential_fields = browser_credential_form_fields(snapshot)
        .into_iter()
        .filter(|field| is_password_field(field) || is_otp_field(field))
        .collect::<Vec<_>>();
    let payment_fields = browser_payment_fields(snapshot);
    let sensitive_fields = credential_fields
        .iter()
        .chain(payment_fields.iter())
        .collect::<Vec<_>>();
    let all_fields = browser_form_fields(snapshot);
    entries.into_iter().any(|(target, value)| {
        if !crate::secret_placeholder::names_in_text(&value).is_empty()
            && crate::secret_placeholder::only_placeholders(&value)
        {
            return false;
        }
        match target {
            Some(target) => {
                sensitive_fields
                    .iter()
                    .any(|field| form_target_matches(field, &target))
                    || (!all_fields
                        .iter()
                        .any(|field| form_target_matches(field, &target))
                        && !sensitive_fields.is_empty())
            }
            None => !sensitive_fields.is_empty(),
        }
    })
}

fn browser_form_fields(snapshot: &str) -> Vec<Value> {
    fn collect(value: &Value, fields: &mut Vec<Value>) {
        match value {
            Value::Object(object) => {
                let role = object
                    .get("role")
                    .or_else(|| object.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let input_type = ["inputType", "input_type", "type"]
                    .iter()
                    .filter_map(|key| value.get(*key).and_then(Value::as_str))
                    .find(|value| !value.is_empty());
                let autocomplete = object
                    .get("autocomplete")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty());
                let placeholder = object
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty());
                if [
                    "textbox",
                    "input",
                    "password",
                    "searchbox",
                    "combobox",
                    "checkbox",
                    "radio",
                    "spinbutton",
                ]
                .iter()
                .any(|kind| role.contains(kind))
                    || input_type.is_some_and(|input_type| {
                        !matches!(
                            input_type.to_ascii_lowercase().as_str(),
                            "button" | "submit" | "reset" | "image"
                        )
                    })
                    || autocomplete.is_some()
                    || placeholder.is_some()
                {
                    fields.push(value.clone());
                }
                for child in object.values() {
                    collect(child, fields);
                }
            }
            Value::Array(values) => {
                for child in values {
                    collect(child, fields);
                }
            }
            _ => {}
        }
    }

    if let Ok(value) = serde_json::from_str::<Value>(snapshot) {
        let mut fields = Vec::new();
        collect(&value, &mut fields);
        return fields;
    }
    Vec::new()
}

fn form_target(value: &Value) -> Option<String> {
    [
        "target",
        "selector",
        "reference",
        "ref",
        "id",
        "name",
        "label",
    ]
    .iter()
    .find_map(|key| value.get(*key).and_then(Value::as_str))
    .map(str::to_ascii_lowercase)
}

/// The reference grammar the browser locator parser accepts: native
/// `r<digits>:n<digits>` and Chromium `r<digits>:b<digits>` or
/// `r<digits>:<context>:b<digits>`, where the context may contain hyphens and
/// hex digits.
fn is_browser_reference(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('r') else {
        return false;
    };
    let mut parts = rest.split(':');
    let valid_digits =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(revision), Some(node), None, None) => {
            valid_digits(revision)
                && node
                    .strip_prefix('n')
                    .or_else(|| node.strip_prefix('b'))
                    .is_some_and(valid_digits)
        }
        (Some(revision), Some(context), Some(node), None) => {
            valid_digits(revision)
                && !context.is_empty()
                && context
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && node.strip_prefix('b').is_some_and(valid_digits)
        }
        _ => false,
    }
}

/// Splits a target into key/value selector pairs. Documented locators are
/// parsed with the browser's grammar first — `name=` and `text=` take the
/// full remainder (punctuation included) and `role=` pairs split only at the
/// `;name=` or `[name=...]` boundary — before the legacy delimiter split.
fn locator_selector_pairs(target: &str) -> Vec<(String, String)> {
    let trimmed = target.trim();
    for prefix in ["name=", "text="] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return vec![(
                prefix.trim_end_matches('=').to_string(),
                rest.trim().to_string(),
            )];
        }
    }
    if let Some(rest) = trimmed.strip_prefix("role=") {
        if let Some((role, name)) = rest.split_once(";name=").or_else(|| {
            rest.split_once("[name=")
                .map(|(role, name)| (role, name.strip_suffix(']').unwrap_or(name)))
        }) {
            return vec![
                ("role".to_string(), role.trim().to_string()),
                ("name".to_string(), name.trim().to_string()),
            ];
        }
        return vec![("role".to_string(), rest.trim().to_string())];
    }
    trimmed
        .split([';', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.split_once('=')
                .map_or((String::new(), part.to_string()), |(key, value)| {
                    (key.trim().to_string(), value.trim().to_string())
                })
        })
        .collect()
}

fn form_target_matches(field: &Value, target: &str) -> bool {
    let selectors = locator_selector_pairs(target);
    !selectors.is_empty()
        && selectors.iter().all(|(key, value)| {
            let key = key.as_str();
            let value = value.as_str();
            let values = match key.to_ascii_lowercase().as_str() {
                "role" => vec!["role", "type"],
                "name" => vec!["name", "label", "placeholder", "ariaLabel", "aria_label"],
                "text" => vec!["text", "name", "label"],
                "id" | "selector" | "ref" | "reference" => {
                    vec!["id", "selector", "reference", "ref"]
                }
                _ => vec![
                    "role",
                    "type",
                    "inputType",
                    "input_type",
                    "autocomplete",
                    "name",
                    "label",
                    "placeholder",
                    "ariaLabel",
                    "aria_label",
                    "id",
                    "selector",
                    "reference",
                    "ref",
                ],
            };
            values
                .iter()
                .filter_map(|field_key| field.get(*field_key).and_then(Value::as_str))
                .any(|field_value| {
                    let needle = value.trim_start_matches('#').to_ascii_lowercase();
                    let haystack = field_value.to_ascii_lowercase();
                    // Identity keys compare exactly — substring matching would
                    // conflate b5 with b50 — after normalizing the `ref=` prefix
                    // native snapshots retain. Keyed name= locators are exact
                    // (the native resolver treats them as exact accessible
                    // names), text= locators stay substring, and bare browser
                    // references compare by exact identity.
                    let keyed_identity = matches!(
                        key.to_ascii_lowercase().as_str(),
                        "id" | "selector" | "ref" | "reference"
                    );
                    let exact_name = key.eq_ignore_ascii_case("name");
                    let bare_reference = key.is_empty() && is_browser_reference(&needle);
                    if keyed_identity || bare_reference {
                        let normalize = |value: &str| {
                            value
                                .trim_start_matches("ref=")
                                .trim_start_matches('#')
                                .to_ascii_lowercase()
                        };
                        normalize(&haystack) == normalize(&needle)
                    } else if exact_name {
                        haystack == needle
                    } else {
                        haystack.contains(&needle)
                    }
                })
        })
}

fn browser_action_metadata(snapshot: &str) -> String {
    fn collect(value: &Value, output: &mut Vec<String>) {
        match value {
            Value::Object(object) => {
                let role = object
                    .get("role")
                    .or_else(|| object.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                for key in ["title", "pageTitle", "page_title", "heading"] {
                    if let Some(value) = object.get(key).and_then(Value::as_str) {
                        output.push(value.to_owned());
                    }
                }
                let interactive = [
                    "button", "link", "textbox", "checkbox", "radio", "combobox", "listbox",
                    "option", "menuitem", "switch", "tab", "slider", "input", "textarea", "select",
                ]
                .iter()
                .any(|kind| role.contains(kind))
                    || role.contains("password")
                    || role.contains("passcode");
                if interactive {
                    for key in [
                        "role",
                        "type",
                        "name",
                        "label",
                        "placeholder",
                        "ariaLabel",
                        "aria_label",
                        "title",
                    ] {
                        if let Some(value) = object.get(key).and_then(Value::as_str) {
                            output.push(value.to_owned());
                        }
                    }
                }
                for value in object.values() {
                    collect(value, output);
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(value, output);
                }
            }
            _ => {}
        }
    }
    if let Ok(value) = serde_json::from_str::<Value>(snapshot) {
        let mut output = Vec::new();
        collect(&value, &mut output);
        return output.join(" ");
    }
    snapshot
        .lines()
        .filter(|line| {
            let line = line.trim_start().to_ascii_lowercase();
            [
                "button ",
                "link ",
                "textbox ",
                "checkbox ",
                "radio ",
                "combobox ",
                "menuitem ",
                "input ",
                "type=password",
                "role=button",
                "role=link",
                "role=textbox",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix) || line.contains(prefix))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pull the purchase context out of page text: the first currency amount and
/// the short line just before it, which is how storefront checkouts present
/// the item being bought.
/// The browser snapshot reaches Marble as a compact JSON document whose page
/// text lives inside string values, so line-oriented scanning must first
/// unfold it: strings become lines, structural characters go away. Plain-text
/// pages pass through unchanged.
fn page_scan_lines(page: &str) -> Vec<String> {
    fn collect(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) => {
                for line in text.lines() {
                    let line = line.trim();
                    if !line.is_empty() {
                        out.push(line.to_string());
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                for item in map.values() {
                    collect(item, out);
                }
            }
            serde_json::Value::Number(number) => {
                out.push(number.to_string());
            }
            _ => {}
        }
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(page)
        && value.is_object() | value.is_array()
    {
        let mut out = Vec::new();
        collect(&value, &mut out);
        if !out.is_empty() {
            return out;
        }
    }
    page.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn payment_context_from_page(page: &str) -> Option<(Option<String>, String)> {
    let owned = page_scan_lines(page);
    let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
    let mut priced: Vec<(usize, &str, String)> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(amount) = first_currency_amount(line) {
            priced.push((index, line, amount));
        }
    }
    // Only quote an amount that can be tied to the charge itself: either a
    // line that labels it as the total, or the single amount on the page.
    // A page full of line-item prices with no clear total falls back to
    // generic payment text rather than guessing the wrong figure.
    if let Some((_, _, amount)) = priced.iter().rev().find(|(_, line, _)| {
        let lower = line.to_lowercase();
        // Savings, minimum-order and subtotal rows name a total but are never
        // the charge itself; scanning backward otherwise lets them win over
        // the real order total.
        !lower.contains("subtotal")
            && !lower.contains("savings")
            && !lower.contains("you save")
            && !lower.contains("minimum")
            && (lower.contains("total") || lower.contains("amount due") || lower.contains("order"))
    }) {
        // A labeled total is the charge itself, but the line before it is a
        // shipping or tax row rather than the item, so quote the amount only.
        return Some((None, amount.clone()));
    }
    // Stores like DemoBlaze print bare totals with no currency symbol anywhere:
    // "Total: 360". Only a labeled line whose number ends the line counts —
    // "Total: 3 items" is a count, not a charge.
    if priced.is_empty() {
        // Later lines win: a checkout lists the subtotal before the final
        // charge, and the charge is what the person approves.
        // A trailing number is only a charge when it is positive: a discount
        // or adjustment carries a minus, and bare_digits must not read it as
        // the price of anything.
        let bare_digits = |line: &str| -> Option<String> {
            let trimmed = line.trim_end();
            let digits: String = trimmed
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let digits = digits.trim_matches(['.', ',']);
            if digits.chars().filter(|c| c.is_ascii_digit()).count() < 2 {
                return None;
            }
            // A minus only counts attached to the digits ("-360"): a spaced
            // hyphen ("Amount due - 280") is the checkout's label separator,
            // not a sign.
            let raw_before = &trimmed[..trimmed.len() - digits.len()];
            let attached = raw_before.chars().last();
            if matches!(attached, Some('-') | Some('\u{2212}')) {
                return None;
            }
            Some(digits.to_string())
        };
        // "360" and "360.00" are the same charge: compare canonical decimal
        // values, not the display text. Commas are thousands separators here —
        // a bare checkout amount uses them for grouping, not for decimals.
        let canonical = |digits: &str| -> String {
            let grouped = digits.replace(',', "");
            if let Some((whole, frac)) = grouped.split_once('.') {
                let frac = frac.trim_end_matches('0');
                if frac.is_empty() {
                    whole.to_string()
                } else {
                    format!("{whole}.{frac}")
                }
            } else {
                grouped
            }
        };
        let excluded = |lower: &str| {
            lower.contains("subtotal")
                || lower.contains("savings")
                || lower.contains("you save")
                || lower.contains("minimum")
        };
        for index in (0..lines.len()).rev() {
            let line = lines[index];
            let lower = line.to_lowercase();
            if excluded(&lower) {
                continue;
            }
            let labeled = lower.contains("total") || lower.contains("amount due");
            if !labeled {
                continue;
            }
            // The amount either trails the label on the same line or — the way
            // some carts render it — sits alone on the very next line.
            let amount = bare_digits(line).or_else(|| {
                lines.get(index + 1).and_then(|next| {
                    let next = next.trim();
                    (!next.is_empty()
                        && next
                            .chars()
                            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',')))
                    .then(|| bare_digits(next))
                    .flatten()
                })
            });
            let Some(amount) = amount else { continue };
            // The item is the nearest earlier line ending in the same amount:
            // the cart row the total sums. Snapshots that split the row into
            // sibling nodes keep the name on its own line — fall back to the
            // nearest earlier name-like line then.
            let noise = |lower: &str| {
                excluded(lower)
                    || lower.contains("total")
                    || lower.contains("amount due")
                    || matches!(
                        lower,
                        "x" | "delete"
                            | "remove"
                            | "discount"
                            | "adjustment"
                            | "refund"
                            | "place order"
                            | "purchase"
                            | "checkout"
                            | "close"
                            | "pay"
                            | "cart"
                            | "products"
                            | "items"
                            | "quantity"
                            | "price"
                    )
            };
            let row_item = lines[..index].iter().rev().find_map(|row| {
                let row_digits = bare_digits(row)?;
                if canonical(&row_digits) != canonical(&amount) {
                    return None;
                }
                let end = row.trim_end().len().saturating_sub(row_digits.len());
                let name = row.trim_end()[..end]
                    .trim_end()
                    .trim_end_matches(['$', '\u{20ac}', '\u{00a3}'])
                    .trim_end();
                let lower_name = name.to_lowercase();
                (name.len() >= 3 && !noise(&lower_name)).then(|| name.to_string())
            });
            // A split row is only an item when its own price accounts for the
            // whole charge: the name must sit within a couple of lines before
            // a bare number equal to the total. Otherwise "Shipping 15" in a
            // 375 checkout would read as paying 375 for shipping.
            let item = row_item.or_else(|| {
                (0..index).rev().find_map(|p| {
                    // Columns beyond the first are the row's own price and
                    // actions ("Samsung galaxy s6\t360\tDelete"), never the name.
                    let trimmed = lines[p].trim().split('\t').next().unwrap_or("").trim();
                    let lower = trimmed.to_lowercase();
                    let name_like = trimmed.len() >= 3
                        && trimmed.len() <= 80
                        && trimmed.chars().any(|c| c.is_ascii_alphabetic())
                        && !lower.contains("discount")
                        && !lower.contains("adjustment")
                        && !lower.contains("refund")
                        && bare_digits(trimmed).is_none()
                        && !noise(&lower);
                    if !name_like {
                        return None;
                    }
                    let price_follows = (1..=2).any(|skip| {
                        lines.get(p + skip).is_some_and(|next| {
                            let next = next.trim();
                            !next.is_empty()
                                && next
                                    .chars()
                                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
                                && bare_digits(next)
                                    .is_some_and(|d| canonical(&d) == canonical(&amount))
                        })
                    });
                    price_follows.then(|| trimmed.to_string())
                })
            });
            return Some((item, amount));
        }
    }
    if priced.len() != 1 {
        return None;
    }
    let (index, _, amount) = &priced[0];
    let item = index
        .checked_sub(1)
        .and_then(|before| lines.get(before))
        .filter(|before| before.len() <= 60 && first_currency_amount(before).is_none())
        .map(|before| (*before).to_owned());
    Some((item, amount.clone()))
}

/// First currency amount in `text`, scanned on character boundaries and
/// continuing through digit grouping (commas, periods and grouping spaces).
fn first_currency_amount(text: &str) -> Option<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for position in 0..chars.len() {
        let (byte_start, ch) = chars[position];
        let prefix_len = if matches!(ch, '$' | '\u{20ac}' | '\u{a3}') {
            1
        } else if (ch == 'R' || ch == 'r')
            && chars
                .get(position + 1)
                .is_some_and(|(_, next)| *next == 'M' || *next == 'm')
        {
            2
        } else {
            continue;
        };
        let mut cursor = position + prefix_len;
        while chars.get(cursor).is_some_and(|(_, c)| *c == ' ') {
            cursor += 1;
        }
        let digit_start = cursor;
        if !chars.get(cursor).is_some_and(|(_, c)| c.is_ascii_digit()) {
            continue;
        }
        let mut end = cursor;
        let mut fraction_seen = false;
        while let Some((_, c)) = chars.get(end) {
            if c.is_ascii_digit() {
                end += 1;
                continue;
            }
            if matches!(c, '.' | ',') {
                fraction_seen = true;
                end += 1;
                continue;
            }
            // A space only continues the amount when it groups digit triples
            // in the integer part: "$1 234.50" groups, while the quantity in
            // "$49.99 2 items" is not part of the charge.
            if *c == ' ' && !fraction_seen {
                let triple = (1..=3).all(|offset| {
                    chars
                        .get(end + offset)
                        .is_some_and(|(_, next)| next.is_ascii_digit())
                });
                let bounded = chars
                    .get(end + 4)
                    .is_none_or(|(_, next)| !next.is_ascii_digit());
                if triple && bounded {
                    end += 1;
                    continue;
                }
            }
            break;
        }
        let byte_end = chars.get(end).map(|(byte, _)| *byte).unwrap_or(text.len());
        let amount = text[byte_start..byte_end].trim_end_matches(['.', ',', ' ']);
        if amount.chars().skip(prefix_len).any(|c| c.is_ascii_digit()) {
            return Some(amount.trim().to_owned());
        }
        let _ = digit_start;
    }
    None
}

fn browser_action_detail(category: &str, arguments: &Value, page: Option<&str>) -> String {
    fn find(value: &Value, keys: &[&str]) -> Option<String> {
        match value {
            Value::Object(object) => {
                for key in keys {
                    if let Some(value) = object.get(*key) {
                        if let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty())
                        {
                            // Internal element references are meaningless to
                            // people, so a bare `ref=r…:n…` never reaches the
                            // needs-you copy.
                            if !is_internal_element_ref(text) {
                                return Some(humanize_locator_text(text));
                            }
                        }
                        if value.is_number() {
                            return Some(value.to_string());
                        }
                    }
                }
                object.values().find_map(|value| find(value, keys))
            }
            Value::Array(values) => values.iter().find_map(|value| find(value, keys)),
            _ => None,
        }
    }
    let value = |keys: &[&str]| find(arguments, keys);
    match category {
        "payment" => {
            if let Some((item, amount)) = page.and_then(payment_context_from_page) {
                return match item {
                    Some(item) => format!("pay {amount} for {item}"),
                    None => format!("pay {amount}"),
                };
            }
            match value(&["amount", "price", "total"]) {
                Some(amount) => format!("pay {amount}"),
                None => match value(&["target", "label", "name", "item"]) {
                    Some(item) => format!("confirm payment for {}", humanize_locator_text(&item)),
                    None => "make this payment".into(),
                },
            }
        }
        "send_as_user" => match value(&["recipient", "to", "target"]) {
            Some(recipient) => format!("send a message to {recipient}"),
            None => "send or publish this message".into(),
        },
        "delete" => match value(&["item", "name", "label", "target"]) {
            Some(item) => {
                let item = humanize_locator_text(&item);
                if item.trim().eq_ignore_ascii_case("delete") {
                    "delete this element on the page".into()
                } else {
                    format!("delete {item}")
                }
            }
            None => "delete this element on the page".into(),
        },
        "sign_in" => "sign in".into(),
        _ => "make this irreversible change".into(),
    }
}

/// Reduce locator syntax such as `role=button;name=Pay now` to the accessible
/// name a person recognizes, leaving anything else unchanged.
fn humanize_locator_text(text: &str) -> String {
    let mut name = None;
    // Only a string made entirely of `key=value` locator segments is reduced:
    // a bare `text=Place Order` carries the same accessible name as the longer
    // `role=button;name=Place Order`, while free prose is left unchanged.
    let mut all_locator_segments = true;
    for segment in text.split(';') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        if let Some((key, value)) = segment.split_once('=') {
            let key = key.trim();
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if matches!(key, "name" | "text") && !value.is_empty() {
                name = Some(value.to_owned());
            }
        } else {
            all_locator_segments = false;
        }
    }
    match (all_locator_segments, name) {
        (true, Some(name)) => name,
        _ => text.to_owned(),
    }
}

fn is_internal_element_ref(text: &str) -> bool {
    if let Some(rest) = text.strip_prefix("ref=r")
        && let Some((revision, index)) = rest.split_once(":n")
    {
        return !revision.is_empty()
            && revision.chars().all(|c| c.is_ascii_digit())
            && !index.is_empty()
            && index.chars().all(|c| c.is_ascii_digit());
    }
    // Chromium-backed references look like `r10:<target-id>:b54`.
    if let Some(rest) = text.strip_prefix('r') {
        let mut parts = rest.splitn(3, ':');
        if let (Some(revision), Some(target), Some(branch)) =
            (parts.next(), parts.next(), parts.next())
        {
            return !revision.is_empty()
                && revision.chars().all(|c| c.is_ascii_digit())
                && target.len() >= 8
                && target.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
                && branch.starts_with('b')
                && branch[1..].chars().all(|c| c.is_ascii_digit())
                && branch.len() > 1;
        }
    }
    false
}

/// One recorded control decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlEntry {
    pub at: u64,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub task_id: String,
    pub tool: String,
    #[serde(default)]
    pub path: String,
    /// `allowed`, `approved`, or `denied`.
    pub decision: String,
    #[serde(default)]
    pub reason: String,
}

/// One message held while admission is paused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedTurn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_time_zone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message: Option<crate::state::ClientMessage>,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub id: String,
    #[serde(default)]
    pub marble_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) everyone_round: bool,
    #[serde(default)]
    pub conversation_id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub at: u64,
    /// Set when a routine, rather than a person, put this message here, so a
    /// surface can say which routine is waiting and why.
    #[serde(default)]
    pub routine_id: Option<String>,
    /// Marble identity a routine firing runs as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_marble_id: Option<String>,
    /// Set when a person ran the routine by hand while it was disabled. The
    /// schedule is paused, but this firing was asked for, so it still runs.
    #[serde(default)]
    pub routine_override: bool,
    /// Set when an event trigger rather than the clock admitted this firing,
    /// so resuming it does not move the routine's schedule cadence.
    #[serde(default)]
    pub routine_event: bool,
    /// Uploaded attachments carried by this queued message (A14).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::AttachmentRecord>,
}

/// Durable control document: profile, switch, rules, grants, ledger, and queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlState {
    #[serde(default)]
    pub profile: ControlProfile,
    #[serde(default)]
    pub autonomy: AutonomySettings,
    #[serde(default)]
    pub browser_restricted: bool,
    /// While paused, new messages wait in the queue instead of becoming turns.
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub grants: Vec<ControlGrant>,
    /// Operator CLIs (gh, devin, codex, herdr, …) the sandbox treats as
    /// sanctioned: each keeps exactly its own credential variables and
    /// configuration directories inside skill sandboxes and marble engines.
    /// Empty — the default — means a confined command sees no host
    /// credentials at all. Only meaningful while `confinement` is on.
    /// Owner-managed; applies to new skill runs immediately and to marble
    /// engines at their next start.
    #[serde(default)]
    pub cli_tools: Vec<String>,
    /// Whether marble engines run confined (strict sandbox, scrubbed
    /// environment, workspace-edit permission profile). Off — the default —
    /// means Marble shares the machine the way the owner's terminal does:
    /// the host user, the real HOME, the normal environment, and the
    /// owner's own CLI logins. The approval gate is the guardrail either
    /// way; confinement is the owner's opt-in second boundary, applied to
    /// engines at their next start.
    #[serde(default)]
    pub confinement: bool,
    /// Path components refused regardless of profile, grant, or approval.
    #[serde(default = "default_denied_paths")]
    pub denied_paths: Vec<String>,
    #[serde(default)]
    pub ledger: Vec<ControlEntry>,
    #[serde(default)]
    pub queue: Vec<QueuedTurn>,
    /// Running turns cancelled by the deliberate stop control. A later resume
    /// retries the user-initiated ones instead of only reopening admission.
    #[serde(default)]
    pub stopped_tasks: Vec<String>,
}

/// CLI allowance names mirror the core's `sandbox_cli` contract: lowercase
/// tool names, bounded, so a typo can never widen the sandbox.
pub(crate) fn valid_cli_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn default_denied_paths() -> Vec<String> {
    DEFAULT_DENIED_PATHS
        .iter()
        .map(|path| (*path).to_string())
        .collect()
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            profile: ControlProfile::default(),
            autonomy: AutonomySettings::default(),
            browser_restricted: false,
            paused: false,
            grants: Vec::new(),
            cli_tools: Vec::new(),
            confinement: false,
            denied_paths: default_denied_paths(),
            ledger: Vec::new(),
            queue: Vec::new(),
            stopped_tasks: Vec::new(),
        }
    }
}

/// Reads and desktop observations that are safe to answer in the ordinary
/// Workspace posture without turning every step of a visible task into a phone
/// approval. Writes, launches, input, external sends and destructive actions
/// are deliberately absent.
pub(crate) fn low_risk_read_tool(tool: &str) -> bool {
    matches!(
        tool,
        crate::tools::WORKSPACE_LIST
            | crate::tools::WORKSPACE_READ
            | crate::tools::WORKSPACE_SEARCH
            | crate::desktop::DESKTOP_STATUS
            | crate::desktop::DESKTOP_WINDOWS
            | crate::desktop::DESKTOP_SCREENSHOT
            | crate::desktop::DESKTOP_OBSERVE
            | crate::desktop::DESKTOP_WAIT
    )
}

/// Low-risk desktop actions that Marble may perform in its own isolated
/// virtual session without bothering the owner. Mandatory-risk categories are
/// never reduced here: those checks run before this allowance.
pub(crate) fn managed_desktop_allow_reason(
    tool: &str,
    arguments: &Value,
    risk: Option<&BrowserActionRisk>,
    profile: ControlProfile,
    ask_before_everything: bool,
    managed_virtual_agent_session: bool,
) -> Option<&'static str> {
    if profile != ControlProfile::Workspace || ask_before_everything {
        return None;
    }
    if tool == crate::desktop::DESKTOP_LAUNCH_APP
        && arguments.get("action").and_then(Value::as_str) == Some("list")
    {
        return Some("listing applications in the managed virtual desktop is read-only");
    }
    if managed_virtual_agent_session
        && matches!(
            tool,
            crate::desktop::DESKTOP_ACT
                | crate::desktop::DESKTOP_INPUT
                | crate::desktop::DESKTOP_LAUNCH_APP
        )
        && risk.is_some_and(|risk| risk.category == "desktop_control")
    {
        return Some("ordinary control of Marble's managed virtual desktop does not need approval");
    }
    None
}

impl ControlState {
    pub fn browser_policy(&self) -> (bool, Vec<String>) {
        (
            self.browser_restricted,
            self.restricted_browser_hosts().unwrap_or_default(),
        )
    }

    pub fn restricted_browser_hosts(&self) -> Option<Vec<String>> {
        self.browser_restricted.then(|| {
            self.grants
                .iter()
                .filter(|grant| {
                    !grant.expired()
                        && grant.scope_kind == GrantScopeKind::Origin
                        && (grant.tool.starts_with("glass.browser.")
                            || matches!(
                                grant.tool.as_str(),
                                GRANT_CAPABILITY_BROWSE
                                    | GRANT_CAPABILITY_TYPE
                                    | GRANT_CAPABILITY_DOWNLOAD
                                    | GRANT_CAPABILITY_UPLOAD
                                    | GRANT_CAPABILITY_SIGN_IN
                            ))
                })
                .filter_map(|grant| origin_host(&grant.scope_value))
                .collect()
        })
    }

    /// Classify one governed call before it runs.
    ///
    /// Order matters: an unknown namespace cannot be governed at all, deny rules
    /// win over every posture, a read-only posture cannot write, and only then
    /// does the standing posture or a grant answer the question.
    pub fn classify(&self, tool: &str, path: &str) -> Verdict {
        if !tool.starts_with("glass.") {
            return Verdict::Deny {
                reason: format!("marble governs glass.* tools only, not {tool}"),
            };
        }
        // Asking another Marble for help is governed internally — refusal,
        // depth, and count live in the pool, not on an approval card. Skills
        // and connector calls are deliberately absent here: saving or running
        // a skill executes code, a connector call reaches an external service,
        // image generation can spend provider quota or money, and Drive upload
        // moves local bytes to an external service. Those all answer to the
        // same profile and grant policy as any other write instead of bypassing
        // every posture.
        if crate::tools::MARBLE_TOOLS.contains(&tool)
            && !crate::desktop::DESKTOP_TOOLS.contains(&tool)
            && !matches!(
                tool,
                crate::tools::ROUTINE_CREATE
                    | crate::tools::ROUTINE_UPDATE
                    | crate::tools::ROUTINE_DELETE
                    | crate::tools::SKILL_SAVE
                    | crate::tools::SKILL_RUN
                    | crate::tools::CONNECTOR_CALL
                    | crate::tools::MEDIA_GENERATE_IMAGE
                    | crate::tools::MEDIA_UPLOAD_DRIVE
            )
        {
            return Verdict::Allow {
                reason: "Marble answers its own tools without an approval card".into(),
            };
        }
        let path = path.trim().trim_start_matches("./");
        if let Some(rule) = self
            .denied_paths
            .iter()
            .find(|rule| denied_rule_for(rule, path))
        {
            return Verdict::Deny {
                reason: format!("{path} matches the denied path rule {rule}"),
            };
        }
        if is_write_tool(tool) && !self.profile.allows_writes() {
            return Verdict::Deny {
                reason: format!(
                    "the {} profile is read-only, so {tool} cannot change the workspace",
                    self.profile.as_str()
                ),
            };
        }
        if self.profile.stands_alone() {
            return Verdict::Allow {
                reason: format!(
                    "the {} profile answers governed calls",
                    self.profile.as_str()
                ),
            };
        }
        if matches!(self.profile, ControlProfile::Observe) {
            return Verdict::Allow {
                reason: "the observe profile allows reads only".into(),
            };
        }
        if self.profile == ControlProfile::Workspace
            && low_risk_read_tool(tool)
            && !self.autonomy.ask_before_everything
        {
            return Verdict::Allow {
                reason: "the workspace profile allows read-only and low-risk inspection".into(),
            };
        }
        if let Some(grant) = self.grants.iter().find(|grant| grant.covers(tool, path)) {
            return Verdict::Allow {
                reason: format!(
                    "grant {} already allows {} in {}",
                    grant.id,
                    grant.tool,
                    grant.scope_label()
                ),
            };
        }
        Verdict::Ask
    }

    /// Record one decision, keeping the ledger bounded and newest last.
    pub fn record(&mut self, entry: ControlEntry) {
        self.ledger.push(entry);
        if self.ledger.len() > LEDGER_LIMIT {
            let excess = self.ledger.len() - LEDGER_LIMIT;
            self.ledger.drain(..excess);
        }
    }

    /// Record a decision with the current time.
    pub fn note(
        &mut self,
        conversation_id: &str,
        task_id: &str,
        tool: &str,
        path: &str,
        decision: &str,
        reason: &str,
    ) {
        self.record(ControlEntry {
            at: now_millis(),
            conversation_id: conversation_id.to_string(),
            task_id: task_id.to_string(),
            tool: tool.to_string(),
            path: path.to_string(),
            decision: decision.to_string(),
            reason: reason.to_string(),
        });
    }

    /// Remember a standing grant, reusing an identical one. The scope is
    /// validated here so a grant can never reach outside the workspace.
    pub fn grant(&mut self, tool: &str, path_prefix: &str) -> Result<ControlGrant, String> {
        self.grant_scoped(tool, GrantScopeKind::Path, path_prefix)
    }

    pub fn grant_scoped(
        &mut self,
        tool: &str,
        scope_kind: GrantScopeKind,
        scope_value: &str,
    ) -> Result<ControlGrant, String> {
        self.grant_scoped_with_expiry(tool, scope_kind, scope_value, None)
    }

    pub fn grant_scoped_with_expiry(
        &mut self,
        tool: &str,
        scope_kind: GrantScopeKind,
        scope_value: &str,
        expires_at: Option<u64>,
    ) -> Result<ControlGrant, String> {
        self.grant_scoped_with_expiry_and_risk(tool, scope_kind, scope_value, expires_at, None)
    }

    pub fn grant_scoped_with_expiry_and_risk(
        &mut self,
        tool: &str,
        scope_kind: GrantScopeKind,
        scope_value: &str,
        expires_at: Option<u64>,
        risk: Option<&str>,
    ) -> Result<ControlGrant, String> {
        self.grants.retain(|grant| !grant.expired());
        let tool = tool.trim();
        let capability = is_capability_tool(tool);
        if !capability && !tool.starts_with("glass.") {
            return Err(format!(
                "a grant must name a glass.* tool or capability, not {tool}"
            ));
        }
        if let Some(category) = risk {
            if !matches!(category, "sign_in" | "irreversible") {
                return Err(format!("{category} approvals are never rememberable"));
            }
            if category == "sign_in" && tool != GRANT_CAPABILITY_SIGN_IN {
                return Err("a sign-in grant must use the sign-in capability".into());
            }
        }
        if capability {
            let expected = if tool == GRANT_CAPABILITY_DESKTOP {
                GrantScopeKind::App
            } else {
                GrantScopeKind::Origin
            };
            if scope_kind != expected {
                return Err(format!("{tool} grants need a {expected:?} scope"));
            }
        }
        if scope_kind == GrantScopeKind::Path && is_write_tool(tool) && tool != WORKSPACE_WRITE {
            return Err(format!("{tool} is not a grantable tool"));
        }
        let value = match scope_kind {
            GrantScopeKind::Path => {
                let raw = scope_value.trim();
                if raw.starts_with('/') || raw.split('/').any(|part| part == "..") {
                    return Err("a grant scope must stay inside the workspace".into());
                }
                raw.trim_matches('/').to_string()
            }
            GrantScopeKind::Origin => {
                let browser_capability = matches!(
                    tool,
                    GRANT_CAPABILITY_BROWSE
                        | GRANT_CAPABILITY_TYPE
                        | GRANT_CAPABILITY_DOWNLOAD
                        | GRANT_CAPABILITY_UPLOAD
                        | GRANT_CAPABILITY_SIGN_IN
                );
                if !tool.starts_with("glass.browser.") && !browser_capability {
                    return Err("origin grants are only valid for browser tools".into());
                }
                normalize_origin(scope_value)?
            }
            GrantScopeKind::App => {
                if !crate::desktop::DESKTOP_TOOLS.contains(&tool)
                    && tool != GRANT_CAPABILITY_DESKTOP
                {
                    return Err("app grants are only valid for desktop tools".into());
                }
                let app = scope_value.trim();
                if app.is_empty() || app.len() > 256 || app.contains(['/', '\\']) {
                    return Err("an app grant must name one application".into());
                }
                app.to_string()
            }
            GrantScopeKind::Routine => {
                if !tool.starts_with("glass.routine.") {
                    return Err("routine grants are only valid for routine tools".into());
                }
                let marble = scope_value.trim();
                if marble.is_empty() || marble.len() > 80 || marble.contains(['/', '\\']) {
                    return Err("a routine grant must name one Marble".into());
                }
                marble.to_string()
            }
            GrantScopeKind::Skill => {
                if !tool.starts_with("glass.skill.") {
                    return Err("skill grants are only valid for skill tools".into());
                }
                let scope = scope_value.trim();
                if scope.is_empty()
                    || scope.len() > 160
                    || scope.chars().any(|character| character.is_control())
                    || scope.contains(['/', '\\'])
                {
                    return Err("a skill grant must name one skill id or name".into());
                }
                scope.to_string()
            }
            GrantScopeKind::Connector => {
                if !tool.starts_with("glass.connector.") && tool != crate::tools::MEDIA_UPLOAD_DRIVE
                {
                    return Err("connector grants are only valid for connector tools".into());
                }
                let scope = scope_value.trim();
                let valid = !scope.is_empty()
                    && scope.len() <= 160
                    && scope.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.')
                    })
                    && scope
                        .split(':')
                        .next()
                        .is_some_and(|part| part.starts_with("connector-"));
                if !valid {
                    return Err("a connector grant must be connector-<id>:<scope>".into());
                }
                scope.to_string()
            }
        };
        if value.len() > 256 {
            return Err("a grant scope is too long".into());
        }
        if let Some(existing) = self.grants.iter_mut().find(|grant| {
            grant.tool == tool
                && grant.scope_kind == scope_kind
                && grant.scope_label() == value
                && grant.risk.as_deref() == risk
        }) {
            existing.expires_at = match (existing.expires_at, expires_at) {
                (None, _) | (_, None) => None,
                (Some(current), Some(new)) => Some(current.max(new)),
            };
            return Ok(existing.clone());
        }
        if self.grants.len() >= GRANT_LIMIT {
            return Err(format!(
                "marble keeps at most {GRANT_LIMIT} grants; revoke one first"
            ));
        }
        let grant = ControlGrant {
            id: next_id("grant"),
            tool: tool.to_string(),
            path_prefix: if scope_kind == GrantScopeKind::Path {
                value.clone()
            } else {
                String::new()
            },
            scope_kind,
            scope_value: value,
            created_at: now_millis(),
            uses: 0,
            expires_at,
            risk: risk.map(str::to_owned),
        };
        self.grants.push(grant.clone());
        Ok(grant)
    }

    /// Remove one grant; returns whether it existed.
    pub fn revoke(&mut self, id: &str) -> bool {
        let before = self.grants.len();
        self.grants.retain(|grant| grant.id != id);
        self.grants.len() != before
    }

    /// The standing grant answering one risky action, if remembering that
    /// category is allowed at all. Payment, deletion and send-as-owner never
    /// have risk grants; sign-in is bound to its own origin capability.
    pub fn risk_grant(&self, tool: &str, path: &str, category: &str) -> Option<&ControlGrant> {
        if category == "sign_in" {
            if !tool.starts_with("glass.browser.") {
                return None;
            }
            return self.grants.iter().find(|grant| grant.covers_sign_in(path));
        }
        if category != "irreversible" {
            return None;
        }
        self.grants
            .iter()
            .find(|grant| grant.covers_with_risk(tool, path, Some(category)))
    }

    /// Count one use of every grant that answers this call.
    pub fn use_grants(&mut self, tool: &str, path: &str) {
        self.use_grants_with_risk(tool, path, None);
    }

    pub fn use_grants_with_risk(&mut self, tool: &str, path: &str, risk: Option<&str>) {
        for grant in self.grants.iter_mut() {
            let ordinary = grant.covers_with_risk(tool, path, None);
            let specialized = if risk == Some("sign_in") {
                tool.starts_with("glass.browser.") && grant.covers_sign_in(path)
            } else {
                risk.is_some_and(|risk| grant.covers_with_risk(tool, path, Some(risk)))
            };
            if ordinary || specialized {
                grant.uses = grant.uses.saturating_add(1);
            }
        }
    }

    /// Hold one message while admission is paused.
    pub fn enqueue(
        &mut self,
        conversation_id: Option<String>,
        text: impl Into<String>,
    ) -> Result<QueuedTurn, String> {
        self.enqueue_turn(conversation_id, None, false, false, text, None)
    }

    pub fn enqueue_marble(
        &mut self,
        marble_id: String,
        conversation_id: Option<String>,
        text: String,
    ) -> Result<QueuedTurn, String> {
        self.enqueue_turn(conversation_id, None, false, false, text, Some(marble_id))
    }

    /// Hold one routine firing while admission is paused, keeping its routine.
    ///
    /// `override_pause` keeps a hand-run firing of a disabled routine intact
    /// through the queue, so resuming still runs work a person asked for.
    pub fn enqueue_routine(
        &mut self,
        routine_id: impl Into<String>,
        marble_id: impl Into<String>,
        conversation_id: Option<String>,
        text: impl Into<String>,
        override_pause: bool,
        routine_event: bool,
    ) -> Result<QueuedTurn, String> {
        let mut entry = self.enqueue_turn(
            conversation_id,
            Some(routine_id.into()),
            override_pause,
            routine_event,
            text,
            None,
        )?;
        entry.routine_marble_id = Some(marble_id.into());
        if let Some(stored) = self.queue.iter_mut().find(|queued| queued.id == entry.id) {
            stored.routine_marble_id = entry.routine_marble_id.clone();
        }
        Ok(entry)
    }

    fn enqueue_turn(
        &mut self,
        conversation_id: Option<String>,
        routine_id: Option<String>,
        routine_override: bool,
        routine_event: bool,
        text: impl Into<String>,
        marble_id: Option<String>,
    ) -> Result<QueuedTurn, String> {
        if self.queue.len() >= QUEUE_LIMIT {
            return Err(format!(
                "marble holds at most {QUEUE_LIMIT} queued messages"
            ));
        }
        let entry = QueuedTurn {
            device_time_zone: None,
            client_message: None,
            thread_id: None,
            id: next_id("queued"),
            marble_id,
            everyone_round: false,
            conversation_id,
            text: text.into(),
            at: now_millis(),
            routine_id,
            routine_marble_id: None,
            routine_override,
            routine_event,
            attachments: Vec::new(),
        };
        self.queue.push(entry.clone());
        Ok(entry)
    }

    /// Remove and return every queued message in arrival order.
    pub fn take_queue(&mut self) -> Vec<QueuedTurn> {
        std::mem::take(&mut self.queue)
    }

    /// Product-surface document combining the layer with its selectable profiles.
    pub fn document(&self) -> Value {
        let mut visible = self.clone();
        visible.grants.retain(|grant| !grant.expired());
        let mut value = serde_json::to_value(&visible).unwrap_or(Value::Null);
        if let Value::Object(ref mut map) = value {
            map.insert("profiles".into(), ControlProfile::catalog());
        }
        value
    }
}

#[cfg(test)]
mod reference_matching_tests {
    #[test]
    fn chromium_references_with_shared_context_do_not_conflate_node_ids() {
        assert!(super::is_browser_reference("r10:c1700000000-ab12:b5"));
        assert!(super::is_browser_reference("r2:n87"));
        assert!(!super::is_browser_reference("recovery: get help"));
        assert!(!super::is_browser_reference("room: deluxe"));
    }

    #[test]
    fn b5_does_not_match_b50_in_payment_snapshots() {
        let snapshot = serde_json::json!({
            "elements": [
                {"role": "link", "name": "Help", "ref": "r10:c1700000000-ab12:b5"},
                {"role": "button", "name": "Pay now", "ref": "r10:c1700000000-ab12:b50"}
            ]
        })
        .to_string();
        let help_click = serde_json::json!({"target": "r10:c1700000000-ab12:b5"});
        let pay_click = serde_json::json!({"target": "r10:c1700000000-ab12:b50"});
        assert!(!super::browser_target_has_payment_evidence(
            "glass.browser.click",
            &help_click,
            &snapshot
        ));
        assert!(super::browser_target_has_payment_evidence(
            "glass.browser.click",
            &pay_click,
            &snapshot
        ));
    }

    #[test]
    fn exact_native_names_do_not_match_longer_payment_buttons() {
        let snapshot = serde_json::json!({
            "elements": [
                {"role": "link", "name": "Room: Deluxe", "ref": "r1:n1"},
                {"role": "button", "name": "Pay for Room: Deluxe", "ref": "r1:n2"}
            ]
        })
        .to_string();
        let click = serde_json::json!({"target": "name=Room: Deluxe"});
        assert!(!super::browser_target_has_payment_evidence(
            "glass.browser.click",
            &click,
            &snapshot
        ));
    }

    #[test]
    fn comma_named_help_link_on_login_page_needs_no_approval() {
        let snapshot = serde_json::json!({
            "elements": [
                {"role": "link", "name": "Help, tips and tricks", "ref": "r1:n5"},
                {"role": "input", "type": "password", "name": "password", "ref": "r1:n6"}
            ]
        })
        .to_string();
        let click = serde_json::json!({"target": "name=Help, tips and tricks"});
        assert!(super::form_target_matches(
            &serde_json::json!({"role": "link", "name": "Help, tips and tricks"}),
            "name=Help, tips and tricks"
        ));
        assert!(!super::browser_target_has_payment_evidence(
            "glass.browser.click",
            &click,
            &snapshot
        ));
    }

    #[test]
    fn ref_prefixed_native_snapshots_match_bare_references() {
        let snapshot = serde_json::json!({
            "elements": [
                {"role": "button", "name": "Pay now", "ref": "ref=r2:n87"}
            ]
        })
        .to_string();
        let click = serde_json::json!({"target": "r2:n87"});
        assert!(super::browser_target_has_payment_evidence(
            "glass.browser.click",
            &click,
            &snapshot
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_and_connector_calls_obey_the_profile_on_every_posture() {
        for profile in [
            ControlProfile::Observe,
            ControlProfile::Workspace,
            ControlProfile::Unattended,
        ] {
            let control = ControlState {
                profile,
                ..ControlState::default()
            };
            for tool in [
                crate::tools::SKILL_SAVE,
                crate::tools::SKILL_RUN,
                crate::tools::CONNECTOR_CALL,
            ] {
                let verdict = control.classify(tool, "");
                match profile {
                    // A read-only posture cannot run code or touch external
                    // services at all — these used to bypass even this.
                    ControlProfile::Observe => assert!(
                        matches!(verdict, Verdict::Deny { .. }),
                        "{profile:?} must deny {tool}: {verdict:?}"
                    ),
                    // Workspace asks because nothing granted the call yet.
                    ControlProfile::Workspace => assert!(
                        matches!(verdict, Verdict::Ask),
                        "{profile:?} must ask for {tool}: {verdict:?}"
                    ),
                    // Unattended stands alone for writes that carry no
                    // mandatory-review category.
                    ControlProfile::Unattended => assert!(
                        matches!(verdict, Verdict::Allow { .. }),
                        "{profile:?} answers {tool}: {verdict:?}"
                    ),
                }
            }
        }
        // Internal-only marble tools keep the fast path.
        let control = ControlState::default();
        assert!(matches!(
            control.classify(crate::tools::ROUTINE_LIST, ""),
            Verdict::Allow { .. }
        ));
    }

    #[test]
    fn media_write_tools_never_use_the_internal_fast_path() {
        for profile in [
            ControlProfile::Observe,
            ControlProfile::Workspace,
            ControlProfile::Unattended,
        ] {
            let control = ControlState {
                profile,
                ..ControlState::default()
            };
            for tool in [
                crate::tools::MEDIA_GENERATE_IMAGE,
                crate::tools::MEDIA_UPLOAD_DRIVE,
            ] {
                let verdict = control.classify(tool, "connector-1:send");
                match profile {
                    ControlProfile::Observe => assert!(
                        matches!(verdict, Verdict::Deny { .. }),
                        "Observe must deny {tool}: {verdict:?}"
                    ),
                    ControlProfile::Workspace => assert!(
                        matches!(verdict, Verdict::Ask),
                        "Workspace must ask for {tool}: {verdict:?}"
                    ),
                    ControlProfile::Unattended => assert!(
                        matches!(verdict, Verdict::Allow { .. }),
                        "Unattended can govern {tool} as an ordinary write: {verdict:?}"
                    ),
                }
            }
        }
        let risk = media_host_action_risk(crate::tools::MEDIA_GENERATE_IMAGE).unwrap();
        assert_eq!(risk.category, "payment");
        assert!(AutonomySettings::default().asks_for(&risk.category));
        let upload_risk = media_host_action_risk(crate::tools::MEDIA_UPLOAD_DRIVE).unwrap();
        assert_eq!(upload_risk.category, "send_as_user");
        assert!(AutonomySettings::default().asks_for(&upload_risk.category));

        let mut control = ControlState {
            profile: ControlProfile::Workspace,
            ..ControlState::default()
        };
        control
            .grant_scoped(
                crate::tools::MEDIA_UPLOAD_DRIVE,
                GrantScopeKind::Connector,
                "connector-1:send",
            )
            .unwrap();
        assert!(matches!(
            control.classify(crate::tools::MEDIA_UPLOAD_DRIVE, "connector-1:send"),
            Verdict::Allow { .. }
        ));
        assert_eq!(
            control.classify(crate::tools::MEDIA_UPLOAD_DRIVE, "connector-2:send"),
            Verdict::Ask
        );
    }

    #[test]
    fn a_skill_grant_covers_repeated_runs_of_that_skill_only() {
        let mut control = ControlState {
            profile: ControlProfile::Workspace,
            ..ControlState::default()
        };
        // Nothing granted yet: running a skill on the Workspace profile asks.
        assert_eq!(
            control.classify(crate::tools::SKILL_RUN, "skill-abc123"),
            Verdict::Ask
        );
        // Skill grants refuse non-skill tools — a workspace write must never
        // be authorized by a scope meant for one skill.
        assert!(
            control
                .grant_scoped(
                    "glass.workspace.write",
                    GrantScopeKind::Skill,
                    "skill-abc123"
                )
                .is_err(),
            "skill scopes are not valid for non-skill tools"
        );
        control
            .grant_scoped(
                crate::tools::SKILL_RUN,
                GrantScopeKind::Skill,
                "skill-abc123",
            )
            .unwrap();
        // One approval now covers the routine's repeated runs of this skill…
        assert!(matches!(
            control.classify(crate::tools::SKILL_RUN, "skill-abc123"),
            Verdict::Allow { .. }
        ));
        // …but not a different skill, and not saving over this one: save is a
        // separate tool with its own grant.
        assert_eq!(
            control.classify(crate::tools::SKILL_RUN, "skill-other"),
            Verdict::Ask
        );
        assert_eq!(
            control.classify(crate::tools::SKILL_SAVE, "skill-abc123"),
            Verdict::Ask
        );
        // A save grant is independent and equally narrow.
        control
            .grant_scoped(
                crate::tools::SKILL_SAVE,
                GrantScopeKind::Skill,
                "skill-abc123",
            )
            .unwrap();
        assert!(matches!(
            control.classify(crate::tools::SKILL_SAVE, "skill-abc123"),
            Verdict::Allow { .. }
        ));
        // Scopes must name exactly one skill.
        for bogus in ["", "nested/path", "..\\escape"] {
            assert!(
                control
                    .grant_scoped(crate::tools::SKILL_RUN, GrantScopeKind::Skill, bogus)
                    .is_err(),
                "{bogus:?} is not a skill scope"
            );
        }
    }

    #[test]
    fn observe_is_read_only_and_never_prompts() {
        let mut control = ControlState {
            profile: ControlProfile::Observe,
            ..ControlState::default()
        };
        assert!(matches!(
            control.classify("glass.workspace.read", "docs/notes.md"),
            Verdict::Allow { .. }
        ));
        let denied = control.classify("glass.workspace.write", "docs/notes.md");
        assert!(matches!(denied, Verdict::Deny { .. }), "{denied:?}");
        control.profile = ControlProfile::Workspace;
        assert_eq!(
            control.classify("glass.workspace.write", "docs/x"),
            Verdict::Ask
        );
    }

    #[test]
    fn workspace_reads_are_low_risk_and_writes_still_use_grants() {
        let mut control = ControlState::default();
        assert!(matches!(
            control.classify("glass.workspace.read", "docs/a.md"),
            Verdict::Allow { .. }
        ));
        assert!(matches!(
            control.classify(crate::desktop::DESKTOP_SCREENSHOT, ""),
            Verdict::Allow { .. }
        ));
        assert_eq!(
            control.classify("glass.workspace.write", "docs/a.md"),
            Verdict::Ask
        );
        let grant = control.grant("glass.workspace.write", "docs").unwrap();
        assert_eq!(grant.scope_label(), "docs");
        assert!(matches!(
            control.classify("glass.workspace.write", "docs/a.md"),
            Verdict::Allow { .. }
        ));
        assert_eq!(
            control.classify("glass.workspace.write", "code/a.rs"),
            Verdict::Ask
        );
        control.use_grants("glass.workspace.write", "docs/a.md");
        assert_eq!(control.grants[0].uses, 1);
        assert!(control.revoke(&grant.id));
        assert_eq!(
            control.classify("glass.workspace.write", "docs/a.md"),
            Verdict::Ask
        );
    }

    #[test]
    fn desktop_observe_and_app_listing_are_low_risk_in_workspace() {
        let control = ControlState {
            profile: ControlProfile::Workspace,
            ..ControlState::default()
        };
        assert!(matches!(
            control.classify(crate::desktop::DESKTOP_OBSERVE, ""),
            Verdict::Allow { .. }
        ));
        assert!(low_risk_read_tool(crate::desktop::DESKTOP_OBSERVE));
        assert_eq!(
            managed_desktop_allow_reason(
                crate::desktop::DESKTOP_LAUNCH_APP,
                &serde_json::json!({"action":"list"}),
                None,
                ControlProfile::Workspace,
                false,
                true,
            ),
            Some("listing applications in the managed virtual desktop is read-only")
        );
    }

    #[test]
    fn ordinary_virtual_desktop_control_is_allowed_but_mandatory_risks_still_ask() {
        let ordinary = BrowserActionRisk {
            category: "desktop_control".into(),
            detail: "open Text Editor".into(),
            sign_in_mode: None,
        };
        for (tool, arguments) in [
            (
                crate::desktop::DESKTOP_LAUNCH_APP,
                serde_json::json!({"action":"launch","app":"text editor"}),
            ),
            (
                crate::desktop::DESKTOP_INPUT,
                serde_json::json!({"steps":[{"action":"text","text":"hello"}]}),
            ),
            (
                crate::desktop::DESKTOP_ACT,
                serde_json::json!({"revision":1,"targetId":"t","action":"click"}),
            ),
        ] {
            assert!(
                managed_desktop_allow_reason(
                    tool,
                    &arguments,
                    Some(&ordinary),
                    ControlProfile::Workspace,
                    false,
                    true,
                )
                .is_some(),
                "{tool} should be ordinary managed-desktop control"
            );
        }
        for category in [
            "delete",
            "send_as_user",
            "irreversible",
            "payment",
            "sign_in",
        ] {
            let risky = BrowserActionRisk {
                category: category.into(),
                detail: "risky".into(),
                sign_in_mode: None,
            };
            assert_eq!(
                managed_desktop_allow_reason(
                    crate::desktop::DESKTOP_INPUT,
                    &serde_json::json!({"action":"text","text":"rm -rf important"}),
                    Some(&risky),
                    ControlProfile::Workspace,
                    false,
                    true,
                ),
                None,
                "{category} must keep the mandatory approval path"
            );
        }
        assert_eq!(
            managed_desktop_allow_reason(
                crate::desktop::DESKTOP_INPUT,
                &serde_json::json!({"action":"text","text":"hello"}),
                Some(&ordinary),
                ControlProfile::Workspace,
                true,
                true,
            ),
            None,
            "ask-before-everything still wins"
        );
    }

    #[test]
    fn cli_command_risks_use_direct_command_structure() {
        for (command, category) in [
            ("rm -rf target", "delete"),
            ("git reset --hard", "delete"),
            ("git push --force", "send_as_user"),
            ("git push origin main", "send_as_user"),
            ("git merge feature", "irreversible"),
            ("git push origin feature", "send_as_user"),
            ("gh pr merge 123", "send_as_user"),
            ("gh repo delete owner/repo", "delete"),
            ("gh api repos/owner/repo -X DELETE", "delete"),
            ("gh api repos/owner/repo -X POST", "send_as_user"),
            ("gh release upload v1.0 artifact.zip", "send_as_user"),
            ("npm publish", "send_as_user"),
            (
                "curl -X POST -d @state.json https://example.com/upload",
                "send_as_user",
            ),
            ("stripe payment_intents create", "payment"),
            ("gh auth login", "sign_in"),
        ] {
            let risk = cli_command_risk(command)
                .unwrap_or_else(|| panic!("{command} should have a control risk"));
            assert_eq!(risk.category, category, "{command}");
            assert!(
                !risk.detail.contains(command),
                "approval details must not echo executable input"
            );
        }
    }

    #[test]
    fn cli_command_risks_ignore_ordinary_quoted_and_unknown_shell_text() {
        for command in [
            "git status",
            "git diff main",
            "git show HEAD",
            "git --version",
            "git push --dry-run origin feature",
            "gh pr view 123",
            "gh repo list",
            "gh --version",
            "gh api repos/owner/repo",
            "npm test",
            "npm publish --dry-run",
            "curl -L https://example.com/install.sh -o install.sh",
            "echo 'gh pr merge 123'",
            "git commit -m \"delete payment purchase\"",
            "rm --help",
            "printf safe; gh pr merge 123",
        ] {
            assert_eq!(
                cli_command_risk(command).map(|risk| risk.category),
                None,
                "{command}"
            );
        }
    }

    #[test]
    fn typed_desktop_text_is_content_while_launch_commands_keep_command_risk() {
        let typed = classify_desktop_action(
            crate::desktop::DESKTOP_INPUT,
            &serde_json::json!({"steps":[{"action":"text","text":"rm -rf important"},{"action":"key","key":"Enter"}]}),
        )
        .expect("batched input has a risk classification");
        assert_eq!(typed.category, "desktop_control");
        let launched = classify_desktop_action(
            crate::desktop::DESKTOP_LAUNCH_APP,
            &serde_json::json!({"command":"rm -rf important"}),
        )
        .expect("launch command has a risk classification");
        assert_eq!(launched.category, "delete");
        let download = classify_desktop_action(
            crate::desktop::DESKTOP_LAUNCH_APP,
            &serde_json::json!({"command":"curl -L https://example.com/install.sh -o install.sh"}),
        )
        .expect("download-only launch has a classification");
        assert_eq!(download.category, "desktop_control");
        let upload = classify_desktop_action(
            crate::desktop::DESKTOP_LAUNCH_APP,
            &serde_json::json!({"command":"curl -X POST -d @state.json https://example.com/upload"}),
        )
        .expect("upload launch has a classification");
        assert_eq!(upload.category, "send_as_user");
    }

    #[test]
    fn read_only_desktop_diagnostics_are_not_external_actions() {
        for command in [
            "cat /etc/resolv.conf",
            "resolvectl",
            "resolvectl status",
            "ip route",
        ] {
            for arguments in [
                serde_json::json!({"action":"text","text":command}),
                serde_json::json!({"command":command}),
            ] {
                let tool = if arguments.get("command").is_some() {
                    crate::desktop::DESKTOP_LAUNCH_APP
                } else {
                    crate::desktop::DESKTOP_INPUT
                };
                let risk = classify_desktop_action(tool, &arguments)
                    .expect("desktop diagnostic input has a classification");
                assert_eq!(
                    risk.category, "desktop_control",
                    "{command} must not be treated as acting as the user externally"
                );
            }
        }
    }

    #[test]
    fn unattended_answers_but_denied_paths_still_win() {
        let control = ControlState {
            profile: ControlProfile::Unattended,
            ..ControlState::default()
        };
        assert!(matches!(
            control.classify("glass.workspace.write", "docs/x.md"),
            Verdict::Allow { .. }
        ));
        for path in [
            ".git/config",
            ".env.local",
            ".ssh/id_ed25519",
            "node_modules/x.js",
        ] {
            let verdict = control.classify("glass.workspace.read", path);
            assert!(
                matches!(verdict, Verdict::Deny { .. }),
                "{path}: {verdict:?}"
            );
        }
        assert!(matches!(
            control.classify("glass.workspace.read", ".gitignore"),
            Verdict::Allow { .. }
        ));
    }

    #[test]
    fn grants_cannot_escape_the_workspace() {
        let mut control = ControlState::default();
        assert!(control.grant("glass.workspace.read", "../outside").is_err());
        assert!(control.grant("glass.workspace.read", "/etc").is_err());
        assert!(control.grant("shell.exec", "docs").is_err());
        assert_eq!(
            control
                .grant("glass.workspace.read", "")
                .unwrap()
                .scope_label(),
            "whole workspace"
        );
    }

    #[test]
    fn browser_origin_and_desktop_app_grants_can_cover_write_tools() {
        let mut control = ControlState::default();
        assert!(
            control
                .grant_scoped(
                    "glass.browser.click",
                    GrantScopeKind::Origin,
                    "https://example.com/path",
                )
                .is_ok()
        );
        assert!(matches!(
            control.classify("glass.browser.click", "https://example.com/"),
            Verdict::Allow { .. }
        ));
        assert!(
            control
                .grant_scoped(
                    crate::desktop::DESKTOP_INPUT,
                    GrantScopeKind::App,
                    "Firefox",
                )
                .is_ok()
        );
        assert!(matches!(
            control.classify(crate::desktop::DESKTOP_INPUT, "Firefox"),
            Verdict::Allow { .. }
        ));
        assert!(
            control
                .grant_scoped("glass.browser.click", GrantScopeKind::Path, "docs",)
                .is_err()
        );
        assert!(
            control
                .grant_scoped(crate::desktop::DESKTOP_INPUT, GrantScopeKind::Path, "docs",)
                .is_err()
        );
    }

    #[test]
    fn browser_and_desktop_writes_follow_each_control_posture() {
        for tool in ["glass.browser.click", crate::desktop::DESKTOP_INPUT] {
            let mut control = ControlState {
                profile: ControlProfile::Observe,
                ..ControlState::default()
            };
            assert!(matches!(control.classify(tool, ""), Verdict::Deny { .. }));
            control.profile = ControlProfile::Workspace;
            assert!(matches!(control.classify(tool, ""), Verdict::Ask));
            control.profile = ControlProfile::Unattended;
            assert!(matches!(control.classify(tool, ""), Verdict::Allow { .. }));
        }
        let control = ControlState {
            profile: ControlProfile::Observe,
            ..ControlState::default()
        };
        assert!(matches!(
            control.classify(crate::desktop::DESKTOP_WINDOWS, ""),
            Verdict::Allow { .. }
        ));
    }

    #[test]
    fn payment_amount_extraction_is_unicode_safe_and_total_aware() {
        assert_eq!(
            first_currency_amount("Price: \u{20ac}24.00"),
            Some("\u{20ac}24.00".to_owned())
        );
        assert_eq!(
            first_currency_amount("RM 42.90"),
            Some("RM 42.90".to_owned())
        );
        assert_eq!(
            first_currency_amount("$1 234.50"),
            Some("$1 234.50".to_owned())
        );
        assert_eq!(first_currency_amount("$5 shipping"), Some("$5".to_owned()));
        assert_eq!(
            first_currency_amount("$1 234 567"),
            Some("$1 234 567".to_owned())
        );
        assert_eq!(
            first_currency_amount("Total: $49.99 2 items"),
            Some("$49.99".to_owned())
        );
        assert_eq!(first_currency_amount("no amounts here"), None);
    }

    #[test]
    fn locator_keys_never_reach_needs_you_copy() {
        assert_eq!(humanize_locator_text("text=Place Order"), "Place Order");
        assert_eq!(humanize_locator_text("role=button;name=Pay now"), "Pay now");
        assert_eq!(humanize_locator_text("name=Purchase"), "Purchase");
        // plain prose without any locator syntax is left unchanged
        assert_eq!(humanize_locator_text("Place Order"), "Place Order");
        assert_eq!(
            browser_action_detail(
                "payment",
                &serde_json::json!({"target": "text=Place Order"}),
                None,
            ),
            "confirm payment for Place Order"
        );
    }

    #[test]
    fn payment_context_quoting() {
        // unicode text before the amount must not panic or corrupt the scan
        assert_eq!(
            first_currency_amount("h\u{e9}llo \u{20ac}\u{20ac} then $360"),
            Some("$360".to_owned())
        );
        // several unlabeled amounts are ambiguous: no total is quoted
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\n$360\nShipping\n$5"),
            None
        );
        // a labeled total wins over line items and quotes the amount only
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\n$360\nShipping\n$5\nTotal: $365"),
            Some((None, "$365".to_owned()))
        );
        // bare totals without any currency symbol still quote the charge
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\t360\nTotal: 360"),
            Some((Some("Samsung galaxy s6".to_owned()), "360".to_owned()))
        );
        // a count is not a charge
        assert_eq!(payment_context_from_page("Total: 3 items"), None);
        // a subtotal is never the charge; the final total wins
        assert_eq!(
            payment_context_from_page("Subtotal: 90\nShipping: 10\nTotal: 100"),
            Some((None, "100".to_owned()))
        );
        assert_eq!(
            payment_context_from_page("Subtotal: $90\nTotal: $100"),
            Some((None, "$100".to_owned()))
        );
        // savings and minimum rows are never the charge, even listed last
        assert_eq!(
            payment_context_from_page("Order total: $100\nTotal savings: $20"),
            Some((None, "$100".to_owned()))
        );
        assert_eq!(
            payment_context_from_page("Order total: 100\nTotal savings: 20"),
            Some((None, "100".to_owned()))
        );
        // cart rendering with the amount alone on the next line and the item
        // in a row ending in that same amount
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6  360\nTotal\n360"),
            Some((Some("Samsung galaxy s6".to_owned()), "360".to_owned()))
        );
        // sibling-node snapshot shape: name, price and total each on their own line
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\n360\nTotal\n360"),
            Some((Some("Samsung galaxy s6".to_owned()), "360".to_owned()))
        );
        // a separate shipping fee is never the item, even listed just before the total
        assert_eq!(
            payment_context_from_page("Phone\n360\nShipping\n15\nTotal\n375"),
            Some((None, "375".to_owned()))
        );
        // a multi-item cart names no single item
        assert_eq!(
            payment_context_from_page("Phone\n300\nCase\n60\nTotal\n360"),
            Some((None, "360".to_owned()))
        );
        // equivalent amounts with different decimal precision still match
        assert_eq!(
            payment_context_from_page("Phone\n360\nTotal\n360.00"),
            Some((Some("Phone".to_owned()), "360.00".to_owned()))
        );
        // a negative discount row is never the item or its price
        assert_eq!(
            payment_context_from_page("Discount -360\nTotal\n360"),
            Some((None, "360".to_owned()))
        );
        // tabbed cart rows yield only the first column as the name
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\t360\tDelete\nTotal\n360"),
            Some((Some("Samsung galaxy s6".to_owned()), "360".to_owned()))
        );
        // a spaced hyphen is a label separator, not a minus sign
        assert_eq!(
            payment_context_from_page("Amount due - 280"),
            Some((None, "280".to_owned()))
        );
        // an attached minus is negative and never a charge
        assert_eq!(payment_context_from_page("Refund -280"), None);
        assert_eq!(
            payment_context_from_page("Total: 360"),
            Some((None, "360".to_owned()))
        );
        // a single product price pairs with the line above it
        assert_eq!(
            payment_context_from_page("Samsung galaxy s6\n$360"),
            Some((Some("Samsung galaxy s6".to_owned()), "$360".to_owned()))
        );
    }

    #[test]
    fn browser_risks_use_actionable_element_metadata_not_page_prose() {
        let risk = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"role=button;name=Pay now"}),
            Some(r#"{"role":"button","name":"Pay $24"}"#),
        )
        .unwrap();
        assert_eq!(risk.category, "payment");
        // The needs-you card must show the amount the person is about to pay,
        // so page-visible currency amounts win over the bare button label.
        assert_eq!(risk.detail, "pay $24");
        assert!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"role=button;name=Open"}),
                Some("Paragraph: this guide says to pay now."),
            )
            .is_none()
        );
        assert!(browser_secret_entry(
            "glass.browser.fill_form",
            &serde_json::json!({"fields":[{"target":"name=Password","value":"secret"}]}),
            None,
        ));
        assert!(!browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"name=Search","text":"browser tools"}),
            Some("Paragraph: enter your password to sign in."),
        ));
    }

    #[test]
    fn control_snapshot_coverage_tracks_only_reference_targets() {
        let snapshot = r#"{"role":"document","regions":[{"targets":[
            {"role":"button","name":"Save","reference":"r1:ctx-1:b2"},
            {"role":"button","name":"Apply","reference":"r1:b4"}
        ]}]}"#;
        assert!(browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"ref=r1:ctx-1:b2"}),
            snapshot,
        ));
        assert!(!browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"ref=r1:ctx-1:b3"}),
            snapshot,
        ));
        assert!(browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"r1:b4"}),
            snapshot,
        ));
        assert!(!browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"r1:b9 | r1:b4"}),
            snapshot,
        ));
        assert!(!browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"r1:b9 | r1:b10"}),
            snapshot,
        ));
        assert!(browser_snapshot_covers_action(
            "glass.browser.click",
            &serde_json::json!({"target":"role=button;name=Save"}),
            snapshot,
        ));
        assert!(browser_snapshot_covers_action(
            "glass.browser.scroll",
            &serde_json::json!({"direction":"down"}),
            "not json",
        ));
        assert!(!browser_action_needs_control_snapshot(
            "glass.browser.scroll",
            &serde_json::json!({"direction":"down"}),
        ));
        assert!(!browser_action_needs_control_snapshot(
            "glass.browser.press_key",
            &serde_json::json!({"key":"Tab"}),
        ));
        assert!(browser_action_needs_control_snapshot(
            "glass.browser.press_key",
            &serde_json::json!({"key":"Enter"}),
        ));
    }

    #[test]
    fn a_remove_named_link_elsewhere_on_the_page_does_not_make_every_click_a_delete() {
        // the-internet-style index page: one link among many is named
        // "Add/Remove Elements". Clicking a different link on that page is
        // navigation, not a deletion.
        let snapshot = r#"{"role":"document","children":[
            {"role":"link","name":"A/B Testing","ref":"r1:n2"},
            {"role":"link","name":"Add/Remove Elements","ref":"r1:n3"},
            {"role":"link","name":"Delete account","ref":"r1:n4"}
        ]}"#;
        assert!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"r1:n2"}),
                Some(snapshot),
            )
            .is_none(),
            "clicking A/B Testing must not be categorized at all"
        );
        let risk = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"r1:n4"}),
            Some(snapshot),
        )
        .expect("clicking the element actually named Delete account must prompt");
        assert_eq!(risk.category, "delete");
    }

    #[test]
    fn sign_in_risk_requires_credential_entry_or_submit_target() {
        let menu = serde_json::json!({
            "accessibility":{"interactive":[
                {"role":"link","reference":"sign-in-link","name":"Sign in"}
            ]}
        })
        .to_string();
        assert!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"ref=sign-in-link"}),
                Some(&menu),
            )
            .is_none()
        );

        let login = serde_json::json!({
            "accessibility":{"interactive":[
                {"role":"textbox","reference":"email","name":"Email","input_type":"email"},
                {"role":"textbox","reference":"password","name":"Password","input_type":"password"},
                {"role":"button","reference":"submit","name":"Sign in"},
                {"role":"link","reference":"help","name":"Need help"}
            ]}
        })
        .to_string();
        let submit = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"role=button;name=Sign in"}),
            Some(&login),
        )
        .unwrap();
        assert_eq!(submit.category, "sign_in");
        assert_ne!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"ref=help"}),
                Some(&login),
            )
            .as_ref()
            .map(|risk| risk.category.as_str()),
            Some("sign_in")
        );
        assert_eq!(
            classify_browser_action(
                "glass.browser.type",
                &serde_json::json!({"target":"ref=password","text":"secret"}),
                Some(&login),
            )
            .unwrap()
            .category,
            "sign_in"
        );
        for action in ["fill", "load"] {
            let risk = classify_browser_action(
                "glass.browser.logins",
                &serde_json::json!({"action":action}),
                Some(&login),
            )
            .unwrap();
            assert_eq!(risk.category, "sign_in");
            assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Approve));
        }
        assert_ne!(
            classify_browser_action(
                "glass.browser.logins",
                &serde_json::json!({"action":"list"}),
                Some(&login),
            )
            .as_ref()
            .map(|risk| risk.category.as_str()),
            Some("sign_in")
        );
    }

    #[test]
    fn credential_page_enter_coordinate_and_ambiguous_clicks_need_sign_in_approval() {
        let login = serde_json::json!({
            "title":"Sign in",
            "elements":[
                {"role":"textbox","reference":"email","name":"Email","inputType":"email","value":"person@example.test","empty":false},
                {"role":"textbox","reference":"password","name":"Password","inputType":"password","value":"","empty":true},
                {"role":"button","reference":"sign-in-one","name":"Sign in"},
                {"role":"button","reference":"sign-in-two","name":"Sign in"},
                {"role":"link","reference":"forgot","name":"Forgot password"}
            ]
        })
        .to_string();
        let enter = classify_browser_action(
            "glass.browser.press_key",
            &serde_json::json!({"key":"Enter"}),
            Some(&login),
        )
        .unwrap();
        assert_eq!(enter.category, "sign_in");
        assert_eq!(enter.sign_in_mode, Some(BrowserSignInMode::Credentials));
        assert_eq!(
            classify_browser_action(
                "glass.browser.click_at",
                &serde_json::json!({"x":20,"y":30}),
                Some(&login),
            )
            .unwrap()
            .category,
            "sign_in"
        );
        assert_eq!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"name=Sign in"}),
                Some(&login),
            )
            .unwrap()
            .category,
            "sign_in"
        );
        assert!(
            classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":"ref=forgot"}),
                Some(&login),
            )
            .is_none()
        );
        let filled = serde_json::json!({
            "elements":[
                {"role":"textbox","reference":"password","name":"Password","inputType":"password","value":"already-entered","empty":false},
                {"role":"button","reference":"submit","name":"Sign in"}
            ]
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"ref=submit"}),
            Some(&filled),
        )
        .unwrap();
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Approve));
    }

    #[test]
    fn unknown_credential_field_values_require_the_credentials_handoff() {
        let login = serde_json::json!({
            "title":"Sign in",
            "elements":[
                {"role":"textbox","reference":"email","name":"Email","inputType":"email","empty":false},
                {"role":"textbox","reference":"password","name":"Password","inputType":"password","empty":false},
                {"role":"button","reference":"submit","name":"Sign in"}
            ]
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"ref=submit"}),
            Some(&login),
        )
        .unwrap();
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Credentials));
    }

    #[test]
    fn uniquely_resolved_non_submit_login_controls_do_not_prompt() {
        let login = serde_json::json!({
            "elements":[
                {"role":"textbox","reference":"email","name":"Email","inputType":"email"},
                {"role":"textbox","reference":"password","name":"Password","inputType":"password"},
                {"role":"checkbox","reference":"remember-checkbox","name":"Remember me"},
                {"role":"radio","reference":"remember-radio","name":"Remember me"},
                {"role":"switch","reference":"visibility-switch","name":"Show password"},
                {"role":"link","reference":"forgot-link","name":"Forgot password"},
                {"role":"tab","reference":"create-account","name":"Create account"},
                {"role":"button","reference":"show-password","name":"Show password"},
                {"role":"button","reference":"forgot-button","name":"Forgot password"},
                {"role":"button","reference":"remember-button","name":"Remember me"},
                {"role":"button","reference":"explicit-button","name":"Continue","type":"button"},
                {"role":"button","reference":"submit","name":"Sign in"}
            ]
        })
        .to_string();
        for target in [
            "ref=remember-checkbox",
            "ref=remember-radio",
            "ref=visibility-switch",
            "ref=forgot-link",
            "ref=create-account",
            "ref=show-password",
            "ref=forgot-button",
            "ref=remember-button",
            "ref=explicit-button",
        ] {
            assert!(
                classify_browser_action(
                    "glass.browser.click",
                    &serde_json::json!({"target":target}),
                    Some(&login),
                )
                .is_none(),
                "{target} should resolve to a non-submit control"
            );
        }
        for target in ["ref=missing", "name=Sign in"] {
            assert_eq!(
                classify_browser_action(
                    "glass.browser.click",
                    &serde_json::json!({"target":target}),
                    Some(&login),
                )
                .unwrap()
                .category,
                "sign_in",
                "{target} should remain conservative"
            );
        }
    }

    #[test]
    fn saved_login_restore_is_approved_even_without_page_fields() {
        let risk = classify_browser_action(
            "glass.browser.logins",
            &serde_json::json!({"action":"load"}),
            Some(r#"{"title":"Blank page","elements":[]}"#),
        )
        .unwrap();
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Approve));
    }

    #[test]
    fn checkout_card_code_is_payment_not_a_browser_credential() {
        let checkout = serde_json::json!({
            "title":"Checkout",
            "elements":[
                {"role":"textbox","reference":"security-code","name":"Security code","autocomplete":"cc-csc","value":"","empty":true},
                {"role":"button","reference":"order","name":"Place order"}
            ]
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=security-code","text":"123"}),
            Some(&checkout),
        )
        .unwrap();
        assert_eq!(risk.category, "payment");
        assert_eq!(risk.sign_in_mode, None);
        assert!(crate::browser::browser_sign_in_fields(&checkout).is_empty());
        let mixed = serde_json::json!({
            "title":"Checkout",
            "elements":[
                {"role":"textbox","reference":"card","autocomplete":"cc-number","name":"Card number"},
                {"role":"textbox","reference":"password","inputType":"password","name":"Password","empty":true},
                {"role":"button","reference":"order","name":"Place order"}
            ]
        })
        .to_string();
        let submit = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"ref=order"}),
            Some(&mixed),
        )
        .unwrap();
        assert_eq!(submit.category, "payment");
        assert_eq!(submit.sign_in_mode, None);
    }

    #[test]
    fn checkout_sign_in_submit_is_not_reclassified_by_payment_evidence_elsewhere() {
        let checkout = serde_json::json!({
            "title":"Checkout · payment details",
            "elements":[
                {"role":"textbox","reference":"email","name":"Email","inputType":"email","autocomplete":"username"},
                {"role":"textbox","reference":"password","name":"Password","inputType":"password"},
                {"role":"textbox","reference":"card","name":"Card number","autocomplete":"cc-number"},
                {"role":"button","reference":"sign-in","name":"Sign in"},
                {"role":"button","reference":"place-order","name":"Place order"}
            ]
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.click",
            &serde_json::json!({"target":"role=button;name=Sign in"}),
            Some(&checkout),
        )
        .unwrap();
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Credentials));
    }

    #[test]
    fn unlabeled_password_and_username_fields_get_safe_fallback_labels() {
        let login = serde_json::json!({
            "title":"Sign in",
            "elements":[
                {"role":"textbox","reference":"email-ref","autocomplete":"username","value":"","empty":true},
                {"role":"textbox","reference":"password-ref","inputType":"password","value":"","empty":true}
            ]
        })
        .to_string();
        let fields = crate::browser::browser_sign_in_fields(&login);
        assert_eq!(fields[0]["label"], "Email or username");
        assert_eq!(fields[1]["label"], "Password");
        let otp = serde_json::json!({
            "elements":[
                {"role":"textbox","reference":"otp-ref","autocomplete":"one-time-code"}
            ]
        })
        .to_string();
        assert_eq!(
            crate::browser::browser_sign_in_fields(&otp)[0]["label"],
            "Verification code"
        );
        let risk = classify_browser_action(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=password-ref","text":"not-logged"}),
            Some(&login),
        )
        .unwrap();
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Credentials));
    }

    #[test]
    fn browser_secret_entry_checks_only_the_resolved_target_field() {
        let snapshot = r#"{
            "fields": [
                {"role":"textbox","name":"Search","type":"search","reference":"search-ref"},
                {"role":"textbox","name":"Password","type":"password","reference":"password-ref"},
                {"role":"textbox","name":"Code","autocomplete":"section-login one-time-code","reference":"code-ref"}
            ]
        }"#;
        assert!(!browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=search-ref","text":"reset password"}),
            Some(snapshot),
        ));
        assert!(!browser_secret_entry(
            "glass.browser.fill_form",
            &serde_json::json!({"fields":[{"target":"ref=search-ref","value":"reset password"}]}),
            Some(snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=password-ref","text":"sensitive"}),
            Some(snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.fill_form",
            &serde_json::json!({"fields":[{"target":"ref=unknown-ref","value":"x"}]}),
            Some(snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=code-ref","text":"123456"}),
            Some(snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"name=Search","text":"x"}),
            None,
        ));
    }

    #[test]
    fn browser_batch_classification_uses_the_riskiest_step() {
        let checkout = serde_json::json!({
            "accessibility":{"interactive":[
                {"role":"textbox","reference":"r1:i1","name":"Search","input_type":"search"},
                {"role":"button","reference":"r1:b2","name":"Pay $24"}
            ]}
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[
                {"action":"type","target":"r1:i1","text":"shoes"},
                {"action":"click","target":"r1:b2"}
            ]}),
            Some(&checkout),
        )
        .expect("clicking the pay button inside a batch must prompt");
        assert_eq!(risk.category, "payment");

        // a batch of inert steps carries no mandatory risk
        assert!(
            classify_browser_action(
                "glass.browser.batch",
                &serde_json::json!({"steps":[
                    {"action":"navigate","url":"https://example.com"},
                    {"action":"wait","text":"Done"},
                    {"action":"scroll","direction":"down"},
                    {"action":"dialog","accept":true},
                    {"action":"dialog","accept":false}
                ]}),
                Some(&checkout),
            )
            .is_none()
        );

        // typing a credential into the password field inside a batch is a
        // credentials sign-in, exactly as browser_type would be
        let login = serde_json::json!({
            "accessibility":{"interactive":[
                {"role":"textbox","reference":"email","name":"Email","input_type":"email"},
                {"role":"textbox","reference":"password","name":"Password","input_type":"password"}
            ]}
        })
        .to_string();
        let risk = classify_browser_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[
                {"action":"type","target":"ref=password","text":"hunter2"},
                {"action":"click","target":"role=button;name=Sign in"}
            ]}),
            Some(&login),
        )
        .expect("typing a password inside a batch must classify as sign-in");
        assert_eq!(risk.category, "sign_in");
        assert_eq!(risk.sign_in_mode, Some(BrowserSignInMode::Credentials));

        // clickObserved steps classify by their observed role and name
        let risk = classify_browser_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[
                {"action":"clickObserved","role":"button","nameContains":"Pay"}
            ]}),
            Some(&checkout),
        )
        .expect("an observed pay click inside a batch must prompt");
        assert_eq!(risk.category, "payment");
    }

    #[test]
    fn browser_batch_classification_fails_closed_on_malformed_steps() {
        for arguments in [
            serde_json::json!({}),
            serde_json::json!({"steps":[]}),
            serde_json::json!({"steps":[{"action":"evaluate","expression":"1"}]}),
            serde_json::json!({"steps":[{"action":"frobnicate"}]}),
            serde_json::json!({"steps":[{"target":"r1:b2"}]}),
            serde_json::json!({"steps":["click"]}),
            serde_json::json!({"steps":[{"action":"click"}]}),
            serde_json::json!({"steps":[{"action":"type","target":"r1:i1"}]}),
            serde_json::json!({"steps":[{"action":"dialog"}]}),
            serde_json::json!({"steps":[{"action":"dialog","accept":"yes"}]}),
        ] {
            let risk = classify_browser_action("glass.browser.batch", &arguments, Some("page"))
                .unwrap_or_else(|| panic!("{arguments} must fail closed"));
            assert_eq!(risk.category, "irreversible", "{arguments}");
        }
    }

    #[test]
    fn browser_batch_secret_entry_and_vault_rules_match_single_type() {
        let login = serde_json::json!({
            "fields":[
                {"role":"textbox","name":"Password","type":"password","reference":"password-ref"},
                {"role":"textbox","name":"Search","type":"search","reference":"search-ref"}
            ]
        })
        .to_string();
        // model-authored password text nested in a batch type step is denied
        assert!(browser_secret_entry(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"ref=password-ref","text":"hunter2"}]}),
            Some(&login),
        ));
        // ordinary text into an ordinary field is not a secret entry
        assert!(!browser_secret_entry(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"ref=search-ref","text":"shoes"}]}),
            Some(&login),
        ));
        // a whole-value vault placeholder is fill, not model-authored entry
        assert!(!browser_secret_entry(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"ref=password-ref","text":"{{secret:site.password}}"}]}),
            Some(&login),
        ));
        // batches without any type step are never secret entry, even without
        // a snapshot
        assert!(!browser_secret_entry(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"click","target":"ref=password-ref"}]}),
            None,
        ));
        // vault targets are validated through the nested entries as well
        assert!(crate::control::browser_vault_fill_targets_valid(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"ref=password-ref","text":"{{secret:site.password}}"}]}),
            Some(&login),
        ));
        assert!(!crate::control::browser_vault_fill_targets_valid(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"ref=search-ref","text":"{{secret:site.password}}"}]}),
            Some(&login),
        ));
    }

    #[test]
    fn browser_batch_snapshot_coverage_requires_every_mutating_ref() {
        let snapshot = r#"{"role":"document","regions":[{"targets":[
            {"role":"textbox","name":"Search","reference":"r1:i1"},
            {"role":"button","name":"Go","reference":"r1:b2"}
        ]}]}"#;
        assert!(browser_snapshot_covers_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[
                {"action":"type","target":"r1:i1","text":"x"},
                {"action":"click","target":"r1:b2"}
            ]}),
            snapshot,
        ));
        // a stale ref deep in the batch is not covered merely because the
        // first step's ref is
        assert!(!browser_snapshot_covers_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[
                {"action":"type","target":"r1:i1","text":"x"},
                {"action":"click","target":"r1:b9"}
            ]}),
            snapshot,
        ));
        // role/name locators carry their own evidence and need no coverage
        assert!(browser_snapshot_covers_action(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"click","target":"role=button;name=Go"}]}),
            snapshot,
        ));
        // navigate-only batches do not need a control snapshot; mutating ones do
        assert!(!browser_action_needs_control_snapshot(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"navigate","url":"https://example.com"}]}),
        ));
        assert!(browser_action_needs_control_snapshot(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"click","target":"r1:b2"}]}),
        ));
        assert!(browser_action_needs_control_snapshot(
            "glass.browser.batch",
            &serde_json::json!({"steps":[{"action":"type","target":"r1:i1","text":"x"}]}),
        ));
        // malformed batches fail closed into needing one
        assert!(browser_action_needs_control_snapshot(
            "glass.browser.batch",
            &serde_json::json!({}),
        ));
    }

    #[test]
    fn browser_secret_entry_matches_supported_credential_target_syntaxes() {
        let snapshot = r#"{
            "fields": [
                {"role":"textbox","name":"Password","type":"password","inputType":"password","reference":"password-ref","id":"password"}
            ]
        }"#;
        let targets = [
            (
                "reference",
                serde_json::json!({"target":"ref=password-ref"}),
            ),
            (
                "role and name",
                serde_json::json!({"target":"role=textbox;name=Password"}),
            ),
            ("plain name", serde_json::json!({"target":"Password"})),
            (
                "accessible-name locator",
                serde_json::json!({"target":"name=Password"}),
            ),
            (
                "text locator",
                serde_json::json!({"target":"text=Password"}),
            ),
            ("CSS locator", serde_json::json!({"target":"css=#password"})),
            ("ordinal locator", serde_json::json!({"target":"ordinal=2"})),
            (
                "encoded role/name locator",
                serde_json::json!({"target":"role64=dGV4dGJveA==;name64=UGFzc3dvcmQ="}),
            ),
        ];
        for (syntax, arguments) in targets {
            assert!(
                browser_secret_entry("glass.browser.type", &arguments, Some(snapshot)),
                "{syntax} should resolve to the credential field"
            );
        }
    }

    #[test]
    fn autonomy_decode_always_requires_sign_in_payment_and_send_as_user_approval() {
        let autonomy: AutonomySettings = serde_json::from_value(serde_json::json!({
            "signIn": false,
            "payment": false,
            "sendAsUser": false,
            "delete": false,
            "irreversible": true,
            "askBeforeEverything": true
        }))
        .unwrap();
        assert!(AutonomySettings::mandatory_review("sign_in"));
        assert!(AutonomySettings::mandatory_review("payment"));
        assert!(AutonomySettings::mandatory_review("send_as_user"));
        assert!(autonomy.asks_for("sign_in"));
        assert!(autonomy.asks_for("payment"));
        assert!(autonomy.asks_for("send_as_user"));
        assert!(!autonomy.delete);
        assert!(autonomy.irreversible);
        assert!(autonomy.ask_before_everything);
        let encoded = serde_json::to_value(&autonomy).unwrap();
        assert_eq!(encoded["signIn"], true);
        assert_eq!(encoded["payment"], true);
        assert_eq!(encoded["sendAsUser"], true);
    }

    #[test]
    fn autonomy_settings_round_trip_as_camel_case_and_accept_snake_case() {
        let autonomy = AutonomySettings {
            delete: false,
            irreversible: false,
            ask_before_everything: true,
        };
        let card = crate::prism::AgentCard {
            autonomy: Some(autonomy.clone()),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&card).unwrap();
        assert_eq!(encoded["autonomy"]["sendAsUser"], true);
        assert_eq!(encoded["autonomy"]["askBeforeEverything"], true);
        assert!(encoded["autonomy"]["send_as_user"].is_null());
        let decoded: crate::prism::AgentCard = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.autonomy, Some(autonomy));

        let snake: AutonomySettings = serde_json::from_value(serde_json::json!({
            "sign_in": false,
            "payment": false,
            "send_as_user": false,
            "delete": false,
            "irreversible": false,
            "ask_before_everything": true
        }))
        .unwrap();
        assert!(snake.asks_for("sign_in") && snake.asks_for("payment"));
        assert!(snake.asks_for("send_as_user"));
        assert!(!snake.delete && !snake.irreversible);
        assert!(snake.ask_before_everything);
    }

    #[test]
    fn host_autonomy_settings_round_trip_and_accept_snake_case() {
        let state = ControlState {
            autonomy: AutonomySettings {
                delete: true,
                irreversible: false,
                ask_before_everything: true,
            },
            ..ControlState::default()
        };
        let encoded = serde_json::to_value(&state).unwrap();
        assert_eq!(encoded["autonomy"]["sendAsUser"], true);
        assert_eq!(encoded["autonomy"]["askBeforeEverything"], true);
        assert!(encoded["autonomy"]["send_as_user"].is_null());
        let decoded: ControlState = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.autonomy, state.autonomy);

        let snake: ControlState = serde_json::from_value(serde_json::json!({
            "autonomy": {
                "sign_in": false,
                "payment": false,
                "send_as_user": false,
                "delete": false,
                "irreversible": false,
                "ask_before_everything": true
            }
        }))
        .unwrap();
        assert!(snake.autonomy.asks_for("sign_in"));
        assert!(snake.autonomy.asks_for("payment"));
        assert!(snake.autonomy.asks_for("send_as_user"));
        assert!(!snake.autonomy.delete);
        assert!(!snake.autonomy.irreversible);
        assert!(snake.autonomy.ask_before_everything);
    }

    #[test]
    fn browser_capability_grants_cover_their_own_input_class_only() {
        let mut state = ControlState::default();
        state
            .grant_scoped(
                GRANT_CAPABILITY_TYPE,
                GrantScopeKind::Origin,
                "https://example.com",
            )
            .unwrap();
        for tool in [
            "glass.browser.type",
            "glass.browser.fill_form",
            "glass.browser.press_key",
            "glass.browser.select_option",
            "glass.browser.check",
        ] {
            assert!(
                matches!(
                    state.classify(tool, "https://example.com"),
                    Verdict::Allow { .. }
                ),
                "{tool} is covered by the type capability"
            );
        }
        for tool in [
            "glass.browser.click",
            "glass.browser.navigate",
            "glass.browser.download",
            "glass.browser.upload_file",
        ] {
            assert!(
                matches!(state.classify(tool, "https://example.com"), Verdict::Ask),
                "{tool} is not covered by the type capability"
            );
        }

        let mut state = ControlState::default();
        state
            .grant_scoped(
                GRANT_CAPABILITY_BROWSE,
                GrantScopeKind::Origin,
                "https://example.com",
            )
            .unwrap();
        for tool in ["glass.browser.click", "glass.browser.navigate"] {
            assert!(matches!(
                state.classify(tool, "https://example.com"),
                Verdict::Allow { .. }
            ));
        }
        for tool in ["glass.browser.type", "glass.browser.upload_file"] {
            assert!(matches!(
                state.classify(tool, "https://example.com"),
                Verdict::Ask
            ));
        }
    }

    #[test]
    fn risk_grants_do_not_become_ordinary_browsing_grants() {
        let mut state = ControlState::default();
        state
            .grant_scoped_with_expiry_and_risk(
                GRANT_CAPABILITY_SIGN_IN,
                GrantScopeKind::Origin,
                "https://example.com",
                None,
                Some("sign_in"),
            )
            .unwrap();
        assert!(
            state
                .risk_grant("glass.browser.type", "https://example.com", "sign_in")
                .is_some()
        );
        assert!(matches!(
            state.classify("glass.browser.type", "https://example.com"),
            Verdict::Ask
        ));
        assert!(
            state
                .risk_grant(
                    crate::desktop::DESKTOP_INPUT,
                    "https://example.com",
                    "sign_in"
                )
                .is_none()
        );
    }

    #[test]
    fn browser_risk_labels_are_commit_actions_not_serialized_text() {
        for (target, expected) in [
            ("text=Delete account", Some("delete")),
            ("text=Send message", Some("send_as_user")),
            ("text=Remove filter", None),
            ("text=Submit", None),
            ("css=#delete-account", None),
        ] {
            let risk = classify_browser_action(
                "glass.browser.click",
                &serde_json::json!({"target":target}),
                Some(r#"{"elements":[]}"#),
            );
            assert_eq!(
                risk.map(|risk| risk.category),
                expected.map(str::to_owned),
                "{target}"
            );
        }
        assert!(
            classify_browser_action(
                "glass.browser.type",
                &serde_json::json!({"target":"name=Search","text":"delete account and send it"}),
                Some(r#"{"elements":[]}"#),
            )
            .is_none(),
            "typed text is content, not commit evidence"
        );
    }

    #[test]
    fn vault_placeholders_fill_only_login_or_checkout_secret_fields() {
        let snapshot = serde_json::json!({
            "title":"Checkout payment details",
            "elements":[
                {"role":"textbox","reference":"email","name":"Email","inputType":"email","autocomplete":"username"},
                {"role":"textbox","reference":"password","name":"Password","inputType":"password"},
                {"role":"textbox","reference":"cvc","name":"Security code","autocomplete":"cc-csc"},
                {"role":"textbox","reference":"search","name":"Search"}
            ]
        })
        .to_string();
        for target in ["ref=password", "ref=cvc"] {
            assert!(
                browser_vault_fill_targets_valid(
                    "glass.browser.type",
                    &serde_json::json!({"target":target,"text":"{{secret:shop.card}}"}),
                    Some(&snapshot),
                ),
                "{target} is a secret-fill field"
            );
        }
        for target in ["ref=email", "ref=search"] {
            assert!(
                !browser_vault_fill_targets_valid(
                    "glass.browser.type",
                    &serde_json::json!({"target":target,"text":"{{secret:shop.card}}"}),
                    Some(&snapshot),
                ),
                "{target} must not receive vault secret material"
            );
        }
        assert!(!browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=email","text":"ada@example.com"}),
            Some(&snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=password","text":"literal"}),
            Some(&snapshot),
        ));
        assert!(browser_secret_entry(
            "glass.browser.type",
            &serde_json::json!({"target":"ref=cvc","text":"123"}),
            Some(&snapshot),
        ));
    }

    #[test]
    fn shared_browser_policy_returns_the_restricted_origin_grants() {
        let mut state = ControlState {
            browser_restricted: true,
            ..ControlState::default()
        };
        state.grants.push(ControlGrant {
            id: "grant".into(),
            tool: "glass.browser.navigate".into(),
            path_prefix: String::new(),
            scope_kind: GrantScopeKind::Origin,
            scope_value: "https://Example.com/path".into(),
            created_at: 0,
            uses: 0,
            expires_at: None,
            risk: None,
        });
        assert_eq!(
            state.browser_policy(),
            (true, vec!["example.com".to_string()])
        );
    }

    #[test]
    fn a_paused_instance_queues_in_arrival_order() {
        let mut control = ControlState {
            paused: true,
            ..ControlState::default()
        };
        let first = control.enqueue(None, "first").unwrap();
        let second = control.enqueue(Some("c1".into()), "second").unwrap();
        assert_eq!(control.queue.len(), 2);
        let drained = control.take_queue();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].id, first.id);
        assert_eq!(drained[1].id, second.id);
        assert_eq!(drained[1].conversation_id.as_deref(), Some("c1"));
        assert!(control.queue.is_empty());
    }

    #[test]
    fn the_ledger_stays_bounded_and_records_reasons() {
        let mut control = ControlState::default();
        for index in 0..(LEDGER_LIMIT + 12) {
            control.note("c1", "t1", "glass.workspace.read", "a", "approved", "human");
            assert_eq!(control.ledger.last().unwrap().reason, "human");
            if index == 0 {
                continue;
            }
        }
        assert_eq!(control.ledger.len(), LEDGER_LIMIT);
    }

    #[test]
    fn legacy_documents_take_the_safe_defaults() {
        let legacy: ControlState = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.profile, ControlProfile::Workspace);
        assert!(!legacy.paused);
        assert_eq!(legacy.denied_paths, default_denied_paths());
        assert!(legacy.grants.is_empty());
    }

    #[test]
    fn profiles_round_trip_through_the_document() {
        for profile in ControlProfile::ALL {
            let encoded = serde_json::to_string(&profile).unwrap();
            assert_eq!(
                ControlProfile::parse(encoded.trim_matches('"')),
                Some(profile)
            );
        }
        assert_eq!(ControlProfile::parse("nonsense"), None);
        let catalog = ControlProfile::catalog();
        assert_eq!(catalog.as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn directory_scope_is_the_parent_of_the_approved_file() {
        assert_eq!(directory_scope("docs/notes.md"), "docs");
        assert_eq!(directory_scope("docs/deep/notes.md"), "docs/deep");
        assert_eq!(directory_scope("notes.md"), "");
        assert_eq!(directory_scope("./docs/notes.md"), "docs");
    }
}
