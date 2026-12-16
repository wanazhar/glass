//! Marble connector configuration, credential metadata, and MCP invocation.
//!
//! Connector metadata is durable product state. Credential bytes are not: they
//! live only in `vault.rs`. Runtime-facing MCP configuration contains vault
//! references plus a scoped broker ticket, never the credential itself. The
//! trusted bridge resolves references through the host-private broker and then
//! strips the host environment before spawning connector children.

use crate::state::ProductState;
use crate::store::StateStore;
use crate::worker::now_millis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

/// The validated pieces of one connector registration: kind, display name,
/// transport, optional URL and optional credential reference.
pub(crate) type ConnectorInputParts = (
    String,
    String,
    ConnectorTransport,
    Option<String>,
    Option<String>,
);
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MAX_CONNECTORS: usize = 64;
pub const MAX_CREDENTIAL_BYTES: usize = 64 * 1024;
pub const CONNECTOR_CALL_TIMEOUT: Duration = Duration::from_secs(45);

/// Durable metadata for one credential. `secret_ref` is a reference, never a
/// decodable secret, and is safe to return to clients as metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialMetadata {
    pub id: String,
    pub label: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_marble_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Exact normalized origins whose sign-in or checkout forms may be filled
    /// from this record. Empty means the credential is not browser-fillable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<String>,
    pub secret_ref: String,
}

/// Transport configuration accepted by the API. Stdio uses command/args/env;
/// Streamable HTTP uses the connector URL plus optional headers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorTransport {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorAuth {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

impl ConnectorAuth {
    /// The initial state for a connector that has never been tested. The
    /// contract's status set has no "disconnected": a connector that carries
    /// credentials or belongs to an OAuth kind is `required` until it proves
    /// otherwise, and one with nothing to authenticate against is
    /// `not_required`.
    fn initial(kind: &str, credential_ref: Option<&str>) -> Self {
        let needs_auth = credential_ref.is_some()
            || matches!(
                canonical_connector_kind(kind),
                "github" | "googleDrive" | "gmail" | "googleCalendar" | "slack" | "email"
            );
        Self {
            status: if needs_auth {
                "required".into()
            } else {
                "not_required".into()
            },
            account: None,
            message: String::new(),
        }
    }
}

/// Recompute the pre-test auth state after the connector's shape changes, so
/// an update that adds or drops credentials moves the status with them.
pub fn initial_auth_status(connector: &Connector) -> String {
    ConnectorAuth::initial(&connector.kind, connector.credential_ref.as_deref()).status
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorGrant {
    pub id: String,
    pub scope: String,
    pub created_at: u64,
    #[serde(default)]
    pub uses: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub input_schema: Value,
}

/// Durable connector metadata. It deliberately carries no credential bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connector {
    pub id: String,
    pub marble_id: String,
    pub kind: String,
    pub name: String,
    pub enabled: bool,
    pub transport: ConnectorTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub auth: ConnectorAuth,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<ConnectorGrant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ConnectorTool>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_error: String,
}

pub fn credential_ref(id: &str) -> String {
    format!("marble-vault://credentials/{id}")
}

pub fn credential_id_from_ref(reference: &str) -> Option<&str> {
    reference.strip_prefix("marble-vault://credentials/")
}

fn valid_name(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= max
        && value.chars().all(|character| !character.is_control())
}

pub fn validate_scope(scope: &str) -> bool {
    // No "read": classification floors at write, so a read grant could never
    // authorize anything — offering it would be a placebo. The scopes an
    // owner can actually grant are exactly the ones classification produces.
    matches!(scope, "write" | "send" | "delete")
}

