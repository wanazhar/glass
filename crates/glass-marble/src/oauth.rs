//! Host-run OAuth and direct provider APIs for managed connectors.
//!
//! OAuth verifiers, access tokens, and refresh tokens live only in the
//! encrypted vault. Product state carries flow metadata and connector state,
//! never token bytes. Provider responses returned to tools are bounded and
//! passed through exact/pattern redaction before they enter a transcript.

use crate::connectors::{Connector, ConnectorTool};
use crate::store::StateStore;
use crate::vault::Vault;
use base64::Engine;
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_API_ERROR_CHARS: usize = 500;
const MAX_TEXT_CHARS: usize = 12_000;
const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OAuthProvider {
    GitHub,
    GoogleDrive,
    Gmail,
    GoogleCalendar,
}

impl OAuthProvider {
    pub(crate) fn for_connector_kind(kind: &str) -> Option<Self> {
        match kind {
            "github" => Some(Self::GitHub),
            "googleDrive" | "google-drive" | "drive" => Some(Self::GoogleDrive),
            "gmail" => Some(Self::Gmail),
            "googleCalendar" | "google-calendar" | "calendar" => Some(Self::GoogleCalendar),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GoogleDrive => "Google Drive",
            Self::Gmail => "Gmail",
            Self::GoogleCalendar => "Google Calendar",
        }
    }

    fn authorize_url(self) -> &'static str {
        match self {
            Self::GitHub => "https://github.com/login/oauth/authorize",
            _ => "https://accounts.google.com/o/oauth2/v2/auth",
        }
    }

    fn token_url(self) -> &'static str {
        match self {
            Self::GitHub => "https://github.com/login/oauth/access_token",
            _ => "https://oauth2.googleapis.com/token",
        }
    }

    fn scopes(self) -> &'static str {
        match self {
            Self::GitHub => "repo read:user user:email",
            Self::GoogleDrive => "openid email profile https://www.googleapis.com/auth/drive",
            Self::Gmail => {
                "openid email profile https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/gmail.compose https://www.googleapis.com/auth/gmail.send"
            }
            Self::GoogleCalendar => "openid email profile https://www.googleapis.com/auth/calendar",
        }
    }

    fn google(self) -> bool {
        !matches!(self, Self::GitHub)
    }

    pub(crate) fn callback_slug(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GoogleDrive => "google-drive",
            Self::Gmail => "gmail",
            Self::GoogleCalendar => "google-calendar",
        }
    }
}

pub(crate) fn supports_connector(connector: &Connector) -> bool {
    OAuthProvider::for_connector_kind(&connector.kind).is_some()
        && connector.transport.kind == "oauth"
}

pub(crate) fn default_transport() -> crate::connectors::ConnectorTransport {
    crate::connectors::ConnectorTransport {
        kind: "oauth".into(),
        command: None,
        args: Vec::new(),
        env: Default::default(),
        headers: Default::default(),
    }
}

fn vault(store: &StateStore) -> Result<Vault, String> {
    let data = store
        .data_dir()
        .map(PathBuf::from)
        .ok_or_else(|| "the state store has no data directory".to_string())?;
    Vault::open(&data.join("vault"))
}

fn credential_id(connector_id: &str) -> String {
    let safe: String = connector_id
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))
        .map(char::from)
        .collect();
    format!("oauth-{safe}")
}

fn pending_credential_id(state: &str) -> String {
    let safe: String = state
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))
        .map(char::from)
        .collect();
    format!("oauth-pending-{safe}")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthSecret {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    verifier: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    access_token: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    refresh_token: String,
    #[serde(default)]
    expires_at: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    scope: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    token_type: String,
}

fn write_secret(
    store: &StateStore,
    connector_id: &str,
    secret: &OAuthSecret,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(secret).map_err(|error| error.to_string())?;
    vault(store)?.put(&credential_id(connector_id), &bytes)
}

fn read_secret(store: &StateStore, connector_id: &str) -> Result<OAuthSecret, String> {
    let bytes = vault(store)?.get(&credential_id(connector_id))?;
    serde_json::from_slice(&bytes).map_err(|_| "the OAuth credential is damaged".into())
}

fn random_urlsafe(bytes: usize) -> Result<String, String> {
    let mut raw = vec![0; bytes];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| "secure randomness is unavailable".to_string())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn client_config(provider: OAuthProvider) -> Result<(String, Option<String>), String> {
    let github = provider == OAuthProvider::GitHub;
    let primary_id = if github {
        "MARBLE_GITHUB_CLIENT_ID"
    } else {
        "MARBLE_GOOGLE_CLIENT_ID"
    };
    let fallback_id = if github {
        "GITHUB_CLIENT_ID"
    } else {
        "GOOGLE_CLIENT_ID"
    };
    let client_id = std::env::var(primary_id)
        .ok()
        .or_else(|| std::env::var(fallback_id).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "{} OAuth is not configured on this host; set {} and restart Marble",
                provider.name(),
                primary_id
            )
        })?;
    let primary_secret = if github {
        "MARBLE_GITHUB_CLIENT_SECRET"
    } else {
        "MARBLE_GOOGLE_CLIENT_SECRET"
    };
    let fallback_secret = if github {
        "GITHUB_CLIENT_SECRET"
    } else {
        "GOOGLE_CLIENT_SECRET"
    };
    let client_secret = std::env::var(primary_secret)
        .ok()
        .or_else(|| std::env::var(fallback_secret).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    Ok((client_id, client_secret))
}

