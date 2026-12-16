//! Durable owner-approved communication channels.
//!
//! Channel metadata and drafts live in product state. Provider credentials do
//! not: Gmail sends reuse the managed OAuth connector, whose tokens stay in the
//! encrypted vault. A draft is therefore safe to synchronize, while the network
//! send remains impossible until the owner approves that exact durable draft.

use crate::connectors::Connector;
use crate::state::ProductState;
use crate::store::StateStore;
use crate::worker::now_millis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const CHANNEL_KIND_EMAIL: &str = "email";
pub const MAX_CHANNEL_NAME: usize = 120;
pub const MAX_CHANNEL_TARGET: usize = 2048;
pub const MAX_CHANNEL_SUBJECT: usize = 4096;
pub const MAX_DRAFT_BODY: usize = 128 * 1024;
pub const MAX_CHANNELS: usize = 100;
pub const MAX_DRAFTS_PER_CHANNEL: usize = 100;
pub const MAX_PENDING_DRAFTS_PER_MARBLE: usize = 50;

/// Inbound routing metadata for one channel. Email inbound is disabled in
/// this slice; the provider-authenticated event endpoint arrives with the
/// inbound channel implementation rather than existing as a dead route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelInbound {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub address_or_channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_path: Option<String>,
}

/// Outbound defaults for one channel. The connected account determines the
/// sender identity; `sendAsUser` records the owner's intent for surfaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelOutbound {
    #[serde(default)]
    pub default_target: String,
    #[serde(default)]
    pub send_as_user: bool,
}

/// One durable communication channel owned by a Marble.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    #[serde(default)]
    pub marble_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    #[serde(default)]
    pub inbound: ChannelInbound,
    #[serde(default)]
    pub outbound: ChannelOutbound,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_error: String,
}

impl Channel {
    pub fn document(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// One exact outbound message waiting for owner confirmation or already settled.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDraft {
    pub id: String,
    #[serde(default)]
    pub channel_id: String,
    #[serde(default)]
    pub marble_id: String,
    #[serde(default)]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub sent_at: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

impl ChannelDraft {
    pub fn editable(&self) -> bool {
        matches!(self.status.as_str(), "draft" | "failed")
    }

    pub fn approvable(&self) -> bool {
        matches!(self.status.as_str(), "draft" | "failed")
    }
}

/// Normalize only validate-only routing text. Credential-shaped or personal
/// words are contractual content here, not secrets in a log, so they are never
/// rewritten. Header-significant control characters are rejected rather than
/// silently removed because the stored value is what the owner approved.
fn clean_inline(value: &str, max: usize) -> Result<String, String> {
    if value.chars().count() > max {
        return Err("value is too long".into());
    }
    if value
        .chars()
        .any(|character| matches!(character, '\r' | '\n' | '\0'))
    {
        return Err("value contains an unsafe control character".into());
    }
    Ok(value.trim().to_string())
}

pub fn validate_channel_name(name: &str) -> Result<String, String> {
    let name = clean_inline(name, MAX_CHANNEL_NAME)?;
    if name.is_empty() {
        return Err("channel name is required".into());
    }
    Ok(name)
}

pub fn validate_optional_address(value: &str) -> Result<String, String> {
    clean_inline(value, MAX_CHANNEL_TARGET)
}

/// Validate one email recipient or recipient list closely enough to keep it
/// safe as metadata. Gmail performs the final header validation before send.
pub fn validate_email_target(target: &str) -> Result<String, String> {
    let target = clean_inline(target, MAX_CHANNEL_TARGET)?;
    if target.is_empty() {
        return Err("target is required".into());
    }
    Ok(target)
}

pub fn validate_optional_email_target(target: &str) -> Result<String, String> {
    if target.trim().is_empty() {
        Ok(String::new())
    } else {
        validate_email_target(target)
    }
}

pub fn validate_email_subject(subject: Option<&str>) -> Result<Option<String>, String> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let subject = clean_inline(subject, MAX_CHANNEL_SUBJECT)?;
    Ok((!subject.is_empty()).then_some(subject))
}

/// Validate one exact message body without normalizing it. Whitespace and
/// final newlines are part of the owner-approved bytes; only NUL, the size
/// bound, and true emptiness make the body invalid.
pub fn validate_draft_body(body: &str) -> Result<String, String> {
    if body.len() > MAX_DRAFT_BODY {
        return Err("draft body is too large".into());
    }
    if body.contains('\0') {
        return Err("draft body contains NUL".into());
    }
    if body.is_empty() {
        return Err("draft body is required".into());
    }
    Ok(body.to_string())
}

pub fn valid_marble_id(state: &ProductState, marble_id: &str) -> bool {
    marble_id == "marble" || state.prism.get(marble_id).is_some()
}

/// Resolve a channel by id, or by exact/case-insensitive name inside one Marble.
pub fn channel_by_ref(state: &ProductState, marble_id: &str, reference: &str) -> Option<Channel> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    state
        .channels
        .iter()
        .find(|channel| channel.id == reference && channel.marble_id == marble_id)
        .or_else(|| {
            state.channels.iter().find(|channel| {
                channel.marble_id == marble_id && channel.name.eq_ignore_ascii_case(reference)
            })
        })
        .cloned()
}