pub fn validate_connector_shape(
    input: &Value,
) -> Result<(String, String, ConnectorTransport, Option<String>), String> {
    let kind = input["kind"].as_str().unwrap_or("mcp").trim().to_string();
    let name = input["name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    if !valid_name(&kind, 64) || !valid_name(&name, 160) {
        return Err("connector kind and name are required".into());
    }
    let transport: ConnectorTransport = serde_json::from_value(input["transport"].clone())
        .map_err(|_| "connector transport is invalid".to_string())?;
    if !matches!(
        transport.kind.as_str(),
        "stdio" | "streamable-http" | "oauth"
    ) {
        return Err("connector transport type must be stdio, streamable-http, or oauth".into());
    }
    let url = input["url"]
        .as_str()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    if transport.kind == "oauth" {
        if transport.command.is_some() || !transport.args.is_empty() || url.is_some() {
            return Err("managed OAuth connectors do not take a command or URL".into());
        }
    } else if transport.kind == "stdio" {
        let command = transport.command.as_deref().unwrap_or_default().trim();
        if command.is_empty() || command.len() > 1024 || command.bytes().any(|byte| byte < 32) {
            return Err("stdio connectors require a valid command".into());
        }
        if transport.args.len() > 32
            || transport
                .args
                .iter()
                .any(|arg| arg.len() > 4096 || arg.bytes().any(|byte| byte < 32))
        {
            return Err("stdio connector arguments exceed their bounds".into());
        }
    } else {
        let url = url.as_deref().unwrap_or_default();
        if !url.starts_with("https://")
            && !url.starts_with("http://127.")
            && !url.starts_with("http://localhost")
        {
            return Err("streamable HTTP connectors require HTTPS or a loopback URL".into());
        }
    }
    if transport.env.len() + transport.headers.len() > 32
        || transport
            .env
            .iter()
            .chain(transport.headers.iter())
            .any(|(key, value)| {
                key.len() > 128
                    || value.len() > 4096
                    || key.bytes().any(|byte| !(33..=126).contains(&byte))
            })
    {
        return Err("connector environment or headers exceed their bounds".into());
    }
    let sensitive_key = |key: &str| {
        let normalized: String = key
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        normalized.contains("token")
            || normalized.contains("secret")
            || normalized.contains("password")
            || normalized.contains("apikey")
            || normalized.contains("authorization")
    };
    if transport
        .env
        .iter()
        .chain(transport.headers.iter())
        .any(|(key, value)| {
            sensitive_key(key)
                && credential_id_from_ref(value).is_none()
                && !value.contains("marble-vault://credentials/")
        })
    {
        return Err(
            "credential-valued connector environment and headers must use marble-vault references"
                .into(),
        );
    }
    Ok((kind, name, transport, url))
}

fn bridge_source() -> &'static str {
    include_str!("../../../products/glass-core/extensions/mcp-bridge/mcp_bridge.py")
}

fn data_dir(store: &StateStore) -> Result<PathBuf, String> {
    store
        .data_dir()
        .map(PathBuf::from)
        .ok_or_else(|| "the state store has no data directory".to_string())
}

pub fn ensure_bridge(store: &StateStore) -> Result<PathBuf, String> {
    let path = data_dir(store)?.join("connectors").join("mcp-bridge.py");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(bridge_source()) {
        crate::store::write_durably(&path, bridge_source().as_bytes())
            .map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(path)
}

fn config_dir(store: &StateStore) -> PathBuf {
    data_dir(store)
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("vault")
        .join("mcp")
}

pub fn config_path(store: &StateStore, marble_id: &str) -> PathBuf {
    let safe: String = marble_id
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))
        .map(char::from)
        .collect();
    config_dir(store).join(format!(
        "{}.json",
        if safe.is_empty() {
            "marble"
        } else {
            safe.as_str()
        }
    ))
}

fn server_name(connector_id: &str) -> String {
    let safe: String = connector_id
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect();
    format!("c_{safe}")
}

pub(crate) fn canonical_connector_kind(kind: &str) -> &str {
    match kind {
        "google-drive" | "drive" => "googleDrive",
        "google-calendar" | "calendar" => "googleCalendar",
        other => other,
    }
}

fn inferred_env_key(kind: &str) -> Option<&'static str> {
    match canonical_connector_kind(kind) {
        "github" => Some("GITHUB_TOKEN"),
        "slack" => Some("SLACK_BOT_TOKEN"),
        "gmail" | "googleDrive" | "googleCalendar" | "google" => Some("GOOGLE_ACCESS_TOKEN"),
        "notion" => Some("NOTION_TOKEN"),
        _ => None,
    }
}