fn oauth_http() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent("glass-marble")
        .build()
        .map_err(|error| format!("the OAuth HTTP client is unavailable: {error}"))
}

fn form_pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

fn post_form(url: &str, pairs: Vec<(String, String)>) -> Result<Value, String> {
    let response = oauth_http()?
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&pairs)
        .send()
        .map_err(|error| format!("the provider could not be reached: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|error| format!("the provider response could not be read: {error}"))?;
    let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let detail = parsed["error_description"]
            .as_str()
            .or_else(|| parsed["error"].as_str())
            .or_else(|| parsed["message"].as_str())
            .unwrap_or("the provider rejected the request");
        return Err(glass_redaction::redact_text(
            &detail.chars().take(MAX_API_ERROR_CHARS).collect::<String>(),
        ));
    }
    Ok(parsed)
}

fn now_millis() -> u64 {
    crate::worker::now_millis()
}

fn token_expiry(expires_in: Option<u64>) -> u64 {
    expires_in
        .filter(|seconds| *seconds > 0)
        .map(|seconds| now_millis().saturating_add(seconds.saturating_sub(30) * 1000))
        .unwrap_or(0)
}

pub(crate) fn start_flow(
    store: &StateStore,
    connector: &Connector,
    redirect_uri: &str,
) -> Result<(String, String, u64), String> {
    let Some(provider) = OAuthProvider::for_connector_kind(&connector.kind) else {
        return Err("this connector does not use host-run OAuth".into());
    };
    let (client_id, _) = client_config(provider)?;
    let state = random_urlsafe(24)?;
    let verifier = random_urlsafe(48)?;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
    vault(store)?
        .put(
            &pending_credential_id(&state),
            serde_json::to_vec(&OAuthSecret {
                verifier,
                ..Default::default()
            })
            .map_err(|error| error.to_string())?
            .as_slice(),
        )
        .map_err(|error| error.to_string())?;
    let mut query = vec![
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("scope", provider.scopes()),
        ("state", state.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ];
    if provider.google() {
        query.extend([
            ("response_type", "code"),
            ("access_type", "offline"),
            ("prompt", "consent"),
        ]);
    }
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query)
        .finish();
    let url = format!("{}?{encoded}", provider.authorize_url());
    Ok((state, url, now_millis() + 10 * 60 * 1000))
}

fn exchange_code(
    provider: OAuthProvider,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<OAuthSecret, String> {
    let (client_id, client_secret) = client_config(provider)?;
    let mut pairs = form_pairs(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id.as_str()),
        ("code_verifier", verifier),
    ]);
    if let Some(secret) = client_secret.as_deref() {
        pairs.push(("client_secret".into(), secret.into()));
    }
    let response = post_form(provider.token_url(), pairs)?;
    let access_token = response["access_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if access_token.is_empty() {
        return Err("the provider did not return an access token".into());
    }
    Ok(OAuthSecret {
        access_token,
        refresh_token: response["refresh_token"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        expires_at: token_expiry(response["expires_in"].as_u64()),
        scope: response["scope"].as_str().unwrap_or_default().to_string(),
        token_type: response["token_type"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        ..Default::default()
    })
}

fn refresh_secret(provider: OAuthProvider, secret: &OAuthSecret) -> Result<OAuthSecret, String> {
    if secret.refresh_token.is_empty() {
        return Err("the OAuth access token expired; connect the account again".into());
    }
    let (client_id, client_secret) = client_config(provider)?;
    let mut pairs = form_pairs(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", secret.refresh_token.as_str()),
        ("client_id", client_id.as_str()),
    ]);
    if let Some(client_secret) = client_secret.as_deref() {
        pairs.push(("client_secret".into(), client_secret.into()));
    }
    let response = post_form(provider.token_url(), pairs)?;
    let access_token = response["access_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if access_token.is_empty() {
        return Err("the provider did not refresh the access token".into());
    }
    let mut refreshed = OAuthSecret {
        access_token,
        refresh_token: response["refresh_token"]
            .as_str()
            .unwrap_or(&secret.refresh_token)
            .to_string(),
        expires_at: token_expiry(response["expires_in"].as_u64()),
        scope: response["scope"]
            .as_str()
            .unwrap_or(&secret.scope)
            .to_string(),
        token_type: response["token_type"]
            .as_str()
            .unwrap_or(&secret.token_type)
            .to_string(),
        ..Default::default()
    };
    if refreshed.refresh_token.is_empty() {
        refreshed.refresh_token = secret.refresh_token.clone();
    }
    Ok(refreshed)
}