pub fn channel_connector<'a>(
    state: &'a ProductState,
    channel: &Channel,
) -> Result<Option<&'a Connector>, String> {
    let Some(connector_id) = channel.connector_id.as_deref() else {
        return Ok(None);
    };
    let connector = state
        .connectors
        .iter()
        .find(|connector| connector.id == connector_id)
        .ok_or_else(|| "the channel connector no longer exists".to_string())?;
    if connector.marble_id != channel.marble_id {
        return Err("the channel connector belongs to another Marble".into());
    }
    Ok(Some(connector))
}

/// Validate the connector selected for an email channel. This slice sends
/// through the host-managed Gmail OAuth connector rather than duplicating a
/// second Gmail or SMTP sender.
pub fn validate_email_connector(
    state: &ProductState,
    marble_id: &str,
    connector_id: &str,
) -> Result<(), String> {
    let connector = state
        .connectors
        .iter()
        .find(|connector| connector.id == connector_id)
        .ok_or_else(|| "unknown connector".to_string())?;
    if connector.marble_id != marble_id {
        return Err("connector belongs to another Marble".into());
    }
    if connector.kind != "gmail" || connector.transport.kind != "oauth" {
        return Err("email channels require a host-managed Gmail connector".into());
    }
    Ok(())
}

/// Send the exact durable draft through its Gmail connector. The caller must
/// already have marked the draft approved; this function performs no approval
/// or policy decision of its own.
pub fn send_email_draft(
    store: &StateStore,
    state: &ProductState,
    channel: &Channel,
    draft: &ChannelDraft,
) -> Result<(), String> {
    if channel.kind != CHANNEL_KIND_EMAIL {
        return Err("unsupported channel kind".into());
    }
    let connector = channel_connector(state, channel)?
        .ok_or_else(|| "the channel has no outbound connector".to_string())?;
    if !connector.enabled {
        return Err("the channel connector is disabled".into());
    }
    if connector.kind != "gmail" {
        return Err("email channels require a Gmail connector".into());
    }
    let subject = draft
        .subject
        .as_deref()
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or("(no subject)");
    let result = crate::oauth::call_connector_tool(
        store,
        connector,
        "send_email",
        &json!({
            "to": draft.target,
            "subject": subject,
            "body": draft.body,
        }),
    )?;
    match result {
        Some(_) => Ok(()),
        None => Err("the connector is not host-managed Gmail".into()),
    }
}

