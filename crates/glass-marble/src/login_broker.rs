//! Host-private brokered store for saved browser logins.
//!
//! Saved logins are cookies and localStorage — bearer tokens in every sense —
//! so they live in Marble's AEAD vault, never in plaintext files a browser
//! child, a chat workspace or another marble could read. The browser child
//! handles the bytes transiently to capture or restore them, but persistence
//! goes through this broker: the child presents a scoped ticket over a
//! host-private Unix socket and the broker validates and vaults exactly one
//! record. Tickets, socket paths and payloads are never written to logs,
//! tool results or diagnostics; the vault's own exact-value redaction covers
//! every byte stored here.
//!
//! Tickets are scoped to one marble/profile namespace, so parallel marbles
//! cannot read each other's saved logins even if a ticket leaks within the
//! host: a ticket only ever names its own scope's records.

use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::vault::Vault;

const SOCKET_FILE: &str = "login-broker.sock";
/// A scope holds at most this many named logins; the index stays small and a
/// runaway browser cannot fill the vault.
const MAX_LOGINS_PER_SCOPE: usize = 64;
/// The serialized payload bound matches exactly what one vault record holds.
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_COOKIES: usize = 180;
const MAX_STORAGE_KEYS: usize = 256;
/// One save request carries at most the payload plus framing.
const MAX_REQUEST_BYTES: usize = MAX_PAYLOAD_BYTES + 4096;

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| "secure randomness is unavailable".to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn sha256_hex(text: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The login name rules are exactly the ones the browser side has always
/// enforced for its files, so existing saved names remain valid.
/// One strictly-shaped http(s) origin: real URL parse, host present, no
/// credentials or path, exact serialization match. `starts_with("http")`
/// would accept `http`, `httpsevil` and other malformed values; anything
/// outside the exact shape fails closed here.
fn strict_origin(input: &str) -> Option<String> {
    if input.len() > 256 || input.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = url::Url::parse(input).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    (origin == input).then_some(origin)
}

/// The payload url must be a bounded http(s) URL whose origin is exactly the
/// saved origin: the cookies/localStorage snapshot is only meaningful for the
/// origin it was captured on.
fn strict_url_matches_origin(url: &str, origin: &str) -> bool {
    if url.is_empty() || url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return false;
    }
    parsed.origin().ascii_serialization() == origin
}

fn valid_login_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('.')
}

fn scope_hex(scope: &str) -> String {
    sha256_hex(scope)[..16].to_owned()
}

fn record_id(scope: &str, name: &str) -> String {
    format!("login-{}-{}", scope_hex(scope), &sha256_hex(name)[..32])
}

fn index_id(scope: &str) -> String {
    format!("login-index-{}", scope_hex(scope))
}

struct LoginTicket {
    scope: String,
    expires_at: u64,
}

/// Validate one login payload exactly as stored: shape, bounds and origin.
/// Returns the canonical serialized bytes to vault. Anything outside the
/// schema is refused closed; error text never carries payload content.
fn validate_payload(payload: &Value) -> Result<Vec<u8>, String> {
    let object = payload
        .as_object()
        .ok_or_else(|| "login payload is not an object".to_string())?;
    let origin = payload["origin"]
        .as_str()
        .and_then(strict_origin)
        .ok_or_else(|| "login payload has no valid origin".to_string())?;
    let url = payload["url"]
        .as_str()
        .filter(|url| strict_url_matches_origin(url, &origin))
        .ok_or_else(|| "login payload has no valid url".to_string())?;
    let cookies = payload["cookies"]
        .as_array()
        .filter(|cookies| cookies.len() <= MAX_COOKIES)
        .ok_or_else(|| "login payload cookies are invalid".to_string())?;
    if !cookies.iter().all(|cookie| {
        cookie.is_object() && cookie["name"].is_string() && cookie["value"].is_string()
    }) {
        return Err("login payload cookies are invalid".into());
    }
    let storage = payload["storage"]
        .as_object()
        .filter(|storage| storage.len() <= MAX_STORAGE_KEYS)
        .ok_or_else(|| "login payload storage is invalid".to_string())?;
    if !storage
        .iter()
        .all(|(key, value)| key.len() <= 256 && value.is_string())
    {
        return Err("login payload storage is invalid".into());
    }
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "url" | "origin" | "cookies" | "storage" | "name"
        )
    }) {
        return Err("login payload carries unknown fields".into());
    }
    let canonical = serde_json::json!({
        "url": url,
        "origin": origin,
        "cookies": cookies,
        "storage": storage,
    });
    let bytes = canonical.to_string().into_bytes();
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err("login payload is too large".into());
    }
    Ok(bytes)
}