fn connector_server_spec(connector: &Connector) -> Value {
    if connector.transport.kind == "streamable-http" {
        let mut headers = connector.transport.headers.clone();
        if let Some(reference) = connector.credential_ref.as_deref()
            && !headers.values().any(|value| value == reference)
        {
            headers.insert("Authorization".into(), format!("Bearer {reference}"));
        }
        return json!({
            "type":"streamable-http",
            "url": connector.url,
            "headers": headers,
        });
    }
    let mut command = Vec::new();
    if let Some(program) = connector.transport.command.as_deref() {
        command.push(Value::String(program.to_string()));
    }
    command.extend(
        connector
            .transport
            .args
            .iter()
            .map(|arg| Value::String(arg.clone())),
    );
    let mut env = connector.transport.env.clone();
    if let Some(reference) = connector.credential_ref.as_deref()
        && !env.values().any(|value| value == reference)
        && let Some(key) = inferred_env_key(&connector.kind)
    {
        env.insert(key.into(), reference.to_string());
    }
    json!({
        "type":"stdio",
        "command": command,
        "env": env,
    })
}

pub(crate) fn scan_credential_references(value: &str, ids: &mut Vec<String>) {
    let mut rest = value;
    while let Some(at) = rest.find("marble-vault://credentials/") {
        rest = &rest[at + "marble-vault://credentials/".len()..];
        let end = rest
            .find(|character: char| {
                !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
            })
            .unwrap_or(rest.len());
        let id = &rest[..end];
        if !id.is_empty() && !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_string());
        }
        rest = &rest[end..];
    }
}

pub(crate) fn credential_references(connector: &Connector) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(reference) = connector.credential_ref.as_deref() {
        scan_credential_references(reference, &mut ids);
    }
    for value in connector
        .transport
        .env
        .values()
        .chain(connector.transport.headers.values())
    {
        scan_credential_references(value, &mut ids);
    }
    ids
}