/// Safe connectivity check for one email channel. It verifies vault-backed
/// Gmail access without sending anything.
pub fn test_email_channel(store: &StateStore, state: &ProductState, channel: &Channel) -> Value {
    let inbound = channel.enabled && channel.inbound.enabled;
    let mut outbound = false;
    let mut error = String::new();
    match channel_connector(state, channel) {
        Ok(Some(connector)) if connector.kind == "gmail" && connector.enabled => {
            match crate::oauth::test_connection(store, connector) {
                Ok(_) => outbound = true,
                Err(message) => error = glass_redaction::redact_text(&message),
            }
        }
        Ok(Some(_)) => error = "the channel connector is not an enabled Gmail connector".into(),
        Ok(None) => error = "the channel has no outbound connector".into(),
        Err(message) => error = glass_redaction::redact_text(&message),
    }
    if error.len() > 500 {
        error = error.chars().take(500).collect();
    }
    json!({
        "ok": outbound,
        "inbound": inbound,
        "outbound": outbound,
        "error": error,
    })
}

fn sha256_hex(parts: &[&str]) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    for part in parts {
        context.update(part.len().to_string().as_bytes());
        context.update(b":");
        context.update(part.as_bytes());
        context.update(b";");
    }
    context
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn content_hash(draft: &ChannelDraft) -> String {
    sha256_hex(&[
        &draft.channel_id,
        &draft.target,
        draft.subject.as_deref().unwrap_or_default(),
        &draft.body,
    ])
}

/// Routing payload for the durable inline confirmation. The target is routing
/// metadata the owner must inspect; secret-shaped material has already been
/// scrubbed from it, and the hash binds the row to the exact draft content.
pub fn confirmation_payload(draft: &ChannelDraft) -> Value {
    json!({
        "draftId": draft.id,
        "channelDraftId": draft.id,
        "channelId": draft.channel_id,
        "target": draft.target,
        "contentHash": content_hash(draft),
    })
}

pub fn confirmation_copy(draft: &ChannelDraft, channel: &Channel) -> (String, String) {
    let title = format!("Confirm email to {}", draft.target);
    let subject = draft
        .subject
        .as_deref()
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or("(no subject)");
    let preview: String = draft.body.chars().take(500).collect();
    let body = format!(
        "{} wants to send this email through {}.\nTo: {}\nSubject: {}\n\n{}",
        draft.marble_id, channel.name, draft.target, subject, preview
    );
    (title, body)
}

pub fn has_pending_confirmation(state: &ProductState, draft_id: &str) -> bool {
    state.transcript.iter().any(|entry| {
        entry.kind == "sendConfirmation"
            && entry.status.as_deref() == Some("pending")
            && (entry.payload["draftId"].as_str() == Some(draft_id)
                || entry.payload["channelDraftId"].as_str() == Some(draft_id))
    })
}

/// Whether the live inline confirmation is bound to the exact durable draft
/// bytes currently stored. A cancelled stale card or a card created before an
/// edit does not satisfy owner approval for an agent-authored draft.
pub fn has_pending_exact_confirmation(state: &ProductState, draft: &ChannelDraft) -> bool {
    let expected = content_hash(draft);
    state.transcript.iter().any(|entry| {
        entry.kind == "sendConfirmation"
            && entry.status.as_deref() == Some("pending")
            && (entry.payload["draftId"].as_str() == Some(draft.id.as_str())
                || entry.payload["channelDraftId"].as_str() == Some(draft.id.as_str()))
            && entry.payload["contentHash"].as_str() == Some(expected.as_str())
    })
}

/// Resolve live confirmation rows when one exact draft is approved. Matching
/// rows become the owner's approval; any inconsistent still-pending stale row
/// is invalidated rather than being rewritten into approval for bytes it did
/// not name.
pub fn resolve_pending_confirmations_for_approval(state: &mut ProductState, draft: &ChannelDraft) {
    let expected = content_hash(draft);
    let now = now_millis();
    for entry in &mut state.transcript {
        if entry.kind != "sendConfirmation"
            || entry.status.as_deref() != Some("pending")
            || (entry.payload["draftId"].as_str() != Some(draft.id.as_str())
                && entry.payload["channelDraftId"].as_str() != Some(draft.id.as_str()))
        {
            continue;
        }
        let exact = draft.created_by != "agent"
            || entry.payload["contentHash"].as_str() == Some(expected.as_str());
        entry.status = Some(if exact { "approved" } else { "cancelled" }.into());
        entry.resolved_at = Some(now);
    }
}