/// Scoped ticket broker persisting browser logins into the AEAD vault.
pub struct LoginBroker {
    socket: PathBuf,
    tickets: Arc<Mutex<HashMap<String, LoginTicket>>>,
}

impl LoginBroker {
    /// Start the broker beside the vault broker socket, inside the vault's
    /// host-private root so the socket inherits owner-only placement.
    pub fn start(vault: Arc<Vault>) -> Result<Self, String> {
        let socket = vault.root().join(SOCKET_FILE);
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| error.to_string())?;
        }
        let broker = Self {
            socket,
            tickets: Arc::new(Mutex::new(HashMap::new())),
        };
        let tickets = Arc::clone(&broker.tickets);
        std::thread::Builder::new()
            .name("glass-marble-login-broker".into())
            .spawn(move || {
                // Index read-modify-write is serialized across all clients:
                // concurrent lanes of one marble must not lose each other's
                // save or delete.
                let index_lock: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
                for stream in listener.incoming() {
                    let Ok(stream) = stream else {
                        continue;
                    };
                    let vault = Arc::clone(&vault);
                    let tickets = Arc::clone(&tickets);
                    let index_lock = Arc::clone(&index_lock);
                    std::thread::spawn(move || {
                        handle_client(stream, vault, tickets, index_lock);
                    });
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(broker)
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Issue one ticket scoped to a single marble/profile namespace. Browser
    /// children are long-lived, so the ticket carries no expiry; it lives
    /// only in broker memory and dies with the host exactly like connector
    /// tickets.
    pub fn issue_ticket(&self, scope: &str) -> Result<String, String> {
        if scope.is_empty() || scope.len() > 128 {
            return Err("a login broker scope is nonempty and bounded".into());
        }
        let token = random_token()?;
        glass_redaction::register_exact_secret(&token);
        let mut tickets = self
            .tickets
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        tickets.insert(
            token.clone(),
            LoginTicket {
                scope: scope.to_owned(),
                expires_at: 0,
            },
        );
        Ok(token)
    }
}

fn ticket_scope(tickets: &Arc<Mutex<HashMap<String, LoginTicket>>>, token: &str) -> Option<String> {
    let mut tickets = tickets.lock().unwrap_or_else(|error| error.into_inner());
    let now = now_millis();
    tickets.retain(|_, ticket| ticket.expires_at == 0 || ticket.expires_at > now);
    tickets.get(token).map(|ticket| ticket.scope.clone())
}

fn read_index(vault: &Vault, scope: &str) -> HashMap<String, String> {
    let Ok(bytes) = vault.get(&index_id(scope)) else {
        return HashMap::new();
    };
    let Ok(index) = serde_json::from_slice::<Value>(&bytes) else {
        return HashMap::new();
    };
    index
        .as_object()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(name, origin)| Some((name.clone(), origin.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn write_index(vault: &Vault, scope: &str, index: &HashMap<String, String>) -> Result<(), String> {
    if index.is_empty() {
        return vault.delete(&index_id(scope));
    }
    let bytes = serde_json::to_vec(index).map_err(|error| error.to_string())?;
    vault.put(&index_id(scope), &bytes)
}

fn respond(stream: &mut UnixStream, value: Value) {
    let _ = stream.write_all(value.to_string().as_bytes());
    let _ = stream.write_all(b"\n");
}

fn refused(stream: &mut UnixStream, error: &str) {
    respond(stream, serde_json::json!({"ok": false, "error": error}));
}

fn handle_client(
    mut stream: UnixStream,
    vault: Arc<Vault>,
    tickets: Arc<Mutex<HashMap<String, LoginTicket>>>,
    index_lock: Arc<Mutex<()>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let cloned = match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    // `take` caps the bytes consumed so a hostile or broken client cannot
    // grow memory without a newline ever arriving.
    let read = {
        let mut limited = std::io::Read::take(&mut reader, (MAX_REQUEST_BYTES + 1) as u64);
        BufRead::read_line(&mut limited, &mut line)
    };
    if read.is_err() || line.len() > MAX_REQUEST_BYTES {
        refused(&mut stream, "invalid_request");
        return;
    }
    let request: Value = match serde_json::from_str(line.trim()) {
        Ok(request) => request,
        Err(_) => {
            refused(&mut stream, "invalid_request");
            return;
        }
    };
    let Some(scope) = ticket_scope(&tickets, request["ticket"].as_str().unwrap_or_default()) else {
        refused(&mut stream, "ticket_refused");
        return;
    };
    let op = request["op"].as_str().unwrap_or_default();
    match op {
        "list" => {
            let index = read_index(&vault, &scope);
            let logins: Vec<Value> = index
                .iter()
                .map(|(name, origin)| serde_json::json!({"name": name, "origin": origin}))
                .collect();
            respond(
                &mut stream,
                serde_json::json!({"ok": true, "logins": logins}),
            );
        }
        "save" => {
            let name = request["name"].as_str().unwrap_or_default();
            if !valid_login_name(name) {
                refused(&mut stream, "invalid_name");
                return;
            }
            let bytes = match validate_payload(&request["payload"]) {
                Ok(bytes) => bytes,
                Err(_) => {
                    refused(&mut stream, "invalid_payload");
                    return;
                }
            };
            // The vault registers the serialized record as one blob; the
            // individual cookie and storage values inside it deserve the same
            // exact-redaction backstop in this process.
            if let Some(cookies) = request["payload"]["cookies"].as_array() {
                for value in cookies.iter().filter_map(|c| c["value"].as_str()) {
                    glass_redaction::register_exact_secret(value);
                }
            }
            if let Some(storage) = request["payload"]["storage"].as_object() {
                for value in storage.values().filter_map(Value::as_str) {
                    glass_redaction::register_exact_secret(value);
                }
            }
            let _guard = index_lock.lock().unwrap_or_else(|error| error.into_inner());
            let mut index = read_index(&vault, &scope);
            if !index.contains_key(name) && index.len() >= MAX_LOGINS_PER_SCOPE {
                refused(&mut stream, "too_many_logins");
                return;
            }
            if vault.put(&record_id(&scope, name), &bytes).is_err() {
                refused(&mut stream, "store_unavailable");
                return;
            }
            index.insert(
                name.to_owned(),
                request["payload"]["origin"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
            if write_index(&vault, &scope, &index).is_err() {
                // The record itself is stored; a missing index entry would
                // hide it from list, so remove the orphaned record too.
                let _ = vault.delete(&record_id(&scope, name));
                refused(&mut stream, "store_unavailable");
                return;
            }
            respond(&mut stream, serde_json::json!({"ok": true}));
        }
        "load" => {
            let name = request["name"].as_str().unwrap_or_default();
            if !valid_login_name(name) {
                refused(&mut stream, "invalid_name");
                return;
            }
            match vault.get(&record_id(&scope, name)) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(payload) => respond(
                        &mut stream,
                        serde_json::json!({"ok": true, "payload": payload}),
                    ),
                    Err(_) => refused(&mut stream, "login_unavailable"),
                },
                Err(_) => refused(&mut stream, "no_such_login"),
            }
        }
        "delete" => {
            let name = request["name"].as_str().unwrap_or_default();
            if !valid_login_name(name) {
                refused(&mut stream, "invalid_name");
                return;
            }
            let _guard = index_lock.lock().unwrap_or_else(|error| error.into_inner());
            let mut index = read_index(&vault, &scope);
            if index.remove(name).is_none() {
                refused(&mut stream, "no_such_login");
                return;
            }
            let _ = vault.delete(&record_id(&scope, name));
            if write_index(&vault, &scope, &index).is_err() {
                refused(&mut stream, "store_unavailable");
                return;
            }
            respond(&mut stream, serde_json::json!({"ok": true}));
        }
        _ => refused(&mut stream, "invalid_request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Arc<Vault>, LoginBroker, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "glass-marble-login-broker-test-{}",
            crate::next_request_id()
        ));
        let vault = Arc::new(Vault::open(&root).unwrap());
        let broker = LoginBroker::start(Arc::clone(&vault)).unwrap();
        (vault, broker, root)
    }

    fn request(socket: &Path, request: Value) -> Value {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .write_all(request.to_string().as_bytes())
            .and_then(|_| stream.write_all(b"\n"))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    }

    fn payload(origin: &str) -> Value {
        serde_json::json!({
            "url": format!("{origin}/home"),
            "origin": origin,
            "cookies": [{"name":"session","value":"cookie-secret","domain":"example.com"}],
            "storage": {"token": "storage-secret"}
        })
    }

    #[test]
    fn save_load_list_delete_round_trip_within_one_scope() {
        let (_vault, broker, root) = fixture();
        let ticket = broker.issue_ticket("profile:marble").unwrap();
        let socket = broker.socket_path().to_path_buf();

        let save = request(
            &socket,
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": payload("https://example.com")}),
        );
        assert_eq!(save["ok"], true, "{save}");

        let list = request(&socket, serde_json::json!({"ticket": ticket, "op": "list"}));
        assert_eq!(
            list["logins"],
            serde_json::json!([{"name":"work","origin":"https://example.com"}])
        );
        assert!(
            !list.to_string().contains("cookie-secret"),
            "list never carries secret bytes"
        );

        let load = request(
            &socket,
            serde_json::json!({"ticket": ticket, "op": "load", "name": "work"}),
        );
        assert_eq!(load["payload"]["cookies"][0]["value"], "cookie-secret");

        let delete = request(
            &socket,
            serde_json::json!({"ticket": ticket, "op": "delete", "name": "work"}),
        );
        assert_eq!(delete["ok"], true);
        let load = request(
            &socket,
            serde_json::json!({"ticket": ticket, "op": "load", "name": "work"}),
        );
        assert_ne!(load["ok"], true, "a deleted login is gone");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn scopes_are_isolated_and_unknown_tickets_refused() {
        let (_vault, broker, root) = fixture();
        let atlas = broker.issue_ticket("profile:atlas").unwrap();
        let marble = broker.issue_ticket("profile:marble").unwrap();
        let socket = broker.socket_path().to_path_buf();
        let save = request(
            &socket,
            serde_json::json!({"ticket": atlas, "op": "save", "name": "work", "payload": payload("https://example.com")}),
        );
        assert_eq!(save["ok"], true);

        // Another marble's ticket cannot see or overwrite atlas's logins.
        let load = request(
            &socket,
            serde_json::json!({"ticket": marble, "op": "load", "name": "work"}),
        );
        assert_eq!(load["ok"], false, "{load}");
        assert_eq!(load["error"], "no_such_login");
        let list = request(&socket, serde_json::json!({"ticket": marble, "op": "list"}));
        assert_eq!(list["logins"], serde_json::json!([]));

        // Unknown tickets are refused outright.
        let reply = request(
            &socket,
            serde_json::json!({"ticket": "not-a-ticket", "op": "list"}),
        );
        assert_eq!(reply["error"], "ticket_refused");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_input_fails_closed() {
        let (_vault, broker, root) = fixture();
        let ticket = broker.issue_ticket("profile:marble").unwrap();
        let socket = broker.socket_path().to_path_buf();
        for bad in [
            serde_json::json!({"ticket": ticket, "op": "save", "name": "../etc", "payload": payload("https://example.com")}),
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {"url":"https://x","origin":"file:///etc","cookies":[],"storage":{}}}),
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {"url":"https://x","origin":"https://x","cookies":"not-array","storage":{}}}),
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {"url":"https://x","origin":"https://x","cookies":[],"storage":{"k":1}}}),
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {"url":"https://x","origin":"https://x","cookies":[],"storage":{},"extra":true}}),
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {"origin":"https://x","cookies":[],"storage":{}}}),
            serde_json::json!({"ticket": ticket, "op": "load", "name": ".hidden"}),
            serde_json::json!({"ticket": ticket, "op": "frobnicate"}),
        ] {
            let reply = request(&socket, bad.clone());
            assert_ne!(reply["ok"], true, "{bad} must be refused");
        }
        // Nothing malformed was ever stored.
        let list = request(&socket, serde_json::json!({"ticket": ticket, "op": "list"}));
        assert_eq!(list["logins"], serde_json::json!([]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn origin_and_url_are_validated_with_a_real_url_parser() {
        assert!(validate_payload(&payload("https://example.com")).is_ok());
        // loopback http and non-default ports are legitimate origins
        assert!(validate_payload(&payload("http://127.0.0.1:8080")).is_ok());
        for (url, origin) in [
            // the starts_with("http") shape holes the review called out
            ("https://example.com/", "http"),
            ("https://example.com/", "httpsevil"),
            ("https://example.com/", "http://"),
            // a URL whose origin does not match the saved origin
            ("https://other.example/home", "https://example.com"),
            // non-http schemes and hostless or whitespace-bearing values
            ("file:///etc/passwd", "https://example.com"),
            ("https://example.com/", "https://example.com evil"),
            ("https://example.com/", "not a url"),
        ] {
            let mut bad = payload("https://example.com");
            bad["url"] = serde_json::json!(url);
            bad["origin"] = serde_json::json!(origin);
            assert!(
                validate_payload(&bad).is_err(),
                "{url} / {origin} must be refused"
            );
        }
    }

    #[test]
    fn oversized_payloads_are_refused() {
        let (_vault, broker, root) = fixture();
        let ticket = broker.issue_ticket("profile:marble").unwrap();
        let socket = broker.socket_path().to_path_buf();
        let big = "x".repeat(MAX_PAYLOAD_BYTES);
        let save = request(
            &socket,
            serde_json::json!({"ticket": ticket, "op": "save", "name": "work", "payload": {
                "url": "https://example.com", "origin": "https://example.com",
                "cookies": [], "storage": {"big": big}
            }}),
        );
        assert_ne!(save["ok"], true);
        let _ = std::fs::remove_dir_all(root);
    }
}
