//! Owner-account browser profiles, sign-in handoffs, and OAuth flow metadata.
//!
//! These records are durable product metadata only. OAuth verifier material and
//! provider tokens live in the vault; browser cookies live in browser profile
//! storage outside the product document.

use crate::worker::now_millis;
use serde::{Deserialize, Serialize};

/// One persistent browser profile owned by a Marble.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserProfileRecord {
    pub id: String,
    pub marble_id: String,
    pub name: String,
    pub path_safe_name: String,
    pub created_at: u64,
    #[serde(default)]
    pub last_used_at: u64,
    #[serde(default = "persistent_default")]
    pub persistent: bool,
}

fn persistent_default() -> bool {
    true
}

/// One owner-completed browser sign-in handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInHandoffRecord {
    pub id: String,
    pub marble_id: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub task_id: String,
    pub profile_id: String,
    pub origin: String,
    #[serde(default = "handoff_pending")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_session_id: Option<String>,
    #[serde(default = "desktop_frame_path")]
    pub frame_path: String,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default)]
    pub resolved_at: u64,
}

fn handoff_pending() -> String {
    "pending".into()
}

fn desktop_frame_path() -> String {
    "/api/desktop/stream".into()
}

/// Public metadata for one in-flight OAuth flow. The CSRF state appears in the
/// authorization URL by design; the PKCE verifier is vault-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthFlowRecord {
    pub id: String,
    pub connector_id: String,
    pub marble_id: String,
    pub provider: String,
    pub authorization_url: String,
    pub state: String,
    pub redirect_uri: String,
    #[serde(default = "oauth_pending")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default)]
    pub resolved_at: u64,
}

fn oauth_pending() -> String {
    "pending".into()
}

impl OAuthFlowRecord {
    pub fn response(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": true,
            "oauthId": self.id,
            "connectorId": self.connector_id,
            "authorizationUrl": self.authorization_url,
            "display": {
                "mode": "browserFrame",
                "desktopSessionId": null,
                "framePath": "/api/desktop/stream",
            },
            "expiresAt": self.expires_at,
        })
    }
}

pub fn safe_profile_name(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut dash = false;
    for character in name.trim().chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            out.push(character);
            dash = false;
        } else if matches!(character, '-' | '_' | ' ') && !dash && !out.is_empty() {
            out.push(if character == '_' { '_' } else { '-' });
            dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let out = out.trim_end_matches(['-', '_']).to_string();
    (!out.is_empty()).then_some(out)
}

pub fn valid_profile_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 80
        && trimmed.chars().all(|character| !character.is_control())
}

pub fn new_browser_profile(marble_id: &str, name: &str) -> Result<BrowserProfileRecord, String> {
    let name = name.trim();
    if !valid_profile_name(name) {
        return Err("browser profile names are nonempty and at most 80 characters".into());
    }
    let path_safe_name = safe_profile_name(name)
        .ok_or_else(|| "browser profile name needs at least one letter or number".to_string())?;
    let now = now_millis();
    Ok(BrowserProfileRecord {
        id: format!("profile-{}", crate::next_request_id()),
        marble_id: marble_id.to_string(),
        name: name.to_string(),
        path_safe_name,
        created_at: now,
        last_used_at: 0,
        persistent: true,
    })
}

pub fn default_profile_name(marble_id: &str) -> String {
    if marble_id == "marble" {
        "marble-main".into()
    } else {
        format!(
            "{}-main",
            safe_profile_name(marble_id).unwrap_or_else(|| "marble".into())
        )
    }
}

/// Normalize a web origin for a sign-in handoff. Credentials, paths, queries,
/// and fragments never become part of the durable handoff.
pub fn normalize_origin(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() || input.len() > 2048 {
        return Err("origin must be a bounded HTTPS origin".into());
    }
    let with_scheme = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let url = url::Url::parse(&with_scheme).map_err(|_| "origin is not a valid URL".to_string())?;
    if url.scheme() != "https"
        && !(url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1")))
    {
        return Err("origin must use HTTPS (or loopback HTTP)".into());
    }
    if url.host_str().is_none() {
        return Err("origin needs a host".into());
    }
    let mut normalized = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        normalized.push(':');
        normalized.push_str(&port.to_string());
    }
    Ok(normalized)
}

pub fn new_sign_in_handoff(
    marble_id: &str,
    profile_id: &str,
    origin: &str,
    conversation_id: Option<&str>,
    task_id: Option<&str>,
) -> SignInHandoffRecord {
    let now = now_millis();
    SignInHandoffRecord {
        id: format!("handoff-{}", crate::next_request_id()),
        marble_id: marble_id.to_string(),
        conversation_id: conversation_id.unwrap_or_default().to_string(),
        task_id: task_id.unwrap_or_default().to_string(),
        profile_id: profile_id.to_string(),
        origin: origin.to_string(),
        status: "pending".into(),
        desktop_session_id: None,
        frame_path: desktop_frame_path(),
        created_at: now,
        expires_at: now.saturating_add(15 * 60 * 1000),
        resolved_at: 0,
    }
}

pub fn handoff_open(status: &str) -> bool {
    matches!(status, "pending" | "active")
}