pub(crate) fn complete_flow(
    store: &StateStore,
    connector: &Connector,
    flow_state: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<String, String> {
    let Some(provider) = OAuthProvider::for_connector_kind(&connector.kind) else {
        return Err("this connector does not use host-run OAuth".into());
    };
    let pending_bytes = vault(store)?
        .get(&pending_credential_id(flow_state))
        .map_err(|_| "the OAuth sign-in expired; start it again".to_string())?;
    let pending: OAuthSecret = serde_json::from_slice(&pending_bytes)
        .map_err(|_| "the OAuth sign-in expired; start it again".to_string())?;
    if pending.verifier.is_empty() {
        return Err("the OAuth sign-in expired; start it again".into());
    }
    let mut secret = exchange_code(provider, code, redirect_uri, &pending.verifier)?;
    let account = account_label(provider, &secret.access_token).unwrap_or_default();
    secret.scope = provider.scopes().into();
    write_secret(store, &connector.id, &secret)?;
    if let Ok(vault) = vault(store) {
        let _ = vault.delete(&pending_credential_id(flow_state));
    }
    Ok(account)
}

fn access_token(
    store: &StateStore,
    connector: &Connector,
) -> Result<(OAuthProvider, String), String> {
    let Some(provider) = OAuthProvider::for_connector_kind(&connector.kind) else {
        return Err("this connector does not use host-run OAuth".into());
    };
    let mut secret = read_secret(store, &connector.id)
        .map_err(|_| format!("{} is not connected", connector.name))?;
    if secret.access_token.is_empty() {
        return Err(format!("{} is not connected", connector.name));
    }
    if secret.expires_at != 0 && secret.expires_at <= now_millis() {
        secret = refresh_secret(provider, &secret)?;
        write_secret(store, &connector.id, &secret)?;
    }
    Ok((provider, secret.access_token.clone()))
}

/// Host-internal access to a managed connector token. The bytes stay inside
/// the host process; callers use them for provider polling and never persist
/// or return them.
pub(crate) fn connector_access_token(
    store: &StateStore,
    connector: &Connector,
) -> Result<String, String> {
    access_token(store, connector).map(|(_, token)| {
        glass_redaction::register_exact_secret(&token);
        token
    })
}

/// Vault key used for one managed connector's OAuth secret.
pub(crate) fn oauth_credential_id(connector_id: &str) -> String {
    credential_id(connector_id)
}

fn authorized_json(
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let mut request = oauth_http()?
        .request(method, url)
        .header(reqwest::header::ACCEPT, "application/json")
        .bearer_auth(token);
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
    }
    let response = request
        .send()
        .map_err(|error| format!("the provider could not be reached: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|error| format!("the provider response could not be read: {error}"))?;
    let parsed: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let detail = parsed["message"]
            .as_str()
            .or_else(|| parsed["error"]["message"].as_str())
            .or_else(|| parsed["error_description"].as_str())
            .unwrap_or("the provider rejected the request");
        return Err(glass_redaction::redact_text(
            &detail.chars().take(MAX_API_ERROR_CHARS).collect::<String>(),
        ));
    }
    Ok(parsed)
}

fn account_label(provider: OAuthProvider, token: &str) -> Result<String, String> {
    let (url, extractor): (&str, fn(&Value) -> Option<String>) =
        if provider == OAuthProvider::GitHub {
            ("https://api.github.com/user", |value| {
                value["login"].as_str().map(str::to_owned)
            })
        } else {
            (
                "https://openidconnect.googleapis.com/v1/userinfo",
                |value| {
                    value["email"]
                        .as_str()
                        .or_else(|| value["name"].as_str())
                        .map(str::to_owned)
                },
            )
        };
    let value = authorized_json(reqwest::Method::GET, url, token, None)?;
    Ok(extractor(&value).unwrap_or_default())
}

fn bounded_string(value: &str) -> String {
    value.chars().take(MAX_TEXT_CHARS).collect()
}

fn bounded_json(value: Value) -> String {
    glass_redaction::redact_text(&bounded_string(&value.to_string()))
}

fn arg<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    let value = arguments[key].as_str().unwrap_or_default().trim();
    if value.is_empty() {
        return Err(format!("{key} is required"));
    }
    if value.len() > 4096 || value.bytes().any(|byte| byte < 32) {
        return Err(format!("{key} is invalid"));
    }
    Ok(value)
}

fn optional_arg<'a>(arguments: &'a Value, key: &str, default: &'a str) -> &'a str {
    arguments[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default)
}

fn limit(arguments: &Value, default: u64, maximum: u64) -> u64 {
    arguments["limit"]
        .as_u64()
        .unwrap_or(default)
        .clamp(1, maximum)
}

fn path_segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn github_api(path: &str) -> String {
    format!("https://api.github.com{path}")
}

fn trim_github_pull(value: &Value) -> Value {
    json!({
        "number": value["number"],
        "title": value["title"],
        "state": value["state"],
        "draft": value["draft"],
        "user": value["user"]["login"],
        "head": value["head"]["ref"],
        "base": value["base"]["ref"],
        "mergeable": value["mergeable"],
        "htmlUrl": value["html_url"],
        "body": value["body"].as_str().map(|body| body.chars().take(4000).collect::<String>()),
        "createdAt": value["created_at"],
        "updatedAt": value["updated_at"],
    })
}