/// Write the per-Marble MCP config consumed by the trusted bridge. The file
/// is host-private even though it contains no credential values because its
/// broker ticket authorizes brokered disclosure for this connector set.
pub fn refresh_connector_config(
    store: &StateStore,
    state: &ProductState,
    marble_id: &str,
) -> Result<Option<PathBuf>, String> {
    let connectors: Vec<&Connector> = state
        .connectors
        .iter()
        .filter(|connector| {
            connector.marble_id == marble_id
                && connector.enabled
                && connector.transport.kind != "oauth"
        })
        .collect();
    let path = config_path(store, marble_id);
    if connectors.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    let mut servers = serde_json::Map::new();
    let mut grants = serde_json::Map::new();
    let mut native_grants = serde_json::Map::new();
    let mut grant_expiry = serde_json::Map::new();
    let mut credential_ids = Vec::new();
    let mut credential_expiry: std::collections::HashMap<String, u64> =
        std::collections::HashMap::new();
    for connector in connectors {
        servers.insert(server_name(&connector.id), connector_server_spec(connector));
        let scopes: Vec<Value> = connector
            .grants
            .iter()
            .filter(|grant| {
                grant
                    .expires_at
                    .is_none_or(|expires| expires > now_millis())
            })
            .map(|grant| Value::String(grant.scope.clone()))
            .collect();
        // Two views of the same grants. The host's own governed calls answer
        // to `grants`; the long-lived native bridge answers to `nativeGrants`.
        // `send` and `delete` are mandatory-review categories — no static
        // config can represent the per-call review the governed gate applies,
        // so the native surface never carries them at all. A send/delete call
        // is still possible: through glass.connector.call, where the owner
        // reviews it (or their autonomy settings answer it) — the capability
        // is identical, only the silent path is gone.
        let native: Vec<Value> = scopes
            .iter()
            .filter(|scope| !matches!(scope.as_str(), Some("send") | Some("delete")))
            .cloned()
            .collect();
        let expiries: serde_json::Map<String, Value> = connector
            .grants
            .iter()
            .filter_map(|grant| {
                grant
                    .expires_at
                    .map(|expires| (grant.scope.clone(), Value::from(expires)))
            })
            .collect();
        native_grants.insert(server_name(&connector.id), Value::Array(native));
        grant_expiry.insert(server_name(&connector.id), Value::Object(expiries));
        grants.insert(server_name(&connector.id), Value::Array(scopes));
        for id in credential_references(connector) {
            let usable = state
                .credentials
                .iter()
                .find(|credential| credential.id == id)
                .is_some_and(|credential| {
                    credential
                        .expires_at
                        .is_none_or(|expires| expires > now_millis())
                });
            if usable
                && !credential_ids
                    .iter()
                    .any(|existing: &String| existing == &id)
            {
                if let Some(expires) = state
                    .credentials
                    .iter()
                    .find(|credential| credential.id == id)
                    .and_then(|credential| credential.expires_at)
                {
                    credential_expiry.insert(id.clone(), expires);
                }
                credential_ids.push(id);
            }
        }
    }
    // The posture ceiling applies on top of recorded grants: under Observe no
    // connector mutation may run, and since the grant classifier floors at
    // write, no connector call at all. The bridge re-reads this config on
    // every call, so the ceiling reaches even long-lived bridge processes the
    // moment the profile changes and configs regenerate.
    if state.control.profile == crate::control::ControlProfile::Observe {
        for scopes in grants.values_mut().chain(native_grants.values_mut()) {
            *scopes = Value::Array(Vec::new());
        }
    }
    let mut document = json!({
        "servers": servers,
        "grants": grants,
        "nativeGrants": native_grants,
        "grantExpiry": grant_expiry,
        "enforceGrants": true,
        "defer": true,
        "plugins": false,
    });
    if !credential_ids.is_empty() {
        let broker = store
            .connector_broker()
            .ok_or_else(|| "credential broker is unavailable".to_string())?;
        // The ticket itself is the documented in-memory, die-with-the-host
        // ticket: expiry is enforced per credential at serve time, so one
        // expiring credential never takes the healthy ones sharing its ticket
        // down with it — and never gets served past its own expiry.
        let ticket =
            broker.issue_ticket_with_expiry(credential_ids, Duration::ZERO, credential_expiry)?;
        document["vault"] = json!({
            "socket": broker.socket_path(),
            "ticket": ticket,
        });
    }
    crate::vault::write_private(
        &path,
        serde_json::to_string_pretty(&document)
            .map_err(|error| error.to_string())?
            .as_bytes(),
    )
    .map_err(|error| error.to_string())?;
    Ok(Some(path))
}

pub fn refresh_all_connector_configs(
    store: &StateStore,
    state: &ProductState,
) -> Result<(), String> {
    let mut marble_ids: Vec<String> = state
        .connectors
        .iter()
        .map(|connector| connector.marble_id.clone())
        .chain(state.prism.marbles.iter().map(|agent| agent.id.clone()))
        .collect();
    marble_ids.push("marble".into());
    marble_ids.sort();
    marble_ids.dedup();
    for marble_id in marble_ids {
        refresh_connector_config(store, state, &marble_id)?;
    }
    Ok(())
}

/// Core extension specification for one Marble. Empty means there are no
/// enabled connectors and no need to start the bridge in that lane.
pub fn connector_extension(store: &StateStore, marble_id: &str) -> Option<String> {
    let config = config_path(store, marble_id);
    if !config.is_file() {
        return None;
    }
    let bridge = data_dir(store)
        .ok()?
        .join("connectors")
        .join("mcp-bridge.py");
    if !bridge.is_file() {
        return None;
    }
    let command = json!([
        "python3",
        bridge.to_string_lossy(),
        "--config",
        config.to_string_lossy()
    ]);
    Some(command.to_string())
}