/// Resolve only the live confirmation rows for one draft. Prior cancelled or
/// decided rows are audit history for an earlier exact body and must not be
/// rewritten when a later confirmation for the edited draft settles.
pub fn resolve_pending_confirmations(state: &mut ProductState, draft_id: &str, status: &str) {
    let now = now_millis();
    for entry in &mut state.transcript {
        if entry.kind != "sendConfirmation"
            || entry.status.as_deref() != Some("pending")
            || (entry.payload["draftId"].as_str() != Some(draft_id)
                && entry.payload["channelDraftId"].as_str() != Some(draft_id))
        {
            continue;
        }
        entry.status = Some(status.into());
        entry.resolved_at = Some(now);
    }
}

pub fn draft_document(draft: &ChannelDraft) -> Value {
    serde_json::to_value(draft).unwrap_or(Value::Null)
}

/// Validate and construct one exact durable draft. The caller owns insertion
/// and persistence so route and tool paths share one validation boundary.
pub fn build_draft(
    state: &ProductState,
    channel: &Channel,
    created_by: &str,
    target_input: Option<&str>,
    subject_input: Option<&str>,
    body_input: &str,
) -> Result<ChannelDraft, String> {
    let target_source = target_input
        .filter(|target| !target.trim().is_empty())
        .unwrap_or(&channel.outbound.default_target);
    let target = validate_email_target(target_source)?;
    let subject = validate_email_subject(subject_input)?;
    let body = validate_draft_body(body_input)?;
    let (channel_count, pending_marble) = draft_counts(state, channel);
    if channel_count >= MAX_DRAFTS_PER_CHANNEL || pending_marble >= MAX_PENDING_DRAFTS_PER_MARBLE {
        return Err("the channel draft limit is full".into());
    }
    let now = now_millis();
    Ok(ChannelDraft {
        id: format!("draft-{}", crate::next_request_id()),
        channel_id: channel.id.clone(),
        marble_id: channel.marble_id.clone(),
        target,
        subject,
        body,
        status: "draft".into(),
        created_by: created_by.to_string(),
        created_at: now,
        updated_at: now,
        sent_at: 0,
        error: String::new(),
    })
}

pub fn draft_counts(state: &ProductState, channel: &Channel) -> (usize, usize) {
    let channel_count = state
        .channel_drafts
        .iter()
        .filter(|draft| {
            draft.channel_id == channel.id
                && matches!(draft.status.as_str(), "draft" | "approved" | "failed")
        })
        .count();
    let pending_marble = state
        .channel_drafts
        .iter()
        .filter(|draft| {
            draft.marble_id == channel.marble_id
                && matches!(draft.status.as_str(), "draft" | "approved")
        })
        .count();
    (channel_count, pending_marble)
}

pub fn prune_channel_drafts(state: &mut ProductState) {
    let mut settled: Vec<(String, u64)> = state
        .channel_drafts
        .iter()
        .filter(|draft| matches!(draft.status.as_str(), "sent" | "discarded" | "failed"))
        .map(|draft| (draft.id.clone(), draft.updated_at))
        .collect();
    let overflow = settled.len().saturating_sub(500);
    if overflow == 0 {
        return;
    }
    settled.sort_by_key(|(_, updated)| *updated);
    let remove: std::collections::HashSet<String> = settled
        .into_iter()
        .take(overflow)
        .map(|(id, _)| id)
        .collect();
    state
        .channel_drafts
        .retain(|draft| !remove.contains(&draft.id));
}

pub fn now() -> u64 {
    now_millis()
}