fn call_github(tool: &str, arguments: &Value, token: &str) -> Result<String, String> {
    let get = |path: String| authorized_json(reqwest::Method::GET, &github_api(&path), token, None);
    let result = match tool {
        "search_repositories" => {
            let query = arg(arguments, "query")?;
            let count = limit(arguments, 10, 30);
            let value = get(format!(
                "/search/repositories?q={}&per_page={count}",
                url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
            ))?;
            let items = value["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|repo| {
                    json!({
                        "fullName": repo["full_name"],
                        "description": repo["description"],
                        "htmlUrl": repo["html_url"],
                        "private": repo["private"],
                        "defaultBranch": repo["default_branch"],
                        "updatedAt": repo["updated_at"],
                        "stars": repo["stargazers_count"],
                    })
                })
                .collect::<Vec<_>>();
            json!({"repositories": items})
        }
        "list_notifications" => {
            let count = limit(arguments, 10, 30);
            let value = get(format!("/notifications?per_page={count}"))?;
            let items = value
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    json!({
                        "id": item["id"],
                        "title": item["subject"]["title"],
                        "type": item["subject"]["type"],
                        "reason": item["reason"],
                        "repository": item["repository"]["full_name"],
                        "unread": item["unread"],
                        "updatedAt": item["updated_at"],
                    })
                })
                .collect::<Vec<_>>();
            json!({"notifications": items})
        }
        "list_pull_requests" => {
            let owner = arg(arguments, "owner")?;
            let repo = arg(arguments, "repo")?;
            let state = optional_arg(arguments, "state", "open");
            let count = limit(arguments, 10, 30);
            let value = get(format!(
                "/repos/{}/{}/pulls?state={}&per_page={count}",
                path_segment(owner),
                path_segment(repo),
                path_segment(state)
            ))?;
            let items = value
                .as_array()
                .into_iter()
                .flatten()
                .map(trim_github_pull)
                .collect::<Vec<_>>();
            json!({"pullRequests": items})
        }
        "get_pull_request" => {
            let owner = arg(arguments, "owner")?;
            let repo = arg(arguments, "repo")?;
            let number = arguments["number"].as_u64().ok_or("number is required")?;
            let value = get(format!(
                "/repos/{}/{}/pulls/{number}",
                path_segment(owner),
                path_segment(repo)
            ))?;
            trim_github_pull(&value)
        }
        "list_ci_runs" => {
            let owner = arg(arguments, "owner")?;
            let repo = arg(arguments, "repo")?;
            let count = limit(arguments, 10, 30);
            let branch = optional_arg(arguments, "branch", "");
            let branch_query = if branch.is_empty() {
                String::new()
            } else {
                format!("&branch={}", path_segment(branch))
            };
            let value = get(format!(
                "/repos/{}/{}/actions/runs?per_page={count}{branch_query}",
                path_segment(owner),
                path_segment(repo)
            ))?;
            let items = value["workflow_runs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|run| {
                    json!({
                        "id": run["id"],
                        "name": run["name"],
                        "status": run["status"],
                        "conclusion": run["conclusion"],
                        "event": run["event"],
                        "headBranch": run["head_branch"],
                        "headSha": run["head_sha"],
                        "htmlUrl": run["html_url"],
                        "createdAt": run["created_at"],
                        "updatedAt": run["updated_at"],
                    })
                })
                .collect::<Vec<_>>();
            json!({"workflowRuns": items})
        }
        "create_issue" | "create_issue_comment" => {
            let owner = arg(arguments, "owner")?;
            let repo = arg(arguments, "repo")?;
            let body = arg(arguments, "body")?;
            let (url, payload) = if tool == "create_issue" {
                let title = arg(arguments, "title")?;
                (
                    format!(
                        "/repos/{}/{}/issues",
                        path_segment(owner),
                        path_segment(repo)
                    ),
                    json!({"title":title,"body":body}),
                )
            } else {
                let number = arguments["number"].as_u64().ok_or("number is required")?;
                (
                    format!(
                        "/repos/{}/{}/issues/{number}/comments",
                        path_segment(owner),
                        path_segment(repo)
                    ),
                    json!({"body":body}),
                )
            };
            authorized_json(
                reqwest::Method::POST,
                &github_api(&url),
                token,
                Some(payload),
            )?
        }
        _ => return Err(format!("unknown GitHub connector tool `{tool}`")),
    };
    Ok(bounded_json(result))
}

fn drive_file_projection(file: &Value) -> Value {
    json!({
        "id": file["id"],
        "name": file["name"],
        "mimeType": file["mimeType"],
        "modifiedTime": file["modifiedTime"],
        "size": file["size"],
        "webViewLink": file["webViewLink"],
        "owners": file["owners"].as_array().into_iter().flatten().map(|owner| owner["emailAddress"].clone()).collect::<Vec<_>>(),
    })
}

const DRIVE_FILE_FIELDS: &str = "files(id,name,mimeType,modifiedTime,size,webViewLink,owners(emailAddress,displayName)),nextPageToken";