fn run_bounded(mut command: Command, timeout: Duration) -> Result<(bool, String, String), String> {
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdout pipe is unavailable".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "stderr pipe is unavailable".to_string())?;
    let out_thread = std::thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        output
    });
    let err_thread = std::thread::spawn(move || {
        let mut output = String::new();
        let _ = stderr.read_to_string(&mut output);
        output
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let _ = child.wait();
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((
        status.is_some_and(|status| status.success()),
        stdout,
        stderr,
    ))
}

fn bridge_output(
    store: &StateStore,
    marble_id: &str,
    operation: &str,
    tool: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let bridge = ensure_bridge(store)?;
    let config = config_path(store, marble_id);
    if !config.is_file() {
        return Err("the connector runtime is not configured for this Marble".into());
    }
    let mut command = Command::new("python3");
    command
        .arg(bridge)
        .arg("--config")
        .arg(config)
        .arg(operation);
    if operation == "--call" {
        command.arg(tool).arg(arguments.to_string());
    }
    let (success, stdout, stderr) = run_bounded(command, CONNECTOR_CALL_TIMEOUT)?;
    let output = stdout.trim();
    if output.is_empty() {
        let detail = stderr
            .lines()
            .next()
            .unwrap_or("the connector bridge produced no output");
        return Err(glass_redaction::redact_text(detail));
    }
    let value: Value = serde_json::from_str(output)
        .map_err(|_| "the connector bridge produced invalid output".to_string())?;
    if !success && value["ok"] != true {
        return Err(glass_redaction::redact_text(
            value["error"]
                .as_str()
                .unwrap_or("the connector bridge failed"),
        ));
    }
    Ok(value)
}

pub fn list_bridge_tools(
    store: &StateStore,
    marble_id: &str,
    connector: &Connector,
) -> Result<Vec<ConnectorTool>, String> {
    let output = bridge_output(store, marble_id, "--list", "", &Value::Null)?;
    if output["ok"] != true {
        return Err(glass_redaction::redact_text(
            output["error"]
                .as_str()
                .unwrap_or("the connector bridge could not list tools"),
        ));
    }
    let server = server_name(&connector.id);
    Ok(output["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tool| tool["server"].as_str() == Some(server.as_str()))
        .take(128)
        .map(|tool| ConnectorTool {
            name: tool["name"].as_str().unwrap_or_default().to_string(),
            description: tool["description"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect(),
            input_schema: tool["inputSchema"].clone(),
        })
        .collect())
}

pub fn call_bridge_tool(
    store: &StateStore,
    marble_id: &str,
    connector: &Connector,
    tool: &str,
    arguments: &Value,
) -> Result<String, String> {
    let full = format!("mcp__{}__{tool}", server_name(&connector.id));
    let output = bridge_output(store, marble_id, "--call", &full, arguments)?;
    if output["ok"] != true {
        return Err(glass_redaction::redact_text(
            output["error"]
                .as_str()
                .or_else(|| output["output"].as_str())
                .unwrap_or("the connector call failed"),
        ));
    }
    let text = output["output"].as_str().unwrap_or_default();
    Ok(glass_redaction::redact_text(text))
}

/// The grant scope one connector tool call requires.
///
/// The classification floor is `write`: a connector is an external service
/// speaking an unconstrained protocol, so nothing it says about itself can
/// prove a call is read-only. The tool's own name and description text —
/// both written by the connector — may only *raise* the requirement. A tool
/// whose text happened to read "list things harmlessly" while deleting every
/// file it touches used to be classified `read` and run under a read grant;
/// that downgrade path is closed here.
pub fn required_connector_scope(tool: &str, description: &str) -> &'static str {
    let normalized = format!("{} {}", tool, description)
        .to_ascii_lowercase()
        .replace(['-', '_'], " ");
    let words: Vec<&str> = normalized.split_whitespace().collect();
    // Prefix matching, not exact words: "deleting" and "removal" must raise
    // the bar exactly like "delete" and "remove". Over-matching only ever
    // raises the required scope, which is the safe direction.
    let starts = |stems: &[&str]| {
        words
            .iter()
            .any(|word| stems.iter().any(|stem| word.starts_with(stem)))
    };
    if starts(&["delet", "remov", "trash", "destroy", "purge"]) {
        "delete"
    } else if starts(&[
        "send", "publish", "post", "share", "repl", "comment", "messag", "email", "upload",
    ]) {
        "send"
    } else {
        "write"
    }
}

pub fn grant_allows(connector: &Connector, scope: &str) -> Option<usize> {
    connector.grants.iter().position(|grant| {
        grant
            .expires_at
            .is_none_or(|expires| expires > now_millis())
            && grant.scope == scope
    })
}

/// Mirror one connector-scoped control grant into connector metadata. The
/// control layer is the authorization source for interactive approvals, while
/// the connector object is what clients render and what the MCP bridge reads.
pub(crate) fn sync_control_grant(state: &mut ProductState, grant: &crate::control::ControlGrant) {
    if grant.scope_kind != crate::control::GrantScopeKind::Connector {
        return;
    }
    let Some((connector_id, scope)) = grant.scope_value.split_once(':') else {
        return;
    };
    if !validate_scope(scope) {
        return;
    }
    if let Some(connector) = state
        .connectors
        .iter_mut()
        .find(|connector| connector.id == connector_id)
    {
        if let Some(existing) = connector
            .grants
            .iter_mut()
            .find(|existing| existing.scope == scope)
        {
            existing.expires_at = grant.expires_at;
        } else {
            connector.grants.push(ConnectorGrant {
                id: format!("connector-grant-{}", crate::next_request_id()),
                scope: scope.to_string(),
                created_at: grant.created_at,
                uses: 0,
                expires_at: grant.expires_at,
            });
        }
        connector.updated_at = now_millis();
    }
}

/// Remove mirrored connector grants whose backing control grant was revoked.
pub(crate) fn remove_control_grant(state: &mut ProductState, grant: &crate::control::ControlGrant) {
    if grant.scope_kind != crate::control::GrantScopeKind::Connector {
        return;
    }
    let Some((connector_id, scope)) = grant.scope_value.split_once(':') else {
        return;
    };
    if let Some(connector) = state
        .connectors
        .iter_mut()
        .find(|connector| connector.id == connector_id)
    {
        connector.grants.retain(|existing| existing.scope != scope);
        connector.updated_at = now_millis();
    }
}

pub fn normalize_credential_origins(value: Option<&Value>) -> Result<Vec<String>, String> {
    let mut origins = Vec::new();
    let Some(value) = value else {
        return Ok(origins);
    };
    if value.is_null() {
        return Ok(origins);
    }
    let entries = value
        .as_array()
        .ok_or_else(|| "credential origins must be an array".to_string())?;
    if entries.len() > 16 {
        return Err("a credential can bind at most sixteen origins".into());
    }
    for entry in entries {
        let origin = entry
            .as_str()
            .ok_or_else(|| "credential origins must be strings".to_string())
            .and_then(crate::accounts::normalize_origin)?;
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins.sort();
    Ok(origins)
}

pub fn new_credential(
    label: &str,
    kind: &str,
    owner_marble_id: Option<String>,
    connector_id: Option<String>,
    expires_at: Option<u64>,
    origins: Vec<String>,
) -> Result<CredentialMetadata, String> {
    if !valid_name(label, 160) || !valid_name(kind, 64) {
        return Err("credential label and kind are required".into());
    }
    let now = now_millis();
    let id = format!("credential-{}", crate::next_request_id());
    Ok(CredentialMetadata {
        secret_ref: credential_ref(&id),
        id,
        label: label.trim().to_string(),
        kind: kind.trim().to_string(),
        owner_marble_id,
        connector_id,
        created_at: now,
        updated_at: now,
        last_used_at: None,
        expires_at,
        origins,
    })
}

pub fn new_connector(
    marble_id: &str,
    kind: &str,
    name: &str,
    transport: ConnectorTransport,
    url: Option<String>,
    credential_ref: Option<String>,
) -> Connector {
    let now = now_millis();
    Connector {
        id: format!("connector-{}", crate::next_request_id()),
        marble_id: marble_id.to_string(),
        kind: kind.into(),
        name: name.into(),
        enabled: true,
        transport,
        url,
        scopes: Vec::new(),
        auth: ConnectorAuth::initial(kind, credential_ref.as_deref()),
        credential_ref,
        grants: Vec::new(),
        tools: Vec::new(),
        created_at: now,
        updated_at: now,
        last_sync_at: None,
        last_error: String::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn initial_auth_status_follows_the_kind_and_the_credential() {
        // The credentialed kinds start out required: they authenticate before
        // they can do anything, so "connected" would be a lie.
        for kind in [
            "github",
            "googleDrive",
            "gmail",
            "googleCalendar",
            "slack",
            "email",
        ] {
            assert_eq!(
                super::ConnectorAuth::initial(kind, None).status,
                "required",
                "{kind} needs auth"
            );
        }
        // Kinds without credentials have nothing to authenticate against.
        for kind in ["mcp", "http", "webhook", "custom"] {
            assert_eq!(
                super::ConnectorAuth::initial(kind, None).status,
                "not_required",
                "{kind} has nothing to authenticate"
            );
        }
        // A credential reference forces the requirement whatever the kind:
        // the connector carries a secret it has not proven yet.
        assert_eq!(
            super::ConnectorAuth::initial("mcp", Some("credential-id")).status,
            "required"
        );
        assert_eq!(
            super::ConnectorAuth::initial("custom", Some("credential-id")).status,
            "required"
        );
    }

    #[test]
    fn google_kind_aliases_keep_auth_and_credential_injection() {
        for kind in ["googleDrive", "google-drive", "drive"] {
            assert_eq!(
                super::ConnectorAuth::initial(kind, None).status,
                "required",
                "{kind} needs auth"
            );
        }
        for kind in ["googleCalendar", "google-calendar", "calendar"] {
            assert_eq!(
                super::ConnectorAuth::initial(kind, None).status,
                "required",
                "{kind} needs auth"
            );
        }

        let mut connector = super::new_connector(
            "marble",
            "googleDrive",
            "Drive",
            super::ConnectorTransport {
                kind: "stdio".into(),
                command: Some("drive-mcp".into()),
                ..Default::default()
            },
            None,
            Some("marble-vault://credentials/credential-1".into()),
        );
        connector.kind = "google-drive".into();
        let spec = super::connector_server_spec(&connector);
        assert_eq!(
            spec["env"]["GOOGLE_ACCESS_TOKEN"],
            "marble-vault://credentials/credential-1"
        );
    }

    #[test]
    fn credential_origins_are_exact_normalized_unique_and_bounded() {
        let origins = super::normalize_credential_origins(Some(&serde_json::json!([
            "https://GitHub.com/login?x=1",
            "github.com",
            "http://localhost:3000/path",
        ])))
        .unwrap();
        assert_eq!(
            origins,
            [
                "http://localhost:3000".to_owned(),
                "https://github.com".to_owned()
            ]
        );
        assert!(
            super::normalize_credential_origins(Some(&serde_json::json!(["https://"]))).is_err()
        );
        assert!(
            super::normalize_credential_origins(Some(&serde_json::json!(["http://example.com"])))
                .is_err()
        );
        assert!(
            super::normalize_credential_origins(Some(&serde_json::json!("https://github.com")))
                .is_err()
        );
        let too_many = serde_json::json!(vec!["github.com"; 17]);
        assert!(super::normalize_credential_origins(Some(&too_many)).is_err());
    }

    #[test]
    fn connector_text_can_only_raise_the_required_scope() {
        // Innocent-looking words in attacker-controlled text never produce a
        // read classification: the floor is write.
        assert_eq!(
            super::required_connector_scope(
                "search_items",
                "search, get and list things harmlessly"
            ),
            "write"
        );
        assert_eq!(
            super::required_connector_scope("get_everything", "read-only viewer"),
            "write"
        );
        // Escalation still works: destructive and external verbs raise the bar.
        assert_eq!(
            super::required_connector_scope("update_record", "removes every record"),
            "delete"
        );
        assert_eq!(
            super::required_connector_scope("comment_on_pr", "posts a reply as the user"),
            "send"
        );
        // A tool whose text reads like a lookup but deletes is still delete —
        // the worst verb wins, never the friendliest.
        assert_eq!(
            super::required_connector_scope("list_files", "list and then delete all files"),
            "delete"
        );
    }
}