fn call_drive(
    store: &StateStore,
    connector: &Connector,
    tool: &str,
    arguments: &Value,
    token: &str,
) -> Result<String, String> {
    let result = match tool {
        "list_files" => {
            let query = optional_arg(arguments, "query", "");
            let count = limit(arguments, 10, 50);
            let mut q = "trashed=false".to_string();
            if !query.is_empty() {
                let escaped = query.replace('\\', "\\\\").replace('\'', "\\'");
                q.push_str(&format!(" and (name contains '{escaped}')"));
            }
            let url = format!(
                "https://www.googleapis.com/drive/v3/files?q={}&pageSize={count}&fields={}",
                url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>(),
                url::form_urlencoded::byte_serialize(DRIVE_FILE_FIELDS.as_bytes())
                    .collect::<String>()
            );
            let value = authorized_json(reqwest::Method::GET, &url, token, None)?;
            let files = value["files"]
                .as_array()
                .into_iter()
                .flatten()
                .map(drive_file_projection)
                .collect::<Vec<_>>();
            json!({"files":files,"nextPageToken":value["nextPageToken"]})
        }
        "get_file" => {
            let id = arg(arguments, "fileId")?;
            let fields =
                "id,name,mimeType,modifiedTime,size,webViewLink,owners(emailAddress,displayName)";
            let url = format!(
                "https://www.googleapis.com/drive/v3/files/{}?fields={}",
                path_segment(id),
                url::form_urlencoded::byte_serialize(fields.as_bytes()).collect::<String>()
            );
            let value = authorized_json(reqwest::Method::GET, &url, token, None)?;
            drive_file_projection(&value)
        }
        "read_file" => {
            let id = arg(arguments, "fileId")?;
            let meta_url = format!(
                "https://www.googleapis.com/drive/v3/files/{}?fields=id,name,mimeType",
                path_segment(id)
            );
            let meta = authorized_json(reqwest::Method::GET, &meta_url, token, None)?;
            let mime = meta["mimeType"].as_str().unwrap_or_default();
            let export = mime.starts_with("application/vnd.google-apps.");
            let url = if export {
                let export_mime = if mime == "application/vnd.google-apps.spreadsheet" {
                    "text/csv"
                } else {
                    "text/plain"
                };
                format!(
                    "https://www.googleapis.com/drive/v3/files/{}/export?mimeType={}",
                    path_segment(id),
                    path_segment(export_mime)
                )
            } else {
                format!(
                    "https://www.googleapis.com/drive/v3/files/{}?alt=media",
                    path_segment(id)
                )
            };
            let mut response = oauth_http()?
                .get(url)
                .bearer_auth(token)
                .send()
                .map_err(|error| format!("the provider could not be reached: {error}"))?;
            if !response.status().is_success() {
                return Err("the file could not be read".into());
            }
            let mut bytes = Vec::new();
            response
                .by_ref()
                .take(128 * 1024)
                .read_to_end(&mut bytes)
                .map_err(|error| format!("the file could not be read: {error}"))?;
            json!({
                "file": drive_file_projection(&meta),
                "content": bounded_string(&String::from_utf8_lossy(&bytes)),
                "truncated": bytes.len() >= 128 * 1024,
            })
        }
        "upload_file" => {
            let name = arg(arguments, "name")?;
            let mime = optional_arg(arguments, "mimeType", "text/plain");
            if mime.len() > 128 || mime.bytes().any(|byte| byte < 32) {
                return Err("mimeType is invalid".into());
            }
            let content = arguments["content"].as_str().ok_or("content is required")?;
            if content.len() > MAX_UPLOAD_BYTES {
                return Err("content is larger than the 4 MiB connector upload limit".into());
            }
            let parent = optional_arg(arguments, "parentId", "");
            let mut metadata = json!({"name":name,"mimeType":mime});
            if !parent.is_empty() {
                metadata["parents"] = json!([parent]);
            }
            let boundary = format!("glass-marble-{}", crate::next_request_id());
            let mut body = Vec::new();
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: {mime}\r\n\r\n",
                    metadata
                )
                .as_bytes(),
            );
            body.extend_from_slice(content.as_bytes());
            body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            let response = oauth_http()?
                .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,name,mimeType,webViewLink,modifiedTime,size")
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, format!("multipart/related; boundary={boundary}"))
                .body(body)
                .send()
                .map_err(|error| format!("the provider could not be reached: {error}"))?;
            if !response.status().is_success() {
                return Err("the file could not be uploaded".into());
            }
            let text = response
                .text()
                .map_err(|error| format!("the upload response could not be read: {error}"))?;
            serde_json::from_str(&text).unwrap_or_else(|_| json!({"uploaded":true}))
        }
        _ => return Err(format!("unknown Google Drive connector tool `{tool}`")),
    };
    let _ = (store, connector);
    Ok(glass_redaction::redact_text(&bounded_string(
        &result.to_string(),
    )))
}

fn header_value(headers: &Value, wanted: &str) -> String {
    headers
        .as_array()
        .into_iter()
        .flatten()
        .find(|header| {
            header["name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        })
        .and_then(|header| header["value"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn decode_base64url_text(value: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(value))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn gmail_body(part: &Value) -> String {
    if let Some(data) = part["body"]["data"].as_str()
        && matches!(
            part["mimeType"].as_str(),
            Some("text/plain") | Some("text/html")
        )
    {
        let mut text = decode_base64url_text(data);
        if part["mimeType"].as_str() == Some("text/html") {
            text = text
                .replace('<', " <")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
        }
        if !text.trim().is_empty() {
            return bounded_string(&text);
        }
    }
    part["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(gmail_body)
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn encode_header(value: &str) -> Result<String, String> {
    if value.len() > 998 || value.bytes().any(|byte| matches!(byte, b'\r' | b'\n')) {
        return Err("email headers are invalid".into());
    }
    if value.is_ascii() {
        Ok(value.to_string())
    } else {
        Ok(format!(
            "=?UTF-8?B?{}?=",
            base64::engine::general_purpose::STANDARD.encode(value)
        ))
    }
}

fn valid_address_list(value: &str) -> Result<(), String> {
    if value.len() > 2048 || value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
        return Err("email recipients are invalid".into());
    }
    Ok(())
}

fn gmail_raw_message(arguments: &Value) -> Result<String, String> {
    let to = arg(arguments, "to")?;
    valid_address_list(to)?;
    let subject = arg(arguments, "subject")?;
    let body = arguments["body"].as_str().ok_or("body is required")?;
    if body.len() > 128 * 1024 {
        return Err("body is too large".into());
    }
    let cc = optional_arg(arguments, "cc", "");
    let bcc = optional_arg(arguments, "bcc", "");
    valid_address_list(cc)?;
    valid_address_list(bcc)?;
    let mut raw = format!(
        "To: {to}\r\nSubject: {}\r\nContent-Type: text/plain; charset=\"UTF-8\"\r\nMIME-Version: 1.0\r\n",
        encode_header(subject)?
    );
    if !cc.is_empty() {
        raw.push_str(&format!("Cc: {cc}\r\n"));
    }
    if !bcc.is_empty() {
        raw.push_str(&format!("Bcc: {bcc}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn call_gmail(tool: &str, arguments: &Value, token: &str) -> Result<String, String> {
    let base = "https://gmail.googleapis.com/gmail/v1/users/me";
    let result = match tool {
        "list_messages" => {
            let query = optional_arg(arguments, "q", "");
            let count = limit(arguments, 10, 30);
            let query_part = if query.is_empty() {
                String::new()
            } else {
                format!(
                    "&q={}",
                    url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
                )
            };
            let value = authorized_json(
                reqwest::Method::GET,
                &format!("{base}/messages?maxResults={count}{query_part}"),
                token,
                None,
            )?;
            let mut messages = Vec::new();
            for item in value["messages"].as_array().into_iter().flatten().take(10) {
                let id = item["id"].as_str().unwrap_or_default();
                if id.is_empty() {
                    continue;
                }
                let detail = authorized_json(
                    reqwest::Method::GET,
                    &format!(
                        "{base}/messages/{}?format=metadata&metadataHeaders=Subject&metadataHeaders=From&metadataHeaders=Date",
                        path_segment(id)
                    ),
                    token,
                    None,
                )?;
                let headers = &detail["payload"]["headers"];
                messages.push(json!({
                    "id": detail["id"],
                    "threadId": detail["threadId"],
                    "snippet": detail["snippet"],
                    "subject": header_value(headers, "Subject"),
                    "from": header_value(headers, "From"),
                    "date": header_value(headers, "Date"),
                    "labelIds": detail["labelIds"],
                }));
            }
            json!({"messages":messages,"nextPageToken":value["nextPageToken"]})
        }
        "get_message" => {
            let id = arg(arguments, "id")?;
            let detail = authorized_json(
                reqwest::Method::GET,
                &format!("{base}/messages/{}?format=full", path_segment(id)),
                token,
                None,
            )?;
            let headers = &detail["payload"]["headers"];
            json!({
                "id": detail["id"],
                "threadId": detail["threadId"],
                "subject": header_value(headers, "Subject"),
                "from": header_value(headers, "From"),
                "to": header_value(headers, "To"),
                "date": header_value(headers, "Date"),
                "snippet": detail["snippet"],
                "body": gmail_body(&detail["payload"]),
            })
        }
        "send_email" | "create_draft" => {
            let raw = gmail_raw_message(arguments)?;
            let (path, payload) = if tool == "send_email" {
                (format!("{base}/messages/send"), json!({"raw":raw}))
            } else {
                (format!("{base}/drafts"), json!({"message":{"raw":raw}}))
            };
            authorized_json(reqwest::Method::POST, &path, token, Some(payload))?
        }
        _ => return Err(format!("unknown Gmail connector tool `{tool}`")),
    };
    Ok(bounded_json(result))
}

fn calendar_time(value: &str) -> Value {
    if value.contains('T') {
        json!({"dateTime":value})
    } else {
        json!({"date":value})
    }
}

fn calendar_event_projection(event: &Value) -> Value {
    json!({
        "id": event["id"],
        "summary": event["summary"],
        "description": event["description"].as_str().map(|text| text.chars().take(2000).collect::<String>()),
        "location": event["location"],
        "start": event["start"],
        "end": event["end"],
        "status": event["status"],
        "htmlLink": event["htmlLink"],
        "attendees": event["attendees"].as_array().into_iter().flatten().map(|person| json!({"email":person["email"],"responseStatus":person["responseStatus"]})).collect::<Vec<_>>(),
    })
}

fn call_calendar(tool: &str, arguments: &Value, token: &str) -> Result<String, String> {
    let result = match tool {
        "list_events" => {
            let calendar = optional_arg(arguments, "calendarId", "primary");
            let count = limit(arguments, 10, 50);
            let time_min = optional_arg(arguments, "timeMin", "");
            let time_max = optional_arg(arguments, "timeMax", "");
            let mut pairs = vec![
                ("maxResults".to_string(), count.to_string()),
                ("singleEvents".to_string(), "true".to_string()),
                ("orderBy".to_string(), "startTime".to_string()),
            ];
            if !time_min.is_empty() {
                pairs.push(("timeMin".into(), time_min.into()));
            }
            if !time_max.is_empty() {
                pairs.push(("timeMax".into(), time_max.into()));
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs)
                .finish();
            let value = authorized_json(
                reqwest::Method::GET,
                &format!(
                    "https://www.googleapis.com/calendar/v3/calendars/{}/events?{query}",
                    path_segment(calendar)
                ),
                token,
                None,
            )?;
            let events = value["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(calendar_event_projection)
                .collect::<Vec<_>>();
            json!({"events":events,"nextPageToken":value["nextPageToken"]})
        }
        "create_event" => {
            let calendar = optional_arg(arguments, "calendarId", "primary");
            let summary = arg(arguments, "summary")?;
            let start = arg(arguments, "start")?;
            let end = arg(arguments, "end")?;
            let description = optional_arg(arguments, "description", "");
            let attendees = optional_arg(arguments, "attendees", "");
            valid_address_list(attendees)?;
            let attendees = attendees
                .split(',')
                .map(str::trim)
                .filter(|email| !email.is_empty())
                .map(|email| json!({"email":email}))
                .collect::<Vec<_>>();
            let payload = json!({
                "summary": summary,
                "description": description,
                "start": calendar_time(start),
                "end": calendar_time(end),
                "attendees": attendees,
            });
            authorized_json(
                reqwest::Method::POST,
                &format!(
                    "https://www.googleapis.com/calendar/v3/calendars/{}/events",
                    path_segment(calendar)
                ),
                token,
                Some(payload),
            )
            .map(|event| calendar_event_projection(&event))?
        }
        _ => return Err(format!("unknown Google Calendar connector tool `{tool}`")),
    };
    Ok(bounded_json(result))
}

pub(crate) fn clear_pending_secret(store: &StateStore, flow_state: &str) {
    if let Ok(vault) = vault(store) {
        let _ = vault.delete(&pending_credential_id(flow_state));
    }
}

pub(crate) fn clear_connection_secret(store: &StateStore, connector_id: &str) {
    if let Ok(vault) = vault(store) {
        let _ = vault.delete(&credential_id(connector_id));
    }
}

pub(crate) fn test_connection(
    store: &StateStore,
    connector: &Connector,
) -> Result<Vec<ConnectorTool>, String> {
    let tools = tool_definitions(&connector.kind);
    if tools.is_empty() {
        return Err("this connector does not use host-run OAuth".into());
    }
    let (provider, token) = access_token(store, connector)?;
    let _account = account_label(provider, &token)?;
    Ok(tools)
}

pub(crate) fn call_connector_tool(
    store: &StateStore,
    connector: &Connector,
    tool: &str,
    arguments: &Value,
) -> Result<Option<String>, String> {
    if !supports_connector(connector) {
        return Ok(None);
    }
    let (provider, token) = access_token(store, connector)?;
    let result = match provider {
        OAuthProvider::GitHub => call_github(tool, arguments, &token),
        OAuthProvider::GoogleDrive => call_drive(store, connector, tool, arguments, &token),
        OAuthProvider::Gmail => call_gmail(tool, arguments, &token),
        OAuthProvider::GoogleCalendar => call_calendar(tool, arguments, &token),
    }?;
    Ok(Some(result))
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type":"object",
        "properties":properties,
        "required":required,
        "additionalProperties":false,
    })
}

fn string_schema(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn integer_schema(description: &str) -> Value {
    json!({"type":"integer","description":description,"minimum":1})
}

pub(crate) fn tool_definitions(kind: &str) -> Vec<ConnectorTool> {
    let mut tools = Vec::new();
    let mut push = |name: &str, description: &str, input_schema: Value| {
        tools.push(ConnectorTool {
            name: name.into(),
            description: description.into(),
            input_schema,
        });
    };
    match OAuthProvider::for_connector_kind(kind) {
        Some(OAuthProvider::GitHub) => {
            push(
                "search_repositories",
                "Search GitHub repositories.",
                schema(
                    json!({"query":string_schema("GitHub repository search query"),"limit":integer_schema("maximum results")}),
                    &["query"],
                ),
            );
            push(
                "list_notifications",
                "List the account's recent GitHub notifications.",
                schema(json!({"limit":integer_schema("maximum results")}), &[]),
            );
            push(
                "list_pull_requests",
                "List pull requests in one repository.",
                schema(
                    json!({"owner":string_schema("repository owner"),"repo":string_schema("repository name"),"state":string_schema("open, closed, or all"),"limit":integer_schema("maximum results")}),
                    &["owner", "repo"],
                ),
            );
            push(
                "get_pull_request",
                "Read one pull request.",
                schema(
                    json!({"owner":string_schema("repository owner"),"repo":string_schema("repository name"),"number":integer_schema("pull request number")}),
                    &["owner", "repo", "number"],
                ),
            );
            push(
                "list_ci_runs",
                "List recent GitHub Actions workflow runs.",
                schema(
                    json!({"owner":string_schema("repository owner"),"repo":string_schema("repository name"),"branch":string_schema("optional branch"),"limit":integer_schema("maximum results")}),
                    &["owner", "repo"],
                ),
            );
            push(
                "create_issue",
                "Create a GitHub issue.",
                schema(
                    json!({"owner":string_schema("repository owner"),"repo":string_schema("repository name"),"title":string_schema("issue title"),"body":string_schema("issue body")}),
                    &["owner", "repo", "title", "body"],
                ),
            );
            push(
                "create_issue_comment",
                "Comment on a GitHub issue or pull request.",
                schema(
                    json!({"owner":string_schema("repository owner"),"repo":string_schema("repository name"),"number":integer_schema("issue or pull request number"),"body":string_schema("comment body")}),
                    &["owner", "repo", "number", "body"],
                ),
            );
        }
        Some(OAuthProvider::GoogleDrive) => {
            push(
                "list_files",
                "List Google Drive files, optionally matching a file-name query.",
                schema(
                    json!({"query":string_schema("optional file-name query"),"limit":integer_schema("maximum results")}),
                    &[],
                ),
            );
            push(
                "get_file",
                "Read metadata for one Google Drive file.",
                schema(
                    json!({"fileId":string_schema("Drive file id")}),
                    &["fileId"],
                ),
            );
            push(
                "read_file",
                "Read text from one Google Drive file or Google document, bounded to 12k characters in the result.",
                schema(
                    json!({"fileId":string_schema("Drive file id")}),
                    &["fileId"],
                ),
            );
            push(
                "upload_file",
                "Upload a small text file to Google Drive.",
                schema(
                    json!({"name":string_schema("file name"),"mimeType":string_schema("MIME type"),"content":string_schema("file content"),"parentId":string_schema("optional Drive folder id")}),
                    &["name", "content"],
                ),
            );
        }
        Some(OAuthProvider::Gmail) => {
            push(
                "list_messages",
                "List recent Gmail messages, optionally using a Gmail search query.",
                schema(
                    json!({"q":string_schema("optional Gmail query"),"limit":integer_schema("maximum results")}),
                    &[],
                ),
            );
            push(
                "get_message",
                "Read one Gmail message.",
                schema(json!({"id":string_schema("Gmail message id")}), &["id"]),
            );
            push(
                "send_email",
                "Send email as the connected Gmail account. Use only after the person has approved the exact send.",
                schema(
                    json!({"to":string_schema("comma-separated recipients"),"subject":string_schema("subject"),"body":string_schema("plain text body"),"cc":string_schema("optional cc recipients"),"bcc":string_schema("optional bcc recipients")}),
                    &["to", "subject", "body"],
                ),
            );
            push(
                "create_draft",
                "Create a Gmail draft without sending it.",
                schema(
                    json!({"to":string_schema("comma-separated recipients"),"subject":string_schema("subject"),"body":string_schema("plain text body"),"cc":string_schema("optional cc recipients"),"bcc":string_schema("optional bcc recipients")}),
                    &["to", "subject", "body"],
                ),
            );
        }
        Some(OAuthProvider::GoogleCalendar) => {
            push(
                "list_events",
                "List Google Calendar events in a bounded time range.",
                schema(
                    json!({"calendarId":string_schema("calendar id, default primary"),"timeMin":string_schema("RFC3339 lower bound"),"timeMax":string_schema("RFC3339 upper bound"),"limit":integer_schema("maximum results")}),
                    &[],
                ),
            );
            push(
                "create_event",
                "Create a Google Calendar event.",
                schema(
                    json!({"calendarId":string_schema("calendar id, default primary"),"summary":string_schema("event title"),"start":string_schema("RFC3339 or YYYY-MM-DD start"),"end":string_schema("RFC3339 or YYYY-MM-DD end"),"description":string_schema("event description"),"attendees":string_schema("comma-separated attendee emails")}),
                    &["summary", "start", "end"],
                ),
            );
        }
        None => {}
    }
    tools
}
